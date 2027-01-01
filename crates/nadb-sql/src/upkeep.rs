//! ANALYZE, OPTIMIZE, CHECK and REPAIR TABLE. nadb keeps no statistics that
//! grow old, and its store gives space back by itself: the first two have
//! nothing to do, and say so. CHECK reads all of the table.

use crate::ast::{TableRef, Upkeep};
use crate::catalog::{prefix, Catalog, Reader, TableDef};
use crate::eval::Ctx;
use crate::exec::{index_entries, Session};
use crate::query::ResultSet;
use crate::value::{row_decode, Kind, Value};

pub fn run(op: Upkeep, tables: &[TableRef], cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    let mut rows = Vec::new();
    for (i, t) in tables.iter().enumerate() {
        let db = t.db.clone().unwrap_or_else(|| s.database.clone());
        let name = format!("{}.{}", db, t.name);
        if db.is_empty() {
            return Err("No database selected".into());
        }
        if tables[..i].iter().any(|o| o.name == t.name && o.db.as_ref().unwrap_or(&s.database) == &db) {
            return Err(format!("Not unique table/alias: '{}'", t.name));
        }
        if let Upkeep::Checksum { quick } = op {
            let value = match cat.get(&name) {
                Some(def) if quick || crate::query::policy::held(def, cat, s) => Value::Null,
                Some(def) => Value::UInt(checksum(def, rd, ctx)?),
                None => {
                    let (code, text) = if cat.views.contains_key(&name) || crate::infoschema::is_info_schema(&db) {
                        (1347, format!("'{}' is not BASE TABLE", name))
                    } else {
                        gone(cat, &name)
                    };
                    ctx.more.warn_at(crate::warn::Level::Error, code, text);
                    Value::Null
                }
            };
            rows.push(vec![Value::Text(name), value]);
            continue;
        }
        let mut say = |kind: &str, text: String| rows.push([name.as_str(), op.name(), kind, &text].map(|x| Value::Text(x.into())).to_vec());
        if crate::infoschema::is_info_schema(&db) {
            if op != Upkeep::Check {
                return Err(format!("Access denied for user '{}'@'{}' to database 'information_schema'", s.user, s.host));
            }
            say("status", "OK".into());
            continue;
        }
        let Some(def) = cat.get(&name) else {
            if cat.views.contains_key(&name) {
                if op != Upkeep::Check {
                    say("Error", format!("'{}' is not BASE TABLE", name));
                    say("status", "Operation failed".into());
                    continue;
                }
                // Can it be read at all? (What it reads may have gone.)
                let quoted = crate::ddl::quoted(&name);
                let read = crate::parse_script(&format!("SELECT * FROM {} LIMIT 0", quoted)).map_err(|e| e.msg).and_then(|mut p| match p.remove(0).stmt {
                    crate::ast::Stmt::Select(sel) => crate::query::select(&sel, cat, rd, ctx, s).map(|_| ()),
                    _ => Ok(()),
                });
                match read {
                    Ok(()) => say("status", "OK".into()),
                    Err(e) => {
                        ctx.more.go_on()?;
                        say("Error", e);
                        say("error", "Corrupt".into());
                    }
                }
                continue;
            }
            let (code, text) = gone(cat, &name);
            say("Error", text);
            match code {
                1049 => say("error", "Corrupt".into()),
                _ => say("status", "Operation failed".into()),
            }
            continue;
        };
        match op {
            Upkeep::Checksum { .. } => unreachable!(),
            Upkeep::Analyze => say("status", "OK".into()),
            Upkeep::Optimize => {
                say("note", "nadb gives space back by itself: there is nothing to optimize".into());
                say("status", "OK".into());
            }
            Upkeep::Repair => say("note", "The storage engine for the table doesn't support repair".into()),
            Upkeep::Check => {
                let (wrong, old, others) = check(def, rd, ctx)?;
                // (How many: that counts rows a policy hides.)
                let held = crate::query::policy::held(def, cat, s);
                if old > 0 && !held {
                    say("warning", spaces_told(def, old));
                }
                if !held {
                    others.into_iter().for_each(|w| say("warning", w));
                }
                if wrong.is_empty() {
                    say("status", "OK".into());
                } else {
                    if !held {
                        wrong.into_iter().for_each(|w| say("error", w));
                    }
                    say("error", "Corrupt".into());
                }
            }
        }
    }
    if op.checksum() {
        let mut result = crate::query::simple(&["Table", "Checksum"], rows);
        result.columns[1].whole = Some(true);
        return Ok(result);
    }
    Ok(crate::query::simple(&["Table", "Op", "Msg_type", "Msg_text"], rows))
}

/// The error of a table that is not there, or its database.
fn gone(cat: &Catalog, name: &str) -> (u16, String) {
    match cat.missing(name) {
        e if e.starts_with("Unknown database '") => (1049, e),
        _ => (1146, format!("Table '{}' doesn't exist", name)),
    }
}

/// The restore checksum ignores row order, hidden keys and index entries.
fn checksum(t: &TableDef, rd: &dyn Reader, ctx: &Ctx) -> Result<u64, String> {
    let mut sum = crate::canon::Sum::default();
    let (mut buf, mut vals) = (Vec::new(), Vec::new());
    let mut status = Ok(());
    rd.visit(&prefix(t.id, 0), &prefix(t.id, 1), &mut |_, v| {
        status = (|| {
            if sum.rows % 1024 == 0 {
                ctx.more.go_on()?;
            }
            crate::value::row_decode_into(v, t.columns.len(), None, &mut vals)?;
            sum.add(t.shown().iter().map(|c| &c.kind).zip(&vals), &mut buf);
            Ok::<_, String>(())
        })();
        status.is_ok()
    });
    status.map(|_| sum.sum)
}

/// Is this value as only versions before CHAR(n) dropped its trailing spaces
/// wrote it? (The same for the members of an ENUM or a SET.) Such a row is
/// read as it is, so `c = 'a'` does not find its 'a '; its keys agree with
/// it, and an UPDATE of the column or ALTER TABLE ... FORCE mends it.
fn old_spaces(v: &Value, k: &Kind) -> bool {
    match (v, k) {
        (Value::Text(t), Kind::Text { fixed: true, .. }) => t.ends_with(' '),
        (Value::Text(t), Kind::Text { members: Some(_), .. }) => t.ends_with(' ') || t.contains(" ,"),
        _ => false,
    }
}

/// Can `t` hold rows with such values, and has this one any?
pub fn may_hold_spaces(t: &TableDef) -> bool {
    t.columns.iter().any(|c| matches!(c.kind, Kind::Text { fixed: true, .. } | Kind::Text { members: Some(_), .. }))
}

pub fn holds_spaces(t: &TableDef, row: &[u8]) -> bool {
    row_decode(row, t.columns.len()).is_ok_and(|v| v.iter().zip(&t.columns).any(|(v, c)| old_spaces(v, &c.kind)))
}

/// What the log and CHECK TABLE say of them.
pub fn spaces_told(t: &TableDef, rows: u64) -> String {
    let name = crate::ddl::quoted(&t.name);
    format!("{} rows hold CHAR, ENUM or SET values with spaces at the end, written by an older version of nadb: ALTER TABLE {} FORCE writes them again as MySQL has them", rows, name)
}

/// Every row can be read and has its entry in each index; no index has more.
fn check(t: &TableDef, rd: &dyn Reader, ctx: &Ctx) -> Result<(Vec<String>, u64, Vec<String>), String> {
    let mut old = 0;
    let mut others = crate::rules::stores(t).then(|| crate::rules::Look::new(t));
    let (mut rows, mut bad, mut counts) = (0u64, 0u64, vec![(0u64, 0u64); t.indexes.len()]);
    let mut stopped = Ok(());
    rd.visit(&prefix(t.id, 0), &prefix(t.id, 1), &mut |k, v| {
        rows += 1;
        if rows % 1024 == 0 {
            stopped = ctx.more.go_on();
        }
        if let Some(o) = &mut others {
            o.row(v);
        }
        match row_decode(v, t.columns.len()) {
            Err(_) => bad += 1,
            Ok(vals) => {
                old += vals.iter().zip(&t.columns).any(|(v, c)| old_spaces(v, &c.kind)) as u64;
                for (ix, (expected, missing)) in t.indexes.iter().zip(&mut counts) {
                    for (key, value, _) in index_entries(t, ix, &vals, &k[6..]) {
                        *expected += 1;
                        *missing += (rd.get(&key) != Some(value)) as u64;
                    }
                }
            }
        }
        stopped.is_ok()
    });
    stopped?;
    let mut out = Vec::new();
    if bad > 0 {
        out.push(format!("{} rows cannot be read", bad));
    }
    for (ix, (expected, missing)) in t.indexes.iter().zip(counts) {
        ctx.more.go_on()?;
        if ix.fulltext && missing > 0 {
            out.push(format!("index '{}' lacks {} word entries", ix.name, missing));
        } else if missing > 0 {
            out.push(format!("index '{}' lacks the entries of {} rows", ix.name, missing));
        }
        let n = rd.count(&prefix(t.id, ix.id), &prefix(t.id, ix.id + 1)) as u64;
        let expected = if ix.fulltext { expected } else { rows };
        if n + missing > expected {
            out.push(format!("index '{}' has {} entries without a row", ix.name, n + missing - expected));
        }
    }
    Ok((out, old, others.map(|o| o.told()).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;

    #[test]
    fn checksum_table() {
        use crate::ast::{Show, Stmt};
        use crate::value::Value;
        let d = Db::new();
        d.ok("CREATE TABLE t (a INT, b TEXT)");
        d.ok("CREATE TABLE u (a INT, b TEXT)");
        d.ok("CREATE VIEW v AS SELECT * FROM t");
        let run = |sql| {
            let Stmt::Show(Show::Upkeep(op, tables)) = Db::stmt(sql) else { panic!("{}", sql) };
            let mut ctx = crate::eval::Ctx::default();
            let r = super::run(op, &tables, &d.cat(), &d, &mut ctx, &d.s).unwrap();
            assert_eq!(r.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Table", "Checksum"]);
            (r.rows, ctx.more.warned())
        };
        let (rows, w) = run("CHECKSUM TABLE t, app.absent, v");
        assert_eq!(rows[0], [Value::Text("app.t".into()), Value::UInt(0)]);
        assert_eq!(rows[1], [Value::Text("app.absent".into()), Value::Null]);
        assert_eq!(rows[2][1], Value::Null);
        assert_eq!(w.list.iter().map(|w| w.code).collect::<Vec<_>>(), [1146, 1347]);
        d.ok("INSERT INTO t VALUES (1,'a'), (2,NULL)");
        d.ok("INSERT INTO u VALUES (2,NULL), (1,'a')");
        let (rows, _) = run("CHECKSUM TABLE t, u EXTENDED");
        assert_eq!(rows[0][1], rows[1][1]);
        assert_eq!(rows[0][1], run("CHECKSUM TABLE t").0[0][1]);
        assert_eq!(run("CHECKSUM TABLE t QUICK").0[0][1], Value::Null);
        d.ok("INSERT INTO t VALUES (1,'a')");
        assert_ne!(rows[0][1], run("CHECKSUM TABLE t").0[0][1]);
        assert!(crate::parse_script("CHECKSUM TABLE t QUICK EXTENDED").is_err());
    }

    #[test]
    fn checks_what_is_there() {
        let d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(10), n INT, KEY kv (v), UNIQUE KEY kn (n))");
        d.ok("INSERT INTO t VALUES (1,'a',1),(2,'a',NULL),(3,NULL,NULL)");
        let t = d.cat().get(&crate::exec::qualify(&d.s, "t")).unwrap().clone();
        let check = |d: &Db| super::check(&t, d, &Default::default()).unwrap().0;
        assert!(check(&d).is_empty());
        let kv = t.indexes.iter().find(|i| i.name == "kv").unwrap().id;
        let entry = crate::catalog::Reader::scan(&d, &crate::catalog::prefix(t.id, kv), &crate::catalog::prefix(t.id, kv + 1), 1).remove(0);
        d.apply(&crate::exec::Batch { changes: [(entry.0.clone(), None)].into(), ..crate::exec::Batch::default() });
        assert_eq!(check(&d), ["index 'kv' lacks the entries of 1 rows"]);
        let mut stray = entry.0.clone();
        stray.push(9);
        d.put(entry.0, entry.1.clone());
        d.put(stray, entry.1);
        assert_eq!(check(&d), ["index 'kv' has 1 entries without a row"]);
    }
}
