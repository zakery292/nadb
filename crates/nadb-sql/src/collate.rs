//! The order and the equality of texts, as MySQL's collations have them.
//!
//! A text has a form under each: other characters, one or two for each weight
//! MySQL gives (weights/*.txt), so chosen that the bytes of two forms are in
//! the order of the texts, and the same where the texts are equal. Keys, GROUP
//! BY, joins and sets hold forms; `compare` reads two texts side by side. The
//! weights of ASCII characters are one byte in the form, so a key of plain
//! text is as long as the text. What is between them (`æ`, `’`) is a byte that
//! says where and a character; what is after `z` one character.
//!
//! - PAD SPACE: the shorter text goes on as spaces. Then each form ends in END,
//!   and a run of spaces is written as LESS or MORE, by what follows it: a tab
//!   is less than the end of a text, `!` more.
//! - The 0900 collations have three levels: letters, accents, case. `_as_ci`
//!   takes two, `_as_cs` all: NEXT parts them, and usual weights (no accent, a
//!   small letter) at the end of a level are left out. So only a text with
//!   accents or capitals is longer.
//!
//! `VERSION` is of all this: keys on disk are forms. (The weights are the
//! Unicode Consortium's: weights/LICENSE-UNICODE.)

use std::cmp::Ordering;
use std::sync::OnceLock;

/// The version of the forms (above). Another one is other keys: a node does
/// not start on data that has them.
pub const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Coll {
    /// utf8mb4_0900_ai_ci
    Ai,
    /// utf8mb4_0900_as_ci
    AsCi,
    /// utf8mb4_0900_as_cs
    AsCs,
    /// utf8mb4_unicode_ci
    Unicode,
    /// utf8mb4_unicode_520_ci
    Unicode520,
    /// utf8mb4_general_ci
    General,
    /// latin1_swedish_ci
    Latin1,
    /// latin1_bin: by the bytes of latin1, which has `€` before `é`.
    Latin1Bin,
}

const NEXT: char = '\u{1}';
/// The usual weight of the second and third level.
const USUAL: char = '\u{2}';

impl Coll {
    pub fn of(name: &str) -> Option<Coll> {
        // (utf8_general_ci: the old name of utf8mb3's.)
        if let Some(rest) = name.strip_prefix("utf8_") {
            return Coll::of(&format!("utf8mb3_{}", rest));
        }
        Some(match name {
            "utf8mb4_0900_ai_ci" => Coll::Ai,
            "utf8mb4_0900_as_ci" => Coll::AsCi,
            "utf8mb4_0900_as_cs" => Coll::AsCs,
            "utf8mb4_unicode_ci" | "utf8mb3_unicode_ci" | "ucs2_unicode_ci" | "utf16_unicode_ci" | "utf32_unicode_ci" => Coll::Unicode,
            "utf8mb4_unicode_520_ci" | "utf8mb3_unicode_520_ci" | "ucs2_unicode_520_ci" | "utf16_unicode_520_ci" | "utf32_unicode_520_ci" => Coll::Unicode520,
            "utf8mb4_general_ci" | "utf8mb3_general_ci" | "ascii_general_ci" | "ucs2_general_ci" | "utf16_general_ci" | "utf16le_general_ci" | "utf32_general_ci" => Coll::General,
            "latin1_swedish_ci" => Coll::Latin1,
            "latin1_bin" => Coll::Latin1Bin,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Coll::Ai => "utf8mb4_0900_ai_ci",
            Coll::AsCi => "utf8mb4_0900_as_ci",
            Coll::AsCs => "utf8mb4_0900_as_cs",
            Coll::Unicode => "utf8mb4_unicode_ci",
            Coll::Unicode520 => "utf8mb4_unicode_520_ci",
            Coll::General => "utf8mb4_general_ci",
            Coll::Latin1 => "latin1_swedish_ci",
            Coll::Latin1Bin => "latin1_bin",
        }
    }
    pub fn pad(self) -> bool {
        !matches!(self, Coll::Ai | Coll::AsCi | Coll::AsCs)
    }
    fn levels(self) -> usize {
        match self {
            Coll::AsCi => 2,
            Coll::AsCs => 3,
            _ => 1,
        }
    }

    fn table(self) -> &'static Table {
        static TABLES: [OnceLock<Table>; 5] = [const { OnceLock::new() }; 5];
        let (i, text) = match self {
            Coll::Ai | Coll::AsCi | Coll::AsCs => (0, include_str!("weights/0900.txt")),
            Coll::Unicode => (1, include_str!("weights/unicode.txt")),
            Coll::Unicode520 => (2, include_str!("weights/unicode_520.txt")),
            Coll::General => (3, include_str!("weights/general.txt")),
            Coll::Latin1 => (4, include_str!("weights/latin1_swedish.txt")),
            Coll::Latin1Bin => unreachable!("has no weights"),
        };
        TABLES[i].get_or_init(|| Table::read(text, self))
    }

    /// ASCII weights for checking many short words without allocating a
    /// String for each one. A zero or non-ASCII weight needs the full form.
    pub(crate) fn ascii_ai() -> &'static [u8] {
        &Coll::Ai.table().ascii
    }

    /// The form of `s`: see above.
    pub fn form(self, s: &str) -> String {
        if self == Coll::Latin1Bin {
            return padded(&latin1(s));
        }
        let t = self.table();
        self.short(t, s).unwrap_or_else(|| self.long(t, s))
    }

    fn long(self, t: &'static Table, s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 1);
        let usual = self.first(t, s, &mut out);
        if self.pad() {
            out.push(t.end);
        }
        if usual || self.levels() == 1 {
            return out;
        }
        for level in 1..self.levels() {
            out.push(NEXT);
            let mut held = 0;
            for w in Level::new(t, s, level) {
                if w == USUAL {
                    held += 1;
                } else {
                    out.extend(std::iter::repeat_n(USUAL, held));
                    held = 0;
                    out.push(w);
                }
            }
        }
        while out.ends_with(NEXT) {
            out.pop();
        }
        out
    }

    /// The form of a text of ASCII characters with one usual weight each, as
    /// most are: byte by byte. None: not one.
    fn short(self, t: &'static Table, s: &str) -> Option<String> {
        let level = self.levels() as u8 - 1;
        // (No weight is this: spaces are as others where they do not pad.)
        let space = if !self.pad() { 0 } else if t.more.is_ascii() { t.space as u8 } else { return None };
        let mut out = Vec::with_capacity(s.len() + 1);
        let mut spaces = 0;
        for &c in s.as_bytes() {
            let w = *t.ascii.get(usize::from(c))?;
            if w == 0 || w >= 128 || t.usual[usize::from(c)] < level {
                return None;
            }
            if w == space {
                spaces += 1;
                continue;
            }
            if spaces > 0 {
                out.resize(out.len() + spaces, if w < space { t.less } else { t.more } as u8);
                spaces = 0;
            }
            out.push(w);
        }
        if space != 0 {
            out.push(t.end as u8);
        }
        String::from_utf8(out).ok()
    }

    /// What the form of each text begins with that begins with `s`.
    pub fn form_start(self, s: &str) -> String {
        if self == Coll::Latin1Bin {
            return padded_start(&latin1(s));
        }
        let mut out = String::with_capacity(s.len());
        // (Spaces at the end: what comes after them decides how they look.)
        self.first(self.table(), if self.pad() { s.trim_end_matches(' ') } else { s }, &mut out);
        out
    }

    /// The first level; true: the others are the usual ones.
    fn first(self, t: &'static Table, s: &str, out: &mut String) -> bool {
        let (pad, level) = (self.pad(), self.levels() - 1);
        let (mut usual, mut spaces) = (true, 0usize);
        let mut put = |out: &mut String, c: char| {
            if pad && c == t.space {
                spaces += 1;
                return;
            }
            if spaces > 0 {
                out.extend(std::iter::repeat_n(if c < t.space { t.less } else { t.more }, spaces));
                spaces = 0;
            }
            out.push(c);
        };
        for c in s.chars() {
            if (c as u32) < 128 {
                usual &= t.usual[c as usize] >= level as u8;
                if t.ascii[c as usize] != 0 {
                    put(out, t.ascii[c as usize] as char);
                    continue;
                }
            }
            for p in t.parts(c) {
                usual &= level == 0 || p.usual(t, level);
                p.chars(t, 0).for_each(|c| put(out, c));
            }
        }
        usual
    }

    /// The order of the forms of `a` and `b`, read as far as it takes.
    pub fn compare(self, a: &str, b: &str) -> Ordering {
        if self == Coll::Latin1Bin {
            return compare_padded(&latin1(a), &latin1(b));
        }
        let at = alike(a, b);
        if at == a.len() && at == b.len() {
            return Ordering::Equal;
        }
        let t = self.table();
        let (a, b) = (&a[at..], &b[at..]);
        let (x, y) = (a.as_bytes(), b.as_bytes());
        let mut i = 0;
        while i < x.len() && i < y.len() && x[i] < 128 && y[i] < 128 {
            let (p, q) = (t.ascii[x[i] as usize], t.ascii[y[i] as usize]);
            if p == 0 || q == 0 {
                break;
            }
            if p != q {
                return p.cmp(&q);
            }
            i += 1;
        }
        // (The one that goes on may do so with what weighs nothing.)
        let (mut p, mut q) = (Level::new(t, &a[i..], 0), Level::new(t, &b[i..], 0));
        loop {
            match (p.next(), q.next()) {
                (None, None) => break,
                (Some(c), Some(d)) if c == d => {}
                (Some(c), Some(d)) => return c.cmp(&d),
                (Some(c), None) if self.pad() => {
                    if c != t.space {
                        return c.cmp(&t.space);
                    }
                }
                (None, Some(d)) if self.pad() => {
                    if d != t.space {
                        return t.space.cmp(&d);
                    }
                }
                (Some(_), None) => return Ordering::Greater,
                (None, Some(_)) => return Ordering::Less,
            }
        }
        (1..self.levels()).map(|l| Level::new(t, a, l).cmp(Level::new(t, b, l))).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
    }

    /// Are two characters the same to LIKE?
    pub fn same(self, a: char, b: char) -> bool {
        if a == b || self == Coll::Latin1Bin {
            return a == b;
        }
        // (Those past the first plane have one weight, but not to LIKE.)
        if self == Coll::Unicode && (a > '\u{ffff}' || b > '\u{ffff}') {
            return false;
        }
        let t = self.table();
        if a.is_ascii() && b.is_ascii() && self.levels() == 1 {
            return t.ascii[a as usize] == t.ascii[b as usize];
        }
        let (mut x, mut y) = ([0u8; 4], [0u8; 4]);
        self.weighs(a.encode_utf8(&mut x), b.encode_utf8(&mut y))
    }

    /// Have two texts the same weights, spaces at the end counted?
    fn weighs(self, a: &str, b: &str) -> bool {
        let t = self.table();
        (0..self.levels()).all(|l| Level::new(t, a, l).eq(Level::new(t, b, l)))
    }

    /// How many characters come before `sub` in `s`, for INSTR. As MySQL
    /// looks: at each character for as many bytes as `sub` has, a cut
    /// character at their end not counted (`é` is found in `e日`, but `e`
    /// not in `é`).
    pub fn find(self, s: &str, sub: &str) -> Option<usize> {
        if self == Coll::Latin1Bin {
            return s.find(sub).map(|i| s[..i].chars().count());
        }
        let n = if self == Coll::Latin1 { sub.chars().count() } else { sub.len() };
        s.char_indices().enumerate().find_map(|(at, (i, _))| {
            let part = if self == Coll::Latin1 {
                let rest = &s[i..];
                rest.char_indices().map(|x| x.0).chain([rest.len()]).nth(n).map(|e| &rest[..e])?
            } else {
                let mut end = Some(i + n).filter(|e| *e <= s.len())?;
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                // (These compare the bytes where one is cut.)
                if self == Coll::General && end < i + n {
                    return None;
                }
                &s[i..end]
            };
            (part == sub || self.weighs(part, sub)).then_some(at)
        })
    }
}

/// Each character of latin1 as the one with the number of its byte.
fn latin1(s: &str) -> std::borrow::Cow<'_, str> {
    if s.is_ascii() {
        return s.into();
    }
    s.chars().map(|c| crate::value::Charset::Latin1.encode(c.encode_utf8(&mut [0; 4])).filter(|_| crate::value::Charset::Latin1.holds(c)).map_or(c, |b| b[0] as char)).collect::<String>().into()
}

/// How far two texts are the same, in whole characters.
fn alike(a: &str, b: &str) -> usize {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let mut at = x.chunks(64).zip(y.chunks(64)).take_while(|(x, y)| x == y).count() * 64;
    at = at.min(x.len()).min(y.len());
    while at < x.len() && at < y.len() && x[at] == y[at] {
        at += 1;
    }
    while !a.is_char_boundary(at) || !b.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// What the form of a text is under a `_bin` collation that pads: its own
/// characters, but for the spaces; END is what a tab is less than.
pub fn padded(s: &str) -> String {
    let s = s.trim_end_matches(' ');
    let mut out = String::with_capacity(s.len() + 1);
    padded_into(s, &mut out);
    out.push('\u{20}');
    out
}

/// The same for the start of a text.
pub fn padded_start(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    padded_into(s.trim_end_matches(' '), &mut out);
    out
}

fn padded_into(s: &str, out: &mut String) {
    let mut spaces = 0;
    for c in s.chars() {
        if c == ' ' {
            spaces += 1;
            continue;
        }
        if spaces > 0 {
            out.extend(std::iter::repeat_n(if c < ' ' { '\u{1f}' } else { '\u{21}' }, spaces));
            spaces = 0;
        }
        match c {
            // (LESS, END and MORE want two places more than ASCII has: the
            // first two and DEL give theirs.)
            '\0' | '\u{1}' => out.extend(['\0', (c as u8 + 1) as char]),
            '\u{2}'..='\u{1f}' => out.push((c as u8 - 1) as char),
            '!'..='~' => out.push((c as u8 + 1) as char),
            '\u{d7ff}' => out.push('\u{e000}'),
            '\u{10fffe}' | '\u{10ffff}' => out.extend(['\u{10ffff}', if c == '\u{10ffff}' { '\u{2}' } else { '\u{1}' }]),
            _ => out.push(char::from_u32(c as u32 + 1).expect("not the last one")),
        }
    }
}

/// The order of two texts under such a collation.
pub fn compare_padded(a: &str, b: &str) -> Ordering {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let n = x.len().min(y.len());
    let rest = |r: &[u8]| r.iter().find(|&&c| c != b' ').map_or(Ordering::Equal, |c| c.cmp(&b' '));
    x[..n].cmp(&y[..n]).then_with(|| rest(&x[n..])).then_with(|| rest(&y[n..]).reverse())
}

#[derive(Clone, Copy, Default)]
struct Entry {
    at: u32,
    /// How many bytes each level has in `Table::parts`.
    n: [u8; 3],
    listed: bool,
}

/// What a character is made of.
#[derive(Clone, Copy)]
enum Piece {
    Listed(Entry),
    /// By rule: one character or two, and usual levels.
    Made(char, Option<char>),
}

impl Piece {
    fn chars(self, t: &'static Table, level: usize) -> PieceChars {
        match self {
            Piece::Listed(e) => {
                let at = e.at as usize + e.n[..level].iter().map(|n| *n as usize).sum::<usize>();
                PieceChars { listed: t.forms[at..at + e.n[level] as usize].chars(), made: [None; 2] }
            }
            Piece::Made(a, b) => PieceChars { listed: "".chars(), made: if level == 0 { [Some(a), b] } else { [Some(USUAL), None] } },
        }
    }
    fn usual(self, t: &'static Table, upto: usize) -> bool {
        (1..=upto).all(|l| self.chars(t, l).all(|c| c == USUAL))
    }
}

struct PieceChars {
    listed: std::str::Chars<'static>,
    made: [Option<char>; 2],
}

impl Iterator for PieceChars {
    type Item = char;
    fn next(&mut self) -> Option<char> {
        self.listed.next().or_else(|| self.made[0].take()).or_else(|| self.made[1].take())
    }
}

/// One level of a text.
struct Level<'a> {
    t: &'static Table,
    level: usize,
    rest: std::str::Chars<'a>,
    parts: std::iter::Flatten<std::array::IntoIter<Option<Piece>, 3>>,
    at: PieceChars,
}

impl Level<'_> {
    fn new<'a>(t: &'static Table, s: &'a str, level: usize) -> Level<'a> {
        Level { t, level, rest: s.chars(), parts: [None; 3].into_iter().flatten(), at: PieceChars { listed: "".chars(), made: [None; 2] } }
    }
}

impl Iterator for Level<'_> {
    type Item = char;
    fn next(&mut self) -> Option<char> {
        loop {
            if let Some(c) = self.at.next() {
                return Some(c);
            }
            if let Some(p) = self.parts.next() {
                self.at = p.chars(self.t, self.level);
                continue;
            }
            let c = self.rest.next()?;
            if self.level == 0 && c.is_ascii() && self.t.ascii[c as usize] != 0 {
                return Some(self.t.ascii[c as usize] as char);
            }
            self.parts = self.t.parts(c);
        }
    }
}

/// How the characters that no line names weigh.
enum Others {
    /// As in the Unicode Collation Algorithm: CJK signs by their number, then
    /// the rest.
    Uca { signs: Vec<Signs>, hangul: bool },
    /// Those past U+FFFF are all one, the others themselves.
    Own,
}

/// CJK signs one after the other.
struct Signs {
    from: u32,
    to: u32,
    /// The first one's character.
    at: u32,
    /// Only what other characters are said to be: MySQL's older tables give
    /// the sign itself the weight of a place without a character.
    named: bool,
}

struct Table {
    /// The first level of an ASCII character; 0: none, or more than one.
    ascii: [u8; 128],
    /// Up to which level it has the usual weights.
    usual: [u8; 128],
    space: char,
    less: char,
    end: char,
    more: char,
    pages: Vec<Option<Box<[Entry; 256]>>>,
    forms: String,
    /// Past U+FFFF all characters are this one (MySQL's older collations).
    beyond: Option<char>,
    others: Others,
}

/// A weight of the first level as a line has it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Weight {
    Plain(u32),
    /// A CJK sign.
    Sign(u32),
}

type Line = (u32, Vec<Weight>, Vec<u32>, Vec<u32>);

fn nth(from: u32, n: u32) -> char {
    // (No character is a surrogate.)
    let c = from + n;
    char::from_u32(if from < 0xd800 && c >= 0xd800 { c + 0x800 } else { c }).expect("a place for each weight")
}

impl Table {
    fn read(text: &str, coll: Coll) -> Table {
        let num = |s: &str| u32::from_str_radix(s, 16).expect("a number in the weights");
        let (mut lines, mut signs): (Vec<Line>, Vec<(u32, u32, bool)>) = (Vec::new(), Vec::new());
        for l in text.lines() {
            let (head, w) = l.split_once(' ').unwrap_or((l, ""));
            if head.starts_with('!') {
                signs.extend(w.split(' ').map(|r| r.split_once('-').expect("from-to")).map(|(a, b)| (num(a), num(b), false)));
                continue;
            }
            let (from, n, step) = match head.find(['+', '=']) {
                Some(i) => (num(&head[..i]), num(&head[i + 1..]), u32::from(head.as_bytes()[i] == b'+')),
                None => (num(head), 1, 0),
            };
            let mut of = w.split('/');
            let mut first = Vec::new();
            let quads: Vec<u32> = of.next().unwrap_or("").as_bytes().chunks(if coll == Coll::Latin1 { 2 } else { 4 }).map(|q| num(std::str::from_utf8(q).expect("ASCII"))).collect();
            let mut i = 0;
            while i < quads.len() {
                if coll.uca() && (0xfb40..0xfbc0).contains(&quads[i]) {
                    let c = (quads[i] & 0x3f) << 15 | quads[i + 1] & 0x7fff;
                    if !signs.iter().any(|r| (r.0..=r.1).contains(&c)) {
                        signs.push((c, c, true));
                    }
                    first.push(Weight::Sign(c));
                    i += 1;
                } else {
                    first.push(Weight::Plain(quads[i]));
                }
                i += 1;
            }
            let mut level = |size: usize, usual: u32| match of.next().unwrap_or("") {
                "" => vec![usual; first.len()],
                t => t.as_bytes().chunks(size).map(|q| num(std::str::from_utf8(q).expect("ASCII"))).collect::<Vec<_>>(),
            };
            let (second, third) = (level(3, 0x20), level(2, 2));
            for k in 0..n {
                let mut own = first.clone();
                if let (1, Some(Weight::Plain(w))) = (step, own.last_mut()) {
                    *w += k;
                }
                let c = if coll == Coll::Latin1 { crate::value::latin1_char((from + k) as u8) as u32 } else { from + k };
                lines.push((c, own, second.clone(), third.clone()));
            }
        }
        // The weights in order, and which are of an ASCII character.
        let plain = |f: &mut dyn FnMut(u32, u32)| lines.iter().for_each(|(c, w, ..)| w.iter().for_each(|w| if let Weight::Plain(p) = w { f(*c, *p) }));
        let (mut all, mut ascii) = (std::collections::BTreeSet::new(), std::collections::BTreeSet::new());
        plain(&mut |c, w| {
            all.insert(w);
            if c < 128 {
                ascii.insert(w);
            }
        });
        if !coll.uca() {
            // (Characters that no line names are their own weight.)
            all.extend(0..128);
            ascii.extend((0..128).filter(|w| !(b'a' as u32..=b'z' as u32).contains(w)));
        }
        let last = *ascii.last().expect("ASCII");
        let space = lines.iter().find(|l| l.0 == 32).map_or(32, |l| if let Weight::Plain(w) = l.1[0] { w } else { 0 });
        let mut code = std::collections::HashMap::new();
        let mut one = if coll.levels_of_table() > 1 { 2u8 } else { 1 };
        let mut byte = || {
            assert!(one < 128, "one byte for each ASCII weight");
            one += 1;
            (one - 1) as char
        };
        let (mut gap, mut in_gap, mut after): (Option<char>, u32, u32) = (None, 0, 0x80);
        let mut marks = ['\0'; 4];
        for w in all.iter().copied() {
            let c = if ascii.contains(&w) {
                gap = None;
                if w == space && coll.pad() {
                    marks[1] = byte();
                    marks[0] = byte();
                    marks[2] = marks[0];
                    marks[3] = byte();
                } else {
                    let c = byte();
                    if w == space {
                        marks[0] = c;
                    }
                    code.insert(w, (c, None));
                    continue;
                }
                (marks[0], None)
            } else if !coll.uca() {
                (char::from_u32(w.max(0x80)).expect("a character"), None)
            } else if w < last {
                let lead = *gap.get_or_insert_with(|| {
                    in_gap = 0;
                    byte()
                });
                in_gap += 1;
                // (Not what a space is.)
                (lead, Some(nth(0x20, in_gap)))
            } else if w >= 0xfc00 {
                ('\u{10ffff}', None)
            } else {
                after += 1;
                (nth(after - 1, 0), None)
            };
            if c.0 as u32 >= 0xd7ff && c.0 != '\u{10ffff}' && coll.uca() {
                panic!("too many weights");
            }
            code.insert(w, c);
        }
        // CJK signs come after all others, each by its number.
        let mut from = [after, 0x20000];
        signs.sort_unstable();
        let signs: Vec<Signs> = signs
            .into_iter()
            .map(|(a, b, named)| {
                // (Unified signs first, then the extensions.)
                let i = usize::from(!(0x4e00..0xfb00).contains(&a));
                let at = from[i];
                from[i] += b - a + 1;
                assert!(i == 1 || from[0] < 0xd800, "a place for each sign");
                Signs { from: a, to: b, at, named }
            })
            .collect();
        let mut t = Table { ascii: [0; 128], usual: [0; 128], space: marks[0], less: marks[1], end: marks[2], more: marks[3], pages: Vec::new(), forms: String::new(), beyond: None, others: if coll.uca() { Others::Uca { signs, hangul: coll.levels_of_table() > 1 } } else { Others::Own } };
        if !matches!(coll, Coll::Ai | Coll::AsCi | Coll::AsCs | Coll::Unicode520 | Coll::Latin1) {
            t.beyond = Some(if coll.uca() { '\u{10ffff}' } else { '\u{fffd}' });
        }
        // The second level's weights in order: the usual one is the least.
        let seconds: std::collections::BTreeSet<u32> = lines.iter().flat_map(|l| l.2.iter().copied()).collect();
        let second: std::collections::HashMap<u32, char> = seconds.iter().enumerate().map(|(i, w)| (*w, nth(2, i as u32))).collect();
        t.pages = (0..0x1100).map(|_| None).collect();
        for (c, first, two, three) in &lines {
            let mut e = Entry { at: t.forms.len() as u32, n: [0; 3], listed: true };
            for w in first {
                let (a, b) = match w {
                    Weight::Plain(w) => code[w],
                    Weight::Sign(c) => t.sign(*c, true),
                };
                t.forms.push(a);
                t.forms.extend(b);
            }
            e.n[0] = (t.forms.len() - e.at as usize) as u8;
            let at = t.forms.len();
            t.forms.extend(two.iter().map(|w| second[w]));
            e.n[1] = (t.forms.len() - at) as u8;
            let at = t.forms.len();
            t.forms.extend(three.iter().map(|w| char::from_u32(*w).expect("a small number")));
            e.n[2] = (t.forms.len() - at) as u8;
            t.pages[(*c >> 8) as usize].get_or_insert_with(|| Box::new([Entry::default(); 256]))[(*c & 0xff) as usize] = e;
        }
        for c in 0..128u8 {
            let (w, usual) = match t.listed(c as u32) {
                Some(e) => {
                    let of = |l: usize| {
                        let at = e.at as usize + e.n[..l].iter().map(|n| *n as usize).sum::<usize>();
                        &t.forms[at..at + e.n[l] as usize]
                    };
                    let plain = |l: usize| of(l).chars().all(|c| c == USUAL);
                    (if e.n[0] == 1 { of(0).as_bytes()[0] } else { 0 }, if !plain(1) { 0 } else { 1 + u8::from(plain(2)) })
                }
                None => (code[&(c as u32)].0 as u8, 2),
            };
            (t.ascii[c as usize], t.usual[c as usize]) = (w, usual);
        }
        t
    }

    fn listed(&self, c: u32) -> Option<Entry> {
        self.pages[(c >> 8) as usize].as_ref().map(|p| p[(c & 0xff) as usize]).filter(|e| e.listed)
    }

    /// The character of a CJK sign, or of a place without one.
    fn sign(&self, c: u32, named: bool) -> (char, Option<char>) {
        let Others::Uca { signs, .. } = &self.others else { unreachable!("only the UCA has them") };
        match signs.iter().find(|r| (r.from..=r.to).contains(&c) && (named || !r.named)) {
            Some(r) => (nth(r.at + c - r.from, 0), None),
            None => ('\u{30000}', Some(char::from_u32(c).unwrap_or('\u{10ffff}'))),
        }
    }

    fn parts(&self, ch: char) -> std::iter::Flatten<std::array::IntoIter<Option<Piece>, 3>> {
        let c = ch as u32;
        let one = |p: Piece| [Some(p), None, None].into_iter().flatten();
        if let Some(b) = self.beyond.filter(|_| c > 0xffff) {
            return one(Piece::Made(b, None));
        }
        if let Some(e) = self.listed(c) {
            return one(Piece::Listed(e));
        }
        match &self.others {
            Others::Own => one(Piece::Made(if c < 128 { self.ascii[c as usize] as char } else { ch }, None)),
            Others::Uca { hangul, .. } => {
                if *hangul && (0xac00..=0xd7a3).contains(&c) {
                    // A Hangul syllable is its letters.
                    let s = c - 0xac00;
                    let of = |c: u32| self.listed(c).map(Piece::Listed);
                    return [of(0x1100 + s / 588), of(0x1161 + s % 588 / 28), of(0x11a7 + s % 28).filter(|_| s % 28 > 0)].into_iter().flatten();
                }
                let (a, b) = self.sign(c, false);
                one(Piece::Made(a, b))
            }
        }
    }
}

impl Coll {
    fn uca(self) -> bool {
        !matches!(self, Coll::General | Coll::Latin1 | Coll::Latin1Bin)
    }
    /// (The three 0900 ones share a table.)
    fn levels_of_table(self) -> usize {
        if matches!(self, Coll::Ai | Coll::AsCi | Coll::AsCs) { 3 } else { 1 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::TextMode;

    /// Texts with few characters each, of these.
    const OF: &[&str] = &["a", "A", "b", "z", "Z", " ", "\t", "_", "%", "|", "0", "é", "É", "e", "\u{301}", "ß", "s", "æ", "ø", "’", "-", "\u{0}", "\u{1}", "\u{7f}", "\u{200d}", "日", "本", "가", "\u{1100}", "\u{1161}", "\u{fffd}", "\u{ffff}", "😀", "𝒜", "\u{10ffff}", "€", "ﬁ", "Ａ", "½", "אב", "ไ"];

    #[test]
    fn forms_are_in_the_order_of_the_texts() {
        let mut seed = 7u64;
        let mut r = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for i in 0..300_000 {
            let m = TextMode::ALL[i % TextMode::ALL.len()];
            let start: String = (0..r(3)).map(|_| OF[r(OF.len())]).collect();
            let mut text = || start.clone() + &(0..r(4)).map(|_| OF[r(OF.len())]).collect::<String>();
            let (a, b) = (text(), text());
            assert_eq!(m.compare(&a, &b), m.form(&a).cmp(&m.form(&b)), "{:?} {:?} {:?}", m, a, b);
            assert!(m.form(&(start.clone() + &a)).starts_with(&m.form_start(&start)), "{:?} {:?} {:?}", m, start, a);
        }
    }

    /// Some texts in the order MySQL 8.0.45 gives them (`=`: the same).
    #[test]
    fn as_mysql_orders_them() {
        for (c, order) in [
            ("utf8mb4_0900_ai_ci", "\u{0}= < _ < - < ’ < % < | < 0 < a=A=Ａ < æ=ae < b < é=e=É < ß=ss < z=Z < 가 < 日 < 本"),
            ("utf8mb4_0900_as_cs", "a < A < Ａ < á < Á < ab < aB < Ab < áb < b"),
            ("utf8mb4_0900_as_ci", "a=A=Ａ < á=Á < ab=AB < áb < b"),
            ("utf8mb4_unicode_ci", "=  < a\t < a=á=A=a  < b < ss=ß < 😀=𝒜"),
            ("utf8mb4_general_ci", "a\t < a=A=á=a  < a! < b < s=ß < z < _ < | < æ < 日 < 😀=𝒜=\u{fffd}"),
            ("latin1_swedish_ci", "a\t < a=A=á=a  < b < e=é < u < y=ü < z < å < ä=æ < ö < ø"),
            ("utf8mb4_bin", "a\t < a=a  < a! < b < é < 日 < 😀"),
            ("latin1_bin", "Z < a=a  < € < é"),
        ] {
            let m = TextMode::from_collation(c);
            assert_eq!(m.collation(), c);
            let mut before: Option<&str> = None;
            for group in order.split(" < ") {
                for x in group.split('=') {
                    let first = group.split('=').next().unwrap();
                    assert!(m.compare(first, x).is_eq(), "{} {:?} = {:?}", c, first, x);
                    if let Some(b) = before {
                        assert!(m.compare(b, x).is_lt(), "{} {:?} < {:?}", c, b, x);
                    }
                }
                before = group.split('=').next();
            }
        }
        // (The short way makes the same form as the long one.)
        let mut seed = 3u64;
        let mut taken = 0;
        for i in 0..100_000 {
            let TextMode::Folded(c) = TextMode::ALL[i % TextMode::ALL.len()] else { continue };
            if c == Coll::Latin1Bin {
                continue;
            }
            let t: String = (0..i % 9).map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let x = (seed >> 33) as usize;
                if x % 4 == 0 { ' ' } else { (x / 4 % 128) as u8 as char }
            }).collect();
            if let Some(short) = c.short(c.table(), &t) {
                taken += 1;
                assert_eq!(short, c.long(c.table(), &t), "{:?} {:?}", c, t);
            }
        }
        assert!(taken > 20_000, "{}", taken);
        // A key of plain text is as long as the text; with PAD SPACE one more.
        assert_eq!((Coll::Ai.form("Hello World 42").len(), Coll::Unicode.form("Hello World 42").len(), Coll::AsCs.form("hello").len()), (14, 15, 5));
    }
}
