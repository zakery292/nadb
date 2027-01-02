//! Table definitions and key layout (doc 08 §3).
//!
//! key = table id (u32 BE) + index id (u16 BE) + ...
//! table 0 is the catalog: 'T' + name → (id, CREATE TABLE text),
//! 'N' → next table id, 'A' + id → auto-increment counter.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::ast::{self, CreateTable, Expr, IndexKind, Lit, Stmt};
use crate::value::{Kind, TextMode};

pub fn prefix(table: u32, index: u16) -> Vec<u8> {
    let mut k = table.to_be_bytes().to_vec();
    k.extend_from_slice(&index.to_be_bytes());
    k
}

// 0.1.3 stored both `m`.`n.t` and `m.n`.`t` as m.n.t. ALTER (including
// CREATE INDEX) could rewrite either definition as CREATE TABLE `t`.
// A view stores its SELECT without its own name. The split is lost in
// both cases, so load the flat key as is, even when it has several dots.
pub fn catalog_table_key(name: &str) -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'T');
    k.extend_from_slice(name.as_bytes());
    k
}
/// A database's defaults. Older nodes ignore this prefix.
pub fn database_key(name: &str) -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'D');
    k.extend_from_slice(name.as_bytes());
    k
}
pub fn catalog_next_id_key() -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'N');
    k
}
pub fn catalog_autoinc_key(table: u32) -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'A');
    k.extend_from_slice(&table.to_be_bytes());
    k
}

/// A table id whose rows are to be cleared (TRUNCATE, DROP): how far that
/// is, as the next key; empty: from the start.
pub fn catalog_dropped_key(table: u32) -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'G');
    k.extend_from_slice(&table.to_be_bytes());
    k
}

/// A table that an ALTER TABLE is copying, a chunk at a time, into a new
/// id (alter::step): the copy's state. One for each table's id.
pub fn catalog_altering_key(table: u32) -> Vec<u8> {
    let mut k = catalog_altering_prefix();
    k.extend_from_slice(&table.to_be_bytes());
    k
}

pub fn catalog_altering_prefix() -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'L');
    k
}

/// The name of the hidden row id of a table without a primary key: no
/// statement can name it.
pub const HIDDEN_ROW: &str = "\u{0}row";
/// The number of a row of a table held for a statement (query.rs).
pub const NUMBER: &str = "\u{0}number";
/// The name by which the query itself asks for either of the two.
pub const WHICH: &str = "\u{0}which";

/// The start of the name of a hidden column a key on an expression reads
/// (then the expression, see expr_col).
pub const HIDDEN_EXPR: &str = "\u{0}fx";

/// The hidden column of a key part on an expression: its name carries the
/// expression as written (after a \u{1}).
fn expr_col(p: &ast::IndexPart) -> String {
    format!("{}\u{1}{}", HIDDEN_EXPR, p.src.clone().unwrap_or_else(|| p.expr.as_ref().map(crate::query::expr_text).unwrap_or_default()))
}

fn mode_of_kind(k: &Kind, table: TextMode) -> TextMode {
    match k {
        Kind::Text { mode, .. } => *mode,
        _ => table,
    }
}

/// The type of a key's expression, from what it is made of; None: not
/// one nadb can tell (a CAST says it).
fn expr_kind(e: &Expr, cols: &[ColDef], table: TextMode) -> Option<Kind> {
    let of = |x: &Expr| expr_kind(x, cols, table);
    let text = |m: TextMode| Kind::Text { max_chars: Some(768), max_bytes: None, mode: m, members: None, cs: crate::value::Charset::Full, fixed: false };
    let mode_of = |x: &Expr| match of(x) {
        Some(Kind::Text { mode, .. }) => mode,
        _ => table,
    };
    let int = Kind::Int { bits: 64, unsigned: false };
    Some(match e {
        Expr::Col(_, n) => cols.iter().find(|c| c.name.eq_ignore_ascii_case(n))?.kind.clone(),
        Expr::Lit(Lit::Num(n)) if !n.contains(['.', 'e', 'E']) => int,
        Expr::Lit(Lit::Str(_)) => text(table),
        Expr::Cast { ty, .. } => {
            let t = ty.to_ascii_lowercase();
            let t = t.trim();
            if t.contains("array") {
                return None;
            }
            match t {
                "signed" | "signed integer" => int,
                "unsigned" | "unsigned integer" => Kind::Int { bits: 64, unsigned: true },
                "date" => Kind::Date,
                "double" | "real" | "float" => Kind::Float { single: t == "float", unsigned: false },
                "json" => return None,
                _ => {
                    let stmt = crate::parse_script(&format!("CREATE TABLE x (a {})", t)).ok()?.into_iter().next()?.stmt;
                    let ast::Stmt::CreateTable(ct) = stmt else { return None };
                    let c = ct.columns.first()?;
                    if matches!(c.ty.base, ast::Base::Binary) {
                        Kind::Bytes { max: c.ty.args.first().map(|n| *n as u64), fixed: false }
                    } else {
                        Kind::from_type(&c.ty, table)
                    }
                }
            }
        }
        Expr::Json { unquote: true, .. } => text(TextMode::Exact { pad: false }),
        Expr::Binary(o, a, b) if matches!(o.as_str(), "+" | "-" | "*" | "DIV" | "div" | "%" | "MOD" | "mod") => match (of(a)?, of(b)?) {
            (Kind::Int { .. }, Kind::Int { .. }) => int,
            _ => Kind::Float { single: false, unsigned: false },
        },
        Expr::Binary(o, _, _) if o == "/" => Kind::Float { single: false, unsigned: false },
        Expr::Unary("-", a) => of(a)?,
        Expr::Func(n, a) => match n.to_ascii_lowercase().as_str() {
            "lower" | "upper" | "lcase" | "ucase" | "trim" | "ltrim" | "rtrim" | "substring" | "substr" | "left" | "right" | "replace" | "lpad" | "rpad" | "reverse" | "concat" | "concat_ws" | "soundex" | "substring_index" => text(a.first().map(mode_of).unwrap_or(table)),
            "md5" | "sha1" | "sha" | "sha2" | "hex" | "date_format" | "json_unquote" => text(table),
            "collate" => match a.get(1) {
                Some(Expr::Lit(Lit::Str(c))) => text(TextMode::from_collation(c)),
                _ => return None,
            },
            "length" | "char_length" | "character_length" | "octet_length" | "bit_length" | "year" | "month" | "day" | "dayofmonth" | "hour" | "minute" | "second" | "dayofweek" | "dayofyear" | "weekday" | "quarter" | "week" | "yearweek" | "to_days" | "datediff" | "crc32" | "ascii" | "ord" | "sign" | "locate" | "instr" | "find_in_set" => int,
            "abs" => of(a.first()?)?,
            // The type all of them fit, as MySQL (IFNULL(int, varchar) is
            // text: P243); NULL takes any.
            "ifnull" | "coalesce" | "if" | "nullif" => {
                let args: Vec<&Expr> = match n.to_ascii_lowercase().as_str() {
                    "if" => a.iter().skip(1).collect(),
                    "nullif" => a.iter().take(1).collect(),
                    _ => a.iter().collect(),
                };
                let kinds: Vec<Kind> = args.iter().filter(|x| !matches!(x, Expr::Lit(Lit::Null))).map(|x| of(x)).collect::<Option<_>>()?;
                crate::commontype::unite(&kinds).or_else(|| kinds.iter().find_map(|k| matches!(k, Kind::Text { members: None, .. }).then(|| text(mode_of_kind(k, table)))).or_else(|| kinds.iter().any(|k| matches!(k, Kind::Text { .. })).then(|| text(table))))?
            }
            "date" => Kind::Date,
            "floor" | "ceil" | "ceiling" => match of(a.first()?)? {
                Kind::Int { .. } => int,
                _ => Kind::Int { bits: 64, unsigned: false },
            },
            "round" | "truncate" | "sqrt" | "exp" | "ln" | "log" | "log2" | "log10" | "power" | "pow" => Kind::Float { single: false, unsigned: false },
            _ => return None,
        },
        _ => return None,
    })
}

/// Smallest key above every key that starts with `p`.
pub fn prefix_end(p: &[u8]) -> Vec<u8> {
    let mut e = p.to_vec();
    while let Some(last) = e.pop() {
        if last < 0xff {
            e.push(last + 1);
            return e;
        }
    }
    vec![0xff; p.len() + 1]
}

#[derive(Clone, PartialEq)]
pub struct ColDef {
    pub name: String,
    pub kind: Kind,
    /// How its numbers are written as texts: ZEROFILL, FLOAT(7,3).
    pub shown: crate::recast::Shown,
    /// A TIMESTAMP: stored in UTC, shown in the session's time (zone.rs).
    pub stamp: bool,
    pub nullable: bool,
    pub default: Option<ast::Default>,
    pub generated: Option<(Expr, bool)>,
    pub on_update_now: bool,
    pub auto_increment: bool,
}

// (shape() hashes this, and nodes of other versions compare it: without `shown`.)
impl std::fmt::Debug for ColDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ColDef").field("name", &self.name).field("kind", &self.kind).field("stamp", &self.stamp).field("nullable", &self.nullable)
            .field("default", &self.default).field("generated", &self.generated).field("on_update_now", &self.on_update_now).field("auto_increment", &self.auto_increment).finish()
    }
}

#[derive(Clone, Debug)]
pub struct Part {
    pub col: usize,
    pub prefix: Option<u32>,
    pub desc: bool,
}

#[derive(Clone)]
pub struct IdxDef {
    pub fulltext: bool,
    pub id: u16,
    pub name: String,
    pub unique: bool,
    pub parts: Vec<Part>,
    /// Kept up to date, but no query reads by it.
    pub invisible: bool,
    pub comment: Option<String>,
    /// For one statement of a transaction: a unique key read as one that is
    /// not, as some value of it is two rows' (`read_twice`).
    pub twice: bool,
}

impl IdxDef {
    /// A transaction that reads an earlier moment can see one value of a
    /// unique key in two rows (P245). Then there is the one entry without a
    /// primary key, and another with the older row's: both are found by the
    /// value, but not in the order of their primary keys.
    pub fn read_twice(&mut self) {
        self.twice |= self.unique;
        self.unique = false;
    }
    /// The parts that an entry begins with. Of a full-text index it is one, the
    /// word, however many columns it reads.
    pub(crate) fn stored(&self) -> &[Part] {
        if self.fulltext { &self.parts[..self.parts.len().min(1)] } else { &self.parts }
    }

    /// Are the entries of equal values in the order of the primary key? (Asked
    /// of the definition, which every copy of a table carries with it: a
    /// stand-in under row policies has another number than its table.)
    pub(crate) fn then_by_pk(&self) -> bool {
        !self.unique && !self.twice
    }
}

// shape() hashes Debug (`twice` is never in a stored catalog). Keep the exact representation of older BTREEs.
impl std::fmt::Debug for IdxDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("IdxDef");
        d.field("id", &self.id).field("name", &self.name).field("unique", &self.unique)
            .field("parts", &self.parts).field("invisible", &self.invisible).field("comment", &self.comment);
        if self.fulltext {
            d.field("fulltext", &crate::fulltext::version(self));
        }
        d.finish()
    }
}

impl TableDef {
    /// The indexes an ordinary range or ordered scan may read by, with their places in `indexes`.
    pub(crate) fn seen(&self) -> impl Iterator<Item = (usize, &IdxDef)> {
        self.indexes.iter().enumerate().filter(|(_, ix)| !ix.invisible && !ix.fulltext)
    }
}

#[derive(Clone, Debug)]
pub struct TableDef {
    pub id: u32,
    /// "database.table"
    pub name: String,
    pub columns: Vec<ColDef>,
    pub pk: Vec<Part>,
    pub indexes: Vec<IdxDef>,
    pub foreign_keys: Vec<ast::ForeignKey>,
    /// CHECK constraints, in the order they are asked (checks.rs).
    pub checks: Vec<crate::checks::CheckDef>,
    pub comment: Option<String>,
    pub auto_increment_start: Option<u64>,
    /// A connection's own (temporary.rs): no right, column grant or policy
    /// of a table of its name is for it.
    pub temporary: bool,
    /// The hidden columns of its keys on expressions hold what these rules
    /// give, in every row (rules.rs): conditions may be answered from them.
    pub trusted: bool,
    /// Its stored text has the word that keeps older versions out: an index
    /// was dropped and no row written since (alter::NUMBERED).
    pub numbered: bool,
}

pub fn default_collation(charset: &str) -> String {
    match charset.to_ascii_lowercase().as_str() {
        "utf8mb4" => "utf8mb4_0900_ai_ci".into(),
        "utf8" | "utf8mb3" => "utf8mb3_general_ci".into(),
        "binary" => "binary".into(),
        "ascii" => "ascii_general_ci".into(),
        // (MySQL's default for latin1.)
        "latin1" => "latin1_swedish_ci".into(),
        other => format!("{}_general_ci", other),
    }
}

/// Generated columns and DEFAULT expressions cannot hold a subquery (MySQL
/// refuses them at CREATE / ALTER: 3102, 3769; for CHECK see checks.rs).
/// Review of 146589d: they were accepted and every INSERT then failed.
pub fn check_column_exprs(ct: &CreateTable) -> Result<(), String> {
    // A bit for each member, in 64 (review of 80e1ed8: 65 were taken, and
    // reading the 65th as a number overflowed).
    if let Some(c) = ct.columns.iter().find(|c| c.ty.base == crate::ast::Base::Set && c.ty.members.len() > 64) {
        return Err(format!("Too many strings for column {} and SET", c.name));
    }
    if let Some(why) = ct.columns.iter().find_map(|c| c.not_yet) {
        return Err(why.into());
    }
    let own = ct.columns.iter().flat_map(|c| c.generated.as_ref().map(|g| &g.0).into_iter().chain(match &c.default {
        Some(ast::Default::Expr(e)) => Some(e),
        _ => None,
    }));
    let mut why = None;
    own.chain(ct.checks.iter().map(|c| &c.expr)).for_each(|e| {
        crate::query::walk(e, &mut |x| {
            if let Some(n) = crate::functions::first(x) {
                why = why.take().or(Some(format!("FUNCTION {} does not exist", n)));
            } else if let Expr::Func(n, _) = x {
                why = why.take().or_else(|| crate::funcs::unknown(n));
            }
        })
    });
    if let Some(e) = why {
        return Err(e);
    }
    for c in &ct.columns {
        if c.generated.as_ref().is_some_and(|(e, _)| crate::query::has_subquery(e)) {
            return Err(format!("Expression of generated column '{}' contains a disallowed function.", c.name));
        }
        if let Some(f) = c.generated.as_ref().and_then(|(e, _)| crate::checks::disallowed(e, false)) {
            return Err(format!("Expression of generated column '{}' contains a disallowed function: {}.", c.name, f));
        }
        if let Some(ast::Default::Expr(e)) = &c.default {
            if crate::query::has_subquery(e) {
                return Err(format!("Default value expression of column '{}' contains a disallowed function.", c.name));
            }
            if let Some(f) = crate::checks::disallowed(e, true) {
                return Err(format!("Default value expression of column '{}' contains a disallowed function: {}.", c.name, f));
            }
        }
    }
    Ok(())
}

impl TableDef {
    /// Fingerprint of the definition: columns, types, keys, indexes,
    /// defaults, generated columns, foreign keys; not the table id. Two
    /// tables built from equivalent CREATE TABLEs have the same one.
    pub fn shape(&self) -> String {
        let mut d = self.clone();
        d.id = 0;
        d.name = d.name.to_ascii_lowercase();
        d.trusted = false;
        d.numbered = false;
        // (An index's place, also where its number is another by now.)
        let mut ids: Vec<u16> = d.indexes.iter().map(|i| i.id).collect();
        ids.sort_unstable();
        d.indexes.iter_mut().for_each(|i| i.id = ids.partition_point(|n| *n < i.id) as u16 + 1);
        // (That one is no part of the definition, and another version of
        // nadb may compare.)
        let text = format!("{:?}", d);
        let text = text.strip_suffix(", trusted: false, numbered: false }").map_or(text.clone(), |t| format!("{} }}", t));
        format!("{:016x}", crate::canon::row_hash(text.as_bytes()))
    }

    pub fn new(ct: &CreateTable, id: u32, full_name: &str) -> Result<TableDef, String> {
        let table_coll = ct
            .option("COLLATE")
            .or(ct.option("DEFAULT COLLATE"))
            .map(String::from)
            .unwrap_or_else(|| default_collation(ct.option("DEFAULT CHARSET").unwrap_or("utf8mb4")));
        let mut columns = Vec::new();
        for c in &ct.columns {
            let coll = c.collate.clone().unwrap_or_else(|| c.charset.as_deref().map(default_collation).unwrap_or_else(|| table_coll.clone()));
            let mut kind = Kind::from_type(&c.ty, TextMode::from_collation(&coll));
            // The characters it holds: those of its character set (P236).
            if let Kind::Text { cs, .. } = &mut kind {
                // (CHAR(n) BINARY's collation is "_bin": the table's set.)
                let of = |x: &str| x.split('_').next().unwrap_or("").to_string();
                let set = c.charset.clone().unwrap_or_else(|| Some(of(&coll)).filter(|x| !x.is_empty()).unwrap_or_else(|| of(&table_coll)));
                *cs = crate::value::Charset::of(&set);
            }
            columns.push(ColDef {
                name: c.name.clone(),
                kind,
                shown: crate::recast::Shown::of(&c.ty),
                stamp: c.ty.base == ast::Base::Timestamp,
                nullable: c.nullable(),
                default: c.default.clone(),
                generated: c.generated.clone(),
                on_update_now: c.on_update.is_some(),
                auto_increment: c.auto_increment,
            });
        }
        // A key on an expression (KEY ((LOWER(v)))): a hidden generated
        // column of it, after the table's own (M5.3, as MySQL's hidden
        // functional columns); queries that name the expression use it.
        // (In the order of their names: SHOW CREATE TABLE lists the keys in
        // another order, and must make the same table again.)
        let first = columns.len();
        for ix in &ct.indexes {
            for p in &ix.parts {
                let Some(e) = p.expr.as_ref().filter(|_| p.column.is_none()) else { continue };
                if ix.kind == IndexKind::Primary {
                    return Err("The primary key cannot be a functional index".into());
                }
                // (Two keys on one expression read one column.)
                if columns.iter().any(|c| c.name == expr_col(p)) {
                    continue;
                }
                if matches!(e, Expr::Col(..)) {
                    return Err("Functional index on a column is not supported. Consider using a regular index instead.".into());
                }
                let ixname = ix.name.as_deref().unwrap_or("functional_index");
                if crate::checks::has_variable(e) {
                    return Err(format!("Default value expression of column '{}' cannot refer user or system variables.", ixname));
                }
                if crate::query::has_subquery(e) || crate::checks::disallowed(e, false).is_some() {
                    return Err(format!("Expression of functional index '{}' contains a disallowed function.", ixname));
                }
                let kind = expr_kind(e, &columns, TextMode::from_collation(&table_coll)).ok_or_else(|| format!("a key on {} is not supported yet: CAST it to a type", crate::query::expr_text(e)))?;
                columns.push(ColDef { name: expr_col(p), kind, stamp: false, shown: crate::recast::Shown::default(), nullable: true, default: None, generated: Some((e.clone(), false)), on_update_now: false, auto_increment: false });
            }
        }
        columns[first..].sort_by(|a, b| a.name.cmp(&b.name));
        let col = |n: &str| columns.iter().position(|c| c.name.eq_ignore_ascii_case(n)).ok_or(format!("Key column '{}' doesn't exist in table", n));
        let parts = |ix: &ast::Index| -> Result<Vec<Part>, String> {
            ix.parts
                .iter()
                .map(|p| match &p.column {
                    Some(n) => Ok(Part { col: col(n)?, prefix: p.prefix, desc: p.desc }),
                    None => Ok(Part { col: col(&expr_col(p))?, prefix: None, desc: p.desc }),
                })
                .collect()
        };
        let mut pk = None;
        let mut indexes = Vec::new();
        for ix in &ct.indexes {
            match ix.kind {
                IndexKind::Primary => pk = Some(parts(ix)?),
                IndexKind::Unique | IndexKind::Plain | IndexKind::Fulltext => {
                    let fulltext = ix.kind == IndexKind::Fulltext;
                    let parts = parts(ix)?;
                    if fulltext {
                        if let Some(p) = parts.iter().enumerate().find(|(i, p)| parts[..*i].iter().any(|x| x.col == p.col)) {
                            return Err(format!("Duplicate column name '{}'", columns[p.1.col].name));
                        }
                        if parts.len() > 16 {
                            return Err("Too many key parts specified; max 16 parts allowed".into());
                        }
                        let ok = !parts.is_empty() && parts.iter().all(|p| p.prefix.is_none() && !p.desc
                            && ct.columns.get(p.col).is_some_and(|c| matches!(c.ty.base, ast::Base::Text | ast::Base::Varchar) && c.generated.is_none()
                                && c.collate.clone().or_else(|| c.charset.as_deref().map(default_collation)).as_ref()
                                    .unwrap_or(&table_coll).eq_ignore_ascii_case("utf8mb4_0900_ai_ci")));
                        if !ok || ix.using.is_some() || ix.invisible || ct.temporary {
                            return Err("This FULLTEXT definition is not supported yet. Use TEXT or VARCHAR columns with utf8mb4_0900_ai_ci".into());
                        }
                    }
                    let id = indexes.len() as u16 + 1;
                    // Unnamed: MySQL's name, the first column (then _2, _3...).
                    let name = ix.name.clone().unwrap_or_else(|| {
                        // (A key on an expression: functional_index, as MySQL.)
                        let base = ix.parts.first().map(|p| p.column.clone().unwrap_or_else(|| "functional_index".into())).unwrap_or_else(|| format!("index_{}", id));
                        let mut n = base.clone();
                        let mut k = 2;
                        while indexes.iter().any(|d: &IdxDef| d.name.eq_ignore_ascii_case(&n)) || ct.indexes.iter().any(|o| o.name.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(&n))) {
                            n = format!("{}_{}", base, k);
                            k += 1;
                        }
                        n
                    });
                    indexes.push(IdxDef { id, name, fulltext, unique: ix.kind == IndexKind::Unique, parts, invisible: ix.invisible, comment: ix.comment.clone(), twice: false });
                }
                IndexKind::Spatial => return Err("SPATIAL indexes are not supported".into()),
            }
        }
        let ids_listed = indexes.len() + 1;
        for (i, c) in ct.columns.iter().enumerate() {
            if c.inline_primary {
                if pk.is_some() {
                    return Err("Multiple primary key defined".into());
                }
                pk = Some(vec![Part { col: i, prefix: None, desc: false }]);
            }
            if c.inline_unique {
                let id = indexes.len() as u16 + 1;
                indexes.push(IdxDef { id, name: c.name.clone(), fulltext: false, unique: true, parts: vec![Part { col: i, prefix: None, desc: false }], invisible: false, comment: None, twice: false });
            }
        }
        // A table without a primary key: its rows are keyed by a hidden
        // last column (as InnoDB's row id), given at INSERT (hidden_row_id)
        // and never shown (M5.3).
        let mut columns = columns;
        let pk = match pk {
            Some(pk) => pk,
            None => {
                columns.push(ColDef { name: HIDDEN_ROW.into(), kind: Kind::Bytes { max: Some(64), fixed: false }, stamp: false, shown: crate::recast::Shown::default(), nullable: false, default: None, generated: None, on_update_now: false, auto_increment: false });
                vec![Part { col: columns.len() - 1, prefix: None, desc: false }]
            }
        };
        if pk.iter().any(|p| p.prefix.is_some()) {
            return Err("primary keys on a column prefix are not supported".into());
        }
        for p in &pk {
            columns[p.col].nullable = false; // primary key columns are NOT NULL
        }
        // In MySQL's order, which decides the row that ON DUPLICATE KEY UPDATE
        // meets first: unique ones that cannot be NULL, other unique ones,
        // those on a prefix, the rest. (Their numbers stay those of the list.)
        let written = |id: u16| {
            let n = usize::from(id) - 1;
            let at = |f: &dyn Fn(&ast::Elem) -> bool| ct.elements.iter().position(|(e, _)| f(e));
            match ct.indexes.iter().enumerate().filter(|(_, ix)| ix.kind != IndexKind::Primary).nth(n) {
                Some((i, _)) => at(&|e| *e == ast::Elem::Index(i)),
                None => ct.columns.iter().filter(|c| c.inline_unique).nth(n + 1 - ids_listed).and_then(|c| at(&|e| matches!(e, ast::Elem::Column(x) if *x == c.name))),
            }
        };
        indexes.sort_by_cached_key(|ix| {
            let any = |f: &dyn Fn(&Part) -> bool| ix.unique && ix.parts.iter().any(f);
            (!ix.unique, any(&|p| columns[p.col].nullable), any(&|p| p.prefix.is_some()), written(ix.id), ix.id)
        });
        // (Up to here the number is the place in the list.)
        let numbers = crate::alter::numbers_of(ct)?;
        for ix in &mut indexes {
            ix.id = numbers[usize::from(ix.id) - 1];
        }
        let mut t = TableDef {
            id,
            name: full_name.to_string(),
            columns,
            pk,
            indexes,
            // Stored CREATE text always qualifies the target. Keep the old
            // in-memory short form for a simple parent in the same database;
            // a quoted dotted table must retain the boundary to its database.
            foreign_keys: ct.foreign_keys.iter().cloned().map(|mut fk| {
                let db = full_name.split_once('.').map_or("", |(db, _)| db);
                if let Some(table) = fk.ref_table.strip_prefix(&format!("{}.", db)).filter(|table| !table.contains('.')) {
                    fk.ref_table = table.to_string();
                }
                fk
            }).collect(),
            checks: Vec::new(),
            comment: ct.option("COMMENT").map(String::from),
            auto_increment_start: ct.option("AUTO_INCREMENT").and_then(|v| v.parse().ok()),
            temporary: false,
            trusted: false,
            numbered: false,
        };
        t.checks = crate::checks::defs(ct, &t);
        Ok(t)
    }

    /// A column a statement names: never a hidden one (P228; their names
    /// start with a NUL, which the lexer refuses anyway).
    pub fn column(&self, name: &str) -> Option<usize> {
        // (LATERAL's key is of a table made for the query, and is looked up.)
        if name == HIDDEN_ROW || name.starts_with(HIDDEN_EXPR) {
            return None;
        }
        if name == WHICH {
            return self.columns.iter().position(|c| c.name == HIDDEN_ROW || c.name == NUMBER);
        }
        // (Their last letters first: a wide table's names are often as long as
        // each other and begin alike, and each is looked up in a statement.)
        let end = |n: &str| n.as_bytes().last().map(|b| b | 0x20);
        let last = end(name);
        self.columns.iter().position(|c| c.name.len() == name.len() && end(&c.name) == last && c.name.eq_ignore_ascii_case(name))
    }
    /// Has the table no primary key of its own (its last column is the
    /// hidden row id)?
    /// The expression a hidden column of a key on an expression holds, as
    /// SHOW INDEX and information_schema.STATISTICS give it.
    pub fn key_expr(&self, col: usize) -> Option<String> {
        let c = self.columns.get(col)?;
        if !c.name.starts_with(HIDDEN_EXPR) {
            return None;
        }
        c.name.split_once('\u{1}').map(|(_, s)| s.to_string())
    }
    pub fn hidden_key(&self) -> bool {
        self.columns.last().is_some_and(|c| c.name == HIDDEN_ROW)
    }
    /// The columns a user sees: all but the hidden ones (a key's
    /// expression, the row id), which come after them.
    pub fn shown(&self) -> &[ColDef] {
        &self.columns[..self.columns.iter().position(|c| c.name.starts_with('\u{0}')).unwrap_or(self.columns.len())]
    }
    pub fn auto_inc_column(&self) -> Option<usize> {
        self.columns.iter().position(|c| c.auto_increment)
    }
}

/// Everything a reader of the engine needs: point gets and ordered range scans.
/// Shows a function one thread's share of the rows, each with its place in
/// the whole; the function gives false to stop all threads.
pub type ParRows<'a> = dyn FnMut(&mut dyn FnMut(u64, &[u8], &[u8]) -> bool) + 'a;
/// What each thread of a parallel read does.
pub type ParWork<'a> = dyn Fn(&mut ParRows) + Sync + 'a;

/// What a page of a long read holds at most, and the row that reaches it:
/// 730 rows of up to 4 MiB in one page took all memory (P187).
pub const PAGE_BYTES: usize = 1 << 20;

pub trait Reader {
    /// May a SELECT read a secondary entry without reading its row? Only
    /// ordinary snapshots opt in. In particular readers that watch or lock
    /// primary keys and readers that supply a different row must see the get.
    fn index_only(&self, _table: u32) -> bool {
        false
    }
    /// A reader for the rows of `table` (not for its indexes, nor any other
    /// key) that may give them without long values, if those are none of the
    /// columns `need` (value::shorten). None: the rows are read as ever. Who
    /// does not know of it, or needs whole rows, has nothing to do.
    fn narrow<'a>(&'a self, _table: u32, _need: &[bool]) -> Option<Box<dyn Reader + 'a>> {
        None
    }
    /// Every row read is kept for a transaction's COMMIT: read no more than
    /// is needed.
    fn recorded(&self) -> bool {
        false
    }
    fn get(&self, key: &[u8]) -> Option<Vec<u8>>;
    /// Surely no key in [start, end), or of `start` alone without an end,
    /// was written after version `since`? False: not known without a read.
    fn unwritten(&self, _start: &[u8], _end: Option<&[u8]>, _since: u64) -> bool {
        false
    }
    /// `get` of each of `keys` at once, when the range they span holds at
    /// most `most` rows (one descent for a run of near keys); recorded as
    /// a `get` of each would be, no range. None: ask them one by one.
    fn get_many(&self, _keys: &[&[u8]], _most: usize) -> Option<Vec<Option<Vec<u8>>>> {
        None
    }
    /// `get` of many keys in rising order, for a reader that records nothing
    /// and holds no writes of its own (else None). A None inside: not read,
    /// the values before it hold too much; ask for that one by `get`.
    fn get_sorted(&self, _keys: &[&[u8]]) -> Option<Vec<Option<Option<Vec<u8>>>>> {
        None
    }
    /// Keys in [start, end), at most `limit`.
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)>;
    /// The last `limit` keys in [start, end), last first. Readers over a
    /// store walk backwards; others read the range and keep its end.
    fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut keep = std::collections::VecDeque::new();
        let mut from = start.to_vec();
        loop {
            let page = self.scan(&from, end, 4096);
            let more = page.len() == 4096;
            for kv in page {
                keep.push_back(kv);
                if keep.len() > limit {
                    keep.pop_front();
                }
            }
            match keep.back() {
                Some((k, _)) if more => {
                    from = k.clone();
                    from.push(0);
                }
                _ => return keep.into_iter().rev().collect(),
            }
        }
    }
    /// `scan`, or `scan_rev` if `back`, for reading on page by page: ends at
    /// PAGE_BYTES too; and may there be more? Readers that cannot stop at a
    /// size read few rows at a time backwards.
    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        let limit = if back { limit.min(16) } else { limit };
        let page = if back { self.scan_rev(start, end, limit) } else { self.scan(start, end, limit) };
        let more = page.len() == limit;
        (page, more)
    }
    /// Show `f` every key and value in [start, end), in order, until it
    /// returns false. Readers over a store lend the rows where they lie.
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        visit_by_scan(self, start, end, f)
    }
    /// `visit` that also stops at `until`. Some: it stopped for that, and
    /// everything before this key is done. Readers over a store stop among
    /// deleted rows too, others go to the end.
    fn visit_until(&self, start: &[u8], end: &[u8], _until: std::time::Instant, f: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> Option<Vec<u8>> {
        self.visit(start, end, f);
        None
    }
    /// `visit` of the rows whose value passes `keep`; a store may test a long
    /// range on several threads.
    fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        self.visit(start, end, &mut |k, v| !keep(v) || f(k, v))
    }
    /// The row just read is not one the statement wants (SKIP LOCKED leaves
    /// it to others).
    fn refused(&self, _key: &[u8]) {}
    /// Every row read is the statement's from then on, unless `refused`: do
    /// not read ahead.
    fn takes(&self) -> bool {
        false
    }
    /// Read a long range on several threads (nadb-store `View::parallel`);
    /// false, having done nothing, if this reader or range is not for that.
    fn parallel(&self, _start: &[u8], _end: &[u8], _work: &ParWork) -> bool {
        false
    }
    /// About how many bytes the entries in [start, end) take where they lie,
    /// without reading them:
    /// coarse, to be compared with another such number. None: not known, or
    /// this reader records what is read (then few rows matter most).
    fn about(&self, _start: &[u8], _end: &[u8]) -> Option<u64> {
        None
    }
    /// `about`, also of a reader that records: what the store below holds,
    /// without what the transaction has written itself.
    fn rough(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        self.about(start, end)
    }
    /// `rough` of what surely lies within: without the blocks that only begin
    /// or end there. Where keys are few, that is another number.
    fn inside(&self, _start: &[u8], _end: &[u8]) -> Option<u64> {
        None
    }
    /// How many keys are in [start, end). Readers over a store walk the
    /// keys; others page through `scan` (so overlays see their own writes
    /// and record what they read).
    fn count(&self, start: &[u8], end: &[u8]) -> usize {
        count_by_scan(self, start, end)
    }
    /// `count` for a figure about the rows, as a score needs: it sees the same
    /// rows, but a transaction does not note them as read.
    fn tally(&self, start: &[u8], end: &[u8]) -> usize {
        self.count(start, end)
    }
}

/// Where the rows of one table are read, by one who wants some columns.
pub(crate) enum RowsBy<'a> {
    All(&'a dyn Reader),
    Short(Box<dyn Reader + 'a>),
}

impl<'a> RowsBy<'a> {
    pub fn new(t: &TableDef, need: Option<&[bool]>, all: &'a dyn Reader) -> RowsBy<'a> {
        need.and_then(|n| all.narrow(t.id, n)).map_or(RowsBy::All(all), RowsBy::Short)
    }
    pub fn rd(&self) -> &dyn Reader {
        match self {
            RowsBy::All(r) => *r,
            RowsBy::Short(r) => &**r,
        }
    }
}

/// `Reader::visit` by pages of `scan`.
pub fn visit_by_scan<R: Reader + ?Sized>(r: &R, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
    let mut from = start.to_vec();
    loop {
        let (page, more) = r.scan_page(&from, end, 1000, false);
        if !page.iter().all(|(k, v)| f(k, v)) || !more {
            return;
        }
        let Some((k, _)) = page.last() else { return };
        from.clone_from(k);
        from.push(0);
    }
}

/// `Reader::count` by pages of `scan`.
pub fn count_by_scan<R: Reader + ?Sized>(r: &R, start: &[u8], end: &[u8]) -> usize {
    let mut from = start.to_vec();
    let mut n = 0;
    loop {
        let (page, more) = r.scan_page(&from, end, 4096, false);
        n += page.len();
        match page.last() {
            Some((k, _)) if more => {
                from = k.clone();
                from.push(0);
            }
            _ => return n,
        }
    }
}

/// Key range a whole-table count walks: every row has exactly one entry in
/// every ordinary index (doc 08 §3), so the narrowest such index gives the exact count
/// with the fewest bytes read, as MySQL counts by its smallest index. The
/// rows when there is none.
pub fn count_range(t: &TableDef, allows: impl Fn(Option<usize>) -> bool, force: bool) -> (Vec<u8>, Vec<u8>) {
    let width = |k: &Kind| -> u64 {
        match k {
            Kind::Int { bits, .. } => *bits as u64 / 8 + 1,
            Kind::Bit { .. } | Kind::Year => 9,
            Kind::Dec { .. } | Kind::Float { .. } => 17,
            Kind::Date | Kind::Time { .. } | Kind::DateTime { .. } => 27,
            Kind::Text { max_chars: Some(n), .. } => (*n as u64).min(255) + 2,
            _ => 300,
        }
    };
    let pk: u64 = t.pk.iter().map(|p| width(&t.columns[p.col].kind)).sum();
    // A row carries every column; an index entry its parts plus the primary key.
    let row: u64 = pk + t.columns.iter().map(|c| width(&c.kind)).sum::<u64>();
    let best = t
        .indexes
        .iter().enumerate()
        .filter(|(i, ix)| !ix.fulltext && allows(Some(*i)))
        .map(|(_, ix)| (ix.parts.iter().map(|p| width(&t.columns[p.col].kind)).sum::<u64>() + pk, ix.id))
        .filter(|(w, _)| force || !allows(None) || *w < row)
        .min();
    let ix = best.map_or(0, |(_, id)| id);
    let from = prefix(t.id, ix);
    let end = prefix_end(&from);
    (from, end)
}

/// The character set is determined by the collation. The flag is a
/// default for new tables, never a claim about existing data.
#[derive(Clone, Debug)]
pub struct Database {
    pub collation: String,
    pub encrypted: bool,
}

impl Default for Database {
    fn default() -> Self {
        Self { collation: default_collation("utf8mb4"), encrypted: false }
    }
}

impl Database {
    pub fn charset(&self) -> &str {
        self.collation.split('_').next().unwrap()
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        if !self.encrypted && self.collation == "utf8mb4_0900_ai_ci" {
            return vec![1];
        }
        let mut bytes = vec![1, u8::from(self.encrypted)];
        bytes.extend_from_slice(self.collation.as_bytes());
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        // The original empty-name marker carries the server defaults.
        if bytes == [1] {
            return Some(Self::default());
        }
        let [1, flag @ 0..=1, text @ ..] = bytes else { return None };
        let collation = std::str::from_utf8(text).ok()?;
        if !crate::value::known_collation(collation) {
            return None;
        }
        Some(Self { collation: collation.to_string(), encrypted: *flag == 1 })
    }
}

#[derive(Default, Clone)]
pub struct Catalog {
    /// None means inferred from an object in a store without a database record.
    pub databases: Arc<BTreeMap<String, Option<Database>>>,
    pub tables: Arc<BTreeMap<String, Arc<TableDef>>>,
    /// The CREATE TABLE each table was made with (SHOW CREATE TABLE).
    pub create_sql: Arc<BTreeMap<String, String>>,
    pub views: Arc<BTreeMap<String, Arc<crate::views::View>>>,
    pub triggers: Arc<crate::triggers::Triggers>,
    pub procedures: Arc<crate::procs::Procedures>,
    pub events: Arc<crate::events::Events>,
    /// The stored functions.
    pub functions: Arc<crate::procs::Procedures>,
    /// The connection's temporary tables (temporary::catalog): they hide
    /// those of their names; SHOW TABLES and information_schema read
    /// `tables` only, as MySQL.
    pub temporary: BTreeMap<String, Arc<TableDef>>,
    /// The backup whose restore is not finished (load.rs): then nothing
    /// else of the catalog is read, and every statement is refused.
    pub unfinished: Option<String>,
    /// Accounts, roles and grants (acl.rs).
    pub acl: Arc<crate::acl::Acl>,
    /// Of a statement whose account is under row policies (policy.rs).
    pub rows: Option<Arc<crate::policy::Rows>>,
    /// Which tables hold what expressions give now (rules::judge); None: not
    /// asked since the marks or the term changed.
    pub judged: Option<crate::rules::Judged>,
}

impl Catalog {
    pub fn load(rd: &dyn Reader) -> Result<Catalog, String> {
        let start = {
            let mut k = prefix(0, 0);
            k.push(b'T');
            k
        };
        let end = prefix_end(&start);
        let mut cat = Catalog::default();
        if let Some(id) = rd.get(&crate::load::mark_key()) {
            cat.unfinished = Some(String::from_utf8_lossy(&id).into_owned());
            return Ok(cat);
        }
        let mut from = start.clone();
        loop {
            let page = rd.scan(&from, &end, 1000);
            for (k, v) in &page {
                let name = String::from_utf8_lossy(&k[start.len()..]).into_owned();
                if v.len() < 4 {
                    return Err(format!("catalog entry for {} is corrupt", name));
                }
                let id = u32::from_be_bytes(v[..4].try_into().unwrap());
                let raw = String::from_utf8_lossy(&v[4..]);
                let (raw, numbered) = crate::alter::unworded(&raw);
                let db = name.split_once('.').map_or("", |(db, _)| db);
                let sql = crate::ddl::qualify_refs(&crate::lexer::unguarded(raw), db, true).map_err(|e| format!("catalog entry for {}: {}", name, e))?;
                let parsed = crate::parse_script(&sql).map_err(|e| format!("catalog entry for {}: {}", name, e))?;
                let Some(Stmt::CreateTable(ct)) = parsed.into_iter().next().map(|p| p.stmt) else {
                    return Err(format!("catalog entry for {} is not a CREATE TABLE", name));
                };
                let def = TableDef { numbered, ..TableDef::new(&ct, id, &name)? };
                let sql = crate::fulltext::unversioned(&def, &sql)?;
                Arc::make_mut(&mut cat.tables).insert(name.clone(), Arc::new(def));
                Arc::make_mut(&mut cat.create_sql).insert(name.clone(), sql.trim().to_string());
            }
            match page.last() {
                Some((k, _)) if page.len() == 1000 => {
                    from = k.clone();
                    from.push(0);
                }
                _ => break,
            }
        }
        cat.views = Arc::new(crate::views::load(rd)?);
        cat.triggers = Arc::new(crate::triggers::load(rd)?);
        let (procedures, functions) = crate::procs::load(rd)?;
        cat.events = Arc::new(crate::events::load(rd)?);
        (cat.procedures, cat.functions) = (Arc::new(procedures), Arc::new(functions));
        let dbs = Arc::make_mut(&mut cat.databases);
        let start = database_key("");
        let mut corrupt = None;
        rd.visit(&start, &prefix_end(&start), &mut |key, value| {
            let name = String::from_utf8_lossy(&key[start.len()..]).into_owned();
            let Some(db) = Database::decode(value) else {
                corrupt = Some(format!("invalid database defaults for {}", name));
                return false;
            };
            dbs.insert(name, Some(db));
            true
        });
        if let Some(e) = corrupt {
            return Err(e);
        }
        for name in cat.tables.keys().chain(cat.views.keys()).chain(cat.procedures.values().chain(cat.functions.values()).map(|p| &p.name)).chain(cat.events.values().map(|e| &e.name)) {
            if let Some((db, _)) = name.split_once('.') {
                dbs.entry(db.to_string()).or_default();
            }
        }
        cat.acl = Arc::new(crate::acl::Acl::load(rd, &cat)?);
        if let Some(names) = &cat.acl.legacy_names {
            Arc::make_mut(&mut cat.databases).extend(names.iter().map(|n| (n.clone(), None)));
        }
        Ok(cat)
    }

    pub fn database_exists(&self, name: &str) -> bool {
        if crate::ddl::system_db(name) || self.databases.contains_key(name) {
            return true;
        }
        // A legacy dotted name can still address the same flat keys.
        if !name.contains('.') {
            return false;
        }
        let p = format!("{}.", name);
        self.tables.range(p.clone()..).next().is_some_and(|(n, _)| n.starts_with(&p)) || self.views.range(p.clone()..).next().is_some_and(|(n, _)| n.starts_with(&p))
    }

    /// What is said of a table that is not there: where its database is not
    /// either, that (1049), else 1146. Not while a node keeps no names of
    /// databases (ddl::databases_kept), nor of the accounts' own, which comes
    /// with the first account.
    pub fn missing(&self, full: &str) -> String {
        let full = full.strip_prefix(crate::temporary::HIDDEN).unwrap_or(full);
        match full.split_once('.') {
            Some((db, _)) if !db.is_empty() && db != crate::acl::SYSTEM_DB && crate::ddl::databases_kept() && !self.database_exists(db) => format!("Unknown database '{}'", db),
            _ => format!("table {} does not exist", full),
        }
    }

    pub(crate) fn visible_databases(&self, access: Option<&crate::acl::Access>) -> Vec<String> {
        let mut names: Vec<_> = self.databases.keys().map(String::as_str).chain(crate::ddl::SYSTEM_DBS.iter().copied())
            .filter(|d| *d != crate::acl::SYSTEM_DB && (*d == "performance_schema" || access.is_none_or(|a| a.sees_db(d)))).map(String::from).collect();
        names.sort();
        names.dedup();
        names
    }

    pub fn database(&self, name: &str) -> Database {
        if crate::infoschema::is_info_schema(name) {
            return Database { collation: default_collation("utf8mb3"), encrypted: false };
        }
        self.databases.get(name).cloned().flatten().unwrap_or_default()
    }

    /// Materialize an inferred database in the same batch that removes
    /// (or renames) a possibly last object. Never overwrite explicit defaults.
    pub(crate) fn track_databases(&self, batch: &mut crate::exec::Batch, stmt: &Stmt, s: &crate::exec::Session) {
        if matches!(stmt, Stmt::DropDatabase { .. } | Stmt::Load(_)) || !crate::ddl::kept_for(s) {
            return;
        }
        for prefix in [catalog_table_key(""), crate::views::view_key("")] {
            let mut names = Vec::new();
            for (k, change) in batch.changes.range(prefix.clone()..prefix_end(&prefix)) {
                if change.is_none() {
                    let name = String::from_utf8_lossy(&k[prefix.len()..]);
                    if let Some((db, _)) = name.split_once('.') {
                        if !crate::ddl::system_db(db) && matches!(self.databases.get(db), Some(None)) {
                            names.push(database_key(db));
                        }
                    }
                }
            }
            for key in names {
                batch.put(key, Database::default().encode());
            }
        }
    }

    pub fn get(&self, name: &str) -> Option<&Arc<TableDef>> {
        match name.strip_prefix(crate::temporary::HIDDEN) {
            Some(n) if !self.temporary.is_empty() => self.tables.get(n),
            _ => self.temporary.get(name).or_else(|| self.tables.get(name)),
        }
    }

    /// Every table, temporary ones too.
    pub fn all(&self) -> impl Iterator<Item = &Arc<TableDef>> {
        self.temporary.values().chain(self.tables.values())
    }
}
