//! A column gets another name: the foreign keys of other tables that refer
//! to it follow, in the same log entry (as MySQL, foreign_key_checks on or
//! off). In their CREATE TABLE only the names change, the rest stays as it
//! was written.

use std::sync::Arc;

use crate::ast::{AlterAction, AlterTable, ForeignKey, Stmt};
use crate::catalog::*;
use crate::eval::Ctx;
use crate::exec::{qualify, Batch, Outcome, Session};
use crate::lexer::{tokenize, Tok};

/// Another table whose definition follows: its name, id and CREATE TABLE.
pub(crate) type Followed = Vec<(String, u32, String)>;

/// The columns of `old` that have another name in `new` (`from`: the old
/// column each new one is).
fn renamed(old: &TableDef, new: &TableDef, from: &[Option<usize>]) -> Vec<(String, String)> {
    let pairs = new.columns.iter().zip(from).filter_map(|(c, o)| Some((old.columns.get((*o)?)?.name.clone(), c.name.clone())));
    pairs.filter(|(a, b)| a != b).collect()
}

/// The foreign keys of `new` that `old` did not have (not counting other
/// names of columns).
fn new_keys(old: &TableDef, new: &TableDef, from: &[Option<usize>]) -> Vec<ForeignKey> {
    let names = renamed(old, new, from);
    let own = |t: &str| t.eq_ignore_ascii_case(&old.name) || old.name.rsplit('.').next().is_some_and(|n| n.eq_ignore_ascii_case(t));
    let to = |c: &String| names.iter().find(|n| n.0.eq_ignore_ascii_case(c)).map_or(c, |n| &n.1).clone();
    let named = |t: &TableDef| t.foreign_keys.iter().enumerate().map(|(i, f)| ForeignKey { name: Some(crate::fk::fk_name(&t.name, &t.foreign_keys, i)), ..f.clone() }).collect::<Vec<_>>();
    let was: Vec<_> = named(old).into_iter().map(|mut f| {
        f.columns = f.columns.iter().map(to).collect();
        if own(&f.ref_table) {
            f.ref_columns = f.ref_columns.iter().map(to).collect();
        }
        f
    }).collect();
    named(new).into_iter().filter(|f| !was.contains(f)).collect()
}

/// Is each foreign key of `new` one of `old`?
pub(crate) fn same_keys(old: &TableDef, new: &TableDef, from: &[Option<usize>]) -> bool {
    new_keys(old, new, from).is_empty()
}

/// `new` with the foreign keys only that its rows must be asked: the new
/// ones, and those with a column of another type. `by_copy`: the others too,
/// as MySQL, which only looks again at rows written with foreign_key_checks
/// off when it writes them all again. (Not one whose parent has no unique key
/// for it, which MySQL does not take: each row could read all of the parent.)
pub(crate) fn to_ask(cat: &Catalog, old: &TableDef, new: &Arc<TableDef>, from: &[Option<usize>], by_copy: bool) -> Option<Arc<TableDef>> {
    let fresh = new_keys(old, new, from);
    let keys = (0..new.foreign_keys.len()).map(|i| (i, ForeignKey { name: Some(crate::fk::fk_name(&new.name, &new.foreign_keys, i)), ..new.foreign_keys[i].clone() }));
    let keys: Vec<_> = keys.filter(|(i, f)| by_copy && crate::fk::to_unique(cat, new, *i) || fresh.contains(f) || f.columns.iter().chain(refers(f, new, new).then_some(&f.ref_columns).into_iter().flatten()).any(|c| retyped(old, new, from, c))).map(|k| k.1).collect();
    (!keys.is_empty()).then(|| Arc::new(TableDef { foreign_keys: keys, ..(**new).clone() }))
}

/// The other tables with a foreign key to a column of `new` that is of
/// another type than in `old`, with those keys only.
pub(crate) fn referrers_to_ask(cat: &Catalog, old: &TableDef, new: &TableDef, from: &[Option<usize>]) -> Vec<Arc<TableDef>> {
    let keys = |c: &TableDef| (0..c.foreign_keys.len()).map(|i| ForeignKey { name: Some(crate::fk::fk_name(&c.name, &c.foreign_keys, i)), ..c.foreign_keys[i].clone() }).filter(|f| refers(f, c, new) && f.ref_columns.iter().any(|c| retyped(old, new, from, c))).collect::<Vec<_>>();
    crate::fk::referrers(cat, new).iter().filter(|c| c.name != new.name).map(|c| Arc::new(TableDef { foreign_keys: keys(c), ..(**c).clone() })).filter(|c| !c.foreign_keys.is_empty()).collect()
}

/// Does key `f` of table `of` refer to `t`?
fn refers(f: &ForeignKey, of: &TableDef, t: &TableDef) -> bool {
    match f.ref_table.contains('.') {
        true => f.ref_table.eq_ignore_ascii_case(&t.name),
        false => format!("{}.{}", of.name.split('.').next().unwrap_or(""), f.ref_table).eq_ignore_ascii_case(&t.name),
    }
}

fn retyped(old: &TableDef, new: &TableDef, from: &[Option<usize>], col: &str) -> bool {
    new.column(col).is_none_or(|i| from[i].is_none_or(|o| old.columns[o].kind != new.columns[i].kind))
}

/// Is a column renamed that is part of a foreign key, here or elsewhere?
pub(crate) fn of_a_key(cat: &Catalog, old: &TableDef, new: &TableDef, from: &[Option<usize>]) -> bool {
    let names = renamed(old, new, from);
    !names.is_empty() && names.iter().any(|(n, _)| old.foreign_keys.iter().any(|f| f.columns.iter().any(|c| c.eq_ignore_ascii_case(n))) || crate::fk::refers_to(cat, old, n))
}

/// `cat` (which has the table as `new` already) with the tables that refer to
/// its renamed columns as they are then; these are given back.
pub(crate) fn follow(cat: &mut Catalog, old: &TableDef, new: &TableDef, from: &[Option<usize>]) -> Result<Followed, String> {
    let names = renamed(old, new, from);
    let mut out = Vec::new();
    if names.is_empty() {
        return Ok(out);
    }
    for c in crate::fk::referrers(cat, new) {
        let Some(sql) = cat.create_sql.get(&c.name) else { continue };
        let now = rewrite(sql, c.name.split('.').next().unwrap_or(""), &new.name, &names)?;
        if now == *sql {
            continue;
        }
        let Some(Stmt::CreateTable(ct)) = crate::parse_script(&now).map_err(|e| format!("ALTER TABLE built a definition nadb cannot read back ({}): {}", e, now))?.into_iter().next().map(|p| p.stmt) else {
            return Err("ALTER TABLE built no CREATE TABLE".into());
        };
        let def = TableDef::new(&ct, c.id, &c.name)?;
        out.push((c.name.clone(), c.id, crate::fulltext::versioned(&TableDef { numbered: c.numbered, ..def.clone() }, now)));
        Arc::make_mut(&mut cat.tables).insert(c.name.clone(), Arc::new(def));
    }
    Ok(out)
}

/// The CREATE TABLE `sql` of a table in database `db` with the columns its
/// keys refer to in `table` under their new names.
pub(crate) fn rewrite(sql: &str, db: &str, table: &str, names: &[(String, String)]) -> Result<String, String> {
    let toks = tokenize(sql).map_err(|e| format!("{:?}", e))?;
    let word = |i: usize| match toks.get(i).map(|t| &t.tok) {
        Some(Tok::Word(w) | Tok::Quoted(w)) => Some(w.as_str()),
        _ => None,
    };
    let sym = |i: usize, s: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Sym(x)) if *x == s);
    let mut cuts = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        i += 1;
        if !matches!(&toks[i - 1].tok, Tok::Word(w) if w.eq_ignore_ascii_case("REFERENCES")) {
            continue;
        }
        let Some(a) = word(i) else { continue };
        let full = match word(i + 2).filter(|_| sym(i + 1, ".")) {
            Some(b) => {
                i += 2;
                format!("{}.{}", a, b)
            }
            None => format!("{}.{}", db, a),
        };
        i += 1;
        if !full.eq_ignore_ascii_case(table) || !sym(i, "(") {
            continue;
        }
        while i < toks.len() && !sym(i, ")") {
            if let Some((_, to)) = word(i).and_then(|c| names.iter().find(|n| n.0.eq_ignore_ascii_case(c))) {
                cuts.push((toks[i].start, toks[i].end, format!("`{}`", to.replace('`', "``"))));
            }
            i += 1;
        }
    }
    let mut out = sql.to_string();
    for (a, b, text) in cuts.into_iter().rev() {
        out.replace_range(a..b, &text);
    }
    Ok(out)
}

/// The new CREATE TABLE of a table an ALTER is copying, the same way.
pub(crate) fn follow_text(sql: &str, name: &str, old: &TableDef, new: &TableDef, from: &[Option<usize>]) -> String {
    let names = renamed(old, new, from);
    (!names.is_empty()).then(|| rewrite(sql, name.split('.').next().unwrap_or(""), &new.name, &names).ok()).flatten().unwrap_or_else(|| sql.to_string())
}

pub(crate) fn put(batch: &mut Batch, tables: &Followed) {
    for (name, id, sql) in tables {
        batch.put(catalog_table_key(name), [&id.to_be_bytes(), sql.as_bytes()].concat());
    }
}

/// ALTER TABLE with RENAME TO among other changes: these first, then the name.
pub(crate) fn alter_and_rename(a: &AlterTable, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let name = qualify(s, &a.name);
    // (Of several the last counts.)
    let to = a.actions.iter().rev().find_map(|x| if let AlterAction::RenameTable(t) = x { Some(t) } else { None }).filter(|t| qualify(s, t) != name);
    let rest = AlterTable { actions: a.actions.iter().filter(|x| !matches!(x, AlterAction::RenameTable(_))).cloned().collect(), ..a.clone() };
    let rename = |to: &String, cat: &Catalog| crate::ddl::rename(&[(a.name.clone(), to.clone())], cat, s);
    let Some(to) = to else {
        return match cat.get(&name) {
            None => Err(cat.missing(&name)),
            Some(_) if rest.actions.is_empty() => Ok(Default::default()),
            Some(_) => crate::alter::alter(&rest, cat, rd, ctx, s),
        };
    };
    if cat.get(&name).is_none() && !cat.views.contains_key(&name) {
        return Err(cat.missing(&name));
    }
    let alone = rename(to, cat)?;
    if rest.actions.is_empty() {
        return Ok(alone);
    }
    if cat.acl.security.contains_key(&name) {
        return Err("RENAME with other changes in one ALTER TABLE is not supported yet for a table with a policy: rename in its own statement".into());
    }
    let (mut batch, out) = crate::alter::alter(&rest, cat, rd, ctx, s)?;
    if crate::alter::starts(&batch).is_some() {
        return Err("RENAME with other changes in one ALTER TABLE is not supported yet for a table this large: rename in its own statement".into());
    }
    let mut then = cat.clone();
    for (n, t) in cat.tables.iter() {
        if let Some(Some(v)) = batch.changes.get(&catalog_table_key(n)) {
            // (Written again, it may have another id.)
            let id = u32::from_be_bytes(v[..4].try_into().unwrap());
            let text = std::str::from_utf8(&v[4..]).map_err(|e| e.to_string())?;
            let (sql, numbered) = crate::alter::unworded(text);
            Arc::make_mut(&mut then.create_sql).insert(n.clone(), crate::fulltext::bare(sql).to_string());
            Arc::make_mut(&mut then.tables).insert(n.clone(), Arc::new(TableDef { id, numbered, ..(**t).clone() }));
        }
    }
    batch.changes.extend(rename(to, &then)?.0.changes);
    Ok((batch, out))
}

#[cfg(test)]
mod tests {
    use crate::exec::{execute, Session};
    use crate::testkit::{Db, NOW};

    fn tables() -> Db {
        let d = Db::new();
        d.ok("CREATE TABLE p (id INT PRIMARY KEY, a INT, b INT, UNIQUE KEY ab (a, b))");
        d.ok("CREATE TABLE c (id INT PRIMARY KEY, pid INT, x INT, y INT, CONSTRAINT c1 FOREIGN KEY (pid) REFERENCES p (ID) ON DELETE CASCADE, CONSTRAINT c2 FOREIGN KEY (x, y) REFERENCES p (a, b))");
        d.ok("CREATE TABLE other.o (id INT PRIMARY KEY, id2 INT, CONSTRAINT o1 FOREIGN KEY (id2) REFERENCES app.p (id))");
        d.ok("CREATE TABLE s (id INT PRIMARY KEY, up INT, CONSTRAINT s1 FOREIGN KEY (up) REFERENCES s (id))");
        d.ok("INSERT INTO p VALUES (1,1,1),(2,2,2),(3,3,3)");
        d.ok("INSERT INTO c VALUES (1,1,1,1),(2,2,NULL,2)");
        d.ok("INSERT INTO other.o VALUES (1,3)");
        d.ok("INSERT INTO s VALUES (1,NULL),(2,1)");
        d
    }
    fn refs(d: &Db, t: &str) -> String {
        d.cat().tables[t].foreign_keys.iter().map(|f| format!("{}({})", f.ref_table, f.ref_columns.join(","))).collect::<Vec<_>>().join(" ")
    }

    // (Answers of MySQL 8.0.45.)
    #[test]
    fn the_keys_of_other_tables_follow() {
        for off in [false, true] {
            let d = tables();
            let s = Session { no_fk_checks: off, ..d.s.clone() };
            let run = |sql: &str| d.run_as(sql, &s).map(|o| o.affected);
            assert_eq!(run("ALTER TABLE p RENAME COLUMN id TO `n``r`, CHANGE a aa INT"), Ok(0));
            assert_eq!((refs(&d, "app.c").as_str(), refs(&d, "other.o").as_str()), ("p(n`r) p(aa,b)", "app.p(n`r)"));
            for (sql, e) in [
                ("ALTER TABLE p CHANGE `n``r` id BIGINT", "Referencing column 'pid' and referenced column 'id' in foreign key constraint 'c1' are incompatible."),
                ("ALTER TABLE c MODIFY x BIGINT", "Referencing column 'x' and referenced column 'aa' in foreign key constraint 'c2' are incompatible."),
                ("ALTER TABLE p DROP COLUMN b", "Cannot drop column 'b': needed in a foreign key constraint 'c2' of table 'c'"),
                ("ALTER TABLE p DROP KEY ab", "Cannot drop index 'ab': needed in a foreign key constraint"),
                ("ALTER TABLE p CHANGE b bb INT, ALGORITHM=COPY", "ALGORITHM=COPY is not supported. Reason: Columns participating in a foreign key are renamed. Try ALGORITHM=INPLACE."),
            ] {
                assert_eq!(run(sql).unwrap_err(), e, "{}", sql);
            }
            run("ALTER TABLE p RENAME COLUMN `n``r` TO id, ADD COLUMN z INT FIRST, RENAME TO q").unwrap();
            assert_eq!((refs(&d, "app.c").as_str(), refs(&d, "other.o").as_str()), ("q(id) q(aa,b)", "app.q(id)"));
            assert_eq!(d.q("SELECT * FROM q WHERE id = 2"), "NULL|2|2|2");
            run("ALTER TABLE s RENAME COLUMN id TO nid, RENAME COLUMN up TO nup, RENAME TO s2").unwrap();
            assert_eq!((refs(&d, "app.s2").as_str(), d.cat().tables["app.s2"].foreign_keys[0].columns.join(",").as_str()), ("s2(nid)", "nup"));
            // The keys still work.
            assert!(d.err("INSERT INTO c VALUES (9,77,NULL,NULL)").contains("foreign key constraint fails"));
            assert!(d.err("INSERT INTO other.o VALUES (9,77)").contains("foreign key constraint fails"));
            assert!(d.err("DELETE FROM s2 WHERE nid = 1").contains("foreign key constraint fails"));
            d.ok("DELETE FROM q WHERE id = 2");
            assert_eq!(d.q("SELECT id FROM c"), "1");
        }
    }

    /// (The first four are not in compat/: they stop a MySQL 8.0.45, signal 6.)
    #[test]
    fn renamed_to_itself_beside_another_change() {
        let d = tables();
        d.ok("ALTER TABLE p ADD COLUMN zz BIGINT, RENAME TO q");
        d.ok("ALTER TABLE q RENAME COLUMN a TO a2, CHANGE zz a BIGINT");
        d.ok("ALTER TABLE q RENAME TO r, RENAME TO p");
        d.ok("ALTER TABLE p DROP COLUMN a");
        assert_eq!((refs(&d, "app.c").as_str(), d.q("SELECT * FROM p WHERE id = 2").as_str()), ("p(ID) p(a2,b)", "2|2|2"));
        d.ok("ALTER TABLE p RENAME COLUMN a2 TO a, ADD COLUMN z INT, RENAME TO q");
        d.ok("ALTER TABLE q RENAME TO q, DROP COLUMN z");
        assert_eq!((refs(&d, "app.c").as_str(), refs(&d, "other.o").as_str()), ("q(ID) q(a,b)", "app.q(id)"));
        assert_eq!(d.q("SELECT * FROM q WHERE id = 2"), "2|2|2");
        assert_eq!(d.err("ALTER TABLE q RENAME TO q, DROP COLUMN b"), "Cannot drop column 'b': needed in a foreign key constraint 'c2' of table 'c'");
        assert_eq!(d.err("ALTER TABLE q DROP COLUMN id"), "Cannot drop column 'id': needed in a foreign key constraint 'c1' of table 'c'");
        // A row may be its own parent, and one written without a parent is
        // not asked for it by an ALTER that leaves the rows as they are.
        let off = Session { no_fk_checks: true, ..d.s.clone() };
        d.ok("CREATE TABLE own (id INT PRIMARY KEY, up INT, n INT, CONSTRAINT own_ibfk_1 FOREIGN KEY (up) REFERENCES own (id))");
        d.ok("INSERT INTO own VALUES (1,1,1)");
        for sql in ["DELETE FROM own", "UPDATE own SET id = 5, up = 5", "UPDATE own SET id = 5, up = NULL"] {
            assert!(d.err(sql).starts_with("Cannot delete or update a parent row"), "{}", sql);
        }
        // (The key's index before the one it refers to: MySQL 9 takes the row.)
        d.ok("CREATE TABLE early (id INT PRIMARY KEY, a INT, b INT, UNIQUE KEY (b), UNIQUE KEY (a), FOREIGN KEY (b) REFERENCES early (a))");
        d.ok("INSERT INTO early VALUES (1,1,1)");
        assert!(d.err("DELETE FROM early").starts_with("Cannot delete or update a parent row"));
        d.ok("UPDATE early SET b = NULL");
        d.ok("UPDATE early SET b = a");
        assert!(d.err("UPDATE early SET a = 5, b = 5").starts_with("Cannot delete or update a parent row"));
        d.run_as("INSERT INTO own VALUES (2,77,1)", &off).unwrap();
        d.ok("ALTER TABLE own ADD COLUMN z INT FIRST");
        assert!(d.err("ALTER TABLE own ADD FOREIGN KEY (up) REFERENCES own (id)").contains("foreign key constraint fails"));
        d.ok("ALTER TABLE own RENAME TO mine");
        assert_eq!(d.cat().tables["app.mine"].foreign_keys[0].name.as_deref(), Some("mine_ibfk_1"));
    }

    /// The same of a table copied in pieces, while a table that refers to it
    /// is altered or copied too.
    #[test]
    fn they_follow_a_copy_in_pieces() {
        for kid_first in [false, true] {
            let d = tables();
            let start = |sql: &str| {
                crate::alter::TEST_CHUNK_ROWS.with(|c| c.set(1));
                let r = execute(&Db::stmt(sql), sql, &d.cat(), &d, &mut crate::eval::Ctx::new(NOW, 42), &d.s);
                crate::alter::TEST_CHUNK_ROWS.with(|c| c.set(0));
                let (b, o) = r.unwrap();
                d.apply(&b);
                assert_eq!(o.note.as_deref(), Some(crate::alter::COPYING), "{}", sql);
            };
            let kid = "ALTER TABLE c MODIFY y INT AFTER id";
            if kid_first {
                start(kid);
            }
            start("ALTER TABLE p RENAME COLUMN id TO nid, RENAME COLUMN b TO nb, ADD COLUMN z INT FIRST");
            if !kid_first {
                start(kid);
            }
            d.ok("CREATE TABLE late (id INT PRIMARY KEY, q INT, FOREIGN KEY (q) REFERENCES p (id))");
            assert_eq!(refs(&d, "app.c"), "p(ID) p(a,b)");
            for _ in 0..100 {
                crate::alter::TEST_CHUNK_ROWS.with(|c| c.set(1));
                let step = crate::alter::step(&d.cat(), &d);
                crate::alter::TEST_CHUNK_ROWS.with(|c| c.set(0));
                let Some(step) = step else { break };
                let (b, o) = step.outcome();
                assert!(o.note.as_deref().and_then(crate::alter::ended).is_none_or(|e| e.1.is_none()), "{:?}", o);
                d.apply(&b);
            }
            assert!(crate::alter::copying(&d).is_empty());
            assert_eq!((refs(&d, "app.c").as_str(), refs(&d, "app.late").as_str(), refs(&d, "other.o").as_str()), ("p(nid) p(a,nb)", "p(nid)", "app.p(nid)"));
            assert_eq!(d.q("SELECT * FROM c JOIN p ON p.nid = c.pid ORDER BY 1"), "1|1|1|1|NULL|1|1|1, 2|2|2|NULL|NULL|2|2|2");
            assert!(d.err("INSERT INTO late VALUES (1,77)").contains("foreign key constraint fails"));
        }
    }

    #[test]
    fn only_the_names_change() {
        let names = [("id".to_string(), "x`y".to_string())];
        let sql = "CREATE TABLE c (`references` INT COMMENT 'REFERENCES p (id)', id INT, KEY (id), FOREIGN KEY (id) REFERENCES p (`ID`, v) ON DELETE CASCADE, FOREIGN KEY (id) REFERENCES z.p (id), FOREIGN KEY (id) REFERENCES `app`.`p` ( id ) /* id */)";
        assert_eq!(super::rewrite(sql, "app", "app.p", &names).unwrap(), sql.replace("(`ID`, v)", "(`x``y`, v)").replace("( id )", "( `x``y` )"));
    }
}
