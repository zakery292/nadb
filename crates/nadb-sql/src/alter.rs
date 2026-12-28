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
use crate::exec::{default_value, index_entry, pk_bytes, qualify, row_key, Batch, Outcome, Session};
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

/// A user's CREATE TABLE as it is kept: without comments that are that mark.
pub(crate) fn unmarked(sql: &str) -> std::borrow::Cow<'_, str> {
    let Some(toks) = sql.contains(FK_MADE).then(|| crate::lexer::tokenize(sql).ok()).flatten() else { return sql.into() };
    let (mut out, mut at) = (String::with_capacity(sql.len()), 0);
    for t in &toks {
        out.push_str(&sql[at..t.start].replace(FK_MADE, "/**/"));
        out.push_str(&sql[t.start..t.end]);
        at = t.end;
    }
    out.into()
}

/// Can this index serve the foreign key: its first columns are the key's,
/// in order and whole?
fn serves(ix: &Index, fk: &ForeignKey) -> bool {
    ix.parts.len() >= fk.columns.len() && ix.parts.iter().zip(&fk.columns).all(|(p, c)| p.prefix.is_none() && p.column.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(c)))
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
    Index { kind, name: None, parts: vec![IndexPart { column: Some(col.to_string()), expr: None, src: None, prefix: None, desc: false }], using: None, comment: None, invisible: false }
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
    let rt = fk.ref_table.split('.').map(qi).collect::<Vec<_>>().join(".");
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
        let short = old.name.rsplit('.').next().unwrap_or(&old.name).to_string();
        let mut w = Work { short: short.clone(), full: old.name.clone(), cols: vec![], primary: None, indexes: vec![], fks: vec![], checks: vec![], options: ct.options_src.clone(), made: vec![] };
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
                    let ix = ct.indexes[*i].clone();
                    let name = old.indexes.iter().find(|d| usize::from(d.id) == k + 1).map(|d| d.name.clone()).unwrap_or_else(|| key_name(&ix, &w.indexes));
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
            w.indexes.push((n.clone(), single(IndexKind::Unique, &n)));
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
            if all(self, None).iter().any(|ix| serves(ix, fk)) || find(before, n).is_none() {
                continue;
            }
            if let Some((gone, _)) = had.iter().find(|(g, ix)| serves(ix, fk) && (if g == "PRIMARY" { self.primary.is_none() } else { find(&self.indexes, g).is_none() })) {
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
            let ix = Index { kind: IndexKind::Plain, name: None, parts: fk.columns.iter().map(|c| IndexPart { column: Some(c.clone()), expr: None, src: None, prefix: None, desc: false }).collect(), using: None, comment: None, invisible: false };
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

    fn col(&self, n: &str) -> Option<usize> {
        self.cols.iter().position(|c| c.name.eq_ignore_ascii_case(n))
    }

    fn sql(&self) -> String {
        let mut el: Vec<String> = self.cols.iter().map(|c| format!("{} {}", qi(&c.name), c.src)).collect();
        if let Some(p) = &self.primary {
            el.push(index_sql(None, p));
        }
        el.extend(self.indexes.iter().map(|(n, ix)| {
            let s = index_sql(Some(n), ix);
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

    fn place(&mut self, c: WCol, at: Option<usize>, place: &Place) -> Result<(), String> {
        let i = match place {
            Place::First => 0,
            Place::After(a) => self.col(a).ok_or_else(|| format!("Unknown column '{}' in '{}'", a, self.short))? + 1,
            Place::Keep => at.unwrap_or(self.cols.len()),
        };
        self.cols.insert(i.min(self.cols.len()), c);
        Ok(())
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

    /// A column renamed: keys and foreign keys follow; an expression that
    /// names it (check, generated column) cannot be rewritten yet.
    fn rename_refs(&mut self, from: &str, to: &str, exprs: &[(String, Expr)]) -> Result<(), String> {
        self.checks_allow(from, false)?;
        if let Some((what, _)) = exprs.iter().find(|(_, e)| mentions(e, from)) {
            return Err(format!("renaming column '{}' named by {} is not supported yet", from, what));
        }
        if self.key_expr_uses(from) {
            return Err(format!("Column '{}' has a functional index dependency and cannot be dropped or renamed.", from));
        }
        let fix = |ix: &mut Index| {
            for p in &mut ix.parts {
                if p.column.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(from)) {
                    p.column = Some(to.to_string());
                }
            }
        };
        if let Some(p) = &mut self.primary {
            fix(p);
        }
        for (_, ix) in &mut self.indexes {
            fix(ix);
        }
        for (_, fk) in &mut self.fks {
            for c in &mut fk.columns {
                if c.eq_ignore_ascii_case(from) {
                    *c = to.to_string();
                }
            }
            // (One that refers to the table itself.)
            let own = fk.ref_table.eq_ignore_ascii_case(if fk.ref_table.contains('.') { &self.full } else { &self.short });
            for c in fk.ref_columns.iter_mut().filter(|c| own && c.eq_ignore_ascii_case(from)) {
                *c = to.to_string();
            }
        }
        Ok(())
    }

    fn apply(&mut self, a: &AlterAction, exprs: &[(String, Expr)]) -> Result<(), String> {
        match a {
            AlterAction::Column { old, def, place } => {
                let c = &def.columns[0];
                self.add_checks(&def.checks)?;
                let (src, primary, unique) = strip_inline(&def.elements.first().map(|(_, s)| s.clone()).unwrap_or_default())?;
                if primary {
                    let same = self.primary.as_ref().is_some_and(|p| p.parts.len() == 1 && p.parts[0].column.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(old.as_deref().unwrap_or(&c.name))));
                    if self.primary.is_some() && !same {
                        return Err("Multiple primary key defined".into());
                    }
                    self.primary = Some(single(IndexKind::Primary, old.as_deref().unwrap_or(&c.name)));
                }
                if unique {
                    let col = old.as_deref().unwrap_or(&c.name);
                    let has = self.indexes.iter().any(|(_, ix)| ix.kind == IndexKind::Unique && ix.parts.len() == 1 && ix.parts[0].column.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(col)));
                    if !has {
                        let ix = single(IndexKind::Unique, col);
                        let name = key_name(&single(IndexKind::Unique, &c.name), &self.indexes);
                        self.indexes.push((name, ix));
                    }
                }
                match old {
                    None => {
                        if self.col(&c.name).is_some() {
                            return Err(format!("Duplicate column name '{}'", c.name));
                        }
                        self.place(WCol { name: c.name.clone(), src, origin: None, auto_increment: c.auto_increment }, None, place)?;
                    }
                    Some(o) => {
                        let i = self.col(o).ok_or_else(|| format!("Unknown column '{}' in '{}'", o, self.short))?;
                        if let Some(j) = self.col(&c.name) {
                            if j != i {
                                return Err(format!("Duplicate column name '{}'", c.name));
                            }
                        }
                        let was = self.cols.remove(i);
                        if !was.name.eq_ignore_ascii_case(&c.name) {
                            self.rename_refs(&was.name, &c.name, exprs)?;
                        }
                        self.place(WCol { name: c.name.clone(), src, origin: was.origin, auto_increment: c.auto_increment }, Some(i), place)?;
                    }
                }
            }
            AlterAction::Default { column, value } => {
                let i = self.col(column).ok_or_else(|| format!("Unknown column '{}' in '{}'", column, self.short))?;
                self.cols[i].src = set_default(&self.cols[i].src, value.as_deref())?;
            }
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
            AlterAction::RenameColumn { from, to } => {
                let i = self.col(from).ok_or_else(|| format!("Unknown column '{}' in '{}'", from, self.short))?;
                if self.col(to).is_some_and(|j| j != i) {
                    return Err(format!("Duplicate column name '{}'", to));
                }
                self.rename_refs(&self.cols[i].name.clone(), to, exprs)?;
                self.cols[i].name = to.clone();
            }
            AlterAction::DropColumn(n) => {
                let i = self.col(n).ok_or_else(|| cant_drop(n))?;
                self.checks_allow(n, true)?;
                if let Some((what, _)) = exprs.iter().find(|(_, e)| mentions(e, n)) {
                    return Err(format!("Cannot drop column '{}': it is used by {}", n, what));
                }
                if let Some((fk, _)) = self.fks.iter().find(|(_, f)| f.columns.iter().any(|c| c.eq_ignore_ascii_case(n))) {
                    return Err(format!("Cannot drop column '{}': needed in a foreign key constraint '{}'", n, fk));
                }
                if self.key_expr_uses(n) {
                    return Err(format!("Column '{}' has a functional index dependency and cannot be dropped or renamed.", n));
                }
                let used = |ix: &Index| ix.parts.iter().any(|p| p.column.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(n)));
                if self.primary.as_ref().is_some_and(used) {
                    return Err(format!("dropping primary key column '{}' is not supported yet: change the primary key first", n));
                }
                // As MySQL: the column leaves every key; a key left empty goes.
                for (_, ix) in &mut self.indexes {
                    ix.parts.retain(|p| !p.column.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(n)));
                }
                self.indexes.retain(|(_, ix)| !ix.parts.is_empty());
                self.cols.remove(i);
                if self.cols.is_empty() {
                    return Err("You can't delete all columns with ALTER TABLE; use DROP TABLE instead".into());
                }
            }
            AlterAction::DropIndex(n) => {
                if n.eq_ignore_ascii_case("PRIMARY") {
                    return self.apply(&AlterAction::DropPrimary, exprs);
                }
                let i = find(&self.indexes, n).ok_or_else(|| cant_drop(n))?;
                self.indexes.remove(i);
            }
            AlterAction::DropForeignKey(n) => {
                let i = find(&self.fks, n).ok_or_else(|| cant_drop(n))?;
                self.fks.remove(i);
            }
            AlterAction::DropPrimary => {
                if self.primary.take().is_none() {
                    return Err(cant_drop("PRIMARY"));
                }
            }
            AlterAction::DropConstraint(n) => {
                if let Some(i) = find(&self.fks, n) {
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
            AlterAction::Enforce { check, name, enforced } => {
                let i = find(&self.checks, name).ok_or_else(|| if *check { format!("Check constraint '{}' is not found in the table.", name) } else { format!("Constraint '{}' does not exist.", name) })?;
                self.checks[i].1.enforced = *enforced;
            }
            AlterAction::RenameIndex { from, to } => {
                let i = find(&self.indexes, from).ok_or_else(|| format!("Key '{}' doesn't exist in table '{}'", from, self.short))?;
                if find(&self.indexes, to).is_some_and(|j| j != i) || to.eq_ignore_ascii_case("PRIMARY") {
                    return Err(format!("Duplicate key name '{}'", to));
                }
                self.indexes[i].0 = to.clone();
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
                    let ix = def.indexes[*i].clone();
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
    let old = cat.get(&name).cloned().ok_or_else(|| format!("table {} does not exist", name))?;
    let old_sql = cat.create_sql.get(&name).cloned().unwrap_or_default();
    let Some(Stmt::CreateTable(ct)) = crate::parse_script(&old_sql).map_err(|e| e.to_string())?.into_iter().next().map(|p| p.stmt) else {
        return Err(format!("catalog entry for {} is not a CREATE TABLE", name));
    };
    let mut w = Work::from(&ct, &old)?;
    let before_fks = w.fks.clone();
    let had: Vec<(String, Index)> = w.primary.iter().map(|p| ("PRIMARY".to_string(), p.clone())).chain(w.indexes.iter().cloned()).collect();
    // Generated columns' expressions name columns too.
    let exprs: Vec<(String, Expr)> = ct.columns.iter().filter_map(|c| c.generated.as_ref().map(|(e, _)| (format!("generated column {}", c.name), e.clone()))).collect();
    // Does it change the checks and nothing else?
    let mut checks_only = true;
    for act in &a.actions {
        checks_only &= match act {
            AlterAction::Add(def) => matches!(def.elements.first(), Some((Elem::Check(_), _))),
            AlterAction::DropConstraint(n) => find(&w.fks, n).is_none() && find(&w.checks, n).is_some(),
            AlterAction::DropCheck(_) | AlterAction::Enforce { .. } | AlterAction::ByCopy => true,
            _ => false,
        };
        w.apply(act, &exprs).map_err(|e| match act {
            // (What MySQL says first.)
            AlterAction::DropColumn(n) if e.starts_with("dropping primary key") => crate::fk::needed_column(cat, &old, |c| !c.eq_ignore_ascii_case(n)).err().unwrap_or(e),
            _ => e,
        })?;
    }
    w.fk_indexes(&before_fks, &had)?;
    w.name_checks();
    let sql = w.sql();
    let Some(Stmt::CreateTable(new_ct)) = crate::parse_script(&sql).map_err(|e| format!("ALTER TABLE built a statement nadb cannot read back ({}): {}", e, sql))?.into_iter().next().map(|p| p.stmt) else {
        return Err("ALTER TABLE built no CREATE TABLE".into());
    };
    charsets(&new_ct)?;
    crate::catalog::check_column_exprs(&new_ct)?;
    let new = Arc::new(TableDef::new(&new_ct, old.id, &name)?);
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
    let by_copy = crate::bycopy::copies(a, (&ct, &old), (&new_ct, &new), &from, !s.no_fk_checks);
    if by_copy && crate::refnames::of_a_key(cat, &old, &new, &from) {
        return Err("ALGORITHM=COPY is not supported. Reason: Columns participating in a foreign key are renamed. Try ALGORITHM=INPLACE.".into());
    }
    let counted = || altered(if by_copy { rd.count(&prefix(old.id, 0), &prefix(old.id, 1)) as u64 } else { 0 });

    // Only defaults change: the rows stay as they are (as MySQL, which
    // changes no row either), so a table of any size takes it at once.
    if a.actions.iter().all(|x| matches!(x, AlterAction::Default { .. } | AlterAction::Hint(_) | AlterAction::ByCopy | AlterAction::TableOption(..))) {
        // A value the column cannot hold is refused now, not at the next
        // INSERT (MySQL's 1067).
        for act in &a.actions {
            let AlterAction::Default { column, value: Some(_) } = act else { continue };
            let Some(c) = new.column(column).map(|i| &new.columns[i]) else { continue };
            crate::exec::check_default(c)?;
        }
        let mut batch = Batch::default();
        let mut v = old.id.to_be_bytes().to_vec();
        v.extend_from_slice(sql.as_bytes());
        batch.put(catalog_table_key(&name), v);
        crate::refnames::put(&mut batch, &followed);
        // AUTO_INCREMENT=n: the next id is n, or past the ids used (MySQL).
        for act in &a.actions {
            let AlterAction::TableOption(k, val) = act else { continue };
            if k != "AUTO_INCREMENT" {
                continue;
            }
            let n: u64 = opt_text(val).parse().map_err(|_| format!("Incorrect value for AUTO_INCREMENT: '{}'", opt_text(val)))?;
            let used = rd.get(&catalog_autoinc_key(old.id)).and_then(|b| b.get(..8).map(|x| u64::from_le_bytes(x.try_into().unwrap()))).unwrap_or(0);
            batch.put(catalog_autoinc_key(old.id), n.saturating_sub(1).max(used).to_le_bytes().to_vec());
        }
        return Ok((batch, counted()));
    }
    // Only checks change: the rows are asked those now enforced and stay as
    // they are, whatever the size of the table.
    if checks_only {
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
    if !by_copy && !a.actions.iter().any(|x| matches!(x, AlterAction::Force)) && rows_stay(&old, &new, &from) {
        let mut batch = Batch::default();
        let mut v = old.id.to_be_bytes().to_vec();
        v.extend_from_slice(sql.as_bytes());
        batch.put(catalog_table_key(&name), v);
        crate::refnames::put(&mut batch, &followed);
        return Ok((batch, counted()));
    }
    let new_ai = w.cols.iter().any(|c| c.auto_increment && c.origin.is_none());
    let first_row = rd.scan(&prefix(old.id, 0), &prefix(old.id, 1), 1);
    if new_ai && !first_row.is_empty() {
        return Err("adding an AUTO_INCREMENT column to a table with rows is not supported yet".into());
    }
    // More rows than one entry should carry: copied a chunk at a time into a
    // new id, by `step`, and swapped in at the end (M3.7).
    let (page, more) = rd.scan_page(&prefix(old.id, 0), &prefix(old.id, 1), chunk_rows() + 1, false);
    let big = more || page.len() > chunk_rows() || page.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > CHUNK_BYTES;
    drop(page);
    if big && chunked() {
        let id = rd.get(&catalog_next_id_key()).map(|v| u32::from_le_bytes(v[..4].try_into().unwrap())).unwrap_or(1);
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
        };
        let mut batch = Batch::default();
        batch.put(catalog_next_id_key(), (id + 1).to_le_bytes().to_vec());
        batch.put(catalog_altering_key(old.id), c.encode());
        return Ok((batch, Outcome { note: Some(COPYING.into()), ..Outcome::default() }));
    }
    let mut batch = Batch::default();
    let keys = table_keys(rd, old.id);
    let rows: Vec<&(Vec<u8>, Vec<u8>)> = keys.iter().filter(|(k, _)| k.starts_with(&prefix(old.id, 0))).collect();
    if rows.len() > ALTER_MAX_ROWS {
        return Err(format!("ALTER TABLE rewrites the whole table in one step; {} has {} rows, over the {} nadb allows for now", name, rows.len(), ALTER_MAX_ROWS));
    }
    for (k, _) in &keys {
        batch.del(k.clone());
    }
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    let mut written: Vec<Vec<Value>> = Vec::with_capacity(rows.len());
    for (row, (_, bytes)) in rows.into_iter().enumerate() {
        let vals = convert(&old, &new, &from, bytes, row, ctx)?;
        put_row(&new, &vals, &mut batch, &mut seen, None)?;
        written.push(vals);
    }
    // Rows must satisfy the foreign keys of the new definition (checked once
    // all are written, so a self-reference finds rows later in the scan).
    if let Some(new) = crate::refnames::to_ask(&old, &new, &from).filter(|_| !s.no_fk_checks) {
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
    let mut v = old.id.to_be_bytes().to_vec();
    v.extend_from_slice(sql.as_bytes());
    batch.put(catalog_table_key(&name), v);
    crate::refnames::put(&mut batch, &followed);
    Ok((batch, altered(if by_copy { written.len() as u64 } else { 0 })))
}

/// Are the rows and index entries of `old`, as they lie, those of `new`?
/// (`from`: the old column each new one is.)
fn rows_stay(old: &TableDef, new: &TableDef, from: &[Option<usize>]) -> bool {
    let had = old.columns.len();
    let same = |(i, c): (usize, &ColDef)| match old.columns.get(i) {
        Some(c0) => from[i] == Some(i) && c.kind == c0.kind && c.stamp == c0.stamp && (c.nullable || !c0.nullable) && c.generated == c0.generated && c.auto_increment == c0.auto_increment,
        None => from[i].is_none() && c.nullable && matches!(c.default, None | Some(Default::Value(Lit::Null))) && c.generated.is_none() && !c.auto_increment && c.name != HIDDEN_ROW,
    };
    let parts = |a: &[Part], b: &[Part]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.col == b.col && a.prefix == b.prefix && a.desc == b.desc);
    let keys = old.indexes.len() == new.indexes.len() && old.indexes.iter().zip(&new.indexes).all(|(a, b)| a.id == b.id && a.unique == b.unique && parts(&a.parts, &b.parts));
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
fn convert(old: &TableDef, new: &TableDef, from: &[Option<usize>], bytes: &[u8], row: usize, ctx: &mut Ctx) -> Result<Vec<Value>, String> {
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
                    _ => ov[i].clone(),
                };
                // (Spaces too many are an error here, where a write cuts them.)
                if matches!((&v, &c.kind), (Value::Text(t), Kind::Text { fixed: false, .. }) if crate::value::spaces_from(t, &c.kind).is_some()) {
                    return Err(format!("Data truncated for column '{}' at row {}", c.name, row + 1));
                }
                v.coerce(&c.kind).map_err(|e| {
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
                let d = default_value(c, ctx)?;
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
            return Err(format!("Invalid use of NULL value: column '{}' has NULL in existing rows", c.name));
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
        let (k, v, unique) = index_entry(new, ix, vals, &pk);
        if unique && taken(&k, seen) {
            return Err(crate::exec::duplicate(new, Some(ix), vals));
        }
        batch.put(k, v);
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
        })
    }
}

#[cfg(test)]
pub(crate) fn tests_round_trip() {
    let c = Copying { name: "app.t".into(), old_id: 7, new_id: 9, sql: "CREATE TABLE t (id INT PRIMARY KEY)".into(), from: vec![Some(0), None, Some(3)], now: "2026-12-27 00:00:00.000000".into(), rng: 42, fk_checks: true, by_copy: true, phase: Phase::Referrers, at: vec![0, 0, 0, 9, 0, 0, 1, 0], child: "app.k".into(), rows: 12 };
    assert_eq!(Copying::decode(&c.encode()), Some(c.clone()));
    let b = c.encode();
    for n in 0..b.len() {
        assert_eq!(Copying::decode(&b[..n]), None, "cut at {}", n);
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
    let fail = |table: String, new_id: u32, error: String| {
        let mut batch = Batch::default();
        batch.del(key.clone());
        crate::ddl::leave_rows(new_id, &mut batch);
        Step::Failed { batch, table, error }
    };
    let Some(mut c) = Copying::decode(&v) else {
        // A state this build cannot read: drop it (the old table is whole).
        let mut batch = Batch::default();
        batch.del(key.clone());
        return Some(Step::Failed { batch, table: String::new(), error: "ALTER TABLE stopped: its copy's state is unreadable".into() });
    };
    let Some(old) = cat.get(&c.name).filter(|t| t.id == c.old_id).cloned() else {
        return Some(fail(c.name.clone(), c.new_id, format!("ALTER TABLE stopped: table {} changed while it was copied", c.name)));
    };
    let new = match crate::parse_script(&c.sql).map_err(|e| e.to_string()).and_then(|mut v| match v.drain(..).next().map(|p| p.stmt) {
        Some(Stmt::CreateTable(ct)) => TableDef::new(&ct, c.new_id, &c.name).map(Arc::new),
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
                let (page, more) = rd.scan_page(&c.at, &end, chunk_rows(), false);
                let mut seen = HashSet::new();
                let mut bytes = 0;
                let mut stopped = None;
                for (k, v) in &page {
                    let vals = convert(&old, &new, &c.from, v, c.rows as usize, &mut ctx)?;
                    put_row(&new, &vals, &mut batch, &mut seen, Some(rd))?;
                    c.rows += 1;
                    bytes += v.len();
                    if bytes >= CHUNK_BYTES || began.elapsed() >= std::time::Duration::from_millis(50) {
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
                let Some(new) = crate::refnames::to_ask(&old, &new, &c.from).filter(|_| c.fk_checks) else {
                    c.phase = Phase::Referrers;
                    c.at = Vec::new();
                    return Ok(());
                };
                let (page, more) = rd.scan_page(&c.at, &prefix(c.new_id, 1), chunk_rows(), false);
                for (_, v) in &page {
                    let vals = row_decode(v, new.columns.len())?;
                    crate::fk::check_child(&cat2, &new, &vals, None, rd, &batch)?;
                }
                match page.last() {
                    Some((k, _)) if more => c.at = [k.as_slice(), &[0]].concat(),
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
    batch.put(key, c.encode());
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
    crate::ddl::leave_rows(old.id, batch);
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
}
