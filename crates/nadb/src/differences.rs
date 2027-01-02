//! What nadb accepts and does not do as MySQL does: one list, for `nadb
//! check`, which names it in its report, and for the MySQL port, which can
//! refuse it or warn of it (`--differences`, @@nadb_differences; docs/12-check.md).

use std::sync::atomic::{AtomicU16, AtomicU64, Ordering::Relaxed};

use nadb_sql::lexer::{tokenize, Tok, Token};

use crate::check::{shape, word, Shape};

/// What the setting tells apart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// A lock that is not taken.
    Locks,
    /// ENGINE=, which is not kept.
    Engines,
    /// A SET that has no effect, and would change an answer in MySQL.
    Settings,
    /// SHOW and OPTIMIZE whose answer is another.
    Shows,
}

const KINDS: [(Kind, &str); 4] = [(Kind::Locks, "locks"), (Kind::Engines, "engines"), (Kind::Settings, "settings"), (Kind::Shows, "shows")];
const WAYS: [(Way, &str); 3] = [(Way::Accept, "accept"), (Way::Warn, "warn"), (Way::Refuse, "refuse")];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Way {
    Accept,
    Warn,
    Refuse,
}

/// What is done with each kind, two bits for one; 0: all are accepted.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ways(u16);

impl Ways {
    pub fn any(self) -> bool {
        self.0 != 0
    }
    fn of(self, k: Kind) -> Way {
        WAYS[usize::from(self.0 >> (2 * k as u16) & 3)].0
    }
    fn set(&mut self, k: Kind, w: Way) {
        self.0 = self.0 & !(3 << (2 * k as u16)) | (w as u16) << (2 * k as u16);
    }
}

/// As `read` takes it.
impl std::fmt::Display for Ways {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let name = |w: Way| WAYS[w as usize].1;
        let first = self.of(KINDS[0].0);
        if KINDS.iter().all(|k| self.of(k.0) == first) {
            return f.write_str(name(first));
        }
        let some: Vec<String> = KINDS.iter().filter(|k| self.of(k.0) != Way::Accept).map(|k| format!("{}={}", k.1, name(self.of(k.0)))).collect();
        f.write_str(&some.join(","))
    }
}

/// `refuse`: all kinds; `locks=refuse, engines=warn`: these, the others are
/// accepted; `warn, locks=refuse`: all, but for these.
pub fn read(text: &str) -> Result<Ways, String> {
    let takes = || "it takes accept, warn or refuse, or one of them for a kind (locks, engines, settings, shows): locks=refuse, engines=warn";
    let (mut ways, mut given) = (Ways::default(), Vec::new());
    for (i, part) in text.split(',').enumerate() {
        let part = part.trim().to_ascii_lowercase();
        let (kind, way) = part.split_once('=').map_or((None, part.as_str()), |(k, w)| (Some(k.trim()), w.trim()));
        let way = WAYS.iter().find(|w| w.1 == way).ok_or_else(|| format!("'{}' is not known: {}", part, takes()))?.0;
        match kind {
            None if i > 0 => return Err(format!("'{}' is for all kinds and stands first", part)),
            None => KINDS.iter().for_each(|k| ways.set(k.0, way)),
            Some(k) => {
                let kind = KINDS.iter().find(|x| x.1 == k).ok_or_else(|| format!("'{}' is not a kind: {}", k, takes()))?.0;
                if given.contains(&kind) {
                    return Err(format!("{} is there twice", k));
                }
                given.push(kind);
                ways.set(kind, way);
            }
        }
    }
    Ok(ways)
}

/// The node's own (`--differences`).
static NODE: AtomicU16 = AtomicU16::new(0);

pub fn node() -> Ways {
    Ways(NODE.load(Relaxed))
}

pub fn set_node(w: Ways) {
    NODE.store(w.0, Relaxed);
}

/// How often each kind was warned of, and refused.
static COUNTS: [[AtomicU64; 2]; KINDS.len()] = [const { [const { AtomicU64::new(0) }; 2] }; KINDS.len()];

pub fn counts() -> impl Iterator<Item = (&'static str, &'static str, u64)> {
    KINDS.iter().zip(&COUNTS).flat_map(|(k, n)| [(k.1, "warned", n[0].load(Relaxed)), (k.1, "refused", n[1].load(Relaxed))])
}

#[derive(Debug, PartialEq)]
pub struct Differs {
    /// None: only `nadb check` tells it; it acts, or changes no answer.
    kind: Option<Kind>,
    /// Of a SET: the setting.
    name: String,
    pub why: &'static str,
    pub instead: &'static str,
}

impl Differs {
    /// As the MySQL port says it.
    pub fn text(&self) -> String {
        let name = if self.name.is_empty() { String::new() } else { format!("{}: ", self.name) };
        let end = if self.instead.is_empty() { "" } else { " " };
        format!("Not as in MySQL: {}{}{}{} (nadb_differences: {})", name, self.why, end, self.instead, self.kind.map_or("", |k| KINDS[k as usize].1))
    }
}

/// What `sql`, one statement, does not do as MySQL, of the kinds that `ways`
/// does not accept. If one is refused it is the only one: nothing runs.
/// It is counted.
pub fn told(sql: &str, ways: Ways) -> Vec<(Differs, Way)> {
    // (By its first word: no long INSERT is read for this.)
    let text = crate::mysql::past_comments(sql);
    let first = &text[..text.bytes().position(|b| !b.is_ascii_alphabetic()).unwrap_or(text.len())];
    if !["CREATE", "ALTER", "SHOW", "OPTIMIZE", "LOCK", "FLUSH", "SET"].iter().any(|w| w.eq_ignore_ascii_case(first)) {
        return Vec::new();
    }
    // (What cannot be read is refused where it is run.)
    let Ok(toks) = tokenize(sql) else { return Vec::new() };
    let mut found: Vec<(Differs, Way)> = of(&shape(&toks), &toks, false).into_iter().filter_map(|d| d.kind.map(|k| (d, ways.of(k)))).filter(|d| d.1 != Way::Accept).collect();
    if let Some(i) = found.iter().position(|d| d.1 == Way::Refuse) {
        found = vec![found.swap_remove(i)];
    }
    for (d, way) in &found {
        if let Some(k) = d.kind {
            COUNTS[k as usize][usize::from(*way == Way::Refuse)].fetch_add(1, Relaxed);
        }
    }
    found
}

/// Engines of MySQL and MariaDB other than InnoDB.
const ENGINES: [&str; 15] = ["INNODB", "ARIA", "MEMORY", "HEAP", "MYISAM", "MERGE", "MRG_MYISAM", "ARCHIVE", "CSV", "BLACKHOLE", "FEDERATED", "NDB", "NDBCLUSTER", "ROCKSDB", "TOKUDB"];

/// Settings that `nadb check` says have no effect, and the server lets pass:
/// the first lines because they act (ISOLATION and READ are of SET
/// TRANSACTION a, b), the others because they change no answer, only how fast
/// or with how much memory MySQL finds it.
const PASSED: [&str; 41] = [
    "nadb_differences", "sql_safe_updates", "innodb_lock_wait_timeout", "lock_wait_timeout", "local_infile", "isolation", "read", "max_sp_recursion_depth",
    "information_schema_stats_expiry", "session_track_schema", "session_track_state_change", "session_track_system_variables", "session_track_transaction_info", "session_track_gtids",
    "join_buffer_size", "read_buffer_size", "read_rnd_buffer_size", "bulk_insert_buffer_size", "myisam_sort_buffer_size", "max_length_for_sort_data", "preload_buffer_size",
    "tmp_table_size", "max_heap_table_size", "internal_tmp_mem_storage_engine", "big_tables", "net_buffer_length", "net_retry_count", "query_alloc_block_size", "query_prealloc_size",
    "query_cache_type", "query_cache_size", "long_query_time", "sql_big_selects", "sql_buffer_result", "low_priority_updates", "optimizer_prune_level", "optimizer_search_depth",
    "eq_range_index_dive_limit", "range_optimizer_max_mem_size", "max_seeks_for_key", "parser_max_mem_size",
];

/// What a statement that runs does not do as MySQL does; the first is the
/// one that `nadb check` tells. `dump`: it is in a dump (check only).
pub(crate) fn of(s: &Shape, toks: &[Token], dump: bool) -> Vec<Differs> {
    use Kind::*;
    let at = |w: &str| toks.iter().position(|t| word(Some(t)) == w);
    let mut found = Vec::new();
    let mut add = |kind: Option<Kind>, why, instead| found.push(Differs { kind, name: String::new(), why, instead });
    // (SHOW COLUMNS FROM status: a table of that name.)
    let shows = |i: Option<usize>| i.filter(|i| *i <= 2).map(|_| Shows);
    // (Ssl_cipher and Ssl_version are there, and right.)
    let ssl = matches!(toks.iter().find_map(|t| if let Tok::Str(s) = &t.tok { Some(s) } else { None }), Some(s) if s.to_ascii_lowercase().starts_with("ssl"));
    match s.verb.as_str() {
        "CREATE TABLE" | "ALTER TABLE" => {
            if toks.windows(4).any(|w| matches!(word(Some(&w[0])).as_str(), "FLOAT" | "DOUBLE" | "REAL" | "PRECISION") && matches!(&[&w[1].tok, &w[2].tok, &w[3].tok], [Tok::Sym("("), Tok::Num(_), Tok::Sym(",")])) {
                // (Since 0.1.6 they do round: the server lets them pass.)
                add(None, "FLOAT(M,D) and DOUBLE(M,D) keep the value as it is given: MySQL rounds it to D digits.", "Use DECIMAL(M,D) where the digits count, or ROUND() what is written.");
            }
            // (An option, not a column of that name: P249.)
            let mut depth = 0;
            let engine = (0..toks.len()).find(|&i| {
                match toks[i].tok {
                    Tok::Sym("(") => depth += 1,
                    Tok::Sym(")") => depth -= 1,
                    _ => {}
                }
                depth == 0 && word(toks.get(i)) == "ENGINE" && !matches!(word(toks.get(i.wrapping_sub(1))).as_str(), "TABLE" | "EXISTS" | "ADD" | "DROP" | "COLUMN" | "MODIFY" | "CHANGE" | "ALTER" | "RENAME" | "TO" | "AFTER" | "KEY" | "INDEX" | "BY" | "LIKE") && i > 0 && toks[i - 1].tok != Tok::Sym(".")
            });
            let Some(e) = engine else { return found };
            let Some(v) = toks[e + 1..].iter().take(2).map(|t| word(Some(t))).find(|w| !w.is_empty()) else { return found };
            // (ALTER TABLE t CHANGE a engine INT, CREATE TABLE t AS SELECT
            // engine FROM u: a column after all.)
            let option = toks[e + 1].tok == Tok::Sym("=") || ENGINES.contains(&v.as_str());
            let kind = (option && !toks[..e].iter().any(|t| word(Some(t)) == "SELECT")).then_some(Engines);
            match v.as_str() {
                "MEMORY" | "HEAP" => add(kind, "ENGINE=MEMORY is not kept: this is an ordinary table, on disk, and its rows are still there after a restart.", "Empty it at start if the application counts on that."),
                "INNODB" | "ARIA" => {}
                "MYISAM" => add(kind, "ENGINE=MyISAM is not kept: a ROLLBACK takes back the rows written to this table too, which MyISAM keeps.", "COMMIT what has to stay."),
                _ => add(kind, "The ENGINE is not kept: this is an ordinary table of nadb.", ""),
            }
        }
        "SHOW" if at("CREATE").is_some() && at("TABLE").is_some() => add(shows(at("CREATE")), "SHOW CREATE TABLE gives the text of a CHECK, of a DEFAULT and of a generated column as it was written: MySQL writes it its own way.", "Compare what they mean, not the text."),
        "SHOW" if at("INDEX").or(at("INDEXES")).or(at("KEYS")).is_some() => add(shows(at("INDEX").or(at("INDEXES")).or(at("KEYS"))), "SHOW INDEX gives no Cardinality (NULL): nadb keeps no such numbers.", "COUNT(DISTINCT column) says it."),
        "SHOW" if at("OPEN").is_some() && at("TABLES").is_some() => add(shows(at("OPEN")), "SHOW OPEN TABLES gives no row: nadb has no table cache.", ""),
        "OPTIMIZE TABLE" | "OPTIMIZE" => add(Some(Shows), "OPTIMIZE TABLE does nothing, and its answer says so in another note than MySQL's: nadb gives space back by itself.", "Leave it out."),
        "SHOW" if at("STATUS").is_some() && !["MASTER", "REPLICA", "SLAVE", "BINARY"].iter().any(|w| at(w) == Some(1)) && at("ENGINE").is_none() && at("TABLE").is_none() && at("FUNCTION").is_none() && at("PROCEDURE").is_none() => add(shows(at("STATUS")).filter(|_| !ssl), "SHOW STATUS gives no row: MySQL's counters are not nadb's.", "nadb has its own page of numbers: open its console, or ask GET /api/status."),
        // (A dump locks each table around its rows: nothing is lost there.)
        "LOCK" if !dump && at("INSTANCE") == Some(1) => add(Some(Locks), "LOCK INSTANCE FOR BACKUP is accepted and locks nothing.", "A backup of one moment is `nadb backup`, or START TRANSACTION WITH CONSISTENT SNAPSHOT."),
        "LOCK" if !dump => add(Some(Locks), "LOCK TABLES is accepted and locks nothing.", "Use a transaction with SELECT ... FOR UPDATE, or GET_LOCK()."),
        "FLUSH" if !dump && at("LOCK").is_some() => add(Some(Locks), "FLUSH TABLES WITH READ LOCK is accepted and locks nothing.", "A backup of one moment is `nadb backup`, or START TRANSACTION WITH CONSISTENT SNAPSHOT."),
        "SET" => {
            let mut i = 1;
            while i < toks.len() {
                let mut name = match &toks[i].tok {
                    Tok::Word(w) | Tok::Quoted(w) => w.to_ascii_lowercase(),
                    _ => String::new(),
                };
                if matches!(name.as_str(), "session" | "global" | "local" | "persist") {
                    name = match toks.get(i + 1).map(|t| &t.tok) {
                        Some(Tok::Word(w) | Tok::Quoted(w)) => w.to_ascii_lowercase(),
                        _ => String::new(),
                    };
                }
                let n = name.trim_start_matches("@@").trim_start_matches("session.").trim_start_matches("global.").trim_start_matches("local.");
                // What is done, or changes no answer.
                const DONE: [&str; 46] = [
                    "explain_format", "lc_time_names", "default_week_format", "div_precision_increment", "cte_max_recursion_depth",
                    "autocommit", "foreign_key_checks", "sql_mode", "time_zone", "block_encryption_mode", "transaction_read_only", "tx_read_only", "transaction_isolation", "tx_isolation", "timestamp", "insert_id", "last_insert_id", "sql_select_limit", "max_execution_time",
                    "auto_increment_increment", "auto_increment_offset", "sql_auto_is_null", "transaction", "names", "character", "charset", "password", "character_set_client", "character_set_results", "character_set_connection", "collation_connection",
                    "sql_notes", "max_error_count", "group_concat_max_len", "sql_log_bin", "unique_checks", "wait_timeout", "interactive_timeout", "net_write_timeout", "net_read_timeout", "sql_quote_show_create", "gtid_purged", "innodb_stats_auto_recalc", "optimizer_switch", "default_storage_engine", "sort_buffer_size",
                ];
                let value = toks.get(i + 2).map(|t| if let Tok::Word(w) | Tok::Str(w) | Tok::Quoted(w) = &t.tok { w.to_ascii_lowercase() } else { String::new() }).unwrap_or_default();
                if !dump && matches!(n, "character_set_client" | "character_set_results") && !value.is_empty() && !value.starts_with(['@', 'u']) && !matches!(value.as_str(), "binary" | "null" | "default") {
                    found.push(Differs { kind: Some(Settings), name: n.into(), why: "Accepted, and texts still come and go as utf8mb4.", instead: "Connect with utf8mb4." });
                } else if !name.is_empty() && !name.starts_with('@') | name.starts_with("@@") && !DONE.contains(&n) {
                    found.push(Differs { kind: (!PASSED.contains(&n)).then_some(Settings), name: n.into(), why: "This setting is accepted and has no effect.", instead: "" });
                }
                // The next assignment.
                let mut depth = 0;
                while i < toks.len() {
                    match toks[i].tok {
                        Tok::Sym("(") => depth += 1,
                        Tok::Sym(")") => depth -= 1,
                        Tok::Sym(",") if depth == 0 => break,
                        _ => {}
                    }
                    i += 1;
                }
                i += 1;
            }
        }
        _ => {}
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_is_read_and_written_the_same() {
        for (text, back) in [("accept", "accept"), (" REFUSE ", "refuse"), ("locks=refuse, engines = Warn", "locks=refuse,engines=warn"), ("warn,locks=refuse,shows=accept", "locks=refuse,engines=warn,settings=warn"), ("shows=warn,settings=accept", "shows=warn"), ("locks=accept", "accept"), ("locks=warn,engines=warn,settings=warn,shows=warn", "warn")] {
            let w = read(text).unwrap();
            assert_eq!(w.to_string(), back, "{text}");
            assert_eq!(read(back), Ok(w));
            assert_eq!(w.any(), back != "accept");
        }
        for (text, says) in [("", "'' is not known"), ("refused", "'refused' is not known"), ("locks", "'locks' is not known"), ("lock=refuse", "'lock' is not a kind"), ("locks=", "not known"), ("locks=refuse,", "'' is not known"), ("locks=refuse,warn", "stands first"), ("locks=warn,locks=refuse", "twice"), ("numbers=refuse", "not a kind")] {
            assert!(read(text).unwrap_err().contains(says), "{text}: {:?}", read(text));
        }
    }

    /// The kinds of a statement when all is refused or warned of.
    fn kinds(sql: &str) -> Vec<&'static str> {
        told(sql, read("warn").unwrap()).iter().map(|d| KINDS[d.0.kind.unwrap() as usize].1).collect()
    }

    #[test]
    fn each_kind() {
        for (kind, list) in [
            ("locks", &["LOCK TABLES t WRITE", "lock table t read", "/*!40000 LOCK TABLES t WRITE */", "/* a */ -- b\n LOCK TABLES t READ", "FLUSH TABLES WITH READ LOCK", "FLUSH LOCAL TABLES t WITH READ LOCK", "LOCK INSTANCE FOR BACKUP"][..]),
            ("engines", &["CREATE TABLE t (id INT) ENGINE=MEMORY", "CREATE TABLE t (id INT) /*!40100 ENGINE=MyISAM */", "ALTER TABLE t ENGINE MyISAM", "CREATE TABLE t (engine INT) engine = Whatever", "CREATE TABLE IF NOT EXISTS t (id INT) COMMENT 'x' ENGINE=ARCHIVE SELECT 1"]),
            ("settings", &["SET max_join_size = 5", "SET SESSION completion_type = 1", "SET @a = 1, sql_mode = '', no_such = 2", "SET @@session.no_such = 1", "SET GLOBAL max_connections = 5", "SET character_set_results = latin1", "SET join_buffer_size = 9, no_such = 1"]),
            ("shows", &["SHOW STATUS", "SHOW GLOBAL STATUS LIKE 'a'", "SHOW CREATE TABLE t", "SHOW INDEX FROM t", "SHOW KEYS IN t", "SHOW EXTENDED INDEXES FROM t", "SHOW OPEN TABLES", "OPTIMIZE TABLE t", "OPTIMIZE LOCAL TABLE t"]),
        ] {
            for sql in list {
                assert_eq!(kinds(sql), [kind], "{sql}");
            }
        }
    }

    #[test]
    fn what_acts_or_changes_no_answer_passes() {
        for sql in [
            "UNLOCK TABLES", "FLUSH TABLES", "FLUSH STATUS", "ALTER TABLE t DISABLE KEYS", "/*!40000 ALTER TABLE `t` ENABLE KEYS */", "SELECT * FROM t FOR UPDATE", "INSERT INTO t VALUES ('LOCK TABLES t')",
            "CREATE TABLE t (id INT, f FLOAT(5,2)) ENGINE=InnoDB", "CREATE TABLE t (engine INT)", "ALTER TABLE t CHANGE a engine INT", "CREATE TABLE t AS SELECT engine FROM u", "CREATE TABLE t AS SELECT 1 FROM u WHERE engine = 'MEMORY'",
            "SHOW COLUMNS FROM status", "SHOW SESSION STATUS LIKE 'Ssl_cipher'", "SHOW TABLE STATUS", "SHOW MASTER STATUS", "SHOW REPLICA STATUS", "SHOW TABLES", "SHOW WARNINGS", "SHOW CREATE VIEW v", "SHOW VARIABLES LIKE 'x'", "SHOW COLUMNS FROM indexes",
            "SET nadb_differences = 'accept'", "SET SQL_SAFE_UPDATES=1,SQL_SELECT_LIMIT=1000", "SET innodb_lock_wait_timeout = 3", "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED, READ ONLY", "SET TRANSACTION READ ONLY, ISOLATION LEVEL SERIALIZABLE",
            // What clients and drivers send when they connect, and mysqldump (docs/12-check.md).
            "SET NAMES utf8mb4", "SET NAMES 'utf8mb4' COLLATE 'utf8mb4_0900_ai_ci'", "SET character_set_results = NULL", "SET autocommit=0", "SET SQL_AUTO_IS_NULL = 0", "SET time_zone = '+00:00'", "SET sql_mode='STRICT_TRANS_TABLES'", "SET sql_select_limit=DEFAULT",
            "/*!40100 SET @@SQL_MODE='' */", "/*!80000 SET SESSION information_schema_stats_expiry=0 */", "SET SESSION NET_READ_TIMEOUT= 86400, SESSION NET_WRITE_TIMEOUT= 86400", "SET SQL_QUOTE_SHOW_CREATE=1", "SET SESSION character_set_results = 'binary'",
            "/*!40101 SET character_set_client = @saved_cs_client */", "/*!50503 SET character_set_client = utf8mb4 */", "/*!40014 SET @OLD_UNIQUE_CHECKS=@@UNIQUE_CHECKS, UNIQUE_CHECKS=0 */", "/*!40111 SET SQL_NOTES=@OLD_SQL_NOTES */", "SET @@SESSION.SQL_LOG_BIN= 0",
        ] {
            assert_eq!(kinds(sql), [""; 0], "{sql}");
        }
    }

    #[test]
    fn only_what_is_asked_for() {
        let both = "CREATE TABLE t (a FLOAT(5,2), b INT) ENGINE=MEMORY";
        let ways = |sql: &str, w: &str| told(sql, read(w).unwrap()).into_iter().map(|d| d.1).collect::<Vec<_>>();
        assert_eq!(ways(both, "engines=refuse"), [Way::Refuse]);
        assert_eq!(ways(both, "refuse,engines=warn"), [Way::Warn]);
        assert_eq!(ways(both, "refuse,engines=accept"), []);
        let d = &told("LOCK TABLES t WRITE", read("locks=refuse").unwrap())[0].0;
        assert_eq!(d.text(), "Not as in MySQL: LOCK TABLES is accepted and locks nothing. Use a transaction with SELECT ... FOR UPDATE, or GET_LOCK(). (nadb_differences: locks)");
        let d = told("SET @@session.a = 1, b = 2", read("warn").unwrap());
        assert_eq!(d.iter().map(|d| d.0.text()).collect::<Vec<_>>(), ["a", "b"].map(|n| format!("Not as in MySQL: {}: This setting is accepted and has no effect. (nadb_differences: settings)", n)));
        // A long statement is read to its end.
        assert_eq!(kinds(&format!("CREATE TABLE t (id INT COMMENT '{}') ENGINE=MEMORY", "x".repeat(100_000))), ["engines"]);
        assert!(counts().any(|c| c.0 == "locks" && c.1 == "refused" && c.2 > 0) && counts().count() == 8);
    }
}
