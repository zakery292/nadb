//! What a query asks about a column or an expression, not of its rows:
//! DEFAULT(c), CHARSET(e), COLLATION(e) and COERCIBILITY(e). Answered once
//! the tables are known, before any row is read.

use super::{date_kind, is_bool, is_json, locate, map_funcs, map_select, num_kind, resolve_sources, value_lit, walk, Sources};
use crate::ast::{Default as Dflt, Expr, Lit, SelItem, Select};
use crate::catalog::{default_collation, Catalog, ColDef};
use crate::eval::Ctx;
use crate::exec::Session;
use crate::value::{Kind, Value};

pub(crate) const DEFAULT: &str = "default";

pub(crate) fn of_text(name: &str) -> bool {
    matches!(name, "charset" | "collation" | "coercibility")
}

fn asks(e: &Expr) -> bool {
    let mut any = false;
    walk(e, &mut |x| any |= matches!(x, Expr::Func(n, a) if n == DEFAULT && a.len() == 1 || of_text(n)));
    any
}

/// CHARSET(@@x) and the like: a setting's text is of MySQL's own kind, as
/// USER() is, not a constant of the statement.
pub(super) fn of_settings(e: &Expr, s: &Session) -> Expr {
    map_funcs(e, &|n, a| {
        of_text(n).then(|| {
            let of = |n: &str| crate::session::variable(n, s).or_else(|| super::system_variable(n));
            Expr::Func(n.into(), a.iter().map(|x| super::map_cols(x, &mut |_, n| (n.starts_with("@@") && matches!(of(n), Some(Value::Text(_)))).then(|| Expr::Func("user".into(), Vec::new())))).collect())
        })
    })
}

/// DEFAULT(c) is of its column's type.
pub(crate) fn column(e: &Expr) -> &Expr {
    match e {
        Expr::Func(n, a) if n == DEFAULT && !a.is_empty() => &a[0],
        e => e,
    }
}

/// `e` with its questions answered (DEFAULT(c) keeps its column beside the
/// value, for its type).
pub(crate) fn answered(e: &Expr, sources: &Sources, cat: &Catalog, ctx: &mut Ctx, s: &Session) -> Result<Expr, String> {
    if !asks(e) {
        return Ok(e.clone());
    }
    let (mut wrong, ctx) = (None, std::cell::RefCell::new(ctx));
    let failed = std::cell::RefCell::new(&mut wrong);
    let done = map_funcs(e, &|n, a| match (n, a) {
        (DEFAULT, [Expr::Col(q, c)]) => {
            // (A name that is not there is told of with the others.)
            let (i, at) = locate(sources, q.as_deref(), c)?;
            if sources[i].db == super::DERIVED_DB {
                failed.borrow_mut().get_or_insert(format!("DEFAULT({}) of a derived table is not supported yet", c));
                return None;
            }
            match default_of(&sources[i].def.columns[at], &mut ctx.borrow_mut()) {
                Ok(v) => Some(Expr::Func(DEFAULT.into(), vec![a[0].clone(), value_lit(&v)])),
                Err(x) => {
                    failed.borrow_mut().get_or_insert(x);
                    None
                }
            }
        }
        (n, [x]) if of_text(n) => {
            let mut unknown = false;
            walk(x, &mut |y| unknown |= matches!(y, Expr::Col(q, c) if !c.starts_with('@') && locate(sources, q.as_deref(), c).is_none()));
            if unknown {
                return Some(x.clone());
            }
            // (A JSON column is of no character set; what is made of it is.)
            let json = matches!(x, Expr::Col(q, c) if locate(sources, q.as_deref(), c).is_some_and(|(i, c)| sources[i].def.columns[c].kind == Kind::Json));
            match collation(x, &Around { sources, cat, s }).map(|c| if json { Coll { name: "binary".into(), ..c } } else { c }) {
                Some(c) => Some(match n {
                    "charset" => Expr::Lit(Lit::Str(charset_of(&c.name).into())),
                    "collation" => Expr::Lit(Lit::Str(c.name)),
                    _ => Expr::Lit(Lit::Num(c.level.to_string())),
                }),
                None => {
                    failed.borrow_mut().get_or_insert(format!("{}() of this expression is not supported yet", n.to_uppercase()));
                    None
                }
            }
        }
        _ => None,
    });
    wrong.map_or(Ok(done), Err)
}

/// All of a SELECT's own expressions, or None if it asks nothing.
pub(super) fn select(sel: &Select, sources: &Sources, cat: &Catalog, ctx: &mut Ctx, s: &Session) -> Result<Option<Select>, String> {
    if !super::select_exprs(sel).into_iter().any(asks) {
        return Ok(None);
    }
    let mut wrong = None;
    let mut one = |e: &Expr| answered(e, sources, cat, ctx, s).unwrap_or_else(|x| {
        wrong.get_or_insert(x);
        e.clone()
    });
    let mut b = map_select(sel, &mut one);
    b.group_by = b.group_by.iter().map(&mut one).collect();
    wrong.map_or(Ok(Some(b)), Err)
}

/// The same of what the tables are joined by.
pub(super) fn ons(sources: &mut Sources, cat: &Catalog, ctx: &mut Ctx, s: &Session) -> Result<(), String> {
    let all = |x: &super::Source| x.on.iter().chain(x.groups.iter().filter_map(|g| g.on.as_ref())).chain(&x.narrow).any(asks);
    if !sources.iter().any(all) {
        return Ok(());
    }
    for i in 0..sources.len() {
        let on = sources[i].on.as_ref().map(|e| answered(e, sources, cat, ctx, s)).transpose()?;
        let groups = sources[i].groups.iter().map(|g| g.on.as_ref().map(|e| answered(e, sources, cat, ctx, s)).transpose()).collect::<Result<Vec<_>, _>>()?;
        let narrow = sources[i].narrow.iter().map(|e| answered(e, sources, cat, ctx, s)).collect::<Result<Vec<_>, _>>()?;
        let x = &mut sources.list[i];
        (x.on, x.narrow) = (on, narrow);
        x.groups.iter_mut().zip(groups).for_each(|(g, on)| g.on = on);
    }
    Ok(())
}

/// DEFAULT(c) in the values of an INSERT: the value itself.
pub(crate) fn of_table<'a>(e: &'a Expr, t: &crate::catalog::TableDef, ctx: &mut Ctx) -> Result<std::borrow::Cow<'a, Expr>, String> {
    if matches!(e, Expr::Lit(_)) || !asks(e) {
        return Ok(std::borrow::Cow::Borrowed(e));
    }
    let short = t.name.rsplit('.').next().unwrap_or(&t.name);
    let (mut wrong, ctx) = (None, std::cell::RefCell::new(ctx));
    let failed = std::cell::RefCell::new(&mut wrong);
    let done = map_funcs(e, &|n, a| {
        let (DEFAULT, [Expr::Col(q, c)]) = (n, a) else { return None };
        let v = match t.column(c).filter(|_| q.as_ref().is_none_or(|q| q.eq_ignore_ascii_case(short))) {
            Some(i) => default_of(&t.columns[i], &mut ctx.borrow_mut()).map(|v| (v, &t.columns[i].kind)),
            None => Err(super::unknown_column(q.as_deref(), c, "field list")),
        };
        match v {
            // (So that DEFAULT(d) + 0 reads a date.)
            Ok((v, k)) => Some(match k {
                Kind::Date | Kind::DateTime { .. } | Kind::Time { .. } => Expr::Cast { e: Box::new(value_lit(&v)), ty: crate::value::type_name(k) },
                _ => value_lit(&v),
            }),
            Err(x) => {
                failed.borrow_mut().get_or_insert(x);
                None
            }
        }
    });
    wrong.map_or(Ok(std::borrow::Cow::Owned(done)), Err)
}

/// What MySQL's DEFAULT(c) gives: of a column whose default is the time,
/// NULL or the zero date.
fn default_of(c: &ColDef, ctx: &mut Ctx) -> Result<Value, String> {
    match &c.default {
        Some(Dflt::Value(_)) => crate::exec::default_value(c, ctx),
        Some(Dflt::Expr(_)) => Err("DEFAULT function cannot be used with default value expressions".into()),
        _ if c.auto_increment => Ok(Value::Int(0)),
        Some(Dflt::Keyword(..)) if !c.nullable => match c.kind {
            Kind::DateTime { fsp } => Ok(Value::Text(format!("0000-00-00 00:00:00{}{}", if fsp > 0 { "." } else { "" }, "0".repeat(fsp.into())))),
            _ => Err(format!("DEFAULT({}) is not supported yet", c.name)),
        },
        Some(Dflt::Keyword(..)) => Ok(Value::Null),
        None if c.nullable && c.generated.is_none() => Ok(Value::Null),
        _ => Err(format!("Field '{}' doesn't have a default value", c.name)),
    }
}

struct Around<'a> {
    sources: &'a Sources,
    cat: &'a Catalog,
    s: &'a Session,
}

/// A collation, how strongly it is meant (0: COLLATE, 1: none, 2: a
/// column's, 3: the server's, 4: a literal's, 5: a number's, 6: NULL's), and
/// whether the text is certainly ASCII.
#[derive(Clone, Debug)]
struct Coll {
    name: String,
    level: u8,
    ascii: bool,
}

fn charset_of(collation: &str) -> &str {
    collation.split('_').next().unwrap_or(collation)
}

fn made(name: &str, level: u8, ascii: bool) -> Option<Coll> {
    Some(Coll { name: name.into(), level, ascii })
}

/// (The connection's: SET NAMES ... COLLATE is not kept.)
fn own(level: u8, ascii: bool) -> Option<Coll> {
    made("utf8mb4_0900_ai_ci", level, ascii)
}

/// Is every text of `a` one of `b`'s character set?
fn holds(a: &Coll, b: &Coll) -> bool {
    let (x, y) = (charset_of(&a.name), charset_of(&b.name));
    let wide = |c: &str| matches!(c, "utf8mb4" | "utf8mb3" | "ucs2" | "utf16" | "utf16le" | "utf32");
    let nearer = a.level < b.level;
    let level = a.level == b.level;
    wide(x) && (nearer || level && (!wide(y) || (x, y) == ("utf8mb4", "utf8mb3"))) || b.ascii && (nearer || level && !a.ascii)
}

/// Two texts put together, as MySQL's DTCollation::aggregate.
fn both(a: Coll, b: Coll) -> Option<Coll> {
    let ascii = a.ascii && b.ascii;
    let (x, y) = (charset_of(&a.name), charset_of(&b.name));
    let bin = |c: &Coll| c.name.ends_with("_bin");
    let won = if x != y {
        if x == "binary" {
            if a.level <= b.level { a } else { b }
        } else if y == "binary" {
            if b.level <= a.level { b } else { a }
        } else if holds(&a, &b) || a.level < b.level && b.level >= 3 {
            a
        } else if holds(&b, &a) || b.level < a.level && a.level >= 3 {
            b
        } else {
            return None;
        }
    } else if a.level != b.level {
        if a.level < b.level { a } else { b }
    } else if a.name == b.name || bin(&a) {
        a
    } else if a.level == 0 {
        return None;
    } else if bin(&b) {
        b
    } else {
        Coll { name: format!("{}_bin", x), level: 1, ascii }
    };
    Some(Coll { ascii, ..won })
}

/// None: not known here.
fn collation(e: &Expr, at: &Around) -> Option<Coll> {
    let on = |x: &Expr| collation(x, at);
    // A number or a date among texts is written as one.
    let text = |x: &Expr| on(x).and_then(|c| if c.level == 5 { own(4, true) } else { Some(c) });
    let all = |list: &mut dyn Iterator<Item = &Expr>| -> Option<Coll> {
        let mut got = text(list.next()?)?;
        for x in list {
            got = both(got, text(x)?)?;
        }
        Some(got)
    };
    // One of several values: a number if all are.
    let one_of = |list: &[&Expr]| -> Option<Coll> {
        let known = list.iter().map(|x| on(x)).collect::<Option<Vec<_>>>()?;
        match known.iter().filter(|c| c.level != 6).map(|c| c.level == 5).reduce(|a, b| a && b) {
            None => made("binary", 6, true),
            Some(true) => made("binary", 5, true),
            _ => all(&mut list.iter().copied()),
        }
    };
    let system = |level| made("utf8mb3_general_ci", level, true);
    let binary = |level| made("binary", level, false);
    match e {
        Expr::Lit(Lit::Null) => return made("binary", 6, true),
        Expr::Lit(Lit::Str(t)) => return own(4, t.is_ascii()),
        Expr::Lit(Lit::Bool(_)) => return binary(5),
        Expr::Lit(Lit::Num(_)) if crate::binfn::is_hex(e) => return binary(4),
        Expr::Lit(Lit::Num(n)) => return binary(if n.starts_with("0x") || n.starts_with("0X") { 4 } else { 5 }),
        Expr::Col(None, n) if n.starts_with("@@") => {
            return match super::system_variable(n)? {
                Value::Text(_) => system(3),
                Value::Int(_) | Value::UInt(_) => binary(5),
                _ => None,
            }
        }
        // (A variable keeps the collation it was given: not known.)
        Expr::Col(_, n) if n.starts_with('@') => return None,
        Expr::Col(q, n) => {
            let (i, c) = locate(at.sources, q.as_deref(), n)?;
            let t = &at.sources[i].def;
            return match t.columns[c].kind {
                Kind::Text { .. } => {
                    let shown = at.cat.create_sql.contains_key(&t.name).then(|| crate::describe::columns(at.cat, t).0)?;
                    let name = shown.into_iter().nth(c)?.collation?;
                    let ascii = charset_of(&name) == "ascii";
                    made(&name, 2, ascii)
                }
                Kind::Bytes { .. } => binary(2),
                Kind::Json => made("utf8mb4_bin", 2, false),
                _ => binary(5),
            };
        }
        Expr::Subquery(q) => {
            let [SelItem::Expr(x, _)] = q.items.as_slice() else { return None };
            if !q.union.is_empty() {
                return None;
            }
            let own;
            let sources = match &q.from {
                Some(f) => {
                    own = resolve_sources(f, &q.joins, at.cat, at.s).ok()?;
                    &own
                }
                None => at.sources,
            };
            return collation(x, &Around { sources, ..*at });
        }
        Expr::Exists(_) => return binary(5),
        Expr::Json { unquote, .. } => return made("utf8mb4_bin", if *unquote { 4 } else { 2 }, false),
        Expr::Cast { ty, .. } => {
            let cs = ty.strip_prefix("using ").or_else(|| ty.split_once("character set ").map(|x| x.1)).or_else(|| ty.split_once("charset ").map(|x| x.1));
            let word = ty.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("");
            return match (cs, word) {
                (Some(cs), _) if cs.trim().chars().all(|c| c.is_ascii_alphanumeric()) && crate::value::known_charset(cs.trim()) => made(&default_collation(cs.trim()), 2, cs.trim() == "ascii"),
                (Some(_), _) => None,
                (None, "char") if !ty.contains("binary") => own(2, false),
                (None, "binary") => binary(2),
                (None, "json") => made("utf8mb4_bin", 2, false),
                (None, "nchar" | "char") => None,
                _ => binary(5),
            };
        }
        Expr::Case { arms, otherwise, .. } => return one_of(&arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).collect::<Vec<_>>()),
        _ => {}
    }
    if let Expr::Func(n, a) = e {
        let args: Vec<&Expr> = a.iter().collect();
        match (n.as_str(), args.as_slice()) {
            ("collate", [x, Expr::Lit(Lit::Str(c))]) => return on(x).and_then(|x| made(&c.to_ascii_lowercase(), 0, x.ascii)),
            (super::window::OVER, [x, ..]) => return on(x),
            ("lag" | "lead" | "first_value" | "last_value" | "nth_value", [x]) | ("lag" | "lead" | "nth_value", [x, _]) => return on(x),
            // (MySQL's own oddity.)
            ("min" | "max", [x]) if date_kind(x, at.sources).is_some() => return made("latin1_swedish_ci", 5, true),
            ("min" | "max" | "any_value", [x]) | ("nullif", [x, _]) => return on(x),
            ("if", [_, x, y]) => return one_of(&[x, y]),
            ("ifnull" | "coalesce" | "greatest" | "least", list) => return one_of(list),
            (DEFAULT, [x, ..]) => return on(x),
            ("database" | "schema" | "user" | "current_user" | "session_user" | "system_user" | "version", []) => return system(3),
            ("uuid", []) => return system(4),
            (x, [_]) if x != "coercibility" && of_text(x) => return system(4),
            ("json_value", [_, _]) => return made("utf8mb4_0900_bin", 4, false),
            ("json_quote" | "json_unquote" | "json_type" | "json_pretty", _) => return made("utf8mb4_bin", 4, false),
            (x, _) if crate::funcs::bytes_kind(x).is_some() => return binary(4),
            // (Dates of dates are told below.)
            ("date_add" | "date_sub", _) if date_kind(e, at.sources).is_none() => return own(4, true),
            ("field" | "find_in_set" | "strcmp" | "instr" | "locate" | "position", _) => return None,
            _ => {}
        }
    }
    if is_json(e, at.sources) {
        return made("utf8mb4_bin", 2, false);
    }
    if is_bool(e) || num_kind(e, at.sources).is_some() || date_kind(e, at.sources).is_some() {
        return binary(5);
    }
    let Expr::Func(n, a) = e else { return None };
    match (n.as_str(), a.as_slice()) {
        ("concat" | "concat_ws", list) if !list.is_empty() => all(&mut list.iter()),
        ("elt" | "make_set" | "export_set", [_, list @ ..]) if n != "export_set" || list.len() == 2 => all(&mut list.iter()),
        ("group_concat", [x]) => text(x),
        ("upper" | "ucase" | "lower" | "lcase" | "left" | "right" | "substring" | "substr" | "mid" | "substring_index" | "ltrim" | "rtrim" | "lpad" | "rpad" | "repeat" | "reverse" | "replace" | "insert" | "soundex" | "quote", [x, ..]) => text(x),
        ("trim", [x]) => text(x),
        ("regexp_replace" | "regexp_substr", [x, y, ..]) => both(text(x)?, text(y)?),
        ("date_format" | "time_format", [_, f]) | ("from_unixtime", [_, f]) => text(f).and_then(|c| own(c.level, false)),
        ("hex" | "md5" | "sha" | "sha1" | "sha2" | "dayname" | "monthname" | "format" | "bin" | "oct" | "conv" | "space" | "inet_ntoa" | "inet6_ntoa" | "to_base64" | "bin_to_uuid", _) => own(4, true),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;

    #[test]
    fn default_of_a_column() {
        let d = Db::new();
        d.ok("CREATE TABLE d (id INT AUTO_INCREMENT PRIMARY KEY, a INT NOT NULL DEFAULT 7, b VARCHAR(9) DEFAULT 'zz', c DATETIME DEFAULT CURRENT_TIMESTAMP, d DATE DEFAULT '2020-01-02', e ENUM('x','y') NOT NULL, f INT NOT NULL, ts TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP, x INT DEFAULT (1+1))");
        d.ok("INSERT INTO d (a, b, e, f) VALUES (1, 'x', 'y', 3), (2, 'y', 'x', 4)");
        assert_eq!(d.q("SELECT DEFAULT(id), DEFAULT(a), DEFAULT(b), DEFAULT(c), DEFAULT(d), DEFAULT(d) + 0, DEFAULT(ts) FROM d WHERE a = DEFAULT(d.a) - 6"), "0|7|zz|NULL|2020-01-02|20200102|0000-00-00 00:00:00");
        assert_eq!(d.q("SELECT x.a, DEFAULT(y.b) FROM d x JOIN d y ON y.a = DEFAULT(x.a) - 6 ORDER BY 1"), "1|zz, 2|zz");
        for (q, e) in [("SELECT DEFAULT(e) FROM d", "Field 'e' doesn't have"), ("SELECT DEFAULT(x) FROM d", "cannot be used with default value expressions"), ("SELECT DEFAULT(nope) FROM d", "Unknown column 'nope'")] {
            assert!(d.q(q).contains(e), "{} {}", q, d.q(q));
        }
        d.ok("INSERT INTO d (f, e, a) VALUES (DEFAULT(a), 'x', DEFAULT(a) * 2)");
        d.ok("UPDATE d SET b = CONCAT(DEFAULT(b), '!'), a = DEFAULT(a) + a WHERE id = 1");
        d.ok("INSERT INTO d (id, e, f) VALUES (2, 'x', 1) ON DUPLICATE KEY UPDATE a = DEFAULT(a) + f, b = DEFAULT(b)");
        d.ok("DELETE FROM d WHERE a = DEFAULT(a) * 3");
        assert_eq!(d.q("SELECT id, a, b, f FROM d ORDER BY id"), "1|8|zz!|3, 2|11|zz|4, 3|14|zz|7");
        assert!(d.err("UPDATE d SET f = DEFAULT").contains("Field 'f' doesn't have"));
        assert!(d.q("SELECT DEFAULT(a) FROM (SELECT a FROM d LIMIT 1) z").contains("not supported yet"));
        assert!(d.err("INSERT INTO d (f, e) VALUES (DEFAULT(f), 'x')").contains("Field 'f' doesn't have"));
    }

    #[test]
    fn collations_and_their_strength() {
        let d = Db::new();
        d.ok("CREATE TABLE c (id INT PRIMARY KEY, a VARCHAR(9), g VARCHAR(9) COLLATE utf8mb4_general_ci, b VARCHAR(9) COLLATE utf8mb4_bin, l VARCHAR(9) CHARACTER SET latin1, m VARCHAR(9) CHARACTER SET utf8mb3, y VARBINARY(9), j JSON, d DATE)");
        d.ok("INSERT INTO c VALUES (1, 'a', 'a', 'a', 'a', 'a', 'a', '{}', '2020-01-01')");
        for (e, want) in [
            ("a", "utf8mb4 utf8mb4_0900_ai_ci 2"), ("l", "latin1 latin1_swedish_ci 2"), ("y", "binary binary 2"), ("id", "binary binary 5"), ("d", "binary binary 5"), ("j", "binary binary 2"), ("CONCAT(j, a)", "utf8mb4 utf8mb4_bin 2"), ("@@sql_mode", "utf8mb3 utf8mb3_general_ci 3"), ("@@autocommit", "binary binary 5"),
            ("NULL", "binary binary 6"), ("X'41'", "binary binary 4"), ("a COLLATE utf8mb4_bin", "utf8mb4 utf8mb4_bin 0"), ("CONCAT(a, g)", "utf8mb4 utf8mb4_bin 1"), ("CONCAT(a, b)", "utf8mb4 utf8mb4_bin 2"),
            ("CONCAT(l, 'a')", "latin1 latin1_swedish_ci 2"), ("CONCAT(l, m)", "utf8mb3 utf8mb3_general_ci 2"), ("CONCAT(a, y)", "binary binary 2"), ("CONCAT(1, 2)", "utf8mb4 utf8mb4_0900_ai_ci 4"), ("CONCAT(USER(), a)", "utf8mb4 utf8mb4_0900_ai_ci 2"),
            ("USER()", "utf8mb3 utf8mb3_general_ci 3"), ("IFNULL(id, 'a')", "utf8mb4 utf8mb4_0900_ai_ci 4"), ("COALESCE(id, 1)", "binary binary 5"), ("CAST(id AS CHAR)", "utf8mb4 utf8mb4_0900_ai_ci 2"), ("CONVERT('a' USING latin1)", "latin1 latin1_swedish_ci 2"),
            ("j->>'$.a'", "utf8mb4 utf8mb4_bin 4"), ("(SELECT g)", "utf8mb4 utf8mb4_general_ci 2"), ("MD5(g)", "utf8mb4 utf8mb4_0900_ai_ci 4"), ("a = 'x'", "binary binary 5"),
        ] {
            assert_eq!(d.q(&format!("SELECT CONCAT(CHARSET({0}), ' ', COLLATION({0}), ' ', COERCIBILITY({0})) FROM c", e)), want, "{}", e);
        }
        assert!(d.q("SELECT COLLATION(@x)").contains("not supported yet"));
        assert!(crate::parse_script("SELECT COLLATION(_latin1'a')").is_err_and(|e| e.msg.contains("not supported yet")));
    }
}
