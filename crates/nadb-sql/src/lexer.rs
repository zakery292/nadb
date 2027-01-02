//! MySQL-dialect tokenizer.
//!
//! Comments (`-- `, `#`, `/* */`) are skipped. Versioned comments
//! `/*!40101 SET ... */` are read as ordinary SQL, as MySQL does.

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    /// Bare identifier or keyword (case kept; compare with `is_kw`).
    Word(String),
    /// `backtick` identifier.
    Quoted(String),
    /// 'string' or "string", escapes resolved.
    Str(String),
    /// Number as written.
    Num(String),
    Sym(&'static str),
    End,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    /// Byte offsets into the source.
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LexError {
    pub pos: usize,
    pub msg: String,
}

const SYMS: [&str; 34] = [
    "->>", "<=>", "->", "<>", "!=", ">=", "<=", "||", "|\u{1}", "&&", "<<", ">>", ":=", "(", ")", ",", ";", ".", "=", ">", "<", "+", "-", "*", "/", "%", "^", "&", "|", "~", "!", "{", "}", ":",
];

/// Bytes before the SQL in an executable comment, or None for an
/// ordinary comment or a future version. MySQL takes five digits, or
/// six when followed by whitespace. A shorter number is itself SQL.
pub fn executable(b: &[u8]) -> Option<usize> {
    let body = b.strip_prefix(b"/*!")?;
    // Private marker emitted by SHOW CREATE for a nullable column
    // after DROP DEFAULT. Dumps must retain its meaning on restore.
    if body.starts_with(b"99999 NO DEFAULT */") {
        return Some(8);
    }
    let digits = body.iter().take(6).take_while(|c| c.is_ascii_digit()).count();
    if digits < 5 {
        return Some(3);
    }
    let n = if digits == 6 && body.get(6).is_some_and(u8::is_ascii_whitespace) { 6 } else { 5 };
    let wanted = body[..n].iter().fold(0u32, |v, &c| v * 10 + u32::from(c - b'0'));
    let ours = crate::query::SERVER_VERSION.split(['.', '-']).take(3).fold(0u32, |v, part| v * 100 + part.parse::<u32>().unwrap());
    (wanted <= ours).then_some(3 + n)
}

/// Where a comment that is passed over ends, byte by byte from behind its
/// `/*` or `/*!`. As MySQL 9.7.4 does (asked): one that is skipped for its
/// version may hold others, which end at their own first `*/` and hold none
/// themselves; any other ends at the first `*/`. Quotes, `#` and `--` in it
/// mean nothing.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Skipped {
    versioned: bool,
    /// Within a comment of its own.
    inner: bool,
    prev: u8,
}

impl Skipped {
    /// The comment that `b` begins with, which `executable` does not take,
    /// and how many bytes its opening has.
    pub fn open(b: &[u8]) -> (Self, usize) {
        let versioned = b.get(2) == Some(&b'!');
        (Skipped { versioned, ..Default::default() }, if versioned { 3 } else { 2 })
    }

    /// Is `c` its last byte?
    pub fn ends(&mut self, c: u8) -> bool {
        let two = [std::mem::replace(&mut self.prev, c), c];
        if two == *b"*/" {
            self.prev = 0;
            return !std::mem::take(&mut self.inner);
        }
        if two == *b"/*" && self.versioned && !self.inner {
            (self.inner, self.prev) = (true, 0);
        }
        false
    }
}

/// How long the comment is that `b` begins with, and that is passed over.
/// None: it has no end.
pub fn skipped(b: &[u8]) -> Option<usize> {
    let (mut at, n) = Skipped::open(b);
    b.get(n..)?.iter().position(|c| at.ends(*c)).map(|i| n + i + 1)
}

/// A stored definition without the guards that a version before 9.7.4-nadb
/// ran and that would be read otherwise now (all of `/*!90705`, and more than
/// the guard's own digits): what they hold stands there without them, so it
/// means the same wherever it is loaded. (So does one that lost its `*/`,
/// which those versions kept of `CHECK (a /*!80000 + 1 */)`.)
pub fn unguarded(sql: &str) -> std::borrow::Cow<'_, str> {
    if !sql.contains("/*!") {
        return sql.into();
    }
    let (text, open, any) = without_old(sql);
    if !any && open.is_empty() {
        return sql.into();
    }
    let (mut out, mut from) = (Vec::with_capacity(text.len()), 0);
    for (_, at, n) in open.into_iter().filter(|o| o.0) {
        out.extend(&text[from..at]);
        from = at + n;
    }
    out.extend(&text[from..]);
    String::from_utf8(out).map_or(sql.into(), |s| s.into())
}

/// A part of a statement that ends at its last token, with the `*/` of the
/// guards opened in it.
pub(crate) fn whole(part: &str) -> String {
    let open = if part.contains("/*!") { without_old(part).1.len() } else { 0 };
    part.to_string() + &" */".repeat(open)
}

/// `unguarded`, and the guards left open: does it stay, where in the text
/// and how long; and whether one went.
#[allow(clippy::type_complexity)]
fn without_old(sql: &str) -> (Vec<u8>, Vec<(bool, usize, usize)>, bool) {
    let b = sql.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let (mut i, mut open, mut any) = (0, Vec::new(), false);
    while i < b.len() {
        let from = i;
        match b[i] {
            q @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    i += if b[i] == b'\\' && q != b'`' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
            }
            b'#' | b'-' if b[i] == b'#' || b.get(i + 1) == Some(&b'-') && b.get(i + 2).is_none_or(|c| c.is_ascii_whitespace()) => {
                i += b[i..].iter().position(|c| *c == b'\n').unwrap_or(b.len() - i);
            }
            b'/' if b[i..].starts_with(b"/*!") => {
                let digits = b[i + 3..].iter().take_while(|c| c.is_ascii_digit()).count();
                let same = executable(&b[i..]).is_some_and(|n| n == 3 + digits) || b[i + 3..].starts_with(b"99999 NO DEFAULT */");
                open.push((same, out.len(), 3 + digits));
                i += 3 + digits;
                if !same {
                    any = true;
                    if out.last().is_some_and(|c| !c.is_ascii_whitespace() && *c != b'(') {
                        out.push(b' ');
                    }
                    while b.get(i).is_some_and(u8::is_ascii_whitespace) {
                        i += 1;
                    }
                    continue;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => i += skipped(&b[i..]).unwrap_or(b.len() - i),
            b'*' if b.get(i + 1) == Some(&b'/') && !open.is_empty() => {
                i += 2;
                if open.pop().is_some_and(|o| !o.0) {
                    while out.last() == Some(&b' ') {
                        out.pop();
                    }
                    if b.get(i).is_some_and(|c| !c.is_ascii_whitespace() && *c != b')') {
                        out.push(b' ');
                    }
                    continue;
                }
            }
            _ => i += 1,
        }
        out.extend(&b[from..i]);
    }
    (out, open, any)
}

pub fn tokenize(src: &str) -> Result<Vec<Token>, LexError> {
    let mut out = Vec::with_capacity((src.len() / 6 + 4).min(1024));
    // Trigger bodies keep their guards for SHOW CREATE. Other stored
    // definitions had guards resolved on input or predate version checks
    // and ran every comment. Do not reinterpret them on a catalog reload.
    lex_text(src, usize::MAX, &mut out, crate::parser::trigger::begins(src))?;
    Ok(out)
}

/// The first `most` tokens of a text into `out` (empty), and nothing behind
/// them is looked at; `Tok::End` only where the text ends (true then). An
/// error leaves those in front of it.
pub(crate) fn lex(src: &str, most: usize, out: &mut Vec<Token>) -> Result<bool, LexError> {
    // The trigger splitter sees the client's bytes before ansi::read.
    lex_text(src, most, out, true)
}

fn lex_text(src: &str, most: usize, out: &mut Vec<Token>, guards: bool) -> Result<bool, LexError> {
    let b = src.as_bytes();
    let mut i = 0;
    // Depth of open versioned comments: their closing */ is skipped.
    let mut versioned = 0usize;
    while i < b.len() {
        if out.len() >= most {
            return Ok(false);
        }
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'#' || (c == b'-' && b.get(i + 1) == Some(&b'-') && b.get(i + 2).is_none_or(|x| x.is_ascii_whitespace())) {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            if b.get(i + 2) == Some(&b'!') && (!guards || executable(&b[i..]).is_some()) {
                i += 3;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                versioned += 1;
                continue;
            }
            i += skipped(&b[i..]).ok_or(LexError { pos: i, msg: "unterminated comment".into() })?;
            continue;
        }
        if versioned > 0 && c == b'*' && b.get(i + 1) == Some(&b'/') {
            versioned -= 1;
            i += 2;
            continue;
        }
        let start = i;
        if c == b'`' {
            // (Most are a slice of the text: no doubled one, no NUL to 3.)
            if let Some(n) = b[i + 1..].iter().position(|&x| x == b'`' || x <= 3) {
                let end = i + 1 + n;
                if b[end] == b'`' && b.get(end + 1) != Some(&b'`') {
                    i = end + 1;
                    out.push(Token { tok: Tok::Quoted(src[start + 1..end].to_string()), start, end: i });
                    continue;
                }
            }
            let mut s = Vec::new();
            i += 1;
            loop {
                match b.get(i) {
                    None => return Err(LexError { pos: start, msg: "unterminated `identifier`".into() }),
                    Some(b'`') if b.get(i + 1) == Some(&b'`') => {
                        s.push(b'`');
                        i += 2;
                    }
                    Some(b'`') => {
                        i += 1;
                        break;
                    }
                    // No name holds a NUL, as MySQL (1064): the hidden
                    // columns' names start with one (P228).
                    Some(0) => return Err(LexError { pos: i, msg: "a name cannot hold a NUL character".into() }),
                    // (The names that nadb gives inside begin with these, and
                    // no title does. Between a database and its table
                    // they stand too: `Parser::table`, and before a dot.)
                    Some(1..=3) if s.is_empty() || b[i..].iter().position(|c| *c == b'`').is_some_and(|n| b[i + n + 1..].iter().find(|c| !c.is_ascii_whitespace()) == Some(&b'.')) => return Err(LexError { pos: i, msg: "a name cannot begin with the characters 1 to 3, nor a table's hold them".into() }),
                    Some(&x) => {
                        s.push(x);
                        i += 1;
                    }
                }
            }
            out.push(Token { tok: Tok::Quoted(String::from_utf8_lossy(&s).into_owned()), start, end: i });
            continue;
        }
        if c == b'\'' || c == b'"' {
            let q = c;
            // Fast path: no escape and no doubled quote before the closing
            // quote, so the literal is a slice of the source (a large value
            // was built byte by byte into a doubling buffer, then copied).
            if let Some(off) = b[i + 1..].iter().position(|&x| x == q || x == b'\\') {
                let end = i + 1 + off;
                if b[end] == q && b.get(end + 1) != Some(&q) {
                    let text = String::from_utf8_lossy(&b[i + 1..end]).into_owned();
                    out.push(Token { tok: Tok::Str(text), start, end: end + 1 });
                    i = end + 1;
                    continue;
                }
            }
            let mut s = Vec::new();
            i += 1;
            loop {
                match b.get(i) {
                    None => return Err(LexError { pos: start, msg: "unterminated string".into() }),
                    Some(&x) if x == q && b.get(i + 1) == Some(&q) => {
                        s.push(q);
                        i += 2;
                    }
                    Some(&x) if x == q => {
                        i += 1;
                        break;
                    }
                    Some(b'\\') => {
                        let e = *b.get(i + 1).ok_or(LexError { pos: start, msg: "unterminated string".into() })?;
                        match e {
                            b'n' => s.push(b'\n'),
                            b't' => s.push(b'\t'),
                            b'r' => s.push(b'\r'),
                            b'0' => s.push(0),
                            b'b' => s.push(8),
                            b'Z' => s.push(26),
                            b'%' | b'_' => {
                                s.push(b'\\');
                                s.push(e);
                            }
                            other => s.push(other),
                        }
                        i += 2;
                    }
                    Some(&x) => {
                        s.push(x);
                        i += 1;
                    }
                }
            }
            let text = String::from_utf8(s).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
            out.push(Token { tok: Tok::Str(text), start, end: i });
            continue;
        }
        if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(|x| x.is_ascii_digit())) {
            // 0b101 is 0x05 (0B101 is a name).
            if c == b'0' && b.get(i + 1) == Some(&b'b') {
                let n = b[i + 2..].iter().take_while(|c| matches!(c, b'0' | b'1')).count();
                if n > 0 && !b.get(i + 2 + n).is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | 0x80..)) {
                    let bits = format!("{}{}", "0".repeat((8 - n % 8) % 8), &src[i + 2..i + 2 + n]);
                    let hex: String = bits.as_bytes().chunks(4).map(|c| char::from_digit(c.iter().fold(0, |n, b| n * 2 + u32::from(b - b'0')), 16).unwrap_or('0')).collect();
                    i += 2 + n;
                    out.push(Token { tok: Tok::Num(format!("0x{}", hex)), start, end: i });
                    continue;
                }
            }
            if c == b'0' && matches!(b.get(i + 1), Some(b'x') | Some(b'X')) {
                i += 2;
                while i < b.len() && b[i].is_ascii_hexdigit() {
                    i += 1;
                }
            } else {
                while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                    i += 1;
                }
                if i < b.len() && (b[i] == b'e' || b[i] == b'E') && b.get(i + 1).is_some_and(|x| x.is_ascii_digit() || *x == b'-' || *x == b'+') {
                    i += 2;
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            // A digit run followed by letters is an identifier (e.g. 1abc).
            if i < b.len() && (b[i].is_ascii_alphabetic() || b[i] == b'_') && !src[start..i].contains('.') {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$') {
                    i += 1;
                }
                out.push(Token { tok: Tok::Word(src[start..i].to_string()), start, end: i });
            } else {
                out.push(Token { tok: Tok::Num(src[start..i].to_string()), start, end: i });
            }
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' || c == b'$' || c >= 0x80 {
            // X'1F' / B'01' / _utf8mb4'x' style literals: keep the prefix as a word; the string follows.
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$' || b[i] >= 0x80) {
                i += 1;
            }
            out.push(Token { tok: Tok::Word(src[start..i].to_string()), start, end: i });
            continue;
        }
        if c == b'@' {
            // @var / @@sys.var: a word including the @s.
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'@' || b[i] == b'.') {
                i += 1;
            }
            out.push(Token { tok: Tok::Word(src[start..i].to_string()), start, end: i });
            continue;
        }
        // (Nothing longer begins with one of these, and a bulk INSERT has
        // one for every value.)
        let one = match c {
            b',' => Some(&","),
            b'(' => Some(&"("),
            b')' => Some(&")"),
            _ => None,
        };
        match one.or_else(|| SYMS.iter().find(|s| src[i..].starts_with(*s))) {
            Some(s) => {
                i += s.len();
                out.push(Token { tok: Tok::Sym(s), start, end: i });
            }
            None => return Err(LexError { pos: i, msg: format!("unexpected character {:?}", c as char) }),
        }
    }
    out.push(Token { tok: Tok::End, start: b.len(), end: b.len() });
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Tok> {
        tokenize(s).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn basics() {
        assert_eq!(
            toks("SELECT `a``b`, 'it''s\\n' FROM t -- x\nWHERE a>=1.5e3 /* c */ #y\n;"),
            vec![
                Tok::Word("SELECT".into()),
                Tok::Quoted("a`b".into()),
                Tok::Sym(","),
                Tok::Str("it's\n".into()),
                Tok::Word("FROM".into()),
                Tok::Word("t".into()),
                Tok::Word("WHERE".into()),
                Tok::Word("a".into()),
                Tok::Sym(">="),
                Tok::Num("1.5e3".into()),
                Tok::Sym(";"),
                Tok::End
            ]
        );
    }

    /// P443: names of nadb's own (an aggregate, a window's column, a table of
    /// a database) could be written.
    #[test]
    fn a_name_of_nadbs_own_cannot_be_written() {
        for c in 0..4u8 {
            assert!(tokenize(&format!("SELECT `{}agg`.`0`", c as char)).is_err());
        }
        assert!(tokenize("SELECT `x\u{1}t` . id").is_err());
        assert!(tokenize("SELECT `\u{4}a`, '\u{1}a', q.`CONCAT('\u{1}', a)` FROM q").is_ok());
        for sql in ["SELECT 1 FROM `a\u{1}b`", "SELECT 1 FROM a `b\u{2}`", "SELECT 1 FROM a AS `b\u{3}`", "SELECT 1 FROM (SELECT 1) `b\u{1}`", "WITH `b\u{1}` AS (SELECT 1) SELECT 1", "CREATE TABLE d.`a\u{1}b` (a INT)", "INSERT INTO t (a) VALUES (1) AS `n\u{1}`"] {
            assert!(crate::parse_script(sql).is_err(), "{}", sql);
        }
    }

    #[test]
    fn versioned_comment_is_sql() {
        assert_eq!(toks("/*!40101 SET x=1 */;"), vec![Tok::Word("SET".into()), Tok::Word("x".into()), Tok::Sym("="), Tok::Num("1".into()), Tok::Sym(";"), Tok::End]);
    }

    /// Each asked of MySQL 9.7.4: the sum of what it read, or 1064.
    #[test]
    fn a_skipped_comment_ends_where_mysql_ends_it() {
        for (sql, want) in [
            ("SELECT 1 /*!90705 /* x */ + 1 */", Some(1)),
            ("SELECT 1 /*!90705 /* x */ + 1 # */\n", Some(1)),
            ("SELECT 1 /*!90705 /* a */ /* b */ c */ +2", Some(3)),
            ("SELECT 1 /*!90705 /*!80000 +1 */ +2 */ +4", Some(5)),
            ("SELECT 1 /*!90705 /*!90706 +1 */ +2 */ +4", Some(5)),
            ("SELECT 1 /*!90705 '/*' */ +4 */ +8", Some(9)),
            ("SELECT 1 /*!90705 # */ +4", Some(5)),
            ("SELECT 1 /*!90705 ' */ +4", Some(5)),
            ("SELECT 1 /*!90705 -- */ +4", Some(5)),
            ("SELECT 1 /*!90705 /*/ */ +2 */ +4", Some(5)),
            ("SELECT 1 /*!90705*/ +4", Some(5)),
            ("SELECT 1 /*!90705/*/ +2 */ */ +4", Some(5)),
            ("SELECT 1 /*!90705 **/ +4", Some(5)),
            ("SELECT 1 /*!90705 //* x **/ +2 */ +4", Some(5)),
            ("SELECT 1 /*!90705 ; SELECT 8 */ +4", Some(5)),
            ("SELECT 1 /*!80000 +1 /*!90705 /* ; */ +8 */ +2 */ +4", Some(8)),
            ("SELECT 1 /* a /* b */ +4", Some(5)),
            ("SELECT 1 /* a /*!80000 b */ +4", Some(5)),
            ("SELECT 1 /*!90705 +2", None),
            ("SELECT 1 /*!90705 /* +2 */", None),
            ("SELECT 1 /*!90705 /* +2", None),
            ("SELECT 1 /*!90705", None),
            ("SELECT 1 /*!80000 +1", None),
            ("SELECT 1 /*!80000 +1 /* */", None),
            ("SELECT 1 /*!", None),
            ("SELECT 1 /*", None),
        ] {
            let sum = |t: &[Token]| t.iter().filter_map(|t| if let Tok::Num(n) = &t.tok { n.parse::<u32>().ok() } else { None }).sum::<u32>();
            let read = crate::ansi::read(sql, None).ok().and_then(|t| tokenize(&t).ok()).map(|t| sum(&t));
            assert_eq!(read, want, "{sql}");
            // As it was sent, to who asks for the guards.
            let mut toks = Vec::new();
            if lex(sql, usize::MAX, &mut toks).is_ok() && want.is_some() {
                assert_eq!(Some(sum(&toks)), want, "{sql}");
            }
            // Both splitters see the same end, also over several lines.
            if want.is_some() {
                for sql in [sql.to_string(), sql.replace(' ', "\n").replace("--\n*/", "-- */")] {
                    let two = format!("{sql}; SELECT 3");
                    assert_eq!(crate::split::split_str(&two), [sql.trim(), "SELECT 3"]);
                    let all: Vec<_> = crate::split::Statements::new(two.as_bytes()).map(|p| String::from_utf8(p.unwrap().text).unwrap().trim().to_string()).collect();
                    assert_eq!(all, [sql.trim(), "SELECT 3"]);
                }
            }
        }
        // (A trigger keeps its text; its lexer passes over the same.)
        let head = "CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.a = 1";
        let sql = format!("{head} /*!90705 /* x */ + 1 */");
        assert_eq!(crate::ansi::read(&sql, None).unwrap(), sql);
        assert_eq!(tokenize(&sql).unwrap().len(), tokenize(head).unwrap().len());
    }

    #[test]
    fn many_openings_take_no_longer_for_each() {
        for one in ["/*", "/*!90705 ", "/*!90705 /* */", "/*!80000 ", "/*!90705 /* */ */"] {
            let sql = format!("SELECT 1 {}", one.repeat(300_000));
            let from = std::time::Instant::now();
            let _ = crate::ansi::read(&sql, None).map(|t| tokenize(&t).is_ok());
            let _ = lex(&sql, usize::MAX, &mut Vec::new());
            crate::split::split_str(&sql);
            crate::split::Statements::new(sql.as_bytes()).for_each(|p| drop(p));
            unguarded(&sql);
            assert!(from.elapsed().as_secs() < 5, "{one}: {:?}", from.elapsed());
        }
    }

    #[test]
    fn an_old_guard_goes_and_its_content_stays() {
        for (sql, want) in [
            ("a /*!90705 + 100 */", "a + 100"),
            ("(a/*!90705+ 100*/)", "(a + 100)"),
            ("a /*!90705 + 1 */ /*!80000 + 2 */ + 3", "a + 1 /*!80000 + 2 */ + 3"),
            ("a /*!80000 + 1 /*!90705 + 2 */ */+ 3", "a /*!80000 + 1 + 2 */+ 3"),
            ("a /*!800001 + 100 */", "a + 100"),
            ("CHECK (a /*!90705 + 1) , (a /*!80000 + 2) , /*!80016 x */", "CHECK (a + 1) , (a  + 2) , /*!80016 x */"),
            ("a/*!90705 + 1 -- x\n*/+ 2", "a + 1 -- x\n + 2"),
            ("'/*!90705 x */' /* /*!90705 */ + `/*!90705 y */`", "'/*!90705 x */' /* /*!90705 */ + `/*!90705 y */`"),
            ("x INT /*!99999 NO DEFAULT */", "x INT /*!99999 NO DEFAULT */"),
            ("'ž' /*! + 1 */ /*!80016 NOT ENFORCED */", "'ž' /*! + 1 */ /*!80016 NOT ENFORCED */"),
        ] {
            assert_eq!(unguarded(sql), want);
        }
    }
}
