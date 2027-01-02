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
    Kind::Text { max_chars: None, max_bytes: Some(65_535), mode: TextMode::default(), members: None, cs: crate::value::Charset::Full, fixed: false }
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
    ("check_constraints", &[("CONSTRAINT_CATALOG", false), ("CONSTRAINT_SCHEMA", false), ("CONSTRAINT_NAME", false), ("CHECK_CLAUSE", false)]),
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
    ("triggers", &[("TRIGGER_CATALOG", false), ("TRIGGER_SCHEMA", false), ("TRIGGER_NAME", false), ("EVENT_MANIPULATION", false), ("EVENT_OBJECT_CATALOG", false), ("EVENT_OBJECT_SCHEMA", false), ("EVENT_OBJECT_TABLE", false), ("ACTION_ORDER", true), ("ACTION_CONDITION", false), ("ACTION_STATEMENT", false), ("ACTION_ORIENTATION", false), ("ACTION_TIMING", false), ("ACTION_REFERENCE_OLD_TABLE", false), ("ACTION_REFERENCE_NEW_TABLE", false), ("ACTION_REFERENCE_OLD_ROW", false), ("ACTION_REFERENCE_NEW_ROW", false), ("CREATED", false), ("SQL_MODE", false), ("DEFINER", false), ("CHARACTER_SET_CLIENT", false), ("COLLATION_CONNECTION", false), ("DATABASE_COLLATION", false)]),
    ("routines", &[("SPECIFIC_NAME", false), ("ROUTINE_CATALOG", false), ("ROUTINE_SCHEMA", false), ("ROUTINE_NAME", false), ("ROUTINE_TYPE", false), ("DATA_TYPE", false), ("CHARACTER_MAXIMUM_LENGTH", true), ("CHARACTER_OCTET_LENGTH", true), ("NUMERIC_PRECISION", true), ("NUMERIC_SCALE", true), ("DATETIME_PRECISION", true), ("CHARACTER_SET_NAME", false), ("COLLATION_NAME", false), ("DTD_IDENTIFIER", false), ("ROUTINE_BODY", false), ("ROUTINE_DEFINITION", false), ("EXTERNAL_NAME", false), ("EXTERNAL_LANGUAGE", false), ("PARAMETER_STYLE", false), ("IS_DETERMINISTIC", false), ("SQL_DATA_ACCESS", false), ("SQL_PATH", false), ("SECURITY_TYPE", false), ("CREATED", false), ("LAST_ALTERED", false), ("SQL_MODE", false), ("ROUTINE_COMMENT", false), ("DEFINER", false), ("CHARACTER_SET_CLIENT", false), ("COLLATION_CONNECTION", false), ("DATABASE_COLLATION", false)]),
    // (Asked for by mysqldump: nadb keeps no histograms and no tablespaces.)
    ("column_statistics", &[("SCHEMA_NAME", false), ("TABLE_NAME", false), ("COLUMN_NAME", false), ("HISTOGRAM", false)]),
    ("files", &[("FILE_ID", true), ("FILE_NAME", false), ("FILE_TYPE", false), ("TABLESPACE_NAME", false), ("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false), ("LOGFILE_GROUP_NAME", false), ("LOGFILE_GROUP_NUMBER", true), ("ENGINE", false), ("FULLTEXT_KEYS", false), ("DELETED_ROWS", false), ("UPDATE_COUNT", false), ("FREE_EXTENTS", true), ("TOTAL_EXTENTS", true), ("EXTENT_SIZE", true), ("INITIAL_SIZE", true), ("MAXIMUM_SIZE", true), ("AUTOEXTEND_SIZE", true), ("CREATION_TIME", false), ("LAST_UPDATE_TIME", false), ("LAST_ACCESS_TIME", false), ("RECOVER_TIME", false), ("TRANSACTION_COUNTER", false), ("VERSION", true), ("ROW_FORMAT", false), ("TABLE_ROWS", false), ("AVG_ROW_LENGTH", false), ("DATA_LENGTH", false), ("MAX_DATA_LENGTH", false), ("INDEX_LENGTH", false), ("DATA_FREE", true), ("CREATE_TIME", false), ("UPDATE_TIME", false), ("CHECK_TIME", false), ("CHECKSUM", false), ("STATUS", false), ("EXTRA", false)]),
    ("partitions", &[("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false), ("PARTITION_NAME", false), ("SUBPARTITION_NAME", false), ("PARTITION_ORDINAL_POSITION", true), ("SUBPARTITION_ORDINAL_POSITION", true), ("PARTITION_METHOD", false), ("SUBPARTITION_METHOD", false), ("PARTITION_EXPRESSION", false), ("SUBPARTITION_EXPRESSION", false), ("PARTITION_DESCRIPTION", false), ("TABLE_ROWS", true), ("AVG_ROW_LENGTH", true), ("DATA_LENGTH", true), ("MAX_DATA_LENGTH", true), ("INDEX_LENGTH", true), ("DATA_FREE", true), ("CREATE_TIME", false), ("UPDATE_TIME", false), ("CHECK_TIME", false), ("CHECKSUM", true), ("PARTITION_COMMENT", false), ("NODEGROUP", false), ("TABLESPACE_NAME", false)]),
    ("engines", &[("ENGINE", false), ("SUPPORT", false), ("COMMENT", false), ("TRANSACTIONS", false), ("XA", false), ("SAVEPOINTS", false)]),
    ("user_privileges", &[("GRANTEE", false), ("TABLE_CATALOG", false), ("PRIVILEGE_TYPE", false), ("IS_GRANTABLE", false)]),
    ("schema_privileges", &[("GRANTEE", false), ("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("PRIVILEGE_TYPE", false), ("IS_GRANTABLE", false)]),
    ("table_privileges", &[("GRANTEE", false), ("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false), ("PRIVILEGE_TYPE", false), ("IS_GRANTABLE", false)]),
    ("column_privileges", &[("GRANTEE", false), ("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false), ("COLUMN_NAME", false), ("PRIVILEGE_TYPE", false), ("IS_GRANTABLE", false)]),
    ("enabled_roles", &[("ROLE_NAME", false), ("ROLE_HOST", false), ("IS_DEFAULT", false), ("IS_MANDATORY", false)]),
    ("applicable_roles", &[("USER", false), ("HOST", false), ("GRANTEE", false), ("GRANTEE_HOST", false), ("ROLE_NAME", false), ("ROLE_HOST", false), ("IS_GRANTABLE", false), ("IS_DEFAULT", false), ("IS_MANDATORY", false)]),
    ("events", &[("EVENT_CATALOG", false), ("EVENT_SCHEMA", false), ("EVENT_NAME", false), ("DEFINER", false), ("TIME_ZONE", false), ("EVENT_BODY", false), ("EVENT_DEFINITION", false), ("EVENT_TYPE", false), ("EXECUTE_AT", false), ("INTERVAL_VALUE", false), ("INTERVAL_FIELD", false), ("SQL_MODE", false), ("STARTS", false), ("ENDS", false), ("STATUS", false), ("ON_COMPLETION", false), ("CREATED", false), ("LAST_ALTERED", false), ("LAST_EXECUTED", false), ("EVENT_COMMENT", false), ("ORIGINATOR", true), ("CHARACTER_SET_CLIENT", false), ("COLLATION_CONNECTION", false), ("DATABASE_COLLATION", false)]),
    ("parameters", &[("SPECIFIC_CATALOG", false), ("SPECIFIC_SCHEMA", false), ("SPECIFIC_NAME", false), ("ORDINAL_POSITION", true), ("PARAMETER_MODE", false), ("PARAMETER_NAME", false), ("DATA_TYPE", false), ("CHARACTER_MAXIMUM_LENGTH", true), ("CHARACTER_OCTET_LENGTH", true), ("NUMERIC_PRECISION", true), ("NUMERIC_SCALE", true), ("DATETIME_PRECISION", true), ("CHARACTER_SET_NAME", false), ("COLLATION_NAME", false), ("DTD_IDENTIFIER", false), ("ROUTINE_TYPE", false)]),
    ("profiling", &[("QUERY_ID", true), ("SEQ", true), ("STATE", false), ("DURATION", true), ("CPU_USER", true), ("CPU_SYSTEM", true), ("CONTEXT_VOLUNTARY", true), ("CONTEXT_INVOLUNTARY", true), ("BLOCK_OPS_IN", true), ("BLOCK_OPS_OUT", true), ("MESSAGES_SENT", true), ("MESSAGES_RECEIVED", true), ("PAGE_FAULTS_MAJOR", true), ("PAGE_FAULTS_MINOR", true), ("SWAPS", true), ("SOURCE_FUNCTION", false), ("SOURCE_FILE", false), ("SOURCE_LINE", true)]),
    ("view_table_usage", &[("VIEW_CATALOG", false), ("VIEW_SCHEMA", false), ("VIEW_NAME", false), ("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false)]),
    ("view_routine_usage", &[("TABLE_CATALOG", false), ("TABLE_SCHEMA", false), ("TABLE_NAME", false), ("SPECIFIC_CATALOG", false), ("SPECIFIC_SCHEMA", false), ("SPECIFIC_NAME", false)]),
    ("character_sets", &[("CHARACTER_SET_NAME", false), ("DEFAULT_COLLATE_NAME", false), ("DESCRIPTION", false), ("MAXLEN", true)]),
    ("collations", &[("COLLATION_NAME", false), ("CHARACTER_SET_NAME", false), ("ID", true), ("IS_DEFAULT", false), ("IS_COMPILED", false), ("SORTLEN", true), ("PAD_ATTRIBUTE", false)]),
    ("collation_character_set_applicability", &[("COLLATION_NAME", false), ("CHARACTER_SET_NAME", false)]),
    ("keywords", &[("WORD", false), ("RESERVED", true)]),
    ("plugins", &[("PLUGIN_NAME", false), ("PLUGIN_VERSION", false), ("PLUGIN_STATUS", false), ("PLUGIN_TYPE", false), ("PLUGIN_TYPE_VERSION", false), ("PLUGIN_LIBRARY", false), ("PLUGIN_LIBRARY_VERSION", false), ("PLUGIN_AUTHOR", false), ("PLUGIN_DESCRIPTION", false), ("PLUGIN_LICENSE", false), ("LOAD_OPTION", false)]),
    (PROCESSLIST, &[("ID", true), ("USER", false), ("HOST", false), ("DB", false), ("COMMAND", false), ("TIME", true), ("STATE", false), ("INFO", false)]),
];

/// The digits behind the point of a number, and of the seconds of a time.
fn digits(k: &Kind) -> (Option<u64>, Option<u64>) {
    match k {
        Kind::Int { .. } => (Some(0), None),
        Kind::Dec { scale, .. } => (Some(*scale as u64), None),
        Kind::DateTime { fsp } | Kind::Time { fsp } => (None, Some(*fsp as u64)),
        _ => (None, None),
    }
}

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

/// MySQL's words; those with a star are reserved.
const KEYWORDS: &str = include_str!("keywords.txt");

/// Is it a word that cannot be a name without quotes?
pub fn is_reserved(w: &str) -> bool {
    static WORDS: std::sync::OnceLock<std::collections::HashSet<&str>> = std::sync::OnceLock::new();
    WORDS.get_or_init(|| KEYWORDS.split_ascii_whitespace().filter_map(|w| w.strip_suffix('*')).collect()).contains(w.to_ascii_uppercase().as_str())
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
    fn index_only(&self, table: u32) -> bool {
        !virtual_key(&table.to_be_bytes()) && self.base.index_only(table)
    }
    fn tally(&self, s: &[u8], e: &[u8]) -> usize {
        if virtual_key(s) { self.count(s, e) } else { self.base.tally(s, e) }
    }
    fn recorded(&self) -> bool {
        self.base.recorded()
    }
    fn refused(&self, k: &[u8]) {
        self.base.refused(k)
    }
    fn takes(&self) -> bool {
        self.base.takes()
    }
    fn narrow<'b>(&'b self, table: u32, need: &[bool]) -> Option<Box<dyn Reader + 'b>> {
        if virtual_key(&table.to_be_bytes()) { None } else { self.base.narrow(table, need) }
    }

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

pub(crate) const PLUGINS: &[(&str, &str, &str)] = &[
    ("mysql_native_password", "AUTHENTICATION", "Native MySQL authentication"),
    ("nadb", "STORAGE ENGINE", "Replicated LSM store"),
];

/// COLUMNS.PRIVILEGES of who may do everything.
pub const ALL: &str = "select,insert,update,references";

/// `access`: the tables and columns it has a right to only (None: all).
pub fn build<'a>(cat: &Catalog, base: &'a dyn Reader, access: Option<&crate::acl::Access>) -> InfoSchema<'a> {
    let access = access.filter(|a| !a.all);
    // Internal account tables are not application tables. In particular,
    // nadb_system.users must not appear in a client's unqualified lookup of
    // a users constraint from information_schema.
    let sees = |full: &str| full.split_once('.').is_some_and(|(d, t)| d != crate::acl::SYSTEM_DB && access.is_none_or(|a| a.sees(d, t)));
    let mut out = InfoSchema { cat: cat.clone(), rows: BTreeMap::new(), base };
    let cat = &*crate::temporary::without(cat);
    let s = |x: &str| Value::Text(x.to_string());
    let n = |x: u64| Value::UInt(x);
    let null = Value::Null;
    let mut data: BTreeMap<&str, Vec<Vec<Value>>> = BTreeMap::new();
    for d in cat.visible_databases(access) {
        let db = cat.database(&d);
        data.entry("schemata").or_default().push(vec![s("def"), s(&d), s(db.charset()), s(&db.collation), null.clone(), s(if db.encrypted { "YES" } else { "NO" })]);
    }
    data.entry("engines").or_default().push(vec![s("nadb"), s("DEFAULT"), s("replicated LSM store"), s("YES"), s("NO"), s("NO")]);
    for (full, t) in cat.tables.iter().chain(cat.views.iter().map(|(n, v)| (n, &v.def))) {
        let Some((db, name)) = full.split_once('.').filter(|_| sees(full)) else { continue };
        let rights = |c: &str| access.map_or(ALL.to_string(), |a| a.on_column(db, name, c));
        let view = cat.views.get(full);
        if let Some(v) = view {
            data.entry("views").or_default().push(vec![s("def"), s(db), s(name), s(if access.is_none_or(|a| a.allows("SELECT", db, Some(name))) { &v.text } else { "" }), s(match v.check {
                crate::ast::CheckOption::None => "NONE",
                crate::ast::CheckOption::Local => "LOCAL",
                crate::ast::CheckOption::Cascaded => "CASCADED",
            }), s(if crate::views::updatable(v, cat, &crate::exec::Session { database: db.to_string(), ..Default::default() }) { "YES" } else { "NO" }), s(&v.definer), s(if v.invoker { "INVOKER" } else { "DEFINER" }), s("utf8mb4"), s("utf8mb4_0900_ai_ci")]);
            let mut read: Vec<(String, String)> = crate::query::tables_read(&v.select).iter().map(|r| (r.db.clone().unwrap_or_else(|| db.to_string()), r.name.clone())).collect();
            read.sort();
            read.dedup();
            // (Whoever may read the view's text, and of its tables only those
            // the account has a right to.)
            let told = access.is_none_or(|a| a.allows("SELECT", db, Some(name)));
            for (d, r) in read.into_iter().filter(|(d, r)| told && sees(&format!("{}.{}", d, r))) {
                data.entry("view_table_usage").or_default().push(vec![s("def"), s(db), s(name), s("def"), s(&d), s(&r)]);
            }
            data.entry("tables").or_default().push([s("def"), s(db), s(name), s("VIEW")].into_iter().chain(std::iter::repeat_n(null.clone(), 16)).chain([s("VIEW")]).collect());
        }
        // (Of a view that cannot be read no column is told, as MySQL.)
        if t.id >= BASE || view.is_some_and(|v| crate::views::trouble(v, cat, &crate::exec::Session { database: db.to_string(), ..Default::default() }).is_some()) {
            continue;
        }
        let (shown, table_collation) = crate::describe::columns(cat, t);
        if view.is_none() {
        data.entry("partitions").or_default().push([s("def"), s(db), s(name)].into_iter().chain((3..25).map(|i| match i {
            12..=17 => n(0),
            22 => s(""),
            _ => null.clone(),
        })).collect());
        data.entry("tables").or_default().push(vec![
            s("def"), s(db), s(name), s("BASE TABLE"), s("nadb"), n(10), s("Dynamic"), n(0), n(0), n(0), n(0), n(0), n(0),
            Some(t).filter(|t| !crate::query::policy::hides(cat, t)).and_then(|t| crate::describe::next_auto_increment(t, base)).map(Value::UInt).unwrap_or(Value::Null), null.clone(), null.clone(), null.clone(), s(&table_collation), null.clone(), s(""),
            s(t.comment.as_deref().unwrap_or("")),
        ]);
        }
        for (ci, c) in t.shown().iter().enumerate() {
            let (sh, may) = (&shown[ci], rights(&c.name));
            if may.is_empty() {
                continue;
            }
            let (scale, dtp) = digits(&c.kind);
            let opt = |x: Option<u64>| x.map(Value::UInt).unwrap_or(Value::Null);
            let word = |x: &Option<String>| x.as_deref().map(s).unwrap_or(Value::Null);
            data.entry("columns").or_default().push(vec![
                s("def"), s(db), s(name), s(&c.name), n(ci as u64 + 1), word(&sh.default), s(if c.nullable { "YES" } else { "NO" }), s(&sh.short),
                opt(sh.chars.map(|c| c.0)), opt(sh.chars.map(|c| c.1)), opt(sh.precision), opt(scale), opt(dtp),
                word(&sh.charset), word(&sh.collation), s(&sh.full), s(crate::describe::key(t, ci)), s(&sh.extra),
                s(&may), s(&sh.comment), s(c.generated.as_ref().map(|g| crate::exprtext::generation(&g.0)).as_deref().unwrap_or("")), Value::Null,
            ]);
        }
        let mut keys: Vec<(&str, bool, &[Part])> = if t.hidden_key() { Vec::new() } else { vec![("PRIMARY", true, &t.pk)] };
        keys.extend(t.indexes.iter().map(|ix| (ix.name.as_str(), ix.unique, ix.parts.as_slice())));
        for (kname, unique, parts) in &keys {
            if parts.is_empty() {
                continue;
            }
            let ix = t.indexes.iter().find(|x| x.name == *kname);
            let fulltext = ix.is_some_and(|x| x.fulltext);
            for (i, p) in parts.iter().enumerate() {
                let c = &t.columns[p.col];
                // (A key on an expression: no column, the expression.)
                let fx = t.key_expr(p.col);
                // (An expression's is hidden: with a right on any other.)
                if if fx.is_some() { t.shown().iter().all(|c| rights(&c.name).is_empty()) } else { rights(&c.name).is_empty() } {
                    continue;
                }
                data.entry("statistics").or_default().push(vec![
                    s("def"), s(db), s(name), n(!unique as u64), s(db), s(kname), n(i as u64 + 1), if fx.is_some() { null.clone() } else { s(&c.name) }, if fulltext { null.clone() } else { s(if p.desc { "D" } else { "A" }) }, null.clone(),
                    p.prefix.map(|x| Value::UInt(x as u64)).unwrap_or(Value::Null), null.clone(), s(if c.nullable { "YES" } else { "" }), s(if fulltext { "FULLTEXT" } else { "BTREE" }), s(""), s(ix.and_then(|x| x.comment.as_deref()).unwrap_or("")), s(if ix.is_some_and(|x| x.invisible) { "NO" } else { "YES" }), fx.as_deref().map(s).unwrap_or(null.clone()),
                ]);
                if *unique && fx.is_none() {
                    data.entry("key_column_usage").or_default().push(vec![
                        s("def"), s(db), s(kname), s("def"), s(db), s(name), s(&c.name), n(i as u64 + 1), null.clone(), null.clone(), null.clone(), null.clone(),
                    ]);
                }
            }
            if *unique {
                data.entry("table_constraints").or_default().push(vec![s("def"), s(db), s(kname), s(db), s(name), s(if *kname == "PRIMARY" { "PRIMARY KEY" } else { "UNIQUE" }), s("YES")]);
            }
        }
        for c in &t.checks {
            data.entry("table_constraints").or_default().push(vec![s("def"), s(db), s(&c.name), s(db), s(name), s("CHECK"), s(if c.active() { "YES" } else { "NO" })]);
            data.entry("check_constraints").or_default().push(vec![s("def"), s(db), s(&c.name), s(&format!("({})", c.src))]);
        }
        for (fi, fk) in t.foreign_keys.iter().enumerate() {
            let fname = crate::fk::fk_name(name, &t.foreign_keys, fi);
            let (rdb, rt) = fk.ref_table.split_once('.').map(|(a, b)| (a.to_string(), b.to_string())).unwrap_or((db.to_string(), fk.ref_table.clone()));
            for (i, col) in fk.columns.iter().enumerate().filter(|(_, c)| !rights(c).is_empty()) {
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
    data.insert("triggers", crate::triggers::rows(cat, access));
    let of_columns = |ct: &crate::ast::CreateTable, t: &crate::catalog::TableDef| -> Vec<Vec<Value>> {
        let shown = crate::describe::declared_columns(ct, t);
        let opt = |x: Option<u64>| x.map(Value::UInt).unwrap_or(Value::Null);
        let word = |x: &Option<String>| x.as_deref().map(s).unwrap_or(Value::Null);
        let of = |(sh, c): (&crate::describe::Shown, &crate::catalog::ColDef)| {
            let (scale, dtp) = digits(&c.kind);
            vec![s(&sh.short), opt(sh.chars.map(|c| c.0)), opt(sh.chars.map(|c| c.1)), opt(sh.precision), opt(scale), opt(dtp), word(&sh.charset), word(&sh.collation), s(&sh.full)]
        };
        shown.iter().zip(&t.columns).map(of).collect()
    };
    data.insert("events", crate::events::rows(cat, access, base));
    data.insert("routines", crate::procs::rows(cat, access, &of_columns));
    data.insert("parameters", crate::procs::parameters(cat, access, &of_columns));
    for (table, row) in cat.acl.tables_of_rights(access) {
        data.entry(table).or_default().push(row.iter().map(|x| s(x)).collect());
    }
    data.insert("character_sets", crate::names::character_sets().into_iter().map(|mut r| {
        r.swap(1, 2);
        r
    }).collect());
    for c in crate::names::collations() {
        data.entry("collations").or_default().push(vec![s(&c.name), s(c.charset), n(c.id), s(if c.default { "Yes" } else { "" }), s("Yes"), n(c.sort), s(c.pad)]);
        data.entry("collation_character_set_applicability").or_default().push(vec![s(&c.name), s(c.charset)]);
    }
    data.insert("keywords", KEYWORDS.split_ascii_whitespace().map(|w| vec![s(w.trim_end_matches('*')), n(w.ends_with('*').into())]).collect());
    for &(name, kind, about) in PLUGINS {
        data.entry("plugins").or_default().push(vec![s(name), s("1.0"), s("ACTIVE"), s(kind), null.clone(), null.clone(), null.clone(), null.clone(), s(about), null.clone(), s("FORCE")]);
    }
    if let Some(rows) = PROCESSES.with(|p| p.borrow().clone()) {
        data.insert(PROCESSLIST, rows);
    }
    hold(&mut out, data);
    out
}

/// Its tables without their rows, for who asks for columns only.
pub(crate) fn empty<'a>(cat: &Catalog, base: &'a dyn Reader) -> InfoSchema<'a> {
    let mut out = InfoSchema { cat: cat.clone(), rows: BTreeMap::new(), base };
    hold(&mut out, BTreeMap::new());
    out
}

fn hold(out: &mut InfoSchema, mut data: BTreeMap<&str, Vec<Vec<Value>>>) {
    for (ti, (tname, cols)) in TABLES.iter().enumerate() {
        if *tname == PROCESSLIST && !data.contains_key(tname) {
            continue;
        }
        let id = BASE + ti as u32;
        let def = TableDef {
            id,
            name: format!("information_schema.{}", tname),
            columns: cols.iter().map(|(c, num)| {
                let mut kind = if *num { int() } else { text() };
                if (*tname, *c) == ("schemata", "SCHEMA_NAME") {
                    if let Kind::Text { mode, .. } = &mut kind {
                        *mode = TextMode::Exact { pad: true };
                    }
                }
                ColDef { name: c.to_string(), kind, stamp: false, shown: crate::recast::Shown::default(), nullable: true, default: None, generated: None, on_update_now: false, auto_increment: false }
            }).collect(),
            pk: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            checks: Vec::new(),
            comment: None,
            auto_increment_start: None,
            temporary: false,
            trusted: false,
            numbered: false,
        };
        for (ri, r) in data.remove(tname).unwrap_or_default().into_iter().enumerate() {
            let mut k = prefix(id, 0);
            k.extend_from_slice(&(ri as u64).to_be_bytes());
            out.rows.insert(k, row_encode(&r));
        }
        Arc::make_mut(&mut out.cat.tables).insert(def.name.clone(), Arc::new(def));
    }
}

/// "information_schema.TABLES" → the key the virtual table is under.
pub fn table_name(name: &str) -> String {
    format!("information_schema.{}", name.to_ascii_lowercase())
}
