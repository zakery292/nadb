//! The SETs of a dump, for `nadb restore`: what decides how the text after
//! them is read, or what is stored, is followed as MySQL follows it. The few
//! that decide neither are passed over (PASSED, each with its reason), and
//! any other stops the restore. (They were all passed over: 'a\b' of a file
//! with NO_BACKSLASH_ESCAPES was stored as another text, and counted as
//! identical, as the count reads the file in the same way.)

use nadb_sql::lexer::{tokenize, Tok, Token};
use nadb_sql::session;
use std::collections::HashMap;

/// Settings that change neither how a file is read nor what is stored.
const PASSED: &[(&str, &str)] = &[
    ("unique_checks", "nadb checks every unique key, always; so does MySQL 8 where it matters"),
    ("transaction_isolation", "a restore reads no rows"),
    ("character_set_results", "answers only"),
    ("sql_notes", "answers only"),
    ("note_verbosity", "answers only (MariaDB)"),
    ("sql_warnings", "answers only"),
    ("sql_quote_show_create", "answers only"),
    ("sql_log_bin", "nadb's log has every write"),
    ("gtid_purged", "of MySQL's own replication"),
    ("default_storage_engine", "nadb has one"),
    ("default_tmp_storage_engine", "nadb has one"),
    ("sql_big_selects", "a limit"),
    ("max_allowed_packet", "a limit"),
    ("max_statement_time", "a limit (MariaDB)"),
    ("max_execution_time", "a limit"),
    ("lock_wait_timeout", "a limit"),
    ("innodb_lock_wait_timeout", "a limit"),
    ("wait_timeout", "a limit"),
    ("interactive_timeout", "a limit"),
    ("net_read_timeout", "a limit"),
    ("net_write_timeout", "a limit"),
];

/// Of a mode that changes nothing here: 5.7 writes it around each trigger.
/// (It was about GRANT.)
const GONE_MODE: &str = "NO_AUTO_CREATE_USER";

/// The collation_connection of nadb's triggers (triggers::CHARSET).
pub const COLLATION: &str = "utf8mb4_0900_ai_ci";

/// How the file is read from here on.
pub struct Reading {
    /// By name, those that are followed.
    now: HashMap<&'static str, String>,
    /// SET @OLD_SQL_MODE = @@SQL_MODE: what it was.
    kept: HashMap<String, String>,
    pub fk_were_off: bool,
    /// A SET says which time zone the times are of.
    pub zone_said: bool,
}

const FOLLOWED: [(&str, &str); 7] = [
    ("autocommit", "1"),
    ("sql_mode", session::DEFAULT_SQL_MODE),
    ("time_zone", "SYSTEM"),
    ("foreign_key_checks", "1"),
    ("character_set_client", "utf8mb4"),
    ("character_set_connection", "utf8mb4"),
    ("collation_connection", COLLATION),
];

impl Default for Reading {
    /// What a connection to MySQL begins with.
    fn default() -> Self {
        Reading { now: FOLLOWED.iter().map(|(n, v)| (*n, v.to_string())).collect(), kept: HashMap::new(), fk_were_off: false, zone_said: false }
    }
}

impl Reading {
    fn has(&self, mode: &str) -> bool {
        self.now["sql_mode"].split(',').any(|m| m == mode)
    }
    /// NO_BACKSLASH_ESCAPES, ANSI_QUOTES: for the splitter.
    pub fn quotes(&self) -> (bool, bool) {
        (self.has("NO_BACKSLASH_ESCAPES"), self.has("ANSI_QUOTES"))
    }
    pub fn foreign_keys(&self) -> bool {
        self.now["foreign_key_checks"] == "1"
    }
    pub fn autocommit(&self) -> bool {
        self.now["autocommit"] == "1"
    }
    pub fn mode(&self) -> &str {
        &self.now["sql_mode"]
    }
    /// The words of the mode for each statement sent.
    pub fn opts(&self) -> String {
        let m = &self.now["sql_mode"];
        let lax = !self.has("STRICT_TRANS_TABLES") && !self.has("STRICT_ALL_TABLES");
        format!(" mode:{}{}", session::mode_bits(m), if lax { " lax" } else { "" })
    }
    /// The character set of the file, if it is none that nadb reads.
    pub fn foreign_set(&self) -> Option<&str> {
        ["character_set_client", "character_set_connection"].iter().map(|n| self.now[n].as_str()).find(|c| !matches!(*c, "utf8mb4" | "utf8mb3" | "utf8" | "binary"))
    }
    /// Its collation_connection, if nadb's triggers have another.
    pub fn other_collation(&self) -> Option<String> {
        Some(self.now["collation_connection"].clone()).filter(|c| c != COLLATION)
    }
    /// Why nothing may be run as it stands: a mode or time zone that would
    /// store something else. (Not told at the SET: mysqldump sets both around
    /// an event, which is not run.)
    pub fn refused(&self) -> Option<String> {
        let mode = self.now["sql_mode"].split(',').find(|m| *m != "NO_BACKSLASH_ESCAPES" && session::sql_mode(m).is_err());
        if let Some(m) = mode {
            return Some(format!("sql_mode {} is set, and nadb restore cannot follow it", m));
        }
        let z = &self.now["time_zone"];
        (!matches!(z.to_ascii_uppercase().as_str(), "SYSTEM" | "UTC" | "+00:00" | "-00:00" | "+0:00" | "ETC/UTC" | "GMT"))
            .then(|| format!("time_zone {} is set, and nadb restore reads times in UTC only: write the dump with mysqldump --tz-utc (its default)", z))
    }

    /// A statement as nadb reads it, in its usual mode.
    pub fn text(&self, bytes: &[u8]) -> Result<String, String> {
        let (plain, ansi) = self.quotes();
        let doubled = plain.then(|| double_backslashes(bytes, ansi));
        let t = crate::rawtext::text(doubled.as_deref().unwrap_or(bytes))?;
        let mode = &self.now["sql_mode"];
        Ok(match nadb_sql::ansi::read(&t, Some(mode))? {
            std::borrow::Cow::Borrowed(_) => t.into_owned(),
            std::borrow::Cow::Owned(o) => o,
        })
    }

    /// Follows a SET. Err: why the file cannot be read on.
    pub fn set(&mut self, sql: &str) -> Result<(), String> {
        let mut toks = tokenize(sql).map_err(|e| e.msg)?;
        toks.retain(|t| !matches!(t.tok, Tok::End | Tok::Sym(";")));
        let mut rest = &toks[1.min(toks.len())..];
        // (All of one SET read what was before it.)
        let before = Reading { now: self.now.clone(), kept: self.kept.clone(), fk_were_off: false, zone_said: false };
        while !rest.is_empty() {
            let end = comma(rest).unwrap_or(rest.len());
            self.one(&before, &rest[..end])?;
            rest = &rest[(end + 1).min(rest.len())..];
        }
        Ok(())
    }

    fn one(&mut self, before: &Reading, part: &[Token]) -> Result<(), String> {
        let word = |i: usize| match part.get(i).map(|t| &t.tok) {
            Some(Tok::Word(w) | Tok::Str(w) | Tok::Quoted(w)) => w.to_ascii_lowercase(),
            _ => String::new(),
        };
        let unknown = |n: &str| Err(format!("SET {}: nadb restore does not know whether it changes how the rows are read or stored; take it out of the file if it does not", n));
        let (mut i, mut global) = (0, false);
        if matches!(word(0).as_str(), "session" | "local" | "global" | "persist" | "persist_only") {
            (i, global) = (1, !matches!(word(0).as_str(), "session" | "local"));
        }
        if word(i) == "transaction" || matches!((word(0).as_str(), word(1).as_str()), ("read", "only" | "write") | ("isolation", "level")) {
            return if word(i + 1) == "read" && word(i + 2) == "only" { unknown("TRANSACTION READ ONLY") } else { Ok(()) };
        }
        // SET NAMES x [COLLATE y], SET CHARACTER SET x.
        let at = match (word(i).as_str(), word(i + 1).as_str()) {
            ("names" | "charset", _) => Some(i + 1),
            ("character", "set") => Some(i + 2),
            _ => None,
        };
        if let Some(at) = at {
            let cs = Some(word(at)).filter(|c| !matches!(c.as_str(), "" | "default")).unwrap_or("utf8mb4".into());
            self.client(&cs)?;
            // (Of another set the usual one is not looked up: it is not nadb's.)
            let named = matches!(part.get(at + 1).map(|t| &t.tok), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("COLLATE")).then(|| word(at + 2)).filter(|c| c != "default");
            let usual = if cs == "utf8mb4" || word(i) == "character" { COLLATION.into() } else { format!("the usual of {}", cs) };
            self.now.insert("collation_connection", named.unwrap_or(usual));
            // (SET CHARACTER SET leaves the connection its database's.)
            self.now.insert("character_set_connection", if word(i) == "names" { cs } else { "utf8mb4".into() });
            return Ok(());
        }
        let mut name = word(i);
        if let Some(n) = name.strip_prefix("@@") {
            let (scope, n) = n.split_once('.').unwrap_or(("", n));
            global |= matches!(scope, "global" | "persist" | "persist_only");
            name = n.to_string();
        }
        if !matches!(part.get(i + 1).map(|t| &t.tok), Some(Tok::Sym("=" | ":="))) {
            return unknown(&name);
        }
        let given = &part[i + 2..];
        if name.starts_with('@') {
            // (Only a setting kept for later: a value of its own could be meant for a row.)
            let of = match given {
                [Token { tok: Tok::Word(w), .. }] if w.starts_with("@@") => w.to_ascii_lowercase(),
                _ => return unknown(&name),
            };
            let of = of.rsplit(['.', '@']).next().unwrap_or_default();
            self.kept.insert(name, before.now.get(of).cloned().unwrap_or_default());
            return Ok(());
        }
        if PASSED.iter().any(|(n, _)| *n == name) {
            return Ok(());
        }
        let Some((key, usual)) = FOLLOWED.iter().find(|(n, _)| *n == name).filter(|_| !global) else {
            // (These two are what they are without a SET.)
            let one = matches!(name.as_str(), "auto_increment_increment" | "auto_increment_offset") && matches!(before.value(given).as_deref(), Some("1"));
            return if one && !global { Ok(()) } else { unknown(&format!("{}{}", if global { "GLOBAL " } else { "" }, name)) };
        };
        let v = if matches!(given, [t] if matches!(&t.tok, Tok::Word(w) if w.eq_ignore_ascii_case("DEFAULT"))) { Some(usual.to_string()) } else { before.value(given) };
        let Some(v) = v else { return Err(format!("SET {}: nadb restore cannot tell to what", name)) };
        match *key {
            "sql_mode" => {
                let mut modes = Vec::new();
                for m in v.split(',').map(|m| m.trim().to_ascii_uppercase()).filter(|m| !m.is_empty() && m != GONE_MODE && m != "0") {
                    // (ANSI and TRADITIONAL stand for others, which may be there by name too.)
                    for m in session::sql_mode(&m).unwrap_or(m).split(',').map(String::from) {
                        if !modes.contains(&m) {
                            modes.push(m);
                        }
                    }
                }
                self.now.insert(key, modes.join(","));
            }
            "foreign_key_checks" | "autocommit" => {
                let on = match v.to_ascii_lowercase().as_str() {
                    "1" | "on" | "true" => "1",
                    "0" | "off" | "false" => "0",
                    _ => return Err(format!("SET {} to {}", key, v)),
                };
                self.fk_were_off |= *key == "foreign_key_checks" && on == "0";
                self.now.insert(key, on.into());
            }
            "character_set_client" => self.client(&v.to_ascii_lowercase())?,
            // (It says the character set of the connection too.)
            "collation_connection" => {
                let c = v.to_ascii_lowercase();
                self.now.insert("character_set_connection", c.split('_').next().unwrap_or_default().to_string());
                self.now.insert(key, c);
            }
            _ => {
                self.zone_said |= !v.eq_ignore_ascii_case("SYSTEM");
                self.now.insert(key, v);
            }
        }
        Ok(())
    }

    fn client(&mut self, cs: &str) -> Result<(), String> {
        // (Half of one of their characters may be a quote or a backslash.)
        if matches!(cs, "big5" | "cp932" | "gbk" | "sjis" | "gb18030") {
            return Err(format!("the dump is written in {}, which nadb does not read. Write it again: mysqldump --default-character-set=utf8mb4", cs));
        }
        self.now.insert("character_set_client", cs.to_string());
        Ok(())
    }

    /// A text, word or number; what is or was set; CONCAT and REPLACE of these.
    fn value(&self, t: &[Token]) -> Option<String> {
        match t {
            [t] => match &t.tok {
                Tok::Word(w) if w.starts_with("@@") => self.now.get(w.to_ascii_lowercase().rsplit(['.', '@']).next()?).cloned(),
                Tok::Word(w) if w.starts_with('@') => self.kept.get(&w.to_ascii_lowercase()).cloned(),
                Tok::Word(w) | Tok::Str(w) | Tok::Quoted(w) | Tok::Num(w) => Some(w.clone()),
                _ => None,
            },
            [Token { tok: Tok::Sym("("), .. }, inner @ .., Token { tok: Tok::Sym(")"), .. }] => match inner {
                [Token { tok: Tok::Word(w), .. }, of @ ..] if w.eq_ignore_ascii_case("SELECT") => self.value(of),
                _ => self.value(inner),
            },
            [Token { tok: Tok::Word(f), .. }, Token { tok: Tok::Sym("("), .. }, args @ .., Token { tok: Tok::Sym(")"), .. }] => {
                let mut vals = Vec::new();
                let mut rest = args;
                while !rest.is_empty() {
                    let end = comma(rest).unwrap_or(rest.len());
                    vals.push(self.value(&rest[..end])?);
                    rest = &rest[(end + 1).min(rest.len())..];
                }
                match (f.to_ascii_uppercase().as_str(), &vals[..]) {
                    ("CONCAT", v) => Some(v.concat()),
                    ("REPLACE", [s, a, b]) if !a.is_empty() => Some(s.replace(a.as_str(), b)),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// The first comma outside parentheses.
fn comma(t: &[Token]) -> Option<usize> {
    let mut depth = 0;
    t.iter().position(|t| {
        match t.tok {
            Tok::Sym("(") => depth += 1,
            Tok::Sym(")") => depth -= 1,
            _ => {}
        }
        depth == 0 && matches!(t.tok, Tok::Sym(","))
    })
}

/// With NO_BACKSLASH_ESCAPES a backslash is itself: as `\\` elsewhere.
fn double_backslashes(b: &[u8], ansi: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len() + 16);
    let mut i = 0;
    while i < b.len() {
        let rest = &b[i..];
        let find = |p: &[u8]| rest.windows(p.len()).position(|w| w == p).map_or(rest.len(), |n| n + p.len());
        let n = match rest {
            [b'#', ..] => find(b"\n"),
            [b'-', b'-', c, ..] if c.is_ascii_whitespace() => find(b"\n"),
            [b'/', b'*', ..] if nadb_sql::lexer::executable(rest).is_none() => nadb_sql::lexer::skipped(rest).unwrap_or(rest.len()),
            [q @ (b'\'' | b'"' | b'`'), text @ ..] => {
                // ('' in it: two texts beside each other, to this.)
                let n = text.iter().position(|c| c == q).map_or(rest.len(), |n| n + 2);
                for &c in &rest[..n] {
                    out.push(c);
                    if c == b'\\' && (*q == b'\'' || *q == b'"' && !ansi) {
                        out.push(c);
                    }
                }
                i += n;
                continue;
            }
            _ => 1,
        };
        out.extend_from_slice(&rest[..n]);
        i += n;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(sets: &[&str]) -> Reading {
        let mut r = Reading::default();
        sets.iter().for_each(|s| r.set(s).unwrap_or_else(|e| panic!("{}: {}", s, e)));
        r
    }

    #[test]
    fn a_quote_in_a_skipped_comment_opens_no_text() {
        assert_eq!(double_backslashes(br"SELECT /*!90705 /* */ ' */ '\' /*!80000 , '\' */", false), br"SELECT /*!90705 /* */ ' */ '\\' /*!80000 , '\\' */");
    }

    #[test]
    fn a_dump_of_mysqldump_and_back() {
        let head = ["/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */", "/*!40101 SET @OLD_COLLATION_CONNECTION=@@COLLATION_CONNECTION */", "/*!50503 SET NAMES utf8mb4 */", "/*!40103 SET @OLD_TIME_ZONE=@@TIME_ZONE */", "/*!40103 SET TIME_ZONE='+00:00' */", "/*!40014 SET @OLD_UNIQUE_CHECKS=@@UNIQUE_CHECKS, UNIQUE_CHECKS=0 */", "/*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */", "/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */", "/*!40111 SET @OLD_SQL_NOTES=@@SQL_NOTES, SQL_NOTES=0 */", "SET @MYSQLDUMP_TEMP_LOG_BIN = @@SESSION.SQL_LOG_BIN", "SET @@SESSION.SQL_LOG_BIN= 0", "SET @@GLOBAL.GTID_PURGED=/*!80000 '+'*/ 'a:1-2'"];
        let mut r = after(&head);
        assert!(!r.foreign_keys() && r.fk_were_off && r.zone_said && !Reading::default().zone_said && r.refused().is_none() && r.foreign_set().is_none());
        assert_eq!(r.opts(), format!(" mode:{} lax", session::mode_bits("NO_AUTO_VALUE_ON_ZERO")));
        let ansi = session::sql_mode("ANSI").unwrap();
        assert_eq!(after(&[&format!("SET sql_mode = '{ansi}'")]).mode(), ansi);
        // Around a trigger (5.7), an event, a view.
        for s in ["/*!50003 SET @saved_sql_mode       = @@sql_mode */", "/*!50003 SET sql_mode              = 'STRICT_TRANS_TABLES,NO_AUTO_CREATE_USER,ALLOW_INVALID_DATES' */", "/*!50106 SET @save_time_zone= @@TIME_ZONE */", "/*!50003 SET time_zone = 'Europe/Paris' */", "/*!50001 SET @saved_cs_client = @@character_set_client */", "/*!50001 SET character_set_client = latin1 */"] {
            r.set(s).unwrap();
        }
        assert!(r.refused().unwrap().contains("ALLOW_INVALID_DATES") && r.foreign_set() == Some("latin1"));
        for s in ["/*!50003 SET sql_mode = @saved_sql_mode */", "SET time_zone=@save_time_zone", "SET character_set_client = @saved_cs_client"] {
            r.set(s).unwrap();
        }
        assert!(r.refused().is_none() && r.foreign_set().is_none() && r.opts().ends_with(" lax"));
        for s in ["/*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */", "/*!40101 SET SQL_MODE=@OLD_SQL_MODE */", "/*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */", "/*!40014 SET UNIQUE_CHECKS=@OLD_UNIQUE_CHECKS */", "/*!40101 SET CHARACTER_SET_CLIENT=@OLD_CHARACTER_SET_CLIENT */", "/*!40101 SET COLLATION_CONNECTION=@OLD_COLLATION_CONNECTION */"] {
            r.set(s).unwrap();
        }
        assert!(r.foreign_keys() && r.opts() == " mode:0" && r.foreign_set().is_none());
    }

    #[test]
    fn modes_in_every_form() {
        for s in ["SET sql_mode='NO_BACKSLASH_ESCAPES'", "SET SESSION sql_mode = no_backslash_escapes", "SET @@sql_mode := \"ansi,NO_BACKSLASH_ESCAPES\"", "set @@session.sql_mode=concat(@@sql_mode, ',NO_BACKSLASH_ESCAPES')", "SET sql_mode=(SELECT CONCAT(@@sql_mode,',NO_BACKSLASH_ESCAPES'))", "/*!40101 SET LOCAL SQL_MODE='NO_BACKSLASH_ESCAPES' */"] {
            assert!(after(&[s]).quotes().0, "{}", s);
        }
        let r = after(&["SET sql_mode=NO_BACKSLASH_ESCAPES"]);
        assert_eq!(r.text(b"INSERT INTO t VALUES ('a\\b','c\\',\"\\\"\"x\") -- '\\\n").unwrap(), "INSERT INTO t VALUES ('a\\\\b','c\\\\',\"\\\\\"\"x\") -- '\\\n");
        let r = after(&["SET sql_mode='ANSI_QUOTES,PIPES_AS_CONCAT,NO_BACKSLASH_ESCAPES'"]);
        assert_eq!(r.text(b"SELECT \"a\\\", '\\' || 'x'").unwrap(), "SELECT `a\\`, '\\\\' |\u{1} 'x'");
        assert!(r.refused().is_none() && r.quotes() == (true, true));
        assert!(after(&["SET sql_mode=REPLACE(@@sql_mode,'STRICT_TRANS_TABLES','')"]).opts().ends_with(" lax"));
        assert!(after(&["SET sql_mode=''", "SET sql_mode=DEFAULT"]).opts() == " mode:0");
        for m in ["HIGH_NOT_PRECEDENCE", "NO_UNSIGNED_SUBTRACTION", "PAD_CHAR_TO_FULL_LENGTH", "TIME_TRUNCATE_FRACTIONAL", "NO_SUCH_MODE"] {
            assert!(after(&[&format!("SET sql_mode='ANSI_QUOTES,{}'", m)]).refused().unwrap().contains(m));
        }
    }

    #[test]
    fn what_is_not_known_stops() {
        for s in ["SET auto_increment_increment=2", "SET @@auto_increment_offset=5", "SET timestamp=1", "SET insert_id=7", "SET @a=1", "SET @a='x', sql_notes=0", "SET explicit_defaults_for_timestamp=0", "SET PASSWORD = 'x'", "SET GLOBAL sql_mode=''", "SET sql_mode=@never_kept", "SET sql_mode=LOWER('x')", "SET NAMES gbk", "SET quux=1", "SET collation_server=latin1_bin"] {
            assert!(Reading::default().set(s).is_err(), "{}", s);
        }
        for s in ["SET autocommit=0", "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ", "SET auto_increment_increment=1", "SET NAMES 'utf8' COLLATE 'utf8_general_ci'", "SET default_storage_engine=InnoDB"] {
            assert!(Reading::default().set(s).is_ok(), "{}", s);
        }
        assert_eq!(after(&["SET NAMES latin1"]).foreign_set(), Some("latin1"));
        assert_eq!(after(&["SET collation_connection=latin1_swedish_ci"]).foreign_set(), Some("latin1"));
        assert_eq!(after(&["SET NAMES ascii"]).foreign_set(), Some("ascii"));
        assert!(after(&["SET time_zone='+02:00'"]).refused().unwrap().contains("+02:00"));
    }
}
