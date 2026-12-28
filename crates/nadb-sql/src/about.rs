//! What a query asks about a column or an expression, not of its rows:
//! DEFAULT(c), CHARSET(e), COLLATION(e) and COERCIBILITY(e). Answered once
//! the tables are known, before any row is read.

use super::{date_kind, is_bool, is_json, locate, map_funcs, map_select, num_kind, resolve_sources, value_lit, walk, Sources};
use crate::ast::{Default as Dflt, Expr, Lit, SelItem, Select};
use crate::catalog::{default_collation, Catalog, ColDef};
use crate::eval::Ctx;
use crate::exec::Session;
use crate::value::{Charset, Kind, TextMode, Value};

pub(crate) const DEFAULT: &str = "default";

pub(crate) fn of_text(name: &str) -> bool {
    matches!(name, "charset" | "collation" | "coercibility")
}

/// Must the collations that meet in `e` be looked at (mixes)? Not where all
/// its columns have one, that of the connection too if there is a text of
/// no column but a constant.
fn meets(e: &Expr, sources: &Sources) -> bool {
    let own = (Charset::Full, crate::rare::texts());
    let (mut seen, mut look, mut other, mut wide) = (None, false, crate::rare::names().starts_with("utf8mb3"), false);
    walk(e, &mut |x| match x {
        Expr::Lit(Lit::Str(t)) => wide |= !t.is_ascii(),
        Expr::Col(_, n) if n.starts_with('@') => other = true,
        Expr::Col(q, n) => {
            if let Some((i, c)) = locate(sources, q.as_deref(), n) {
                if let Kind::Text { mode, cs, .. } = sources[i].def.columns[c].kind {
                    look |= seen.replace((cs, mode)).is_some_and(|x| x != (cs, mode));
                }
            }
        }
        Expr::Func(n, _) if n == crate::eval::INTRODUCED || n == "collate" => look = true,
        Expr::Subquery(_) => look = true,
        Expr::Cast { ty, .. } if ty.starts_with(VARIABLE) => look = true,
        // (CONVERT(x USING latin1): bytes of its own.)
        Expr::Cast { ty, .. } if ty.contains("char") || ty.starts_with("using ") && ty != "using utf8mb4" => look = true,
        Expr::Func(..) | Expr::Cast { .. } | Expr::Keyword(..) => other = true,
        _ => {}
    });
    look || other && (own.1 != TextMode::default() || seen.is_some_and(|x| x != own)) || wide && seen.is_some_and(|x| x.0 != Charset::Full)
}

fn asks(e: &Expr) -> bool {
    let mut any = false;
    walk(e, &mut |x| any |= matches!(x, Expr::Func(n, a) if n == DEFAULT && a.len() == 1 || of_text(n)) || is_bound(x));
    any
}

/// The type that marks a bound parameter where `given` looks at it: MySQL gives
/// it the type of the others there, which only they tell.
pub const BOUND: &str = "nadb bound";

/// The type that marks a user variable's text, its collation after it: MySQL
/// compares a variable as strongly as a column. Read here, then taken off.
pub const VARIABLE: &str = "nadb variable ";

/// The text and the collation of a user variable.
fn variable(e: &Expr) -> Option<(&Expr, &str)> {
    let Expr::Cast { e, ty } = e else { return None };
    Some((e, ty.strip_prefix(VARIABLE)?))
}

/// `e` with its user variables as what is left of them once the collations of
/// what is compared are known: their text, marked where it still matters (it
/// has letters, and is not of the connection's collation).
fn bare(e: &Expr) -> Expr {
    super::map_all(e, &|x| {
        let (t, c) = variable(x)?;
        let plain = matches!(t, Expr::Lit(Lit::Str(t)) if t.bytes().all(|b| b.is_ascii_digit() || b"-:.+/".contains(&b)));
        Some(if matches!(t, Expr::Lit(Lit::Null)) || plain || TextMode::from_collation(c) == crate::rare::texts() { t.clone() } else { Expr::Func(crate::eval::OF_COLLATION.into(), vec![t.clone(), Expr::Lit(Lit::Str(c.into()))]) })
    })
}

/// What a front end puts around the value of the user variable `name`, so
/// that a title has the name: `/*nadb @x*/'a'/*nadb*/`.
pub fn titled(name: &str, value: &str) -> String {
    if name.bytes().all(|b| b.is_ascii_alphanumeric() || b"@_$.".contains(&b)) { format!("{}{}*/{}{}", OPENS, name, value, CLOSES) } else { value.to_string() }
}

const OPENS: &str = "/*nadb ";
const CLOSES: &str = "/*nadb*/";

/// Where the title begins of what begins at `from`: with the name of a
/// variable, if one stands first.
pub(crate) fn title_from(src: &str, from: usize) -> usize {
    let name = |i: &usize| src[*i..from].strip_suffix("*/").is_some_and(|t| !t.contains("*/"));
    src[..from].rfind(OPENS).filter(name).unwrap_or(from)
}

/// A title as it was written: with the names of its variables.
pub(crate) fn as_written(t: String) -> String {
    let (mut out, mut rest) = (String::new(), t.as_str());
    while let Some((head, tail)) = rest.split_once(OPENS) {
        let Some((name, more)) = tail.split_once("*/") else { break };
        out.push_str(head);
        out.push_str(name);
        // (The last one's end is after the last word of the title.)
        rest = more.split_once(CLOSES).map_or("", |x| x.1);
    }
    out + rest
}

fn has_variable(e: &Expr) -> bool {
    let mut any = false;
    walk(e, &mut |x| any |= variable(x).is_some());
    any
}

fn is_bound(e: &Expr) -> bool {
    matches!(e, Expr::Cast { ty, .. } if ty == BOUND)
}

/// GREATEST(a, ?) and ADDTIME(?, t) with their parameters as MySQL 8.0 takes
/// them: of the others' type, a TIME(6). (A text of digits among numbers is a number: '10' is above 9.)
fn given(n: &str, a: &[Expr], sources: &Sources) -> Option<Expr> {
    if !a.iter().any(is_bound) {
        return None;
    }
    // (A TIME(6); of a date with a time the sum is made first.)
    if let ("addtime" | "subtime", [Expr::Cast { e, .. }, y]) = (n, a) {
        let time = |e: Box<Expr>| Expr::Cast { e, ty: "time(6)".into() };
        let sum = |x: Expr| Expr::Func(n.into(), vec![x, y.clone()]);
        let dated = matches!(&**e, Expr::Lit(Lit::Str(t)) if t.len() > 10 && t.as_bytes()[4] == b'-');
        return Some(if dated { time(Box::new(sum((**e).clone()))) } else { sum(time(e.clone())) });
    }
    let others: Vec<&Expr> = a.iter().filter(|x| !is_bound(x) && !matches!(x, Expr::Lit(Lit::Null))).collect();
    let dates: Vec<_> = others.iter().filter_map(|x| date_kind(x, sources)).collect();
    let numbers: Vec<_> = others.iter().filter_map(|x| super::num_kind(x, sources)).collect();
    let to = |e: &Expr, ty: &str| Expr::Cast { e: Box::new(e.clone()), ty: ty.into() };
    let scale = numbers.iter().filter_map(|k| if let Kind::Dec { scale, .. } = k { Some(*scale) } else { None }).max();
    let float = numbers.iter().any(|k| matches!(k, Kind::Float { .. }));
    let one = |x: &Expr| -> Expr {
        if matches!(x, Expr::Lit(Lit::Null)) || others.is_empty() {
            return x.clone();
        }
        if dates.len() == others.len() {
            return to(x, if dates.iter().all(|k| matches!(k, Kind::Time { .. })) { "time(6)" } else { "datetime(6)" });
        }
        if numbers.len() != others.len() {
            return x.clone();
        }
        let double = float || scale.is_some() && others.len() == 1;
        match x {
            Expr::Lit(Lit::Str(t)) if t.trim().parse::<i64>().is_ok() && !double => to(x, "signed"),
            Expr::Lit(Lit::Str(t)) if t.trim().parse::<u64>().is_ok() && !double => to(x, "unsigned"),
            Expr::Lit(Lit::Str(t)) if float || crate::value::float_text(t.trim()).is_some() => to(x, "double"),
            Expr::Lit(Lit::Str(_)) => match scale {
                Some(s) => to(x, &format!("decimal(65,{})", if others.len() == 1 { 30 } else { s })),
                None => to(x, "signed"),
            },
            Expr::Lit(Lit::Num(n)) if double || n.contains(['.', 'e', 'E']) => to(x, "double"),
            Expr::Unary(_, y) if matches!(&**y, Expr::Lit(Lit::Num(n)) if double || n.contains(['.', 'e', 'E'])) => to(x, "double"),
            _ => x.clone(),
        }
    };
    Some(Expr::Func(n.into(), a.iter().map(|x| match x {
        Expr::Cast { e, .. } if is_bound(x) => one(e),
        x => x.clone(),
    }).collect()))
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
        return if meets(e, sources) { mixes(e, &Around { sources, cat, s }) } else { Ok(e.clone()) };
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
        (n, a) => given(n, a, sources),
    });
    if wrong.is_none() && meets(&done, sources) {
        return mixes(&done, &Around { sources, cat, s });
    }
    wrong.map_or(Ok(done), Err)
}

/// All of a SELECT's own expressions, or None if it asks nothing.
pub(super) fn select(sel: &Select, sources: &Sources, cat: &Catalog, ctx: &mut Ctx, s: &Session) -> Result<Option<Select>, String> {
    if !super::select_exprs(sel).into_iter().any(|e| asks(e) || meets(e, sources)) {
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
    let all = |x: &super::Source| x.on.iter().chain(x.groups.iter().filter_map(|g| g.on.as_ref())).chain(&x.narrow).any(|e| asks(e) || meets(e, sources));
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
    if matches!(e, Expr::Lit(_)) {
        return Ok(std::borrow::Cow::Borrowed(e));
    }
    if has_variable(e) {
        return of_table(&bare(e), t, ctx).map(|e| std::borrow::Cow::Owned(e.into_owned()));
    }
    if !asks(e) {
        return Ok(std::borrow::Cow::Borrowed(e));
    }
    let short = t.name.rsplit('.').next().unwrap_or(&t.name);
    let (mut wrong, ctx) = (None, std::cell::RefCell::new(ctx));
    let failed = std::cell::RefCell::new(&mut wrong);
    let done = map_funcs(e, &|n, a| {
        let (DEFAULT, [Expr::Col(q, c)]) = (n, a) else {
            return if a.iter().any(is_bound) { given(n, a, &super::one_source(&std::sync::Arc::new(t.clone()))) } else { None };
        };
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

/// The collation of a column of texts, where its type tells it.
pub fn named(mode: TextMode, cs: Charset) -> Option<String> {
    Some(match cs {
        Charset::Full => mode.collation().into(),
        Charset::Latin1 => if mode.cased() { "latin1_bin" } else { "latin1_swedish_ci" }.into(),
        Charset::Ascii => if mode.cased() { "ascii_bin" } else { "ascii_general_ci" }.into(),
        Charset::Mb3 => mode.collation().replace("utf8mb4", "utf8mb3"),
        _ => return None,
    })
}

/// The connection's.
fn own(level: u8, ascii: bool) -> Option<Coll> {
    made(crate::rare::names(), level, ascii)
}

/// Is every text of `a` one of `b`'s character set?
fn holds(a: &Coll, b: &Coll) -> bool {
    let (x, y) = (charset_of(&a.name), charset_of(&b.name));
    let wide = |c: &str| matches!(c, "utf8mb4" | "utf8mb3" | "ucs2" | "utf16" | "utf16le" | "utf32");
    let nearer = a.level < b.level;
    let level = a.level == b.level;
    wide(x) && (nearer || level && (!wide(y) || (x, y) == ("utf8mb4", "utf8mb3"))) || b.ascii && (nearer || level && !a.ascii && !wide(y))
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
    } else if a.level == 0 && b.level == 0 && a.name != b.name {
        return None;
    } else if a.level != b.level {
        if a.level < b.level { a } else { b }
    } else if a.name == b.name || bin(&a) && !bin(&b) {
        a
    } else if bin(&b) && !bin(&a) {
        b
    } else {
        Coll { name: format!("{}_bin", x), level: 1, ascii }
    };
    Some(Coll { ascii, ..won })
}

const LEVELS: [&str; 7] = ["EXPLICIT", "NONE", "IMPLICIT", "SYSCONST", "COERCIBLE", "NUMERIC", "IGNORABLE"];

/// The collation a comparison of `args` follows: MySQL's error if none can,
/// None if it is not one of texts or not known here.
fn meet(args: &[&Expr], op: &str, at: &Around) -> Result<Option<Coll>, String> {
    let mut colls = Vec::new();
    let mut none = None;
    for x in args {
        match collation(x, at) {
            Some(c) if c.level == 6 => none = Some((*x, c)),
            Some(c) if c.level != 5 && !is_json(x, at.sources) => colls.push((*x, c)),
            _ => return Ok(None),
        }
    }
    // (What has no collation is refused next to NULL too.)
    if colls.len() == 1 && colls[0].1.level == 1 {
        colls.extend(none);
    }
    let illegal = || {
        let told = |c: &Coll| format!("({},{})", c.name, LEVELS[usize::from(c.level.min(6))]);
        Err(match colls.as_slice() {
            [(_, a), (_, b)] => format!("Illegal mix of collations {} and {} for operation '{}'", told(a), told(b), op),
            [(_, a), (_, b), (_, c)] => format!("Illegal mix of collations {}, {}, {} for operation '{}'", told(a), told(b), told(c), op),
            _ => format!("Illegal mix of collations for operation '{}'", op),
        })
    };
    let mut list = colls.iter().map(|x| x.1.clone());
    let Some(first) = list.next() else { return Ok(None) };
    let mut won = first;
    for c in list {
        won = match both(won, c) {
            Some(c) => c,
            None => return illegal(),
        };
    }
    if won.level == 1 && colls.len() > 1 {
        return illegal();
    }
    // What has another character set is converted, a constant if it can be.
    let to = Charset::of(charset_of(&won.name));
    for (x, c) in &colls {
        let from = charset_of(&c.name);
        if from == charset_of(&won.name) || won.name == "binary" || from == "binary" || c.ascii {
            continue;
        }
        let text = match x {
            Expr::Lit(Lit::Str(t)) => Some(t),
            Expr::Func(n, a) if n == crate::eval::INTRODUCED => if let Some(Expr::Lit(Lit::Str(t))) = a.first() { Some(t) } else { None },
            _ => None,
        };
        let fits = match text {
            Some(t) => to.first_bad(t).is_none() && Charset::of(from).first_bad(t).is_none(),
            None => matches!(to, Charset::Full | Charset::Utf16 | Charset::Utf16le | Charset::Utf32) || c.level >= 3 || from == "latin1" && matches!(to, Charset::Mb3 | Charset::Ucs2),
        };
        if !fits {
            return illegal();
        }
    }
    Ok(Some(won))
}

/// Functions of the bytes of their first argument.
const OF_BYTES: [&str; 14] = ["hex", "length", "octet_length", "bit_length", "md5", "sha", "sha1", "sha2", "crc32", "ascii", "ord", "to_base64", "compress", "aes_encrypt"];

/// A text whose bytes are not those of UTF-8, as its bytes.
fn in_charset(x: &Expr, at: &Around) -> Option<Expr> {
    let c = collation(x, at).filter(|c| matches!(charset_of(&c.name), "latin1" | "ucs2" | "utf16" | "utf16le" | "utf32") && c.level < 5)?;
    Some(Expr::Func(crate::eval::IN_CHARSET.into(), vec![x.clone(), Expr::Lit(Lit::Str(charset_of(&c.name).into()))]))
}

/// `e` with each comparison of texts under the collation MySQL compares
/// them by, where eval::mode_all would not find it; an error where they do
/// not go together.
fn mixes(e: &Expr, at: &Around) -> Result<Expr, String> {
    let ctx = Ctx { modes: super::modes_for(at.sources), ..Ctx::default() };
    let wrong = std::cell::RefCell::new(None);
    let under = |args: &[&Expr], op: &str| -> Option<Vec<Expr>> {
        let won = meet(args, op, at).unwrap_or_else(|e| {
            wrong.borrow_mut().get_or_insert(e);
            None
        });
        // (A variable is its text again: the collation is known, or is none.)
        let texts: Vec<Expr>;
        let vars = args.iter().any(|x| has_variable(x));
        let of: Vec<&Expr>;
        let args = if vars {
            texts = args.iter().map(|x| variable(x).map_or_else(|| bare(x), |v| v.0.clone())).collect();
            of = texts.iter().collect();
            of.as_slice()
        } else {
            args
        };
        let same = || vars.then(|| args.iter().map(|x| (*x).clone()).collect());
        let Some(won) = won else { return same() };
        let mode = TextMode::from_collation(&won.name);
        if crate::eval::mode_all(args, op, &ctx).is_ok_and(|m| m.unwrap_or_else(crate::rare::texts) == mode) {
            return same();
        }
        let mark = |x: &Expr| Expr::Func(crate::eval::OF_COLLATION.into(), vec![x.clone(), Expr::Lit(Lit::Str(won.name.clone()))]);
        let mut done: Vec<Expr> = args.iter().map(|x| if crate::eval::expr_mode(x, &ctx).is_some_and(|m| m != mode) { mark(x) } else { (*x).clone() }).collect();
        if crate::eval::mode_all(&done.iter().collect::<Vec<_>>(), op, &ctx) != Ok(Some(mode)) {
            done[0] = mark(args[0]);
        }
        Some(done)
    };
    // One of several texts, as it is sorted and told apart: under what MySQL
    // makes of their collations (utf8mb4_bin of two that do not go together).
    let settled = |x: &Expr, text: Expr| -> Expr {
        let several = matches!(x, Expr::Case { .. }) || matches!(x, Expr::Func(n, _) if matches!(n.as_str(), "if" | "ifnull" | "coalesce" | "greatest" | "least" | "elt" | "concat" | "concat_ws"));
        // (JSON among them is not taken as a text.)
        let mut json = false;
        walk(x, &mut |y| json |= is_json(y, at.sources));
        match (several && !json).then(|| collation(x, at)).flatten() {
            Some(c) if c.level < 5 && c.name != "binary" && crate::eval::expr_mode(&text, &ctx).unwrap_or_else(crate::rare::texts) != TextMode::from_collation(&c.name) => {
                Expr::Func(crate::eval::OF_COLLATION.into(), vec![text, Expr::Lit(Lit::Str(c.name))])
            }
            _ => text,
        }
    };
    let done = super::map_all(e, &|x| match x {
        Expr::Func(n, a) if super::is_agg(x) => {
            if let ("min" | "max", [y]) = (n.as_str(), a.as_slice()) {
                if let Some(c) = collation(y, at).filter(|c| c.level == 1) {
                    wrong.borrow_mut().get_or_insert(format!("Illegal mix of collations ({0},NONE) and ({0},NONE) for operation '{1}'", c.name, n));
                }
            }
            Some(Expr::Func(n.clone(), a.iter().map(|y| settled(y, if has_variable(y) { bare(y) } else { y.clone() })).collect()))
        }
        Expr::Binary(o, a, b) if matches!(o.as_str(), "=" | "<>" | "!=" | "<" | "<=" | ">" | ">=" | "<=>") => {
            let [a, b] = under(&[a, b], if o == "!=" { "<>" } else { o })?.try_into().ok()?;
            Some(Expr::Binary(o.clone(), Box::new(a), Box::new(b)))
        }
        Expr::In { e, list, not } => {
            let mut all = under(&std::iter::once(&**e).chain(list).collect::<Vec<_>>(), if list.len() == 1 { "=" } else { " IN " })?;
            Some(Expr::In { e: Box::new(all.remove(0)), list: all, not: *not })
        }
        Expr::Between { e, lo, hi, not } => {
            let [e, lo, hi] = under(&[e, lo, hi], "between")?.try_into().ok()?;
            Some(Expr::Between { e: Box::new(e), lo: Box::new(lo), hi: Box::new(hi), not: *not })
        }
        Expr::Like { e, pat, not } => {
            let [e, pat] = under(&[e, pat], "like")?.try_into().ok()?;
            Some(Expr::Like { e: Box::new(e), pat: Box::new(pat), not: *not })
        }
        Expr::Case { operand: Some(o), arms, otherwise } => {
            let mut all = under(&std::iter::once(&**o).chain(arms.iter().map(|(w, _)| w)).collect::<Vec<_>>(), "case")?;
            let o = all.remove(0);
            Some(Expr::Case { operand: Some(Box::new(o)), arms: all.into_iter().zip(arms).map(|(w, (_, v))| (w, v.clone())).collect(), otherwise: otherwise.clone() })
        }
        Expr::Func(n, a) if matches!((n.as_str(), a.len()), ("nullif" | "strcmp" | "find_in_set", 2)) => Some(Expr::Func(n.clone(), under(&a.iter().collect::<Vec<_>>(), n)?)),
        // (Of their two texts; what follows is told apart by eval.)
        Expr::Func(n, a) if matches!((n.as_str(), a.len()), ("regexp_like" | "regexp_instr" | "regexp_replace" | "regexp_substr", 2..)) => {
            let mut two = under(&[&a[0], &a[1]], n)?;
            two.extend(a[2..].iter().cloned());
            Some(Expr::Func(n.clone(), two))
        }
        // (Of its own set only; a number is text of the connection's.)
        Expr::Func(n, a) if n == "collate" => {
            let (Some(of), Some(Expr::Lit(Lit::Str(c)))) = (collation(a.first()?, at), a.get(1)) else { return None };
            let set = if of.level == 5 { crate::rare::names().split('_').next()? } else { charset_of(&of.name) };
            if let Err(e) = crate::value::charset_pair(Some(set), Some(c)) {
                wrong.borrow_mut().get_or_insert(e);
            }
            None
        }
        Expr::Func(n, a) if OF_BYTES.contains(&n.as_str()) => {
            let x = in_charset(a.first()?, at)?;
            Some(Expr::Func(n.clone(), std::iter::once(x).chain(a[1..].iter().cloned()).collect()))
        }
        Expr::Cast { e, ty } if ty.starts_with("binary") => Some(Expr::Cast { e: Box::new(in_charset(e, at)?), ty: ty.clone() }),
        _ => None,
    });
    wrong.into_inner().map_or_else(|| Ok(settled(e, if has_variable(&done) { bare(&done) } else { done })), Err)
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
            // (One of several is a text if a date is among them, though a
            // date alone is none.)
            Some(true) if list.iter().any(|x| date_kind(x, at.sources).is_some()) => own(4, true),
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
                // (Of a derived table: how strong it is there is not known.)
                Kind::Text { .. } if at.sources[i].db == super::DERIVED_DB => None,
                Kind::Text { mode, cs, .. } => match named(mode, cs) {
                    Some(name) => made(&name, 2, cs == Charset::Ascii),
                    None => {
                        let shown = at.cat.create_sql.contains_key(&t.name).then(|| crate::describe::columns(at.cat, t).0)?;
                        made(&shown.into_iter().nth(c)?.collation?, 2, false)
                    }
                },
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
        Expr::Cast { ty, .. } if ty == crate::eval::LITERAL_BYTES => return binary(4),
        Expr::Cast { .. } if variable(e).is_some() => return variable(e).and_then(|(t, c)| made(c, 2, matches!(t, Expr::Lit(Lit::Str(t)) if t.is_ascii()))),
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
            (crate::eval::INTRODUCED, [Expr::Lit(Lit::Str(t)), Expr::Lit(Lit::Str(c))]) => return made(c, 4, t.is_ascii()),
            // (A value of a query around this one, or one marked before.)
            (crate::eval::OF_COLLATION, [_, Expr::Lit(Lit::Str(c))]) => return made(c, 2, false),
            ("collate", [x, Expr::Lit(Lit::Str(c))]) => return on(x).and_then(|x| made(&c.to_ascii_lowercase(), 0, x.ascii)),
            (super::window::OVER, [x, ..]) => return on(x),
            ("lag" | "lead" | "first_value" | "last_value" | "nth_value", [x]) | ("lag" | "lead" | "nth_value", [x, _]) => return on(x),
            // (MySQL's own oddity.)
            ("min" | "max", [x]) | ("nullif", [x, _]) if date_kind(x, at.sources).is_some() => return made("latin1_swedish_ci", 5, true),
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
    }

    // (Answers of MySQL 8.0.45.)
    #[test]
    fn parameters_among_values() {
        let d = Db::new();
        d.ok("CREATE TABLE p (id INT PRIMARY KEY, i INT, d DECIMAL(8,2), dt DATETIME, da DATE, t TIME, s VARCHAR(9))");
        d.ok("INSERT INTO p VALUES (1, 9, 9.25, '2026-01-01 05:00:00', '2026-01-01', '05:00:00', 'm')");
        for (e, want) in [
            ("GREATEST(i, ?'10')", "10"), ("GREATEST(i, ?'nope')", "9"), ("GREATEST(?'3661.5', i)", "3661.5"), ("GREATEST(d, ?'10:20')", "10.000000000000000000000000000000"),
            ("GREATEST(dt, ?'2026-01-01')", "2026-01-01 05:00:00.000000"), ("GREATEST(dt, ?'nope')", "NULL"), ("LEAST(da, ?'2026-02-01')", "2026-01-01 00:00:00.000000"),
            ("GREATEST(t, ?'10:20:30.5')", "10:20:30.500000"), ("GREATEST(s, ?'10')", "m"), ("GREATEST(s, i, ?'nope')", "nope"), ("GREATEST(i, ?NULL)", "NULL"), ("GREATEST(?'a', ?'b')", "b"),
            ("ADDTIME(?'2026-01-01 23:30:00', '01:00:00')", "00:30:00.000000"), ("SUBTIME(?'10:20:30.5', '01:00:00')", "09:20:30.500000"), ("ADDTIME(?3661, '01:00:00')", "NULL"),
            ("ADDTIME(da, '01:00:00')", "2026-01-01 01:00:00"), ("ADDTIME('10:00:00', '2026-01-01')", "10:20:26"), ("TIMEDIFF(da, dt)", "NULL"), ("TIMEDIFF('2026-01-02', '2026-01-01')", "00:00:00"),
            ("SEC_TO_TIME(t)", "13:53:20"), ("SEC_TO_TIME('10:20')", "00:00:10.000000"), ("SEC_TO_TIME(da)", "838:59:59"), ("TIMESTAMP('2026-01-01', '2026-01-01 02:00:00')", "NULL"),
            ("CHARSET(COALESCE(da, NULL))", "utf8mb4"), ("COERCIBILITY(IF(1, dt, 5))", "4"), ("COLLATION(IFNULL(t, NULL))", "utf8mb4_0900_ai_ci"), ("CHARSET(da)", "binary"), ("CHARSET(COALESCE(i, NULL))", "binary"),
            ("TIMESTAMP(da, dt)", "NULL"), ("TIMESTAMP(da, TIMESTAMP'2026-01-01 05:00:00')", "2026-01-01 05:00:00"), ("ADDTIME(t, dt)", "NULL"), ("ADDTIME(t, CAST(dt AS DATETIME))", "10:00:00"),
            ("STRCMP(x'ff', x'fe')", "1"),
        ] {
            // (?'x' as the port writes it.)
            let mut sql = e.to_string();
            while let Some(i) = sql.find('?') {
                let end = sql[i..].find([',', ')']).unwrap() + i;
                sql = format!("{}CAST({} AS {}){}", &sql[..i], &sql[i + 1..end], super::BOUND, &sql[end..]);
            }
            assert_eq!(d.q(&format!("SELECT {} FROM p", sql)), want, "{}", e);
        }
        assert!(d.run("INSERT INTO p (id, i) VALUES (2, GREATEST(9, CAST('10' AS nadb bound)))").is_ok());
        assert!(crate::parser::parse_script("SELECT CAST(1 AS foo)").is_err());
        // An alias that two tables have a column of is the alias.
        d.ok("CREATE TABLE q (id INT PRIMARY KEY, s VARCHAR(9))");
        d.ok("INSERT INTO p VALUES (3, 5, 1, NULL, NULL, NULL, 'M')");
        d.ok("INSERT INTO q VALUES (1, 'x'), (3, 'x')");
        assert_eq!(d.q("SELECT p.i AS s, COUNT(*) FROM p JOIN q USING (id) GROUP BY s ORDER BY s"), "5|1, 9|1");
    }

    // (Answers of MySQL 8.0.45.)
    #[test]
    fn titles_name_the_variables() {
        let v = super::titled;
        assert_eq!(super::as_written(format!("UPPER({}) + {}", v("@x", "'a*/b'"), v("@n", "(5)"))), "UPPER(@x) + @n");
        let sql = format!("SELECT {} = 1, 2", v("@x", "'a'"));
        let from = super::title_from(&sql, sql.find("'a'").unwrap());
        assert_eq!((&sql[..from], super::as_written(sql[from..sql.find(", 2").unwrap()].into())), ("SELECT ", "@x = 1".to_string()));
        assert_eq!(super::as_written("1 + /*nadb @n*/(5)".into()), "1 + @n");
        assert_eq!(super::title_from("SELECT /* a */ b", 15), 15);
        assert_eq!(super::as_written("a /*nadb b".into()), "a /*nadb b");
        assert_eq!(v("@a*/b", "1"), "1");
    }

    /// (Measured on MySQL 8.0.45: a variable is as strong as a column.)
    #[test]
    fn variables_have_a_collation() {
        let d = Db::new();
        d.ok("CREATE TABLE v (id INT PRIMARY KEY, u VARCHAR(9) COLLATE utf8mb4_unicode_ci, c VARCHAR(9), d DATE, KEY (c))");
        d.ok("INSERT INTO v VALUES (1,'a','a','2026-01-02'),(2,'A','A','2026-01-03')");
        let var = |t: &str, c: &str| format!("CAST('{}' AS {}{})", t, super::VARIABLE, c);
        let (x, y, u) = (var("a", "utf8mb4_0900_ai_ci"), var("a", "utf8mb4_bin"), var("a", "utf8mb4_unicode_ci"));
        for (e, want) in [
            (format!("'A' = {}", x), "1"), (format!("'A' = {}", y), "0"), (format!("{} = {}", x, y), "1"), (format!("COLLATION(CONCAT({}, 'b'))", y), "utf8mb4_bin"), (format!("COERCIBILITY({})", y), "2"),
            (format!("(SELECT COUNT(*) FROM v WHERE u = {})", u), "2"), (format!("(SELECT COUNT(*) FROM v WHERE u = {})", y), "1"), (format!("(SELECT COUNT(*) FROM v WHERE c = {})", x), "2"),
            (format!("(SELECT COUNT(*) FROM v WHERE d >= {})", var("2026-01-03", "latin1_swedish_ci")), "1"),
        ] {
            assert_eq!(d.q(&format!("SELECT {} q", e)), want, "{}", e);
        }
        // One of two texts whose collations do not go together: as utf8mb4_bin.
        for one in ["IF(id = 1, c, u)", "CASE id WHEN 1 THEN c ELSE u END", "COALESCE(IF(id = 1, c, NULL), u)"] {
            assert_eq!(d.q(&format!("SELECT COUNT(DISTINCT {}) FROM v", one)), "2", "{}", one);
            assert_eq!(d.q(&format!("SELECT {} x, COUNT(*) FROM v GROUP BY x ORDER BY x", one)), "A|1, a|1", "{}", one);
        }
        assert_eq!(d.q(&format!("SELECT COUNT(DISTINCT IF(id = 1, {}, {})) FROM v", x.replace("'a'", "'A'"), u)), "2");
        assert!(d.q("SELECT MAX(IF(id = 1, c, u)) FROM v").contains("Illegal mix"));
        let e = d.q(&format!("SELECT id FROM v WHERE u = {}", x));
        assert!(e.contains("Illegal mix of collations (utf8mb4_unicode_ci,IMPLICIT) and (utf8mb4_0900_ai_ci,IMPLICIT) for operation '='"), "{}", e);
    }

    #[test]
    fn collations_that_meet() {
        let d = Db::new();
        d.ok("CREATE TABLE c (id INT PRIMARY KEY, a VARCHAR(9), u VARCHAR(9) COLLATE utf8mb4_unicode_ci, b VARCHAR(9) COLLATE utf8mb4_bin, l VARCHAR(9) CHARACTER SET latin1, k VARCHAR(9) CHARACTER SET latin1 COLLATE latin1_bin, x VARCHAR(9) CHARACTER SET ascii)");
        d.ok("INSERT INTO c VALUES (1, 'a', 'A', 'a', 'é', 'É', 'A')");
        for (e, want) in [
            ("N'a' = 'A'", "1"), ("_utf8mb3'é' = 'E'", "1"), ("_latin1 x'E9' = 'É'", "1"), ("COLLATION(N'a')", "utf8mb3_general_ci"), ("COLLATION(_latin1'a')", "latin1_swedish_ci"),
            ("COERCIBILITY(N'a')", "4"), ("HEX(_latin1 x'E9')", "E9"), ("a = b", "1"), ("u = b", "0"), ("a = x", "1"), ("l = k", "0"), ("HEX(l)", "E9"), ("LENGTH(l)", "1"),
            ("INSTR(b, 'A')", "0"), ("INSTR(u, 'a')", "1"), ("'a' COLLATE utf8mb4_bin = 'A'", "0"), ("a COLLATE utf8mb4_bin = 'A'", "0"),
        ] {
            assert_eq!(d.q(&format!("SELECT {} FROM c", e)), want, "{}", e);
        }
        for (e, want) in [
            ("N'😀' = '😀'", "Illegal mix of collations (utf8mb3_general_ci,COERCIBLE) and (utf8mb4_0900_ai_ci,COERCIBLE) for operation '='"),
            ("a = u", "Illegal mix of collations (utf8mb4_0900_ai_ci,IMPLICIT) and (utf8mb4_unicode_ci,IMPLICIT) for operation '='"),
            ("a IN (u, 'x')", "Illegal mix of collations (utf8mb4_0900_ai_ci,IMPLICIT), (utf8mb4_unicode_ci,IMPLICIT), (utf8mb4_0900_ai_ci,COERCIBLE) for operation ' IN '"),
            ("_latin1'a' COLLATE utf8mb4_bin", "COLLATION 'utf8mb4_bin' is not valid for CHARACTER SET 'latin1'"),
            ("x'41' COLLATE utf8mb4_bin", "COLLATION 'utf8mb4_bin' is not valid for CHARACTER SET 'binary'"),
            ("a COLLATE latin1_bin", "COLLATION 'latin1_bin' is not valid for CHARACTER SET 'utf8mb4'"),
        ] {
            let err = d.q(&format!("SELECT {} FROM c", e));
            assert!(err.contains(want), "{}: {}", e, err);
        }
        // Two of UNION, and a _bin one that decides.
        assert!(d.q("SELECT a FROM c UNION SELECT u FROM c").contains("Illegal mix of collations for operation 'UNION'"));
        assert_eq!(d.q("SELECT COUNT(*) FROM (SELECT l t FROM c UNION SELECT k FROM c) q"), "2");
    }
}
