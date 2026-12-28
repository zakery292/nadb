//! A little JSON: what the commands of a setup say to each other and to the
//! page that shows it (setup.rs, install.rs).

use std::fmt::{self, Display, Formatter};

#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    List(Vec<J>),
    Obj(Vec<(String, J)>),
}

/// `obj([("ok", true.into()), ...])`
pub fn obj<const N: usize>(fields: [(&str, J); N]) -> J {
    J::Obj(fields.into_iter().map(|(n, v)| (n.to_string(), v)).collect())
}

impl From<bool> for J {
    fn from(b: bool) -> J {
        J::Bool(b)
    }
}
impl From<u64> for J {
    fn from(n: u64) -> J {
        J::Num(n as f64)
    }
}
impl From<&str> for J {
    fn from(s: &str) -> J {
        J::Str(s.into())
    }
}
impl From<String> for J {
    fn from(s: String) -> J {
        J::Str(s)
    }
}
impl From<Vec<J>> for J {
    fn from(l: Vec<J>) -> J {
        J::List(l)
    }
}
impl<T: Into<J>> From<Option<T>> for J {
    fn from(o: Option<T>) -> J {
        o.map_or(J::Null, Into::into)
    }
}

impl J {
    pub fn get(&self, name: &str) -> &J {
        match self {
            J::Obj(f) => f.iter().find(|f| f.0 == name).map_or(&J::Null, |f| &f.1),
            _ => &J::Null,
        }
    }
    /// The text of a field; empty if there is none.
    pub fn text(&self, name: &str) -> &str {
        if let J::Str(s) = self.get(name) { s } else { "" }
    }
    pub fn num(&self, name: &str) -> Option<f64> {
        if let J::Num(n) = self.get(name) { Some(*n) } else { None }
    }
    pub fn yes(&self, name: &str) -> bool {
        *self.get(name) == J::Bool(true)
    }
    pub fn list(&self, name: &str) -> &[J] {
        if let J::List(l) = self.get(name) { l } else { &[] }
    }

    /// None: it is not JSON, or something comes after it.
    pub fn parse(text: &str) -> Option<J> {
        let mut p = Parser { b: text.as_bytes(), at: 0 };
        let v = p.value(0)?;
        p.space();
        (p.at == p.b.len()).then_some(v)
    }
}

/// On one line.
impl Display for J {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            J::Null => f.write_str("null"),
            J::Bool(b) => write!(f, "{}", b),
            J::Num(n) => write!(f, "{}", n),
            J::Str(s) => write!(f, "\"{}\"", crate::server::esc(s)),
            J::List(l) => {
                f.write_str("[")?;
                for (i, v) in l.iter().enumerate() {
                    write!(f, "{}{}", if i > 0 { "," } else { "" }, v)?;
                }
                f.write_str("]")
            }
            J::Obj(o) => {
                f.write_str("{")?;
                for (i, (n, v)) in o.iter().enumerate() {
                    write!(f, "{}\"{}\":{}", if i > 0 { "," } else { "" }, crate::server::esc(n), v)?;
                }
                f.write_str("}")
            }
        }
    }
}

struct Parser<'a> {
    b: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.b.get(self.at).is_some_and(|c| c.is_ascii_whitespace()) {
            self.at += 1;
        }
    }

    fn eat(&mut self, what: &[u8]) -> Option<()> {
        self.b[self.at..].starts_with(what).then(|| self.at += what.len())
    }

    fn value(&mut self, deep: usize) -> Option<J> {
        if deep > 32 {
            return None;
        }
        self.space();
        match *self.b.get(self.at)? {
            b'n' => self.eat(b"null").map(|_| J::Null),
            b't' => self.eat(b"true").map(|_| J::Bool(true)),
            b'f' => self.eat(b"false").map(|_| J::Bool(false)),
            b'"' => self.string().map(J::Str),
            b'[' => {
                let mut l = Vec::new();
                self.items(b']', |p| Some(l.push(p.value(deep + 1)?)))?;
                Some(J::List(l))
            }
            b'{' => {
                let mut o = Vec::new();
                self.items(b'}', |p| {
                    p.space();
                    let name = p.string()?;
                    p.space();
                    p.eat(b":")?;
                    Some(o.push((name, p.value(deep + 1)?)))
                })?;
                Some(J::Obj(o))
            }
            _ => {
                let from = self.at;
                while self.b.get(self.at).is_some_and(|c| c.is_ascii_digit() || b"+-.eE".contains(c)) {
                    self.at += 1;
                }
                std::str::from_utf8(&self.b[from..self.at]).ok()?.parse().ok().filter(|n: &f64| n.is_finite()).map(J::Num)
            }
        }
    }

    fn items(&mut self, end: u8, mut one: impl FnMut(&mut Self) -> Option<()>) -> Option<()> {
        self.at += 1;
        self.space();
        if self.eat(&[end]).is_some() {
            return Some(());
        }
        loop {
            one(self)?;
            self.space();
            if self.eat(&[end]).is_some() {
                return Some(());
            }
            self.eat(b",")?;
        }
    }

    fn string(&mut self) -> Option<String> {
        self.eat(b"\"")?;
        let mut o = Vec::new();
        loop {
            let c = *self.b.get(self.at)?;
            self.at += 1;
            match c {
                b'"' => return String::from_utf8(o).ok(),
                b'\\' => {
                    let e = *self.b.get(self.at)?;
                    self.at += 1;
                    let ch = match e {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => {
                            let first = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&first) {
                                self.eat(b"\\u")?;
                                let second = self.hex4()?.checked_sub(0xDC00).filter(|s| *s < 0x400)?;
                                0x10000 + ((first - 0xD800) << 10) + second
                            } else {
                                first
                            };
                            char::from_u32(code)?
                        }
                        b'"' | b'\\' | b'/' => e as char,
                        _ => return None,
                    };
                    o.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
                }
                c if c < 0x20 => return None,
                c => o.push(c),
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let h = std::str::from_utf8(self.b.get(self.at..self.at + 4)?).ok().filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))?;
        self.at += 4;
        u32::from_str_radix(h, 16).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        let j = obj([("ok", true.into()), ("n", 1735400000123u64.into()), ("s", "a \"b\" \\ \n\u{1} caf\u{e9}".into()), ("l", vec![J::Null, "x".into(), obj([])].into()), ("none", None::<u64>.into())]);
        assert_eq!(J::parse(&j.to_string()), Some(j.clone()));
        assert!(!j.to_string().contains('\n'));
        assert!(j.to_string().contains("1735400000123"));
        assert_eq!((j.yes("ok"), j.text("nothing"), j.list("l").len(), j.num("n")), (true, "", 3, Some(1735400000123.0)));
        assert_eq!(J::parse(r#" "\ud83d\ude00\u00e9" "#), Some("\u{1f600}\u{e9}".into()));
    }

    #[test]
    fn what_is_none() {
        for t in ["", "{", "{\"a\" 1}", "[1,]", "1 2", "\"a", "\"\\ud83d\"", "\"\\x\"", "tru", "{a:1}", "NaN", "\"\n\"", "\"\\u00\u{e9}\""] {
            assert_eq!(J::parse(t), None, "{}", t);
        }
        assert_eq!(J::parse(&"[".repeat(100_000)), None);
    }
}
