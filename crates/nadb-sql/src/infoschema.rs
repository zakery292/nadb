//! `information_schema` (doc 08 §9): read-only tables made from the catalog
//! when a query names them. ORMs ask it whether a table exists and what its
//! columns, indexes and constraints are (Sequelize `sync`, migrations).
//!
//! Each is a table with ids from `BASE` up, held in memory for the one
//! query; its rows go under the usual key layout so the query layer reads
//! them like any table.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::catalog::*;
use crate::value::*;

const BASE: u32 = 0xFFF0_0000;

fn text() -> Kind {
    Kind::Text { max_chars: None, max_bytes: Some(65_535), mode: TextMode::Folded { pad: false }, members: None }
}
fn int() -> Kind {
    Kind::Int { bits: 64, unsigned: true }
}

/// (table, columns: (name, is a number)).
const TABLES: &[(&str, &[(&str, bool)])] = &[
    ("schemata", &[("CATALOG_NAME", false), ("SCHEMA_NAME", false), ("DEFAULT_CHARACTER_SET_NAME", false), ("DEFAULT_COLLATION_NAME", false), ("SQL_PATH", false), ("DEFAULT_ENCRYPTION", false)]),
    (
        "tables",
        &[
            ("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false), ("TABLE_TYPE", false), ("ENGINE", false), ("VERSION", true), ("ROW_FORMAT", false), ("TABLE_ROWS", true),
            ("AVG_ROW_LENGTH", true), ("DATA_LENGTH", true), ("MAX_DATA_LENGTH", true), ("INDEX_LENGTH", true), ("DATA_FREE", true), ("AUTO_INCREMENT", true), ("CREATE_TIME", false), ("UPDATE_TIME", false),
            ("CHECK_TIME", false), ("TABLE_COLLATION", false), ("CHECKSUM", true), ("CREATE_OPTIONS", false), ("TABLE_COMMENT", false),
        ],
    ),
    (
        "columns",
        &[
            ("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false), ("COLUMN_NAME", false), ("ORDINAL_POSITION", true), ("COLUMN_DEFAULT", false), ("IS_NULLABLE", false), ("DATA_TYPE", false),
            ("CHARACTER_MAXIMUM_LENGTH", true), ("CHARACTER_OCTET_LENGTH", true), ("NUMERIC_PRECISION", true), ("NUMERIC_SCALE", true), ("DATETIME_PRECISION", true), ("CHARACTER_SET_NAME", false), ("COLLATION_NAME", false),
            ("COLUMN_TYPE", false), ("COLUMN_KEY", false), ("EXTRA", false), ("PRIVILEGES", false), ("COLUMN_COMMENT", false), ("GENERATION_EXPRESSION", false), ("SRS_ID", true),
        ],
    ),
    (
        "statistics",
        &[
            ("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false), ("NON_UNIQUE", true), ("INDEX_SCHEMA", false), ("INDEX_NAME", false), ("SEQ_IN_INDEX", true), ("COLUMN_NAME", false),
            ("COLLATION", false), ("CARDINALITY", true), ("SUB_PART", true), ("PACKED", false), ("NULLABLE", false), ("INDEX_TYPE", false), ("COMMENT", false), ("INDEX_COMMENT", false), ("IS_VISIBLE", false), ("EXPRESSION", false),
        ],
    ),
    ("table_constraints", &[("CONSTRAINT_CATALOG", false), ("CONSTRAINT_SCHEMA", false), ("CONSTRAINT_NAME", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false), ("CONSTRAINT_TYPE", false), ("ENFORCED", false)]),
    (
        "key_column_usage",
        &[
            ("CONSTRAINT_CATALOG", false), ("CONSTRAINT_SCHEMA", false), ("CONSTRAINT_NAME", false), ("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false), ("COLUMN_NAME", false), ("ORDINAL_POSITION", true),
            ("POSITION_IN_UNIQUE_CONSTRAINT", true), ("REFERENCED_TABLE_SCHEMA", false), ("REFERENCED_TABLE_NAME", false), ("REFERENCED_COLUMN_NAME", false),
        ],
    ),
    (
        "referential_constraints",
        &[
            ("CONSTRAINT_CATALOG", false), ("CONSTRAINT_SCHEMA", false), ("CONSTRAINT_NAME", false), ("UNIQUE_CONSTRAINT_CATALOG", false), ("UNIQUE_CONSTRAINT_SCHEMA", false), ("UNIQUE_CONSTRAINT_NAME", false),
            ("MATCH_OPTION", false), ("UPDATE_RULE", false), ("DELETE_RULE", false), ("TABLE_NAME", false), ("REFERENCED_TABLE_NAME", false),
        ],
    ),
    ("views", &[("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false), ("VIEW_DEFINITION", false), ("CHECK_OPTION", false), ("IS_UPDATABLE", false), ("DEFINER", false), ("SECURITY_TYPE", false), ("CHARACTER_SET_CLIENT", false), ("COLLATION_CONNECTION", false)]),
    ("triggers", &[("TRIGGER_SCHEMA", false), ("TRIGGER_NAME", false), ("EVENT_OBJECT_TABLE", false)]),
    ("routines", &[("ROUTINE_SCHEMA", false), ("ROUTINE_NAME", false), ("ROUTINE_TYPE", false)]),
    ("engines", &[("ENGINE", false), ("SUPPORT", false), ("COMMENT", false), ("TRANSACTIONS", false), ("XA", false), ("SAVEPOINTS", false)]),
    (PROCESSLIST, &[("ID", true), ("USER", false), ("HOST", false), ("DB", false), ("COMMAND", false), ("TIME", true), ("STATE", false), ("INFO", false)]),
];

pub const PROCESSLIST: &str = "processlist";

thread_local! {
    static PROCESSES: std::cell::RefCell<Option<Vec<Vec<Value>>>> = const { std::cell::RefCell::new(None) };
}

/// Run `body` with these rows in PROCESSLIST. It is a table only then: the
/// connections are known to the node they are made to, not where the other
/// tables are read.
pub fn with_processes<R>(rows: Vec<Vec<Value>>, body: impl FnOnce() -> R) -> R {
    struct Gone;
    impl Drop for Gone {
        fn drop(&mut self) {
            PROCESSES.with(|p| *p.borrow_mut() = None);
        }
    }
    let _gone = Gone;
    PROCESSES.with(|p| *p.borrow_mut() = Some(rows));
    body()
}

/// Is this database name information_schema?
pub fn is_info_schema(db: &str) -> bool {
    db.eq_ignore_ascii_case("information_schema")
}

/// A catalog with the information_schema tables added, and their rows.
pub struct InfoSchema<'a> {
    pub cat: Catalog,
    rows: BTreeMap<Vec<u8>, Vec<u8>>,
    base: &'a dyn Reader,
}

impl Reader for InfoSchema<'_> {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        if virtual_key(k) {
            self.rows.get(k).cloned()
        } else {
            self.base.get(k)
        }
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        if virtual_key(s) {
            self.rows.range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
        } else {
            self.base.scan(s, e, limit)
        }
    }
    fn visit(&self, s: &[u8], e: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if virtual_key(s) {
            let _ = self.rows.range(s.to_vec()..e.to_vec()).all(|(k, v)| f(k, v));
        } else {
            self.base.visit(s, e, f)
        }
    }
    fn visit_where(&self, s: &[u8], e: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if virtual_key(s) {
            self.visit(s, e, &mut |k, v| !keep(v) || f(k, v))
        } else {
            self.base.visit_where(s, e, keep, f)
        }
    }
}

fn virtual_key(k: &[u8]) -> bool {
    k.len() >= 4 && u32::from_be_bytes([k[0], k[1], k[2], k[3]]) >= BASE
}

fn data_type(k: &Kind) -> String {
    let t = type_name(k);
    t.split(['(', ' ']).next().unwrap_or(&t).to_string()
}

pub fn build<'a>(cat: &Catalog, base: &'a dyn Reader) -> InfoSchema<'a> {
    let mut out = InfoSchema { cat: cat.clone(), rows: BTreeMap::new(), base };
    let s = |x: &str| Value::Text(x.to_string());
    let n = |x: u64| Value::UInt(x);
    let null = Value::Null;
    let mut data: BTreeMap<&str, Vec<Vec<Value>>> = BTreeMap::new();
    let mut dbs: Vec<String> = cat.tables.keys().filter_map(|k| k.split_once('.').map(|(d, _)| d.to_string())).collect();
    dbs.sort();
    dbs.dedup();
    for d in std::iter::once("information_schema".to_string()).chain(dbs) {
        data.entry("schemata").or_default().push(vec![s("def"), s(&d), s("utf8mb4"), s("utf8mb4_0900_ai_ci"), null.clone(), s("NO")]);
    }
    data.entry("engines").or_default().push(vec![s("nadb"), s("DEFAULT"), s("replicated LSM store"), s("YES"), s("NO"), s("NO")]);
    for (full, t) in cat.tables.iter().chain(cat.views.iter().map(|(n, v)| (n, &v.def))) {
        let Some((db, name)) = full.split_once('.') else { continue };
        let view = cat.views.get(full);
        if let Some(v) = view {
            data.entry("views").or_default().push(vec![s("def"), s(db), s(name), s(&v.text), s("NONE"), s("NO"), s(&v.definer), s(if v.invoker { "INVOKER" } else { "DEFINER" }), s("utf8mb4"), s("utf8mb4_0900_ai_ci")]);
            data.entry("tables").or_default().push([s("def"), s(db), s(name), s("VIEW")].into_iter().chain(std::iter::repeat_n(null.clone(), 16)).chain([s("VIEW")]).collect());
        }
        if t.id >= BASE {
            continue;
        }
        let collation = |k: &Kind| match k {
            Kind::Text { mode: TextMode::Folded { .. }, .. } => Some("utf8mb4_0900_ai_ci"),
            Kind::Text { .. } => Some("utf8mb4_bin"),
            _ => None,
        };
        if view.is_none() {
        data.entry("tables").or_default().push(vec![
            s("def"), s(db), s(name), s("BASE TABLE"), s("nadb"), n(10), s("Dynamic"), n(0), n(0), n(0), n(0), n(0), n(0),
            t.auto_increment_start.map(Value::UInt).unwrap_or(Value::Null), null.clone(), null.clone(), null.clone(), s("utf8mb4_0900_ai_ci"), null.clone(), s(""),
            s(t.comment.as_deref().unwrap_or("")),
        ]);
        }
        for (ci, c) in t.columns.iter().enumerate() {
            let key = if t.pk.iter().any(|p| p.col == ci) {
                "PRI"
            } else if t.indexes.iter().any(|ix| ix.unique && ix.parts.first().is_some_and(|p| p.col == ci)) {
                "UNI"
            } else if t.indexes.iter().any(|ix| ix.parts.first().is_some_and(|p| p.col == ci)) {
                "MUL"
            } else {
                ""
            };
            let (chars, prec, scale, dtp) = match &c.kind {
                Kind::Text { max_chars: Some(m), .. } => (Some(*m as u64), None, None, None),
                Kind::Text { max_bytes, .. } => (Some(max_bytes.unwrap_or(4_294_967_295)), None, None, None),
                Kind::Bytes { max } => (Some(max.unwrap_or(4_294_967_295)), None, None, None),
                Kind::Int { bits, .. } => (None, Some(match bits { 8 => 3, 16 => 5, 24 => 7, 32 => 10, _ => 19 }), Some(0), None),
                Kind::Dec { precision, scale, .. } => (None, Some(*precision as u64), Some(*scale as u64), None),
                Kind::Float { single, .. } => (None, Some(if *single { 12 } else { 22 }), None, None),
                Kind::DateTime { fsp } => (None, None, None, Some(*fsp as u64)),
                Kind::Time { fsp } => (None, None, None, Some(*fsp as u64)),
                _ => (None, None, None, None),
            };
            let default = match &c.default {
                None | Some(crate::ast::Default::None) => Value::Null,
                Some(crate::ast::Default::Value(l)) => crate::eval::lit_value(l),
                Some(crate::ast::Default::Keyword(k, _)) => s(k),
                Some(crate::ast::Default::Expr(e)) => s(&crate::query::expr_text(e)),
            };
            let extra = if c.auto_increment {
                "auto_increment"
            } else if c.generated.as_ref().is_some_and(|g| g.1) {
                "STORED GENERATED"
            } else if c.generated.is_some() {
                "VIRTUAL GENERATED"
            } else if c.on_update_now {
                "DEFAULT_GENERATED on update CURRENT_TIMESTAMP"
            } else {
                ""
            };
            let coll = collation(&c.kind);
            data.entry("columns").or_default().push(vec![
                s("def"), s(db), s(name), s(&c.name), n(ci as u64 + 1), default, s(if c.nullable { "YES" } else { "NO" }), s(&data_type(&c.kind)),
                chars.map(Value::UInt).unwrap_or(Value::Null), chars.map(|x| Value::UInt(x.saturating_mul(4))).unwrap_or(Value::Null),
                prec.map(Value::UInt).unwrap_or(Value::Null), scale.map(Value::UInt).unwrap_or(Value::Null), dtp.map(Value::UInt).unwrap_or(Value::Null),
                coll.map(|_| s("utf8mb4")).unwrap_or(Value::Null), coll.map(s).unwrap_or(Value::Null), s(&type_name(&c.kind)), s(key), s(extra),
                s("select,insert,update,references"), s(""), s(c.generated.as_ref().map(|g| crate::query::expr_text(&g.0)).as_deref().unwrap_or("")), Value::Null,
            ]);
        }
        let mut keys: Vec<(&str, bool, &[Part])> = vec![("PRIMARY", true, &t.pk)];
        keys.extend(t.indexes.iter().map(|ix| (ix.name.as_str(), ix.unique, ix.parts.as_slice())));
        for (kname, unique, parts) in &keys {
            if parts.is_empty() {
                continue;
            }
            for (i, p) in parts.iter().enumerate() {
                let c = &t.columns[p.col];
                data.entry("statistics").or_default().push(vec![
                    s("def"), s(db), s(name), n(!unique as u64), s(db), s(kname), n(i as u64 + 1), s(&c.name), s(if p.desc { "D" } else { "A" }), n(0),
                    p.prefix.map(|x| Value::UInt(x as u64)).unwrap_or(Value::Null), null.clone(), s(if c.nullable { "YES" } else { "" }), s("BTREE"), s(""), s(""), s("YES"), null.clone(),
                ]);
                if *unique {
                    data.entry("key_column_usage").or_default().push(vec![
                        s("def"), s(db), s(kname), s("def"), s(db), s(name), s(&c.name), n(i as u64 + 1), null.clone(), null.clone(), null.clone(), null.clone(),
                    ]);
                }
            }
            if *unique {
                data.entry("table_constraints").or_default().push(vec![s("def"), s(db), s(kname), s(db), s(name), s(if *kname == "PRIMARY" { "PRIMARY KEY" } else { "UNIQUE" }), s("YES")]);
            }
        }
        for (fi, fk) in t.foreign_keys.iter().enumerate() {
            let fname = fk.name.clone().unwrap_or_else(|| format!("{}_ibfk_{}", name, fi + 1));
            let (rdb, rt) = fk.ref_table.split_once('.').map(|(a, b)| (a.to_string(), b.to_string())).unwrap_or((db.to_string(), fk.ref_table.clone()));
            for (i, col) in fk.columns.iter().enumerate() {
                data.entry("key_column_usage").or_default().push(vec![
                    s("def"), s(db), s(&fname), s("def"), s(db), s(name), s(col), n(i as u64 + 1), n(i as u64 + 1), s(&rdb), s(&rt),
                    fk.ref_columns.get(i).map(|c| s(c)).unwrap_or(Value::Null),
                ]);
            }
            let rule = |a: &Option<crate::ast::FkAction>| a.as_ref().map(|x| format!("{:?}", x).to_ascii_uppercase().replace("SETNULL", "SET NULL").replace("NOACTION", "NO ACTION").replace("SETDEFAULT", "SET DEFAULT")).unwrap_or("NO ACTION".into());
            data.entry("table_constraints").or_default().push(vec![s("def"), s(db), s(&fname), s(db), s(name), s("FOREIGN KEY"), s("YES")]);
            data.entry("referential_constraints").or_default().push(vec![
                s("def"), s(db), s(&fname), s("def"), s(&rdb), s(&cat.get(&format!("{}.{}", rdb, rt)).map(|p| crate::fk::referenced_key(p, &fk.ref_columns)).unwrap_or_else(|| "PRIMARY".into())), s("NONE"), s(&rule(&fk.on_update)), s(&rule(&fk.on_delete)), s(name), s(&rt),
            ]);
        }
    }
    if let Some(rows) = PROCESSES.with(|p| p.borrow().clone()) {
        data.insert(PROCESSLIST, rows);
    }
    for (ti, (tname, cols)) in TABLES.iter().enumerate() {
        if *tname == PROCESSLIST && !data.contains_key(tname) {
            continue;
        }
        let id = BASE + ti as u32;
        let def = TableDef {
            id,
            name: format!("information_schema.{}", tname),
            columns: cols.iter().map(|(c, num)| ColDef { name: c.to_string(), kind: if *num { int() } else { text() }, nullable: true, default: None, generated: None, on_update_now: false, auto_increment: false }).collect(),
            pk: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            checks: 0,
            comment: None,
            auto_increment_start: None,
        };
        for (ri, r) in data.remove(tname).unwrap_or_default().into_iter().enumerate() {
            let mut k = prefix(id, 0);
            k.extend_from_slice(&(ri as u64).to_be_bytes());
            out.rows.insert(k, row_encode(&r));
        }
        out.cat.tables.insert(def.name.clone(), Arc::new(def));
    }
    out
}

/// "information_schema.TABLES" → the key the virtual table is under.
pub fn table_name(name: &str) -> String {
    format!("information_schema.{}", name.to_ascii_lowercase())
}
