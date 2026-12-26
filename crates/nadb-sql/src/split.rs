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
