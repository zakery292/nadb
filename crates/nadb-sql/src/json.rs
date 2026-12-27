//! JSON text as MySQL keeps it: checked, members sorted by name length and
//! then bytes with the last of a repeated name kept, `", "` and `": "`
//! between parts, and numbers and escapes in one form. The output is its own
//! normal form. (Rules measured against MySQL 8.0.)

use std::collections::BTreeMap;

const MAX_DEPTH: usize = 100;

pub fn normalize(s: &str) -> Result<String, String> {
    let mut p = Parser { s, b: s.as_bytes(), i: 0, depth: 0 };
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    p.space();
    if p.i == p.b.len() {
        return p.fail("The document is empty.");
    }
    p.value(&mut out)?;
    p.space();
    if p.i < p.b.len() {
        return p.fail("The document root must not be followed by other values.");
    }
    Ok(out)
}

/// The characters of one string literal; None if it is not one.
pub fn unescape(s: &str) -> Option<String> {
    let mut p = Parser { s, b: s.as_bytes(), i: 0, depth: 0 };
    let out = if p.b.first() == Some(&b'"') { p.raw_string().ok()? } else { return None };
    (p.i == s.len()).then_some(out)
}

struct Parser<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
    depth: usize,
}

impl Parser<'_> {
    fn fail<T>(&self, why: &str) -> Result<T, String> {
        Err(format!("Invalid JSON text: \"{}\" at position {}", why, self.i))
    }
    fn space(&mut self) {
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: u8) -> bool {
        let hit = self.b.get(self.i) == Some(&c);
        self.i += usize::from(hit);
        hit
    }
    fn enter(&mut self) -> Result<(), String> {
        self.i += 1;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("The JSON document exceeds the maximum depth.".into());
        }
        self.space();
        Ok(())
    }

    fn value(&mut self, out: &mut String) -> Result<(), String> {
        match self.b.get(self.i) {
            Some(b'"') => self.string(out),
            Some(b'-' | b'0'..=b'9') => self.number(out),
            Some(b'[') => {
                self.enter()?;
                out.push('[');
                if !self.eat(b']') {
                    loop {
                        self.value(out)?;
                        self.space();
                        if self.eat(b']') {
                            break;
                        }
                        if !self.eat(b',') {
                            return self.fail("Missing a comma or ] after an array element.");
                        }
                        out.push_str(", ");
                        self.space();
                    }
                }
                self.depth -= 1;
                out.push(']');
                Ok(())
            }
            Some(b'{') => self.object(out),
            _ => {
                for w in ["true", "false", "null"] {
                    if self.b[self.i..].starts_with(w.as_bytes()) {
                        self.i += w.len();
                        out.push_str(w);
                        return Ok(());
                    }
                }
                self.fail("Invalid value.")
            }
        }
    }

    fn object(&mut self, out: &mut String) -> Result<(), String> {
        self.enter()?;
        // Names as written out (escaped); sorted by the names themselves.
        let mut members: BTreeMap<(usize, String), (String, String)> = BTreeMap::new();
        if !self.eat(b'}') {
            loop {
                if self.b.get(self.i) != Some(&b'"') {
                    return self.fail("Missing a name for object member.");
                }
                let name = self.raw_string()?;
                self.space();
                if !self.eat(b':') {
                    return self.fail("Missing a colon after a name of object member.");
                }
                self.space();
                let mut v = String::new();
                self.value(&mut v)?;
                let mut quoted = String::with_capacity(name.len() + 2);
                escaped(&name, &mut quoted);
                members.insert((name.len(), name), (quoted, v));
                self.space();
                if self.eat(b'}') {
                    break;
                }
                if !self.eat(b',') {
                    return self.fail("Missing a comma or } after an object member.");
                }
                self.space();
            }
        }
        self.depth -= 1;
        out.push('{');
        for (i, (name, v)) in members.values().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(name);
            out.push_str(": ");
            out.push_str(v);
        }
        out.push('}');
        Ok(())
    }

    fn string(&mut self, out: &mut String) -> Result<(), String> {
        let s = self.raw_string()?;
        escaped(&s, out);
        Ok(())
    }

    /// The characters of the string literal at the current position.
    fn raw_string(&mut self) -> Result<String, String> {
        self.i += 1;
        let mut out = String::new();
        loop {
            let from = self.i;
            while matches!(self.b.get(self.i), Some(c) if *c != b'"' && *c != b'\\' && *c >= 0x20) {
                self.i += 1;
            }
            // (Stops only at ASCII bytes, so on character boundaries.)
            out.push_str(&self.s[from..self.i]);
            match self.b.get(self.i) {
                None => return self.fail("Missing a closing quotation mark in string."),
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    let c = match self.b.get(self.i + 1) {
                        Some(b'"') => '"',
                        Some(b'\\') => '\\',
                        Some(b'/') => '/',
                        Some(b'b') => '\u{8}',
                        Some(b'f') => '\u{c}',
                        Some(b'n') => '\n',
                        Some(b'r') => '\r',
                        Some(b't') => '\t',
                        Some(b'u') => {
                            let hi = self.hex(self.i + 2)?;
                            let mut code = hi;
                            if (0xD800..0xE000).contains(&hi) {
                                let low = hi < 0xDC00 && self.b.get(self.i + 6..self.i + 8) == Some(b"\\u".as_slice());
                                let lo = if low { self.hex(self.i + 8)? } else { 0 };
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return self.fail("The surrogate pair in string is invalid.");
                                }
                                code = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
                                self.i += 6;
                            }
                            self.i += 4;
                            char::from_u32(code).unwrap_or('\u{fffd}')
                        }
                        _ => return self.fail("Invalid escape character in string."),
                    };
                    self.i += 2;
                    out.push(c);
                }
                Some(_) => return self.fail("Invalid encoding in string."),
            }
        }
    }

    fn hex(&self, at: usize) -> Result<u32, String> {
        match self.b.get(at..at + 4) {
            Some(h) if h.iter().all(u8::is_ascii_hexdigit) => Ok(h.iter().fold(0, |a, c| a * 16 + (*c as char).to_digit(16).unwrap())),
            _ => self.fail("Incorrect hex digit after \\u escape in string."),
        }
    }

    fn digits(&mut self) -> bool {
        let from = self.i;
        while matches!(self.b.get(self.i), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        self.i > from
    }

    fn number(&mut self, out: &mut String) -> Result<(), String> {
        let from = self.i;
        self.eat(b'-');
        if !self.eat(b'0') && !self.digits() {
            return self.fail("Invalid value.");
        }
        let mut whole = true;
        if self.eat(b'.') {
            whole = false;
            if !self.digits() {
                return self.fail("Miss fraction part in number.");
            }
        }
        if self.eat(b'e') || self.eat(b'E') {
            whole = false;
            if !self.eat(b'-') {
                self.eat(b'+');
            }
            if !self.digits() {
                return self.fail("Miss exponent in number.");
            }
        }
        let t = &self.s[from..self.i];
        if whole {
            if let Some(n) = t.parse::<i64>().map(i128::from).ok().or_else(|| t.parse::<u64>().map(i128::from).ok()) {
                out.push_str(&n.to_string());
                return Ok(());
            }
        }
        let f: f64 = t.parse().unwrap_or(f64::INFINITY);
        if !f.is_finite() {
            return self.fail("Number too big to be stored in double.");
        }
        // Shortest digits that read back the same; an exponent outside
        // 1e-15 .. 1e15.
        if f != 0.0 && (f.abs() < 1e-15 || f.abs() >= 1e15) {
            let e = format!("{:e}", f);
            let (digits, exp) = e.split_once('e').unwrap();
            // (Up to 17 digits before the point stay without an exponent
            // only when the number has a fraction.)
            if f.fract() != 0.0 && f.abs() >= 1e15 {
                out.push_str(&f.to_string());
            } else {
                out.push_str(digits);
                out.push('e');
                out.push_str(exp);
            }
        } else {
            let s = f.to_string();
            out.push_str(&s);
            if !s.contains('.') {
                out.push_str(".0");
            }
        }
        Ok(())
    }
}

/// `s` as a string literal.
pub fn escaped(s: &str, out: &mut String) {
    out.push('"');
    let mut from = 0;
    for (i, c) in s.bytes().enumerate() {
        let esc = match c {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            8 => "\\b",
            12 => "\\f",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0..=0x1f => "",
            _ => continue,
        };
        out.push_str(&s[from..i]);
        if esc.is_empty() {
            out.push_str(&format!("\\u{:04x}", c));
        } else {
            out.push_str(esc);
        }
        from = i + 1;
    }
    out.push_str(&s[from..]);
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::normalize;

    /// Each right-hand side is what MySQL 8.0 gives back for the left.
    #[test]
    fn as_mysql_writes_it() {
        for (a, b) in [
            (r#"{"b":1,"aa":2,"a":3,"b":4}"#, r#"{"a": 3, "b": 4, "aa": 2}"#),
            (r#"{"é":1,"zz":2,"b":3,"":0}"#, r#"{"": 0, "b": 3, "zz": 2, "é": 1}"#),
            ("\t[\n1 ,2,[],{}\r]", "[1, 2, [], {}]"),
            (r#""\u00e9\/\u0001\u001F\ud83d\ude00""#, "\"é/\\u0001\\u001f😀\""),
            (r#""\u007f\b\f\n\r\t\"\\""#, "\"\u{7f}\\b\\f\\n\\r\\t\\\"\\\\\""),
            ("1e14", "100000000000000.0"),
            ("1e15", "1e15"),
            ("1234567890123456.5", "1234567890123456.5"),
            ("1e-15", "0.000000000000001"),
            ("1.25e-15", "0.00000000000000125"),
            ("1e-16", "1e-16"),
            ("-0", "0"),
            ("-0.0", "-0.0"),
            ("0e5", "0.0"),
            ("18446744073709551615", "18446744073709551615"),
            ("18446744073709551616", "1.8446744073709552e19"),
            ("-9223372036854775809", "-9.223372036854776e18"),
        ] {
            assert_eq!(normalize(a).as_deref(), Ok(b), "{}", a);
            assert_eq!(normalize(b).as_deref(), Ok(b), "again: {}", b);
        }
        for bad in ["", " ", "nul", "TRUE", "01", "1.", ".5", "+1", "-", "1e", "1e400", "[1,]", "{\"a\":1,}", "{1:2}", "{\"a\"}", "[1] x", "[", "\"abc", "\"a\nb\"", r#""\x""#, r#""\ud83d""#, r#""\ude00""#, r#""\u00g0""#, r#""\u12"#] {
            assert!(normalize(bad).unwrap_err().starts_with("Invalid JSON text"), "{:?}", bad);
        }
        use crate::value::{Kind, Value};
        assert!(Value::Bytes(b"\x22\xff\x22".to_vec()).coerce(&Kind::Json).unwrap_err().contains("'binary'"));
        assert!(Value::Int(5).coerce(&Kind::Json).unwrap_err().starts_with("Invalid JSON text"));
        let deep = |n: usize| normalize(&("[".repeat(n) + &"]".repeat(n)));
        assert!(deep(100).is_ok());
        assert!(deep(101).unwrap_err().contains("maximum depth"));
        assert!(deep(1_000_000).is_err());
    }
}
