//! `nadb check --source`: the SQL that an application's source has as text.
//!
//! Not a parser of seven languages: it knows their strings and comments and
//! how strings are joined. A value the program puts in is a `?`. Where it
//! cannot tell that a part is a value (a name, a list of columns, a condition
//! added later), the statement is "not known" and is not tried: nothing that
//! was guessed is ever counted as good.

use super::*;
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Lang {
    Js,
    Py,
    Php,
    Rb,
    Java,
    Go,
    Cs,
}

fn lang_of(p: &Path) -> Option<Lang> {
    Some(match p.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "js" | "ts" | "jsx" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => Lang::Js,
        "py" => Lang::Py,
        "php" => Lang::Php,
        "rb" => Lang::Rb,
        "java" => Lang::Java,
        "go" => Lang::Go,
        "cs" => Lang::Cs,
        _ => return None,
    })
}

/// Folders with other people's code, or with what was built from this one.
const OTHERS: [&str; 14] = ["node_modules", "bower_components", "vendor", "dist", "build", "target", "out", "obj", "coverage", "venv", "env", "__pycache__", "site-packages", "third_party"];
/// A larger file is not written by hand.
const TOO_BIG: u64 = 4 << 20;

/// One statement as the source has it.
#[derive(Debug, PartialEq)]
struct Sql {
    line: usize,
    /// Its values as `?`; what is not known as `…`.
    text: String,
    /// Why it cannot be put together.
    open: Option<String>,
    /// Its lines are those of the source.
    lines: bool,
}

/// What the source has.
pub(super) struct Found {
    files: usize,
    skipped: BTreeSet<String>,
    big: usize,
    statements: usize,
    loose: usize,
    list: Vec<(String, Vec<Sql>)>,
}

pub(super) fn read(path: &str) -> Result<Found, String> {
    let p = Path::new(path);
    let mut all = Vec::new();
    let mut f = Found { files: 0, skipped: BTreeSet::new(), big: 0, statements: 0, loose: 0, list: Vec::new() };
    if p.is_dir() {
        let mut dirs = vec![p.to_path_buf()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).map_err(|e| format!("{}: {}", d.display(), e))?.flatten() {
                let (name, kind) = (e.file_name().to_string_lossy().into_owned(), e.file_type().map_err(|e| e.to_string())?);
                if kind.is_dir() {
                    if name.starts_with('.') || OTHERS.contains(&name.as_str()) {
                        f.skipped.insert(name);
                    } else {
                        dirs.push(e.path());
                    }
                } else if kind.is_file() && lang_of(&e.path()).is_some() {
                    all.push(e.path());
                }
            }
        }
    } else if p.is_file() && lang_of(p).is_some() {
        all.push(p.to_path_buf());
    } else {
        return Err(format!("{}: no such folder, or not a source file that is known (.js .ts .py .php .rb .java .go .cs)", path));
    }
    if all.is_empty() {
        return Err(format!("{}: no source file in it (.js .ts .py .php .rb .java .go .cs)", path));
    }
    all.sort();
    for p in all {
        if std::fs::metadata(&p).is_ok_and(|m| m.len() > TOO_BIG) {
            f.big += 1;
            continue;
        }
        let text = std::fs::read(&p).map_err(|e| format!("{}: {}", p.display(), e))?;
        f.files += 1;
        let list = statements(&String::from_utf8_lossy(&text), lang_of(&p).unwrap());
        if !list.is_empty() {
            f.list.push((shown(&p), list));
        }
    }
    Ok(f)
}

impl Found {
    pub(super) fn told(&self) -> String {
        format!("{} found in {}; {} put together while the program runs and not tried.", many(self.statements, "SQL statement", "SQL statements"), many(self.files, "source file", "source files"), many(self.loose, "of them is", "of them are"))
    }

    pub(super) fn left_out(&self) -> String {
        let mut o = String::new();
        if !self.skipped.is_empty() {
            o += &format!(" Folders of others' code or of built files, left out: {}.", self.skipped.iter().map(String::as_str).collect::<Vec<_>>().join(", "));
        }
        if self.big > 0 {
            o += &format!(" {} over {} MiB, left out.", many(self.big, "source file", "source files"), TOO_BIG >> 20);
        }
        o
    }

    pub(super) fn json(&self) -> String {
        format!("\"source\":{{\"files\":{},\"statements\":{},\"not_put_together\":{}}},", self.files, self.statements, self.loose)
    }
}

impl Check {
    /// Try what the source has: first what makes tables, then the rest. What
    /// it changes in rows is undone, and it takes no table away.
    pub(super) fn source(&mut self, mut found: Found) -> Result<(), String> {
        let list = std::mem::take(&mut found.list);
        let first = self.files.len();
        self.files.extend(list.iter().map(|(f, _)| f.clone()));
        let mut conn = self.open(&self.db.clone())?;
        let makes = |s: &str| matches!(word(words(s.as_bytes()).first()).as_str(), "CREATE" | "ALTER");
        let all = list.iter().map(|(_, l)| l.len() as u64).sum();
        let mut done = 0;
        for tables in [true, false] {
            for (i, (_, l)) in list.iter().enumerate() {
                for q in l.iter().filter(|q| makes(&q.text) == tables) {
                    if STOP.load(Ordering::Relaxed) {
                        return Err("stopped".into());
                    }
                    self.tick(first + i, || (done, all));
                    done += 1;
                    self.try_one(&mut conn, first + i, q, &mut found)?;
                }
            }
        }
        self.source = Some(found);
        Ok(())
    }

    fn try_one(&mut self, conn: &mut Client, file: usize, q: &Sql, found: &mut Found) -> Result<(), String> {
        if let Some(why) = &q.open {
            found.statements += 1;
            found.loose += 1;
            let what = q.text.split_whitespace().collect::<Vec<_>>().join(" ");
            self.findings.push(Finding { file, line: q.line, verdict: Verdict::Unknown, what: cut(what.as_bytes(), 107), sql: cut(q.text.as_bytes(), 600), why: why.clone(), instead: "It was not tried. Give a query log: it has the statement as it was sent.".into(), times: 1 });
            return Ok(());
        }
        let mut pieces = Splitter::new(q.text.as_bytes());
        while let Some(mut p) = pieces.next().map_err(|e| e.to_string())? {
            p.line = if q.lines { q.line + p.line - 1 } else { q.line };
            let toks = words(&p.text);
            let s = shape(&toks);
            found.statements += 1;
            let (marks, rows) = (p.marks, matches!(s.verb.as_str(), "SELECT" | "WITH" | "INSERT" | "REPLACE" | "UPDATE" | "DELETE" | "CALL"));
            let takes = s.verb.starts_with("DROP") || s.verb.starts_with("TRUNCATE") || s.verb.starts_with("RENAME");
            p.marks |= takes;
            if rows {
                both(conn, b"BEGIN");
            }
            let mut f = self.judge(conn, file, &p, false, true);
            if let Some(f) = f.as_mut().filter(|f| f.verdict == Verdict::Unknown && takes && !marks && f.why.starts_with("It has ?")) {
                f.why = "It would take away what the others need: it was read, not run.".into();
                f.instead = String::new();
            }
            // Read, not run: does it fail as soon as it has values?
            if rows && marks && f.as_ref().is_some_and(|f| f.why.starts_with("It has ?")) {
                if let Some(t) = with_values(&p.text) {
                    if let Ok(Answer::Error(code @ (1235 | 1049 | 1146 | 1054 | 1305), msg)) = conn.ask(3, &t, WAIT) {
                        let g = self.judge(conn, file, &Piece { line: p.line, text: t, marks: false }, false, true);
                        self.total -= 1;
                        if let Some(g) = g {
                            let old = f.take().unwrap();
                            f = Some(Finding { what: old.what, sql: old.sql, ..g });
                        } else if let Some(f) = &mut f {
                            f.why = format!("{} ({}), and the MySQL beside it refuses it too", msg.trim_end_matches('.'), code);
                            f.instead = String::new();
                        }
                    }
                }
            }
            if rows {
                both(conn, b"ROLLBACK");
            }
            if let Some(mut f) = f {
                // (Words of a person that begin like SQL.)
                if f.verdict == Verdict::MustChange && f.why.contains("(1064)") && matches!(toks.first().map(|t| &t.tok), Some(Tok::Word(w)) if w.chars().all(|c| c.is_ascii_lowercase())) {
                    f.verdict = Verdict::Unknown;
                    f.instead = "It may be no SQL, or a part of it. If MySQL reads it, write it another way, or tell us.".into();
                }
                self.add(f, &s, &conn.db.clone());
            }
        }
        Ok(())
    }
}

/// On nadb, and on the MySQL beside it. (If one is gone, the next statement
/// says so.)
fn both(c: &mut Client, sql: &[u8]) {
    let _ = c.ask(3, sql, WAIT);
    if let Some(t) = &mut c.twin {
        let _ = t.run(3, sql, WAIT);
    }
}

/// The statement with 1 for each `?`.
fn with_values(sql: &[u8]) -> Option<Vec<u8>> {
    let (mut out, mut quote, mut i) = (Vec::new(), None, 0);
    while i < sql.len() {
        let c = sql[i];
        match quote {
            Some(q) => {
                if c == b'\\' && q != b'`' {
                    out.push(c);
                    i += 1;
                    out.push(*sql.get(i)?);
                    i += 1;
                    continue;
                }
                if c == q {
                    quote = None;
                }
            }
            None if matches!(c, b'\'' | b'"' | b'`') => quote = Some(c),
            None if c == b'?' => {
                out.push(b'1');
                i += 1;
                continue;
            }
            None => {}
        }
        out.push(c);
        i += 1;
    }
    Some(out)
}

// ---------- the strings of a language ----------

/// Something the program puts in.
const HOLE: char = '\u{1}';

#[derive(Clone, Debug, PartialEq)]
enum T {
    Word(String),
    Op(&'static str),
    /// Its text, with a HOLE for each value; and are its lines the source's?
    Text(String, bool),
}

#[derive(Clone, Debug)]
struct Tk {
    t: T,
    line: usize,
    /// It is the first of its line.
    first: bool,
}

/// What a string of the language may hold.
#[derive(Clone, Copy)]
struct Kind {
    end: &'static [u8],
    /// `\n` and its like.
    escapes: bool,
    /// Only `\\` and the escaped quote.
    few: bool,
    /// Its end is written in it by doubling it.
    doubled: bool,
    holes: Holes,
    lines: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Holes {
    None,
    /// `${x}`
    Dollar,
    /// `{x}`, and `{{` for a brace
    Brace,
    /// `#{x}`
    Hash,
    /// `$x`, `{$x->y}`, `${x}`
    Php,
}

struct Lexer<'a> {
    b: &'a [u8],
    i: usize,
    line: usize,
    lang: Lang,
    out: Vec<Tk>,
    /// Code within strings.
    inner: Vec<(usize, String)>,
    fresh: bool,
}

const OPS: [&str; 44] = [
    "===", "!==", "...", "+=", ".=", "<<", ":=", "->", "=>", "==", "++", "::", "&&", "||", "!=", "?.", "??", "<=", ">=", "--", "(", ")", "[", "]", "{", "}", ",", ";", ":", "=", "+", "-", "*", "/", "%", ".", "?", "!", "<", ">", "&", "|", "^", "~",
];

impl Lexer<'_> {
    fn at(&self, s: &[u8]) -> bool {
        self.b[self.i..].starts_with(s)
    }

    fn put(&mut self, t: T, line: usize) {
        let first = std::mem::take(&mut self.fresh);
        self.out.push(Tk { t, line, first });
    }

    fn skip_to(&mut self, end: &[u8]) {
        while self.i < self.b.len() && !self.at(end) {
            self.line += (self.b[self.i] == b'\n') as usize;
            self.i += 1;
        }
        if end != b"\n" {
            self.i = (self.i + end.len()).min(self.b.len());
        }
    }

    /// A string whose text begins at `self.i`; None (and nothing read) if it
    /// has no end: then it was none, but an apostrophe.
    fn string(&mut self, k: Kind) -> Option<T> {
        let (mut i, mut line, mut text, mut own) = (self.i, self.line, Vec::new(), true);
        let mut inner = Vec::new();
        let hole = HOLE as u8;
        loop {
            let c = *self.b.get(i)?;
            let rest = &self.b[i..];
            if rest.starts_with(k.end) {
                if k.doubled && rest[k.end.len()..].starts_with(k.end) {
                    text.extend_from_slice(k.end);
                    i += 2 * k.end.len();
                    continue;
                }
                break;
            }
            if c == b'\n' {
                if !k.lines {
                    return None;
                }
                line += 1;
            }
            if c == b'\\' && (k.escapes || k.few) {
                let n = *self.b.get(i + 1)?;
                i += 2;
                if k.few {
                    if n != b'\\' && !k.end.contains(&n) {
                        text.push(c);
                    }
                    text.push(n);
                    line += (n == b'\n') as usize;
                    continue;
                }
                match n {
                    b'n' | b'r' | b't' => {
                        text.push(if n == b't' { b'\t' } else { b'\n' });
                        own &= n == b't';
                    }
                    b'\n' => {
                        line += 1;
                        own = false;
                    }
                    // (MySQL's own, in LIKE.)
                    b'%' | b'_' => text.extend_from_slice(&[b'\\', n]),
                    b'x' | b'u' | b'0' => text.push(b'x'),
                    n => text.push(n),
                }
                continue;
            }
            // Something put in.
            let open = match k.holes {
                Holes::Dollar | Holes::Php if rest.starts_with(b"${") => 2,
                Holes::Php if rest.starts_with(b"{$") => 1,
                Holes::Hash if rest.starts_with(b"#{") => 2,
                Holes::Brace if rest.starts_with(b"{{") || rest.starts_with(b"}}") => {
                    text.push(c);
                    i += 2;
                    continue;
                }
                Holes::Brace if c == b'{' => 1,
                _ => 0,
            };
            if open > 0 {
                let from = i + open;
                let end = closing(self.b, from)?;
                inner.push((line, String::from_utf8_lossy(&self.b[from..end]).into_owned()));
                line += self.b[from..end].iter().filter(|c| **c == b'\n').count();
                text.push(hole);
                i = end + 1;
                continue;
            }
            if k.holes == Holes::Php && c == b'$' && rest.get(1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_') {
                let name = |mut j: usize| {
                    while self.b.get(j).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
                        j += 1;
                    }
                    j
                };
                i = name(i + 1);
                if self.b[i..].starts_with(b"->") {
                    i = name(i + 2);
                } else if self.b.get(i) == Some(&b'[') {
                    i += self.b[i..].iter().position(|c| *c == b']')? + 1;
                }
                text.push(hole);
                continue;
            }
            text.push(if c == hole { b' ' } else { c });
            i += 1;
        }
        self.i = i + k.end.len();
        self.line = line;
        self.inner.append(&mut inner);
        Some(T::Text(String::from_utf8_lossy(&text).into_owned(), own))
    }

    /// `<<~SQL` and `<<<SQL`: `name` begins at `from`.
    fn heredoc(&mut self, from: usize) -> bool {
        let quote = self.b.get(from).copied().filter(|c| matches!(c, b'\'' | b'"'));
        let start = from + quote.is_some() as usize;
        let mut end = start;
        while self.b.get(end).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
            end += 1;
        }
        // (`a <<b`: only names in capitals are taken for one, in Ruby.)
        if end == start || self.b[start].is_ascii_digit() || self.lang == Lang::Rb && self.b[start].is_ascii_lowercase() {
            return false;
        }
        let name = &self.b[start..end];
        let Some(nl) = self.b[end..].iter().position(|c| *c == b'\n').map(|n| end + n + 1) else { return false };
        // Its end: the name alone at the start of a line.
        let (mut j, mut stop) = (nl, None);
        while j < self.b.len() {
            let to = self.b[j..].iter().position(|c| *c == b'\n').map_or(self.b.len(), |n| j + n);
            let l = self.b[j..to].trim_ascii();
            if l.starts_with(name) && !l.get(name.len()).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
                stop = Some(j);
                break;
            }
            j = to + 1;
        }
        let Some(stop) = stop else { return false };
        let holes = match (quote, self.lang) {
            (Some(b'\''), _) => Holes::None,
            (_, Lang::Php) => Holes::Php,
            _ => Holes::Hash,
        };
        let mut body = Lexer { b: &self.b[..stop], i: nl, line: self.line + 1, lang: self.lang, out: Vec::new(), inner: Vec::new(), fresh: false };
        // (To its end, which is no text.)
        let mut text = Vec::new();
        const NEVER: &[u8] = b"\0\0\0";
        let padded: Vec<u8> = [&self.b[nl..stop], NEVER].concat();
        body.b = &padded;
        body.i = 0;
        let kind = Kind { end: NEVER, escapes: holes != Holes::None, few: false, doubled: false, holes, lines: true };
        let own = match body.string(kind) {
            Some(T::Text(t, own)) => {
                text.extend_from_slice(t.as_bytes());
                own
            }
            _ => return false,
        };
        let line = self.line + 1;
        self.inner.append(&mut body.inner);
        let t = T::Text(String::from_utf8_lossy(&text).into_owned(), own);
        self.put(t, line);
        // What follows on the line that began it comes first; then the rest.
        let after = Lexer { b: &self.b[..nl], i: end + quote.is_some() as usize, line: self.line, lang: self.lang, out: Vec::new(), inner: Vec::new(), fresh: false }.run();
        self.out.extend(after.0);
        self.inner.extend(after.1);
        self.line += 1 + self.b[nl..stop].iter().filter(|c| **c == b'\n').count();
        let lead = self.b[stop..].iter().take_while(|c| c.is_ascii_whitespace()).count();
        self.i = stop + lead + name.len();
        true
    }

    fn run(mut self) -> (Vec<Tk>, Vec<(usize, String)>) {
        use Lang::*;
        let plain = |end| Kind { end, escapes: true, few: false, doubled: false, holes: Holes::None, lines: false };
        if self.lang == Php && self.i == 0 {
            self.skip_to(b"<?");
        }
        while self.i < self.b.len() {
            let c = self.b[self.i];
            let line = self.line;
            if c == b'\n' {
                self.line += 1;
                self.fresh = true;
            }
            if c.is_ascii_whitespace() {
                self.i += 1;
                continue;
            }
            // (The line goes on.)
            if self.at(b"\\\n") {
                self.line += 1;
                self.i += 2;
                continue;
            }
            // Comments.
            let slashes = !matches!(self.lang, Py | Rb);
            if slashes && self.at(b"//") || matches!(self.lang, Py | Rb | Php) && c == b'#' && !self.at(b"#[") {
                // (`?>` ends it too.)
                let to = self.b[self.i..].iter().position(|c| *c == b'\n').map_or(self.b.len(), |n| self.i + n);
                let php = if self.lang == Php { self.b[self.i..to].windows(2).position(|w| w == b"?>") } else { None };
                self.i = php.map_or(to, |n| self.i + n);
                continue;
            }
            if slashes && self.at(b"/*") {
                self.i += 2;
                self.skip_to(b"*/");
                continue;
            }
            if self.lang == Php && self.at(b"?>") {
                self.put(T::Op(";"), line);
                self.skip_to(b"<?");
                continue;
            }
            // A regular expression, whose quotes are no strings.
            if c == b'/' && matches!(self.lang, Js | Rb) && self.out.last().is_none_or(|t| matches!(&t.t, T::Op(o) if !matches!(*o, ")" | "]" | "}")) || matches!(&t.t, T::Word(w) if matches!(w.as_str(), "return" | "case" | "typeof" | "if" | "when" | "and" | "or"))) {
                let (mut j, mut class) = (self.i + 1, false);
                while let Some(&c) = self.b.get(j).filter(|c| **c != b'\n') {
                    match c {
                        b'\\' => j += 1,
                        b'[' => class = true,
                        b']' => class = false,
                        b'/' if !class => break,
                        _ => {}
                    }
                    j += 1;
                }
                if self.b.get(j) == Some(&b'/') {
                    self.i = j + 1;
                    self.put(T::Word("/re/".into()), line);
                    continue;
                }
            }
            if self.lang == Php && self.at(b"<<<") {
                let from = self.i + 3 + self.b[self.i + 3..].iter().take_while(|c| **c == b' ').count();
                if self.heredoc(from) {
                    continue;
                }
            }
            if self.lang == Rb && (self.at(b"<<~") || self.at(b"<<-")) && self.heredoc(self.i + 3) || self.lang == Rb && self.at(b"<<") && self.heredoc(self.i + 2) {
                continue;
            }
            // Strings: what comes before the quote, the quote, what it may hold.
            let mut pre = 0;
            if matches!(self.lang, Py | Cs) {
                pre = self.b[self.i..].iter().take(4).take_while(|c| if self.lang == Py { b"rRbBuUfF".contains(c) } else { b"$@".contains(c) }).count();
                let before = self.i.checked_sub(1).map(|i| self.b[i]);
                if pre > 0 && (!matches!(self.b.get(self.i + pre), Some(b'"' | b'\'')) || before.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')) {
                    pre = 0;
                }
            }
            let marks = &self.b[self.i..self.i + pre];
            let (raw, filled) = (marks.iter().any(|c| b"rR@".contains(c)), marks.iter().any(|c| b"fF$".contains(c)));
            let braces = if filled { Holes::Brace } else { Holes::None };
            let q = &self.b[self.i + pre..];
            let kind = match (self.lang, q.first()) {
                (Js, Some(b'`')) => Some((1, Kind { holes: Holes::Dollar, lines: true, ..plain(b"`") })),
                (Go, Some(b'`')) => Some((1, Kind { escapes: false, lines: true, ..plain(b"`") })),
                (Py, _) if q.starts_with(b"\"\"\"") => Some((3, Kind { escapes: !raw, holes: braces, lines: true, ..plain(b"\"\"\"") })),
                (Py, _) if q.starts_with(b"'''") => Some((3, Kind { escapes: !raw, holes: braces, lines: true, ..plain(b"'''") })),
                (Java, _) if q.starts_with(b"\"\"\"") => Some((3, Kind { lines: true, ..plain(b"\"\"\"") })),
                (Cs, _) if q.starts_with(b"\"\"\"") => Some((3, Kind { escapes: false, holes: braces, lines: true, ..plain(b"\"\"\"") })),
                (Cs, Some(b'"')) if raw => Some((1, Kind { escapes: false, doubled: true, holes: braces, lines: true, ..plain(b"\"") })),
                (Php, Some(b'\'')) => Some((1, Kind { escapes: false, few: true, lines: true, ..plain(b"'") })),
                (Php, Some(b'"')) => Some((1, Kind { holes: Holes::Php, lines: true, ..plain(b"\"") })),
                (Rb, Some(b'\'')) => Some((1, Kind { escapes: false, few: true, lines: true, ..plain(b"'") })),
                (Rb, Some(b'"')) => Some((1, Kind { holes: Holes::Hash, lines: true, ..plain(b"\"") })),
                (_, Some(b'"')) => Some((1, Kind { escapes: !raw, holes: braces, ..plain(b"\"") })),
                (_, Some(b'\'')) => Some((1, Kind { escapes: !raw, holes: braces, ..plain(b"'") })),
                _ => None,
            };
            if let Some((n, k)) = kind {
                let back = self.i;
                self.i += pre + n;
                match self.string(k) {
                    Some(t) => self.put(t, line),
                    None => self.i = back + pre + 1,
                }
                continue;
            }
            if c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'@') || c >= 0x80 {
                let from = self.i;
                self.i += 1;
                while self.b.get(self.i).is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$') || *c >= 0x80) {
                    self.i += 1;
                }
                let w = String::from_utf8_lossy(&self.b[from..self.i]).into_owned();
                self.put(T::Word(w), line);
                continue;
            }
            match OPS.iter().find(|o| self.at(o.as_bytes())) {
                Some(o) => {
                    self.i += o.len();
                    self.put(T::Op(o), line);
                }
                None => self.i += 1,
            }
        }
        (self.out, self.inner)
    }
}

/// Where the brace closes that was opened before `i`.
fn closing(b: &[u8], mut i: usize) -> Option<usize> {
    let mut depth = 0;
    loop {
        match *b.get(i)? {
            b'{' => depth += 1,
            b'}' if depth == 0 => return Some(i),
            b'}' => depth -= 1,
            q @ (b'\'' | b'"' | b'`') => {
                // (Not an apostrophe: one that closes on this line.)
                let mut j = i + 1;
                while b.get(j).is_some_and(|c| *c != q && (*c != b'\n' || q == b'`')) {
                    j += 1 + (b[j] == b'\\') as usize;
                }
                if b.get(j) == Some(&q) {
                    i = j;
                }
            }
            _ => {}
        }
        i += 1;
    }
}

// ---------- strings put together ----------

fn statements(src: &str, lang: Lang) -> Vec<Sql> {
    let mut out = Vec::new();
    let mut todo = vec![(1, src.to_string(), false)];
    while let Some((line, code, inner)) = todo.pop() {
        // (A piece of PHP within a string has no `<?`.)
        let lang_i = if inner && lang == Lang::Php { Lang::Java } else { lang };
        let l = Lexer { b: code.as_bytes(), i: 0, line, lang: lang_i, out: Vec::new(), inner: Vec::new(), fresh: true };
        let (toks, more) = l.run();
        chains(&toks, lang, &mut out);
        todo.extend(more.into_iter().map(|(l, c)| (l, c, true)));
    }
    out.sort_by_key(|q| q.line);
    out
}

fn op(t: Option<&Tk>, o: &str) -> bool {
    matches!(t, Some(Tk { t: T::Op(x), .. }) if *x == o)
}

fn name(t: Option<&Tk>) -> Option<&str> {
    match t {
        Some(Tk { t: T::Word(w), .. }) => Some(w),
        _ => None,
    }
}

/// The end of one operand that is no string: `a.b(c)[d]`, `(...)`, `1`.
fn operand(t: &[Tk], mut i: usize, lang: Lang) -> usize {
    let skip = |mut i: usize| {
        let mut depth = 0;
        while let Some(k) = t.get(i) {
            match k.t {
                T::Op("(" | "[" | "{") => depth += 1,
                T::Op(")" | "]" | "}") => depth -= 1,
                _ => {}
            }
            i += 1;
            if depth == 0 {
                break;
            }
        }
        i
    };
    while op(t.get(i), "!") || op(t.get(i), "-") || op(t.get(i), "&") || op(t.get(i), "*") {
        i += 1;
    }
    match t.get(i).map(|k| &k.t) {
        Some(T::Op("(" | "[")) => i = skip(i),
        Some(T::Word(w)) => {
            i += 1;
            if matches!(w.as_str(), "new" | "await") {
                i += 1;
            }
        }
        _ => return i,
    }
    loop {
        match t.get(i).map(|k| &k.t) {
            Some(T::Op("(" | "[")) if !t[i].first => i = skip(i),
            Some(T::Op("->" | "::" | "?.")) => i += 2,
            Some(T::Op(".")) if lang != Lang::Php => i += 2,
            _ => return i,
        }
    }
}

/// Finds the strings that begin with SQL, with all that is joined to them.
fn chains(t: &[Tk], lang: Lang, out: &mut Vec<Sql>) {
    let plus = if lang == Lang::Php { "." } else { "+" };
    let mut i = 0;
    while i < t.len() {
        let T::Text(first, lines) = &t[i].t else {
            i += 1;
            continue;
        };
        let (from, line) = (i, t[i].line);
        let (mut text, mut lines) = (first.clone(), *lines);
        i += 1;
        // ["SELECT a", "FROM t"].join(" ")
        if op(from.checked_sub(1).and_then(|k| t.get(k)), "[") {
            let (mut k, mut all) = (i, text.clone());
            while let (true, Some(T::Text(s, _))) = (op(t.get(k), ","), t.get(k + 1).map(|k| &k.t)) {
                all = all + "\n" + s;
                k += 2;
            }
            k += op(t.get(k), ",") as usize;
            if op(t.get(k), "]") && op(t.get(k + 1), ".") && name(t.get(k + 2)) == Some("join") {
                (text, lines) = (all, false);
                i = operand(t, k + 3, lang).max(k + 3);
                if op(t.get(k + 3), "(") {
                    while !op(t.get(i.saturating_sub(1)), ")") && i < t.len() {
                        i += 1;
                    }
                }
            }
        }
        loop {
            match t.get(i).map(|k| &k.t) {
                Some(T::Op(o)) if *o == plus => {
                    if let Some(T::Text(s, _)) = t.get(i + 1).map(|k| &k.t) {
                        text += s;
                        i += 2;
                    } else {
                        text.push(HOLE);
                        i = operand(t, i + 1, lang).max(i + 1);
                    }
                    lines = false;
                }
                // "SELECT a " "FROM t"
                Some(T::Text(s, _)) if lang == Lang::Py || lang == Lang::Rb && !t[i].first => {
                    text += s;
                    i += 1;
                    lines = false;
                }
                _ => break,
            }
        }
        let Some(mut q) = put_together(&text, lang) else { continue };
        (q.line, q.lines) = (line, lines);
        let before = from.checked_sub(1).and_then(|k| t.get(k));
        let because = |s: String| Some(s);
        if q.open.is_none() {
            q.open = if op(before, plus) || op(before, "+=") || op(before, ".=") || op(before, "<<") {
                because("It is put after something else while the program runs.".into())
            } else if op(t.get(i), ".") && lang != Lang::Php && !matches!(name(t.get(i + 1)), Some("trim" | "strip" | "format" | "formatted" | "stripIndent" | "squish" | "freeze" | "dedent" | "Trim" | "TrimSpace" | "html_safe") | None) {
                because(format!("The program changes it (.{}) before it is sent.", name(t.get(i + 1)).unwrap()))
            } else {
                added_to(t, from, i, plus).map(|l| format!("More is added to it on line {}.", l))
            };
        }
        out.push(q);
    }
}

/// `sql = "SELECT ..."`, and later `sql += ...`: the line of that.
fn added_to(t: &[Tk], from: usize, to: usize, plus: &str) -> Option<usize> {
    let mut k = from;
    // (new StringBuilder("..."), String.format("..."))
    while k > 0 && !matches!(t[k - 1].t, T::Op("=" | ":=" | ";" | "{" | "}" | ",")) && from - k < 8 {
        k -= 1;
    }
    if !(op(t.get(k.checked_sub(1)?), "=") || op(t.get(k - 1), ":=")) {
        return None;
    }
    let mut var = name(t.get(k.checked_sub(2)?))?;
    // (const q: string = "...")
    if k >= 4 && op(t.get(k - 3), ":") {
        var = name(t.get(k - 4)).unwrap_or(var);
    }
    let mut j = to;
    while j < t.len() {
        if name(t.get(j)) == Some(var) {
            let next = t.get(j + 1);
            if op(next, "+=") || op(next, ".=") || op(next, "<<") {
                return Some(t[j].line);
            }
            if op(next, ".") && matches!(name(t.get(j + 2)), Some("append" | "Append" | "AppendLine" | "AppendFormat" | "concat" | "insert" | "WriteString" | "push")) {
                return Some(t[j].line);
            }
            if op(next, "=") {
                // (sql = sql + ...; or another statement begins.)
                let again = name(t.get(j + 2)) == Some(var) && op(t.get(j + 3), plus);
                let fills = matches!(t.get(j + 2).map(|k| &k.t), Some(T::Text(s, _)) if s.starts_with(HOLE));
                return (again || fills).then_some(t[j].line);
            }
        }
        j += 1;
    }
    None
}

/// SQL of a text with holes; None if it does not begin like SQL.
fn put_together(text: &str, lang: Lang) -> Option<Sql> {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut open, mut i) = (String::new(), None, 0);
    let mut part = |what: &str| {
        open.get_or_insert_with(|| what.to_string());
    };
    let word_at = |mut j: usize| {
        while c.get(j).is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_') {
            j += 1;
        }
        j
    };
    while i < c.len() {
        match c[i] {
            q @ ('\'' | '"') => {
                let mut j = i + 1;
                while j < c.len() && (c[j] != q || c.get(j + 1) == Some(&q)) {
                    j += if c[j] == '\\' || c[j] == q { 2 } else { 1 };
                }
                let inside = &c[(i + 1).min(c.len())..j.min(c.len())];
                let only: String = inside.iter().collect();
                if inside.contains(&HOLE) || matches!(only.as_str(), "%s" | "%d" | "%v") || only.starts_with('{') && only.ends_with('}') && !only.contains(['"', ':', ',']) {
                    out.push('?');
                } else {
                    out.extend(&c[i..(j + 1).min(c.len())]);
                }
                i = j + 1;
                continue;
            }
            '`' => {
                let j = (i + 1..c.len()).find(|&j| c[j] == '`').unwrap_or(c.len() - 1);
                if c[i..=j].contains(&HOLE) {
                    part("A name in it is put in while the program runs.");
                }
                out.extend(c[i..=j].iter().map(|c| if *c == HOLE { '…' } else { *c }));
                i = j + 1;
                continue;
            }
            '-' if c.get(i + 1) == Some(&'-') && c.get(i + 2).is_none_or(|c| c.is_whitespace()) => {
                i = (i..c.len()).find(|&j| c[j] == '\n').unwrap_or(c.len());
                continue;
            }
            '/' if c.get(i + 1) == Some(&'*') && !matches!(c.get(i + 2), Some('!' | '+')) => {
                let j = (i + 2..c.len()).find(|&j| c[j] == '*' && c.get(j + 1) == Some(&'/')).unwrap_or(c.len());
                out.extend(c[i..j.min(c.len())].iter().filter(|c| **c == '\n'));
                out.push(' ');
                i = j + 2;
                continue;
            }
            _ => {}
        }
        // A value of the program, or a place for one that is no `?`.
        let glued = out.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '`' | '@' | ':'));
        let place = match c[i] {
            HOLE => i + 1,
            '%' if matches!(c.get(i + 1), Some('s' | 'd' | 'v' | 'f' | 'i' | 'u')) && word_at(i + 1) == i + 2 => i + 2,
            '%' if c.get(i + 1) == Some(&'(') && c.get(word_at(i + 2)) == Some(&')') => word_at(i + 2) + 2,
            '{' if matches!(lang, Lang::Py | Lang::Cs | Lang::Java) && c.get(word_at(i + 1)) == Some(&'}') => word_at(i + 1) + 1,
            _ => 0,
        };
        if place > 0 {
            let after = c.get(place).is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '`' | '(' | &HOLE));
            let next = c[place.min(c.len())..].iter().find(|c| !c.is_whitespace()).copied();
            if !glued && !after && is_value(&words(out.as_bytes()), next) {
                out.push('?');
            } else {
                out.push('…');
                part("A part of it that may be more than a value is put in while the program runs.");
            }
            i = place;
            continue;
        }
        let begins = |j: usize| c.get(j).is_some_and(|c| c.is_ascii_alphabetic() || *c == '_');
        if c[i] == ':' && begins(i + 1) && !glued || c[i] == '@' && lang == Lang::Cs && begins(i + 1) && !out.ends_with('@') {
            out.push('?');
            i = word_at(i + 1);
            continue;
        }
        if c[i] == '$' && c.get(i + 1).is_some_and(char::is_ascii_digit) && !glued {
            part("It has $1 for its values, which is another database's way.");
        }
        if c[i] == '?' && c.get(i + 1) == Some(&'?') {
            part("A name in it is put in while the program runs (??).");
        }
        out.push(c[i]);
        i += 1;
    }
    let toks: Vec<Token> = words(out.trim_start().trim_start_matches('(').as_bytes()).into_iter().filter(|t| t.tok != Tok::End).collect();
    if !begins_like_sql(&toks, open.is_some()) {
        return None;
    }
    if open.is_none() && unfinished(&toks) {
        open = Some("It is a part of a statement: the rest is somewhere else.".into());
    }
    Some(Sql { line: 0, text: out, open, lines: false })
}

/// Can what comes next be nothing but a value?
fn is_value(toks: &[Token], next: Option<char>) -> bool {
    let toks: Vec<&Token> = toks.iter().filter(|t| t.tok != Tok::End).collect();
    let w = |i: usize| word(toks.get(i).copied());
    let sym = |i: usize, s: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Sym(x)) if *x == s);
    let Some(last) = toks.len().checked_sub(1) else { return false };
    // The brackets that are open here.
    let mut opened = Vec::new();
    for i in 0..=last {
        if sym(i, "(") {
            opened.push(i);
        } else if sym(i, ")") {
            opened.pop();
        }
    }
    // Of values: IN (, VALUES (...), (, name( of a function.
    let of_values = |i: usize| {
        let Some(b) = i.checked_sub(1) else { return false };
        if matches!(w(b).as_str(), "IN" | "VALUES" | "VALUE" | "AGAINST") {
            return true;
        }
        if sym(b, ",") {
            // ..., (: rows, if it began with VALUES
            return (0..b).rev().find(|&k| matches!(w(k).as_str(), "VALUES" | "VALUE" | "SELECT" | "SET" | "WHERE" | "INTO")).is_some_and(|k| w(k).starts_with("VALUE"));
        }
        const NOT: [&str; 26] = ["SELECT", "FROM", "JOIN", "WHERE", "AND", "OR", "ON", "SET", "BY", "INTO", "EXISTS", "AS", "NOT", "HAVING", "UNION", "ALL", "KEY", "INDEX", "TABLE", "WHEN", "USING", "UNIQUE", "DISTINCT", "LIKE", "THEN", "ELSE"];
        let f = w(b);
        !f.is_empty() && !NOT.contains(&f.as_str()) && !b.checked_sub(1).is_some_and(|a| sym(a, ".") || matches!(w(a).as_str(), "INTO" | "TABLE" | "INSERT" | "REPLACE" | "IGNORE" | "UPDATE" | "JOIN" | "REFERENCES" | "FROM" | "KEY" | "INDEX" | "ON" | "AS"))
    };
    match &toks[last].tok {
        Tok::Sym("*") => last > 0 && !matches!(w(last - 1).as_str(), "SELECT" | "DISTINCT") && !sym(last - 1, ",") && !sym(last - 1, "."),
        Tok::Sym("=" | "<" | ">" | "<=" | ">=" | "<>" | "!=" | "<=>" | "+" | "-" | "/" | "%") => true,
        // (VALUES (?) alone may be a whole list.)
        Tok::Sym("(") => of_values(last) && !(next == Some(')') && last > 0 && w(last - 1).starts_with("VALUE")),
        Tok::Sym(",") => match opened.last() {
            Some(o) => of_values(*o),
            None => (0..last).rev().find(|&k| matches!(w(k).as_str(), "LIMIT" | "BY" | "SELECT" | "SET" | "FROM")).is_some_and(|k| w(k) == "LIMIT"),
        },
        Tok::Word(_) => match w(last).as_str() {
            "LIKE" | "REGEXP" | "RLIKE" | "LIMIT" | "OFFSET" | "THEN" | "ELSE" | "INTERVAL" | "BETWEEN" | "DIV" | "MOD" => true,
            "AND" => (0..last).rev().find(|&k| matches!(w(k).as_str(), "BETWEEN" | "AND" | "OR" | "WHERE" | "ON" | "HAVING" | "WHEN")).is_some_and(|k| w(k) == "BETWEEN"),
            _ => false,
        },
        _ => false,
    }
}

/// Is it SQL, and not a sentence? (`open`: a part of it is not known.)
fn begins_like_sql(toks: &[Token], open: bool) -> bool {
    let Some(Tok::Word(verb)) = toks.first().map(|t| &t.tok) else { return false };
    let small = verb.chars().all(|c| c.is_ascii_lowercase());
    if !small && !verb.chars().all(|c| c.is_ascii_uppercase()) || toks.len() < 2 {
        return false;
    }
    let w = |i: usize| word(toks.get(i));
    let has = |l: &[&str]| (1..toks.len()).any(|i| l.contains(&w(i).as_str()));
    let sym = |i: usize, s: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Sym(x)) if *x == s);
    match verb.to_ascii_uppercase().as_str() {
        "SELECT" => !small || has(&["FROM"]) && w(1) != "FROM",
        "WITH" => has(&["AS"]) && (1..toks.len()).any(|i| sym(i, "(")),
        "INSERT" | "REPLACE" => matches!(w(1).as_str(), "INTO" | "IGNORE" | "LOW_PRIORITY" | "HIGH_PRIORITY" | "DELAYED") && (!small || open || has(&["VALUES", "VALUE", "SET", "SELECT"])),
        "UPDATE" => has(&["SET"]) || !small && open,
        "DELETE" => has(&["FROM"]) && toks.len() > 2,
        "CREATE" | "ALTER" | "DROP" => shape(toks).verb.contains(' ') && toks.len() > 2 && (!small || matches!(w(1).as_str(), "TABLE" | "INDEX" | "VIEW" | "DATABASE" | "UNIQUE" | "OR" | "TEMPORARY")),
        "TRUNCATE" => w(1) == "TABLE" || !small && toks.len() == 2,
        "CALL" => !small && sym(2, "("),
        "SET" => !small && (sym(2, "=") || sym(3, "=") || w(1) == "NAMES"),
        "SHOW" => !small && matches!(w(1).as_str(), "TABLES" | "DATABASES" | "COLUMNS" | "CREATE" | "INDEX" | "KEYS" | "STATUS" | "VARIABLES" | "FULL" | "ENGINE" | "ENGINES" | "TABLE" | "GLOBAL" | "SESSION" | "PROCESSLIST" | "TRIGGERS" | "MASTER" | "SLAVE" | "REPLICA" | "BINARY"),
        "LOAD" => w(1) == "DATA",
        "LOCK" => !small && matches!(w(1).as_str(), "TABLES" | "TABLE"),
        "RENAME" => !small && w(1) == "TABLE",
        _ => false,
    }
}

/// Does it end where a statement cannot?
fn unfinished(toks: &[Token]) -> bool {
    let depth = toks.iter().map(|t| (t.tok == Tok::Sym("(")) as i32 - (t.tok == Tok::Sym(")")) as i32).sum::<i32>();
    let open_end = match toks.last().map(|t| &t.tok) {
        Some(Tok::Sym(s)) => !matches!(*s, ")" | "*" | ";"),
        Some(Tok::Word(w)) => matches!(w.to_ascii_uppercase().as_str(), "SELECT" | "FROM" | "WHERE" | "AND" | "OR" | "SET" | "INTO" | "VALUES" | "VALUE" | "ON" | "BY" | "IN" | "LIKE" | "JOIN" | "LEFT" | "INNER" | "AS" | "LIMIT" | "HAVING" | "BETWEEN" | "NOT" | "IS" | "TABLE" | "UNION" | "ALL" | "DISTINCT"),
        _ => false,
    };
    let insert = matches!(word(toks.first()).as_str(), "INSERT" | "REPLACE") && !toks.iter().any(|t| matches!(word(Some(t)).as_str(), "VALUES" | "VALUE" | "SET" | "SELECT" | "TABLE"));
    depth > 0 || open_end || insert
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (Its line, its text; `~` before one that is not known.)
    fn of(lang: Lang, src: &str) -> Vec<String> {
        statements(src, lang).iter().map(|q| format!("{}{} {}", if q.open.is_some() { "~" } else { "" }, q.line, q.text.split_whitespace().collect::<Vec<_>>().join(" "))).collect()
    }

    #[test]
    fn javascript() {
        let src = r#"
// "SELECT 1 FROM comment"
const re = /'/g, it = "Select a file", s = 'Delete this?';
db.query('SELECT * FROM t WHERE id = ?', [id]);
db.query(`SELECT *
  FROM t WHERE id = ${id} AND name LIKE '%${q}%' LIMIT ${n}, ${m}`);
db.query("SELECT a FROM t " + "WHERE b = " + x.y(1, "c")[0] + " AND c IN (" + ids + ")");
db.query(`SELECT ${cols} FROM t`);
db.query(`SELECT * FROM ${table} WHERE a = 1`);
db.query(`SELECT * FROM t WHERE ${cond}`);
let sql = "SELECT * FROM t WHERE 1 = 1";
if (a) sql += " AND a = 1";
let two: string = "SELECT 2 FROM t";
two = "x";
db.query(["SELECT a", "FROM t"].join("\n"), 1);
db.query(`UPDATE t SET ?? = ? WHERE id = ?`);
db.query("INSERT INTO t (a, b) VALUES (" + a + ", " + b + ")");
db.query("INSERT INTO t (a, b) VALUES (" + marks + ")");
db.query("SELECT * FROM t WHERE a BETWEEN " + a + " AND " + b);
f(`x ${g("DELETE FROM t WHERE id = 1")}`);
<p>don't</p>; db.query("SELECT 9 FROM t");
db.query(pre + "SELECT 8 FROM t");
db.query("SELECT a, b FROM t WHERE");
q("select from the list"); q("update your settings"); q("SELECT x FROM t".replace("x", y));
"#;
        assert_eq!(
            of(Lang::Js, src),
            [
                "4 SELECT * FROM t WHERE id = ?",
                "5 SELECT * FROM t WHERE id = ? AND name LIKE ? LIMIT ?, ?",
                "7 SELECT a FROM t WHERE b = ? AND c IN (?)",
                "~8 SELECT … FROM t",
                "~9 SELECT * FROM … WHERE a = 1",
                "~10 SELECT * FROM t WHERE …",
                "~11 SELECT * FROM t WHERE 1 = 1",
                "13 SELECT 2 FROM t",
                "15 SELECT a FROM t",
                "~16 UPDATE t SET ?? = ? WHERE id = ?",
                "17 INSERT INTO t (a, b) VALUES (?, ?)",
                "~18 INSERT INTO t (a, b) VALUES (…)",
                "19 SELECT * FROM t WHERE a BETWEEN ? AND ?",
                "20 DELETE FROM t WHERE id = 1",
                "21 SELECT 9 FROM t",
                "~22 SELECT 8 FROM t",
                "~23 SELECT a, b FROM t WHERE",
                "~24 SELECT x FROM t",
            ]
        );
    }

    #[test]
    fn python() {
        let src = "# 'SELECT 0 FROM c'\ncur.execute(\"\"\"\n  SELECT a FROM t\n  WHERE b = %s AND d = %(day)s\"\"\", (b,))\ncur.execute('SELECT a '\n  'FROM t')\ncur.execute(f\"SELECT a FROM t WHERE b = {b!r} AND f = '{{x}}'\")\ncur.execute(\"SELECT a FROM {} WHERE b = {}\".format(t, b))\ncur.execute(\"SELECT DATE_FORMAT(d, '%Y-%m-%d') FROM t WHERE u = :who\")\nq = \"SELECT a FROM t\"\nq = q + \" WHERE 1\"\nx = r'SELECT a FROM t WHERE b REGEXP \"\\d\"'\n";
        assert_eq!(
            of(Lang::Py, src),
            [
                "2 SELECT a FROM t WHERE b = ? AND d = ?",
                "5 SELECT a FROM t",
                "7 SELECT a FROM t WHERE b = ? AND f = ?",
                "~8 SELECT a FROM … WHERE b = ?",
                "9 SELECT DATE_FORMAT(d, '%Y-%m-%d') FROM t WHERE u = ?",
                "~10 SELECT a FROM t",
                "12 SELECT a FROM t WHERE b REGEXP \"\\d\"",
            ]
        );
    }

    #[test]
    fn php_and_ruby() {
        let src = "<p>It's \"SELECT 0 FROM html\"</p>\n<?php\n$q = 'SELECT a FROM t WHERE b = ' . $b . ' AND c = \\'x\\'';\n$db->query(\"SELECT * FROM t\n WHERE a = $a AND b = '{$o->b}' AND c = $r[c]\");\n$s = <<<SQL\n  SELECT a FROM t\n  WHERE b = {$b}\n  SQL;\n$db->query(\"SELECT * FROM {$p}users\");\n$z = \"SELECT 1 FROM t\"; $z .= ' WHERE 2'; ?>\n<b>don't</b>\n<?php f(\"DELETE FROM t WHERE id = :id\"); // it's\n";
        assert_eq!(of(Lang::Php, src), ["3 SELECT a FROM t WHERE b = ? AND c = 'x'", "4 SELECT * FROM t WHERE a = ? AND b = ? AND c = ?", "7 SELECT a FROM t WHERE b = ?", "~10 SELECT * FROM …users", "~11 SELECT 1 FROM t", "13 DELETE FROM t WHERE id = ?"]);
        let src = "# it's\nconn.execute(<<~SQL, 1)\n  SELECT a FROM t\n  WHERE b = #{b}\nSQL\nx = \"UPDATE t SET a = #{a} WHERE id = #{id}\"\ny = 'SELECT a FROM t ' \\\n  'WHERE b = 1'\nlist << \"SELECT 1 FROM t\"\n";
        assert_eq!(of(Lang::Rb, src), ["3 SELECT a FROM t WHERE b = ?", "6 UPDATE t SET a = ? WHERE id = ?", "7 SELECT a FROM t WHERE b = 1", "~9 SELECT 1 FROM t"]);
    }

    #[test]
    fn java_go_and_csharp() {
        let src = "char c = '\"';\nString q = \"SELECT a \" +\n  \"FROM t WHERE b = ?\";\nString r = \"\"\"\n  SELECT b\n  FROM t\"\"\";\nStringBuilder sb = new StringBuilder(\"SELECT c FROM t\");\nsb.append(\" WHERE 1\");\nString.format(\"SELECT d FROM t WHERE e = %d\", e);\n";
        assert_eq!(of(Lang::Java, src), ["2 SELECT a FROM t WHERE b = ?", "4 SELECT b FROM t", "~7 SELECT c FROM t", "9 SELECT d FROM t WHERE e = ?"]);
        let src = "r := '\"'\nrows, err := db.Query(`SELECT a\nFROM t WHERE b = ?`, b)\ndb.Exec(fmt.Sprintf(\"DELETE FROM %s WHERE id = %d\", t, id))\n";
        assert_eq!(of(Lang::Go, src), ["2 SELECT a FROM t WHERE b = ?", "~4 DELETE FROM … WHERE id = ?"]);
        let src = "var a = @\"SELECT \"\"a\"\" FROM t\nWHERE b = @b\";\nvar c = $\"SELECT a FROM t WHERE b = {b}\";\nvar d = $@\"SELECT a FROM t\nWHERE b = '{b}'\";\n";
        assert_eq!(of(Lang::Cs, src), ["1 SELECT \"a\" FROM t WHERE b = ?", "3 SELECT a FROM t WHERE b = ?", "4 SELECT a FROM t WHERE b = ?"]);
    }

    #[test]
    fn anything_at_all_ends() {
        let bits = ["'", "\"", "`", "${", "#{", "{", "}", "\\", "<<<A\n", "<<~A\n", "A\n", "\"\"\"", "<?php ", "?>", "/", "/*", "*/", "//", "SELECT ", " FROM t", "+", ".", "%s", "$x[", "[", "]", ".join(", "é", "\n", "@", "$", "(", ")", "=", "q", "-- ", "%("];
        let mut n = 7u64;
        for _ in 0..20_000 {
            let mut s = String::new();
            for _ in 0..12 {
                n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                s += bits[(n >> 33) as usize % bits.len()];
            }
            for l in [Lang::Js, Lang::Py, Lang::Php, Lang::Rb, Lang::Java, Lang::Go, Lang::Cs] {
                statements(&s, l);
            }
        }
    }
}
