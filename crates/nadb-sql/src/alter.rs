//! ALTER TABLE (doc 10). The table's CREATE TABLE is rebuilt from its
//! elements as written (columns keep their text; keys and foreign keys are
//! printed from the parse, so each gets an explicit name), the result is
//! parsed and checked like a CREATE, and the rows are rewritten under the new
//! definition: values carried by column name, new columns given their
//! default, generated columns recomputed, every index entry rebuilt, unique
//! keys and NOT NULL checked. Catalog entry and rows change in one batch, so
//! one log entry: readers see the old table or the new one, never a mix.
//!
//! The rewrite is the whole table in one batch: fine for application
//! schemas (what ORMs migrate), not yet for tables of millions of rows
//! (refused above ALTER_MAX_ROWS rather than building a huge entry).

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
    Index { kind, name: None, parts: vec![IndexPart { column: Some(col.to_string()), expr: None, prefix: None, desc: false }], using: None, comment: None, invisible: false }
}

fn index_sql(name: Option<&str>, ix: &Index) -> String {
    let parts: Vec<String> = ix
        .parts
        .iter()
        .map(|p| {
            let mut s = qi(p.column.as_deref().unwrap_or(""));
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
        let mut w = Work { short: short.clone(), cols: vec![], primary: None, indexes: vec![], fks: vec![], checks: vec![], options: ct.options_src.clone(), made: vec![] };
        let mut k = 0;
        let mut inline_unique = Vec::new();
        for (e, src) in &ct.elements {
            match e {
                Elem::Column(n) => {
                    let auto_increment = ct.columns.iter().any(|c| c.name == *n && c.auto_increment);
                    let (src, primary, unique) = strip_inline(src)?;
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
                    if ix.parts.iter().any(|p| p.expr.is_some()) {
                        return Err("ALTER TABLE on a table with an expression index is not supported yet".into());
                    }
                    let name = old.indexes.get(k).map(|d| d.name.clone()).unwrap_or_else(|| key_name(&ix, &w.indexes));
                    k += 1;
                    if src.contains(FK_MADE) {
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
            let ix = Index { kind: IndexKind::Plain, name: None, parts: fk.columns.iter().map(|c| IndexPart { column: Some(c.clone()), expr: None, prefix: None, desc: false }).collect(), using: None, comment: None, invisible: false };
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
            AlterAction::RenameTable(_) => return Err("RENAME with other changes in one ALTER TABLE is not supported yet: rename in its own statement".into()),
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
            AlterAction::Add(def) => match def.elements.first() {
                Some((Elem::Primary, _)) => {
                    if self.primary.is_some() {
                        return Err("Multiple primary key defined".into());
                    }
                    self.primary = def.indexes.iter().find(|i| i.kind == IndexKind::Primary).cloned();
                }
                Some((Elem::Index(i), _)) => {
                    let ix = def.indexes[*i].clone();
                    if ix.parts.iter().any(|p| p.expr.is_some()) {
                        return Err("expression indexes are not supported by ALTER TABLE yet".into());
                    }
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
fn implicit_default(k: &Kind) -> Option<Value> {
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
            AlterAction::DropCheck(_) | AlterAction::Enforce { .. } => true,
            _ => false,
        };
        w.apply(act, &exprs)?;
    }
    w.fk_indexes(&before_fks, &had)?;
    w.name_checks();
    let sql = w.sql();
    let Some(Stmt::CreateTable(new_ct)) = crate::parse_script(&sql).map_err(|e| format!("ALTER TABLE built a statement nadb cannot read back ({}): {}", e, sql))?.into_iter().next().map(|p| p.stmt) else {
        return Err("ALTER TABLE built no CREATE TABLE".into());
    };
    crate::catalog::check_column_exprs(&new_ct)?;
    let new = Arc::new(TableDef::new(&new_ct, old.id, &name)?);
    crate::checks::validate(&new, cat)?;
    let mut cat2 = cat.clone();
    cat2.tables.insert(name.clone(), new.clone());
    if !s.no_fk_checks {
        crate::fk::check_create(&cat2, &new)?;
        crate::fk::check_referrers(&cat2, &new)?;
    }

    // Only defaults change: the rows stay as they are (as MySQL, which
    // changes no row either), so a table of any size takes it at once.
    if a.actions.iter().all(|x| matches!(x, AlterAction::Default { .. })) {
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
        return Ok((batch, Outcome::default()));
    }
    // Only checks change: the rows are asked those now enforced and stay as
    // they are, whatever the size of the table.
    if checks_only {
        let was = |n: &str| old.checks.iter().any(|c| c.active() && c.name.eq_ignore_ascii_case(n));
        let fresh: Vec<&crate::checks::CheckDef> = new.checks.iter().filter(|c| c.active() && !was(&c.name)).collect();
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
        return Ok((batch, Outcome::default()));
    }
    let mut batch = Batch::default();
    let keys = table_keys(rd, old.id);
    let rows: Vec<&(Vec<u8>, Vec<u8>)> = keys.iter().filter(|(k, _)| k.starts_with(&prefix(old.id, 0))).collect();
    if rows.len() > ALTER_MAX_ROWS {
        return Err(format!("ALTER TABLE rewrites the whole table in one step; {} has {} rows, over the {} nadb allows for now", name, rows.len(), ALTER_MAX_ROWS));
    }
    let new_ai = w.cols.iter().any(|c| c.auto_increment && c.origin.is_none());
    if new_ai && !rows.is_empty() {
        return Err("adding an AUTO_INCREMENT column to a table with rows is not supported yet".into());
    }
    // Where each new column's values come from.
    let from: Vec<Option<usize>> = new
        .columns
        .iter()
        .map(|c| w.cols.iter().find(|x| x.name.eq_ignore_ascii_case(&c.name)).and_then(|x| x.origin.as_ref()).and_then(|o| old.column(o)))
        .collect();
    for (k, _) in &keys {
        batch.del(k.clone());
    }
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    let mut written: Vec<Vec<Value>> = Vec::with_capacity(rows.len());
    for (_, bytes) in rows {
        let ov = row_decode(bytes, old.columns.len())?;
        let mut vals = Vec::with_capacity(new.columns.len());
        for (j, c) in new.columns.iter().enumerate() {
            let v = match from[j] {
                Some(i) if c.generated.is_none() => ov[i].clone().coerce(&c.kind).map_err(|e| format!("{} for column '{}': {}", if e.contains("out of range") { "Out of range value" } else { "Data truncated" }, c.name, e))?,
                Some(_) => Value::Null,
                None if c.generated.is_some() => Value::Null,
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
                let snapshot = vals.clone();
                let lookup = |_: Option<&str>, n: &str| new.column(n).map(|i| snapshot[i].clone());
                vals[ci] = crate::eval::eval(e, &lookup, ctx).and_then(|v| v.coerce(&c.kind)).map_err(|e| format!("generated column {}: {}", c.name, e))?;
            }
        }
        for (ci, c) in new.columns.iter().enumerate() {
            if !c.nullable && vals[ci].is_null() {
                return Err(format!("Invalid use of NULL value: column '{}' has NULL in existing rows", c.name));
            }
        }
        crate::checks::check_row(&new, &vals, ctx)?;
        let pk = pk_bytes(&new, &vals);
        let rk = row_key(&new, &pk);
        if !seen.insert(rk.clone()) {
            return Err(format!("Duplicate entry '{}' for key 'PRIMARY'", show(&new.pk.iter().map(|p| vals[p.col].clone()).collect::<Vec<_>>())));
        }
        batch.put(rk, row_encode(&vals));
        for ix in &new.indexes {
            let (k, v, unique) = index_entry(&new, ix, &vals, &pk);
            if unique && !seen.insert(k.clone()) {
                return Err(format!("Duplicate entry '{}' for key '{}.{}'", show(&ix.parts.iter().map(|p| vals[p.col].clone()).collect::<Vec<_>>()), w.short, ix.name));
            }
            batch.put(k, v);
        }
        written.push(vals);
    }
    // Rows must satisfy the foreign keys of the new definition (checked once
    // all are written, so a self-reference finds rows later in the scan).
    if !s.no_fk_checks && !new.foreign_keys.is_empty() {
        for vals in &written {
            crate::fk::check_child(&cat2, &new, vals, None, rd, &batch)?;
        }
    }
    // Children in other tables must still find their parent under the new
    // definition (review of 95e2e62: a parent column changed to a binary
    // collation left a child 'ABC' under parent 'abc').
    if !s.no_fk_checks {
        for c in crate::fk::referrers(&cat2, &new) {
            for (_, bytes) in table_keys(rd, c.id).iter().filter(|(k, _)| k.starts_with(&prefix(c.id, 0))) {
                let vals = row_decode(bytes, c.columns.len())?;
                crate::fk::check_child(&cat2, &c, &vals, None, rd, &batch).map_err(|e| format!("Cannot change table '{}': rows of {} would lose their parent: {}", name, c.name, e))?;
            }
        }
    }
    let mut v = old.id.to_be_bytes().to_vec();
    v.extend_from_slice(sql.as_bytes());
    batch.put(catalog_table_key(&name), v);
    Ok((batch, Outcome::default()))
}

fn show(vals: &[Value]) -> String {
    vals.iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect::<Vec<_>>().join("-")
}

/// CREATE TABLE's statement with the indexes its foreign keys need (as
/// MySQL, which adds one for a key no index serves), or None when none is
/// needed or the table is one this module cannot rewrite.
pub(crate) fn with_fk_indexes(ct: &CreateTable, def: &TableDef) -> Result<Option<String>, String> {
    if ct.foreign_keys.is_empty() {
        return Ok(None);
    }
    let Ok(mut w) = Work::from(ct, def) else { return Ok(None) };
    w.fk_indexes(&[], &[])?;
    if w.made.is_empty() {
        return Ok(None);
    }
    w.name_checks();
    Ok(Some(w.sql()))
}
