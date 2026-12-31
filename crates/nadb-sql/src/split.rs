//! Streams a SQL script (e.g. a multi-GB mysqldump) one statement at a time,
//! without holding the file in memory. Semicolons inside quotes and comments
//! do not end a statement. Comments are kept (the parser skips them, and
//! `/*!40101 ... */` is SQL). It reads as the mysql client does (each case
//! asked of the client 8.0.46): DELIMITER at the start of a line, `\\d`,
//! `\\g`, a mark of UTF-8 in front of the file. Where the client would not
//! take a DELIMITER, or it cannot be told what was meant, a piece says `stop`:
//! what follows could be the inside of a stored routine.

use std::io::{self, BufRead};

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
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut st = St::Code;
    let mut esc = false;
    let mut prev = 0u8;
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        // (Before the first `;` of a CREATE TRIGGER: it has others within.)
        if c == b';' && st == St::Code && makes_a_trigger(&text[start..i]) {
            if let Some(n) = crate::parser::trigger::length(&text[start..]).filter(|n| start + n > i) {
                i = start + n;
                prev = 0;
                if i == b.len() {
                    break;
                }
                out.push(text[start..i].trim());
                start = i + 1;
                i = start;
                continue;
            }
        }
        let next = b.get(i + 1).copied();
        i += 1;
        match st {
            St::Code => match c {
                b'\'' | b'"' | b'`' => st = St::Quote(c),
                b'#' => st = St::Line,
                // "-- " needs whitespace (or the end of the line) after it.
                b'-' if next == Some(b'-') && b.get(i + 1).is_none_or(|x| x.is_ascii_whitespace()) => st = St::Line,
                b'*' if prev == b'/' => st = St::Block,
                b';' => {
                    let s = text[start..i - 1].trim();
                    if !s.is_empty() {
                        out.push(s);
                    }
                    start = i;
                    prev = 0;
                    continue;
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
            St::Block => {
                if c == b'/' && prev == b'*' {
                    st = St::Code;
                    prev = 0;
                    continue;
                }
            }
        }
        prev = c;
    }
    let s = text[start..].trim();
    if !s.is_empty() {
        out.push(s);
    }
    out
}

/// Can this be the beginning of a CREATE TRIGGER? (Asked of every statement
/// of a text with several: cheap, and right only with `trigger::length`.)
fn makes_a_trigger(s: &str) -> bool {
    let mut words = s.as_bytes();
    // Comments in front, and the marks of /*!50003 ... */.
    loop {
        words = words.trim_ascii_start();
        let skip = match words {
            [b'/', b'*', b'!', rest @ ..] => 3 + rest.iter().take_while(|c| c.is_ascii_digit()).count(),
            [b'/', b'*', rest @ ..] => rest.windows(2).position(|w| w == b"*/").map_or(words.len(), |n| n + 4),
            [b'#', ..] | [b'-', b'-', ..] => words.iter().position(|c| *c == b'\n').map_or(words.len(), |n| n + 1),
            _ => break,
        };
        words = &words[skip..];
    }
    words.get(..6).is_some_and(|w| w.eq_ignore_ascii_case(b"CREATE")) && words.windows(7).take(1000).any(|w| w.eq_ignore_ascii_case(b"TRIGGER"))
}

#[cfg(test)]
mod split_str_tests {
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
        // Not one, whatever is in it.
        assert_eq!(super::split_str("CREATE TABLE `trigger` (a INT); SELECT 2"), ["CREATE TABLE `trigger` (a INT)", "SELECT 2"]);
        assert_eq!(super::split_str("CREATE VIEW v AS SELECT 'trigger'; DELETE FROM t"), ["CREATE VIEW v AS SELECT 'trigger'", "DELETE FROM t"]);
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
    Block,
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
        let mut prev = 0u8;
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
                        if out.line == 0 && st != St::Block {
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
                        prev = 0;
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
                        prev = 0;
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
                        prev = 0;
                        continue;
                    }
                    St::Code => match c {
                        b'#' => st = St::Line,
                        b'-' if next == Some(b'-') && self.line.get(self.pos + 1).is_none_or(|x| x.is_ascii_whitespace()) => st = St::Line,
                        // (/*! and /*+: what is in them is read as the rest.)
                        b'/' if next == Some(b'*') && !matches!(self.line.get(self.pos + 1), Some(b'!' | b'+')) => {
                            st = St::Block;
                            out.text.extend_from_slice(b"/*");
                            self.pos += 1;
                            prev = 0;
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
                    St::Block => {
                        if c == b'/' && prev == b'*' {
                            st = St::Code;
                            out.text.push(c);
                            prev = 0;
                            continue;
                        }
                    }
                }
                out.text.push(c);
                prev = c;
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
