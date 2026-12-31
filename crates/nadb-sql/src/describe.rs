//! How a table describes itself: SHOW COLUMNS, SHOW CREATE TABLE and
//! information_schema say what was declared, in MySQL 8.0's words
//! (`char(36)`, `timestamp`, `tinyint(1)`, character set, collation,
//! comment). What nadb stores is coarser (`Kind`), so this reads the
//! table's kept CREATE TABLE.

use crate::ast::*;
use crate::catalog::*;
use crate::eval::lit_value;
use crate::value::{type_name, Kind, Value};

/// One column as declared.
pub struct Shown {
    /// `varchar(20)`, `bigint unsigned`.
    pub full: String,
    /// `varchar`, `bigint`.
    pub short: String,
    pub charset: Option<String>,
    pub collation: Option<String>,
    pub comment: String,
    /// The default as SHOW COLUMNS has it; None: NULL or none at all.
    pub default: Option<String>,
    pub extra: String,
    /// CHARACTER_MAXIMUM_LENGTH and CHARACTER_OCTET_LENGTH.
    pub chars: Option<(u64, u64)>,
    pub precision: Option<u64>,
}

/// A name of MySQL 8.0 for a character set or collation (utf8 is utf8mb3).
fn new_name(n: &str) -> String {
    let n = n.to_ascii_lowercase();
    match n.strip_prefix("utf8") {
        Some(r) if r.is_empty() || r.starts_with('_') => format!("utf8mb3{}", r),
        _ => n,
    }
}

fn charset_of(collation: &str) -> String {
    collation.split('_').next().unwrap_or(collation).to_string()
}

fn table_collation(ct: &CreateTable) -> String {
    let opt = |k: &str| ct.option(k).or(ct.option(&format!("DEFAULT {}", k)));
    new_name(&opt("COLLATE").map(String::from).unwrap_or_else(|| default_collation(opt("CHARSET").unwrap_or("utf8mb4"))))
}

fn column_collation(c: &Column, table: &str) -> String {
    if c.collate.as_deref() == Some("_bin") {
        return format!("{}_bin", charset_of(table));
    }
    new_name(&c.collate.clone().or_else(|| c.charset.as_deref().map(default_collation)).unwrap_or_else(|| table.into()))
}

fn declared(ty: &Type, kind: &Kind) -> String {
    let n = |i: usize, or: u32| ty.args.get(i).copied().unwrap_or(or);
    let mut s = match ty.base {
        Base::Char | Base::Binary | Base::Bit => format!("{}({})", ty.name, n(0, 1)),
        Base::Varchar | Base::Varbinary => format!("{}({})", ty.name, n(0, 0)),
        Base::Decimal => format!("decimal({},{})", if n(0, 10) == 0 { 10 } else { n(0, 10) }, n(1, 0)),
        Base::Float | Base::Double if ty.args.len() == 2 => format!("{}({},{})", ty.name, n(0, 0), n(1, 0)),
        Base::Datetime | Base::Timestamp | Base::Time if n(0, 0) > 0 => format!("{}({})", ty.name, n(0, 0)),
        // The width of a whole number is gone in 8.0, but for these two.
        Base::TinyInt if ty.args == [1] && !ty.unsigned => "tinyint(1)".into(),
        Base::TinyInt | Base::SmallInt | Base::MediumInt | Base::Int | Base::BigInt if ty.zerofill && !ty.args.is_empty() => format!("{}({})", ty.name, n(0, 0)),
        Base::Enum | Base::Set => return type_name(kind),
        // (FLOAT(30) is a DOUBLE.)
        Base::Float if n(0, 0) > 24 => "double".into(),
        _ => ty.name.clone(),
    };
    if ty.unsigned || ty.zerofill {
        s.push_str(" unsigned");
    }
    if ty.zerofill {
        s.push_str(" zerofill");
    }
    s
}

fn default_text(d: &Default, kind: &Kind) -> Option<String> {
    Some(match d {
        Default::None | Default::Value(Lit::Null) => return None,
        Default::Value(l) => {
            let v = lit_value(l);
            // As the column holds it: 0 in a DECIMAL(8,2) is 0.00.
            match (v.clone().into_column(kind).unwrap_or(v), kind) {
                (Value::UInt(n), Kind::Bit { .. }) => format!("b'{:b}'", n),
                (Value::Bytes(b), Kind::Bytes { .. }) if !b.is_empty() => hex(&b),
                (v, _) => v.to_text().unwrap_or_default(),
            }
        }
        Default::Keyword(k, p) => now_text(k, *p),
        // (uuid(), as MySQL has it.)
        Default::Expr(e @ Expr::Func(_, a)) if a.is_empty() => crate::query::expr_text(e).to_lowercase(),
        Default::Expr(e) => crate::exprtext::generation(e),
    })
}

/// An ENUM (its default is its first member where it may not be NULL)?
pub(crate) fn is_enum(k: &Kind) -> bool {
    matches!(k, Kind::Text { members: Some(m), .. } if !m.set)
}

fn hex(b: &[u8]) -> String {
    b.iter().fold("0x".to_string(), |s, x| s + &format!("{:02X}", x))
}

fn now_text(k: &str, p: Option<u32>) -> String {
    let k = if ["NOW", "LOCALTIME", "LOCALTIMESTAMP"].iter().any(|x| k.eq_ignore_ascii_case(x)) { "CURRENT_TIMESTAMP" } else { k };
    match p {
        Some(p) if p > 0 => format!("{}({})", k.to_ascii_uppercase(), p),
        _ => k.to_ascii_uppercase(),
    }
}

/// The CREATE TABLE kept for `t` (None: a view, information_schema).
fn declaration(cat: &Catalog, t: &TableDef) -> Option<CreateTable> {
    match crate::parse_script(cat.create_sql.get(&t.name)?).ok()?.into_iter().next()?.stmt {
        Stmt::CreateTable(ct) if ct.columns.len() == t.shown().len() => Some(ct),
        _ => None,
    }
}

/// The columns of `t` as declared, and the table's collation.
pub fn columns(cat: &Catalog, t: &TableDef) -> (Vec<Shown>, String) {
    let ct = declaration(cat, t);
    let table = ct.as_ref().map(table_collation).unwrap_or_else(|| default_collation("utf8mb4"));
    let list = t.shown().iter().enumerate().map(|(i, c)| shown(c, ct.as_ref().map(|ct| &ct.columns[i]), &table)).collect();
    (list, table)
}

/// The columns of a table as `ct` declares them.
pub(crate) fn declared_columns(ct: &CreateTable, t: &TableDef) -> Vec<Shown> {
    let table = table_collation(ct);
    t.shown().iter().zip(&ct.columns).map(|(c, d)| shown(c, Some(d), &table)).collect()
}

fn shown(def: &ColDef, c: Option<&Column>, table: &str) -> Shown {
    let full = c.map(|c| declared(&c.ty, &def.kind)).unwrap_or_else(|| type_name(&def.kind));
    let short = full.split(['(', ' ']).next().unwrap_or("").to_string();
    let collation = matches!(def.kind, Kind::Text { .. }).then(|| match (c, &def.kind) {
        (Some(c), _) => column_collation(c, table),
        (None, Kind::Text { mode, .. }) => mode.collation().into(),
        _ => "utf8mb4_bin".into(),
    });
    let charset = collation.as_deref().map(charset_of);
    let wide = match charset.as_deref() {
        Some("utf8mb4") => 4,
        Some("utf8mb3") => 3,
        Some("utf16" | "utf32") => 4,
        Some("ucs2") => 2,
        _ => 1,
    };
    let arg = |or: u64| c.and_then(|c| c.ty.args.first()).map(|n| *n as u64).unwrap_or(or);
    let chars = match &def.kind {
        Kind::Text { members: Some(m), .. } => {
            let l = m.iter().map(|x| x.chars().count() as u64);
            let n = if m.set { l.clone().sum::<u64>() + (m.len() as u64).saturating_sub(1) } else { l.max().unwrap_or(0) };
            Some((n, n * wide))
        }
        Kind::Text { max_chars: Some(n), .. } => Some((*n as u64, *n as u64 * wide)),
        Kind::Text { max_bytes, .. } => Some(max_bytes.unwrap_or(4_294_967_295)).map(|n| (n, n)),
        Kind::Bytes { max, .. } => Some(if short == "binary" { arg(1) } else { max.unwrap_or(4_294_967_295) }).map(|n| (n, n)),
        _ => None,
    };
    let precision = match &def.kind {
        Kind::Int { bits, unsigned } => Some(match bits { 8 => 3, 16 => 5, 24 => 7, 32 => 10, _ => if *unsigned { 20 } else { 19 } }),
        Kind::Dec { precision, .. } => Some(*precision as u64),
        Kind::Float { single, .. } => Some(if *single { 12 } else { 22 }),
        Kind::Bit { bits } => Some(*bits as u64),
        _ => None,
    };
    let default = def.default.as_ref().and_then(|d| default_text(d, &def.kind));
    let mut extra = Vec::new();
    if def.auto_increment {
        extra.push("auto_increment".to_string());
    }
    if let Some((_, stored)) = &def.generated {
        extra.push(if *stored { "STORED GENERATED" } else { "VIRTUAL GENERATED" }.into());
    }
    if matches!(def.default, Some(Default::Keyword(..) | Default::Expr(_))) {
        extra.push("DEFAULT_GENERATED".into());
    }
    if def.on_update_now {
        let at = c.and_then(|c| c.on_update.clone()).unwrap_or(("CURRENT_TIMESTAMP".into(), None));
        extra.push(format!("on update {}", now_text(&at.0, at.1)));
    }
    Shown { full, short, charset, collation, comment: c.and_then(|c| c.comment.clone()).unwrap_or_default(), default, extra: extra.join(" "), chars, precision }
}

/// What MySQL calls the primary key of a table that has none: its first
/// unique key of whole columns that hold no NULL.
pub fn stand_in(t: &TableDef) -> Option<&IdxDef> {
    t.indexes.iter().find(|ix| t.hidden_key() && ix.unique && ix.parts.iter().all(|p| p.prefix.is_none() && !t.columns[p.col].nullable && t.key_expr(p.col).is_none()))
}

/// COLUMN_KEY: PRI, UNI (alone in a unique index), MUL (first in another).
pub fn key(t: &TableDef, ci: usize) -> &'static str {
    let first = |ix: &&IdxDef| ix.parts.first().is_some_and(|p| p.col == ci);
    if t.pk.iter().any(|p| p.col == ci) || stand_in(t).is_some_and(|ix| ix.parts.iter().any(|p| p.col == ci)) {
        "PRI"
    } else if t.indexes.iter().filter(first).any(|ix| ix.unique && ix.parts.len() == 1) {
        "UNI"
    } else if t.indexes.iter().any(|ix| first(&ix)) {
        "MUL"
    } else {
        ""
    }
}

fn name(n: &str) -> String {
    format!("`{}`", n.replace('`', "``"))
}
fn quoted(s: &str) -> String {
    let mut o = String::from("'");
    for c in s.chars() {
        match c {
            '\'' => o.push_str("''"),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\0' => o.push_str("\\0"),
            c => o.push(c),
        }
    }
    o + "'"
}

/// SHOW CREATE TABLE as MySQL writes it; as it was written if that would not
/// make the same table again.
pub fn create_table(cat: &Catalog, t: &TableDef) -> String {
    let o = create_table_of(cat, t);
    match o.strip_prefix("CREATE TABLE ") {
        Some(rest) if cat.temporary.contains_key(&t.name) => format!("CREATE TEMPORARY TABLE {}", rest),
        _ => o,
    }
}

/// The next AUTO_INCREMENT value of a table that has such a column.
pub fn next_auto_increment(t: &TableDef, rd: &dyn crate::catalog::Reader) -> Option<u64> {
    t.auto_inc_column()?;
    let used = rd.get(&crate::catalog::catalog_autoinc_key(t.id)).and_then(|b| Some(u64::from_le_bytes(b.get(..8)?.try_into().ok()?)));
    Some(used.unwrap_or(0).saturating_add(1))
}

/// `create_table` with the AUTO_INCREMENT the table is at now: a dump that is
/// loaded goes on from there.
pub fn create_table_now(cat: &Catalog, t: &TableDef, rd: &dyn crate::catalog::Reader) -> String {
    let o = create_table(cat, t);
    const END: &str = "\n) ENGINE=InnoDB";
    let (Some(next), Some(i)) = (next_auto_increment(t, rd), o.rfind(END)) else { return o };
    let (head, tail) = o.split_at(i + END.len());
    let tail = tail.strip_prefix(" AUTO_INCREMENT=").map_or(tail, |x| x.trim_start_matches(|c: char| c.is_ascii_digit()));
    let now = if next > 1 { format!(" AUTO_INCREMENT={}", next) } else { String::new() };
    format!("{}{}{}", head, now, tail)
}

fn create_table_of(cat: &Catalog, t: &TableDef) -> String {
    let kept = cat.create_sql.get(&t.name).cloned().unwrap_or_default();
    let text = declaration(cat, t).and_then(|ct| written(t, &ct));
    let db = t.name.split_once('.').map_or("", |(db, _)| db);
    let same = |s: &String| crate::ddl::qualify_refs(s, db, false).ok()
        .and_then(|sql| crate::parse_script(&sql).ok())
        .and_then(|mut l| l.pop()).is_some_and(|p| match p.stmt {
            Stmt::CreateTable(ct) => TableDef::new(&ct, t.id, &t.name).is_ok_and(|d| plain(&d) == plain(t)),
            _ => false,
        });
    let sql = text.filter(same).unwrap_or(kept);
    crate::ddl::shown_refs(&sql, db).unwrap_or(sql)
}

/// The table without what is only another way to write the same.
fn plain(t: &TableDef) -> String {
    let mut t = TableDef { temporary: false, ..t.clone() };
    let db = t.name.split_once('.').map(|(d, _)| format!("{}.", d)).unwrap_or_default();
    for c in &mut t.columns {
        c.default = match c.default.take() {
            Some(Default::Value(Lit::Null)) if c.nullable => None,
            Some(d @ Default::Value(_)) => default_text(&d, &c.kind).map(|s| Default::Value(Lit::Str(s))),
            Some(Default::Keyword(k, p)) => Some(Default::Keyword(now_text(&k, p), None)),
            d => d,
        };
    }
    for f in &mut t.foreign_keys {
        if let Some(n) = f.ref_table.strip_prefix(&db) {
            f.ref_table = n.to_string();
        }
        for a in [&mut f.on_delete, &mut f.on_update] {
            *a = a.take().filter(|a| *a != FkAction::NoAction);
        }
    }
    // (Which place an index has in the list, and so its number, is no matter.)
    t.indexes.iter_mut().for_each(|i| i.id = 0);
    t.indexes.sort_by(|a, b| a.name.cmp(&b.name));
    t.comment = t.comment.take().filter(|c| !c.is_empty());
    t.auto_increment_start = None; // (told apart from the text)
    t.shape()
}

fn written(t: &TableDef, ct: &CreateTable) -> Option<String> {
    let table = table_collation(ct);
    let mut lines = Vec::new();
    // A generated column, a CHECK and an expression keep their own words.
    // (Every space of them: it may stand in a text. Review of 7531afc.)
    let own = |want: &Elem| ct.elements.iter().find(|(e, _)| e == want).map(|(_, s)| s.trim().to_string());
    for (def, c) in t.columns.iter().zip(&ct.columns) {
        let sh = shown(def, Some(c), &table);
        let mut l = format!("{} {}", name(&c.name), sh.full);
        if c.generated.is_some() {
            l = format!("{} {}", name(&c.name), own(&Elem::Column(c.name.clone()))?);
            lines.push(l);
            continue;
        }
        if let (Some(cs), Some(co)) = (&sh.charset, &sh.collation) {
            if *co != table || c.collate.is_some() || c.charset.is_some() {
                l.push_str(&format!(" CHARACTER SET {}", cs));
            }
            if *co != default_collation(cs) || c.collate.is_some() || c.charset.is_some() || cs == "utf8mb4" && *co != table {
                l.push_str(&format!(" COLLATE {}", co));
            }
        }
        if !def.nullable {
            l.push_str(" NOT NULL");
        } else if c.ty.base == Base::Timestamp {
            l.push_str(" NULL");
        }
        let blob = matches!(c.ty.base, Base::TinyText | Base::Text | Base::MediumText | Base::LongText | Base::TinyBlob | Base::Blob | Base::MediumBlob | Base::LongBlob);
        match &c.default {
            _ if def.auto_increment => l.push_str(" AUTO_INCREMENT"),
            Some(Default::None) => l.push_str(" /*!99999 NO DEFAULT */"),
            None | Some(Default::Value(Lit::Null)) => {
                if def.nullable && !blob {
                    l.push_str(" DEFAULT NULL");
                }
            }
            Some(Default::Keyword(k, p)) => l.push_str(&format!(" DEFAULT {}", now_text(k, *p))),
            Some(Default::Expr(_)) => l.push_str(&format!(" DEFAULT ({})", sh.default?)),
            Some(Default::Value(_)) if matches!(def.kind, Kind::Bit { .. }) => l.push_str(&format!(" DEFAULT {}", sh.default?)),
            Some(Default::Value(v)) if matches!(def.kind, Kind::Bytes { .. }) => match lit_value(v).into_column(&def.kind).ok()? {
                Value::Bytes(b) => l.push_str(&format!(" DEFAULT {}", std::str::from_utf8(&b).map(quoted).unwrap_or_else(|_| hex(&b)))),
                _ => return None,
            },
            Some(Default::Value(_)) => l.push_str(&format!(" DEFAULT {}", quoted(&sh.default?))),
        }
        if let Some((k, p)) = &c.on_update {
            l.push_str(&format!(" ON UPDATE {}", now_text(k, *p)));
        }
        if !sh.comment.is_empty() {
            l.push_str(&format!(" COMMENT {}", quoted(&sh.comment)));
        }
        lines.push(l);
    }
    let parts = |ps: &[Part]| ps.iter().map(|p| format!("{}{}{}", t.key_expr(p.col).map(|e| format!("({})", e)).unwrap_or_else(|| name(&t.columns[p.col].name)), p.prefix.map(|n| format!("({})", n)).unwrap_or_default(), if p.desc { " DESC" } else { "" })).collect::<Vec<_>>().join(",");
    // (A table without one has none to show: its rows' key is hidden.)
    if !t.hidden_key() {
        lines.push(format!("PRIMARY KEY ({})", parts(&t.pk)));
    }
    for unique in [true, false] {
        for ix in t.indexes.iter().filter(|i| i.unique == unique) {
            let decl = ct.indexes.iter().find(|d| d.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&ix.name)));
            let mut l = format!("{}KEY {} ({})", if unique { "UNIQUE " } else if ix.fulltext { "FULLTEXT " } else { "" }, name(&ix.name), parts(&ix.parts));
            if let Some(d) = decl {
                if let Some(u) = &d.using {
                    l.push_str(&format!(" USING {}", u));
                }
                if let Some(c) = d.comment.as_ref().filter(|c| !c.is_empty()) {
                    l.push_str(&format!(" COMMENT {}", quoted(c)));
                }
                if d.invisible {
                    l.push_str(" /*!80000 INVISIBLE */");
                }
            }
            lines.push(l);
        }
    }
    let (db, short) = t.name.split_once('.').unwrap_or(("", &t.name));
    let rule = |on: &str, a: &Option<FkAction>| match a {
        Some(FkAction::Cascade) => format!(" ON {} CASCADE", on),
        Some(FkAction::SetNull) => format!(" ON {} SET NULL", on),
        Some(FkAction::SetDefault) => format!(" ON {} SET DEFAULT", on),
        Some(FkAction::Restrict) => format!(" ON {} RESTRICT", on),
        Some(FkAction::NoAction) | None => String::new(),
    };
    let list = |c: &[String]| c.iter().map(|c| name(c)).collect::<Vec<_>>().join(", ");
    // (An unnamed one stays so: with a name it would be another table.)
    for fk in &ct.foreign_keys {
        let to = match fk.ref_table.split_once('.') {
            Some((d, n)) if d.eq_ignore_ascii_case(db) => name(n),
            Some((d, n)) => format!("{}.{}", name(d), name(n)),
            None => name(&fk.ref_table),
        };
        let named = fk.name.as_ref().map(|n| format!("CONSTRAINT {} ", name(n))).unwrap_or_default();
        lines.push(format!("{}FOREIGN KEY ({}) REFERENCES {} ({}){}{}", named, list(&fk.columns), to, list(&fk.ref_columns), rule("DELETE", &fk.on_delete), rule("UPDATE", &fk.on_update)));
    }
    // (One behind a column too; the condition as it was written.)
    for (n, c) in crate::checks::names(ct, short).iter().zip(&ct.checks) {
        lines.push(format!("CONSTRAINT {} CHECK ({}){}", name(n), c.src, if c.enforced { "" } else { " /*!80016 NOT ENFORCED */" }));
    }
    let cs = charset_of(&table);
    let mut o = format!("CREATE TABLE {} (\n  {}\n) ENGINE=InnoDB", name(short), lines.join(",\n  "));
    // (Only of a table with an AUTO_INCREMENT column, as MySQL.)
    if let Some(n) = t.auto_increment_start.filter(|n| *n > 1 && t.auto_inc_column().is_some()) {
        o.push_str(&format!(" AUTO_INCREMENT={}", n));
    }
    o.push_str(&format!(" DEFAULT CHARSET={}", cs));
    if table != default_collation(&cs) || cs == "utf8mb4" {
        o.push_str(&format!(" COLLATE={}", table));
    }
    if let Some(c) = t.comment.as_ref().filter(|c| !c.is_empty()) {
        o.push_str(&format!(" COMMENT={}", quoted(c)));
    }
    Some(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(sql: &str) -> (Vec<Shown>, String) {
        let Stmt::CreateTable(ct) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
        let t = TableDef::new(&ct, 7, "app.t").unwrap();
        let mut cat = Catalog::default();
        std::sync::Arc::make_mut(&mut cat.create_sql).insert("app.t".into(), sql.into());
        (columns(&cat, &t).0, create_table(&cat, &t))
    }

    /// Every line here is what MySQL 8.0.45 answers.
    #[test]
    fn a_table_is_shown_as_mysql_shows_it() {
        let (c, ddl) = show(
            "create table if not exists t (id integer unsigned auto_increment primary key, a CHAR(36) BINARY null comment 'it''s', b bool default true, c timestamp(3) null default now(3) on update now(3), \
             d numeric(8,2) not null default 0, e enum('x','yy') character set ascii, f text, g char(36) default (uuid()), h bigint(20) default null, unique (b, h), key k (a(4) desc) comment 'q') default charset=utf8 comment 'T'",
        );
        assert_eq!(
            ddl,
            "CREATE TABLE `t` (\n  `id` int unsigned NOT NULL AUTO_INCREMENT,\n  `a` char(36) CHARACTER SET utf8mb3 COLLATE utf8mb3_bin DEFAULT NULL COMMENT 'it''s',\n  `b` tinyint(1) DEFAULT '1',\n  \
             `c` timestamp(3) NULL DEFAULT CURRENT_TIMESTAMP(3) ON UPDATE CURRENT_TIMESTAMP(3),\n  `d` decimal(8,2) NOT NULL DEFAULT '0.00',\n  `e` enum('x','yy') CHARACTER SET ascii COLLATE ascii_general_ci DEFAULT NULL,\n  \
             `f` text,\n  `g` char(36) DEFAULT (uuid()),\n  `h` bigint DEFAULT NULL,\n  PRIMARY KEY (`id`),\n  UNIQUE KEY `b` (`b`,`h`),\n  KEY `k` (`a`(4) DESC) COMMENT 'q'\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb3 COMMENT='T'"
        );
        assert_eq!((c[4].short.as_str(), c[4].default.as_deref()), ("decimal", Some("0.00")));
        assert_eq!((c[5].chars, c[1].chars), (Some((2, 2)), Some((36, 108))));
        assert_eq!(c[2].extra, "");
        assert_eq!(c[3].extra, "DEFAULT_GENERATED on update CURRENT_TIMESTAMP(3)");
    }

    #[test]
    fn a_check_keeps_its_text() {
        let ddl = show("CREATE TABLE t (id INT PRIMARY KEY, x VARCHAR(20), CONSTRAINT c CHECK (x = 'a  b'))").1;
        assert!(ddl.contains("CONSTRAINT `c` CHECK (x = 'a  b')"), "{}", ddl);
        // Behind a column, without a name, not enforced.
        let ddl = show("CREATE TABLE t (id INT PRIMARY KEY, a INT CHECK ( a  > 0 ), CHECK (a<100) NOT ENFORCED, CONSTRAINT `B x` CHECK (id <> a))").1;
        assert!(ddl.starts_with("CREATE TABLE `t` (\n  `id` int NOT NULL,\n  `a` int DEFAULT NULL,\n"), "{}", ddl);
        for want in ["CONSTRAINT `t_chk_1` CHECK (a  > 0)", "CONSTRAINT `t_chk_2` CHECK (a<100) /*!80016 NOT ENFORCED */", "CONSTRAINT `B x` CHECK (id <> a)"] {
            assert!(ddl.contains(want), "{}", ddl);
        }
    }

    /// What cannot be written that way is shown as it was made.
    #[test]
    fn defaults_of_bits_and_bytes_are_written_as_mysql_does() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE bd (id INT PRIMARY KEY, a BIT(8) DEFAULT b'101', b BIT(1) NOT NULL DEFAULT 1, c BIT(8) DEFAULT '1', \
               e VARBINARY(5) DEFAULT 'ab''c', g VARBINARY(5) DEFAULT x'00ff', h VARBINARY(5) DEFAULT '')");
        let made = create_table(&db.cat(), db.cat().tables.values().next().unwrap());
        for l in ["`a` bit(8) DEFAULT b'101'", "`b` bit(1) NOT NULL DEFAULT b'1'", "`c` bit(8) DEFAULT b'110001'", "`e` varbinary(5) DEFAULT 'ab''c'", "`g` varbinary(5) DEFAULT 0x00FF", "`h` varbinary(5) DEFAULT ''"] {
            assert!(made.contains(&format!("  {},", l)), "{} in {}", l, made);
        }
        db.ok("INSERT INTO bd (id) VALUES (1)");
        assert_eq!(db.q("SELECT a+0, b+0, c+0, HEX(e), HEX(g), HEX(h) FROM bd"), "5|1|49|61622763|00FF|");
    }

    #[test]
    fn a_text_in_a_default_is_not_lost() {
        let sql = "CREATE TABLE t (id INT PRIMARY KEY, a VARCHAR(9) DEFAULT (CONCAT('a', 'b')))";
        assert_eq!(show(sql).1, sql);
    }

    /// v0.1.4 ran the guards of later versions and stored them as they were.
    #[test]
    fn guards_that_an_old_version_ran_are_shown_without() {
        let d = crate::testkit::Db::new();
        // (Not through ansi::read, as then.)
        d.ok("CREATE TABLE g (id INT PRIMARY KEY, a INT DEFAULT (1 /*!90705 + 100 */), w INT AS (a /*!90705 + 100 */) STORED, n INT, CONSTRAINT c CHECK (a /*!90705 + 100 */ > 150))");
        d.ok("ALTER TABLE g ALTER n DROP DEFAULT");
        d.ok("CREATE VIEW v AS SELECT id, a /*!90705 + 100 */ AS b FROM g");
        d.ok("INSERT INTO g (id, n) VALUES (1, 1)");
        let all = "SELECT a, w, b FROM g JOIN v USING (id)";
        assert_eq!(d.q(all), "101|201|201");
        let shown = [d.q("SHOW CREATE TABLE g"), d.q("SHOW CREATE VIEW v")];
        let info = ["SELECT COLUMN_DEFAULT, GENERATION_EXPRESSION FROM information_schema.COLUMNS WHERE TABLE_NAME = 'g'", "SELECT CHECK_CLAUSE FROM information_schema.CHECK_CONSTRAINTS", "SELECT VIEW_DEFINITION FROM information_schema.VIEWS"].map(|q| d.q(q));
        assert!(!shown.concat().contains("90705") && !info.concat().contains("90705"), "{shown:?} {info:?}");
        assert!(shown[0].contains("/*!99999 NO DEFAULT */") && shown[0].contains("CHECK (a + 100 > 150)"), "{}", shown[0]);
        // Loaded again it is the same.
        let e = crate::testkit::Db::new();
        for s in &shown {
            let sql = &s[s.find("CREATE").unwrap()..];
            let sql = sql.split("|utf8mb4").next().unwrap();
            e.ok(&crate::ansi::read(sql, None).unwrap());
        }
        e.ok("INSERT INTO g (id, n) VALUES (1, 1)");
        assert_eq!(e.q(all), "101|201|201");
        assert!(e.err("INSERT INTO g (id, a, n) VALUES (2, 40, 1)").contains("'c'"));
    }

    /// What a guard that runs holds at the end of an expression lost its `*/`:
    /// MySQL takes no such text, and nadb none any more.
    #[test]
    fn a_guard_at_the_end_of_an_expression_keeps_its_end() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE g (id INT PRIMARY KEY, a INT, CHECK (a > 1 /*!80000 + 1 */), KEY k ((a /*!80000 + 5 */)))");
        d.ok("CREATE VIEW w AS SELECT a FROM g WHERE a > 1 /*!80000 + 1 */");
        let e = crate::testkit::Db::new();
        for q in ["SHOW CREATE TABLE g", "SHOW CREATE VIEW w"] {
            let s = d.q(q);
            let sql = s[s.find("CREATE").unwrap()..].split("|utf8mb4").next().unwrap().to_string();
            assert!(sql.matches("/*!").count() == sql.matches("*/").count(), "{sql}");
            e.ok(&crate::ansi::read(&sql, None).unwrap());
            assert_eq!(e.q(q), s);
        }
    }
}
