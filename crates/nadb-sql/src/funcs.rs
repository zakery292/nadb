//! Native functions of MySQL that are neither dates (dates.rs), JSON
//! (jsonfn.rs) nor among the first ones (eval.rs), and what is known of
//! every one of them: how many arguments it takes and of what type it is.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::aes;
use crate::eval::{as_float, compare, leading_number, Ctx};
use crate::value::{Kind, Value};

/// SLEEP's wait, as the thread that runs the statement does it; a wait of
/// nothing asks whether to go on.
pub type PauseFn = Arc<dyn Fn(Duration) -> Result<(), String> + Send + Sync>;

/// What a statement's functions need beside the clock and the seed. Copies
/// of it (one for each part of the statement) share what they remember.
#[derive(Clone, Default)]
pub struct Extra {
    /// The session's `block_encryption_mode` (aes::MODES).
    pub cipher: u8,
    /// None where the statement must not wait: on the thread all writes
    /// share. SLEEP and BENCHMARK are refused there.
    pub pause: Option<PauseFn>,
    /// Set by another thread: nobody waits for the answer any more.
    pub stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// group_concat_max_len; 0: its default.
    pub concat_max: u64,
    pub rare: crate::rare::Rare,
    /// When a SELECT must end (max_execution_time).
    pub due: Option<std::time::Instant>,
    /// sql_mode without ERROR_FOR_DIVISION_BY_ZERO: 1/0 is NULL and says
    /// nothing (P309).
    pub quiet_division: bool,
    /// Only the columns are asked for, at a prepare: nothing waits, and what
    /// the statement works out on the way ends with its first row.
    pub shape: bool,
    /// Which statement this is (`next_serial`), for what `eval` remembers;
    /// 0: none, nothing is remembered.
    pub serial: u64,
    /// The caller knows that no ALTER copies a table now, and looks again
    /// before it takes what this statement writes: `exec::execute` need not
    /// read the store for it.
    pub no_copies: bool,
    /// Each MATCH that was made ready (query/search.rs).
    pub(crate) searches: Option<Arc<Vec<crate::fulltext::Bound>>>,
    kept: Arc<Mutex<Kept>>,
    /// Of the LATERAL tables held now (lateral.rs).
    values: Arc<std::sync::RwLock<(u64, HashMap<u64, crate::query::LateralValues>)>>,
}

#[derive(Default)]
struct Kept {
    /// The generator of each RAND(constant) of the statement.
    seeded: HashMap<u64, Seeded>,
    /// SET insert_id was used.
    id_used: bool,
    /// What LAST_INSERT_ID(n) said last.
    last_id: Option<u64>,
    /// The first id made for a row that was inserted; 0: none yet.
    made_id: u64,
    /// The ids set aside for the INSERT (autoinc.rs).
    ids: crate::autoinc::Ids,
    warned: crate::warn::Warned,
    /// It reads through a view: a warning's value may be of a row that the
    /// view leaves out.
    views: bool,
    /// The columns an INSERT IGNORE was given a NULL for.
    nulls: Vec<String>,
    /// Warnings of values worked out ahead (query::fixed), said once
    /// though each thread of a scan works them out.
    said_ahead: std::collections::HashSet<(u16, String)>,
    /// The first 1292 or 1411 (a value that is no number or date) since it was
    /// last asked: a strict write fails with it (session::no_zero_divisor).
    truncated: Option<String>,
    /// Joins for which another order was looked for in vain (query/order.rs):
    /// how often on end, and how many more runs go without looking.
    in_vain: HashMap<u64, (u32, u64)>,
}

impl Kept {
    fn add(&mut self, level: crate::warn::Level, code: u16, text: String) {
        if matches!(code, 1292 | 1411) && level == crate::warn::Level::Warning && self.truncated.is_none() {
            self.truncated = Some(text.clone());
        }
        self.warned.add(level, code, text);
    }
}

impl std::fmt::Debug for Extra {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Extra({})", self.cipher)
    }
}

impl Extra {
    pub(crate) fn keep_values(&self, v: crate::query::LateralValues) -> u64 {
        let mut all = self.values.write().unwrap_or_else(|e| e.into_inner());
        all.0 += 1;
        let id = all.0;
        all.1.insert(id, v);
        id
    }
    pub(crate) fn drop_values(&self, id: u64) {
        self.values.write().unwrap_or_else(|e| e.into_inner()).1.remove(&id);
    }
    /// Which value the row with this key has; NULL: none that was run.
    pub(crate) fn value_of(&self, id: &Value, key: &[Value]) -> Value {
        let all = self.values.read().unwrap_or_else(|e| e.into_inner());
        let of = id.as_i128().and_then(|id| all.1.get(&(id as u64)));
        of.and_then(|v| v.get(&crate::value::row_encode(key))).map_or(Value::Null, |&n| Value::Int(n.into()))
    }
    /// What LAST_INSERT_ID(n) said in this statement: the session's from now on.
    pub fn last_id(&self) -> Option<u64> {
        self.kept().last_id
    }
    /// What LAST_INSERT_ID() is after the statement, if it changes it, also
    /// when it failed: MySQL keeps it then.
    pub fn id_after(&self) -> Option<u64> {
        let k = self.kept();
        Some(k.made_id).filter(|i| *i > 0).or(k.last_id)
    }
    /// What a statement said that failed on another thread, for its answer.
    pub fn pass_on(&self, to: &Extra) {
        let said = std::mem::take(&mut *self.kept());
        *to.kept() = said;
    }
    pub(crate) fn inserted(&self, made: u64) {
        let mut k = self.kept();
        if k.made_id == 0 {
            k.made_id = made;
        }
    }
    pub(crate) fn ids(&self) -> crate::autoinc::Ids {
        self.kept().ids
    }
    pub(crate) fn keep_ids(&self, ids: crate::autoinc::Ids) {
        self.kept().ids = ids;
    }
    /// The id SET insert_id gives, once a statement; 0: none.
    pub(crate) fn insert_id(&self) -> u64 {
        if self.rare.insert_id == 0 || std::mem::replace(&mut self.kept().id_used, true) { 0 } else { self.rare.insert_id }
    }
    /// An error once nobody waits for the answer any more.
    #[inline]
    pub fn go_on(&self) -> Result<(), String> {
        if self.stop.is_none() && self.due.is_none() {
            return Ok(());
        }
        self.check_limits()
    }

    #[inline(never)]
    fn check_limits(&self) -> Result<(), String> {
        if self.stop.as_ref().is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err("Query execution was interrupted".into());
        }
        if self.due.is_some_and(|d| std::time::Instant::now() >= d) {
            return Err("Query execution was interrupted, maximum statement execution time exceeded".into());
        }
        Ok(())
    }
    /// The session's settings.
    pub fn session(&mut self, s: &crate::exec::Session) {
        self.cipher = crate::session::cipher(s.modes);
        self.concat_max = s.concat_max;
        self.rare = s.rare;
        self.quiet_division = s.modes & crate::session::DIVIDE_BY_ZERO != 0;
    }
    pub fn warn(&self, code: u16, text: impl Into<String>) {
        self.kept().add(crate::warn::Level::Warning, code, text.into());
    }
    /// What a quiet try (query::ahead_quietly) must not leave behind.
    pub(crate) fn hushed(&self) -> (Option<String>, std::collections::HashSet<(u16, String)>) {
        let k = self.kept();
        (k.truncated.clone(), k.said_ahead.clone())
    }
    pub(crate) fn unhush(&self, (truncated, said): (Option<String>, std::collections::HashSet<(u16, String)>)) {
        let mut k = self.kept();
        (k.truncated, k.said_ahead) = (truncated, said);
    }
    pub(crate) fn has_truncated(&self) -> bool {
        self.kept().truncated.is_some()
    }
    /// The first 1292 said since the last time this was asked.
    pub(crate) fn take_truncated(&self) -> Option<String> {
        self.kept().truncated.take()
    }
    pub fn note(&self, code: u16, text: impl Into<String>) {
        self.kept().warned.add(crate::warn::Level::Note, code, text);
    }
    /// Is this the statement's first NULL for the column?
    pub(crate) fn first_null(&self, column: &str) -> bool {
        let mut k = self.kept();
        let first = !k.nulls.iter().any(|n| n == column);
        if first {
            k.nulls.push(column.to_string());
        }
        first
    }
    /// What the statement warned of so far (once).
    pub fn warned(&self) -> crate::warn::Warned {
        let mut kept = self.kept();
        let mut w = std::mem::take(&mut kept.warned);
        if kept.views {
            w.list.iter_mut().for_each(crate::warn::without_value);
        }
        w
    }
    pub(crate) fn through_views(&self, s: &crate::exec::Session) {
        if s.access.as_ref().is_some_and(|a| !a.admin) {
            self.kept().views = true;
        }
    }
    pub(crate) fn warn_at(&self, level: crate::warn::Level, code: u16, text: impl Into<String>) {
        self.kept().add(level, code, text.into());
    }
    /// A warning of a value worked out ahead: once for the statement.
    pub(crate) fn warn_ahead(&self, w: crate::warn::Warning) {
        let mut k = self.kept();
        if k.said_ahead.insert((w.code, w.text.clone())) {
            k.add(w.level, w.code, w.text);
        }
    }
    /// What `warned` took, back.
    pub fn put_warned(&self, w: crate::warn::Warned) {
        self.kept().warned = w;
    }
    /// Is another order to be looked for, for this join? A subquery runs for
    /// each row outside: after every look in vain twice as many runs go by.
    pub(crate) fn look(&self, join: u64) -> bool {
        match self.kept().in_vain.get_mut(&join) {
            Some((_, wait)) if *wait > 0 => {
                *wait -= 1;
                false
            }
            _ => true,
        }
    }
    pub(crate) fn looked(&self, join: u64, found: bool) {
        let mut k = self.kept();
        if found {
            k.in_vain.remove(&join);
        } else {
            let (times, wait) = k.in_vain.entry(join).or_default();
            *wait = (1 << (*times).min(40)) - 1;
            *times += 1;
        }
    }
    /// For a statement that begins: nothing remembered yet.
    pub fn begin(&mut self, s: &crate::exec::Session) {
        self.session(s);
        self.kept = Arc::default();
        if self.serial != 0 {
            self.serial = next_serial();
        }
    }
    /// What it warned of so far, to go back to where a plan is given up and
    /// all is read again.
    pub(crate) fn warned_yet(&self) -> crate::warn::Warned {
        self.kept().warned.clone()
    }
    /// The last warning told was a CHECK refusing a row (IGNORE): MySQL
    /// does not count that row.
    pub(crate) fn last_refused_by_check(&self) -> bool {
        self.kept().warned.list.last().is_some_and(|w| crate::checks::is_violation(&w.text))
    }
    /// How many warnings were told so far.
    pub(crate) fn told(&self) -> usize {
        self.kept().warned.list.len()
    }
    pub(crate) fn go_back(&self, to: crate::warn::Warned) {
        self.kept().warned = to;
    }
    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// MySQL's generator (my_rnd) for RAND(seed).
#[derive(Clone, Copy)]
struct Seeded(u64, u64);

const RAND_MAX: u64 = 0x3FFF_FFFF;

impl Seeded {
    fn new(seed: &Value) -> Seeded {
        let n = bits(seed).unwrap_or(0) as u32;
        Seeded(u64::from(n.wrapping_mul(0x10001).wrapping_add(55_555_555)) % RAND_MAX, u64::from(n.wrapping_mul(0x1000_0001)) % RAND_MAX)
    }
    fn next(&mut self) -> f64 {
        self.0 = (self.0 * 3 + self.1) % RAND_MAX;
        self.1 = (self.0 + self.1 + 33) % RAND_MAX;
        self.0 as f64 / RAND_MAX as f64
    }
}

/// Names only the parser gives: CHAR(... USING charset) with the charset
/// first, and a LAST_INSERT_ID() that follows a LAST_INSERT_ID(n).
pub const CHAR_USING: &str = "char using";
pub const SAME_ID: &str = "same id";
/// How JSON_VALUE's ERROR ON EMPTY and ERROR ON ERROR reach it.
pub const ERROR: &str = "\u{1}error";

/// Do two calls with the same arguments differ? Then it is called once for
/// each row, in order, by one thread.
pub fn varies(name: &str) -> bool {
    matches!(name, "rand" | "uuid" | "uuid_short" | "random_bytes" | "sleep" | "last_insert_id" | SAME_ID) || crate::functions::varies(name)
}

const ANY: u8 = u8::MAX;

/// Each function and its least and most arguments. Those that MySQL's
/// grammar names (a wrong count is a syntax error) are in `GRAMMAR`.
#[rustfmt::skip]
const NATIVE: &[(&str, u8, u8)] = &[
    ("abs", 1, 1), ("acos", 1, 1), ("adddate", 2, 3), ("addtime", 2, 2), ("aes_decrypt", 2, 6), ("aes_encrypt", 2, 6), ("any_value", 1, 1), ("ascii", 1, 1), ("asin", 1, 1), ("atan", 1, 2), ("atan2", 1, 2), ("avg", 1, ANY),
    ("benchmark", 2, 2), ("bin", 1, 1), ("bin_to_uuid", 1, 2), ("bit_and", 1, 1), ("bit_count", 1, 1), ("bit_length", 1, 1), ("bit_or", 1, 1), ("bit_xor", 1, 1),
    ("ceil", 1, 1), ("ceiling", 1, 1), ("char", 1, ANY), ("char_length", 1, 1), ("charset", 1, 1), ("coercibility", 1, 1), ("compress", 1, 1), ("collation", 1, 1), ("character_length", 1, 1), ("coalesce", 1, ANY), ("concat", 1, ANY), ("concat_ws", 2, ANY), ("connection_id", 0, 0), ("conv", 3, 3), ("convert_tz", 3, 3), ("cos", 1, 1), ("cot", 1, 1),
    ("count", 1, ANY), ("crc32", 1, 1), ("cume_dist", 0, 0), ("curdate", 0, 0), ("current_date", 0, 0), ("current_role", 0, 0), ("current_time", 0, 1), ("current_timestamp", 0, 1), ("current_user", 0, 0), ("curtime", 0, 1),
    ("database", 0, 0), ("date", 1, 1), ("date_add", 2, 3), ("date_format", 2, 2), ("date_sub", 2, 3), ("datediff", 2, 2), ("day", 1, 1), ("default", 1, 2), ("dayname", 1, 1), ("dayofmonth", 1, 1), ("dayofweek", 1, 1), ("dayofyear", 1, 1), ("degrees", 1, 1), ("dense_rank", 0, 0),
    ("elt", 2, ANY), ("exp", 1, 1), ("export_set", 3, 5), ("extract", 1, 2), ("field", 2, ANY), ("find_in_set", 2, 2), ("first_value", 1, 1), ("floor", 1, 1), ("format", 2, 3), ("format_bytes", 1, 1), ("format_pico_time", 1, 1), ("found_rows", 0, 0),
    ("from_base64", 1, 1), ("from_days", 1, 1), ("from_unixtime", 1, 2), ("get_format", 2, 2), ("get_lock", 2, 2), ("greatest", 2, ANY), ("group_concat", 1, ANY), ("grouping", 1, ANY), ("hex", 1, 1), ("hour", 1, 1),
    ("if", 3, 3), ("ifnull", 2, 2), ("inet_aton", 1, 1), ("inet_ntoa", 1, 1), ("inet6_aton", 1, 1), ("inet6_ntoa", 1, 1), ("insert", 4, 4), ("instr", 2, 2), ("interval", 2, ANY), ("is_free_lock", 1, 1), ("is_ipv4", 1, 1), ("is_ipv4_compat", 1, 1),
    ("is_ipv4_mapped", 1, 1), ("is_ipv6", 1, 1), ("is_used_lock", 1, 1), ("is_uuid", 1, 1), ("isnull", 1, 1),
    ("json_array", 0, ANY), ("json_array_append", 3, ANY), ("json_array_insert", 3, ANY), ("json_arrayagg", 1, 1), ("json_contains", 2, 3), ("json_contains_path", 3, ANY), ("json_depth", 1, 1), ("json_extract", 2, ANY), ("json_insert", 3, ANY),
    ("json_keys", 1, 2), ("json_length", 1, 2), ("json_merge", 2, ANY), ("json_merge_patch", 2, ANY), ("json_merge_preserve", 2, ANY), ("json_object", 0, ANY), ("json_objectagg", 2, 2), ("json_overlaps", 2, 2), ("json_pretty", 1, 1),
    ("json_quote", 1, 1), ("json_remove", 2, ANY), ("json_replace", 3, ANY), ("json_search", 3, ANY), ("json_set", 3, ANY), ("json_storage_free", 1, 1), ("json_storage_size", 1, 1), ("json_type", 1, 1), ("json_unquote", 1, 1), ("json_valid", 1, 1),
    ("json_value", 2, ANY), ("lag", 1, 3), ("last_day", 1, 1), ("last_insert_id", 0, 1), ("last_value", 1, 1), ("lcase", 1, 1), ("lead", 1, 3), ("least", 2, ANY), ("left", 2, 2), ("length", 1, 1), ("ln", 1, 1), ("localtime", 0, 1), ("localtimestamp", 0, 1),
    ("locate", 2, 3), ("log", 1, 2), ("log10", 1, 1), ("log2", 1, 1), ("lower", 1, 1), ("lpad", 3, 3), ("ltrim", 1, 1), ("make_set", 2, ANY), ("makedate", 2, 2), ("maketime", 3, 3), ("max", 1, ANY), ("md5", 1, 1), ("microsecond", 1, 1), ("mid", 2, 3),
    ("min", 1, ANY), ("minute", 1, 1), ("mod", 2, 2), ("month", 1, 1), ("monthname", 1, 1), ("name_const", 2, 2), ("now", 0, 1), ("nth_value", 2, 2), ("ntile", 1, 1), ("nullif", 2, 2), ("oct", 1, 1), ("octet_length", 1, 1), ("ord", 1, 1), ("percent_rank", 0, 0),
    ("period_add", 2, 2), ("period_diff", 2, 2), ("pi", 0, 0), ("position", 2, 2), ("pow", 2, 2), ("power", 2, 2), ("quarter", 1, 1), ("quote", 1, 1), ("radians", 1, 1), ("rand", 0, 1), ("random_bytes", 1, 1), ("rank", 0, 0), ("regexp_instr", 2, 6),
    ("regexp_like", 2, 3), ("regexp_replace", 3, 6), ("regexp_substr", 2, 5), ("release_all_locks", 0, 0), ("release_lock", 1, 1), ("repeat", 2, 2), ("replace", 3, 3), ("reverse", 1, 1), ("right", 2, 2), ("round", 1, 2), ("row_count", 0, 0), ("row_number", 0, 0),
    ("rpad", 3, 3), ("rtrim", 1, 1), ("schema", 0, 0), ("sec_to_time", 1, 1), ("second", 1, 1), ("session", 1, 1), ("session_user", 0, 0), ("sha", 1, 1), ("sha1", 1, 1), ("sha2", 2, 2), ("sign", 1, 1), ("sin", 1, 1), ("sleep", 1, 1), ("soundex", 1, 1), ("space", 1, 1), ("sqrt", 1, 1),
    ("starts_with", 2, 2), ("std", 1, ANY), ("stddev", 1, ANY), ("stddev_pop", 1, ANY), ("stddev_samp", 1, ANY), ("str_to_date", 2, 2), ("strcmp", 2, 2), ("subdate", 2, 3), ("substr", 2, 3), ("substring", 2, 3), ("substring_index", 3, 3), ("subtime", 2, 2), ("sum", 1, ANY), ("sysdate", 0, 1),
    ("system_user", 0, 0), ("tan", 1, 1), ("time", 1, 1), ("time_format", 2, 2), ("time_to_sec", 1, 1), ("timediff", 2, 2), ("timestamp", 1, 2), ("timestampadd", 3, 3), ("timestampdiff", 3, 3), ("to_base64", 1, 1), ("to_days", 1, 1), ("to_seconds", 1, 1),
    ("trim", 1, 3), ("truncate", 2, 2), ("ucase", 1, 1), ("uncompress", 1, 1), ("uncompressed_length", 1, 1), ("unhex", 1, 1), ("unix_timestamp", 0, 1), ("upper", 1, 1), ("user", 0, 0), ("utc_date", 0, 0), ("utc_time", 0, 1), ("utc_timestamp", 0, 1),
    ("uuid", 0, 0), ("uuid_short", 0, 0), ("uuid_to_bin", 1, 2), ("validate_password_strength", 1, 1), ("values", 1, 1), ("var_pop", 1, ANY), ("var_samp", 1, ANY), ("variance", 1, ANY), ("version", 0, 0), ("week", 1, 2), ("weekday", 1, 1), ("weekofyear", 1, 1), ("year", 1, 1), ("yearweek", 1, 2),
];

/// Those whose call the grammar spells out: MySQL's error for a wrong
/// number of arguments is that of the syntax.
const GRAMMAR: &[&str] = &["row_number", "rank", "dense_rank", "percent_rank", "cume_dist", "ntile", "lag", "lead", "first_value", "last_value", "nth_value", 
    "adddate", "ascii", "avg", "bit_and", "bit_or", "bit_xor", "char", "coalesce", "count", "curdate", "current_date", "current_time", "current_timestamp", "current_user", "curtime", "database", "date", "date_add", "date_sub", "day", "extract",
    "format", "get_format", "group_concat", "grouping", "hour", "if", "insert", "interval", "json_arrayagg", "json_objectagg", "json_value", "left", "localtime", "localtimestamp", "max", "microsecond", "mid", "min", "minute", "mod", "month",
    "now", "position", "quarter", "repeat", "replace", "reverse", "right", "row_count", "schema", "second", "session_user", "std", "stddev", "stddev_pop", "stddev_samp", "subdate", "substr", "substring", "sum", "sysdate", "system_user",
    "time", "timestamp", "timestampadd", "timestampdiff", "trim", "truncate", "user", "utc_date", "utc_time", "utc_timestamp", "values", "var_pop", "var_samp", "variance", "week", "year",
];

/// Functions MySQL has and nadb has not (all of ST_... and MBR... too).
#[rustfmt::skip]
const MISSING: &[&str] = &[
    "asymmetric_decrypt", "asymmetric_derive", "asymmetric_encrypt", "asymmetric_sign", "asymmetric_verify", "can_access_column", "can_access_database", "can_access_table", "can_access_user", "can_access_view",
    "create_asymmetric_priv_key", "create_asymmetric_pub_key", "create_dh_parameters", "create_digest", "extractvalue", "geomcollection", "geometrycollection", "get_dd_column_privileges", "get_dd_create_options", "get_dd_index_sub_part_length",
    "gtid_subset", "gtid_subtract", "icu_version", "json_schema_valid", "json_schema_validation_report", "json_table", "linestring", "load_file", "master_pos_wait", "match", "multilinestring", "multipoint", "multipolygon", "point", "polygon",
    "ps_current_thread_id", "ps_thread_id", "roles_graphml", "source_pos_wait", "statement_digest", "statement_digest_text", "updatexml", "wait_for_executed_gtid_set", "wait_until_sql_thread_after_gtids", "weight_string",
];

/// Why a call is refused before anything runs, if it is: an unknown name,
/// or not the number of arguments it takes.
pub fn refused(name: &str, args: usize) -> Option<String> {
    let Some((_, least, most)) = NATIVE.iter().find(|(n, ..)| *n == name) else { return unknown(name) };
    if args >= usize::from(*least) && (*most == ANY || args <= usize::from(*most)) {
        return None;
    }
    Some(if GRAMMAR.contains(&name) { format!("You have an error in your SQL syntax: wrong number of arguments of {}", name.to_uppercase()) } else { format!("Incorrect parameter count in the call to native function '{}'", name.to_uppercase()) })
}

/// Why there is no such function here. (Names with a space, `collate` and
/// `row` are the parser's own.)
pub fn unknown(name: &str) -> Option<String> {
    if NATIVE.iter().any(|(n, ..)| *n == name) || name.contains([' ', '\u{1}']) || matches!(name, "collate" | "row") {
        return None;
    }
    let missing = MISSING.contains(&name) || name.starts_with("st_") || name.starts_with("mbr");
    Some(if missing { format!("function {}() is not supported yet", name.to_uppercase()) } else { format!("FUNCTION {} does not exist", name) })
}

/// The type of those that give bytes, not text.
pub fn bytes_kind(name: &str) -> Option<Kind> {
    match name {
        "inet6_aton" | "uuid_to_bin" => Some(Kind::Bytes { max: Some(16), fixed: false }),
        "aes_encrypt" | "aes_decrypt" | "random_bytes" | "compress" | "uncompress" | "char" | "unhex" | "from_base64" => Some(Kind::Bytes { max: None, fixed: false }),
        _ => None,
    }
}

/// The type of what a function gives, where its arguments do not matter.
pub fn kind(name: &str) -> Option<Kind> {
    Some(match name {
        "acos" | "asin" | "atan" | "atan2" | "cos" | "cot" | "degrees" | "radians" | "sin" | "tan" => Kind::Float { single: false, unsigned: false },
        "benchmark" | "bit_count" | "bit_length" | "grouping" | "interval" | "is_ipv4" | "is_ipv4_compat" | "is_ipv4_mapped" | "is_ipv6" | "is_uuid" | "json_storage_free" | "json_storage_size" | "ord" | "period_add" | "period_diff" | "sleep" | "to_seconds"
        | "uncompressed_length" | "validate_password_strength" => Kind::Int { bits: 64, unsigned: false },
        _ if unsigned(name) => Kind::Int { bits: 64, unsigned: true },
        _ => return None,
    })
}

/// Is what it gives a BIGINT UNSIGNED?
pub fn unsigned(name: &str) -> bool {
    matches!(name, "inet_aton" | "uuid_short" | "last_insert_id" | SAME_ID | "crc32" | "bit_and" | "bit_or" | "bit_xor")
}

/// Is argument `i` of a function a number: Some(true) for an integer,
/// Some(false) for any, None for another thing? (For a date written there:
/// MySQL takes the number it is, not the digits its text begins with.)
pub(crate) fn number_wanted(name: &str, i: usize) -> Option<bool> {
    let whole = match name {
        "bit_and" | "bit_or" | "bit_xor" | "bit_count" | "from_days" | "inet_ntoa" | "make_set" | "elt" | "space" | "rand" | "benchmark" => i == 0,
        "char" => true,
        "left" | "right" | "repeat" | "lpad" | "rpad" | "week" | "yearweek" | "format" => i == 1,
        "substr" | "substring" | "mid" | "insert" => i == 1 || i == 2,
        "locate" | "substring_index" => i == 2,
        "export_set" => i == 0 || i == 4,
        "makedate" | "period_add" | "period_diff" => true,
        "maketime" => i < 2,
        _ => false,
    };
    let any = match name {
        "sin" | "cos" | "tan" | "cot" | "asin" | "acos" | "atan" | "atan2" | "degrees" | "radians" | "from_unixtime" | "sleep" | "format" => i < 2,
        "maketime" => i == 2,
        "interval" => true,
        _ => false,
    };
    if whole { Some(true) } else { any.then_some(false) }
}

/// Is argument `i` an integer that the function itself does not read from a
/// text? (BIT_COUNT, CHAR and the like do.)
pub(crate) fn is_count(name: &str, i: usize) -> bool {
    match name {
        "round" | "truncate" => i == 1,
        "left" | "right" | "repeat" | "lpad" | "rpad" | "week" | "yearweek" | "format" | "substr" | "substring" | "mid" | "insert" | "locate" | "substring_index" | "makedate" | "maketime" | "from_days" | "space" => number_wanted(name, i) == Some(true),
        _ => false,
    }
}

/// A value where MySQL wants an integer (val_int), as its 64 bits: of a
/// text the digits it begins with, of bytes the number they are.
pub fn bits(v: &Value) -> Option<u64> {
    let signed = |v: i128| v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64 as u64;
    Some(match v {
        Value::Null => return None,
        Value::UInt(u) => *u,
        Value::Int(i) => *i as u64,
        Value::Bytes(b) => b[b.len().saturating_sub(8)..].iter().fold(0, |n, x| n << 8 | u64::from(*x)),
        Value::Text(t) => digits(t),
        Value::Json(t) => return bits(&crate::jsonfn::as_number(t)),
        v => signed(v.as_i128().unwrap_or(0)),
    })
}

fn digits(t: &str) -> u64 {
    let t = t.trim_start();
    let (neg, d) = t.strip_prefix('-').map_or((false, t.strip_prefix('+').unwrap_or(t)), |d| (true, d));
    let n = d.bytes().take_while(u8::is_ascii_digit).try_fold(0u64, |n, c| n.checked_mul(10)?.checked_add(u64::from(c - b'0')));
    match (neg, n) {
        (false, n) => n.unwrap_or(u64::MAX),
        (true, n) => n.filter(|n| *n <= 1 << 63).unwrap_or(1 << 63).wrapping_neg(),
    }
}

fn int(v: &Value) -> Option<i64> {
    bits(v).map(|b| b as i64)
}

fn bytes(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::Bytes(b) => Some(b.clone()),
        v => v.to_text().map(String::into_bytes),
    }
}

/// A text or, made of bytes, bytes.
fn like(binary: bool, b: Vec<u8>) -> Value {
    if binary { Value::Bytes(b) } else { Value::Text(String::from_utf8_lossy(&b).into_owned()) }
}

/// A bitwise operator. `hex` tells which sides are literals (0x0F), which
/// are numbers here as long as the other side is no binary string.
pub fn bitwise(op: &str, x: &Value, y: &Value, literal: (bool, bool)) -> Result<Value, String> {
    if x.is_null() || y.is_null() {
        return Ok(Value::Null);
    }
    let shift = matches!(op, "<<" | ">>");
    let both = matches!((x, y), (Value::Bytes(_), Value::Bytes(_))) && !(literal.0 && literal.1);
    match (x, y) {
        (Value::Bytes(a), Value::Bytes(b)) if both && !shift => bytewise(op, a, b).map(Value::Bytes),
        (Value::Bytes(a), n) if shift && !literal.0 => Ok(Value::Bytes(shifted(op == "<<", a, bits(n).unwrap_or(0)))),
        _ => {
            // (Bytes that are no literal count as the digits they begin with.)
            let number = |v: &Value, literal: bool| match v {
                Value::Bytes(b) if !literal => digits(&String::from_utf8_lossy(b)),
                v => bits(v).unwrap_or(0),
            };
            let (p, q) = (number(x, literal.0), number(y, literal.1));
            let by = u32::try_from(q).unwrap_or(u32::MAX);
            Ok(Value::UInt(match op {
                "|" => p | q,
                "&" => p & q,
                "^" => p ^ q,
                "<<" => p.checked_shl(by).unwrap_or(0),
                _ => p.checked_shr(by).unwrap_or(0),
            }))
        }
    }
}

pub fn bytewise(op: &str, a: &[u8], b: &[u8]) -> Result<Vec<u8>, String> {
    if a.len() != b.len() {
        return Err("Binary operands of bitwise operators must be of equal length".into());
    }
    Ok(a.iter()
        .zip(b)
        .map(|(x, y)| match op {
            "|" => x | y,
            "&" => x & y,
            _ => x ^ y,
        })
        .collect())
}

fn shifted(left: bool, a: &[u8], by: u64) -> Vec<u8> {
    let n = a.len();
    let whole = usize::try_from(by / 8).unwrap_or(usize::MAX);
    let part = (by % 8) as u32;
    let at = |i: Option<usize>| i.and_then(|i| a.get(i)).copied().unwrap_or(0);
    (0..n)
        .map(|i| {
            if left {
                let j = i.checked_add(whole);
                (u16::from(at(j)) << part) as u8 | (u16::from(at(j.and_then(|j| j.checked_add(1)))) >> (8 - part)) as u8
            } else {
                let j = i.checked_sub(whole);
                (u16::from(at(j)) >> part) as u8 | (u16::from(at(j.and_then(|j| j.checked_sub(1)))) << (8 - part)) as u8
            }
        })
        .collect()
}

/// The four-byte little-endian length is outside the zlib stream. MySQL
/// protects a trailing space from CHAR padding by adding a period.
fn compress(input: &[u8], ctx: &Ctx) -> Result<Value, String> {
    use miniz_oxide::deflate::core::{compress_to_output, create_comp_flags_from_zip_params, CompressorOxide, TDEFLFlush, TDEFLStatus};
    if input.len() > crate::packet::MAX {
        return Ok(crate::packet::overflow(ctx, "compress"));
    }
    crate::fulltext::defer_to_worker();
    // Level 6 with a zlib header and Adler-32 trailer. The batch carries
    // the resulting bytes, never a request for a replica to recompress.
    let mut encoder = CompressorOxide::new(create_comp_flags_from_zip_params(6, 15, 0));
    let room = crate::query::Charge::default();
    let mut dest = (input.len() as u32).to_le_bytes().to_vec();
    let mut error = Ok(());
    let (status, used) = compress_to_output(&mut encoder, input, TDEFLFlush::Finish, |chunk| {
        let needed = dest.len() + chunk.len() + 1;
        if needed > crate::packet::MAX + 1 {
            return false;
        }
        error = ctx.more.go_on();
        if error.is_ok() && needed > dest.capacity() {
            let size = needed.max(dest.capacity() * 2).min(crate::packet::MAX + 1);
            error = room.add(size - dest.capacity());
            if error.is_ok() {
                dest.reserve_exact(size - dest.len());
            }
        }
        if error.is_err() {
            return false;
        }
        dest.extend_from_slice(chunk);
        true
    });
    error?;
    if status == TDEFLStatus::PutBufFailed {
        return Ok(crate::packet::overflow(ctx, "compress"));
    }
    if status != TDEFLStatus::Done || used != input.len() {
        return Err("ZLIB: Compression failed".into());
    }
    if dest.last() == Some(&b' ') {
        dest.push(b'.');
    }
    if dest.len() > crate::packet::MAX {
        return Ok(crate::packet::overflow(ctx, "compress"));
    }
    Ok(Value::Bytes(dest))
}

/// One of the functions here; None for any other name.
pub fn func(name: &str, a: &[Value], ctx: &mut Ctx) -> Option<Result<Value, String>> {
    let null = Value::Null;
    let arg = |i: usize| a.get(i).unwrap_or(&null);
    let text = |i: usize| arg(i).to_text();
    let flag = |b: Option<bool>| b.map_or(Value::Null, |b| Value::Int(i64::from(b)));
    let made = |t: Option<String>| t.map_or(Value::Null, Value::Text);
    let whole = |n: Option<i64>| n.map_or(Value::Null, Value::Int);
    let blob = |b: Option<Vec<u8>>| b.map_or(Value::Null, Value::Bytes);
    Some(Ok(match name {
        // (An aggregate takes it from the first row of the group.)
        "any_value" => arg(0).clone(),
        "name_const" => arg(1).clone(),
        "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "atan2" | "cot" | "degrees" | "radians" => return Some(angle(name, a)),
        "rand" => {
            if a.is_empty() {
                return None;
            }
            // (Its place in the statement: a seed that is the same for all rows.)
            Value::Float(match a.get(1).and_then(bits) {
                Some(site) => ctx.more.kept().seeded.entry(site).or_insert_with(|| Seeded::new(arg(0))).next(),
                None => Seeded::new(arg(0)).next(),
            })
        }
        "last_insert_id" => {
            let n = bits(arg(0));
            ctx.more.kept().last_id = Some(n.unwrap_or(0));
            n.map_or(Value::Null, Value::UInt)
        }
        SAME_ID => ctx.more.last_id().map_or_else(|| arg(0).clone(), Value::UInt),
        "current_role" => Value::Text("NONE".into()),
        "bit_count" => whole(match arg(0) {
            Value::Bytes(b) => Some(b.iter().map(|x| i64::from(x.count_ones())).sum()),
            v => bits(v).map(|n| i64::from(n.count_ones())),
        }),
        "bit_length" => whole(bytes(arg(0)).map(|b| b.len() as i64 * 8)),
        "crc32" => bytes(arg(0)).map_or(Value::Null, |b| Value::UInt(u64::from(crate::eval::crc32(&b)))),
        "ord" => whole(match arg(0) {
            Value::Bytes(b) => Some(b.first().map_or(0, |x| i64::from(*x))),
            v => v.to_text().map(|t| t.chars().next().map_or(0, |c| c.encode_utf8(&mut [0; 4]).bytes().fold(0, |n, b| n << 8 | i64::from(b)))),
        }),
        "char" => Value::Bytes(chars(a)),
        CHAR_USING => return Some(in_charset(&text(0).unwrap_or_default(), chars(&a[1..]))),
        "quote" => match arg(0) {
            Value::Null => Value::Text("NULL".into()),
            v => {
                let data = bytes(v).unwrap_or_default();
                let escapes = data.iter().filter(|&&b| matches!(b, 0 | 0x1a | b'\'' | b'\\')).count();
                if data.len() + escapes + 2 > crate::packet::MAX {
                    return Some(Ok(crate::packet::overflow(ctx, name)));
                }
                like(matches!(v, Value::Bytes(_)), quoted(&data))
            }
        },
        "soundex" => made(text(0).map(|t| soundex(&t))),
        "make_set" => match bits(arg(0)) {
            Some(n) if a.len() > 1 => {
                let of: Vec<&Value> = a[1..].iter().enumerate().filter(|(i, v)| *i < 64 && n >> i & 1 == 1 && !v.is_null()).map(|(_, v)| v).collect();
                if crate::packet::joined(of.iter().copied(), 1, false) > crate::packet::MAX {
                    return Some(Ok(crate::packet::overflow(ctx, name)));
                }
                like(a[1..].iter().any(|v| matches!(v, Value::Bytes(_))), of.iter().filter_map(|v| bytes(v)).collect::<Vec<_>>().join(&b','))
            }
            _ => Value::Null,
        },
        "export_set" => {
            if a.iter().any(Value::is_null) {
                return Some(Ok(Value::Null));
            }
            let (n, sep) = (bits(arg(0)).unwrap_or(0), if a.len() > 3 { bytes(arg(3)).unwrap_or_default() } else { b",".to_vec() });
            let (on, off) = (bytes(arg(1)).unwrap_or_default(), bytes(arg(2)).unwrap_or_default());
            let many = a.get(4).and_then(int).filter(|n| (0..=64).contains(n)).unwrap_or(64);
            let parts: Vec<&[u8]> = (0..many).map(|i| if n >> i & 1 == 1 { &on[..] } else { &off[..] }).collect();
            if parts.iter().map(|p| p.len()).sum::<usize>() + sep.len() * parts.len().saturating_sub(1) > crate::packet::MAX {
                return Some(Ok(crate::packet::overflow(ctx, name)));
            }
            like(a[1..].iter().take(3).any(|v| matches!(v, Value::Bytes(_))), parts.join(&sep[..]))
        }
        "interval" => {
            let number = |v: &Value| match v {
                Value::Text(t) => leading_number(t),
                Value::Bytes(_) => Value::UInt(bits(v).unwrap_or(0)),
                v => v.clone(),
            };
            let x = number(arg(0));
            if x.is_null() {
                return Some(Ok(Value::Int(-1)));
            }
            if a.len() < 2 {
                return Some(Err(wrong_count(name)));
            }
            let less = |v: &Value| compare(&x, &number(v)) == Some(std::cmp::Ordering::Less);
            Value::Int(a[1..].iter().position(less).unwrap_or(a.len() - 1) as i64)
        }
        "period_add" | "period_diff" => return Some(period(name, a)),
        "inet_aton" => text(0).and_then(|t| inet_aton(&t)).map_or(Value::Null, Value::UInt),
        "inet_ntoa" => made(int(arg(0)).and_then(|n| u32::try_from(n).ok()).map(|n| std::net::Ipv4Addr::from(n).to_string())),
        "inet6_aton" => blob(text(0).filter(|_| !matches!(arg(0), Value::Bytes(_))).and_then(|t| ipv4(&t).map(|b| b.to_vec()).or_else(|| ipv6(&t).map(|b| b.to_vec())))),
        "inet6_ntoa" => made(match arg(0) {
            Value::Bytes(b) if b.len() == 4 => Some(b.iter().map(u8::to_string).collect::<Vec<_>>().join(".")),
            Value::Bytes(b) => <[u8; 16]>::try_from(&b[..]).ok().map(|b| ipv6_text(&b)),
            _ => None,
        }),
        "is_ipv4" => flag(text(0).map(|t| ipv4(&t).is_some())),
        "is_ipv6" => flag(text(0).map(|t| ipv6(&t).is_some())),
        "is_ipv4_compat" | "is_ipv4_mapped" => flag((!arg(0).is_null()).then(|| match arg(0) {
            Value::Bytes(b) if b.len() == 16 && b[..10].iter().all(|x| *x == 0) => {
                let last = u32::from_be_bytes([b[12], b[13], b[14], b[15]]);
                if name == "is_ipv4_mapped" { b[10..12] == [255, 255] } else { b[10..12] == [0, 0] && last > 1 }
            }
            _ => false,
        })),
        "is_uuid" => flag(text(0).map(|t| uuid(&t).is_some())),
        "uuid_to_bin" => match text(0) {
            None => Value::Null,
            Some(t) => match uuid(&t) {
                None => return Some(Err(format!("Incorrect string value: '{}' for function uuid_to_bin", t))),
                Some(b) if bits(arg(1)).unwrap_or(0) == 0 => Value::Bytes(b.to_vec()),
                Some(b) => Value::Bytes([&b[6..8], &b[4..6], &b[..4], &b[8..]].concat()),
            },
        },
        "bin_to_uuid" => match bytes(arg(0)) {
            None => Value::Null,
            Some(b) if b.len() != 16 => return Some(Err(format!("Incorrect string value: '{}' for function bin_to_uuid", String::from_utf8_lossy(&b)))),
            Some(b) => {
                let b = if bits(arg(1)).unwrap_or(0) == 0 { b } else { [&b[4..8], &b[2..4], &b[..2], &b[8..]].concat() };
                let h = crate::hashfn::hex(&b);
                Value::Text([&h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]].join("-"))
            }
        },
        "uuid_short" => Value::UInt(uuid_short()),
        "random_bytes" => match int(arg(0)) {
            None => Value::Null,
            Some(n @ 1..=1024) => {
                use std::io::Read;
                let mut b = vec![0u8; n as usize];
                if let Err(e) = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)) {
                    return Some(Err(format!("no random bytes: {}", e)));
                }
                Value::Bytes(b)
            }
            Some(_) => return Some(Err("length value is out of range in 'random_bytes'".into())),
        },
        "aes_encrypt" | "aes_decrypt" => return Some(cipher(name, a, ctx.more.cipher)),
        // MySQL without the optional password validation component.
        "validate_password_strength" => whole((!arg(0).is_null()).then_some(0)),
        "compress" => return Some(match bytes(arg(0)) {
            Some(b) if !b.is_empty() => compress(&b, ctx),
            other => Ok(blob(other)),
        }),
        "uncompressed_length" => whole(bytes(arg(0)).map(|b| if b.len() <= 4 { 0 } else { i64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) & 0x3FFF_FFFF) })),
        "uncompress" => {
            let Some(b) = bytes(arg(0)) else { return Some(Ok(Value::Null)) };
            let long = b.get(..4).map_or(0, |l| u32::from_le_bytes([l[0], l[1], l[2], l[3]]) & 0x3FFF_FFFF) as usize;
            if b.is_empty() {
                return Some(Ok(Value::Bytes(b)));
            }
            // (No longer than max_allowed_packet.)
            if b.len() <= 4 {
                ctx.more.warn(1259, "ZLIB: Input data corrupted");
                return Some(Ok(Value::Null));
            }
            if long > crate::packet::MAX {
                ctx.more.warn(1256, format!("Uncompressed data size too large; the maximum size is {} (probably, length of uncompressed data was corrupted)", crate::packet::MAX));
                return Some(Ok(Value::Null));
            }
            // There must be room before a byte of it is made (P229).
            let room = crate::query::Charge::default();
            if let Err(e) = room.add(long) {
                return Some(Err(e));
            }
            let mut full = false;
            let output = crate::inflate::zlib(&b[4..], long, &mut full);
            if output.is_none() {
                if full {
                    ctx.more.warn(1258, "ZLIB: Not enough room in the output buffer (probably, length of uncompressed data was corrupted)");
                } else {
                    ctx.more.warn(1259, "ZLIB: Input data corrupted");
                }
            }
            blob(output)
        }
        "format_bytes" => made(as_float(arg(0)).map(|x| {
            let units = [(60, "EiB"), (50, "PiB"), (40, "TiB"), (30, "GiB"), (20, "MiB"), (10, "KiB")].map(|(p, u)| ((1u64 << p) as f64, u));
            in_units(x, &units, 4, "bytes")
        })),
        "format_pico_time" => made(as_float(arg(0)).map(|x| in_units(x, &[(86_400e12, "d"), (3600e12, "h"), (60e12, "min"), (1e12, "s"), (1e9, "ms"), (1e6, "us"), (1e3, "ns")], 3, "ps"))),
        "get_format" => made(text(1).and_then(|f| {
            let i = ["EUR", "USA", "JIS", "ISO", "INTERNAL"].iter().position(|n| f.eq_ignore_ascii_case(n))?;
            Some(match text(0).as_deref() {
                Some("date") => ["%d.%m.%Y", "%m.%d.%Y", "%Y-%m-%d", "%Y-%m-%d", "%Y%m%d"][i],
                Some("time") => ["%H.%i.%s", "%h:%i:%s %p", "%H:%i:%s", "%H:%i:%s", "%H%i%s"][i],
                _ => ["%Y-%m-%d %H.%i.%s", "%Y-%m-%d %H.%i.%s", "%Y-%m-%d %H:%i:%s", "%Y-%m-%d %H:%i:%s", "%Y%m%d%H%i%s"][i],
            }.to_string())
        })),
        "sleep" if ctx.more.shape => Value::Int(0),
        "sleep" => {
            let Some(pause) = &ctx.more.pause else { return Some(Err(NOT_HERE.replace("{}", "SLEEP()"))) };
            if let Err(e) = ctx.more.go_on() {
                return Some(Err(e));
            }
            match arg(0).is_null().then_some(-1.0).or(as_float(arg(0))) {
                Some(s) if s >= 0.0 => match pause(Duration::try_from_secs_f64(s).unwrap_or(Duration::MAX)) {
                    Ok(()) => Value::Int(0),
                    // (KILL QUERY or max_execution_time: this one says 1, the
                    // next read ends it all; without one the answer is 1.)
                    Err(_) if ctx.more.go_on().is_err() => Value::Int(1),
                    Err(e) => return Some(Err(e)),
                },
                _ => return Some(Err("Incorrect arguments to sleep.".into())),
            }
        }
        _ => return None,
    }))
}

/// A number no statement before had (`Extra::serial`).
pub fn next_serial() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub const NOT_HERE: &str = "{} in a statement that writes is not supported yet (it would hold up every other write)";

/// The sine and its kin; more than a DOUBLE holds is an error.
fn angle(name: &str, a: &[Value]) -> Result<Value, String> {
    if a.is_empty() || a.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let x = as_float(&a[0]).unwrap_or(0.0);
    let r = match name {
        "sin" => x.sin(),
        "cos" => x.cos(),
        "tan" => x.tan(),
        "cot" => 1.0 / x.tan(),
        "asin" | "acos" if !(-1.0..=1.0).contains(&x) => return Ok(Value::Null),
        "asin" => x.asin(),
        "acos" => x.acos(),
        "degrees" => x * (180.0 / std::f64::consts::PI),
        "radians" => x * (std::f64::consts::PI / 180.0),
        _ => match a.get(1) {
            Some(y) => x.atan2(as_float(y).unwrap_or(0.0)),
            None => x.atan(),
        },
    };
    if r.is_finite() { Ok(Value::Float(r)) } else { Err(format!("DOUBLE value is out of range in '{}({})'", name, a[0].to_text().unwrap_or_default())) }
}

/// The bytes of CHAR(n, ...): each number's own, the leading zeros left out.
fn chars(a: &[Value]) -> Vec<u8> {
    let mut o = Vec::new();
    for n in a.iter().filter_map(bits) {
        let b = (n as u32).to_be_bytes();
        o.extend(&b[b.iter().position(|x| *x != 0).unwrap_or(3)..]);
    }
    o
}

/// Bytes read as text of a character set; NULL where they are none.
fn in_charset(name: &str, b: Vec<u8>) -> Result<Value, String> {
    let text = |t: Option<String>| Ok(t.map_or(Value::Null, Value::Text));
    match name.to_ascii_lowercase().as_str() {
        "utf8mb4" => text(String::from_utf8(b).ok()),
        "utf8" | "utf8mb3" => text(String::from_utf8(b).ok().filter(|t| t.chars().all(|c| c.len_utf8() < 4))),
        "binary" => Ok(Value::Bytes(b)),
        "ascii" => text(Some(b.iter().map(|x| if x.is_ascii() { *x as char } else { '?' }).collect())),
        // (Windows-1252, as MySQL's latin1; its five holes stay themselves.)
        "latin1" => {
            const HIGH: [u16; 32] = [
                0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x8D, 0x017D, 0x8F, 0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D,
                0x017E, 0x0178,
            ];
            text(Some(b.iter().map(|x| if (0x80..0xA0).contains(x) { char::from_u32(u32::from(HIGH[usize::from(x - 0x80)])).unwrap_or('?') } else { *x as char }).collect()))
        }
        "armscii8" | "big5" | "cp1250" | "cp1251" | "cp1256" | "cp1257" | "cp850" | "cp852" | "cp866" | "cp932" | "dec8" | "eucjpms" | "euckr" | "gb18030" | "gb2312" | "gbk" | "geostd8" | "greek" | "hebrew" | "hp8" | "keybcs2" | "koi8r" | "koi8u"
        | "latin2" | "latin5" | "latin7" | "macce" | "macroman" | "sjis" | "swe7" | "tis620" | "ucs2" | "ujis" | "utf16" | "utf16le" | "utf32" => Err(format!("CHAR(... USING {}) is not supported yet", name)),
        _ => Err(format!("Unknown character set: '{}'", name)),
    }
}

fn quoted(b: &[u8]) -> Vec<u8> {
    let mut o = vec![b'\''];
    for &c in b {
        match c {
            0 => o.extend(b"\\0"),
            0x1a => o.extend(b"\\Z"),
            b'\'' | b'\\' => o.extend([b'\\', c]),
            c => o.push(c),
        }
    }
    o.push(b'\'');
    o
}

/// The first letter and the digits of the consonants after it, four signs
/// at least (MySQL's is not cut).
fn soundex(t: &str) -> String {
    let digit = |c: char| match c.to_ascii_uppercase() {
        c @ 'A'..='Z' => b"01230120022455012623010202"[c as usize - 'A' as usize] as char,
        _ => '0',
    };
    let mut letters = t.chars().filter(|c| c.is_ascii_alphabetic() || *c >= '\u{C0}');
    let Some(first) = letters.next() else { return String::new() };
    let mut o = String::from(first.to_ascii_uppercase());
    let (mut last, mut n) = (digit(first), 1);
    for d in letters.map(digit) {
        if d != '0' && d != last {
            o.push(d);
            (last, n) = (d, n + 1);
        }
    }
    (n..4).for_each(|_| o.push('0'));
    o
}

fn period(name: &str, a: &[Value]) -> Result<Value, String> {
    let [x, y] = a else { return Err(wrong_count(name)) };
    let (Some(x), Some(y)) = (int(x), int(y)) else { return Ok(Value::Null) };
    let valid = |p: i64| p > 0 && (1..=12).contains(&(p % 100));
    if !valid(x) || name == "period_diff" && !valid(y) {
        return Err(format!("Incorrect arguments to {}", name));
    }
    let months = |p: i64| {
        let y = p as u64 / 100;
        (if y < 70 { y + 2000 } else if y < 100 { y + 1900 } else { y }).wrapping_mul(12).wrapping_add(p as u64 % 100 - 1)
    };
    if name == "period_diff" {
        return Ok(Value::Int(months(x).wrapping_sub(months(y)) as i64));
    }
    let m = months(x).wrapping_add(y as u64);
    if m == 0 {
        return Ok(Value::Int(0));
    }
    let y = m / 12;
    let y = if y < 70 { y + 2000 } else if y < 100 { y + 1900 } else { y };
    Ok(Value::Int(y.wrapping_mul(100).wrapping_add(m % 12 + 1) as i64))
}

/// a.b.c.d, and the short forms a.d and a.b.d.
fn inet_aton(t: &str) -> Option<u64> {
    let (mut sum, mut part, mut dots) = (0u64, 0u64, 0u32);
    for c in t.bytes() {
        match c {
            b'0'..=b'9' => {
                part = part * 10 + u64::from(c - b'0');
                if part > 255 {
                    return None;
                }
            }
            b'.' => (sum, part, dots) = ((sum << 8) + part, 0, dots + 1),
            _ => return None,
        }
    }
    if t.is_empty() || t.ends_with('.') || dots > 3 {
        return None;
    }
    let skipped = if dots == 0 { 0 } else { 3 - dots };
    Some((sum << (8 * skipped + 8)) + part)
}

fn ipv4(t: &str) -> Option<[u8; 4]> {
    let mut o = [0u8; 4];
    let mut n = 0;
    for p in t.split('.') {
        if n == 4 || !(1..=3).contains(&p.len()) || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        o[n] = p.parse().ok()?;
        n += 1;
    }
    (n == 4).then_some(o)
}

fn ipv6(t: &str) -> Option<[u8; 16]> {
    let b = t.as_bytes();
    if !(2..=39).contains(&b.len()) || b[0] == b':' && b[1] != b':' {
        return None;
    }
    let mut o: Vec<u8> = Vec::with_capacity(16);
    let mut i = usize::from(b[0] == b':');
    let (mut group, mut value, mut signs, mut gap) = (i, 0u32, 0, None);
    while i < b.len() {
        let c = b[i];
        i += 1;
        match c {
            b':' => {
                group = i;
                if signs == 0 {
                    if gap.replace(o.len()).is_some() {
                        return None;
                    }
                    continue;
                }
                if i == b.len() || o.len() + 2 > 16 {
                    return None;
                }
                o.extend((value as u16).to_be_bytes());
                (value, signs) = (0, 0);
            }
            b'.' => {
                if o.len() + 4 > 16 {
                    return None;
                }
                o.extend(ipv4(&t[group..])?);
                signs = 0;
                break;
            }
            c => {
                value = value << 4 | (c as char).to_digit(16)?;
                signs += 1;
                if signs > 4 {
                    return None;
                }
            }
        }
    }
    if signs > 0 {
        o.extend((value as u16).to_be_bytes());
    }
    match gap {
        Some(at) if o.len() < 16 => {
            let zeros = vec![0; 16 - o.len()];
            o.splice(at..at, zeros);
        }
        Some(_) => return None,
        None => {}
    }
    o.try_into().ok()
}

fn ipv6_text(b: &[u8; 16]) -> String {
    let w: Vec<u16> = b.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
    // The first of the longest runs of zeros.
    let (mut at, mut long) = (8, 0);
    let mut i = 0;
    while i < 8 {
        let n = w[i..].iter().take_while(|x| **x == 0).count();
        if n > long {
            (at, long) = (i, n);
        }
        i += n.max(1);
    }
    let mut o = String::new();
    let mut i = 0;
    while i < 8 {
        if i == at {
            o += if i == 0 { "::" } else { ":" };
            i += long;
        } else if i == 6 && at == 0 && (long == 6 || long == 5 && w[5] == 0xffff) {
            return o + &b[12..].iter().map(u8::to_string).collect::<Vec<_>>().join(".");
        } else {
            o += &format!("{:x}", w[i]);
            i += 1;
            if i < 8 {
                o.push(':');
            }
        }
    }
    o
}

/// xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx, the same in {}, or 32 digits.
fn uuid(t: &str) -> Option<[u8; 16]> {
    let b = t.as_bytes();
    let b = match b.len() {
        38 if b[0] == b'{' && b[37] == b'}' => &b[1..37],
        32 | 36 => b,
        _ => return None,
    };
    let dash = |i: usize| b.len() == 36 && matches!(i, 8 | 13 | 18 | 23);
    let mut h = Vec::with_capacity(32);
    for (i, &c) in b.iter().enumerate() {
        if dash(i) {
            if c != b'-' {
                return None;
            }
        } else {
            h.push((c as char).to_digit(16)? as u8);
        }
    }
    let mut o = [0u8; 16];
    o.iter_mut().zip(h.chunks(2)).for_each(|(o, c)| *o = c[0] << 4 | c[1]);
    Some(o)
}

/// Always larger than the one before, and than those of an earlier run.
fn uuid_short() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    // MySQL's parts: the server (1), a time in seconds, a count of 24 bits.
    let now = 1 << 56 | (t.as_secs() & 0xffff_ffff) << 24 | u64::from(t.subsec_micros()) << 4;
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange_weak(last, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(l) => last = l,
        }
    }
}

fn wrong_count(name: &str) -> String {
    format!("Incorrect parameter count in the call to native function '{}'", name)
}

fn cipher(name: &str, a: &[Value], mode: u8) -> Result<Value, String> {
    if a.len() > 3 {
        return Err(format!("{}() with a key derivation function is not supported yet", name.to_uppercase()));
    }
    let [data, key, ..] = a else { return Err(wrong_count(name)) };
    let (data, key) = (bytes(data), bytes(key));
    let iv = a.get(2).and_then(bytes).unwrap_or_default();
    if aes::has_iv(mode) {
        if a.len() < 3 {
            return Err(wrong_count(name));
        }
        if iv.len() < aes::IV {
            return Err(format!("The initialization vector supplied to {} is too short. Must be at least {} bytes long", name, aes::IV));
        }
    }
    let (Some(data), Some(key)) = (data, key) else { return Ok(Value::Null) };
    Ok(if name == "aes_encrypt" { Value::Bytes(aes::encrypt(&data, &key, &iv, mode)) } else { aes::decrypt(&data, &key, &iv, mode).map_or(Value::Null, Value::Bytes) })
}

/// `x` in the largest unit it fills, or as whole ones of the smallest.
fn in_units(x: f64, units: &[(f64, &str)], width: usize, least: &str) -> String {
    match units.iter().find(|(n, _)| x.abs() >= *n) {
        None => format!("{:>width$} {}", x as i64, least),
        Some((n, unit)) if (x / n).abs() >= 100_000.0 => {
            let t = format!("{:.2e}", x / n);
            let (m, e) = t.split_once('e').unwrap_or((&t, "0"));
            format!("{}e+{:0>2} {}", m, e, unit)
        }
        Some((n, unit)) => format!("{:.2} {}", x / n, unit),
    }
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;

    #[test]
    fn compressed_streams_span_output_blocks() {
        // Incompressible input forces several passes through the output callback.
        let mut x = 17u32;
        let input: Vec<u8> = (0..150_000).map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        }).collect();
        let super::Value::Bytes(bytes) = super::compress(&input, &super::Ctx::default()).unwrap() else { panic!() };
        assert_eq!(&bytes[..4], &(input.len() as u32).to_le_bytes());
        assert_eq!(crate::inflate::zlib(&bytes[4..], input.len(), &mut false), Some(input));

        // A change here means a change of bytes in stored expressions.
        let d = Db::new();
        assert_eq!(d.q("SELECT HEX(COMPRESS(REPEAT('abc ',30)))"), "78000000789CC5C3C100000000C24095D456FE0E61EC7174417013A72635");
    }

    /// (Answers of MySQL 8.0.45.)
    #[test]
    fn functions_answer_as_mysql() {
        let d = Db::new();
        for (e, want) in [
            ("ATAN(1.5, NULL)", "NULL"),
            ("ASIN(2)", "NULL"),
            ("COT(1)", "0.6420926159343306"),
            ("ATAN2(1)", "0.7853981633974483"),
            ("BIT_COUNT(-1)", "64"),
            ("BIT_COUNT('3.9')", "2"),
            ("BIT_COUNT(3.5)", "1"),
            ("BIT_COUNT(UNHEX('FFFFFFFFFFFFFFFFFFFF'))", "80"),
            ("ORD('é')", "50089"),
            ("ORD('')", "0"),
            ("HEX(CHAR(77, 77.3, '77.3', 256, 0, NULL, -1))", "4D4D4D010000FFFFFFFF"),
            ("CHAR(195, 169 USING utf8mb4)", "é"),
            ("CHAR(65, 255 USING utf8mb4)", "NULL"),
            ("CHAR(128 USING latin1)", "€"),
            ("QUOTE('a\\'b\\\\c')", "'a\\'b\\\\c'"),
            ("QUOTE(NULL)", "NULL"),
            ("SOUNDEX('Quadratically')", "Q36324"),
            ("SOUNDEX('Tymczak')", "T520"),
            ("SOUNDEX('Übermß')", "Ü165"),
            ("SOUNDEX('123')", ""),
            ("'hello' SOUNDS LIKE 'hallo'", "1"),
            ("INET_ATON('127.1')", "2130706433"),
            ("INET_ATON('1..2')", "16777218"),
            ("INET_ATON('1.2.3.')", "NULL"),
            ("INET_NTOA('167773449')", "10.0.5.9"),
            ("INET_NTOA(-1)", "NULL"),
            ("HEX(INET6_ATON('1:2:3:4:5::1.2.3.4'))", "00010002000300040005000001020304"),
            ("INET6_ATON('1::2::3')", "NULL"),
            ("INET6_NTOA(INET6_ATON('1:0:0:2:0:0:0:3'))", "1:0:0:2::3"),
            ("INET6_NTOA(INET6_ATON('::1:2'))", "::0.1.0.2"),
            ("INET6_NTOA(INET6_ATON('AB::'))", "ab::"),
            ("IS_IPV4_COMPAT(INET6_ATON('::1'))", "0"),
            ("IS_IPV4_MAPPED(INET6_ATON('::ffff:1.2.3.4'))", "1"),
            ("IS_UUID('{6ccd780cbaba102695645b8c656024db}')", "0"),
            ("HEX(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', 1))", "1026BABA6CCD780C95645B8C656024DB"),
            ("BIN_TO_UUID(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', 1), 1)", "6ccd780c-baba-1026-9564-5b8c656024db"),
            ("HEX(AES_ENCRYPT('a', 'k', NULL))", "53E61674DBCC997DD27BD802A2EB9F22"),
            ("AES_DECRYPT('a', 'k')", "NULL"),
            ("EXPORT_SET(6, '1', '0', ',', 10)", "0,1,1,0,0,0,0,0,0,0"),
            ("MAKE_SET(1 | 4, 'hello', 'nice', NULL, 'world')", "hello"),
            ("INTERVAL(23, 1, 15, 17, 30, 44, 200)", "3"),
            ("INTERVAL(5, 1, NULL, 6)", "2"),
            ("INTERVAL(NULL, 1, 2)", "-1"),
            ("PERIOD_ADD(6912, 1)", "207001"),
            ("PERIOD_ADD(200801, -24097)", "6148914691236517176"),
            ("PERIOD_DIFF(200802, 200703)", "11"),
            ("GET_FORMAT(DATETIME, 'eur')", "%Y-%m-%d %H.%i.%s"),
            ("TIME_FORMAT('-100:20:30', '%h %k')", "-04 100"),
            ("TIME_FORMAT('10:20:30', '%W')", "NULL"),
            ("TO_SECONDS('2009-11-29 13:43:32')", "63426721412"),
            ("FORMAT_BYTES(1e30)", "8.67e+11 EiB"),
            ("FORMAT_BYTES(512)", " 512 bytes"),
            ("FORMAT_PICO_TIME(188732396662000)", "3.15 min"),
            ("UNCOMPRESS(UNHEX('78000000789C4B4C4A56481C000C0013A72635')) = REPEAT('abc ', 30)", "1"),
            ("UNCOMPRESSED_LENGTH(UNHEX('78000000789C4B4C4A56481C000C0013A72635'))", "120"),
            ("UNCOMPRESS('abcdefgh')", "NULL"),
            ("NAME_CONST('n', -1)", "-1"),
            ("NULL IS UNKNOWN", "1"),
            ("0 IS NOT UNKNOWN", "1"),
            ("CURRENT_ROLE()", "NONE"),
            ("RAND(3.5)", "0.15595286540310166"),
            ("RAND(NULL)", "0.15522042769493574"),
            ("HEX(UNHEX('0F0F') >> 4)", "00F0"),
            ("HEX(UNHEX('0F') ^ UNHEX('FF'))", "F0"),
            ("0x0F | 1", "15"),
            ("0x0F + 1", "16"),
            ("-x'41'", "-65"),
            ("UNHEX('0F') & 1", "0"),
            ("'99999999999999999999' | 0", "18446744073709551615"),
            ("LAST_INSERT_ID('12abc')", "12"),
        ] {
            assert_eq!(d.q(&format!("SELECT {}", e)), want, "{}", e);
        }
        for (e, why) in [
            ("COT(0)", "DOUBLE value is out of range in 'cot(0)'"),
            ("UUID_TO_BIN('x')", "Incorrect string value: 'x' for function uuid_to_bin"),
            ("PERIOD_ADD(200813, 1)", "Incorrect arguments to period_add"),
            ("RANDOM_BYTES(1025)", "length value is out of range in 'random_bytes'"),
            ("UNHEX('0F') & UNHEX('FFFF')", "Binary operands of bitwise operators must be of equal length"),
            ("SLEEP(1)", "not supported yet"),
            ("BENCHMARK(1, 1)", "not supported yet"),
            ("AES_ENCRYPT('a', 'k', '', 'hkdf')", "not supported yet"),
        ] {
            assert!(d.q(&format!("SELECT {}", e)).contains(why), "{}: {}", e, d.q(&format!("SELECT {}", e)));
        }
        for (sql, why) in [
            ("SELECT SIN()", "Incorrect parameter count in the call to native function 'SIN'"),
            ("SELECT ST_X(1)", "function ST_X() is not supported yet"),
            ("SELECT LEFT('a')", "You have an error in your SQL syntax"),
        ] {
            assert!(crate::parse_script(sql).unwrap_err().to_string().starts_with(why), "{}", sql);
        }
        // (It may be a stored function: told when it runs.)
        assert_eq!(d.q("SELECT FOO(1)"), "ERR FUNCTION app.FOO does not exist");
    }

    #[test]
    fn json_value_says_what_stands_in() {
        let d = Db::new();
        for (e, want) in [
            (r#"'{"a":1}', '$.b' DEFAULT 'x' ON EMPTY"#, "x"),
            (r#"'{"a":1}', '$.b' RETURNING DECIMAL(5,2) DEFAULT 5 ON EMPTY"#, "5.00"),
            (r#"'{"a":"x"}', '$.a' RETURNING SIGNED DEFAULT 1 ON EMPTY DEFAULT -2 ON ERROR"#, "-2"),
            (r#"'{"a":[1,2]}', '$.a[*]' DEFAULT 'e' ON EMPTY DEFAULT 'r' ON ERROR"#, "r"),
            (r#"'{"a":null}', '$.a' DEFAULT 'e' ON EMPTY DEFAULT 'r' ON ERROR"#, "NULL"),
            (r#"'{"a":1}', '$.b' ERROR ON ERROR"#, "NULL"),
            (r#"'{bad', '$.a' DEFAULT 'r' ON ERROR"#, "r"),
        ] {
            assert_eq!(d.q(&format!("SELECT JSON_VALUE({})", e)), want, "{}", e);
        }
        for (e, why) in [
            (r#"'{"a":1}', '$.b' ERROR ON EMPTY"#, "No value was found by 'json_value'"),
            (r#"'{"a":[1,2]}', '$.a[*]' ERROR ON ERROR"#, "More than one value was found by 'json_value'"),
            (r#"'{"a":1}', '$.a' RETURNING SIGNED DEFAULT 'zz' ON EMPTY"#, "Truncated incorrect INTEGER SIGNED value: 'zz'"),
            (r#"'{"a":1}', '$.b' RETURNING UNSIGNED DEFAULT -1 ON EMPTY"#, "UNSIGNED DEFAULT value is out of range"),
        ] {
            assert!(d.q(&format!("SELECT JSON_VALUE({})", e)).contains(why), "{}", e);
        }
        for (doc, want) in [("'{\"a\":1}'", "13"), ("'[1,2,3]'", "14"), ("'70000'", "5"), ("'1.5'", "9"), ("'true'", "2"), (r#"'[70000, "x", 1.5, {"abc": [null, true, 5000000000]}]'"#, "66"), ("CONCAT('[\"',REPEAT('a',65530),'\"]')", "65547"), ("CONCAT('[70000,1,\"',REPEAT('a',70000),'\"]')", "70027")] {
            assert_eq!(d.q(&format!("SELECT JSON_STORAGE_SIZE({})", doc)), want, "{}", doc);
        }
    }

    #[test]
    fn over_rows_as_mysql() {
        let d = Db::new();
        d.ok("CREATE TABLE f (id INT PRIMARY KEY, a INT, b VARBINARY(4), g VARCHAR(5))");
        d.ok("INSERT INTO f VALUES (1,5,x'0F0F','x'),(2,6,x'FF00','y'),(3,NULL,NULL,'x'),(4,-1,x'0101','x')");
        for (sql, want) in [
            ("SELECT BIT_AND(a), BIT_OR(a), BIT_XOR(a), HEX(BIT_AND(b)), HEX(BIT_XOR(b)) FROM f", "4|18446744073709551615|18446744073709551612|0100|F10E"),
            ("SELECT BIT_AND(a), BIT_OR(a), HEX(BIT_AND(b)), HEX(BIT_OR(b)) FROM f WHERE id > 9", "18446744073709551615|0|FFFFFFFF|00000000"),
            ("SELECT g, BIT_XOR(a), GROUPING(g) FROM f GROUP BY g WITH ROLLUP", "x|18446744073709551610|0, y|6|0, NULL|18446744073709551612|1"),
            ("SELECT BIT_AND(a) OVER (PARTITION BY g ORDER BY id) FROM f ORDER BY id", "5, 6, 5, 5"),
            ("SELECT g, ANY_VALUE(a), COUNT(*) FROM f GROUP BY g", "x|5|3, y|6|1"),
            ("SELECT ANY_VALUE(a) FROM f", "5, 6, NULL, -1"),
            ("SELECT g, COUNT(*) FROM f GROUP BY g WITH ROLLUP HAVING GROUPING(g) = 1", "NULL|4"),
            ("SELECT IF(GROUPING(g), 'all', g), COUNT(*) FROM f GROUP BY g WITH ROLLUP ORDER BY GROUPING(g) DESC, g", "all|4, x|3, y|1"),
            // One sequence for each call, over the rows.
            ("SELECT RAND(1), RAND(id) FROM f WHERE id < 3", "0.40540353712197724|0.40540353712197724, 0.8716141803857071|0.6555866465490187"),
            ("SELECT id FROM f ORDER BY RAND(3)", "3, 2, 4, 1"),
            ("SELECT id FROM f WHERE RAND(3) < 0.5", "2, 3"),
            ("SELECT id, (SELECT RAND(3)) FROM f WHERE id < 3", "1|0.9057697559760601, 2|0.37307905813034536"),
        ] {
            assert_eq!(d.q(sql), want, "{}", sql);
        }
        assert!(d.err("INSERT INTO f (id, a) VALUES (9, SLEEP(1))").contains("not supported yet"));
        assert_eq!(d.err("CREATE TABLE w (a INT, b INT AS (FOO(a)))"), "Expression of generated column 'b' contains a disallowed function: `FOO`.");
        // LAST_INSERT_ID(n): the session's id from now on, unless one is generated.
        assert_eq!(d.ok("UPDATE f SET a = LAST_INSERT_ID(a + 1) WHERE id = 1").said_id, Some(6));
        assert_eq!(d.ok("UPDATE f SET a = LAST_INSERT_ID(a + 1) WHERE id = 99").said_id, None);
        d.ok("CREATE TABLE n (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE)");
        let o = d.ok("INSERT INTO n (k) VALUES (LAST_INSERT_ID(70))");
        assert_eq!((o.last_insert_id, o.said_id), (1, Some(70)));
        let o = d.ok("INSERT INTO n (k) VALUES (70) ON DUPLICATE KEY UPDATE k = LAST_INSERT_ID(500)");
        assert_eq!((o.last_insert_id, o.said_id), (0, Some(500)));
    }

    #[test]
    fn insert_ids_dates_and_intervals_as_mysql() {
        let d = Db::new();
        d.ok("CREATE TABLE n (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE, v INT)");
        d.ok("INSERT INTO n VALUES (1, 1, 1), (2, 2, 1)");
        // (Rows, LAST_INSERT_ID() if one was made, the last row's id.)
        for (rows, want) in [("VALUES (1, 1)", (0, 0, 1)), ("VALUES (1, 2)", (2, 0, 1)), ("VALUES (1, 3), (3, 1), (4, 1)", (4, 5, 6)), ("SELECT 1, 9", (2, 0, 0))] {
            let o = d.ok(&format!("INSERT INTO n (k, v) {} ON DUPLICATE KEY UPDATE v = VALUES(v)", rows));
            assert_eq!((o.affected, o.last_insert_id, o.insert_id), want, "{}", rows);
        }
        assert!(d.err("INSERT INTO n (k, v) VALUES (1, 1), (9, 1) ON DUPLICATE KEY UPDATE id = 10").contains("conflicts with internally generated"));
        // (P510: an id made for a row that is left out is told to nobody.)
        d.ok("CREATE TABLE i (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE)");
        for (sql, want) in [
            ("INSERT INTO i (k) VALUES (1)", (1, 1, 1)),
            ("INSERT IGNORE INTO i (k) VALUES (1)", (0, 0, 0)),
            ("INSERT IGNORE INTO i (k) SELECT k FROM i", (0, 0, 0)),
            ("INSERT IGNORE INTO i (id, k) VALUES (9, 1)", (0, 0, 0)),
            ("INSERT IGNORE INTO i (k) VALUES (1), (2), (3), (1)", (2, 4, 4)),
            ("REPLACE INTO i (k) VALUES (1)", (2, 8, 8)),
        ] {
            let o = d.ok(sql);
            // (The packet's: the one that was made, else the last row's if one went in.)
            let told = if o.last_insert_id > 0 { o.last_insert_id } else if o.affected > 0 { o.insert_id } else { 0 };
            assert_eq!((o.affected, o.last_insert_id, told), want, "{}", sql);
        }
        d.ok("CREATE TABLE e (id INT PRIMARY KEY, dt DATETIME)");
        d.ok("INSERT INTO e VALUES (1, '2026-01-01')");
        for w in ["dt BETWEEN '1' AND '1'", "dt = '1'", "dt IN ('1')", "dt > '0000-00-00'"] {
            assert!(d.q(&format!("SELECT id FROM e WHERE {}", w)).starts_with("ERR Incorrect DATETIME value"), "{}", w);
        }
        for w in ["dt BETWEEN '1' AND '2'", "dt IN ('1', '2')"] {
            assert_eq!(d.q(&format!("SELECT id FROM e WHERE {}", w)), "", "{}", w);
            assert!(d.err(&format!("DELETE FROM e WHERE {}", w)).starts_with("Incorrect datetime value"), "{}", w);
        }
        assert_eq!(d.q("SELECT '2026-01-01' + INTERVAL 1=1 DAY, DATE_ADD('2026-01-01', INTERVAL 3 > 4 DAY)"), "2026-01-02|2026-01-01");
        d.ok("CREATE TABLE g (d INT, w INT AS (d IN (0, 6)))");
        assert_eq!(d.q("SELECT GENERATION_EXPRESSION FROM information_schema.COLUMNS WHERE COLUMN_NAME = 'w'"), "(`d` in (0,6))");
    }
}
