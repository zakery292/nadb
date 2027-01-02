//! ALTER TABLE (doc 10). The table's CREATE TABLE is rebuilt from its
//! elements as written (columns keep their text; keys and foreign keys are
//! printed from the parse, so each gets an explicit name), the result is
//! parsed and checked like a CREATE, and the rows are rewritten under the new
//! definition: values carried by column name, new columns given their
//! default, generated columns recomputed, every index entry rebuilt, unique
//! keys and NOT NULL checked. Catalog entry and rows change in one batch, so
//! one log entry: readers see the old table or the new one, never a mix.
//!
//! A table that fits one entry is rewritten in one batch. A bigger one is
//! copied a chunk at a time into a new id and swapped in at the end (see
//! `step`), once the server runs the steps (CHUNKED); until then it is one
//! entry too, refused above ALTER_MAX_ROWS.

use std::collections::HashSet;
use std::sync::Arc;

use crate::ast::*;
use crate::catalog::*;
use crate::eval::Ctx;
use crate::exec::{default_value, index_entries, pk_bytes, qualify, row_key, Batch, Outcome, Session};
use crate::value::*;

pub const ALTER_MAX_ROWS: usize = 1_000_000;

fn qi(n: &str) -> String {
    format!("`{}`", n.replace('`', "``"))
}

fn qs(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

fn action_sql(a: &FkAction) -> &'static str {
    match a {
        FkAction::Restrict => "RESTRICT",
        FkAction::Cascade => "CASCADE",
        FkAction::SetNull => "SET NULL",
        FkAction::NoAction => "NO ACTION",
        FkAction::SetDefault => "SET DEFAULT",
    }
}

struct WCol {
    name: String,
    /// The definition after the name, as written.
    src: String,
    /// The column of the old table its values come from.
    origin: Option<String>,
    auto_increment: bool,
}

/// The table being altered, element by element.
struct Work {
    short: String,
    /// ... with its database.
    full: String,
    cols: Vec<WCol>,
    primary: Option<Index>,
    indexes: Vec<(String, Index)>,
    fks: Vec<(String, ForeignKey)>,
    checks: Vec<(String, Check)>,
    options: String,
    /// Indexes made for a foreign key that had none (by name): MySQL drops
    /// such an index by itself when another one comes that can serve.
    made: Vec<String>,
}

/// The mark of an index made for a foreign key, kept in the stored CREATE
/// TABLE (a comment, so SHOW CREATE TABLE and the parser do not see it).
const FK_MADE: &str = "/*nadb:fk*/";

/// The mark of an index whose number is not its place in the list: others
/// before it were dropped, and its entries stay where they are.
const NUMBER: &str = "/*nadb:ix=";

/// Before the whole stored text from a quick drop until the table is written
/// again. It is no comment, on purpose: a version that does not know it
/// cannot read the table, and says so, where it would take an index's place
/// for its number, or give out one whose entries are still being cleared.
pub(crate) const NUMBERED: &str = "NADB_NUMBERED ";

/// A stored text without that word, and whether it was there.
pub(crate) fn unworded(sql: &str) -> (&str, bool) {
    sql.strip_prefix(NUMBERED).map_or((sql, false), |s| (s, true))
}

/// The number in an index's text, as `Work::sql` writes it.
pub(crate) fn number_in(src: &str) -> Option<u16> {
    let s = src.strip_prefix("UNIQUE ").or_else(|| src.strip_prefix("FULLTEXT ")).unwrap_or(src).strip_prefix("KEY ")?;
    let s = s.strip_prefix(FK_MADE).map_or(s, str::trim_start);
    s.strip_prefix(NUMBER)?.split_once("*/")?.0.parse().ok().filter(|n| (1..u16::MAX).contains(n))
}

/// The numbers of the indexes `given` in the order of the list: the one
/// written, else the place; beside written ones, the next after them all.
pub(crate) fn numbers(given: &[Option<u16>]) -> Result<Vec<u16>, String> {
    let Some(mut last) = given.iter().flatten().max().copied() else { return Ok((1..=given.len() as u16).collect()) };
    let mut out = Vec::with_capacity(given.len());
    for g in given {
        let n = match g {
            Some(n) => *n,
            None => {
                last = last.checked_add(1).filter(|n| *n < u16::MAX).ok_or("no index number is left: ALTER TABLE ... FORCE gives new ones")?;
                last
            }
        };
        if out.contains(&n) {
            return Err(format!("two indexes have the number {}", n));
        }
        out.push(n);
    }
    Ok(out)
}

/// ... of a CREATE TABLE: its keys, then the UNIQUE columns (catalog.rs).
pub(crate) fn numbers_of(ct: &CreateTable) -> Result<Vec<u16>, String> {
    let keys = ct.indexes.iter().filter(|i| i.kind != IndexKind::Primary).map(|i| i.number);
    numbers(&keys.chain(ct.columns.iter().filter(|c| c.inline_unique).map(|_| None)).collect::<Vec<_>>())
}

/// A user's CREATE TABLE as it is kept: without comments that are those marks.
pub(crate) fn unmarked(sql: &str) -> std::borrow::Cow<'_, str> {
    let Some(toks) = (sql.contains(FK_MADE) || sql.contains(NUMBER)).then(|| crate::lexer::tokenize(sql).ok()).flatten() else { return sql.into() };
    let (mut out, mut at) = (String::with_capacity(sql.len()), 0);
    for t in &toks {
        out.push_str(&sql[at..t.start].replace(FK_MADE, "/**/").replace(NUMBER, "/*"));
        out.push_str(&sql[t.start..t.end]);
        at = t.end;
    }
    out.into()
}

/// Can this index serve the foreign key: its first columns are the key's,
/// in order and whole?
fn serves(ix: &Index, fk: &ForeignKey) -> bool {
    ix.kind != IndexKind::Fulltext && ix.parts.len() >= fk.columns.len() && ix.parts.iter().zip(&fk.columns).all(|(p, c)| p.prefix.is_none() && p.column.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(c)))
}

fn find(v: &[(String, impl Sized)], n: &str) -> Option<usize> {
    v.iter().position(|(k, _)| k.eq_ignore_ascii_case(n))
}

fn cant_drop(n: &str) -> String {
    format!("Can't DROP '{}'; check that column/key exists", n)
}

/// Does `e` name column `n`?
fn mentions(e: &Expr, n: &str) -> bool {
    let m = |x: &Expr| mentions(x, n);
    match e {
        Expr::Col(_, c) => c.eq_ignore_ascii_case(n),
        Expr::Lit(_) | Expr::Keyword(..) | Expr::Star | Expr::Subquery(_) | Expr::Exists(_) => false,
        Expr::Unary(_, a) | Expr::Cast { e: a, .. } | Expr::Json { e: a, .. } | Expr::Is { e: a, .. } => m(a),
        Expr::Binary(_, a, b) | Expr::Like { e: a, pat: b, .. } => m(a) || m(b),
        Expr::Func(_, args) => args.iter().any(m),
        Expr::In { e, list, .. } => m(e) || list.iter().any(m),
        Expr::Between { e, lo, hi, .. } => m(e) || m(lo) || m(hi),
        Expr::Case { operand, arms, otherwise } => operand.as_deref().is_some_and(m) || arms.iter().any(|(a, b)| m(a) || m(b)) || otherwise.as_deref().is_some_and(m),
    }
}

/// A column's text without its inline PRIMARY KEY / UNIQUE [KEY] / KEY
/// (ALTER keeps keys at table level, so MODIFY of the column keeps them,
/// as MySQL does): (text, was primary, was unique).
fn strip_inline(src: &str) -> Result<(String, bool, bool), String> {
    let toks = crate::lexer::tokenize(src).map_err(|e| format!("{:?}", e))?;
    let word = |i: usize, w: &str| matches!(toks.get(i).map(|t| &t.tok), Some(crate::lexer::Tok::Word(x)) if x.eq_ignore_ascii_case(w));
    let (mut primary, mut unique) = (false, false);
    // (Its CHECKs are kept at table level too.)
    let mut cut: Vec<(usize, usize)> = crate::checks::inline_spans(src)?;
    let mut i = 0;
    while i < toks.len() {
        if word(i, "PRIMARY") && word(i + 1, "KEY") {
            primary = true;
            cut.push((toks[i].start, toks[i + 1].end));
            i += 2;
        } else if word(i, "UNIQUE") {
            unique = true;
            let end = if word(i + 1, "KEY") { i + 1 } else { i };
            cut.push((toks[i].start, toks[end].end));
            i = end + 1;
        } else if word(i, "KEY") {
            primary = true;
            cut.push((toks[i].start, toks[i].end));
            i += 1;
        } else {
            i += 1;
        }
    }
    cut.sort_unstable();
    if cut.is_empty() {
        return Ok((src.to_string(), false, false));
    }
    // Only the removed words go, with the blank run after each (between
    // tokens, so never inside a quoted literal: review of cf94b03, where
    // collapsing all whitespace changed DEFAULT 'hello   world').
    let mut out = String::new();
    let mut at = 0;
    for (a, b) in cut {
        out.push_str(&src[at..a]);
        at = b + src[b..].len() - src[b..].trim_start().len();
    }
    out.push_str(&src[at..]);
    Ok((out.trim_end().to_string(), primary, unique))
}

/// A column's text with its DEFAULT clause replaced by `value`, added when
/// it had none, or removed (None). Only that clause changes.
fn set_default(src: &str, value: Option<&str>) -> Result<String, String> {
    use crate::lexer::Tok;
    const NONE: &str = " /*!99999 NO DEFAULT */";
    let src = &src.replace(NONE, "");
    let toks = crate::lexer::tokenize(src).map_err(|e| format!("{:?}", e))?;
    let close = |mut j: usize| -> usize {
        // toks[j] is "(": the index of its ")".
        let mut depth = 0;
        while j < toks.len() {
            match toks[j].tok {
                Tok::Sym("(") => depth += 1,
                Tok::Sym(")") => {
                    depth -= 1;
                    if depth == 0 {
                        return j;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        toks.len().saturating_sub(1)
    };
    let mut depth = 0i32;
    let mut at = None;
    for (i, t) in toks.iter().enumerate() {
        match &t.tok {
            Tok::Sym("(") => depth += 1,
            Tok::Sym(")") => depth -= 1,
            Tok::Word(w) if depth == 0 && w.eq_ignore_ascii_case("DEFAULT") => {
                at = Some(i);
                break;
            }
            _ => {}
        }
    }
    let span = at.map(|i| {
        let mut j = i + 1;
        if matches!(toks.get(j).map(|t| &t.tok), Some(Tok::Sym("-") | Tok::Sym("+"))) {
            j += 1;
        }
        if matches!(toks.get(j).map(|t| &t.tok), Some(Tok::Sym("("))) {
            j = close(j);
        } else if matches!(toks.get(j + 1).map(|t| &t.tok), Some(Tok::Sym("("))) && matches!(toks.get(j).map(|t| &t.tok), Some(Tok::Word(_))) {
            j = close(j + 1); // CURRENT_TIMESTAMP(6)
        }
        let j = j.min(toks.len().saturating_sub(1));
        (toks[i].start, toks[i + 1].start, toks[j].end)
    });
    Ok(match (span, value) {
        (Some((_, v, end)), Some(x)) => format!("{}{}{}", &src[..v], x, &src[end..]),
        (Some((d, _, end)), None) => format!("{}{}{}", src[..d].trim_end(), &src[end..], NONE).trim_end().to_string(),
        (None, Some(x)) => format!("{} DEFAULT {}", src.trim_end(), x),
        (None, None) => format!("{}{}", src.trim_end(), NONE),
    })
}

fn single(kind: IndexKind, col: &str) -> Index {
    Index { kind, name: None, parts: vec![IndexPart { column: Some(col.to_string()), expr: None, src: None, prefix: None, desc: false }], using: None, comment: None, invisible: false, number: None }
}

fn index_sql(name: Option<&str>, ix: &Index) -> String {
    let parts: Vec<String> = ix
        .parts
        .iter()
        .map(|p| {
            // (A key on an expression: the expression, in brackets.)
            let mut s = match (&p.column, &p.expr) {
                (None, Some(e)) => format!("({})", p.src.clone().unwrap_or_else(|| crate::query::expr_text(e))),
                (c, _) => qi(c.as_deref().unwrap_or("")),
            };
            if let Some(n) = p.prefix {
                s.push_str(&format!("({})", n));
            }
            if p.desc {
                s.push_str(" DESC");
            }
            s
        })
        .collect();
    let mut s = match (ix.kind, name) {
        (IndexKind::Primary, _) => "PRIMARY KEY".to_string(),
        (IndexKind::Unique, Some(n)) => format!("UNIQUE KEY {}", qi(n)),
        (IndexKind::Fulltext, Some(n)) => format!("FULLTEXT KEY {}", qi(n)),
        (IndexKind::Fulltext, None) => "FULLTEXT KEY".to_string(),
        (_, Some(n)) => format!("KEY {}", qi(n)),
        (_, None) => "KEY".to_string(),
    };
    s.push_str(&format!(" ({})", parts.join(",")));
    if let Some(u) = &ix.using {
        s.push_str(&format!(" USING {}", u));
    }
    if let Some(c) = &ix.comment {
        s.push_str(&format!(" COMMENT {}", qs(c)));
    }
    if ix.invisible {
        s.push_str(" /*!80000 INVISIBLE */");
    }
    s
}

fn fk_sql(name: &str, fk: &ForeignKey) -> String {
    let list = |v: &[String]| v.iter().map(|c| qi(c)).collect::<Vec<_>>().join(", ");
    let rt = fk.ref_table.split_once('.').map_or_else(|| qi(&fk.ref_table), |(d, t)| format!("{}.{}", qi(d), qi(t)));
    let mut s = format!("CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})", qi(name), list(&fk.columns), rt, list(&fk.ref_columns));
    if let Some(a) = &fk.on_delete {
        s.push_str(&format!(" ON DELETE {}", action_sql(a)));
    }
    if let Some(a) = &fk.on_update {
        s.push_str(&format!(" ON UPDATE {}", action_sql(a)));
    }
    s
}

/// MySQL's name for an unnamed key: its first column, then _2, _3...
fn key_name(ix: &Index, taken: &[(String, Index)]) -> String {
    let base = ix.parts.first().and_then(|p| p.column.clone()).unwrap_or_else(|| "functional_index".into());
    let mut n = base.clone();
    let mut i = 2;
    while find(taken, &n).is_some() || n.eq_ignore_ascii_case("PRIMARY") {
        n = format!("{}_{}", base, i);
        i += 1;
    }
    n
}

impl Work {
    fn from(ct: &CreateTable, old: &TableDef) -> Result<Work, String> {
        let short = old.name.split_once('.').map_or(&*old.name, |(_, t)| t).to_string();
        let mut w = Work { short: short.clone(), full: old.name.clone(), cols: vec![], primary: None, indexes: vec![], fks: vec![], checks: vec![], options: ct.options_src.clone(), made: vec![] };
        let numbers = numbers_of(ct)?;
        let mut k = 0;
        let mut inline_unique = Vec::new();
        for (e, src) in &ct.elements {
            match e {
                Elem::Column(n) => {
                    let auto_increment = ct.columns.iter().any(|c| c.name == *n && c.auto_increment);
                    let (mut src, primary, unique) = strip_inline(src)?;
                    // (Without its key it stays NOT NULL.)
                    if !old.hidden_key() && old.pk.iter().any(|p| old.columns[p.col].name == *n) && ct.columns.iter().any(|c| c.name == *n && c.null.is_none()) {
                        src.push_str(" NOT NULL");
                    }
                    if primary && w.primary.is_none() {
                        w.primary = Some(single(IndexKind::Primary, n));
                    }
                    if unique {
                        inline_unique.push(n.clone());
                    }
                    w.cols.push(WCol { name: n.clone(), src, origin: Some(n.clone()), auto_increment })
                }
                Elem::Primary => w.primary = ct.indexes.iter().find(|i| i.kind == IndexKind::Primary).cloned(),
                Elem::Index(i) => {
                    let ix = Index { number: Some(numbers[k]), ..ct.indexes[*i].clone() };
                    let name = old.indexes.iter().find(|d| d.id == numbers[k]).map(|d| d.name.clone()).unwrap_or_else(|| key_name(&ix, &w.indexes));
                    k += 1;
                    if src.starts_with(&format!("KEY {}", FK_MADE)) {
                        w.made.push(name.clone());
                    }
                    w.indexes.push((name, ix));
                }
                Elem::ForeignKey(i) => {
                    let fk = ct.foreign_keys[*i].clone();
                    let name = crate::fk::fk_name(&short, &ct.foreign_keys, *i);
                    w.fks.push((name, fk));
                }
                Elem::Check(_) => {} // below, with those behind a column
            }
        }
        // Inline UNIQUE keys come after the others in the table, named after
        // their column (catalog.rs).
        w.checks = crate::checks::names(ct, &short).into_iter().zip(ct.checks.iter().cloned()).collect();
        for n in inline_unique {
            w.indexes.push((n.clone(), Index { number: numbers.get(k).copied(), ..single(IndexKind::Unique, &n) }));
            k += 1;
        }
        Ok(w)
    }

    /// The indexes foreign keys need, once the actions are done, as MySQL:
    /// a key added without an index that serves it gets one (named after
    /// its constraint, else its first column); one made that way goes when
    /// another index serves every key it did; and an index a key that was
    /// there before needs cannot be dropped (1553). `before`: the keys and
    /// indexes the table had (none for CREATE TABLE).
    fn fk_indexes(&mut self, before: &[(String, ForeignKey)], had: &[(String, Index)]) -> Result<(), String> {
        let all = |w: &Work, skip: Option<usize>| -> Vec<Index> { w.primary.iter().cloned().chain(w.indexes.iter().enumerate().filter(|(i, _)| Some(*i) != skip).map(|(_, (_, x))| x.clone())).collect() };
        for (n, fk) in &self.fks {
            let Some(was) = find(before, n).filter(|_| !all(self, None).iter().any(|ix| serves(ix, fk))) else { continue };
            // (Dropped, or left to a new column of the old one's name.)
            let gone = |g: &str| if g == "PRIMARY" { self.primary.is_none() } else { find(&self.indexes, g).is_none() };
            let served: Vec<_> = had.iter().filter(|(_, ix)| serves(ix, &before[was].1)).collect();
            if let Some((gone, _)) = served.iter().find(|(g, _)| gone(g)).or(served.first()) {
                return Err(format!("Cannot drop index '{}': needed in a foreign key constraint", gone));
            }
        }
        for m in self.made.clone() {
            let Some(i) = find(&self.indexes, &m) else {
                self.made.retain(|x| !x.eq_ignore_ascii_case(&m));
                continue;
            };
            let users: Vec<&ForeignKey> = self.fks.iter().map(|(_, fk)| fk).filter(|fk| serves(&self.indexes[i].1, fk)).collect();
            // (A key dropped leaves its index, as MySQL.)
            if !users.is_empty() && users.iter().all(|fk| all(self, Some(i)).iter().any(|ix| serves(ix, fk))) {
                self.indexes.remove(i);
                self.made.retain(|x| !x.eq_ignore_ascii_case(&m));
            }
        }
        for (n, fk) in self.fks.clone() {
            if find(before, &n).is_some() || all(self, None).iter().any(|ix| serves(ix, &fk)) {
                continue;
            }
            let ix = Index { kind: IndexKind::Plain, name: None, parts: fk.columns.iter().map(|c| IndexPart { column: Some(c.clone()), expr: None, src: None, prefix: None, desc: false }).collect(), using: None, comment: None, invisible: false, number: None };
            let name = match &fk.name {
                Some(c) if find(&self.indexes, c).is_some() || c.eq_ignore_ascii_case("PRIMARY") => return Err(format!("Duplicate key name '{}'", c)),
                Some(c) => c.clone(),
                None => key_name(&ix, &self.indexes),
            };
            self.made.push(name.clone());
            self.indexes.push((name, ix));
        }
        Ok(())
    }

    fn sql(&self) -> String {
        let mut el: Vec<String> = self.cols.iter().map(|c| format!("{} {}", qi(&c.name), c.src)).collect();
        if let Some(p) = &self.primary {
            el.push(index_sql(None, p));
        }
        // (Places need no mark: such a text is as before there were any.)
        let given: Vec<Option<u16>> = self.indexes.iter().map(|(_, ix)| ix.number).collect();
        let marks = numbers(&given).ok().filter(|l| l.iter().enumerate().any(|(i, n)| usize::from(*n) != i + 1));
        el.extend(self.indexes.iter().enumerate().map(|(i, (n, ix))| {
            let mut s = index_sql(Some(n), ix);
            if let Some(l) = &marks {
                s = s.replacen("KEY ", &format!("KEY {}{}*/ ", NUMBER, l[i]), 1);
            }
            if self.made.iter().any(|m| m.eq_ignore_ascii_case(n)) { s.replacen("KEY ", &format!("KEY {} ", FK_MADE), 1) } else { s }
        }));
        el.extend(self.fks.iter().map(|(n, fk)| fk_sql(n, fk)));
        el.extend(self.checks.iter().map(|(n, c)| format!("CONSTRAINT {} CHECK ({}){}", qi(n), c.src, if c.enforced { "" } else { " /*!80016 NOT ENFORCED */" })));
        let mut s = format!("CREATE TABLE {} (\n  {}\n)", qi(&self.short), el.join(",\n  "));
        if !self.options.is_empty() {
            s.push(' ');
            s.push_str(&self.options);
        }
        s
    }

    /// Does a key on an expression read the column?
    fn key_expr_uses(&self, n: &str) -> bool {
        self.primary.iter().chain(self.indexes.iter().map(|(_, ix)| ix)).flat_map(|ix| &ix.parts).any(|p| p.expr.as_ref().is_some_and(|e| mentions(e, n)))
    }

    /// The table options, as CREATE TABLE parses them.
    fn option_list(&self) -> Vec<(String, OptVal)> {
        match crate::parse_script(&format!("CREATE TABLE x (a INT) {}", self.options)).ok().and_then(|v| v.into_iter().next()).map(|p| p.stmt) {
            Some(Stmt::CreateTable(ct)) => ct.options,
            _ => Vec::new(),
        }
    }

    /// Set (Some) or remove (None) an option, every spelling of its key.
    fn set_option(&mut self, key: &str, v: Option<OptVal>) {
        let same = |k: &str| {
            let k = k.strip_prefix("DEFAULT ").unwrap_or(k);
            let key = key.strip_prefix("DEFAULT ").unwrap_or(key);
            k.eq_ignore_ascii_case(key) || (k.eq_ignore_ascii_case("CHARACTER SET") && key.eq_ignore_ascii_case("CHARSET"))
        };
        let mut list: Vec<(String, OptVal)> = self.option_list().into_iter().filter(|(k, _)| !same(k)).collect();
        if let Some(v) = v {
            list.push((key.to_string(), v));
        }
        self.options = list
            .iter()
            .map(|(k, v)| match v {
                OptVal::Str(s) => format!("{}={}", k, qs(s)),
                OptVal::Word(w) => format!("{}={}", k, w),
            })
            .collect::<Vec<_>>()
            .join(" ");
    }

    /// The table's default character set and collation.
    fn texts_default(&self) -> (String, String) {
        let list = self.option_list();
        let get = |n: &str| list.iter().find(|(k, _)| k.strip_prefix("DEFAULT ").unwrap_or(k).eq_ignore_ascii_case(n)).map(|(_, v)| opt_text(v).to_ascii_lowercase());
        let charset = get("CHARSET").or_else(|| get("CHARACTER SET"));
        let collate = get("COLLATE");
        match (charset, collate) {
            (_, Some(c)) => (charset_of(&c), c),
            (Some(cs), None) => {
                let c = default_collation(&cs);
                (cs, c)
            }
            (None, None) => ("utf8mb4".into(), default_collation("utf8mb4")),
        }
    }

    fn set_texts_default(&mut self, charset: &str, collate: &str) {
        self.set_option("COLLATE", None);
        self.set_option("DEFAULT CHARSET", Some(OptVal::Word(charset.into())));
        if *collate != default_collation(charset) {
            self.set_option("COLLATE", Some(OptVal::Word(collate.into())));
        }
    }

    /// Every text column that takes the table's default gets it written out.
    fn pin_texts(&mut self) {
        let (charset, collate) = self.texts_default();
        for c in self.cols.iter_mut() {
            let Some(col) = column_ast(&c.name, &c.src) else { continue };
            if !is_text(&col.ty.base) || col.charset.is_some() || col.collate.is_some() {
                continue;
            }
            let at = type_end(&c.src);
            c.src = format!("{} CHARACTER SET {} COLLATE {}{}", &c.src[..at], charset, collate, &c.src[at..]);
        }
    }

    /// `defs` added; an unnamed one gets its name in `name_checks`.
    fn add_checks(&mut self, defs: &[Check]) -> Result<(), String> {
        for c in defs {
            let name = c.name.clone().unwrap_or_default();
            if !name.is_empty() && find(&self.checks, &name).is_some() {
                return Err(format!("Duplicate check constraint name '{}'.", name));
            }
            self.checks.push((name, c.clone()));
        }
        Ok(())
    }

    /// The names of the checks added without one, once the other actions
    /// are done: from the highest number left on, as MySQL.
    fn name_checks(&mut self) {
        let pre = format!("{}_chk_", self.short);
        let mut max = self.checks.iter().filter_map(|(n, _)| n.strip_prefix(&pre).and_then(|x| x.parse::<u32>().ok())).max().unwrap_or(0);
        for (n, _) in self.checks.iter_mut().filter(|(n, _)| n.is_empty()) {
            max += 1;
            *n = format!("{}{}", pre, max);
        }
    }

    /// A column a check names cannot be renamed; nor dropped, unless the
    /// check names no other: then it goes with the column.
    fn checks_allow(&mut self, col: &str, drop: bool) -> Result<(), String> {
        let alone = |e: &Expr| {
            let mut other = false;
            crate::query::walk(e, &mut |x| other |= matches!(x, Expr::Col(_, n) if !n.eq_ignore_ascii_case(col)));
            !other
        };
        if let Some((n, _)) = self.checks.iter().find(|(_, c)| mentions(&c.expr, col) && !(drop && alone(&c.expr))) {
            return Err(format!("Check constraint '{}' uses column '{}', hence column cannot be dropped or renamed.", n, col));
        }
        self.checks.retain(|(_, c)| !mentions(&c.expr, col));
        Ok(())
    }

    /// The columns once all actions on them are done. They name the columns
    /// the table had, whatever their order, as MySQL: RENAME a TO b, RENAME b
    /// TO a swaps two. `exprs`: what the generated columns read.
    fn columns(&mut self, actions: &[AlterAction], exprs: &[(String, Expr)], old: &TableDef, missing: Option<(usize, String)>) -> Result<(), String> {
        let unknown = |n: &str, short: &str| format!("Unknown column '{}' in '{}'", n, short);
        let dropped = |n: &str| actions.iter().any(|a| matches!(a, AlterAction::DropColumn(d) if d.eq_ignore_ascii_case(n)));
        let free = |w: &mut Work, n: &str, drop: bool, same: bool| -> Result<(), String> {
            if exprs.iter().any(|(g, e)| !dropped(g) && mentions(e, n)) {
                return Err(format!("Column '{}' has a generated column dependency.", n));
            }
            if w.key_expr_uses(n) {
                return Err(format!("Column '{}' has a functional index dependency and cannot be dropped or renamed.", n));
            }
            if same { Ok(()) } else { w.checks_allow(n, drop) }
        };
        let mut left: Vec<&AlterAction> = actions.iter().filter(|a| matches!(a, AlterAction::Column { .. } | AlterAction::RenameColumn { .. } | AlterAction::DropColumn(_) | AlterAction::Default { .. })).collect();
        // With the name each had (None: it is new, or stays as it is).
        let mut new: Vec<(WCol, Option<String>)> = Vec::new();
        let mut moved: Vec<(*const AlterAction, String)> = Vec::new();
        for mut c in std::mem::take(&mut self.cols) {
            let is = |n: &str| n.eq_ignore_ascii_case(&c.name);
            if let Some(i) = left.iter().position(|a| matches!(a, AlterAction::DropColumn(n) if is(n))) {
                left.remove(i);
                free(self, &c.name, true, false)?;
                continue;
            }
            let i = left.iter().position(|a| matches!(a, AlterAction::Column { old: Some(o), .. } if is(o)) || matches!(a, AlterAction::RenameColumn { from, .. } if is(from)));
            match i.map(|i| left[i]) {
                Some(AlterAction::RenameColumn { to, .. }) => {
                    left.remove(i.expect("found"));
                    free(self, &c.name, false, is(to))?;
                    let was = std::mem::replace(&mut c.name, to.clone());
                    new.push((c, Some(was)));
                }
                Some(a @ AlterAction::Column { def, place, .. }) => {
                    let to = &def.columns[0];
                    if !is(&to.name) {
                        free(self, &c.name, false, false)?;
                    }
                    let to = WCol { name: to.name.clone(), src: column_src(def)?.0, origin: c.origin, auto_increment: to.auto_increment };
                    if *place == Place::Keep {
                        left.remove(i.expect("found"));
                    } else {
                        moved.push((a, c.name.clone()));
                    }
                    new.push((to, Some(c.name)));
                }
                _ => {
                    // (A second one for it finds no column, as in MySQL.)
                    if let Some(i) = left.iter().position(|a| matches!(a, AlterAction::Default { column, .. } if is(column))) {
                        if let AlterAction::Default { value, .. } = left.remove(i) {
                            c.src = set_default(&c.src, value.as_deref())?;
                        }
                    }
                    new.push((c, None));
                }
            }
        }
        // Those that say where they go, and the new ones, one after the other.
        for &a in &left {
            let (c, was, place) = match a {
                AlterAction::Column { old: None, def, place } => {
                    let c = &def.columns[0];
                    (WCol { name: c.name.clone(), src: column_src(def)?.0, origin: None, auto_increment: c.auto_increment }, None, place)
                }
                AlterAction::Column { old: Some(o), place, .. } => {
                    let was = moved.iter().find(|(m, _)| std::ptr::eq(*m, a)).map(|(_, n)| n);
                    let i = new.iter().position(|(_, w)| w.is_some() && w.as_ref() == was).ok_or_else(|| unknown(o, &self.short))?;
                    let (c, was) = new.remove(i);
                    (c, was, place)
                }
                AlterAction::RenameColumn { from, .. } => return Err(unknown(from, &self.short)),
                _ => continue,
            };
            let at = match place {
                Place::First => 0,
                Place::After(a) => new.iter().position(|(c, _)| c.name.eq_ignore_ascii_case(a)).ok_or_else(|| unknown(a, &self.short))? + 1,
                Place::Keep => new.len(),
            };
            new.insert(at, (c, was));
        }
        if let Some(AlterAction::Default { column, .. }) = left.iter().find(|a| matches!(a, AlterAction::Default { .. })) {
            return Err(unknown(column, &self.short));
        }
        if new.is_empty() {
            return Err("You can't delete all columns with ALTER TABLE; use DROP TABLE instead".into());
        }
        let gone = actions.iter().enumerate().find_map(|(at, a)| match a {
            AlterAction::DropColumn(n) if left.iter().any(|l| std::ptr::eq(*l, a)) => Some((at, cant_drop(n))),
            _ => None,
        });
        if let Some((_, e)) = gone.into_iter().chain(missing).min() {
            return Err(e);
        }
        for (i, (c, _)) in new.iter().enumerate() {
            if new[..i].iter().any(|(x, _)| x.name.eq_ignore_ascii_case(&c.name)) {
                return Err(format!("Duplicate column name '{}'", c.name));
            }
        }
        // A key follows its column's name: to the column renamed, or to a new
        // one that has the name of one dropped (the first there is, as MySQL).
        for ix in self.primary.iter_mut().chain(self.indexes.iter_mut().map(|(_, ix)| ix)) {
            let mut parts = Vec::with_capacity(ix.parts.len());
            for mut p in ix.parts.drain(..) {
                if let Some(n) = &p.column {
                    let Some((c, was)) = new.iter().find(|(c, was)| was.as_ref().unwrap_or(&c.name).eq_ignore_ascii_case(n)) else { continue };
                    if was.is_some() || c.origin.is_none() {
                        p.prefix = prefix_in(old, n, p.prefix, c)?;
                    }
                    p.column = Some(c.name.clone());
                }
                parts.push(p);
            }
            ix.parts = parts;
        }
        self.primary = self.primary.take().filter(|p| !p.parts.is_empty());
        self.indexes.retain(|(_, ix)| !ix.parts.is_empty());
        // A foreign key only to the column it had.
        let now = |n: &str| new.iter().find(|(c, _)| c.origin.as_deref().is_some_and(|o| o.eq_ignore_ascii_case(n))).map(|(c, _)| c.name.clone());
        for (name, fk) in &mut self.fks {
            for c in &mut fk.columns {
                *c = now(c).ok_or_else(|| format!("Cannot drop column '{}': needed in a foreign key constraint '{}'", c, name))?;
            }
            // (One that refers to the table itself.)
            if fk.ref_table.eq_ignore_ascii_case(if fk.ref_table.contains('.') { &self.full } else { &self.short }) {
                for c in &mut fk.ref_columns {
                    *c = now(c).unwrap_or_else(|| c.clone());
                }
            }
        }
        self.cols = new.into_iter().map(|(c, _)| c).collect();
        Ok(())
    }

    /// The keys a column brings itself (PRIMARY KEY, UNIQUE behind its type).
    fn keys_behind(&mut self, def: &CreateTable) -> Result<(), String> {
        let n = &def.columns[0].name;
        let (_, primary, unique) = column_src(def)?;
        if primary && self.primary.replace(single(IndexKind::Primary, n)).is_some() {
            return Err("Multiple primary key defined".into());
        }
        if unique {
            let ix = single(IndexKind::Unique, n);
            self.indexes.push((key_name(&ix, &self.indexes), ix));
        }
        Ok(())
    }

    /// The indexes and constraints that go, and the indexes that get another
    /// name: all by the names they had.
    /// The answer: the first one that is not there, and which action it was
    /// (what is wrong with the columns is told before it).
    fn drops(&mut self, actions: &[AlterAction]) -> Result<Option<(usize, String)>, String> {
        let mut missing = None;
        let mut renamed: Vec<(usize, &String)> = Vec::new();
        for (at, a) in actions.iter().enumerate() {
            match a {
                AlterAction::DropIndex(n) if !n.eq_ignore_ascii_case("PRIMARY") => {
                    match find(&self.indexes, n) {
                        Some(i) => drop(self.indexes.remove(i)),
                        None => missing = missing.or(Some((at, cant_drop(n)))),
                    }
                }
                AlterAction::DropPrimary | AlterAction::DropIndex(_) => {
                    if self.primary.take().is_none() {
                        missing = missing.or(Some((at, cant_drop("PRIMARY"))));
                    }
                }
                AlterAction::DropForeignKey(n) => {
                    match find(&self.fks, n) {
                        Some(i) => drop(self.fks.remove(i)),
                        None => missing = missing.or(Some((at, cant_drop(n)))),
                    }
                }
                AlterAction::DropConstraint(n) => {
                    if n.eq_ignore_ascii_case("PRIMARY") {
                        if self.primary.take().is_none() {
                            return Err(format!("Constraint '{}' does not exist.", n));
                        }
                    } else if let Some(i) = find(&self.fks, n) {
                        self.fks.remove(i);
                    } else if let Some(i) = find(&self.checks, n) {
                        self.checks.remove(i);
                    } else if let Some(i) = find(&self.indexes, n).filter(|i| self.indexes[*i].1.kind == IndexKind::Unique) {
                        self.indexes.remove(i);
                    } else {
                        return Err(format!("Constraint '{}' does not exist.", n));
                    }
                }
                AlterAction::DropCheck(n) => {
                    let i = find(&self.checks, n).ok_or_else(|| format!("Check constraint '{}' is not found in the table.", n))?;
                    self.checks.remove(i);
                }
                _ => {}
            }
        }
        for a in actions {
            if let AlterAction::RenameIndex { from, to } = a {
                let Some(i) = find(&self.indexes, from) else {
                    missing = missing.or(Some((actions.len(), format!("Key '{}' doesn't exist in table '{}'", from, self.short))));
                    continue;
                };
                if to.eq_ignore_ascii_case("PRIMARY") {
                    return Err(format!("Duplicate key name '{}'", to));
                }
                renamed.push((i, to));
            }
        }
        for (i, to) in renamed {
            if let Some(m) = self.made.iter_mut().find(|m| m.eq_ignore_ascii_case(&self.indexes[i].0)) {
                m.clone_from(to);
            }
            self.indexes[i].0.clone_from(to);
        }
        for (i, (n, _)) in self.indexes.iter().enumerate() {
            if find(&self.indexes[..i], n).is_some() {
                return Err(format!("Duplicate key name '{}'", n));
            }
        }
        Ok(missing)
    }

    /// All actions, in MySQL's order: what goes, the columns, what is new.
    fn apply_all(&mut self, actions: &[AlterAction], exprs: &[(String, Expr)], old: &TableDef) -> Result<(), String> {
        let missing = self.drops(actions)?;
        for a in actions.iter().filter(|a| matches!(a, AlterAction::TableOption(..) | AlterAction::Convert { .. })) {
            self.apply(a)?;
        }
        self.columns(actions, exprs, old, missing)?;
        actions.iter().filter(|a| !matches!(a, AlterAction::TableOption(..) | AlterAction::Convert { .. })).try_for_each(|a| self.apply(a))
    }

    fn apply(&mut self, a: &AlterAction) -> Result<(), String> {
        match a {
            AlterAction::Column { def, .. } => {
                self.add_checks(&def.checks)?;
                self.keys_behind(def)?;
            }
            // (Done by `drops` and `columns`.)
            AlterAction::DropColumn(_) | AlterAction::RenameColumn { .. } | AlterAction::Default { .. } | AlterAction::DropIndex(_) | AlterAction::DropPrimary | AlterAction::DropForeignKey(_) | AlterAction::DropConstraint(_) | AlterAction::DropCheck(_) | AlterAction::RenameIndex { .. } => {}
            AlterAction::Hint(None) | AlterAction::ByCopy | AlterAction::Force => {}
            AlterAction::Hint(Some(e)) => return Err(e.clone()),
            AlterAction::TableOption(k, v) => {
                // A new default for the table's texts: the columns there are
                // keep theirs, now written out (as MySQL).
                if k == "DEFAULT CHARSET" || k == "COLLATE" {
                    self.pin_texts();
                    let (charset, collate) = match k.as_str() {
                        "COLLATE" => (charset_of(opt_text(v)), opt_text(v).to_ascii_lowercase()),
                        _ => (opt_text(v).to_ascii_lowercase(), default_collation(opt_text(v))),
                    };
                    self.set_texts_default(&charset, &collate);
                } else {
                    self.set_option(k, Some(v.clone()));
                }
            }
            AlterAction::Convert { charset, collate } => {
                crate::value::charset_pair(Some(charset), collate.as_deref())?;
                let charset = if charset.eq_ignore_ascii_case("DEFAULT") { "utf8mb4".to_string() } else { charset.to_ascii_lowercase() };
                let collate = collate.as_deref().map(str::to_ascii_lowercase).unwrap_or_else(|| default_collation(&charset));
                if !collate.starts_with(&format!("{}_", charset)) && !(charset == "binary" && collate == "binary") {
                    return Err(format!("COLLATION '{}' is not valid for CHARACTER SET '{}'", collate, charset));
                }
                let (table_cs, _) = self.texts_default();
                let new_len = charset_bytes(&charset);
                for c in self.cols.iter_mut() {
                    let Some(col) = column_ast(&c.name, &c.src) else { continue };
                    if !is_text(&col.ty.base) {
                        continue;
                    }
                    let old_cs = col.charset.clone().or_else(|| col.collate.as_deref().map(charset_of)).unwrap_or_else(|| table_cs.clone());
                    let mut src = strip_charsets(&c.src);
                    // To binary: the text types become their byte types, as
                    // MySQL (CHAR(3) is BINARY(3), TEXT a BLOB); ENUM and SET stay.
                    if charset == "binary" {
                        let arg = |d: u32| col.ty.args.first().copied().unwrap_or(d);
                        let to = match col.ty.base {
                            Base::Char => Some(format!("BINARY({})", arg(1))),
                            Base::Varchar => Some(format!("VARBINARY({})", arg(1))),
                            Base::TinyText => Some("TINYBLOB".into()),
                            Base::Text => Some("BLOB".into()),
                            Base::MediumText => Some("MEDIUMBLOB".into()),
                            Base::LongText => Some("LONGBLOB".into()),
                            _ => None,
                        };
                        if let Some(to) = to {
                            src = format!("{}{}", to, &src[type_end(&src)..]);
                        }
                        c.src = src;
                        continue;
                    }
                    // A TEXT whose characters would no longer fit grows, as
                    // MySQL (latin1 TEXT into utf8mb4: MEDIUMTEXT).
                    let (old_len, cap) = (charset_bytes(&old_cs), match col.ty.base {
                        Base::TinyText => Some(255u64),
                        Base::Text => Some(65_535),
                        Base::MediumText => Some(16_777_215),
                        _ => None,
                    });
                    if let Some(cap) = cap.filter(|_| new_len > old_len) {
                        let need = cap / old_len * new_len;
                        let to = [(255u64, "TINYTEXT"), (65_535, "TEXT"), (16_777_215, "MEDIUMTEXT"), (u64::MAX, "LONGTEXT")].into_iter().find(|(c, _)| *c >= need).map(|(_, n)| n).unwrap_or("LONGTEXT");
                        let word = src.split(|ch: char| !ch.is_ascii_alphanumeric()).next().unwrap_or("").len();
                        src = format!("{}{}", to, &src[word..]);
                    }
                    c.src = src;
                }
                self.set_texts_default(&charset, &collate);
            }
            AlterAction::RenameTable(_) => return Err("RENAME TO is refnames::alter_and_rename's".into()),
            AlterAction::Enforce { check, name, enforced } => {
                let i = find(&self.checks, name).ok_or_else(|| if *check { format!("Check constraint '{}' is not found in the table.", name) } else { format!("Constraint '{}' does not exist.", name) })?;
                self.checks[i].1.enforced = *enforced;
            }
            AlterAction::ShowIndex { name, visible } => {
                if !visible && name.eq_ignore_ascii_case("PRIMARY") && self.primary.is_some() {
                    return Err("A primary key index cannot be invisible".into());
                }
                let i = find(&self.indexes, name).ok_or_else(|| format!("Key '{}' doesn't exist in table '{}'", name, self.short))?;
                self.indexes[i].1.invisible = !visible;
            }
            AlterAction::Add(def) => match def.elements.first() {
                Some((Elem::Primary, _)) => {
                    if self.primary.is_some() {
                        return Err("Multiple primary key defined".into());
                    }
                    self.primary = def.indexes.iter().find(|i| i.kind == IndexKind::Primary).cloned();
                }
                Some((Elem::Index(i), _)) => {
                    let ix = Index { number: None, ..def.indexes[*i].clone() };
                    let name = match &ix.name {
                        Some(n) if find(&self.indexes, n).is_some() || n.eq_ignore_ascii_case("PRIMARY") => return Err(format!("Duplicate key name '{}'", n)),
                        Some(n) => n.clone(),
                        None => key_name(&ix, &self.indexes),
                    };
                    self.indexes.push((name, ix));
                }
                Some((Elem::ForeignKey(i), _)) => {
                    let fk = def.foreign_keys[*i].clone();
                    let name = match &fk.name {
                        Some(n) if find(&self.fks, n).is_some() => return Err(format!("Duplicate foreign key constraint name '{}'", n)),
                        Some(n) => n.clone(),
                        None => {
                            let pre = format!("{}_ibfk_", self.short);
                            let max = self.fks.iter().filter_map(|(n, _)| n.strip_prefix(&pre).and_then(|x| x.parse::<u32>().ok())).max().unwrap_or(0);
                            format!("{}{}", pre, max + 1)
                        }
                    };
                    self.fks.push((name, fk));
                }
                Some((Elem::Check(_), _)) => self.add_checks(&def.checks)?,
                _ => return Err("ALTER TABLE ADD: nothing to add".into()),
            },
        }
        Ok(())
    }
}

/// A column's text without its own keys, and whether it was a PRIMARY and a
/// UNIQUE one.
fn column_src(def: &CreateTable) -> Result<(String, bool, bool), String> {
    strip_inline(def.elements.first().map_or("", |(_, s)| s))
}

/// The prefix of a key on `n`, a column of `old`, now that `c` is in its
/// place: MySQL keeps the length the key had, or the whole column's.
fn prefix_in(old: &TableDef, n: &str, prefix: Option<u32>, c: &WCol) -> Result<Option<u32>, String> {
    let (Some(at), Some(ast)) = (old.column(n), column_ast(&c.name, &c.src)) else { return Ok(prefix) };
    let kind = |t| Kind::from_type(t, crate::value::TextMode::default());
    // (A text or bytes: its length, if it has one.)
    let length = |k: &Kind| match k {
        Kind::Text { members: None, max_chars, .. } => Some(*max_chars),
        Kind::Bytes { max, .. } => Some(max.filter(|m| *m < 65_535).map(|m| m as u32)),
        _ => None,
    };
    let to = kind(&ast.ty);
    if c.origin.is_some() {
        return Ok(prefix.filter(|p| length(&to).is_some_and(|l| l.is_none_or(|l| l > *p))));
    }
    let was = &old.columns[at];
    let len = match &was.kind {
        Kind::Text { members: Some(_), .. } => return Ok(None),
        k => match (prefix, length(k)) {
            (Some(p), _) => p,
            (None, Some(l)) => l.unwrap_or(0),
            (None, None) => crate::query::explain::part_len(old, &Part { col: at, prefix: None, desc: false }) - u32::from(was.nullable),
        },
    };
    let fits = match length(&to) {
        Some(None) => return Ok(Some(len)),
        Some(Some(l)) if l > len => return Ok(Some(len)),
        Some(Some(l)) => l == len,
        None => {
            let mut now = old.clone();
            (now.columns[at].kind, now.columns[at].stamp, now.columns[at].nullable) = (to, ast.ty.base == Base::Timestamp, false);
            crate::query::explain::part_len(&now, &Part { col: at, prefix: None, desc: false }) == len
        }
    };
    if fits { Ok(None) } else { Err("Incorrect prefix key; the used key part isn't a string, the used length is longer than the key part, or the storage engine doesn't support unique prefix keys".into()) }
}

/// A NOT NULL column added to rows that have no value for it: MySQL's
/// implicit default for the type.
pub(crate) fn implicit_default(k: &Kind) -> Option<Value> {
    Some(match k {
        Kind::Int { .. } | Kind::Bit { .. } | Kind::Year => Value::Int(0),
        Kind::Dec { .. } => Value::Dec(0, 0),
        Kind::Float { .. } => Value::Float(0.0),
        Kind::Text { members: Some(m), .. } if !m.set => Value::Text(m.first().cloned().unwrap_or_default()),
        Kind::Text { .. } => Value::Text(String::new()),
        // (BINARY(n): n zero bytes, P191.)
        Kind::Bytes { max: Some(n), fixed: true } => Value::Bytes(vec![0; *n as usize]),
        Kind::Bytes { .. } => Value::Bytes(Vec::new()),
        Kind::Json => Value::Text("null".into()),
        _ => return None,
    })
}

/// Every key of table `id` (rows and index entries) in `rd`.
fn table_keys(rd: &dyn Reader, id: u32) -> Vec<(Vec<u8>, Vec<u8>)> {
    let start = id.to_be_bytes().to_vec();
    let end = prefix_end(&start);
    let mut out = Vec::new();
    let mut from = start;
    loop {
        let page = rd.scan(&from, &end, 10_000);
        let full = page.len() == 10_000;
        if let Some((k, _)) = page.last() {
            from = k.clone();
            from.push(0);
        }
        out.extend(page);
        if !full {
            return out;
        }
    }
}

pub(crate) fn alter(a: &AlterTable, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let name = qualify(s, &a.name);
    let old = cat.get(&name).cloned().ok_or_else(|| cat.missing(&name))?;
    let old_sql = cat.create_sql.get(&name).cloned().unwrap_or_default();
    let Some(Stmt::CreateTable(ct)) = crate::parse_script(&old_sql).map_err(|e| e.to_string())?.into_iter().next().map(|p| p.stmt) else {
        return Err(format!("catalog entry for {} is not a CREATE TABLE", name));
    };
    let mut w = Work::from(&ct, &old)?;
    let before_fks = w.fks.clone();
    let had: Vec<(String, Index)> = w.primary.iter().map(|p| ("PRIMARY".to_string(), p.clone())).chain(w.indexes.iter().cloned()).collect();
    // Generated columns' expressions name columns too.
    let exprs: Vec<(String, Expr)> = ct.columns.iter().filter_map(|c| c.generated.as_ref().map(|(e, _)| (c.name.clone(), e.clone()))).collect();
    // Does it change the checks and nothing else?
    let mut checks_only = true;
    for act in &a.actions {
        checks_only &= match act {
            AlterAction::Add(def) => matches!(def.elements.first(), Some((Elem::Check(_), _))),
            AlterAction::DropConstraint(n) => find(&w.fks, n).is_none() && find(&w.checks, n).is_some(),
            AlterAction::DropCheck(_) | AlterAction::Enforce { .. } | AlterAction::ByCopy => true,
            _ => false,
        };
    }
    let db = name.split_once('.').map_or("", |(db, _)| db);
    let mut actions = a.actions.clone();
    for action in &mut actions {
        if let AlterAction::Add(def) = action {
            for fk in &mut def.foreign_keys {
                fk.ref_table = crate::ddl::ref_target(&fk.ref_table, db);
            }
        }
    }
    w.apply_all(&actions, &exprs, &old)?;
    w.fk_indexes(&before_fks, &had)?;
    w.name_checks();
    let sql = w.sql();
    let Some(Stmt::CreateTable(new_ct)) = crate::parse_script(&sql).map_err(|e| format!("ALTER TABLE built a statement nadb cannot read back ({}): {}", e, sql))?.into_iter().next().map(|p| p.stmt) else {
        return Err("ALTER TABLE built no CREATE TABLE".into());
    };
    charsets(&new_ct)?;
    crate::catalog::check_column_exprs(&new_ct)?;
    let new = TableDef::new(&new_ct, old.id, &name)?;
    let gone: Vec<u16> = old.indexes.iter().map(|o| o.id).filter(|id| new.indexes.iter().all(|n| n.id != *id)).collect();
    let new = Arc::new(TableDef { numbered: old.numbered || !gone.is_empty(), ..new });
    let sql = crate::fulltext::versioned(&new, sql);
    crate::checks::validate(&new, cat)?;
    let mut cat2 = cat.clone();
    Arc::make_mut(&mut cat2.tables).insert(name.clone(), new.clone());
    // Where each new column's values come from.
    let from: Vec<Option<usize>> = new
        .columns
        .iter()
        .map(|c| match c.name == HIDDEN_ROW {
            // A table still without a primary key keeps its rows' ids.
            true => old.hidden_key().then(|| old.columns.len() - 1),
            false => w.cols.iter().find(|x| x.name.eq_ignore_ascii_case(&c.name)).and_then(|x| x.origin.as_ref()).and_then(|o| old.column(o)),
        })
        .collect();
    // (The keys of other tables that refer to a renamed column follow.)
    let followed = crate::refnames::follow(&mut cat2, &old, &new, &from)?;
    crate::fk::still_referred(cat, &cat2, (&old, &new), &from)?;
    if !s.no_fk_checks {
        crate::fk::check_create(&cat2, &new)?;
        crate::fk::check_referrers(&cat2, &new)?;
    }
    crate::bycopy::stays_virtual(&old, &new, &from)?;
    // A default that a column of this ALTER cannot hold is refused now, not at
    // the next INSERT (MySQL's 1067), whatever else the statement does. (One
    // that stays as it is, is not looked at.)
    for (c, at) in new.columns.iter().zip(&from) {
        if at.is_none_or(|i| { let was = &old.columns[i]; was.default != c.default || was.kind != c.kind || was.nullable != c.nullable }) {
            crate::exec::check_default(c)?;
        }
    }
    let by_copy = crate::bycopy::copies(a, (&ct, &old), (&new_ct, &new), &from, !s.no_fk_checks);
    if by_copy && crate::refnames::of_a_key(cat, &old, &new, &from) {
        return Err("ALGORITHM=COPY is not supported. Reason: Columns participating in a foreign key are renamed. Try ALGORITHM=INPLACE.".into());
    }
    let counted = || altered(if by_copy { rd.count(&prefix(old.id, 0), &prefix(old.id, 1)) as u64 } else { 0 });

    // A value the column cannot hold is refused now, not at the next INSERT
    // (MySQL's 1067).
    for act in &a.actions {
        let AlterAction::Default { column, value: Some(_) } = act else { continue };
        let Some(c) = new.column(column).map(|i| &new.columns[i]) else { continue };
        crate::exec::check_default(c)?;
    }

    // AUTO_INCREMENT=n: the next id is n, or past the ids used (MySQL).
    let mut counter = None;
    for act in &a.actions {
        let AlterAction::TableOption(k, val) = act else { continue };
        if k == "AUTO_INCREMENT" {
            let n: u64 = opt_text(val).parse().map_err(|_| format!("Incorrect value for AUTO_INCREMENT: '{}'", opt_text(val)))?;
            let used = rd.get(&catalog_autoinc_key(old.id)).and_then(|b| b.get(..8).map(|x| u64::from_le_bytes(x.try_into().unwrap()))).unwrap_or(0);
            counter = Some(n.saturating_sub(1).max(used));
        }
    }
    let count_on = |batch: &mut Batch| {
        if let Some(n) = counter {
            batch.put(catalog_autoinc_key(old.id), n.to_le_bytes().to_vec());
        }
    };

    // Where MySQL writes every row again it asks each for its parent. That
    // goes the long way round below, so that a big table takes it in steps.
    let asks = by_copy && !s.no_fk_checks && crate::refnames::to_ask(&cat2, &old, &new, &from, true).is_some();

    // Only defaults change: the rows stay as they are (as MySQL, which
    // changes no row either), so a table of any size takes it at once.
    if !asks && a.actions.iter().all(|x| matches!(x, AlterAction::Default { .. } | AlterAction::Hint(_) | AlterAction::ByCopy | AlterAction::TableOption(..))) {
        let mut batch = Batch::default();
        let mut v = old.id.to_be_bytes().to_vec();
        v.extend_from_slice(sql.as_bytes());
        batch.put(catalog_table_key(&name), v);
        crate::refnames::put(&mut batch, &followed);
        count_on(&mut batch);
        return Ok((batch, counted()));
    }
    // Only checks change: the rows are asked those now enforced and stay as
    // they are, whatever the size of the table.
    if checks_only && !asks {
        let fresh: Vec<&crate::checks::CheckDef> = new.checks.iter().filter(|c| c.active() && !c.asked_in(&old)).collect();
        if !fresh.is_empty() {
            let mut bad = None;
            rd.visit(&prefix(old.id, 0), &prefix(old.id, 1), &mut |_, v| {
                bad = row_decode(v, new.columns.len()).and_then(|vals| crate::checks::check_some(&new, &fresh, &vals, ctx)).err();
                bad.is_none()
            });
            if let Some(e) = bad {
                return Err(e);
            }
        }
        let mut batch = Batch::default();
        let mut v = old.id.to_be_bytes().to_vec();
        v.extend_from_slice(sql.as_bytes());
        batch.put(catalog_table_key(&name), v);
        crate::refnames::put(&mut batch, &followed);
        return Ok((batch, counted()));
    }
    // Other names, and new columns at the end that are NULL in the rows there
    // are: a row says which columns it holds, so none changes.
    // (A temporary table's entries are not the sweep's.)
    if !by_copy && (gone.is_empty() || crate::ddl::indexes_numbered() && !old.temporary) && !a.actions.iter().any(|x| matches!(x, AlterAction::Force)) && rows_stay(&old, &new, &from) {
        let mut batch = Batch::default();
        let mut v = old.id.to_be_bytes().to_vec();
        v.extend_from_slice(sql.as_bytes());
        batch.put(catalog_table_key(&name), v);
        crate::refnames::put(&mut batch, &followed);
        // Indexes that went: their entries go later, a few at a time.
        for ix in gone {
            crate::ddl::leave_index(old.id, ix, &mut batch);
        }
        count_on(&mut batch);
        return Ok((batch, counted()));
    }
    let new_ai = w.cols.iter().any(|c| c.auto_increment && c.origin.is_none());
    let first_row = rd.scan(&prefix(old.id, 0), &prefix(old.id, 1), 1);
    if new_ai && !first_row.is_empty() {
        return Err("adding an AUTO_INCREMENT column to a table with rows is not supported yet".into());
    }
    // More rows than one entry should carry: copied a chunk at a time into a
    // new id, by `step`, and swapped in at the end (M3.7).
    let limit = copy_rows(&new);
    let (page, more) = rd.scan_page(&prefix(old.id, 0), &prefix(old.id, 1), limit + 1, false);
    let big = more || page.len() > limit || page.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > CHUNK_BYTES;
    drop(page);
    // Every entry is written again, so the indexes are numbered anew. Not under
    // the table's id where entries of a dropped one may still be cleared: that
    // would take the new ones with them. So it gets an id of its own, as a copy
    // has, and is one that every version can read.
    let next = rd.get(&catalog_next_id_key()).map(|v| u32::from_le_bytes(v[..4].try_into().unwrap())).unwrap_or(1);
    let moved = old.numbered && !(big && chunked());
    let (mut new, mut sql) = (new, sql);
    if new.numbered {
        w.indexes.iter_mut().for_each(|(_, ix)| ix.number = None);
        sql = w.sql();
        let Some(Stmt::CreateTable(ct)) = crate::parse_script(&sql).map_err(|e| e.to_string())?.into_iter().next().map(|p| p.stmt) else {
            return Err("ALTER TABLE built no CREATE TABLE".into());
        };
        new = Arc::new(TableDef::new(&ct, if moved { next } else { old.id }, &name)?);
        sql = crate::fulltext::versioned(&new, sql);
        Arc::make_mut(&mut cat2.tables).insert(name.clone(), new.clone());
    }
    if big && chunked() {
        let id = next;
        let c = Copying {
            name: name.clone(),
            old_id: old.id,
            new_id: id,
            sql,
            from: from.clone(),
            now: ctx.now.clone(),
            rng: ctx.rng,
            fk_checks: !s.no_fk_checks,
            by_copy,
            phase: Phase::Copy,
            at: prefix(old.id, 0),
            child: String::new(),
            rows: 0,
            clean: crate::rules::fresh(rd).filter(|_| crate::rules::stores(&new)),
        };
        let mut batch = Batch::default();
        batch.put(catalog_next_id_key(), (id + 1).to_le_bytes().to_vec());
        if new.indexes.iter().any(|i| i.fulltext) {
            batch.put(crate::fulltext::copy_key(old.id), vec![0, crate::fulltext::version_of(&new)]);
        }
        batch.put(catalog_altering_key(old.id), c.encode());
        // (If the copy fails the ids go on from there: a gap, no more.)
        count_on(&mut batch);
        return Ok((batch, Outcome { note: Some(COPYING.into()), ..Outcome::default() }));
    }
    let mut batch = Batch::default();
    let keys = table_keys(rd, old.id);
    let rows: Vec<&(Vec<u8>, Vec<u8>)> = keys.iter().filter(|(k, _)| k.starts_with(&prefix(old.id, 0))).collect();
    if rows.len() > ALTER_MAX_ROWS {
        return Err(format!("ALTER TABLE rewrites the whole table in one step; {} has {} rows, over the {} nadb allows for now", name, rows.len(), ALTER_MAX_ROWS));
    }
    if moved {
        batch.put(catalog_next_id_key(), (next + 1).to_le_bytes().to_vec());
        crate::ddl::leave_rows(old.id, &mut batch);
    } else {
        for (k, _) in &keys {
            batch.del(k.clone());
        }
    }
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    let mut written: Vec<Vec<Value>> = Vec::with_capacity(rows.len());
    for (row, (_, bytes)) in rows.into_iter().enumerate() {
        let vals = convert(&old, &new, &from, bytes, (row, by_copy), ctx)?;
        put_row(&new, &vals, &mut batch, &mut seen, None)?;
        written.push(vals);
    }
    // Rows must satisfy the foreign keys of the new definition (checked once
    // all are written, so a self-reference finds rows later in the scan).
    if let Some(new) = crate::refnames::to_ask(&cat2, &old, &new, &from, by_copy).filter(|_| !s.no_fk_checks) {
        for vals in &written {
            crate::fk::check_child(&cat2, &new, vals, None, rd, &batch)?;
        }
    }
    // Children in other tables must still find their parent under the new
    // definition (review of 95e2e62: a parent column changed to a binary
    // collation left a child 'ABC' under parent 'abc').
    if !s.no_fk_checks {
        for c in crate::refnames::referrers_to_ask(&cat2, &old, &new, &from) {
            for (_, bytes) in table_keys(rd, c.id).iter().filter(|(k, _)| k.starts_with(&prefix(c.id, 0))) {
                let vals = row_decode(bytes, c.columns.len())?;
                crate::fk::check_child(&cat2, &c, &vals, None, rd, &batch).map_err(|e| referrer_error(&name, &c.name, e))?;
            }
        }
    }
    let mut v = new.id.to_be_bytes().to_vec();
    v.extend_from_slice(sql.as_bytes());
    batch.put(catalog_table_key(&name), v);
    count_on(&mut batch);
    if moved {
        if let Some(n) = batch.changes.get(&catalog_autoinc_key(old.id)).cloned().flatten().or_else(|| rd.get(&catalog_autoinc_key(old.id))) {
            batch.put(catalog_autoinc_key(new.id), n);
        }
        batch.del(catalog_autoinc_key(old.id));
    }
    crate::rules::begin(&new, rd, &mut batch);
    crate::refnames::put(&mut batch, &followed);
    Ok((batch, altered(if by_copy { written.len() as u64 } else { 0 })))
}

/// Are the rows and index entries of `old`, as they lie, those of `new`?
/// (`from`: the old column each new one is.)
fn rows_stay(old: &TableDef, new: &TableDef, from: &[Option<usize>]) -> bool {
    let had = old.columns.len();
    let same = |(i, c): (usize, &ColDef)| match old.columns.get(i) {
        Some(c0) => from[i] == Some(i) && c.kind == c0.kind && c.shown.digits == c0.shown.digits && c.stamp == c0.stamp && (c.nullable || !c0.nullable) && c.generated == c0.generated && c.auto_increment == c0.auto_increment,
        None => from[i].is_none() && c.nullable && matches!(c.default, None | Some(Default::Value(Lit::Null))) && c.generated.is_none() && !c.auto_increment && c.name != HIDDEN_ROW,
    };
    let parts = |a: &[Part], b: &[Part]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.col == b.col && a.prefix == b.prefix && a.desc == b.desc);
    // (One that is gone changes no entry of the others.)
    let keys = new.indexes.iter().all(|b| old.indexes.iter().any(|a| a.id == b.id && a.unique == b.unique && a.fulltext == b.fulltext && parts(&a.parts, &b.parts)));
    new.columns.len() >= had
        && new.columns.iter().enumerate().all(same)
        && parts(&old.pk, &new.pk)
        && keys
        && crate::refnames::same_keys(old, new, from)
        && new.checks.iter().filter(|c| c.active()).all(|c| c.asked_in(old))
}

fn referrer_error(name: &str, child: &str, e: String) -> String {
    format!("Cannot change table '{}': rows of {} would lose their parent: {}", name, child, e)
}

/// One old row under the new definition: values carried by column, new
/// columns given their default, generated ones computed, NOT NULL and the
/// checks asked.
fn convert(old: &TableDef, new: &TableDef, from: &[Option<usize>], bytes: &[u8], (row, by_copy): (usize, bool), ctx: &mut Ctx) -> Result<Vec<Value>, String> {
    let ov = row_decode(bytes, old.columns.len())?;
    let mut vals = Vec::with_capacity(new.columns.len());
    for (j, c) in new.columns.iter().enumerate() {
        let v = match from[j] {
            Some(i) if c.generated.is_none() => {
                // Text into bytes (CONVERT TO binary): the bytes of its own
                // character set, as MySQL (latin1 'é' is E9).
                let v = match (&ov[i], &old.columns[i].kind, &c.kind) {
                    (Value::Text(t), Kind::Text { cs, .. }, Kind::Bytes { .. }) => cs.encode(t).map(Value::Bytes).unwrap_or_else(|| ov[i].clone()),
                    // (An ENUM's '', its index 0, stays one in an ENUM.)
                    (Value::Text(t), Kind::Text { members: Some(a), .. }, Kind::Text { members: Some(b), .. }) if t.is_empty() && !a.set && !b.set => {
                        vals.push(Value::Text(String::new()));
                        continue;
                    }
                    (v, _, _) if c.kind == old.columns[i].kind && c.shown == old.columns[i].shown => v.clone(),
                    (v, _, _) => crate::recast::given(v.clone(), &crate::recast::Origin::of(&old.columns[i]), &c.kind, crate::recast::Way::Altered, &ctx.now).map_err(|e| crate::value::column_error(&c.name, e, row + 1))?,
                };
                // (Spaces too many are an error here, where a write cuts them.)
                if matches!((&v, &c.kind), (Value::Text(t), Kind::Text { fixed: false, .. }) if crate::value::spaces_from(t, &c.kind).is_some()) {
                    return Err(format!("Data truncated for column '{}' at row {}", c.name, row + 1));
                }
                v.coerce(&c.kind).and_then(|v| crate::adjust::fitted(v, c)).map_err(|e| {
                    if matches!(c.kind, Kind::Bytes { .. }) && matches!(old.columns[i].kind, Kind::Text { .. }) && e.contains("is longer than") {
                        // (Text into fewer bytes, as CHAR(3) utf16 into BINARY(3).)
                        format!("Data too long for column '{}' at row {}", c.name, row + 1)
                    } else {
                        crate::value::column_error(&c.name, e, row + 1).replacen("Data too long for", "Data truncated for", 1)
                    }
                })?
            }
            Some(_) => Value::Null,
            None if c.generated.is_some() => Value::Null,
            // (One that has lost its primary key: each row a new id.)
            None if c.name == HIDDEN_ROW => Value::Bytes(ctx.hidden_row_id(row)),
            None => {
                // (MySQL refuses it too: whose connection the rows that are there
                // should name, nobody can say.)
                if matches!(&c.default, Some(Default::Expr(e)) if crate::exec::asks_connection(e)) {
                    return Err("Statement is unsafe because it uses a system function that may return a different value on the replica.".into());
                }
                let d = default_value(c, ctx, &Session::default())?;
                if d.is_null() && !c.nullable {
                    implicit_default(&c.kind).map(|v| v.coerce(&c.kind)).transpose()?.ok_or_else(|| format!("Invalid use of NULL value: column '{}' has no default for the existing rows", c.name))?
                } else {
                    d
                }
            }
        };
        vals.push(v);
    }
    for (ci, c) in new.columns.iter().enumerate() {
        if let Some((e, _)) = &c.generated {
            vals[ci] = crate::query::generate(e, c, new, &vals, (1, ctx.writes), ctx)?;
        }
    }
    for (ci, c) in new.columns.iter().enumerate() {
        if !c.nullable && vals[ci].is_null() {
            return Err(match by_copy {
                true => format!("Data truncated for column '{}' at row {}", c.name, row + 1),
                false => format!("Invalid use of NULL value: column '{}' has NULL in existing rows", c.name),
            });
        }
    }
    crate::checks::check_row(new, &vals, ctx)?;
    Ok(vals)
}

/// Write a converted row and its index entries, refusing a key already
/// taken: in this entry (`seen`), or, for a copy in chunks, by an earlier
/// chunk (`store`).
fn put_row(new: &TableDef, vals: &[Value], batch: &mut Batch, seen: &mut HashSet<Vec<u8>>, store: Option<&dyn Reader>) -> Result<(), String> {
    let taken = |k: &Vec<u8>, seen: &mut HashSet<Vec<u8>>| !seen.insert(k.clone()) || store.is_some_and(|rd| rd.get(k).is_some());
    let pk = pk_bytes(new, vals);
    let rk = row_key(new, &pk);
    if taken(&rk, seen) {
        return Err(crate::exec::duplicate(new, None, vals));
    }
    batch.put(rk, row_encode(vals));
    for ix in &new.indexes {
        for (k, v, unique) in index_entries(new, ix, vals, &pk) {
            if unique && taken(&k, seen) {
                return Err(crate::exec::duplicate(new, Some(ix), vals));
            }
            batch.put(k, v);
        }
    }
    Ok(())
}

// ---------- ALTER of a table too big for one entry (M3.7) ----------
//
// The ALTER's own entry checks all an ALTER checks, takes a new table id
// and writes the copy's state (catalog_altering_key of the old id). Then
// `step`, run by the Peacekeeper's loop like ddl::sweep, copies the rows a
// chunk at a time into the new id (Phase::Copy), asks the foreign keys of
// the new definition of every copied row (Phase::OwnKeys: a row may name
// one copied after it) and the rows of tables whose keys point at it
// (Phase::Referrers), then swaps: the name points at the new id, the
// AUTO_INCREMENT counter moves, the old id goes to the sweep. Foreign keys
// and views name the table, not its id: they follow. Everything a step
// needs is in the state and the store, so the copy goes on after the
// client has gone and after a new Peacekeeper takes over. A failure drops
// the state and hands the new id to the sweep: the old table is as it
// was, and the error is the ALTER's. Until the end the table takes no
// write and no other DDL (refuse_while_copying; the server holds them
// back, waiting as for a lock).

/// Rows and bytes one step copies at most.
pub const CHUNK_ROWS: usize = 5_000;
pub const CHUNK_BYTES: usize = 1 << 20;
/// The server checks this against codec::MAX_ENTRY at compile time.
pub const MAX_COPY_ENTRY: usize = 63 << 20;

/// Outcome.note of an ALTER whose copy goes on in steps: its client is
/// answered by the step that ends it.
pub const COPYING: &str = "copying in steps";

/// Set by a server that runs `step`: before that, a big ALTER is one entry
/// as before (up to ALTER_MAX_ROWS).
pub static CHUNKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    /// Tests: chunks of this many rows on this thread (0: as the server).
    pub(crate) static TEST_CHUNK_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn copy_rows(t: &TableDef) -> usize {
    if t.indexes.iter().any(|i| i.fulltext) { chunk_rows().min(128) } else { chunk_rows() }
}

fn chunk_rows() -> usize {
    match TEST_CHUNK_ROWS.with(|c| c.get()) {
        0 => CHUNK_ROWS,
        n => n,
    }
}

fn chunked() -> bool {
    !IN_ONE.with(|c| c.get()) && (TEST_CHUNK_ROWS.with(|c| c.get()) != 0 || CHUNKED.load(std::sync::atomic::Ordering::Relaxed))
}

thread_local! {
    /// An ALTER of a temporary table: in one step, whatever its size (the
    /// steps read the tables of the catalog, which it is not one of).
    static IN_ONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `f` with every ALTER in it done in one step.
pub(crate) fn in_one_step<T>(f: impl FnOnce() -> T) -> T {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            IN_ONE.with(|c| c.set(self.0));
        }
    }
    let _back = Back(IN_ONE.with(|c| c.replace(true)));
    f()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Copy,
    OwnKeys,
    Referrers,
}

#[derive(Clone, Debug, PartialEq)]
struct Copying {
    name: String,
    old_id: u32,
    new_id: u32,
    /// The new CREATE TABLE.
    sql: String,
    from: Vec<Option<usize>>,
    /// The ALTER's time and random seed: a default of NOW() or UUID() is
    /// what it was at the ALTER, in every chunk.
    now: String,
    rng: u64,
    fk_checks: bool,
    /// The answer counts the rows (bycopy.rs).
    by_copy: bool,
    phase: Phase,
    /// The next key to read.
    at: Vec<u8>,
    /// Phase::Referrers: the table being read.
    child: String,
    rows: u64,
    /// The mark of the new table, whose values are all worked out by the copy
    /// (rules.rs; another version that goes on with it leaves this out).
    clean: Option<Vec<u8>>,
}

/// The definition of an in-progress ALTER in a backup catalog.
pub(crate) fn copy_sql(raw: &[u8]) -> Option<String> {
    Copying::decode(raw).map(|c| c.sql)
}

/// The table that a batch begins to copy, and its new CREATE TABLE.
pub(crate) fn begins(batch: &Batch) -> Option<(String, String)> {
    let p = catalog_altering_prefix();
    let (_, v) = batch.changes.range(p.clone()..prefix_end(&p)).next()?;
    Copying::decode(v.as_ref()?).map(|c| (c.name, c.sql))
}

impl Copying {
    const VERSION: u8 = 1;

    fn encode(&self) -> Vec<u8> {
        let mut o = vec![Self::VERSION, self.phase as u8, self.fk_checks as u8 | (self.by_copy as u8) << 1];
        o.extend_from_slice(&self.old_id.to_be_bytes());
        o.extend_from_slice(&self.new_id.to_be_bytes());
        o.extend_from_slice(&self.rng.to_be_bytes());
        o.extend_from_slice(&self.rows.to_be_bytes());
        for b in [self.name.as_bytes(), self.sql.as_bytes(), self.now.as_bytes(), &self.at, self.child.as_bytes()] {
            o.extend_from_slice(&(b.len() as u32).to_be_bytes());
            o.extend_from_slice(b);
        }
        o.extend_from_slice(&(self.from.len() as u32).to_be_bytes());
        for f in &self.from {
            o.extend_from_slice(&f.map_or(u32::MAX, |i| i as u32).to_be_bytes());
        }
        o.extend_from_slice(self.clean.as_deref().unwrap_or_default());
        o
    }

    fn decode(b: &[u8]) -> Option<Copying> {
        let mut at = 0usize;
        let mut take = |n: usize| -> Option<&[u8]> {
            let x = b.get(at..at.checked_add(n)?)?;
            at += n;
            Some(x)
        };
        let head = take(3)?;
        if head[0] != Self::VERSION {
            return None;
        }
        let phase = match head[1] {
            0 => Phase::Copy,
            1 => Phase::OwnKeys,
            2 => Phase::Referrers,
            _ => return None,
        };
        let (fk_checks, by_copy) = (head[2] & 1 != 0, head[2] & 2 != 0);
        let u32_ = |x: &[u8]| u32::from_be_bytes(x.try_into().unwrap());
        let u64_ = |x: &[u8]| u64::from_be_bytes(x.try_into().unwrap());
        let old_id = u32_(take(4)?);
        let new_id = u32_(take(4)?);
        let rng = u64_(take(8)?);
        let rows = u64_(take(8)?);
        let mut parts = Vec::new();
        for _ in 0..5 {
            let n = u32_(take(4)?) as usize;
            parts.push(take(n)?.to_vec());
        }
        let n = u32_(take(4)?) as usize;
        let mut from = Vec::with_capacity(n);
        for _ in 0..n {
            from.push(Some(u32_(take(4)?)).filter(|&i| i != u32::MAX).map(|i| i as usize));
        }
        let clean = match b.get(at..)? {
            [] => None,
            c if c.len() == crate::rules::MARK => Some(c.to_vec()),
            _ => return None,
        };
        let text = |v: Vec<u8>| String::from_utf8(v).ok();
        let mut parts = parts.into_iter();
        Some(Copying {
            name: text(parts.next()?)?,
            sql: text(parts.next()?)?,
            now: text(parts.next()?)?,
            at: parts.next()?,
            child: text(parts.next()?)?,
            old_id,
            new_id,
            rng,
            rows,
            from,
            phase,
            fk_checks,
            by_copy,
            clean,
        })
    }
}

#[cfg(test)]
pub(crate) fn tests_round_trip() {
    let c = Copying { name: "app.t".into(), old_id: 7, new_id: 9, sql: "CREATE TABLE t (id INT PRIMARY KEY)".into(), from: vec![Some(0), None, Some(3)], now: "2026-12-27 00:00:00.000000".into(), rng: 42, fk_checks: true, by_copy: true, phase: Phase::Referrers, at: vec![0, 0, 0, 9, 0, 0, 1, 0], child: "app.k".into(), rows: 12, clean: Some(vec![7; crate::rules::MARK]) };
    assert_eq!(Copying::decode(&c.encode()), Some(c.clone()));
    let b = c.encode();
    for n in 0..b.len() {
        // (Without its last part it is one of a version before the marks.)
        let older = (n + crate::rules::MARK == b.len()).then(|| Copying { clean: None, ..c.clone() });
        assert_eq!(Copying::decode(&b[..n]), older, "cut at {}", n);
    }
}

/// What a step did.
#[derive(Debug)]
pub enum Step {
    /// A chunk: rows copied or checked so far.
    Chunk { batch: Batch, table: String, rows: u64 },
    /// The swap: the ALTER is done.
    Done { batch: Batch, table: String, rows: u64 },
    /// The ALTER failed: the batch drops its copy; `error` is its answer.
    Failed { batch: Batch, table: String, error: String },
}

impl Step {
    /// As a statement's outcome: `affected` is 1 while there is more to do;
    /// the note of the last step is `ended`'s to read, and `matched` the rows
    /// its answer counts.
    pub fn outcome(self) -> (Batch, Outcome) {
        match self {
            Step::Chunk { batch, .. } => (batch, Outcome { affected: 1, ..Outcome::default() }),
            Step::Done { batch, table, rows } => (batch, Outcome { affected: 1, matched: rows, note: Some(format!("{}\0", table)), ..Outcome::default() }),
            Step::Failed { batch, table, error } => (batch, Outcome { affected: 1, note: Some(format!("{}\0{}", table, error)), ..Outcome::default() }),
        }
    }
}

/// The answer of an ALTER that counts so many rows.
pub fn altered(rows: u64) -> Outcome {
    Outcome { affected: rows, note: Some(crate::bycopy::records(rows)), ..Outcome::default() }
}

/// Of a step's note: the table whose ALTER it ended, and why it failed.
pub fn ended(note: &str) -> Option<(&str, Option<&str>)> {
    note.split_once('\0').map(|(t, e)| (t, Some(e).filter(|e| !e.is_empty())))
}

/// The table whose copy a batch starts.
pub fn starts(batch: &Batch) -> Option<String> {
    let p = catalog_altering_prefix();
    batch.changes.range(p.clone()..prefix_end(&p)).find_map(|(_, v)| v.as_deref().and_then(Copying::decode)).map(|c| c.name)
}

/// What a write is told whose table is being copied.
pub fn is_copying(error: &str) -> bool {
    error.starts_with("Lock wait timeout exceeded") && error.ends_with("is being altered)")
}

/// The tables ALTERs are copying, by full name.
pub fn copying(rd: &dyn Reader) -> Vec<String> {
    let p = catalog_altering_prefix();
    rd.scan(&p, &prefix_end(&p), usize::MAX).iter().filter_map(|(_, v)| Copying::decode(v)).map(|c| c.name).collect()
}

/// The next step of the oldest-started copy, None when there is none.
pub fn step(cat: &Catalog, rd: &dyn Reader) -> Option<Step> {
    // (While a backup is being restored its tables are not all there yet.)
    if cat.unfinished.is_some() {
        return None;
    }
    let p = catalog_altering_prefix();
    let (key, v) = rd.scan(&p, &prefix_end(&p), 1).pop()?;
    let marker = key.last_chunk::<4>().map(|id| crate::fulltext::copy_key(u32::from_be_bytes(*id)));
    let clear = |b: &mut Batch| {
        if let Some(k) = marker.as_ref().filter(|k| rd.get(k).is_some()) {
            b.del(k.clone());
        }
    };
    let fail = |table: String, new_id: u32, error: String| {
        let mut batch = Batch::default();
        batch.del(key.clone());
        clear(&mut batch);
        crate::ddl::leave_rows(new_id, &mut batch);
        Step::Failed { batch, table, error }
    };
    let Some(mut c) = Copying::decode(&v) else {
        // A state this build cannot read: drop it (the old table is whole).
        let mut batch = Batch::default();
        batch.del(key.clone());
        clear(&mut batch);
        return Some(Step::Failed { batch, table: String::new(), error: "ALTER TABLE stopped: its copy's state is unreadable".into() });
    };
    let Some(old) = cat.get(&c.name).filter(|t| t.id == c.old_id).cloned() else {
        return Some(fail(c.name.clone(), c.new_id, format!("ALTER TABLE stopped: table {} changed while it was copied", c.name)));
    };
    let new = match crate::parse_script(&c.sql).map_err(|e| e.to_string()).and_then(|mut v| match v.drain(..).next().map(|p| p.stmt) {
        Some(Stmt::CreateTable(ct)) => {
            let def = TableDef::new(&ct, c.new_id, &c.name)?;
            crate::fulltext::unversioned(&def, &c.sql)?;
            Ok(Arc::new(def))
        }
        _ => Err("not a CREATE TABLE".into()),
    }) {
        Ok(t) => t,
        Err(e) => return Some(fail(c.name.clone(), c.new_id, format!("ALTER TABLE stopped: {}", e))),
    };
    let mut cat2 = cat.clone();
    Arc::make_mut(&mut cat2.tables).insert(c.name.clone(), new.clone());
    let followed = match crate::refnames::follow(&mut cat2, &old, &new, &c.from) {
        Ok(f) => f,
        Err(e) => return Some(fail(c.name.clone(), c.new_id, format!("ALTER TABLE stopped: {}", e))),
    };
    // (New hidden row ids keep one salt through the copy: rows stay in
    // their order from chunk to chunk.)
    let mut ctx = Ctx { now: c.now.clone(), rng: c.rng, row_salt: Some(c.new_id as u64), ..Ctx::default() };
    let mut batch = Batch::default();
    let began = std::time::Instant::now();
    let r: Result<(), String> = (|| {
        match c.phase {
            Phase::Copy => {
                let end = prefix(c.old_id, 1);
                // A short text can generate many more entries than a row
                // with ordinary keys. Bound both the work and the batch
                // that the event loop will apply before its next turn.
                let words = new.indexes.iter().any(|i| i.fulltext);
                let fixed_rows = TEST_CHUNK_ROWS.with(|n| n.get() != 0);
                let budget = std::time::Duration::from_millis(if words { 4 } else { 50 });
                let (page, more) = rd.scan_page(&c.at, &end, copy_rows(&new), false);
                let mut seen = HashSet::new();
                let mut bytes = 0;
                let mut stopped = None;
                // Size of the copy marker without its variable resume key.
                let mut encoded = if words { 9 + key.len() + c.encode().len() - c.at.len() } else { 0 };
                for (i, (k, v)) in page.iter().enumerate() {
                    let rng = ctx.rng;
                    let vals = convert(&old, &new, &c.from, v, (c.rows as usize, c.by_copy), &mut ctx)?;
                    if words {
                        // A wide PK repeats for every word. Keep the next row
                        // separate until we know that it fits with the others.
                        let mut row = Batch::default();
                        put_row(&new, &vals, &mut row, &mut seen, Some(rd))?;
                        encoded += row.encoded_len() - 5;
                        if i > 0 && encoded + 5 + k.len() + 1 > MAX_COPY_ENTRY {
                            ctx.rng = rng;
                            stopped = Some([page[i - 1].0.as_slice(), &[0]].concat());
                            break;
                        }
                        if batch.is_empty() {
                            batch = row;
                        } else {
                            batch.changes.extend(row.changes);
                        }
                    } else {
                        put_row(&new, &vals, &mut batch, &mut seen, Some(rd))?;
                    }
                    c.rows += 1;
                    bytes += v.len();
                    if !fixed_rows && ((words && batch.changes.len() >= 2048) || bytes >= CHUNK_BYTES || began.elapsed() >= budget) {
                        stopped = Some([k.as_slice(), &[0]].concat());
                        break;
                    }
                }
                match (stopped, page.last()) {
                    (Some(at), _) => c.at = at,
                    (None, Some((k, _))) if more => c.at = [k.as_slice(), &[0]].concat(),
                    _ => {
                        c.phase = Phase::OwnKeys;
                        c.at = prefix(c.new_id, 0);
                    }
                }
                // (The next rows of the copy keep the seed's sequence.)
                c.rng = ctx.rng;
            }
            Phase::OwnKeys => {
                let Some(new) = crate::refnames::to_ask(&cat2, &old, &new, &c.from, c.by_copy).filter(|_| c.fk_checks) else {
                    c.phase = Phase::Referrers;
                    c.at = Vec::new();
                    return Ok(());
                };
                let (page, more) = rd.scan_page(&c.at, &prefix(c.new_id, 1), chunk_rows(), false);
                let mut stopped = None;
                for (i, (k, v)) in page.iter().enumerate() {
                    let vals = row_decode(v, new.columns.len())?;
                    crate::fk::check_child(&cat2, &new, &vals, None, rd, &batch)?;
                    if i + 1 < page.len() && TEST_CHUNK_ROWS.with(|n| n.get() == 0) && began.elapsed() >= std::time::Duration::from_millis(50) {
                        stopped = Some(k);
                        break;
                    }
                }
                match stopped.or(page.last().filter(|_| more).map(|r| &r.0)) {
                    Some(k) => c.at = [k.as_slice(), &[0]].concat(),
                    _ => {
                        c.phase = Phase::Referrers;
                        c.at = Vec::new();
                    }
                }
            }
            Phase::Referrers => {
                let kids: Vec<Arc<TableDef>> = if c.fk_checks { crate::refnames::referrers_to_ask(&cat2, &old, &new, &c.from) } else { Vec::new() };
                // The table being read, or the next one by name.
                let Some(kid) = kids.iter().find(|k| c.child.is_empty() || k.name.as_str() >= c.child.as_str()).cloned() else {
                    // (A policy may have been made while it was copied.)
                    crate::policy::fits(cat, &c.name, &new)?;
                    return swap(&c, &old, &mut batch, rd);
                };
                if kid.name != c.child {
                    c.child = kid.name.clone();
                    c.at = prefix(kid.id, 0);
                }
                let (page, more) = rd.scan_page(&c.at, &prefix(kid.id, 1), chunk_rows(), false);
                for (_, v) in &page {
                    let vals = row_decode(v, kid.columns.len())?;
                    crate::fk::check_child(&cat2, &kid, &vals, None, rd, &batch).map_err(|e| referrer_error(&c.name, &kid.name, e))?;
                }
                match page.last() {
                    Some((k, _)) if more => c.at = [k.as_slice(), &[0]].concat(),
                    _ => {
                        // On to the next table by name.
                        c.child = format!("{}\u{0}", kid.name);
                        c.at = Vec::new();
                    }
                }
            }
        }
        Ok(())
    })();
    if let Err(e) = r {
        return Some(fail(c.name.clone(), c.new_id, e));
    }
    if batch.changes.contains_key(&catalog_table_key(&c.name)) {
        crate::refnames::put(&mut batch, &followed);
        // (A table that is being copied itself has its new definition here.)
        for (k, v) in rd.scan(&p, &prefix_end(&p), usize::MAX) {
            if let Some(mut other) = Copying::decode(&v).filter(|o| o.old_id != c.old_id) {
                let sql = crate::refnames::follow_text(&other.sql, &other.name, &old, &new, &c.from);
                if sql != other.sql {
                    other.sql = sql;
                    batch.put(k, other.encode());
                }
            }
        }
        return Some(Step::Done { batch, table: c.name, rows: if c.by_copy { c.rows } else { 0 } });
    }
    batch.put(key.clone(), c.encode());
    // One TEXT can repeat a wide primary key thousands of times. If the
    // server refuses the internal step, it retries the same copy forever.
    // End the ALTER through the normal failure path while the old table
    // is still intact, so its caller gets 1197 and writers can resume.
    if new.indexes.iter().any(|i| i.fulltext) && batch.encoded_len() > MAX_COPY_ENTRY {
        return Some(fail(c.name, c.new_id, format!(
            "Multi-statement transaction required more than {} MiB of storage for a FULLTEXT copy step", MAX_COPY_ENTRY >> 20
        )));
    }
    Some(Step::Chunk { batch, table: c.name.clone(), rows: c.rows })
}

/// The copy is whole and checked: the name takes the new id.
fn swap(c: &Copying, old: &TableDef, batch: &mut Batch, rd: &dyn Reader) -> Result<(), String> {
    let mut v = c.new_id.to_be_bytes().to_vec();
    v.extend_from_slice(c.sql.as_bytes());
    batch.put(catalog_table_key(&c.name), v);
    if let Some(n) = rd.get(&catalog_autoinc_key(old.id)) {
        batch.put(catalog_autoinc_key(c.new_id), n);
        batch.del(catalog_autoinc_key(old.id));
    }
    if let Some(m) = &c.clean {
        crate::rules::put(c.new_id, m.clone(), batch);
    }
    crate::ddl::leave_rows(old.id, batch);
    if c.sql.starts_with("/*nadb-fulltext-") {
        batch.del(crate::fulltext::copy_key(old.id));
    }
    batch.del(catalog_altering_key(old.id));
    Ok(())
}

/// A batch that writes the rows of a table an ALTER is copying, or changes
/// its definition, is refused as a write that waited too long for a lock
/// (MySQL's 1205): its rows would be missing from the copy. exec::execute
/// asks it of every statement; a COMMIT's batch must be asked it too.
pub fn refuse_while_copying(batch: &Batch, rd: &dyn Reader) -> Result<(), String> {
    if batch.is_empty() {
        return Ok(());
    }
    let p = catalog_altering_prefix();
    for (k, v) in rd.scan(&p, &prefix_end(&p), usize::MAX) {
        let Some(c) = Copying::decode(&v) else { continue };
        let rows = c.old_id.to_be_bytes();
        let has = |x: &Vec<u8>| batch.changes.contains_key(x);
        let touched = batch.changes.range(rows.to_vec()..prefix_end(&rows)).next().is_some() || has(&catalog_table_key(&c.name)) || has(&catalog_dropped_key(c.old_id)) || has(&k);
        if touched {
            return Err(format!("Lock wait timeout exceeded; try restarting transaction (table {} is being altered)", c.name));
        }
    }
    Ok(())
}

fn opt_text(v: &OptVal) -> &str {
    match v {
        OptVal::Str(s) | OptVal::Word(s) => s,
    }
}

fn charset_of(collation: &str) -> String {
    collation.split('_').next().unwrap_or(collation).to_ascii_lowercase()
}

/// May a DECIMAL be made with these arguments? (Tables that are there have
/// what they have.)
pub(crate) fn decimal_args<N: TryInto<u64> + Copy>(args: &[N], of: &str) -> Result<(), String> {
    let arg = |i: usize| args.get(i).map(|n| (*n).try_into().unwrap_or(u64::MAX));
    let (p, s) = (arg(0).filter(|p| *p > 0).unwrap_or(10), arg(1).unwrap_or(0));
    if s > u64::from(crate::big::PLACES) {
        return Err(format!("Too big scale {} specified for column '{}'. Maximum is {}.", s, of, crate::big::PLACES));
    }
    if p > u64::from(crate::big::DIGITS) {
        return Err(format!("Too-big precision {} specified for '{}'. Maximum is {}.", p, of, crate::big::DIGITS));
    }
    if p < s {
        return Err(format!("For float(M,D), double(M,D) or decimal(M,D), M must be >= D (column '{}').", of));
    }
    Ok(())
}

/// The primary key, or the first unique one without NULLs in its place, may
/// not be INVISIBLE.
fn hidden_key(ct: &CreateTable) -> Result<(), String> {
    let primary = ct.indexes.iter().find(|i| i.kind == IndexKind::Primary);
    let made = |c: &Column| matches!(c.generated, Some((_, false))) && (c.inline_primary || primary.is_some_and(|i| i.parts.iter().any(|p| p.column.as_ref().is_some_and(|n| n.eq_ignore_ascii_case(&c.name)))));
    if ct.columns.iter().any(made) {
        return Err("'Defining a virtual generated column as primary key' is not supported for generated columns.".into());
    }
    if primary.is_none() && ct.columns.iter().any(|c| c.inline_primary) {
        return Ok(());
    }
    let whole = |p: &IndexPart| p.prefix.is_none() && p.column.as_ref().is_some_and(|n| ct.columns.iter().any(|c| c.name.eq_ignore_ascii_case(n) && c.null == Some(false)));
    let key = primary.or_else(|| ct.indexes.iter().find(|i| i.kind == IndexKind::Unique && i.parts.iter().all(whole)));
    if key.is_some_and(|i| i.invisible) { Err("A primary key index cannot be invisible".into()) } else { Ok(()) }
}

/// Every character set and collation a CREATE TABLE names must be MySQL's.
pub(crate) fn charsets(ct: &CreateTable) -> Result<(), String> {
    ct.columns.iter().filter(|c| c.ty.base == crate::ast::Base::Decimal).try_for_each(|c| decimal_args(&c.ty.args, &c.name))?;
    let one = |keys: [&str; 2]| keys.iter().find_map(|k| ct.option(k));
    crate::value::charset_pair(one(["DEFAULT CHARSET", "CHARSET"]), one(["COLLATE", "DEFAULT COLLATE"]))?;
    hidden_key(ct)?;
    // ("_bin": BINARY on a column, of whatever set it has.)
    ct.columns.iter().try_for_each(|c| crate::value::charset_pair(c.charset.as_deref(), c.collate.as_deref().filter(|c| *c != "_bin")))
}

/// The most bytes a character takes in a character set.
fn charset_bytes(cs: &str) -> u64 {
    match cs.to_ascii_lowercase().as_str() {
        "utf8mb4" | "utf16" | "utf16le" | "utf32" | "gb18030" => 4,
        "utf8" | "utf8mb3" | "ujis" | "eucjpms" => 3,
        "ucs2" | "big5" | "gbk" | "gb2312" | "sjis" | "cp932" | "euckr" => 2,
        _ => 1,
    }
}

fn is_text(b: &Base) -> bool {
    matches!(b, Base::Char | Base::Varchar | Base::TinyText | Base::Text | Base::MediumText | Base::LongText | Base::Enum | Base::Set)
}

/// A column of the table being altered, parsed from its text.
fn column_ast(name: &str, src: &str) -> Option<Column> {
    match crate::parse_script(&format!("CREATE TABLE x ({} {})", qi(name), src)).ok()?.into_iter().next()?.stmt {
        Stmt::CreateTable(mut ct) if ct.columns.len() == 1 => ct.columns.pop(),
        _ => None,
    }
}

/// Where a column's type ends in its text: the name, then its (...).
fn type_end(src: &str) -> usize {
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
        i += 1;
    }
    let mut j = i;
    while j < b.len() && b[j] == b' ' {
        j += 1;
    }
    if j < b.len() && b[j] == b'(' {
        let (mut depth, mut quote) = (0, None::<u8>);
        while j < b.len() {
            match (quote, b[j]) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, b'\'' | b'"') => quote = Some(b[j]),
                (None, b'(') => depth += 1,
                (None, b')') => {
                    depth -= 1;
                    if depth == 0 {
                        return j + 1;
                    }
                }
                _ => {}
            }
            j += 1;
        }
    }
    i
}

/// A column's text without its CHARACTER SET / CHARSET / COLLATE clauses
/// (outside quotes and brackets: a generated column's COLLATE stays).
fn strip_charsets(src: &str) -> String {
    let (b, mut out, mut i) = (src.as_bytes(), Vec::<u8>::new(), 0);
    let (mut depth, mut quote) = (0i32, None::<u8>);
    let word_at = |i: usize, w: &str| -> Option<usize> {
        let end = i + w.len();
        (end <= b.len() && b[i..end].eq_ignore_ascii_case(w.as_bytes()) && (i == 0 || !b[i - 1].is_ascii_alphanumeric()) && b.get(end).is_none_or(|c| !c.is_ascii_alphanumeric() && *c != b'_')).then_some(end)
    };
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if c == b'\'' || c == b'"' || c == b'`' {
            quote = Some(c);
        } else if c == b'(' {
            depth += 1;
        } else if c == b')' {
            depth -= 1;
        } else if depth == 0 {
            let head = word_at(i, "CHARACTER").and_then(|e| {
                let e2 = e + src[e..].len() - src[e..].trim_start().len();
                word_at(e2, "SET")
            }).or_else(|| word_at(i, "CHARSET")).or_else(|| word_at(i, "COLLATE"));
            if let Some(mut e) = head {
                e += src[e..].len() - src[e..].trim_start().len();
                if b.get(e) == Some(&b'=') {
                    e += 1;
                    e += src[e..].len() - src[e..].trim_start().len();
                }
                let rest = &src[e..];
                let n = if rest.starts_with('`') { rest[1..].find('`').map_or(rest.len(), |x| x + 2) } else { rest.find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')).unwrap_or(rest.len()) };
                i = e + n;
                while out.ends_with(b" ") && b.get(i) == Some(&b' ') {
                    i += 1;
                }
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| src.to_string()).trim_end().to_string()
}

/// CREATE TABLE's statement with the indexes its foreign keys need (as
/// MySQL, which adds one for a key no index serves), or None when none is
/// needed or the table is one this module cannot rewrite.
/// CREATE TABLE `short` LIKE the table of `sql` (its stored CREATE TABLE):
/// columns, keys and checks as MySQL copies them; no foreign keys (an index
/// made for one stays, as a key of its own), no AUTO_INCREMENT counter;
/// every check renamed <new>_chk_n, in the order of the old names (as
/// MySQL 8.0.45: check names are the database's, so none is kept).
pub(crate) fn like_sql(sql: &str, def: &TableDef, short: &str) -> Result<String, String> {
    let Some(Stmt::CreateTable(ct)) = crate::parse_script(sql).map_err(|e| e.to_string())?.into_iter().next().map(|p| p.stmt) else {
        return Err(format!("catalog entry for {} is not a CREATE TABLE", def.name));
    };
    let mut w = Work::from(&ct, def)?;
    w.checks.sort_by_key(|(n, _)| n.to_lowercase());
    for (i, (n, _)) in w.checks.iter_mut().enumerate() {
        *n = format!("{}_chk_{}", short, i + 1);
    }
    w.short = short.to_string();
    w.fks.clear();
    w.made.clear();
    w.indexes.iter_mut().for_each(|(_, ix)| ix.number = None);
    // (Every AUTO_INCREMENT=n of the options goes: the copy starts at 1.)
    // By token, so that a COMMENT that says so keeps its text (P230).
    let toks = crate::lexer::tokenize(&w.options).map_err(|e| format!("{:?}", e))?;
    let is = |i: usize, s: &str| toks.get(i).is_some_and(|t| w.options[t.start..t.end].eq_ignore_ascii_case(s));
    let (mut opts, mut from, mut i) = (String::new(), 0, 0);
    while i < toks.len() {
        if !is(i, "AUTO_INCREMENT") {
            i += 1;
            continue;
        }
        opts.push_str(w.options[from..toks[i].start].trim_end());
        i += if is(i + 1, "=") { 3 } else { 2 };
        from = toks.get(i).map_or(w.options.len(), |t| t.start).min(w.options.len());
        opts.push(' ');
    }
    opts.push_str(&w.options[from..]);
    w.options = opts.trim().to_string();
    // A source without an explicit character set was created with the
    // server default. A different database default must not replace it.
    if ["CHARSET", "DEFAULT CHARSET", "COLLATE", "DEFAULT COLLATE"].iter().all(|k| ct.option(k).is_none()) {
        w.options.push_str(" DEFAULT CHARSET=utf8mb4");
    }
    Ok(w.sql())
}

pub(crate) fn with_fk_indexes(ct: &CreateTable, def: &TableDef) -> Result<Option<String>, String> {
    if ct.foreign_keys.is_empty() {
        return Ok(None);
    }
    let Ok(mut w) = Work::from(ct, def) else { return Ok(None) };
    // (A comment that says so is the user's.)
    w.made.clear();
    w.fk_indexes(&[], &[])?;
    if w.made.is_empty() {
        return Ok(None);
    }
    w.name_checks();
    Ok(Some(w.sql()))
}

#[cfg(test)]
mod like_tests {
    /// P230: only the option goes, not the words in a comment.
    #[test]
    fn like_keeps_the_comment() {
        let d = crate::testkit::Db::new();
        for (n, o) in ["COMMENT='keep  AUTO_INCREMENT=99   here' AUTO_INCREMENT=7", "AUTO_INCREMENT 7, COMMENT 'keep  AUTO_INCREMENT=99   here'"].iter().enumerate() {
            d.ok(&format!("CREATE TABLE a{} (id INT PRIMARY KEY AUTO_INCREMENT) ENGINE=InnoDB {}", n, o));
            d.ok(&format!("CREATE TABLE b{} LIKE a{}", n, n));
            assert_eq!(d.cat().tables.values().find(|t| t.name.ends_with(&format!("b{}", n))).unwrap().comment.as_deref(), Some("keep  AUTO_INCREMENT=99   here"));
            d.ok(&format!("INSERT INTO b{} VALUES (NULL)", n));
            assert_eq!(d.q(&format!("SELECT id FROM b{}", n)), "1");
        }
    }

    /// P231. Errors as MySQL 8.0.45.
    #[test]
    fn unknown_character_sets_are_refused() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE t (v VARCHAR(5))");
        for (sql, want) in [
            ("CREATE TABLE x (a VARCHAR(5) CHARACTER SET madeup)", "Unknown character set: 'madeup'"),
            ("CREATE TABLE x (a VARCHAR(5)) DEFAULT CHARSET=madeup", "Unknown character set: 'madeup'"),
            ("CREATE TABLE x (a VARCHAR(5) COLLATE made_ci)", "Unknown collation: 'made_ci'"),
            ("CREATE TABLE x (a VARCHAR(5)) COLLATE=utf8mb4_nope_ci", "Unknown collation: 'utf8mb4_nope_ci'"),
            ("CREATE TABLE x (a VARCHAR(5)) CHARSET=latin1 COLLATE=utf8mb4_bin", "COLLATION 'utf8mb4_bin' is not valid for CHARACTER SET 'latin1'"),
            ("ALTER TABLE t CONVERT TO CHARACTER SET madeup", "Unknown character set: 'madeup'"),
            ("ALTER TABLE t CONVERT TO CHARACTER SET utf8mb4 COLLATE nope", "Unknown collation: 'nope'"),
            ("ALTER TABLE t DEFAULT CHARSET=madeup", "Unknown character set: 'madeup'"),
            ("ALTER TABLE t ADD w TEXT COLLATE nope", "Unknown collation: 'nope'"),
            // (Orders that nadb does not have.)
            ("CREATE TABLE x (a VARCHAR(5) CHARACTER SET gbk COLLATE gbk_chinese_ci)", "collation gbk_chinese_ci is not supported yet by nadb: it would order texts in another way. Use utf8mb4_unicode_ci"),
            ("CREATE TABLE x (a VARCHAR(5)) CHARSET=utf8mb4 COLLATE=utf8mb4_sv_0900_ai_ci", "collation utf8mb4_sv_0900_ai_ci is not supported yet by nadb: it would order texts in another way. Use utf8mb4_0900_ai_ci"),
            ("CREATE TABLE x (a VARCHAR(5) CHARACTER SET latin1 COLLATE latin1_general_cs)", "collation latin1_general_cs is not supported yet by nadb: it would order texts in another way. Use utf8mb4_0900_as_cs"),
            ("ALTER TABLE t MODIFY v VARCHAR(5) CHARACTER SET latin2", "collation latin2_general_ci is not supported yet by nadb: it would order texts in another way. Use utf8mb4_unicode_ci"),
        ] {
            assert_eq!(d.err(sql), want, "{}", sql);
        }
        d.ok("CREATE TABLE y (a VARCHAR(5) CHARACTER SET latin1, b TEXT CHARACTER SET utf8 COLLATE utf8mb3_bin) DEFAULT CHARACTER SET = utf8 COLLATE = utf8_general_ci");
    }

    /// 1067 whatever else the statement does; a default that stays is not asked.
    #[test]
    fn a_default_that_does_not_fit_is_refused() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, f DATE, g ENUM('a','b'), s VARCHAR(2) DEFAULT 'ab', i TINYINT DEFAULT 5)");
        d.ok("INSERT INTO t (id) VALUES (1)");
        for (act, col) in [
            ("ALTER COLUMN f SET DEFAULT 1", "f"), ("ALTER COLUMN g SET DEFAULT 'c'", "g"), ("ALTER COLUMN i SET DEFAULT 300", "i"), ("ALTER COLUMN s SET DEFAULT 'abc'", "s"),
            ("MODIFY f DATE DEFAULT 1", "f"), ("CHANGE f h INT NOT NULL DEFAULT NULL", "h"), ("MODIFY s VARCHAR(1) DEFAULT 'ab'", "s"), ("ADD COLUMN w INT DEFAULT 'abc'", "w"),
        ] {
            for sql in [format!("ALTER TABLE t {}", act), format!("ALTER TABLE t {}, ADD COLUMN z INT", act), format!("ALTER TABLE t ADD COLUMN z INT NOT NULL FIRST, {}", act)] {
                assert_eq!(d.err(&sql), format!("Invalid default value for '{}'", col), "{}", sql);
            }
        }
        d.ok("ALTER TABLE t ADD COLUMN z INT DEFAULT 7, ALTER COLUMN f SET DEFAULT '2024-01-02', MODIFY i INT DEFAULT 300");
    }
}

/// Columns that go, come and change names in one ALTER, and their keys.
/// (Answers of MySQL 8.0.46.)
#[cfg(test)]
mod column_tests {
    use crate::testkit::{Db, NOW};

    /// The columns and keys of a table: "id a | PRIMARY(id) ua(a)".
    fn shape(d: &Db, t: &str) -> String {
        let cat = d.cat();
        let t = &cat.tables[t];
        let part = |p: &crate::catalog::Part| t.columns[p.col].name.clone() + &p.prefix.map_or(String::new(), |n| format!("({})", n)) + if p.desc { " DESC" } else { "" };
        let list = |v: &[crate::catalog::Part]| v.iter().map(part).collect::<Vec<_>>().join(",");
        let keys = t.indexes.iter().map(|i| format!("{}{}({})", if i.unique { "*" } else { "" }, i.name, list(&i.parts)));
        let cols = t.shown().into_iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        format!("{} | {}", cols.join(" "), (if t.hidden_key() { None } else { Some(format!("P({})", list(&t.pk))) }).into_iter().chain(keys).collect::<Vec<_>>().join(" "))
    }

    /// An ALTER in one step, or (`pieces`) copied a row at a time.
    fn alter(d: &Db, sql: &str, pieces: bool) -> Result<(), String> {
        if !pieces {
            return d.run(sql).map(|_| ());
        }
        let small = |n| super::TEST_CHUNK_ROWS.with(|c| c.set(n));
        small(1);
        let r = crate::exec::execute(&Db::stmt(sql), sql, &d.cat(), d, &mut crate::eval::Ctx::new(NOW, 42), &d.s);
        small(0);
        d.apply(&r?.0);
        loop {
            small(1);
            let step = super::step(&d.cat(), d);
            small(0);
            let Some(step) = step else { return Ok(()) };
            let (b, o) = step.outcome();
            d.apply(&b);
            if let Some((_, Some(e))) = o.note.as_deref().and_then(super::ended) {
                return Err(e.to_string());
            }
        }
    }

    /// Where MySQL writes the whole table again, every row is asked for its
    /// parent, also one written without (MySQL 9.7.4).
    #[test]
    fn a_change_by_copy_asks_for_the_parents() {
        for pieces in [false, true] {
            for (parent, orphan) in [("p (n)", "(3,9,1,'c')"), ("c (id)", "(3,9,1,'c')"), ("p (n)", "(3,2,1,'c')")] {
                let d = Db::new();
                let off = crate::exec::Session { no_fk_checks: true, ..d.s.clone() };
                d.ok("CREATE TABLE p (n INT PRIMARY KEY, x INT)");
                d.ok(&format!("CREATE TABLE c (id INT PRIMARY KEY AUTO_INCREMENT, n INT, x INT, v VARCHAR(9), CONSTRAINT f FOREIGN KEY (n) REFERENCES {})", parent));
                d.ok("INSERT INTO p VALUES (1,1),(2,2)");
                d.run_as(&format!("INSERT INTO c VALUES (1,1,1,'a'),(2,NULL,2,'b'),{}", orphan), &off).unwrap();
                let refused = orphan.starts_with("(3,9");
                for change in ["MODIFY x BIGINT", "MODIFY n INT, ALGORITHM=COPY", "COMMENT = 'x', ALGORITHM=COPY", "ADD CHECK (x < 100)", "AUTO_INCREMENT = 50, ALGORITHM=COPY", "ALTER x SET DEFAULT 4, ALGORITHM=COPY"] {
                    let r = alter(&d, &format!("ALTER TABLE c {}", change), pieces);
                    assert_eq!(r.is_err_and(|e| e.starts_with("Cannot add or update a child row")), refused, "{} {} {}", change, parent, pieces);
                }
                // What leaves the rows alone does not ask, nor does an ALTER of the parent.
                for sql in ["ALTER TABLE c ADD COLUMN z INT", "ALTER TABLE c ALTER v SET DEFAULT 'q'", "ALTER TABLE p MODIFY x BIGINT", "ALTER TABLE c DROP FOREIGN KEY f, MODIFY x INT"] {
                    alter(&d, sql, pieces).unwrap_or_else(|e| panic!("{} {}: {}", sql, pieces, e));
                }
                assert_eq!(d.q("SELECT COUNT(*) FROM c"), "3");
                d.ok("INSERT INTO c (x) VALUES (7)");
                assert!(refused || d.q("SELECT MAX(id) FROM c") == "50", "{}", pieces);
            }
        }
        // With checks off nothing is asked.
        let d = Db::new();
        let off = crate::exec::Session { no_fk_checks: true, ..d.s.clone() };
        d.ok("CREATE TABLE c (id INT PRIMARY KEY, n INT, FOREIGN KEY (n) REFERENCES c (id))");
        for sql in ["INSERT INTO c VALUES (1,9)", "ALTER TABLE c MODIFY n INT, ALGORITHM=COPY"] {
            d.run_as(sql, &off).unwrap();
        }
    }

    #[test]
    fn a_key_is_left_to_the_new_column() {
        let all = "id a b c | P(id) *ua(a) kab(b,a) kba(a,b DESC)";
        for pieces in [false, true] {
            for (change, want) in [
                ("DROP COLUMN a, ADD COLUMN a INT", "id b c a | P(id) *ua(a) kab(b,a) kba(a,b DESC)"),
                ("ADD COLUMN a INT, DROP COLUMN a", "id b c a | P(id) *ua(a) kab(b,a) kba(a,b DESC)"),
                ("DROP COLUMN a, ADD COLUMN a INT AFTER id", all),
                ("DROP COLUMN a, ADD COLUMN a VARCHAR(30)", "id b c a | P(id) *ua(a(4)) kab(b,a(4)) kba(a(4),b DESC)"),
                ("DROP COLUMN a, DROP COLUMN b, ADD COLUMN a INT, ADD COLUMN b INT", "id c a b | P(id) *ua(a) kab(b,a) kba(a,b DESC)"),
                ("DROP COLUMN a, ADD COLUMN a INT, DROP KEY ua", "id b c a | P(id) kab(b,a) kba(a,b DESC)"),
                ("DROP COLUMN a, RENAME COLUMN b TO a", "id a c | P(id) kab(a) kba(a DESC)"),
                ("DROP COLUMN a", "id b c | P(id) kab(b) kba(b DESC)"),
                ("RENAME COLUMN a TO b, RENAME COLUMN b TO a", "id b a c | P(id) *ua(b) kab(a,b) kba(b,a DESC)"),
                ("CHANGE a b INT, CHANGE b a INT", "id b a c | P(id) *ua(b) kab(a,b) kba(b,a DESC)"),
                ("RENAME COLUMN a TO x, ADD COLUMN a INT", "id x b c a | P(id) *ua(x) kab(b,x) kba(x,b DESC)"),
                // (The first column that has, or had, the name.)
                ("RENAME COLUMN a TO x, ADD COLUMN a INT FIRST", "a id x b c | P(id) *ua(a) kab(b,a) kba(a,b DESC)"),
                ("MODIFY a INT AFTER b, MODIFY b INT AFTER c", "id a c b | P(id) *ua(a) kab(b,a) kba(a,b DESC)"),
                ("DROP COLUMN a, ADD COLUMN a INT NOT NULL", "Duplicate entry '0' for key 't.ua'"),
                ("DROP COLUMN a, ADD COLUMN a INT DEFAULT 7", "Duplicate entry '7' for key 't.ua'"),
                ("DROP COLUMN a, ADD COLUMN a BIGINT", "Incorrect prefix key;"),
                ("DROP COLUMN id, ADD COLUMN id INT", "Duplicate entry '0' for key 't.PRIMARY'"),
            ] {
                let d = Db::new();
                d.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, c VARCHAR(20), UNIQUE KEY ua (a), KEY kab (b, a), KEY kba (a, b DESC))");
                d.ok("INSERT INTO t VALUES (1,1,11,'x'),(2,2,12,'y'),(3,3,13,'z')");
                match alter(&d, &format!("ALTER TABLE t {}", change), pieces) {
                    Ok(()) => assert_eq!(shape(&d, "app.t"), want, "{} {}", change, pieces),
                    Err(e) => {
                        assert!(e.starts_with(want), "{} {}: {}", change, pieces, e);
                        assert_eq!((shape(&d, "app.t").as_str(), d.q("SELECT * FROM t WHERE a=2").as_str()), (all, "2|2|12|y"), "{}", change);
                        continue;
                    }
                }
                // A value twice is refused where the UNIQUE key is there.
                let col = want.split("*ua(").nth(1).map(|x| &x[..1]);
                d.ok(&format!("INSERT INTO t (id, {}) VALUES (8, 77)", col.unwrap_or("c")));
                let twice = d.run(&format!("INSERT INTO t (id, {}) VALUES (9, 77)", col.unwrap_or("c")));
                assert_eq!(twice.is_err(), col.is_some(), "{}", change);
            }
        }
    }

    #[test]
    fn the_values_go_with_the_names() {
        for pieces in [false, true] {
            let d = Db::new();
            d.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, KEY ka (a))");
            d.ok("INSERT INTO t VALUES (1,1,11),(2,2,12)");
            alter(&d, "ALTER TABLE t RENAME COLUMN a TO b, RENAME COLUMN b TO a", pieces).unwrap();
            assert_eq!((d.q("SELECT id,a,b FROM t"), d.q("SELECT id FROM t WHERE b=2")), ("1|11|1, 2|12|2".into(), "2".into()));
            alter(&d, "ALTER TABLE t DROP COLUMN b, ADD COLUMN b INT DEFAULT 5", pieces).unwrap();
            assert_eq!((d.q("SELECT id,a,b FROM t"), d.q("SELECT id FROM t WHERE b=5"), d.q("SELECT id FROM t WHERE b=2")), ("1|11|5, 2|12|5".into(), "1, 2".into(), "".into()));
        }
    }

    #[test]
    fn a_primary_key_loses_its_column() {
        for pieces in [false, true] {
            let d = Db::new();
            d.ok("CREATE TABLE t (a INT, b INT, c INT, PRIMARY KEY (a, b))");
            d.ok("INSERT INTO t VALUES (1,1,1),(1,2,2),(2,1,3)");
            assert_eq!(alter(&d, "ALTER TABLE t DROP COLUMN b", pieces).unwrap_err(), "Duplicate entry '1' for key 't.PRIMARY'");
            d.ok("DELETE FROM t WHERE c = 2");
            alter(&d, "ALTER TABLE t DROP COLUMN b", pieces).unwrap();
            assert_eq!(shape(&d, "app.t"), "a c | P(a)");
            alter(&d, "ALTER TABLE t DROP COLUMN a", pieces).unwrap();
            assert_eq!((shape(&d, "app.t"), d.q("SELECT c FROM t ORDER BY c")), ("c | ".into(), "1, 3".into()));
        }
    }

    /// What is wrong with them, and what depends on a column.
    #[test]
    fn names_are_those_there_were() {
        let d = Db::new();
        d.ok("CREATE TABLE p (id INT PRIMARY KEY, a INT, UNIQUE KEY ua (a))");
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, g INT AS (a + 1), w INT CHECK (w > 0), v INT, KEY ka (a), KEY kb (b), KEY kv ((v + 1)), CONSTRAINT f FOREIGN KEY (b) REFERENCES p (a))");
        for (sql, want) in [
            ("t ADD COLUMN x INT, RENAME COLUMN x TO y", "Unknown column 'x' in 't'"),
            ("t ADD COLUMN x INT, MODIFY x BIGINT", "Unknown column 'x' in 't'"),
            ("t ADD COLUMN x INT, ALTER COLUMN x SET DEFAULT 5", "Unknown column 'x' in 't'"),
            ("t ADD COLUMN x INT, DROP COLUMN x", "Can't DROP 'x'; check that column/key exists"),
            ("t ALTER COLUMN b SET DEFAULT 5, ALTER COLUMN b SET DEFAULT 6", "Unknown column 'b' in 't'"),
            ("t ALTER COLUMN b SET DEFAULT 'x', ADD COLUMN z INT", "Invalid default value for 'b'"),
            ("t MODIFY id BIGINT, MODIFY id INT", "Unknown column 'id' in 't'"),
            ("t RENAME COLUMN id TO b", "Duplicate column name 'b'"),
            ("t MODIFY id INT PRIMARY KEY", "Multiple primary key defined"),
            ("t DROP COLUMN a, ADD COLUMN a INT", "Column 'a' has a generated column dependency."),
            ("t RENAME COLUMN a TO x", "Column 'a' has a generated column dependency."),
            ("t DROP COLUMN v, ADD COLUMN v INT", "Column 'v' has a functional index dependency and cannot be dropped or renamed."),
            ("t RENAME COLUMN w TO x", "Check constraint 't_chk_1' uses column 'w', hence column cannot be dropped or renamed."),
            ("t DROP COLUMN b, ADD COLUMN b INT", "Cannot drop column 'b': needed in a foreign key constraint 'f'"),
            // The key goes to the new column, and the foreign key has none.
            ("t RENAME COLUMN b TO x, ADD COLUMN b INT FIRST", "Cannot drop index 'kb': needed in a foreign key constraint"),
            ("p RENAME COLUMN a TO x, ADD COLUMN a INT FIRST", "Cannot drop index 'ua': needed in a foreign key constraint"),
            // With two faults: the columns', then what is not there, then names.
            ("t DROP KEY nope, RENAME COLUMN nope2 TO z", "Unknown column 'nope2' in 't'"),
            ("t DROP KEY nope, RENAME COLUMN id TO b", "Can't DROP 'nope'; check that column/key exists"),
            ("t RENAME INDEX nope3 TO x, DROP KEY nope, DROP COLUMN nope2", "Can't DROP 'nope'; check that column/key exists"),
            ("t ADD KEY n (id), DROP KEY n", "Can't DROP 'n'; check that column/key exists"),
            ("t ADD KEY n (id), RENAME INDEX n TO m", "Key 'n' doesn't exist in table 't'"),
            ("p ADD COLUMN q INT AS (a), DROP PRIMARY KEY, ADD PRIMARY KEY (q)", "'Defining a virtual generated column as primary key' is not supported for generated columns."),
        ] {
            assert_eq!(d.err(&format!("ALTER TABLE {}", sql)), want, "{}", sql);
        }
        d.ok("ALTER TABLE t DROP COLUMN w, ADD COLUMN w INT, DROP COLUMN a, DROP COLUMN g, RENAME INDEX kb TO kv, RENAME INDEX kv TO kb");
        assert!(shape(&d, "app.t").starts_with("id b v w | P(id) kv(b) "), "{}", shape(&d, "app.t"));
        for made in ["(id INT, a INT AS (id) PRIMARY KEY)", "(id INT, a INT AS (id), PRIMARY KEY (id, a))"] {
            assert!(d.err(&format!("CREATE TABLE v {}", made)).starts_with("'Defining a virtual generated column as primary key'"), "{}", made);
        }
        // (MySQL refuses this one, 1553; the new key serves as well.)
        d.ok("ALTER TABLE p ADD UNIQUE KEY ua2 (x), DROP KEY ua, RENAME COLUMN a TO x, ADD COLUMN a INT");
        assert_eq!(shape(&d, "app.p"), "id x a | P(id) *ua2(x)");
    }

    /// A table of an earlier version with a VIRTUAL column in its primary
    /// key: read as before, and one ALTER puts a STORED one in its
    /// place.
    #[test]
    fn a_virtual_primary_key_of_an_earlier_version() {
        let d = Db::new();
        d.ok("CREATE TABLE t (id INT, a INT AS (id + 1) STORED, PRIMARY KEY (a))");
        let key = super::catalog_table_key("app.t");
        let v = d.data()[&key].clone();
        let sql = String::from_utf8(v[4..].to_vec()).unwrap();
        d.put(key, [&v[..4], sql.replace("STORED", "VIRTUAL").as_bytes()].concat());
        assert!(matches!(d.cat().tables["app.t"].columns[1].generated, Some((_, false))));
        d.ok("INSERT INTO t (id) VALUES (1),(2)");
        assert_eq!(d.q("SELECT id, a FROM t WHERE a = 3"), "2|3");
        assert!(d.err("ALTER TABLE t ADD COLUMN z INT").starts_with("'Defining a virtual generated column as primary key'"));
        assert!(d.err("ALTER TABLE t MODIFY a INT AS (id + 1) STORED").contains("Changing the STORED status"));
        d.ok("ALTER TABLE t DROP COLUMN a, ADD COLUMN a INT AS (id + 1) STORED AFTER id, ADD COLUMN z INT");
        assert_eq!((shape(&d, "app.t").as_str(), d.q("SELECT * FROM t WHERE a = 3").as_str()), ("id a z | P(a)", "2|3|NULL"));
    }
}

#[cfg(test)]
mod dropped_index_tests {
    use crate::catalog::{catalog_dropped_key, catalog_table_key, prefix};
    use crate::testkit::{Db, NOW};
    use std::collections::BTreeMap;

    type Keys = BTreeMap<Vec<u8>, Vec<u8>>;

    fn id(d: &Db) -> u32 {
        d.cat().tables["app.t"].id
    }
    fn under(d: &Db, ix: u16) -> usize {
        d.data().range(prefix(id(d), ix)..prefix(id(d), ix + 1)).count()
    }
    fn text(d: &Db) -> String {
        String::from_utf8_lossy(&d.data()[&catalog_table_key("app.t")][4..]).into_owned()
    }
    fn clear(d: &Db) {
        while crate::ddl::sweep(d).1.affected > 0 {
            let (b, _) = crate::ddl::sweep(d);
            d.apply(&b);
        }
        let (b, _) = crate::ddl::sweep(d);
        d.apply(&b);
    }
    fn alter(d: &Db, sql: &str, pieces: bool) -> Result<(), String> {
        if !pieces {
            return d.run(sql).map(|_| ());
        }
        let small = |n| super::TEST_CHUNK_ROWS.with(|c| c.set(n));
        small(1);
        let r = crate::exec::execute(&Db::stmt(sql), sql, &d.cat(), d, &mut crate::eval::Ctx::new(NOW, 42), &d.s);
        small(0);
        d.apply(&r?.0);
        loop {
            small(1);
            let step = super::step(&d.cat(), d);
            small(0);
            let Some(step) = step else { return Ok(()) };
            let (b, o) = step.outcome();
            d.apply(&b);
            if let Some((_, Some(e))) = o.note.as_deref().and_then(super::ended) {
                return Err(e.to_string());
            }
        }
    }
    fn table() -> Db {
        let d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, email VARCHAR(40), n INT, c INT, UNIQUE KEY uq (email), KEY kn (n), UNIQUE KEY uc (c))");
        d.ok("INSERT INTO t VALUES (1,'a',10,7),(2,'b',20,8),(3,'c',20,9)");
        d
    }

    /// Only the definition changes; the index's entries go later.
    #[test]
    fn a_dropped_index_writes_no_row() {
        let d = table();
        let before = d.data();
        let sql = "ALTER TABLE t DROP KEY uq";
        let (b, _) = crate::exec::execute(&Db::stmt(sql), sql, &d.cat(), &d, &mut crate::eval::Ctx::new(NOW, 42), &d.s).unwrap();
        let rows = prefix(id(&d), 0)[..4].to_vec();
        assert_eq!(b.changes.keys().filter(|k| k.starts_with(&rows)).count(), 0, "a row or an entry was written");
        d.apply(&b);
        assert_eq!(before.len() + 1, d.data().len());
        d.ok("INSERT INTO t VALUES (4,'a',30,10)");
        assert_eq!(d.q("SELECT id FROM t WHERE email = 'a' ORDER BY id"), "1, 4");
        assert_eq!(d.q("SELECT id FROM t FORCE INDEX (kn) WHERE n = 20 ORDER BY id"), "2, 3");
        assert_eq!(d.err("INSERT INTO t VALUES (5,'x',1,7)"), "Duplicate entry '7' for key 't.uc'");
        assert_eq!(under(&d, 1), 3);
        clear(&d);
        assert_eq!((under(&d, 1), under(&d, 2), under(&d, 3)), (0, 4, 4));
        assert!(!d.q("SHOW CREATE TABLE t").contains("nadb"), "{}", d.q("SHOW CREATE TABLE t"));
        assert_eq!(d.show_check("t"), "status|OK");
    }

    /// A rewrite while old entries are being cleared takes other numbers.
    #[test]
    fn a_number_being_cleared_is_not_taken() {
        let d = table();
        d.ok("ALTER TABLE t DROP KEY uq");
        let (late, _) = crate::ddl::sweep(&d); // worked out, not yet applied
        d.ok("ALTER TABLE t ADD KEY ke (email)");
        d.apply(&late);
        clear(&d);
        assert_eq!(d.show_check("t"), "status|OK");
        assert_eq!(d.q("SELECT id FROM t FORCE INDEX (ke) WHERE email = 'b'"), "2");
        // FORCE leaves what every version reads, also with entries not yet cleared.
        d.ok("ALTER TABLE t DROP KEY kn");
        assert!(text(&d).starts_with(super::NUMBERED));
        d.ok("ALTER TABLE t FORCE");
        assert!(text(&d).starts_with("CREATE"), "{}", text(&d));
        assert_eq!(under(&d, 1), 3);
        clear(&d);
        assert!(!text(&d).contains("nadb:ix"), "{}", text(&d));
        assert_eq!(d.show_check("t"), "status|OK");
    }

    /// The marks are nadb's own: one in a user's text says nothing.
    #[test]
    fn a_users_comment_is_no_number() {
        let d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT, KEY /*nadb:ix=9*/ ka (a) COMMENT '/*nadb:ix=8*/')");
        assert_eq!(d.cat().tables["app.t"].indexes[0].id, 1);
        d.ok("ALTER TABLE t ADD b INT, ADD KEY /*nadb:ix=1*/ kb (b)");
        d.ok("INSERT INTO t VALUES (1,2,3)");
        d.ok("ALTER TABLE t DROP KEY ka");
        d.ok("CREATE TABLE u LIKE t");
        assert_eq!(d.cat().tables["app.u"].indexes[0].id, 1);
        assert_eq!(d.show_check("t"), "status|OK");
    }

    /// Any order of ALTERs, writes and clearing leaves each index whole and
    /// no entry that belongs to none.
    #[test]
    fn any_order_of_changes() {
        let mut dropped = 0;
        for seed in 1..=400u64 {
            let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut r = move |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 20) % n
            };
            let d = table();
            let (mut next, mut log, mut late) = (10, Vec::new(), None);
            for _ in 0..25 {
                let names: Vec<(String, bool)> = d.cat().tables["app.t"].indexes.iter().map(|i| (i.name.clone(), i.unique)).collect();
                next += 1;
                let col = ["email", "n", "c", "email, n", "c, n DESC"][r(5) as usize];
                let pick = (!names.is_empty()).then(|| names[r(names.len().max(1) as u64) as usize].0.clone());
                let sql = match (r(12), pick) {
                    (0..=2, Some(n)) => format!("ALTER TABLE t DROP KEY `{n}`"),
                    (3, Some(n)) => format!("ALTER TABLE t DROP KEY `{n}`, ADD KEY k{next} ({col})"),
                    (4, Some(n)) => format!("ALTER TABLE t DROP KEY `{n}`, ADD COLUMN x{next} INT NULL"),
                    (5, Some(n)) => format!("ALTER TABLE t RENAME INDEX `{n}` TO r{next}"),
                    (6, _) => format!("ALTER TABLE t ADD UNIQUE KEY k{next} ({col})"),
                    (7, _) => format!("ALTER TABLE t ADD KEY k{next} ({col})"),
                    (8, _) => ["ALTER TABLE t FORCE", "TRUNCATE TABLE t", "RENAME TABLE t TO v, v TO t"][r(3) as usize].into(),
                    (9, _) => format!("UPDATE t SET n = n + 1, email = 'e{}' WHERE id % 3 = {}", r(6), r(3)),
                    (10, _) => format!("DELETE FROM t WHERE id % 5 = {}", r(5)),
                    _ => format!("INSERT INTO t (id, email, n, c) VALUES ({next},'e{}',{},{})", r(6), r(5), r(30)),
                };
                let pieces = r(3) == 0 && sql.starts_with("ALTER");
                let done = alter(&d, &sql, pieces);
                dropped += (done.is_ok() && text(&d).starts_with(super::NUMBERED)) as u32;
                log.push(format!("{sql} [{pieces}] {done:?}"));
                if let Err(e) = &done {
                    assert!(e.starts_with("Duplicate entry"), "seed {seed}: {log:#?}");
                }
                // A sweep worked out before this statement, applied after it.
                if let Some(b) = late.take() {
                    d.apply(&b);
                }
                match r(4) {
                    0 => late = Some(crate::ddl::sweep(&d).0),
                    1 => clear(&d),
                    _ => {}
                }
                assert_eq!(d.show_check("t"), "status|OK", "seed {seed}: {log:#?}\n{}", text(&d));
                for (n, _) in d.cat().tables["app.t"].indexes.iter().map(|i| (i.name.clone(), i.unique)) {
                    let (by, all) = (d.q(&format!("SELECT COUNT(*), SUM(id) FROM t FORCE INDEX (`{n}`) WHERE n >= 0 AND c >= 0 AND email >= 'a'")), d.q("SELECT COUNT(*), SUM(id) FROM t IGNORE INDEX (PRIMARY) WHERE n + 0 >= 0 AND c + 0 >= 0 AND CONCAT(email, '') >= 'a'"));
                    assert_eq!(by, all, "seed {seed}, {n}: {log:#?}");
                }
            }
            if let Some(b) = late {
                d.apply(&b);
            }
            for _ in 0..60 {
                clear(&d);
            }
            let t = d.cat().tables["app.t"].clone();
            let data: Keys = d.data();
            let stray = data.keys().filter(|k| k[..4] != [0; 4] && (k[..4] != t.id.to_be_bytes() || (k[4..6] != [0, 0] && t.indexes.iter().all(|i| i.id.to_be_bytes() != k[4..6])))).count();
            assert_eq!(stray, 0, "seed {seed}: {log:#?}");
            assert!(!data.keys().any(|k| k.starts_with(&catalog_dropped_key(0)[..catalog_dropped_key(0).len() - 4])), "seed {seed}");
        }
        assert!(dropped > 300, "numbers were kept only {dropped} times");
    }

    /// What a version that does not know the marks makes of such a table.
    #[test]
    fn a_version_without_the_marks() {
        let d = table();
        d.ok("ALTER TABLE t DROP KEY uq");
        let k = catalog_table_key("app.t");
        let v = d.data()[&k].clone();
        let t = String::from_utf8(v[4..].to_vec()).unwrap();
        assert!(t.starts_with(super::NUMBERED));
        assert!(!matches!(crate::parse_script(&t).ok().and_then(|mut l| l.pop()).map(|p| p.stmt), Some(crate::ast::Stmt::CreateTable(_))), "nobody reads it with the word");
        d.put(k, [v[..4].to_vec(), super::unmarked(super::unworded(&t).0).as_bytes().to_vec()].concat());
        assert!(d.show_check("t").contains("index 'kn' lacks the entries of 3 rows"), "why `indexes_numbered` is asked");
    }

    /// The word is there after every quick drop, goes along with the table and
    /// is never shown; the last index gone, no mark says anything.
    #[test]
    fn the_word_that_keeps_older_versions_out() {
        let d = table();
        d.ok("CREATE TABLE p (id INT PRIMARY KEY, r INT, FOREIGN KEY (r) REFERENCES t (c))");
        let whole = d.cat().tables["app.t"].shape();
        d.ok("ALTER TABLE t ADD KEY last (c, n)");
        d.ok("ALTER TABLE t DROP KEY last");
        assert!(text(&d).starts_with("NADB_NUMBERED CREATE") && !text(&d).contains("nadb:ix"), "{}", text(&d));
        assert_eq!(d.cat().tables["app.t"].shape(), whole);
        let (made, _) = (d.ok("ALTER TABLE t ADD KEY again (n, c)"), clear(&d));
        drop(made);
        assert_eq!(d.show_check("t"), "status|OK");
        d.ok("ALTER TABLE t DROP KEY uq");
        for sql in ["ALTER TABLE t ADD COLUMN z INT NULL", "ALTER TABLE t ALTER n SET DEFAULT 4", "ALTER TABLE t ADD CHECK (id > 0) NOT ENFORCED", "RENAME TABLE t TO v, v TO t", "ALTER TABLE t RENAME COLUMN n TO m", "ALTER TABLE t DROP KEY kn, RENAME TO v", "RENAME TABLE v TO t", "TRUNCATE TABLE p"] {
            d.ok(sql);
            if d.data().contains_key(&catalog_table_key("app.t")) {
                assert!(text(&d).starts_with(super::NUMBERED), "{sql}: {}", text(&d));
            }
        }
        for sql in ["SHOW CREATE TABLE t", "SELECT * FROM information_schema.tables", "SELECT * FROM information_schema.statistics"] {
            assert!(!d.q(sql).to_lowercase().contains("nadb_numbered"), "{sql}");
        }
        d.ok("CREATE TABLE l LIKE t");
        d.ok("CREATE TABLE s AS SELECT * FROM t");
        assert!(!d.cat().tables["app.l"].numbered && !d.cat().tables["app.s"].numbered);
        assert!(crate::parse_script("NADB_NUMBERED CREATE TABLE x (a INT)").map_or(true, |l| !matches!(l[0].stmt, crate::ast::Stmt::CreateTable(_))));
        // Of a table it refers to: a column there gets another name.
        d.ok("ALTER TABLE p ADD KEY o (id, r)");
        d.ok("ALTER TABLE p DROP KEY o");
        d.ok("ALTER TABLE t RENAME COLUMN c TO cc");
        assert!(d.cat().tables["app.p"].numbered);
        d.ok("ALTER TABLE t FORCE, RENAME TO w");
        assert!(!d.cat().tables["app.w"].numbered);
        clear(&d);
        assert_eq!((d.show_check("w"), d.show_check("p")), ("status|OK".into(), "status|OK".into()));
        assert_eq!(d.q("SELECT COUNT(*) FROM w"), "3");
    }

    /// RENAME TO beside other changes: the version of a full-text index stands
    /// in the stored text once, and not in what is shown.
    #[test]
    fn a_full_text_index_and_another_name_in_one_alter() {
        for sql in ["ALTER TABLE t ADD COLUMN x INT NULL, RENAME TO v", "ALTER TABLE t DROP KEY kn, RENAME TO v", "ALTER TABLE t FORCE, RENAME TO v", "ALTER TABLE t ADD FULLTEXT KEY f2 (b), RENAME TO v", "ALTER TABLE t DROP KEY f, RENAME TO v"] {
            let d = Db::new();
            d.ok("CREATE TABLE t (id INT PRIMARY KEY, n INT, a TEXT, b TEXT, KEY kn (n), FULLTEXT KEY f (a))");
            d.ok("INSERT INTO t VALUES (1, 2, 'some words', 'other words')");
            d.ok(sql);
            let left = d.cat().tables["app.v"].indexes.iter().any(|i| i.fulltext) as usize;
            let v = d.data()[&catalog_table_key("app.v")].clone();
            let kept = String::from_utf8_lossy(&v[4..]).into_owned();
            assert_eq!(kept.matches("nadb-fulltext-").count(), left, "{sql}: {kept}");
            assert!(!d.cat().create_sql["app.v"].contains("nadb-fulltext-"), "{sql}");
            assert_eq!(d.show_check("v"), "status|OK", "{sql}");
        }
    }

    /// The counter goes along when the table gets another id.
    #[test]
    fn the_next_id_stays() {
        let d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY AUTO_INCREMENT, a INT, KEY ka (a), KEY kb (a, id))");
        d.ok("INSERT INTO t (a) VALUES (1), (2), (3)");
        d.ok("DELETE FROM t WHERE id = 3");
        d.ok("ALTER TABLE t DROP KEY ka");
        d.ok("ALTER TABLE t FORCE");
        d.ok("INSERT INTO t (a) VALUES (4)");
        assert_eq!(d.q("SELECT MAX(id) FROM t"), "4");
        d.ok("ALTER TABLE t DROP KEY kb");
        d.ok("ALTER TABLE t FORCE, AUTO_INCREMENT = 50");
        d.ok("INSERT INTO t (a) VALUES (5)");
        assert_eq!(d.q("SELECT MAX(id) FROM t"), "50");
    }

    /// A temporary table's index goes as before: no sweep sees its entries.
    #[test]
    fn a_temporary_table() {
        let d = Db::new();
        let s = crate::exec::Session { temp: Some(7), ..d.s.clone() };
        d.run_as("CREATE TEMPORARY TABLE t (id INT PRIMARY KEY, a INT, b INT, UNIQUE KEY ua (a), KEY kb (b))", &s).unwrap();
        d.run_as("INSERT INTO t VALUES (1,1,5),(2,2,5)", &s).unwrap();
        d.run_as("ALTER TABLE t DROP KEY ua", &s).unwrap();
        d.run_as("INSERT INTO t VALUES (3,1,5)", &s).unwrap();
        assert_eq!(d.ask("SELECT COUNT(*) FROM t FORCE INDEX (kb) WHERE b = 5", &s), "3");
        assert!(crate::ddl::sweep(&d).0.is_empty());
    }

    /// ... so beside one, a drop leaves what it can read.
    #[test]
    fn beside_an_older_node_the_table_is_written_again() {
        for pieces in [false, true] {
            for key in ["uq", "kn", "uc"] {
                let d = table();
                crate::ddl::TEST_OLDER_NODE.with(|o| o.set(true));
                let r = alter(&d, &format!("ALTER TABLE t DROP KEY {key}"), pieces);
                crate::ddl::TEST_OLDER_NODE.with(|o| o.set(false));
                r.unwrap();
                assert!(!text(&d).contains("nadb:ix"), "{}", text(&d));
                assert_eq!(d.cat().tables["app.t"].indexes.iter().map(|i| i.id).max(), Some(2));
                assert!(!d.cat().tables["app.t"].numbered && text(&d).starts_with("CREATE"));
                assert_eq!(d.show_check("t"), "status|OK");
            }
        }
    }
}
