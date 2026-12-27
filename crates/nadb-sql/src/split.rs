//! Streams a SQL script (e.g. a multi-GB mysqldump) one statement at a time,
//! without holding the file in memory. Semicolons inside quotes and comments
//! do not end a statement. Comments are kept (the parser skips them, and
//! `/*!40101 ... */` is SQL).

use std::io::{self, BufRead};

pub struct Statements<R> {
    r: R,
    line: Vec<u8>,
    pos: usize,
    pub bytes_read: u64,
}

impl<R: BufRead> Statements<R> {
    pub fn new(r: R) -> Self {
        Statements { r, line: Vec::new(), pos: 0, bytes_read: 0 }
    }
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

#[cfg(test)]
mod split_str_tests {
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
            let streamed: Vec<String> = super::Statements::new(std::io::Cursor::new(c.as_bytes())).map(|s| s.unwrap()).collect();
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
    type Item = io::Result<String>;

    fn next(&mut self) -> Option<io::Result<String>> {
        let mut st = St::Code;
        let mut esc = false;
        let mut prev = 0u8;
        let mut stmt: Vec<u8> = Vec::new();
        loop {
            if self.pos >= self.line.len() {
                self.line.clear();
                self.pos = 0;
                match self.r.read_until(b'\n', &mut self.line) {
                    Err(e) => return Some(Err(e)),
                    Ok(0) => {
                        let s = String::from_utf8_lossy(&stmt).trim().to_string();
                        return if s.is_empty() { None } else { Some(Ok(s)) };
                    }
                    Ok(n) => self.bytes_read += n as u64,
                }
            }
            while self.pos < self.line.len() {
                let c = self.line[self.pos];
                let next = self.line.get(self.pos + 1).copied();
                self.pos += 1;
                match st {
                    St::Code => match c {
                        b'\'' | b'"' | b'`' => st = St::Quote(c),
                        b'#' => st = St::Line,
                        b'-' if next == Some(b'-') && self.line.get(self.pos + 1).is_none_or(|x| x.is_ascii_whitespace()) => st = St::Line,
                        b'*' if prev == b'/' => st = St::Block,
                        b';' => {
                            let s = String::from_utf8_lossy(&stmt).trim().to_string();
                            if !s.is_empty() {
                                return Some(Ok(s));
                            }
                            stmt.clear();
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
                            stmt.push(c);
                            prev = 0;
                            continue;
                        }
                    }
                }
                stmt.push(c);
                prev = c;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_dump_text() {
        let src = "-- a comment; with semicolon\n/*!40101 SET NAMES utf8mb4 */;\nINSERT INTO t VALUES (1,'a;b'),(2,'it\\'s;'); INSERT INTO t VALUES (3,\"x\");\n/* multi\nline; */ CREATE TABLE `x;y` (a int);\n";
        let got: Vec<String> = Statements::new(src.as_bytes()).map(|s| s.unwrap()).collect();
        assert_eq!(got.len(), 4, "{:#?}", got);
        assert!(got[0].ends_with("SET NAMES utf8mb4 */"));
        assert_eq!(got[1], "INSERT INTO t VALUES (1,'a;b'),(2,'it\\'s;')");
        assert_eq!(got[2], "INSERT INTO t VALUES (3,\"x\")");
        assert!(got[3].ends_with("CREATE TABLE `x;y` (a int)"));
    }
}
