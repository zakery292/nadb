//! Streams a SQL script (e.g. a multi-GB mysqldump) one statement at a time,
//! without holding the file in memory. Semicolons inside quotes and comments
//! do not end a statement. Comments are kept (the parser skips them, and
//! `/*!40101 ... */` is SQL). It reads as the mysql client does (each case
//! asked of the client 8.0.46): DELIMITER at the start of a line, `\\d`,
//! `\\g`, a mark of UTF-8 in front of the file. Where the client would not
//! take a DELIMITER, or it cannot be told what was meant, a piece says `stop`:
//! what follows could be the inside of a stored routine.

use std::io::{self, BufRead};

use crate::lexer::Skipped;

pub struct Statements<R> {
    r: R,
    line: Vec<u8>,
    pos: usize,
    /// Of `line`, from 1.
    no: u64,
    delimiter: Vec<u8>,
    /// NO_BACKSLASH_ESCAPES, ANSI_QUOTES.
    quotes: (bool, bool),
    /// A piece said `stop`: there is no other.
    stopped: bool,
    /// First and last lines of mysqldump ("-- MySQL dump", "-- Dump completed").
    dumps: (u32, u32),
    pub bytes_read: u64,
}

/// A statement of the file.
#[derive(Debug, Default)]
pub struct Piece {
    /// (Bytes: a dump writes some values in another character set.)
    pub text: Vec<u8>,
    /// Where it begins (comments before it aside).
    pub line: u64,
    /// The file ended before its delimiter came, inside a text or a comment,
    /// or while another delimiter than `;` was in force.
    pub open: bool,
    /// It was the last, without its `;`.
    pub last: bool,
    /// Why the rest of the file must not be read as statements.
    pub stop: Option<String>,
}

impl<R: BufRead> Statements<R> {
    pub fn new(r: R) -> Self {
        Statements { r, line: Vec::new(), pos: 0, no: 0, delimiter: b";".to_vec(), quotes: (false, false), stopped: false, dumps: (0, 0), bytes_read: 0 }
    }

    /// The file is read on with this sql_mode: a backslash is itself, "a" is
    /// a name.
    pub fn read_as(&mut self, no_backslash_escapes: bool, ansi_quotes: bool) {
        self.quotes = (no_backslash_escapes, ansi_quotes);
    }

    /// The line that was read last.
    pub fn line(&self) -> u64 {
        self.no
    }

    /// At the end: does a dump of mysqldump lack its last line?
    pub fn cut_off(&self) -> bool {
        self.dumps.0 > self.dumps.1
    }

    /// Passes over the rest of the file: its last line.
    pub fn to_the_end(&mut self) -> io::Result<u64> {
        loop {
            self.line.clear();
            self.pos = 0;
            if self.r.read_until(b'\n', &mut self.line)? == 0 {
                return Ok(self.no);
            }
            self.no += 1;
        }
    }
}

/// What DELIMITER is followed by: a word, or a text in quotes; the client
/// passes over what stands behind it, and takes 15 bytes at most.
fn delimiter(rest: &[u8]) -> Result<Vec<u8>, String> {
    let rest = rest.trim_ascii();
    let mut d = match rest.first() {
        Some(q @ (b'\'' | b'"' | b'`')) => rest[1..].split(|c| c == q).next(),
        _ => rest.split(|c| c.is_ascii_whitespace()).next(),
    }
    .unwrap_or_default()
    .to_vec();
    if d.is_empty() || d.contains(&b'\\') {
        return Err("DELIMITER is followed by none that the mysql client takes".into());
    }
    d.truncate(15);
    Ok(d)
}

/// The rest of a line that begins with this word, if it does.
fn after<'a>(line: &'a [u8], word: &str) -> Option<&'a [u8]> {
    let l = line.trim_ascii_start();
    let (w, rest) = l.split_at_checked(word.len())?;
    (w.eq_ignore_ascii_case(word.as_bytes()) && rest.first().is_none_or(|c| c.is_ascii_whitespace())).then_some(rest)
}

/// The statements of one text already in memory, as slices of it (the
/// same rules as `Statements`, without copying: a COM_QUERY of one 8 MiB
/// INSERT was copied four times by the streaming splitter). Each slice is
/// trimmed and excludes its ';'; empty statements are left out.
pub fn split_str(text: &str) -> Vec<&str> {
    // (Most have no `;` at all: nothing ends before the text does.)
    if !text.contains(';') {
        let all = text.trim();
        return if all.is_empty() { Vec::new() } else { vec![all] };
    }
    // (And many have one, at their end. In a comment it would end nothing, and
    // in a CREATE what ends it is asked below.)
    if let Some(all) = text.trim_ascii_end().strip_suffix(';').filter(|s| !s.contains(';') && matches!(s.as_bytes().first(), Some(b's' | b'S' | b'i' | b'I' | b'u' | b'U' | b'd' | b'D'))) {
        if !all.contains('#') && !all.contains("--") && !all.contains("/*") && !open(all) {
            return vec![all.trim()];
        }
    }
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut st = St::Code;
    let mut esc = false;
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        // (The first `;` of a CREATE TRIGGER: it may have others within.)
        if c == b';' && st == St::Code && crate::parser::trigger::begins(&text[start..i]) {
            i = start + crate::parser::trigger::length(&text[start..]);
            out.push(text[start..i].trim());
            // (A dump's /*!50003 ... END; */: the mark behind the `;` ends it.)
            let mut next = (i + 1).min(b.len());
            while let Some(at) = text[next..].trim_start().strip_prefix("*/").map(|r| b.len() - r.len()) {
                if !crate::parser::trigger::closes(&text[start..at]) {
                    break;
                }
                next = at;
            }
            (start, i) = (next, next);
            continue;
        }
        let next = b.get(i + 1).copied();
        i += 1;
        match st {
            St::Code => match c {
                b'/' if next == Some(b'*') => {
                    let rest = &b[i - 1..];
                    i += crate::lexer::executable(rest).or_else(|| crate::lexer::skipped(rest)).unwrap_or(rest.len()) - 1;
                }
                b'\'' | b'"' | b'`' => st = St::Quote(c),
                b'#' => st = St::Line,
                // "-- " needs whitespace (or the end of the line) after it.
                b'-' if next == Some(b'-') && b.get(i + 1).is_none_or(|x| x.is_ascii_whitespace()) => st = St::Line,
                b';' => {
                    let s = text[start..i - 1].trim();
                    if !s.is_empty() {
                        out.push(s);
                    }
                    start = i;
                }
                _ => {}
            },
            St::Quote(q) => {
                if esc {
                    esc = false;
                } else if c == b'\\' && q != b'`' {
                    esc = true;
                } else if c == q {
                    st = St::Code;
                }
            }
            St::Line => {
                if c == b'\n' {
                    st = St::Code;
                }
            }
            St::Block(_) => {} // (passed over at once)
        }
    }
    let s = text[start..].trim();
    if !s.is_empty() {
        out.push(s);
    }
    out
}

/// Does a text without a comment end within quotes?
fn open(text: &str) -> bool {
    let (mut within, mut skip) = (None, false);
    for c in text.bytes() {
        match within {
            _ if skip => skip = false,
            None if matches!(c, b'\'' | b'"' | b'`') => within = Some(c),
            Some(q) if c == b'\\' && q != b'`' => skip = true,
            Some(q) if c == q => within = None,
            _ => {}
        }
    }
    within.is_some()
}

#[cfg(test)]
mod split_str_tests {
    /// The short way for one statement gives what the walk gives.
    #[test]
    fn one_statement_is_split_as_any() {
        let mut x = 7u64;
        let mut short = 0;
        for _ in 0..300_000 {
            let mut next = |n: u64| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((x >> 33) % n) as usize
            };
            let parts = ["a", " ", "'", "\"", "`", "\\", ";", "-", "#", "/*", "*/", "\n", "é", "1", "\u{a0}"];
            let mut t = ["SELECT", "insert", " UPDATE", "x", "CREATE TRIGGER", ""][next(6)].to_string();
            (0..next(9)).for_each(|_| t += parts[next(15)]);
            t += ["", ";", "; ", ";\n"][next(4)];
            // (The same behind another one: it cannot take the short way.)
            let (one, both) = (super::split_str(&t), super::split_str(&format!("SELECT 7;{t}")).split_off(1).join("|"));
            assert_eq!(one.join("|"), both, "{t:?}");
            short += usize::from(one.len() == 1 && t.trim_end().ends_with(';'));
        }
        assert!(short > 20_000, "{short}");
    }

    /// A driver sends a trigger as one query, `;` within it and all.
    #[test]
    fn a_trigger_is_one_statement() {
        let t = "CREATE TRIGGER x AFTER INSERT ON t FOR EACH ROW BEGIN\n -- a; b\n IF NEW.a > 1 THEN UPDATE u SET b = ';' WHERE id = NEW.a; END IF; END";
        assert_eq!(super::split_str(t), [t]);
        assert_eq!(super::split_str(&format!("SELECT 1; {};\n SELECT 2;", t)), ["SELECT 1", t, "SELECT 2"]);
        let one = "/* a; */ CREATE DEFINER=`a`@`%` TRIGGER x BEFORE UPDATE ON t FOR EACH ROW SET NEW.a = 1";
        assert_eq!(super::split_str(&format!("{};SELECT 2", one)), [one, "SELECT 2"]);
        let dumped = "/*!50003 CREATE*/ /*!50017 DEFINER=`a`@`%`*/ /*!50003 TRIGGER x BEFORE UPDATE ON t FOR EACH ROW BEGIN SET NEW.a = 1; SET NEW.b = 2; END */";
        assert_eq!(super::split_str(&format!("{};SELECT 2", dumped)), [dumped, "SELECT 2"]);
        // Not read: all that follows could be of its body.
        for bad in ["CREATE TRIGGER x AFTER INSERT ON t FOR EACH ROW BEGIN WHILE 1 DO DELETE FROM u; END WHILE; END; DELETE FROM t", "CREATE TRIGGER x AFTER INSERT ON t FOR EACH ROW l: BEGIN DELETE FROM u; END; DELETE FROM t"] {
            assert_eq!(super::split_str(bad), [bad]);
        }
        // However far its second word is, and whatever stands in front.
        let body = "TRIGGER x AFTER INSERT ON t FOR EACH ROW BEGIN DELETE FROM u; DELETE FROM w; END";
        for head in [format!("CREATE /*{}*/ ", " ".repeat(3000)), "/*!50003 */ CREATE ".into(), "/*/ */ CREATE ".into(), "-- c;\n# d;\nCREATE\n".into(), format!("CREATE {} DEFINER=CURRENT_USER ( ) ", "/*!50003 */".repeat(40)), "CREATE DEFINER='a' @ 'b' ".into(), "CREATE DEFINER=a@localhost ".into(), "CREATE DEFINER=a ".into()] {
            let t = head.clone() + body;
            assert_eq!(super::split_str(&format!("{};SELECT 2", t)), [t.as_str(), "SELECT 2"], "{:.80}", head);
        }
        // As a dump writes it, whole or in parts; one mark too many is told.
        for t in [format!("/*!50003 CREATE {}", body), format!("/*!50003 CREATE*/ /*!50017 DEFINER=`a`@`%`*/ /*!50003 {}", body)] {
            assert_eq!(super::split_str(&format!("{}; */;\nSELECT 2", t)), [t.as_str(), "SELECT 2"]);
            assert_eq!(super::split_str(&format!("{}; */ */;SELECT 2", t)), [t.as_str(), "*/", "SELECT 2"]);
        }
        assert_eq!(super::split_str(&format!("CREATE {}; */ SELECT 2", body)), [format!("CREATE {}", body).as_str(), "*/ SELECT 2"]);
        // Behind one of many tokens, and before what cannot be read.
        let long = format!("CREATE {}", body.replace("END", &"UPDATE u SET a = 1; ".repeat(500))) + "END";
        assert_eq!(super::split_str(&format!("{};{};SELECT 2 : 3", long, long)), [long.as_str(), &long, "SELECT 2 : 3"]);
    }

    /// Not one, whatever is in it or behind it (review of 65c08b9).
    #[test]
    fn what_is_no_trigger_is_split_as_ever() {
        for one in [
            "CREATE TABLE `trigger` (a INT)", "CREATE TABLE ev (id INT PRIMARY KEY, `trigger` INT)", "CREATE TABLE t (a INT) COMMENT='trigger'", "CREATE VIEW v AS SELECT 'trigger'", "CREATE INDEX trigger ON t (a)",
            "CREATE DEFINER=CURRENT_USER VIEW v AS SELECT t.trigger FROM t", "CREATE DEFINER=CURRENT_USER() VIEW d.trigger AS SELECT 1", "CREATE DEFINER=`a`@`%` VIEW v AS SELECT 1 trigger", "CREATE DEFINER=trigger VIEW v AS SELECT 1", "CREATE DEFINER=a@trigger VIEW v AS SELECT 1",
        ] {
            for behind in ["INSERT INTO ev VALUES (1, 2)", "SELECT 2 : 3", "SELECT 'x", "SELECT 1 /* open"] {
                assert_eq!(super::split_str(&format!("{}; DELETE FROM t; {}", one, behind)), [one, "DELETE FROM t", behind]);
            }
        }
    }

    /// Eight times the text takes about eight times as long, not 64 times.
    #[test]
    fn a_long_text_takes_as_long_as_it_is() {
        let time = |text: String, n: usize| {
            (0..3).map(|_| {
                let t = std::time::Instant::now();
                assert_eq!(super::split_str(&text).len(), n);
                t.elapsed()
            }).min().unwrap()
        };
        let trigger = |i: usize| format!("CREATE TRIGGER g{} AFTER INSERT ON t FOR EACH ROW BEGIN UPDATE u SET a = 1; END;", i);
        let named = |i: usize| format!("CREATE TABLE trigger_log{} (id INT PRIMARY KEY, a VARCHAR(20), b INT);", i);
        let unread = |i: usize| if i == 0 { "CREATE TABLE trigger_log (a INT);".repeat(20) } else { "INSERT INTO t VALUES (1,'abc',2.5);".into() };
        let kinds: [(&dyn Fn(usize) -> String, usize); 3] = [(&trigger, 0), (&named, 0), (&unread, 19)];
        for (k, (of, more)) in kinds.into_iter().enumerate() {
            let text = |n: usize| (0..n).map(of).collect::<String>();
            // (A busy machine can spoil one comparison, not five; 64 times fails all.)
            let tries: Vec<_> = (0..5).map(|_| (time(text(1000), 1000 + more), time(text(8000), 8000 + more))).take_while(|(one, eight)| *eight >= *one * 24).collect();
            assert!(tries.len() < 5, "text {}: once and eight times as long: {:?}", k, tries);
        }
    }

    #[test]
    fn same_statements_as_the_streaming_splitter() {
        let cases = [
            "SELECT 1",
            "SELECT 1; SELECT 2;",
            "INSERT INTO t VALUES ('a;b', \"c;d\", `e;f`); SELECT 'it\\'s; ok'",
            "SELECT 1 -- comment; still comment\n; SELECT 2",
            "SELECT 1 --x; SELECT 2",
            "SELECT 1 # hash; comment\n;SELECT 3",
            "/* a; b */ SELECT 1; /*!40101 SET x=1 */;",
            "SELECT 'a''b;c'; ;; SELECT 4",
            "SELECT 1 --\n; SELECT 5",
            "   ;  ",
        ];
        for c in cases {
            let streamed: Vec<String> = super::tests::texts(c.as_bytes());
            let sliced: Vec<&str> = super::split_str(c);
            assert_eq!(sliced, streamed, "{:?}", c);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum St {
    Code,
    Quote(u8),
    Line,
    Block(Skipped),
}

impl<R: BufRead> Iterator for Statements<R> {
    type Item = io::Result<Piece>;

    fn next(&mut self) -> Option<io::Result<Piece>> {
        let p = if self.stopped { None } else { self.piece() };
        self.stopped = matches!(&p, Some(Ok(p)) if p.stop.is_some()) || p.is_none();
        p
    }
}

impl<R: BufRead> Statements<R> {
    fn piece(&mut self) -> Option<io::Result<Piece>> {
        let mut st = St::Code;
        let mut esc = false;
        let mut out = Piece::default();
        // (out.line: 0 as long as there are only comments.)
        let stop = |mut out: Piece, no: u64, why: String| {
            out.line = if out.line == 0 { no } else { out.line };
            out.stop = Some(why);
            Some(Ok(out))
        };
        loop {
            if self.pos >= self.line.len() {
                self.line.clear();
                self.pos = 0;
                match self.r.read_until(b'\n', &mut self.line) {
                    Err(e) => return Some(Err(e)),
                    Ok(0) => {
                        if out.line == 0 && !matches!(st, St::Block(_)) {
                            return None;
                        }
                        out.line = out.line.max(1);
                        out.last = true;
                        out.open = !matches!(st, St::Code | St::Line) || self.delimiter != b";";
                        return Some(Ok(out));
                    }
                    Ok(n) => self.bytes_read += n as u64,
                }
                self.no += 1;
                if self.no == 1 {
                    if self.line.starts_with(b"\xff\xfe") || self.line.starts_with(b"\xfe\xff") || self.line.iter().take(8).any(|c| *c == 0) {
                        return stop(out, 1, "the file is written in UTF-16 (the > of PowerShell does that): write it again with mysqldump --result-file=FILE".into());
                    }
                    if self.line.starts_with(b"\xef\xbb\xbf") {
                        self.pos = 3; // (a mark of UTF-8)
                    }
                }
                if st == St::Code {
                    let l = &self.line[self.pos..];
                    self.dumps.0 += (l.starts_with(b"-- MySQL dump ") || l.starts_with(b"-- MariaDB dump ")) as u32;
                    self.dumps.1 += l.starts_with(b"-- Dump completed") as u32;
                    if let Some(rest) = after(l, "DELIMITER") {
                        if out.line > 0 {
                            return stop(out, self.no, format!("DELIMITER stands within a statement (line {})", self.no));
                        }
                        match delimiter(rest) {
                            Ok(d) => self.delimiter = d,
                            Err(why) => return stop(out, self.no, why),
                        }
                        self.pos = self.line.len();
                        out.text.clear();
                        continue;
                    }
                    // (The client's own USE needs no delimiter.)
                    if out.line == 0 && after(l, "USE").is_some() && !l.windows(self.delimiter.len()).any(|w| w == self.delimiter) {
                        out.text = l.trim_ascii().to_vec();
                        out.line = self.no;
                        self.pos = self.line.len();
                        return Some(Ok(out));
                    }
                }
            }
            while self.pos < self.line.len() {
                let c = self.line[self.pos];
                let next = self.line.get(self.pos + 1).copied();
                self.pos += 1;
                match st {
                    St::Code if c == self.delimiter[0] && self.line[self.pos - 1..].starts_with(&self.delimiter) => {
                        self.pos += self.delimiter.len() - 1;
                        if out.line > 0 {
                            return Some(Ok(out));
                        }
                        out.text.clear();
                        continue;
                    }
                    St::Code if c == b'\\' && next != Some(b'N') => {
                        match next {
                            Some(b'g' | b'G') => {
                                self.pos += 1;
                                if out.line > 0 {
                                    return Some(Ok(out));
                                }
                            }
                            Some(b'd') if out.line == 0 => {
                                match delimiter(&self.line[self.pos + 1..]) {
                                    Ok(d) => self.delimiter = d,
                                    Err(why) => return stop(out, self.no, why),
                                }
                                self.pos = self.line.len();
                            }
                            _ => return stop(out, self.no, format!("a command of the mysql client stands in line {}: \\{}", self.no, next.map_or(' ', char::from))),
                        }
                        out.text.clear();
                        continue;
                    }
                    St::Code => match c {
                        b'#' => st = St::Line,
                        b'-' if next == Some(b'-') && self.line.get(self.pos + 1).is_none_or(|x| x.is_ascii_whitespace()) => st = St::Line,
                        // Only active version comments and hints contain SQL.
                        b'/' if next == Some(b'*') && self.line.get(self.pos + 1) != Some(&b'+') && crate::lexer::executable(&self.line[self.pos - 1..]).is_none() => {
                            let (at, n) = Skipped::open(&self.line[self.pos - 1..]);
                            st = St::Block(at);
                            out.text.extend_from_slice(&self.line[self.pos - 1..self.pos - 1 + n]);
                            self.pos += n - 1;
                            continue;
                        }
                        c if c.is_ascii_whitespace() => {}
                        c => {
                            if out.line == 0 {
                                out.line = self.no;
                            }
                            if matches!(c, b'\'' | b'"' | b'`') {
                                st = St::Quote(c);
                            }
                        }
                    },
                    St::Quote(q) => {
                        if esc {
                            esc = false;
                        } else if c == b'\\' && q != b'`' && !self.quotes.0 && !(q == b'"' && self.quotes.1) {
                            esc = true;
                        } else if c == q {
                            st = St::Code;
                        }
                    }
                    St::Line => {
                        if c == b'\n' {
                            st = St::Code;
                        }
                    }
                    St::Block(ref mut at) => {
                        if at.ends(c) {
                            st = St::Code;
                        }
                    }
                }
                out.text.push(c);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (A piece that stops: "stop at LINE".)
    pub(super) fn texts(src: &[u8]) -> Vec<String> {
        Statements::new(src)
            .map(|p| p.unwrap())
            .map(|p| if p.stop.is_some() { format!("stop at {}", p.line) } else { String::from_utf8(p.text.trim_ascii().to_vec()).unwrap() })
            .collect()
    }

    /// Each as the mysql client 8.0.46 reads it, or a stop.
    #[test]
    fn delimiters_as_the_client_reads_them() {
        for first in ["DELIMITER $$", "delimiter $$", "  DeLiMiTeR   $$  ", "\tDELIMITER\t$$", "DELIMITER $$\r", "DELIMITER \"$$\"", "DELIMITER '$$' x", "DELIMITER $$ -- comment", "DELIMITER $$ ;", "\\d $$", "\\d$$", "\u{feff}DELIMITER $$", "-- x\nDELIMITER $$", "# x\n/* y\nz */\nDELIMITER $$", "/*;*/;;\nDELIMITER $$"] {
            assert_eq!(texts(format!("{}\nCREATE PROCEDURE p() BEGIN a; b; END$$\nDELIMITER ;\nSELECT 1;SELECT 2", first).as_bytes()), ["CREATE PROCEDURE p() BEGIN a; b; END", "SELECT 1", "SELECT 2"], "{:?}", first);
        }
        // Where the client takes none, or refuses it.
        for (src, line) in [("SELECT 0\nDELIMITER $$\nx;", 1), ("\n\nDELIMITER\nx;", 3), ("DELIMITER \\\\\nx;", 1), ("DELIMITER '\nx;", 1), ("SELECT 1;\n\\! ls\n;", 2), ("SELECT 1;\n\\. other.sql\n", 2), ("D\0E\0L\0", 1)] {
            assert_eq!(texts(src.as_bytes()).last().unwrap(), &format!("stop at {}", line), "{:?}", src);
        }
        assert_eq!(texts(b"SELECT 1;\n\xef\xbb\xbfDELIMITER $$\nx; y$$")[1], "\u{feff}DELIMITER $$\nx");
        assert_eq!(texts(b"SELECT 0; DELIMITER $$\nx; y$$")[1], "DELIMITER $$\nx");
        assert_eq!(texts(b"\xff\xfeD\0"), ["stop at 1"]);
        assert_eq!(texts(b"SELECT 1\\g SELECT '\\g', \\N\\G SELECT 3"), ["SELECT 1", "SELECT '\\g', \\N", "SELECT 3"]);
        assert_eq!(texts(b"use a\nSELECT 1;use b; SELECT '\nDELIMITER $$\n;'; /* \nDELIMITER $$\n*/ x;"), ["use a", "SELECT 1", "use b", "SELECT '\nDELIMITER $$\n;'", "/* \nDELIMITER $$\n*/ x"]);
        assert_eq!(texts(b"/*!50003 SELECT '*/;' /* ; */ */; /*/;*/ y;"), ["/*!50003 SELECT '*/;' /* ; */ */", "/*/;*/ y"]);
        let mut s = Statements::new(&b"SELECT 'a\\'; SELECT \"b\\\"; x"[..]);
        s.read_as(true, false);
        assert_eq!(s.map(|p| String::from_utf8(p.unwrap().text.trim_ascii().to_vec()).unwrap()).collect::<Vec<_>>(), ["SELECT 'a\\'", "SELECT \"b\\\"", "x"]);
        // The end of the file within one, and the lines.
        let mut s = Statements::new(&b"SELECT 1;\nDELIMITER $$\n-- c\nCREATE x;\nSELECT 2;\nDELIMITER ;\n\n"[..]);
        assert!(!s.next().unwrap().unwrap().open);
        let p = s.next().unwrap().unwrap();
        assert!(p.stop.is_some() && p.line == 4 && s.to_the_end().unwrap() == 7);
        let p = Statements::new(&b"SELECT 'a\nb"[..]).next().unwrap().unwrap();
        assert!(p.open && p.last && p.line == 1);
        let p = Statements::new(&b"SELECT 1 -- x"[..]).next().unwrap().unwrap();
        assert!(!p.open && p.last);
    }

    #[test]
    fn future_comment_does_not_split_a_dump() {
        assert_eq!(texts(b"SELECT 1 /*!90705 ; SELECT 2 */; SELECT 3;"), ["SELECT 1 /*!90705 ; SELECT 2 */", "SELECT 3"]);
    }

    #[test]
    fn splits_dump_text() {
        let src = "-- a comment; with semicolon\n/*!40101 SET NAMES utf8mb4 */;\nINSERT INTO t VALUES (1,'a;b'),(2,'it\\'s;'); INSERT INTO t VALUES (3,\"x\");\n/* multi\nline; */ CREATE TABLE `x;y` (a int);\n";
        let got = texts(src.as_bytes());
        assert_eq!(got.len(), 4, "{:#?}", got);
        assert!(got[0].ends_with("SET NAMES utf8mb4 */"));
        assert_eq!(got[1], "INSERT INTO t VALUES (1,'a;b'),(2,'it\\'s;')");
        assert_eq!(got[2], "INSERT INTO t VALUES (3,\"x\")");
        assert!(got[3].ends_with("CREATE TABLE `x;y` (a int)"));
    }

    /// What stands in a routine was run as statements of the dump: an
    /// INSERT put its row in, a DROP TABLE took a table away.
    #[test]
    fn a_routine_is_one_statement() {
        let src = "SET a=1 ;\n-- of routines\nDELIMITER ;;\nCREATE PROCEDURE p()\nBEGIN\n  INSERT INTO t VALUES (9); DROP TABLE k;\n  SELECT ';;';\nEND ;;\ndelimiter ;\n\
                   INSERT INTO t VALUES ('\nDELIMITER x\n');\nDELIMITER $$\n/*!50003 CREATE*/ /*!50003 TRIGGER g BEFORE INSERT ON t FOR EACH ROW BEGIN SET @a=1; END */$$\nDELIMITER ;\nSELECT 1";
        let got = texts(src.as_bytes());
        assert_eq!(got.len(), 5, "{:#?}", got);
        assert!(got[1].starts_with("CREATE PROCEDURE p()") && got[1].ends_with("SELECT ';;';\nEND"));
        assert_eq!(got[2], "INSERT INTO t VALUES ('\nDELIMITER x\n')");
        assert!(got[3].ends_with("END */"));
        assert_eq!(got[4], "SELECT 1");
    }
}
