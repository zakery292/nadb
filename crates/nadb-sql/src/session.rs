//! Session settings a statement is run with: `sql_mode`, `time_zone` and
//! what `@@name` reads of the connection.

use crate::eval::Ctx;
use crate::exec::Session;
use crate::value::Value;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

/// What a connection's sql_mode allows that the default does not
/// (`Session::modes`; 0 is MySQL's default mode).
pub const KEEP_ZERO_ID: u8 = 1; // 0 in an AUTO_INCREMENT column stays 0
pub const ZERO_DATE: u8 = 2; // '0000-00-00'
pub const ZERO_IN_DATE: u8 = 4; // '2026-00-01' (a DATE; a DATETIME never takes it)
pub const DIVIDE_BY_ZERO: u8 = 8; // 1/0 written gives NULL, not 1365
pub const LOOSE_GROUP_BY: u8 = 128; // without ONLY_FULL_GROUP_BY: ungrouped columns may be shown

pub const DEFAULT_SQL_MODE: &str = "ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION";

/// MySQL's modes in its own order, and whether nadb can be in them. One it
/// cannot changes how a text is read or a value kept.
const MODES: &[(&str, bool)] = &[
    ("REAL_AS_FLOAT", true), ("PIPES_AS_CONCAT", true), ("ANSI_QUOTES", true), ("IGNORE_SPACE", true), ("ONLY_FULL_GROUP_BY", true), ("NO_UNSIGNED_SUBTRACTION", false), ("NO_DIR_IN_CREATE", true), ("ANSI", true),
    ("NO_AUTO_VALUE_ON_ZERO", true), ("NO_BACKSLASH_ESCAPES", false), ("STRICT_TRANS_TABLES", true), ("STRICT_ALL_TABLES", true), ("NO_ZERO_IN_DATE", true), ("NO_ZERO_DATE", true), ("ALLOW_INVALID_DATES", false),
    ("ERROR_FOR_DIVISION_BY_ZERO", true), ("TRADITIONAL", true), ("HIGH_NOT_PRECEDENCE", false), ("NO_ENGINE_SUBSTITUTION", true), ("PAD_CHAR_TO_FULL_LENGTH", false), ("TIME_TRUNCATE_FRACTIONAL", false),
];

/// A sql_mode as set, as it reads back; or MySQL's error for a name that is
/// none, or why nadb does not take it.
pub fn sql_mode(text: &str) -> Result<String, String> {
    let mut on = vec![false; MODES.len()];
    for w in text.split(',').map(|w| w.trim_end()).filter(|w| !w.is_empty()) {
        let i = MODES.iter().position(|(n, _)| n.eq_ignore_ascii_case(w)).ok_or_else(|| format!("Variable 'sql_mode' can't be set to the value of '{}'", w))?;
        if !MODES[i].1 {
            return Err(format!("sql_mode {} is not supported yet", MODES[i].0));
        }
        on[i] = true;
        if MODES[i].0 == "ANSI" {
            on[..5].fill(true); // (REAL_AS_FLOAT to ONLY_FULL_GROUP_BY)
        }
        if MODES[i].0 == "TRADITIONAL" {
            for n in ["STRICT_TRANS_TABLES", "STRICT_ALL_TABLES", "NO_ZERO_IN_DATE", "NO_ZERO_DATE", "ERROR_FOR_DIVISION_BY_ZERO", "NO_ENGINE_SUBSTITUTION"] {
                on[MODES.iter().position(|m| m.0 == n).unwrap()] = true;
            }
        }
    }
    Ok(MODES.iter().zip(on).filter(|(_, on)| *on).map(|((n, _), _)| *n).collect::<Vec<_>>().join(","))
}

/// `Session::modes` of a sql_mode. (A value that does not fit is refused in
/// every mode: nadb never cuts one short, as MySQL does without STRICT.)
pub fn mode_bits(mode: &str) -> u8 {
    let has = |n: &str| mode.split(',').any(|w| w == n);
    let strict = has("STRICT_TRANS_TABLES") || has("STRICT_ALL_TABLES");
    let unless = |n: &str, bit: u8| if strict && has(n) { 0 } else { bit };
    (if has("NO_AUTO_VALUE_ON_ZERO") { KEEP_ZERO_ID } else { 0 }) | unless("NO_ZERO_DATE", ZERO_DATE) | unless("NO_ZERO_IN_DATE", ZERO_IN_DATE) | unless("ERROR_FOR_DIVISION_BY_ZERO", DIVIDE_BY_ZERO)
        | if has("ONLY_FULL_GROUP_BY") { 0 } else { LOOSE_GROUP_BY }
}

/// `block_encryption_mode` has three bits of `Session::modes`.
const CIPHER: u8 = 4;

pub fn cipher(modes: u8) -> u8 {
    (modes >> CIPHER & 7).min(crate::aes::MODES.len() as u8 - 1)
}

/// The bits of a `block_encryption_mode`, as named or by number. (MySQL's
/// other modes, and what is none, are errors.)
pub fn cipher_bits(text: &str) -> Result<u8, String> {
    // MySQL's own order: ecb, cbc, cfb1, cfb8, cfb128, ofb, of three lengths each.
    let low = text.to_ascii_lowercase();
    let i = crate::aes::MODES.iter().position(|m| *m == low).or_else(|| text.parse::<usize>().ok().filter(|n| *n < 6));
    if let Some(i) = i {
        return Ok((i as u8) << CIPHER);
    }
    let other = ["cfb1", "cfb8", "cfb128", "ofb"].iter().any(|m| ["128", "192", "256"].iter().any(|n| low == format!("aes-{}-{}", n, m))) || text.parse::<usize>().is_ok_and(|n| n < 18);
    Err(if other { format!("block_encryption_mode {} is not supported yet", text) } else { format!("Variable 'block_encryption_mode' can't be set to the value of '{}'", text) })
}

/// A time zone as set: its name as it reads back, and minutes east of UTC.
/// Offsets from -13:59 to +14:00, SYSTEM and UTC; nadb has no zone tables.
pub fn time_zone(text: &str) -> Result<(String, i32), String> {
    let unknown = || format!("Unknown or incorrect time zone: '{}'", text);
    for n in ["SYSTEM", "UTC"] {
        if text.eq_ignore_ascii_case(n) {
            return Ok((n.into(), 0));
        }
    }
    let (east, rest) = match text.as_bytes().first() {
        Some(b'+') => (1, &text[1..]),
        Some(b'-') => (-1, &text[1..]),
        _ => return Err(unknown()),
    };
    let digits = |s: &str, n: std::ops::RangeInclusive<usize>| if n.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) { s.parse::<i32>().ok() } else { None };
    let (h, m) = rest.split_once(':').and_then(|(h, m)| Some((digits(h, 1..=2)?, digits(m, 2..=2)?))).filter(|(_, m)| *m < 60).ok_or_else(unknown)?;
    let min = east * (h * 60 + m);
    if !(-839..=840).contains(&min) {
        return Err(unknown());
    }
    Ok((format!("{}{:02}:{:02}", if min < 0 { '-' } else { '+' }, min.abs() / 60, min.abs() % 60), min))
}

/// What a transaction's plain SELECTs see, and whether COMMIT looks at what
/// they read again. (Writes and locking reads are of the present, at every
/// level, and lock.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    /// As READ COMMITTED: nadb shows nobody what is not committed.
    ReadUncommitted,
    /// Each SELECT reads the present.
    ReadCommitted,
    /// All SELECTs read the moment of the first.
    RepeatableRead,
    /// As REPEATABLE READ until it writes; then all it reads must still be
    /// so at COMMIT.
    Serializable,
}

impl Isolation {
    pub const ALL: [Isolation; 4] = [Isolation::ReadUncommitted, Isolation::ReadCommitted, Isolation::RepeatableRead, Isolation::Serializable];

    pub fn name(self) -> &'static str {
        ["READ-UNCOMMITTED", "READ-COMMITTED", "REPEATABLE-READ", "SERIALIZABLE"][self as usize]
    }

    /// The name, or its number, as @@transaction_isolation takes them.
    pub fn read(v: &str) -> Option<Isolation> {
        Isolation::ALL.into_iter().find(|i| i.name().eq_ignore_ascii_case(v) || v.parse() == Ok(*i as u8))
    }
}

/// Of a connection that does not say: MySQL's (P206).
impl std::default::Default for Isolation {
    fn default() -> Isolation {
        Isolation::RepeatableRead
    }
}

/// group_concat_max_len of a connection that does not say.
pub const CONCAT_MAX: u64 = 1024;

/// What a connection says of TLS. None in its place: the node has none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tls {
    /// The node takes nobody without.
    pub required: bool,
    /// The files the node shows its clients a certificate from.
    pub cert: String,
    pub key: String,
    /// Of this connection, as OpenSSL names them; empty without TLS.
    pub version: String,
    pub cipher: String,
}

impl Tls {
    /// One text, for the way to the node that answers.
    pub fn text(&self) -> String {
        [if self.required { "1" } else { "0" }, &self.cert, &self.key, &self.version, &self.cipher].join("\0")
    }
    pub fn of_text(t: &str) -> Option<Tls> {
        let p: Vec<&str> = t.split('\0').collect();
        let [required, cert, key, version, cipher] = p[..] else { return None };
        Some(Tls { required: required == "1", cert: cert.into(), key: key.into(), version: version.into(), cipher: cipher.into() })
    }
}

/// The variables about TLS: the node's, so the same with GLOBAL.
pub(crate) const TLS_VARIABLES: [&str; 13] = ["have_openssl", "have_ssl", "require_secure_transport", "ssl_ca", "ssl_capath", "ssl_cert", "ssl_cipher", "ssl_crl", "ssl_crlpath", "ssl_fips_mode", "ssl_key", "tls_ciphersuites", "tls_version"];

pub(crate) fn tls_variable(n: &str, tls: Option<&Tls>) -> Option<Value> {
    let i = TLS_VARIABLES.iter().position(|v| *v == n)?;
    let of = |f: fn(&Tls) -> &str| tls.map_or("", f);
    Some(Value::Text(match TLS_VARIABLES[i] {
        "have_ssl" | "have_openssl" => if tls.is_some() { "YES" } else { "DISABLED" },
        "require_secure_transport" => return Some(Value::Int(tls.is_some_and(|t| t.required) as i64)),
        "ssl_cert" => of(|t| &t.cert),
        "ssl_key" => of(|t| &t.key),
        "tls_version" => of(|_| "TLSv1.2,TLSv1.3"),
        "ssl_fips_mode" => "OFF",
        _ => "",
    }.into()))
}

/// SHOW STATUS: nadb counts none of MySQL's, but this is how a client finds
/// out whether it is encrypted.
pub(crate) fn status(s: &Session) -> [(&'static str, String); 2] {
    let of = |f: fn(&Tls) -> &str| s.tls.as_deref().map_or("", f).to_string();
    [("Ssl_cipher", of(|t| &t.cipher)), ("Ssl_version", of(|t| &t.version))]
}

/// What a SELECT rests on: which node was proven to lead, in which term, and
/// up to which entry of the log it read. A tester compares them with who led
/// when. None where it is not known exactly: never a guess.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Served {
    /// The node whose leadership was proven for this statement, and the term.
    pub proven: Option<(u64, u64)>,
    /// The entry of the log whose state it read, and nothing newer beside it
    /// (but for what its own transaction wrote).
    pub applied: Option<u64>,
}

/// `@@name` (without scope, or of the session) as the connection has it;
/// None: not one of these.
pub fn variable(name: &str, s: &Session) -> Option<Value> {
    let n = name.strip_prefix("@@")?.to_ascii_lowercase();
    if let Some(v) = tls_variable(n.strip_prefix("global.").unwrap_or(&n), s.tls.as_deref()) {
        return Some(v);
    }
    let n = n.strip_prefix("session.").or_else(|| n.strip_prefix("local.")).unwrap_or(&n);
    if s.untold && s.caller.is_some() {
        crate::fire::asked();
    }
    Some(match n {
        "explain_format" => Value::Text(s.explain_format.unwrap_or("TREE").into()),
        "global.explain_format" => Value::Text("TREE".into()),
        "autocommit" => Value::Int(!s.manual_commit as i64),
        "foreign_key_checks" => Value::Int(!s.no_fk_checks as i64),
        "transaction_read_only" | "tx_read_only" => Value::Int(s.read_only as i64),
        "transaction_isolation" | "tx_isolation" => Value::Text(s.isolation.name().into()),
        "last_insert_id" | "identity" => Value::UInt(s.last_insert_id),
        "sql_mode" => Value::Text(s.sql_mode.clone().unwrap_or_else(|| DEFAULT_SQL_MODE.into())),
        "block_encryption_mode" => Value::Text(crate::aes::MODES[usize::from(cipher(s.modes))].into()),
        "warning_count" => Value::UInt(s.warnings.0),
        "error_count" => Value::UInt(s.warnings.1),
        "sql_notes" => Value::Int(!s.no_notes as i64),
        "max_error_count" => Value::UInt(s.errors_kept.unwrap_or(crate::warn::SHOWN as u64)),
        "sql_select_limit" => Value::UInt(s.select_limit.unwrap_or(u64::MAX)),
        "sql_safe_updates" => Value::Int(s.safe_updates as i64),
        "group_concat_max_len" => Value::UInt(if s.concat_max == 0 { CONCAT_MAX } else { s.concat_max }),
        "max_execution_time" => Value::UInt(s.exec_max),
        "nadb_node" => s.served.proven.map_or(Value::Null, |p| Value::UInt(p.0)),
        "nadb_term" => s.served.proven.map_or(Value::Null, |p| Value::UInt(p.1)),
        "nadb_applied" => s.served.applied.map_or(Value::Null, Value::UInt),
        "timestamp" if s.stamp != 0 => Value::Float(s.stamp as f64 / 1e6),
        "time_zone" => Value::Text(if s.time_zone.is_empty() { "SYSTEM".into() } else { s.time_zone.clone() }),
        n => return crate::rare::variable(n, &s.rare),
    })
}

/// A write in which a division by zero is an error, unless the mode or
/// IGNORE says otherwise.
/// Under STRICT_TRANS_TABLES or STRICT_ALL_TABLES a value that is no number
/// or date (1292: WHERE text_column = 0, SET n = s + 0) fails the write, as
/// MySQL's: it would have changed rows by a guess.
pub(crate) fn no_zero_divisor<T>(ctx: &mut Ctx, ignore: bool, s: &Session, f: impl FnOnce(&mut Ctx) -> Result<T, String>) -> Result<T, String> {
    // (What a statement said is new at its start: funcs::Extra::begin.)
    let strict = !ignore && is_strict(s);
    let r = no_zero_divisor_here(ctx, ignore, s, f);
    match ctx.more.take_truncated() {
        // (MySQL stops at the first: what the rows said is not said too.)
        Some(t) if strict && r.is_ok() => {
            ctx.more.warned();
            Err(t)
        }
        _ => r,
    }
}

pub(crate) fn is_strict(s: &Session) -> bool {
    !s.lax && s.sql_mode.as_deref().unwrap_or(DEFAULT_SQL_MODE).split(',').any(|w| matches!(w, "STRICT_TRANS_TABLES" | "STRICT_ALL_TABLES"))
}

fn no_zero_divisor_here<T>(ctx: &mut Ctx, ignore: bool, s: &Session, f: impl FnOnce(&mut Ctx) -> Result<T, String>) -> Result<T, String> {
    if ignore || s.modes & DIVIDE_BY_ZERO != 0 || ctx.div0.is_some() {
        return f(ctx);
    }
    let seen = Arc::new(AtomicU8::new(0));
    ctx.div0 = Some(seen.clone());
    let r = f(ctx);
    ctx.div0 = None;
    match (r, seen.load(Ordering::Relaxed)) {
        (Ok(_), 1) => Err("Division by 0".into()),
        (Ok(_), 2) => Err("Invalid argument for logarithm".into()),
        (r, _) => r,
    }
}

/// NO_ZERO_DATE and NO_ZERO_IN_DATE: may `v` be written into column `c`?
/// (INSERT IGNORE takes the zero date.)
pub(crate) fn check_date(c: &crate::catalog::ColDef, v: &Value, s: &Session, ignore: bool) -> Result<(), String> {
    use crate::value::Kind;
    let (Value::Text(t), Kind::Date | Kind::DateTime { .. }) = (v, &c.kind) else { return Ok(()) };
    let wrong = || format!("column {}: Incorrect {} value: '{}'", c.name, if c.kind == Kind::Date { "date" } else { "datetime" }, t);
    if c.stamp && !crate::zone::holds(v) {
        return Err(wrong());
    }
    let allowed = match t.as_bytes() {
        b if b.starts_with(b"0000-00-00") => ignore || s.modes & ZERO_DATE != 0,
        [_, _, _, _, _, b'0', b'0', ..] | [_, _, _, _, _, _, _, _, b'0', b'0', ..] => s.modes & ZERO_IN_DATE != 0,
        _ => true,
    };
    if allowed {
        return Ok(());
    }
    Err(wrong())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Db;

    #[test]
    fn sql_modes_read_back_as_mysql_writes_them() {
        assert_eq!(sql_mode("strict_trans_tables,,NO_ZERO_DATE,").unwrap(), "STRICT_TRANS_TABLES,NO_ZERO_DATE");
        assert_eq!(sql_mode(DEFAULT_SQL_MODE).unwrap(), DEFAULT_SQL_MODE);
        assert_eq!(sql_mode("traditional").unwrap(), "STRICT_TRANS_TABLES,STRICT_ALL_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,TRADITIONAL,NO_ENGINE_SUBSTITUTION");
        assert_eq!(sql_mode("").unwrap(), "");
        assert!(sql_mode("bogus").unwrap_err().contains("can't be set"));
        assert!(sql_mode("HIGH_NOT_PRECEDENCE").unwrap_err().contains("not supported"));
        assert_eq!(sql_mode("ANSI").unwrap(), "REAL_AS_FLOAT,PIPES_AS_CONCAT,ANSI_QUOTES,IGNORE_SPACE,ONLY_FULL_GROUP_BY,ANSI");
        assert_eq!(mode_bits(DEFAULT_SQL_MODE), 0);
        assert_eq!(mode_bits("NO_AUTO_VALUE_ON_ZERO"), KEEP_ZERO_ID | ZERO_DATE | ZERO_IN_DATE | DIVIDE_BY_ZERO | LOOSE_GROUP_BY);
    }

    #[test]
    fn what_is_said_of_tls() {
        let tls = Tls { required: true, cert: "/d/c.pem".into(), key: "/d/k.pem".into(), version: "TLSv1.3".into(), cipher: "TLS_AES_256_GCM_SHA384".into() };
        assert_eq!(Tls::of_text(&tls.text()).as_ref(), Some(&tls));
        assert!(Tls::of_text("1").is_none());
        let mut d = Db::new();
        assert_eq!(d.q("SELECT @@have_ssl, @@global.have_ssl, @@require_secure_transport, @@ssl_cert"), "DISABLED|DISABLED|0|");
        assert_eq!(d.q("SHOW STATUS LIKE 'Ssl_cipher'"), "Ssl_cipher|");
        d.s.tls = Some(Arc::new(tls));
        assert_eq!(d.q("SELECT @@have_ssl, @@global.have_ssl, @@global.require_secure_transport, @@ssl_cert"), "YES|YES|1|/d/c.pem");
        assert_eq!(d.q("SHOW SESSION STATUS LIKE 'ssl_c%'"), "Ssl_cipher|TLS_AES_256_GCM_SHA384");
        assert_eq!(d.q("SHOW STATUS WHERE Variable_name = 'Ssl_version'"), "Ssl_version|TLSv1.3");
        assert_eq!(d.q("SHOW GLOBAL VARIABLES LIKE 'have_ssl'"), "have_ssl|YES");
        assert_eq!(d.q("SHOW VARIABLES LIKE 'require_secure%'"), "require_secure_transport|ON");
    }

    #[test]
    fn time_zones() {
        for (t, want) in [("+02:00", ("+02:00", 120)), ("-5:30", ("-05:30", -330)), ("-00:00", ("+00:00", 0)), ("system", ("SYSTEM", 0)), ("utc", ("UTC", 0)), ("+14:00", ("+14:00", 840)), ("-13:59", ("-13:59", -839))] {
            assert_eq!(time_zone(t), Ok((want.0.to_string(), want.1)));
        }
        for t in ["", "2:00", "+02:60", "+14:01", "-14:00", "Europe/Paris", "+2", "+002:00"] {
            assert_eq!(time_zone(t), Err(format!("Unknown or incorrect time zone: '{}'", t)));
        }
    }

    /// Measured on MySQL 8.0.45.
    #[test]
    fn safe_updates_want_a_key() {
        let mut d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, KEY (b))");
        d.ok("INSERT INTO t VALUES (1, 1, 1), (2, 2, 2)");
        d.s.safe_updates = true;
        for sql in ["UPDATE t SET a = 1", "UPDATE t SET a = 1 WHERE a = 2", "DELETE FROM t", "DELETE FROM t WHERE 1 = 1"] {
            assert_eq!(d.err(sql), crate::query::UNSAFE, "{}", sql);
        }
        for sql in ["UPDATE t SET a = 1 WHERE id > 0", "UPDATE t SET a = 3 WHERE b = 2", "UPDATE t SET a = 4 WHERE a = 3 LIMIT 1", "DELETE FROM t WHERE id = 2"] {
            d.ok(sql);
        }
        assert_eq!(d.q("SELECT * FROM t"), "1|1|1");
        assert_eq!(d.q("SELECT @@sql_safe_updates, @@sql_select_limit"), "1|18446744073709551615");
    }

    /// Measured on MySQL 8.0.45.
    #[test]
    fn what_the_mode_decides_when_writing() {
        let mut d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY AUTO_INCREMENT, a INT, d DATE, dt DATETIME)");
        d.ok("INSERT INTO t (id, a) VALUES (0, 1)");
        for (sql, want) in [
            ("INSERT INTO t (a) VALUES (1/0)", "Division by 0"),
            ("INSERT INTO t (a) VALUES (5 % 0)", "Division by 0"),
            ("INSERT INTO t (a) SELECT 5 DIV 0", "Division by 0"),
            ("UPDATE t SET a = MOD(1, 0)", "Division by 0"),
            ("DELETE FROM t WHERE 1/0", "Division by 0"),
            ("UPDATE t SET a = LN(0)", "Invalid argument for logarithm"),
            ("INSERT INTO t (id, a) VALUES (1, 1) ON DUPLICATE KEY UPDATE a = a/0", "Division by 0"),
            ("INSERT INTO t (d) VALUES ('0000-00-00')", "Incorrect date value: '0000-00-00' for column 'd' at row 1"),
            ("INSERT INTO t (d) VALUES ('2026-00-01')", "Incorrect date value: '2026-00-01' for column 'd' at row 1"),
            ("UPDATE t SET dt = '0000-00-00'", "Incorrect datetime value: '0000-00-00 00:00:00' for column 'dt' at row 1"),
        ] {
            assert_eq!(d.err(sql), want, "{}", sql);
        }
        assert_eq!(d.q("SELECT 1/0"), "NULL");
        // A table without rows meets no 1/0 (MySQL 8.0.45): with one, a row does.
        d.ok("CREATE TABLE e (id INT PRIMARY KEY, n INT, k INT, KEY (k))");
        for sql in ["UPDATE e SET n = n + 1 WHERE n = 1/0", "DELETE FROM e WHERE n = 1/0", "UPDATE e SET n = 1 WHERE k = 1/0", "UPDATE e SET n = 1 WHERE id = 1/0"] {
            d.ok(sql);
        }
        d.ok("INSERT INTO e VALUES (1, 1, 1)");
        for sql in ["UPDATE e SET n = n + 1 WHERE n = 1/0", "DELETE FROM e WHERE n = 1/0"] {
            assert_eq!(d.err(sql), "Division by 0", "{}", sql);
        }
        d.ok("INSERT IGNORE INTO t (id, a) VALUES (7, 1/0)");
        d.s.modes = mode_bits("NO_AUTO_VALUE_ON_ZERO");
        d.ok("INSERT INTO t VALUES (0, 1/0, '2026-00-01', '0000-00-00')");
        assert_eq!(d.q("SELECT * FROM t ORDER BY id"), "0|NULL|2026-00-01|0000-00-00 00:00:00, 1|1|NULL|NULL, 7|NULL|NULL|NULL");
        assert!(d.err("INSERT INTO t (id) VALUES (0)").contains("Duplicate entry '0'"));
    }
}
