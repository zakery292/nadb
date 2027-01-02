//! Values, column kinds, conversion into a column, and the two encodings:
//! memcomparable key bytes (byte order = value order) and row bytes.

use crate::big::{Num, DIGITS};
use std::cmp::Ordering;

use crate::ast::{Base, Type};
use crate::collate::{self, Coll};

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    UInt(u64),
    /// Scaled integer and scale: Dec(12345, 2) = 123.45
    Dec(i128, u8),
    /// A decimal too large for that, never a smaller one (big.rs).
    Big(Box<Num>),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    /// JSON, as its normalized text (jsonfn.rs). Only while an expression is
    /// worked out: rows and results hold it as Text, in a column of Kind::Json.
    Json(String),
}

/// How text compares (doc 08 §5): parity of behaviour, under nadb's names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextMode {
    /// Code point order (from *_bin).
    Exact { pad: bool },
    /// By weights, as MySQL (collate.rs).
    Folded(Coll),
}

/// utf8mb4_0900_ai_ci: MySQL's default.
impl Default for TextMode {
    fn default() -> TextMode {
        TextMode::Folded(Coll::Ai)
    }
}

/// Collations a query may name: what MySQL 8.0 has for these character sets.
pub fn known_collation(c: &str) -> bool {
    const ALL: &str = " ascii_bin ascii_general_ci binary latin1_bin latin1_danish_ci latin1_general_ci latin1_general_cs latin1_german1_ci latin1_german2_ci latin1_spanish_ci latin1_swedish_ci utf8mb3_bin utf8mb3_croatian_ci utf8mb3_czech_ci utf8mb3_danish_ci utf8mb3_esperanto_ci utf8mb3_estonian_ci utf8mb3_general_ci utf8mb3_general_mysql500_ci utf8mb3_german2_ci utf8mb3_hungarian_ci utf8mb3_icelandic_ci utf8mb3_latvian_ci utf8mb3_lithuanian_ci utf8mb3_persian_ci utf8mb3_polish_ci utf8mb3_romanian_ci utf8mb3_roman_ci utf8mb3_sinhala_ci utf8mb3_slovak_ci utf8mb3_slovenian_ci utf8mb3_spanish2_ci utf8mb3_spanish_ci utf8mb3_swedish_ci utf8mb3_tolower_ci utf8mb3_turkish_ci utf8mb3_unicode_520_ci utf8mb3_unicode_ci utf8mb3_vietnamese_ci utf8mb4_0900_ai_ci utf8mb4_0900_as_ci utf8mb4_0900_as_cs utf8mb4_0900_bin utf8mb4_bg_0900_ai_ci utf8mb4_bg_0900_as_cs utf8mb4_bin utf8mb4_bs_0900_ai_ci utf8mb4_bs_0900_as_cs utf8mb4_croatian_ci utf8mb4_cs_0900_ai_ci utf8mb4_cs_0900_as_cs utf8mb4_czech_ci utf8mb4_danish_ci utf8mb4_da_0900_ai_ci utf8mb4_da_0900_as_cs utf8mb4_de_pb_0900_ai_ci utf8mb4_de_pb_0900_as_cs utf8mb4_eo_0900_ai_ci utf8mb4_eo_0900_as_cs utf8mb4_esperanto_ci utf8mb4_estonian_ci utf8mb4_es_0900_ai_ci utf8mb4_es_0900_as_cs utf8mb4_es_trad_0900_ai_ci utf8mb4_es_trad_0900_as_cs utf8mb4_et_0900_ai_ci utf8mb4_et_0900_as_cs utf8mb4_general_ci utf8mb4_german2_ci utf8mb4_gl_0900_ai_ci utf8mb4_gl_0900_as_cs utf8mb4_hr_0900_ai_ci utf8mb4_hr_0900_as_cs utf8mb4_hungarian_ci utf8mb4_hu_0900_ai_ci utf8mb4_hu_0900_as_cs utf8mb4_icelandic_ci utf8mb4_is_0900_ai_ci utf8mb4_is_0900_as_cs utf8mb4_ja_0900_as_cs utf8mb4_ja_0900_as_cs_ks utf8mb4_latvian_ci utf8mb4_la_0900_ai_ci utf8mb4_la_0900_as_cs utf8mb4_lithuanian_ci utf8mb4_lt_0900_ai_ci utf8mb4_lt_0900_as_cs utf8mb4_lv_0900_ai_ci utf8mb4_lv_0900_as_cs utf8mb4_mn_cyrl_0900_ai_ci utf8mb4_mn_cyrl_0900_as_cs utf8mb4_nb_0900_ai_ci utf8mb4_nb_0900_as_cs utf8mb4_nn_0900_ai_ci utf8mb4_nn_0900_as_cs utf8mb4_persian_ci utf8mb4_pl_0900_ai_ci utf8mb4_pl_0900_as_cs utf8mb4_polish_ci utf8mb4_romanian_ci utf8mb4_roman_ci utf8mb4_ro_0900_ai_ci utf8mb4_ro_0900_as_cs utf8mb4_ru_0900_ai_ci utf8mb4_ru_0900_as_cs utf8mb4_sinhala_ci utf8mb4_sk_0900_ai_ci utf8mb4_sk_0900_as_cs utf8mb4_slovak_ci utf8mb4_slovenian_ci utf8mb4_sl_0900_ai_ci utf8mb4_sl_0900_as_cs utf8mb4_spanish2_ci utf8mb4_spanish_ci utf8mb4_sr_latn_0900_ai_ci utf8mb4_sr_latn_0900_as_cs utf8mb4_sv_0900_ai_ci utf8mb4_sv_0900_as_cs utf8mb4_swedish_ci utf8mb4_tr_0900_ai_ci utf8mb4_tr_0900_as_cs utf8mb4_turkish_ci utf8mb4_unicode_520_ci utf8mb4_unicode_ci utf8mb4_vietnamese_ci utf8mb4_vi_0900_ai_ci utf8mb4_vi_0900_as_cs utf8mb4_zh_0900_as_cs ";
    let c = c.to_ascii_lowercase();
    let c = c.strip_prefix("utf8_").map_or(c.clone(), |x| format!("utf8mb3_{}", x));
    !c.contains(' ') && ALL.contains(&format!(" {} ", c))
}

/// The character sets of MySQL 8.0.
const CHARSETS: &str = " armscii8 ascii big5 binary cp1250 cp1251 cp1256 cp1257 cp850 cp852 cp866 cp932 dec8 eucjpms euckr gb18030 gb2312 gbk geostd8 greek hebrew hp8 keybcs2 koi8r koi8u latin1 latin2 latin5 latin7 macce macroman sjis swe7 tis620 ucs2 ujis utf16 utf16le utf32 utf8 utf8mb3 utf8mb4 ";

pub fn known_charset(c: &str) -> bool {
    !c.contains(' ') && CHARSETS.contains(&format!(" {} ", c))
}

/// Does nadb order texts as this collation of MySQL's does? (Those of a
/// language each move some letters, those of other character sets have
/// orders of their own.)
pub fn ordered(c: &str) -> bool {
    let c = c.to_ascii_lowercase();
    let wide = matches!(c.split('_').next().unwrap_or(""), "utf8mb4" | "utf8mb3" | "utf8" | "ascii" | "ucs2" | "utf16" | "utf16le" | "utf32");
    c == "binary" || wide && c.ends_with("_bin") || Coll::of(&c).is_some()
}

pub fn not_ordered(c: &str) -> String {
    let like = if c.contains("_cs") { "utf8mb4_0900_as_cs" } else if c.contains("0900") { "utf8mb4_0900_ai_ci" } else if c.contains("_bin") { "utf8mb4_bin" } else { "utf8mb4_unicode_ci" };
    format!("collation {} is not supported yet by nadb: it would order texts in another way. Use {}", c, like)
}

/// A character set and a collation as a column or table is given them: do
/// they exist, and do they belong together (P231)? The collations of the
/// character sets known_collation does not list go by their name.
pub fn charset_pair(cs: Option<&str>, co: Option<&str>) -> Result<(), String> {
    let known = |c: &str| !c.is_empty() && !c.contains(' ') && CHARSETS.contains(&format!(" {} ", c));
    let same = |c: &str| if c == "utf8" { "utf8mb3".to_string() } else { c.to_string() };
    let cs = cs.map(str::to_ascii_lowercase).filter(|c| c != "default");
    if let Some(c) = cs.as_deref().filter(|c| !known(c)) {
        return Err(format!("Unknown character set: '{}'", c));
    }
    let Some(co) = co.map(str::to_ascii_lowercase).filter(|c| c != "default") else {
        return match cs.map(|c| crate::catalog::default_collation(&c)).filter(|c| !ordered(c)) {
            Some(c) => Err(not_ordered(&c)),
            None => Ok(()),
        };
    };
    let of = co.split('_').next().unwrap_or("");
    let listed = matches!(of, "ascii" | "binary" | "latin1" | "utf8" | "utf8mb3" | "utf8mb4");
    if !known(of) || (listed && !known_collation(&co)) || (!listed && !(co.ends_with("_ci") || co.ends_with("_bin") || co.ends_with("_cs"))) {
        return Err(format!("Unknown collation: '{}'", co));
    }
    match cs {
        Some(cs) if same(&cs) != same(of) => Err(format!("COLLATION '{}' is not valid for CHARACTER SET '{}'", co, cs)),
        _ if !ordered(&co) => Err(not_ordered(&co)),
        _ => Ok(()),
    }
}

/// What characters a text column can hold: its character set's (P236;
/// values are UTF-8 inside nadb whatever the set, as MySQL's utf8mb4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Charset {
    /// utf8mb4, and the sets nadb does not know the table of.
    #[default]
    Full,
    /// utf8mb3: the Basic Multilingual Plane (no emoji).
    Mb3,
    /// The sets of 2 and 4 bytes, as MySQL writes them to binary (P244):
    /// ucs2 (the Basic Multilingual Plane), utf16, utf16le, utf32.
    Ucs2,
    Utf16,
    Utf16le,
    Utf32,
    /// MySQL's latin1, which is Windows-1252 (with its five holes as C1).
    Latin1,
    Ascii,
}

/// The bytes of 0x...
pub(crate) fn hex_bytes(n: &str) -> Vec<u8> {
    let h = format!("{}{}", if n.len() % 2 == 1 { "0" } else { "" }, n.get(2..).unwrap_or(""));
    (0..h.len() / 2).filter_map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect()
}

/// The character of a byte of latin1.
pub fn latin1_char(b: u8) -> char {
    match CP1252_AT.iter().position(|x| 0x80 + x == b) {
        Some(i) => CP1252[i],
        None => b as char,
    }
}

impl Charset {
    pub fn of(name: &str) -> Charset {
        match name.to_ascii_lowercase().as_str() {
            "ascii" => Charset::Ascii,
            "latin1" => Charset::Latin1,
            "utf8" | "utf8mb3" => Charset::Mb3,
            "ucs2" => Charset::Ucs2,
            "utf16" => Charset::Utf16,
            "utf16le" => Charset::Utf16le,
            "utf32" => Charset::Utf32,
            _ => Charset::Full,
        }
    }
    /// The constant that bytes are after _latin1 and the like.
    pub(crate) fn decode(cs: &str, b: Vec<u8>) -> Result<crate::ast::Lit, String> {
        use crate::ast::Lit;
        let hex = |b: &[u8]| b.iter().map(|x| format!("{:02X}", x)).collect::<String>();
        Ok(Lit::Str(match cs {
            "latin1" => b.iter().map(|b| latin1_char(*b)).collect(),
            "ascii" if !b.is_ascii() => return Err("a text of _ascii with other characters is not supported yet".into()),
            "ascii" | "utf8mb3" | "utf8mb4" => String::from_utf8(b).map_err(|e| {
                let bad = &e.as_bytes()[e.utf8_error().valid_up_to()..];
                format!("Invalid {} character string: '{}'", cs, hex(&bad[..bad.len().min(6)]))
            })?,
            "binary" => match String::from_utf8(b) {
                Ok(t) => t,
                Err(e) => return Ok(Lit::Num(format!("0x{}", hex(e.as_bytes())))),
            },
            _ => return Err(format!("a text of the character set {} is not supported yet", cs)),
        }))
    }
    pub fn holds(self, c: char) -> bool {
        let u = c as u32;
        match self {
            Charset::Full | Charset::Utf16 | Charset::Utf16le | Charset::Utf32 => true,
            Charset::Mb3 | Charset::Ucs2 => u <= 0xFFFF,
            Charset::Ascii => u < 0x80,
            Charset::Latin1 => u < 0x80 || (0xA0..=0xFF).contains(&u) || CP1252.contains(&c) || matches!(u, 0x81 | 0x8D | 0x8F | 0x90 | 0x9D),
        }
    }
    /// The first character (its byte position) the set cannot hold.
    pub fn first_bad(self, t: &str) -> Option<usize> {
        if self.holds('\u{10FFFF}') || t.is_ascii() {
            return None;
        }
        t.char_indices().find(|(_, c)| !self.holds(*c)).map(|(i, _)| i)
    }
    /// The bytes of `t` in this set (latin1: one a character; utf16 and
    /// ucs2 big-endian, as MySQL), for a conversion to binary; None: as
    /// they are (UTF-8).
    pub fn encode(self, t: &str) -> Option<Vec<u8>> {
        match self {
            Charset::Latin1 => Some(
                t.chars()
                    .map(|c| match CP1252.iter().position(|x| *x == c) {
                        Some(i) => 0x80 + CP1252_AT[i],
                        None => c as u32 as u8,
                    })
                    .collect(),
            ),
            Charset::Ucs2 | Charset::Utf16 => Some(t.encode_utf16().flat_map(u16::to_be_bytes).collect()),
            Charset::Utf16le => Some(t.encode_utf16().flat_map(u16::to_le_bytes).collect()),
            Charset::Utf32 => Some(t.chars().flat_map(|c| (c as u32).to_be_bytes()).collect()),
            _ => None,
        }
    }
}

/// Windows-1252's characters at 0x80..0x9F (but its holes), and where.
const CP1252: [char; 27] = ['€', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', 'Ž', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', 'ž', 'Ÿ'];
const CP1252_AT: [u8; 27] = [0x00, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0E, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x1B, 0x1C, 0x1E, 0x1F];

/// MySQL's way to show bytes it could not take: up to 6, printable ones as
/// they are, others as \xHH, then "..." if there were more.
pub fn printable(b: &[u8]) -> String {
    let mut o = String::new();
    for &x in b.iter().take(6) {
        if (0x20..0x7F).contains(&x) {
            o.push(x as char);
        } else {
            o.push_str(&format!("\\x{:02X}", x));
        }
    }
    if b.len() > 6 {
        o.push_str("...");
    }
    o
}

impl TextMode {
    /// (One that nadb does not order texts by is refused before: charset_pair.)
    pub fn from_collation(c: &str) -> TextMode {
        let c = c.to_ascii_lowercase();
        // MySQL's 0900 collations do not ignore trailing spaces; the older ones do.
        let new = c.contains("0900");
        match Coll::of(&c) {
            Some(c) => TextMode::Folded(c),
            None if c.contains("_ci") => TextMode::Folded(if new { Coll::Ai } else { Coll::Unicode }),
            None => TextMode::Exact { pad: !new && c != "binary" },
        }
    }
    /// The collation (that of utf8mb4 for all character sets).
    pub fn collation(self) -> &'static str {
        match self {
            TextMode::Exact { pad: true } => "utf8mb4_bin",
            TextMode::Exact { pad: false } => "utf8mb4_0900_bin",
            TextMode::Folded(c) => c.name(),
        }
    }
    /// Are texts of other lengths compared as if spaces followed?
    pub fn pads(self) -> bool {
        match self {
            TextMode::Exact { pad } => pad,
            TextMode::Folded(c) => c.pad(),
        }
    }
    /// One of MySQL's `_bin` collations?
    pub fn is_bin(self) -> bool {
        matches!(self, TextMode::Exact { .. } | TextMode::Folded(Coll::Latin1Bin))
    }
    /// Is `a` another text than `A`?
    pub fn cased(self) -> bool {
        matches!(self, TextMode::Exact { .. } | TextMode::Folded(Coll::AsCs | Coll::Latin1Bin))
    }
    /// What stands for a text in a key: bytes in the order of the texts, the
    /// same for equal ones.
    pub fn form(self, t: &str) -> String {
        match self {
            TextMode::Exact { pad: true } => collate::padded(t),
            TextMode::Exact { pad: false } => t.to_string(),
            TextMode::Folded(c) => c.form(t),
        }
    }
    /// What the form of every text begins with that begins like `t`.
    pub fn form_start(self, t: &str) -> String {
        match self {
            TextMode::Exact { pad: true } => collate::padded_start(t),
            TextMode::Exact { pad: false } => t.to_string(),
            TextMode::Folded(c) => c.form_start(t),
        }
    }
    pub fn compare(self, a: &str, b: &str) -> std::cmp::Ordering {
        match self {
            TextMode::Exact { pad: true } => collate::compare_padded(a, b),
            TextMode::Exact { pad: false } => a.cmp(b),
            TextMode::Folded(c) => c.compare(a, b),
        }
    }
    /// Every one there is.
    pub const ALL: [TextMode; 10] = [
        TextMode::Folded(Coll::Ai), TextMode::Folded(Coll::AsCi), TextMode::Folded(Coll::AsCs), TextMode::Folded(Coll::Unicode), TextMode::Folded(Coll::Unicode520),
        TextMode::Folded(Coll::General), TextMode::Folded(Coll::Latin1), TextMode::Folded(Coll::Latin1Bin), TextMode::Exact { pad: true }, TextMode::Exact { pad: false },
    ];
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Int { bits: u8, unsigned: bool },
    Dec { precision: u8, scale: u8, unsigned: bool },
    Float { single: bool, unsigned: bool },
    /// max_chars None = unbounded text types (bounded by bytes).
    /// `cs`: the characters its character set holds (P236).
    /// `fixed`: CHAR(n), which keeps no spaces at the end of a value.
    Text { max_chars: Option<u32>, max_bytes: Option<u64>, mode: TextMode, members: Option<Members>, cs: Charset, fixed: bool },
    /// `fixed`: BINARY(n), whose values are padded with zero bytes to n
    /// (P191), not VARBINARY or a BLOB.
    Bytes { max: Option<u64>, fixed: bool },
    Json,
    Date,
    Time { fsp: u8 },
    DateTime { fsp: u8 },
    Year,
    Bit { bits: u8 },
}

/// What an ENUM or a SET may hold.
#[derive(Clone, Debug, PartialEq)]
pub struct Members {
    pub set: bool,
    pub names: Vec<String>,
}

impl std::ops::Deref for Members {
    type Target = Vec<String>;
    fn deref(&self) -> &Vec<String> {
        &self.names
    }
}

impl Members {
    fn at(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|y| y.eq_ignore_ascii_case(name))
    }

    /// Is `t` one of them, or a number of one (LOAD DATA writes those)?
    pub(crate) fn read(&self, t: &str) -> Option<String> {
        if self.set && t.is_empty() || self.at(t.trim_end_matches(' ')).is_some() {
            return self.find(t.trim_end_matches(' '));
        }
        let t = t.trim_end_matches(' ');
        self.find(t).filter(|x| !x.is_empty()).or_else(|| match t.trim_start().parse::<i128>().ok()? {
            0 => Some(String::new()),
            n => self.named(n),
        })
    }

    /// The value `t` names, as it is stored: members compare without case,
    /// those of a SET come in the order declared.
    fn find(&self, t: &str) -> Option<String> {
        if t.is_empty() {
            return Some(String::new());
        }
        if !self.set {
            return self.at(t).map(|i| self.names[i].clone());
        }
        let mut on = t.split(',').map(|x| self.at(x)).collect::<Option<Vec<usize>>>()?;
        on.sort_unstable();
        on.dedup();
        Some(on.into_iter().map(|i| self.names[i].as_str()).collect::<Vec<_>>().join(","))
    }

    /// What of a value a SET can hold: the members among those named, the
    /// bits of a number that stand for one.
    pub(crate) fn part(&self, v: &Value) -> String {
        if !self.set {
            return String::new();
        }
        if let (Some(n), false) = (v.as_i128(), matches!(v, Value::Text(_) | Value::Bytes(_))) {
            let all = if self.len() >= 64 { u64::MAX } else { (1 << self.len()) - 1 };
            return self.named((n as u64 & all) as i128).unwrap_or_default();
        }
        let t = v.to_text().unwrap_or_default();
        self.find(&t.split(',').filter(|x| self.at(x).is_some()).collect::<Vec<_>>().join(",")).unwrap_or_default()
    }

    /// The value with this number: its place from 1 (ENUM), a bit for each
    /// member (SET).
    fn named(&self, n: i128) -> Option<String> {
        if !self.set {
            return self.names.get(usize::try_from(n).ok()?.checked_sub(1)?).cloned();
        }
        let n = u64::try_from(n).ok().filter(|n| self.len() >= 64 || n >> self.len() == 0)?;
        Some((0..self.len()).filter(|i| n >> i & 1 == 1).map(|i| self.names[i].as_str()).collect::<Vec<_>>().join(","))
    }

    /// The number of a value held (`named` the other way round).
    pub fn number(&self, t: &str) -> u64 {
        match t {
            "" => 0,
            _ if !self.set => self.at(t).map_or(0, |i| i as u64 + 1),
            _ => t.split(',').filter_map(|x| self.at(x)).fold(0, |n, i| n | 1u64.checked_shl(i as u32).unwrap_or(0)),
        }
    }
}

impl Kind {
    pub fn from_type(t: &Type, mode: TextMode) -> Kind {
        let a = |i: usize| t.args.get(i).copied();
        match t.base {
            Base::TinyInt => Kind::Int { bits: 8, unsigned: t.unsigned },
            Base::SmallInt => Kind::Int { bits: 16, unsigned: t.unsigned },
            Base::MediumInt => Kind::Int { bits: 24, unsigned: t.unsigned },
            Base::Int => Kind::Int { bits: 32, unsigned: t.unsigned },
            Base::BigInt => Kind::Int { bits: 64, unsigned: t.unsigned },
            Base::Decimal => Kind::Dec { precision: a(0).filter(|p| *p > 0).unwrap_or(10).min(65) as u8, scale: a(1).unwrap_or(0).min(30) as u8, unsigned: t.unsigned },
            Base::Float => Kind::Float { single: a(0).is_none_or(|p| p <= 24), unsigned: t.unsigned },
            Base::Double => Kind::Float { single: false, unsigned: t.unsigned },
            Base::Bit => Kind::Bit { bits: a(0).unwrap_or(1).min(64) as u8 },
            Base::Char | Base::Varchar => Kind::Text { max_chars: Some(a(0).unwrap_or(1)), max_bytes: None, mode, members: None, cs: crate::value::Charset::Full, fixed: t.base == Base::Char },
            Base::TinyText => Kind::Text { max_chars: None, max_bytes: Some(255), mode, members: None, cs: crate::value::Charset::Full, fixed: false },
            Base::Text => Kind::Text { max_chars: None, max_bytes: Some(65_535), mode, members: None, cs: crate::value::Charset::Full, fixed: false },
            Base::MediumText => Kind::Text { max_chars: None, max_bytes: Some(16_777_215), mode, members: None, cs: crate::value::Charset::Full, fixed: false },
            Base::LongText => Kind::Text { max_chars: None, max_bytes: None, mode, members: None, cs: crate::value::Charset::Full, fixed: false },
            Base::Enum | Base::Set => Kind::Text { max_chars: None, max_bytes: None, mode, members: Some(Members { set: t.base == Base::Set, names: t.members.clone() }), cs: crate::value::Charset::Full, fixed: false },
            // (BINARY is BINARY(1).)
            Base::Binary => Kind::Bytes { max: Some(a(0).unwrap_or(1) as u64), fixed: true },
            Base::Varbinary => Kind::Bytes { max: a(0).map(|n| n as u64), fixed: false },
            Base::TinyBlob => Kind::Bytes { max: Some(255), fixed: false },
            Base::Blob => Kind::Bytes { max: Some(65_535), fixed: false },
            Base::MediumBlob => Kind::Bytes { max: Some(16_777_215), fixed: false },
            Base::LongBlob => Kind::Bytes { max: None, fixed: false },
            Base::Json => Kind::Json,
            Base::Date => Kind::Date,
            Base::Time => Kind::Time { fsp: a(0).unwrap_or(0).min(6) as u8 },
            Base::Datetime | Base::Timestamp => Kind::DateTime { fsp: a(0).unwrap_or(0).min(6) as u8 },
            Base::Year => Kind::Year,
        }
    }

    /// nadb's own name for the kind, for reports.
    pub fn describe(&self) -> String {
        match self {
            Kind::Int { bits, unsigned } => format!("{}int{}", if *unsigned { "u" } else { "" }, bits),
            Kind::Dec { precision, scale, .. } => format!("decimal({},{})", precision, scale),
            Kind::Float { single, .. } => if *single { "float32".into() } else { "float64".into() },
            Kind::Text { members: Some(m), .. } => format!("choice of {}", m.len()),
            Kind::Text { mode, .. } => format!("text/{}", mode.collation()),
            Kind::Bytes { .. } => "bytes".into(),
            Kind::Json => "json".into(),
            Kind::Date => "date".into(),
            Kind::Time { fsp: 0 } => "time".into(),
            Kind::Time { fsp } => format!("time/{}", fsp),
            Kind::DateTime { fsp } => format!("datetime/{}", fsp),
            Kind::Year => "year".into(),
            Kind::Bit { bits } => format!("bits{}", bits),
        }
    }
}

/// A text that is a floating-point number and nothing else; infinite when it
/// is beyond the largest. (Rust's parser also takes "inf" and "nan".)
pub fn float_text(t: &str) -> Option<f64> {
    let t = t.trim();
    t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E')).then(|| t.parse().ok())?
}

pub fn parse_number(s: &str) -> Option<Value> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return u64::from_str_radix(h, 16).ok().map(Value::UInt);
    }
    if t.contains(['e', 'E']) {
        return t.parse::<f64>().ok().map(Value::Float);
    }
    if let Some((i, f)) = t.split_once('.') {
        let neg = i.starts_with('-');
        let digits = format!("{}{}", i.strip_prefix(['-', '+']).unwrap_or(i), f);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let Some(mut v) = digits.parse::<i128>().ok().and_then(small).filter(|_| f.len() <= 36) else { return Some(big_number(t)) };
        if neg {
            v = -v;
        }
        return Some(Value::Dec(v, f.len() as u8));
    }
    if let Ok(v) = t.parse::<i64>() {
        return Some(Value::Int(v));
    }
    if let Ok(v) = t.parse::<u64>() {
        return Some(Value::UInt(v));
    }
    // Larger whole numbers are decimals.
    let digits = t.strip_prefix(['-', '+']).unwrap_or(t);
    if digits.len() >= 19 && digits.bytes().all(|b| b.is_ascii_digit()) {
        return Some(t.parse().ok().and_then(small).map_or_else(|| big_number(t), |v| Value::Dec(v, 0)));
    }
    None
}

/// (What keys keep for `Big`, and has no negative or no next one.)
pub(crate) fn small(v: i128) -> Option<i128> {
    (v != i128::MAX && v != i128::MIN).then_some(v)
}

/// A decimal of any length; past what MySQL reckons with, the largest a
/// column may have.
fn big_number(t: &str) -> Value {
    Num::parse(t).map_or_else(|| largest(DIGITS, 0, t.starts_with('-')), Num::value)
}

/// The largest decimal a type has, or the lowest.
pub(crate) fn largest(precision: u8, scale: u8, low: bool) -> Value {
    let v = match pow10_checked(precision.into()) {
        Some(p) => Value::Dec(p - 1, scale),
        None => {
            let t = "9".repeat(precision.into());
            let (i, f) = t.split_at(t.len() - scale as usize);
            Num::parse(&format!("0{}.{}", i, f)).map_or(Value::Null, Num::value)
        }
    };
    if low { v.minus() } else { v }
}

/// An exact number with `to` digits after the point, rounded half away from
/// zero. None: no exact number, or too large.
pub(crate) fn with_places(v: &Value, to: u8) -> Option<Value> {
    let (x, s) = match v {
        Value::Int(i) => (i128::from(*i), 0),
        Value::UInt(u) => (i128::from(*u), 0),
        Value::Dec(x, s) => (*x, *s),
        Value::Big(n) => return n.round(to.into(), false).map(Num::value),
        _ => return None,
    };
    if s >= to {
        return Some(Value::Dec(rescale(x, s, to), to));
    }
    match pow10_checked(u32::from(to - s)).and_then(|m| x.checked_mul(m)).and_then(small) {
        Some(x) => Some(Value::Dec(x, to)),
        None => Num::scaled(x, s)?.round(to.into(), false).map(Num::value),
    }
}

fn pow10_checked(n: u32) -> Option<i128> {
    10i128.checked_pow(n)
}

fn pow10(n: u32) -> i128 {
    10i128.pow(n)
}

/// Rescale a decimal, rounding half away from zero (MySQL's rule).
pub(crate) fn rescale(v: i128, from: u8, to: u8) -> i128 {
    match from.cmp(&to) {
        Ordering::Equal => v,
        // (Saturating: what no column holds is refused by its range check.)
        Ordering::Less => pow10_checked((to - from) as u32).map_or(i128::MAX, |m| v.saturating_mul(m)),
        Ordering::Greater if from - to > 38 => 0,
        Ordering::Greater => {
            let d = pow10((from - to) as u32);
            let q = v / d;
            let r = (v % d).abs();
            if r >= d - r {
                q + v.signum()
            } else {
                q
            }
        }
    }
}

/// A DOUBLE as MySQL writes it into a text: with an exponent when it is large
/// or its digits begin far behind the point (measured on 8.0.45; the text of
/// a negative one may be shorter. MySQL also cuts its 17th digit: not here).
pub fn double_text(v: f64) -> String {
    let short = format!("{:e}", v.abs());
    let Some((digits, exp)) = short.split_once('e').and_then(|(m, e)| Some((m.len() - usize::from(m.contains('.')), e.parse::<i32>().ok()? + 1))) else { return format!("{}", v) };
    let plain = match exp {
        -14..=0 => digits + 2 + exp.unsigned_abs() as usize <= if v < 0.0 { 21 } else { 24 },
        16 => digits == 17,
        e => (1..=15).contains(&e),
    };
    // (Of two texts as near, ....2 and ....3 for ....25, MySQL takes the even.)
    if plain && exp == 16 { format!("{:.1}", v) } else if plain { format!("{}", v) } else { format!("{:e}", v) }
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// An exact number with its sign changed.
    pub(crate) fn minus(self) -> Value {
        match self {
            Value::Dec(v, s) => Value::Dec(-v, s),
            Value::Big(n) => Value::Big(Box::new(n.minus())),
            v => v,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(v) => Some(*v as f64),
            Value::UInt(v) => Some(*v as f64),
            // Through the decimal text: correctly rounded. Dividing the
            // integer (itself rounded past 2^53) rounded twice, and a DOUBLE
            // dumped with 17 digits could be stored 1 ulp off.
            Value::Dec(v, s) => {
                if *s == 0 && v.unsigned_abs() < (1u128 << 53) {
                    Some(*v as f64)
                } else {
                    self.to_text().and_then(|t| t.parse::<f64>().ok())
                }
            }
            Value::Big(n) => Some(n.to_f64()),
            Value::Float(v) => Some(*v),
            Value::Text(t) => Some(float_text(t).or_else(|| parse_number(t)?.as_f64()).unwrap_or(0.0).clamp(f64::MIN, f64::MAX)),
            Value::Json(t) => crate::jsonfn::as_number(t).as_f64(),
            _ => None,
        }
    }

    /// A number, rounded to a whole one; None for anything else.
    fn as_number(&self) -> Option<i128> {
        match self {
            Value::Int(i) => Some(i128::from(*i)),
            Value::UInt(i) => Some(i128::from(*i)),
            Value::Dec(m, s) => Some(rescale(*m, *s, 0)),
            Value::Big(n) => Some(n.to_i128()),
            Value::Float(f) => Some(f.round() as i128),
            _ => None,
        }
    }

    pub fn as_i128(&self) -> Option<i128> {
        match self {
            Value::Int(v) => Some(*v as i128),
            Value::UInt(v) => Some(*v as i128),
            Value::Dec(v, s) => Some(rescale(*v, *s, 0)),
            // (What an i128 does not hold is its end.)
            Value::Big(n) => Some(n.to_i128()),
            // (Half to even, as MySQL rounds a DOUBLE: 2.5e0 is 2.)
            Value::Float(v) => Some(v.round_ties_even() as i128),
            Value::Text(t) => parse_number(t).and_then(|v| v.as_i128()),
            Value::Json(t) => crate::jsonfn::strict_number(t).and_then(|v| v.as_i128()),
            _ => None,
        }
    }

    pub fn to_text(&self) -> Option<String> {
        Some(match self {
            Value::Null => return None,
            Value::Int(v) => number(i128::from(*v), 0),
            Value::UInt(v) => number(i128::from(*v), 0),
            Value::Dec(v, s) => number(*v, *s),
            Value::Big(n) => n.text(),
            Value::Float(v) => {
                if v.fract() == 0.0 && v.abs() < 1e15 {
                    format!("{}", *v as i64)
                } else {
                    double_text(*v)
                }
            }
            Value::Text(t) | Value::Json(t) => t.clone(),
            Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        })
    }

    /// `coerce` for a value being written: a text into a BIT is its bytes, as
    /// in MySQL ('1' is 49; mysqldump writes them so without --hex-blob).
    pub fn into_column(self, kind: &Kind) -> Result<Value, String> {
        match (self, kind) {
            (Value::Text(t), Kind::Bit { .. }) if t.len() <= 8 => Value::Bytes(t.into_bytes()).coerce(kind),
            // (MySQL: a negative DECIMAL, -0.4 too, is out of range of a BIT,
            // 1264 not 1406, a DECIMAL rounds (6.90 is 7); a DOUBLE is cut
            // to its integer, given or generated: 6.9e0 is 6, 7.9e0 7, P389.)
            (Value::Dec(n, s), Kind::Bit { .. }) if n < 0 => Err(format!("{} is out of range for a BIT column", Value::Dec(n, s).to_text().unwrap_or_default())),
            // (Its 64 bits, whatever they stand for: -1 is all of them.)
            (Value::Int(n), Kind::Bit { bits: 64 }) => Ok(Value::UInt(n as u64)),
            (Value::Float(f), Kind::Bit { .. }) if f.is_finite() && f.abs() < 9.2e18 => Value::Int(f.trunc() as i64).coerce(kind),
            (v, _) => v.coerce(kind),
        }
    }

    /// `coerce` for a value looked up in a key of `kind`: a text stays as it
    /// is, so that 'a ' does not find the 'a' of a CHAR where the two differ.
    pub fn sought(self, kind: &Kind) -> Result<Value, String> {
        match (&self, kind) {
            (Value::Text(_), Kind::Text { members: None, .. }) => Ok(self),
            _ => self.coerce(kind),
        }
    }

    /// Convert into a column of `kind` (strict: out-of-range and too-long are errors).
    pub fn coerce(self, kind: &Kind) -> Result<Value, String> {
        if self.is_null() {
            return Ok(Value::Null);
        }
        if let Value::Json(t) = self {
            let number = |to: &str| crate::jsonfn::strict_number(&t).ok_or_else(|| format!("Invalid JSON value for CAST to {}", to));
            return match kind {
                Kind::Json => Ok(Value::Text(t)),
                Kind::Int { .. } | Kind::Bit { .. } | Kind::Year => number("INTEGER")?.coerce(kind),
                Kind::Dec { .. } => number("DECIMAL")?.coerce(kind),
                Kind::Float { .. } => number("DOUBLE")?.coerce(kind),
                Kind::Date | Kind::DateTime { .. } | Kind::Time { .. } => Value::Text(crate::jsonfn::unquoted(&t)).coerce(kind),
                Kind::Text { .. } | Kind::Bytes { .. } => Value::Text(t).coerce(kind),
            };
        }
        match kind {
            Kind::Int { .. } | Kind::Bit { .. } => {
                let (bits, unsigned) = match kind {
                    Kind::Int { bits, unsigned } => (*bits, *unsigned),
                    Kind::Bit { bits } => (*bits, true),
                    _ => unreachable!(),
                };
                let v = match &self {
                    Value::Bytes(b) if matches!(kind, Kind::Bit { .. }) => b.iter().fold(0i128, |a, x| (a << 8) | *x as i128),
                    _ => self.as_i128().ok_or_else(|| no_number(&self.to_text().unwrap_or_default(), "integer"))?,
                };
                let (lo, hi): (i128, i128) = if unsigned { (0, (1i128 << bits) - 1) } else { (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1) };
                if v < lo || v > hi {
                    return Err(format!("{} is out of range for {}", v, kind.describe()));
                }
                Ok(if unsigned { Value::UInt(v as u64) } else { Value::Int(v as i64) })
            }
            Kind::Dec { precision, scale, unsigned } => {
                let past = |v: Value| format!("{} is out of range for {}", v.to_text().unwrap_or_default(), kind.describe());
                let (v, s) = match self {
                    Value::Big(n) if *unsigned && n.negative() => return Err(format!("{} unsigned", past(Value::Big(n)))),
                    v @ Value::Big(_) => return with_places(&v, *scale).filter(|r| !Num::of(r).is_some_and(|n| n.past(*precision, *scale))).ok_or_else(|| past(v)),
                    Value::Dec(v, s) => (v, s),
                    Value::Int(v) => (v as i128, 0),
                    Value::UInt(v) => (v as i128, 0),
                    Value::Float(f) => {
                        // By the digits it shows, as MySQL: 0.285e0 is 0.29
                        // (it is a little less than that).
                        if let Some(d @ (Value::Dec(..) | Value::Big(_) | Value::Int(_) | Value::UInt(_))) = parse_number(&f.to_string()) {
                            return d.coerce(kind);
                        }
                        let s = *scale;
                        ((f * 10f64.powi(s as i32)).round() as i128, s)
                    }
                    Value::Text(t) => match parse_number(&t) {
                        Some(n) => return n.coerce(kind),
                        None => return Err(no_number(&t, "decimal")),
                    },
                    Value::Bytes(_) | Value::Json(_) | Value::Null => return Err("not a number".into()),
                };
                if *unsigned && v < 0 {
                    return Err(format!("{} unsigned", past(Value::Dec(v, s))));
                }
                if *precision > 38 {
                    return with_places(&Value::Dec(v, s), *scale).filter(|r| !Num::of(r).is_some_and(|n| n.past(*precision, *scale))).ok_or_else(|| past(Value::Dec(v, s)));
                }
                let r = rescale(v, s, *scale);
                if r.unsigned_abs() >= pow10(*precision as u32) as u128 {
                    return Err(past(Value::Dec(r, *scale)));
                }
                Ok(Value::Dec(r, *scale))
            }
            Kind::Float { single, unsigned } => {
                // (Never stored: an infinity or NaN, which no client could
                // read back, and 0 for a text that is no number.)
                let f = match &self {
                    Value::Text(t) => float_text(t).ok_or_else(|| format!("{:?} is not a floating-point number", t))?,
                    v => v.as_f64().ok_or("not a number")?,
                };
                let most = if *single { f64::from(f32::MAX) } else { f64::MAX };
                if !(f.abs() <= most) || *unsigned && f < 0.0 {
                    return Err(format!("{:e} is out of range for {}{}", f, kind.describe(), if *unsigned { " unsigned" } else { "" }));
                }
                Ok(Value::Float(if *single { f as f32 as f64 } else { f }))
            }
            Kind::Text { max_chars, max_bytes, members, cs, fixed, .. } => {
                let self_number = if members.is_some() { self.as_number() } else { None };
                let t = match self {
                    Value::Bytes(b) => String::from_utf8(b).map_err(|_| "binary data is not valid UTF-8 text".to_string())?,
                    other => other.to_text().unwrap_or_default(),
                };
                if let Some(m) = members {
                    let by_number = |n: i128| m.named(n).ok_or_else(|| format!("{} is not one of the allowed values", n));
                    return match self_number {
                        Some(n) => by_number(n),
                        None => m.read(&t).ok_or_else(|| format!("{:?} is not one of the allowed values", t)),
                    }
                    .map(Value::Text);
                }
                // A character the column's set has not: MySQL's 1366 (strict).
                if let Some(i) = cs.first_bad(&t) {
                    return Err(format!("Incorrect string value: '{}'", printable(&t.as_bytes()[i..])));
                }
                // CHAR(n) keeps no spaces at the end; those too many for any
                // other text column are cut off (MySQL: a note, no error).
                let mut t = t;
                if *fixed {
                    t.truncate(t.trim_end_matches(' ').len());
                }
                if let Some(end) = spaces_from(&t, kind) {
                    t.truncate(end);
                }
                if let Some(mc) = max_chars {
                    if t.chars().count() > *mc as usize {
                        return Err(format!("text of {} characters is longer than {}", t.chars().count(), mc));
                    }
                }
                if let Some(mb) = max_bytes {
                    if t.len() as u64 > *mb {
                        return Err(format!("text of {} bytes is longer than {}", t.len(), mb));
                    }
                }
                Ok(Value::Text(t))
            }
            Kind::Bytes { max, fixed } => {
                let mut b = match self {
                    Value::Bytes(b) => b,
                    other => other.to_text().unwrap_or_default().into_bytes(),
                };
                if max.is_some_and(|m| b.len() as u64 > m) {
                    return Err(format!("{} bytes is longer than {}", b.len(), max.unwrap()));
                }
                // BINARY(n) holds n bytes: shorter values get zero bytes, as
                // MySQL (P191: 'a' in a BINARY(3) was one byte).
                if let (true, Some(m)) = (*fixed, max) {
                    b.resize(*m as usize, 0);
                }
                Ok(Value::Bytes(b))
            }
            Kind::Json => match self {
                Value::Text(t) => crate::json::normalize(&t).map(Value::Text),
                // Never guessed at: turning bytes into text would lose what is
                // not UTF-8 (review of 1f48d7e).
                Value::Bytes(_) => Err("Cannot create a JSON value from a string with CHARACTER SET 'binary'.".into()),
                _ => Err("Invalid JSON text: \"not a JSON text, may need CAST\" at position 0".into()),
            },
            Kind::Date | Kind::DateTime { .. } if matches!(self, Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Float(_) | Value::Big(_)) => crate::dates::store_number(&self, if let Kind::DateTime { fsp } = kind { Some(*fsp) } else { None }).map(Value::Text),
            Kind::Date => crate::dates::store_date(&self.to_text().unwrap_or_default(), None).map(Value::Text),
            Kind::DateTime { fsp } => crate::dates::store_date(&self.to_text().unwrap_or_default(), Some(*fsp)).map(Value::Text),
            Kind::Time { fsp } => crate::dates::store_time(&self, *fsp).map(Value::Text),
            Kind::Year => {
                let t = if let Value::Text(t) = &self { Some(t.as_str()) } else { None };
                if t.is_some_and(crate::adjust::a_moment) {
                    return Err("a date or time as a YEAR is not supported yet".into());
                }
                let n = match t {
                    Some(t) => parse_number(t).and_then(|n| n.as_i128()).ok_or_else(|| no_number(t, "integer"))?,
                    // (A negative DECIMAL or DOUBLE is out of range, -0.4 too;
                    // the text '-0.4' is 0.)
                    None if matches!(self, Value::Dec(n, _) if n < 0) || matches!(self, Value::Float(f) if f < 0.0) => -1,
                    // (A DOUBLE is cut, as for a BIT: 6.9e0 is 2006, but
                    // 2155.9e0 is out of range; P389.)
                    None if matches!(self, Value::Float(f) if f > 2155.0) => -1,
                    None if matches!(self, Value::Float(f) if f.is_finite() && f.abs() < 1e18) => self.as_f64().unwrap_or(0.0).trunc() as i128,
                    None => self.as_i128().ok_or("bytes as a YEAR are not supported yet")?,
                };
                year_of(n, t).map(Value::UInt).ok_or_else(|| format!("{} is out of range for year", n))
            }
        }
    }
}

/// Where a text too long for a column of `kind` is cut, if only spaces go.
pub(crate) fn spaces_from(t: &str, kind: &Kind) -> Option<usize> {
    let Kind::Text { max_chars, max_bytes, members: None, .. } = kind else { return None };
    if !t.ends_with(' ') || t.len() as u64 <= max_chars.map_or(u64::MAX, u64::from).min(max_bytes.unwrap_or(u64::MAX)) {
        return None;
    }
    let mut end = max_chars.and_then(|n| t.char_indices().nth(n as usize)).map_or(t.len(), |x| x.0);
    if let Some(n) = max_bytes.filter(|n| end as u64 > *n) {
        end = n as usize;
        while !t.is_char_boundary(end) {
            end -= 1;
        }
    }
    (end < t.len() && t[end..].bytes().all(|b| b == b' ')).then_some(end)
}

/// The year a number stands for in a YEAR column: 1 to 69 are 2001 to 2069,
/// 70 to 99 are 1970 to 1999; 0 written as a text is 2000, but '0000' is 0.
pub(crate) fn year_of(n: i128, text: Option<&str>) -> Option<u64> {
    let y = match n {
        0 if text.is_some_and(|t| t.trim().len() != 4) => 2000,
        1..=69 => n + 2000,
        70..=99 => n + 1900,
        _ => n,
    };
    (y == 0 || (1901..=2155).contains(&y)).then_some(y as u64)
}

pub(crate) fn push_escaped(out: &mut Vec<u8>, b: &[u8]) {
    for &x in b {
        out.push(x);
        if x == 0 {
            out.push(0xff);
        }
    }
    out.push(0);
    out.push(1);
}

/// Memcomparable key bytes for a (coerced) value: byte order = order under the column's rules.
/// NULL sorts first. `prefix` = index prefix length in characters/bytes.
pub fn key_encode(out: &mut Vec<u8>, v: &Value, kind: &Kind, prefix: Option<u32>, desc: bool) {
    let start = out.len();
    match v {
        Value::Null => out.push(0),
        _ => {
            out.push(1);
            match v {
                Value::Int(i) => out.extend_from_slice(&((*i as u64) ^ (1 << 63)).to_be_bytes()),
                Value::UInt(u) => out.extend_from_slice(&u.to_be_bytes()),
                // (The first and the last of these say that a larger number
                // follows: indexes from before there were any stay as they are.)
                Value::Dec(d, _) if *d != i128::MAX && *d != i128::MIN => out.extend_from_slice(&((*d as u128) ^ (1 << 127)).to_be_bytes()),
                Value::Dec(..) | Value::Big(_) => {
                    let n = Num::of(v).expect("a decimal");
                    out.extend_from_slice(&[if n.negative() { 0 } else { 0xff }; 16]);
                    out.extend_from_slice(&n.key());
                }
                Value::Float(f) => {
                    let f = if *f == 0.0 { 0.0 } else { *f }; // -0 == 0
                    let b = f.to_bits();
                    let k = if b >> 63 == 1 { !b } else { b ^ (1 << 63) };
                    out.extend_from_slice(&k.to_be_bytes());
                }
                Value::Text(t) | Value::Json(t) => {
                    let mut t: &str = t;
                    let owned;
                    if let Some(p) = prefix {
                        owned = t.chars().take(p as usize).collect::<String>();
                        t = &owned;
                    }
                    match kind {
                        Kind::Text { mode, .. } => push_escaped(out, mode.form(t).as_bytes()),
                        _ => push_escaped(out, t.as_bytes()),
                    }
                }
                Value::Bytes(b) => {
                    let b = match prefix {
                        Some(p) => &b[..b.len().min(p as usize)],
                        None => &b[..],
                    };
                    push_escaped(out, b);
                }
                Value::Null => unreachable!(),
            }
        }
    }
    if desc {
        for x in &mut out[start..] {
            *x = !*x;
        }
    }
}

/// Inverse of key_encode for a full integer key part. A covering
/// index can supply these values without a second seek into the table.
pub(crate) fn key_integer(b: &[u8], desc: bool, unsigned: bool) -> Option<(Value, usize)> {
    let mask = if desc { 0xff } else { 0 };
    match *b.first()? ^ mask {
        0 => Some((Value::Null, 1)),
        1 => {
            let encoded = u64::from_be_bytes(b.get(1..9)?.try_into().ok()?);
            let x = if desc { !encoded } else { encoded };
            let value = if unsigned { Value::UInt(x) } else { Value::Int((x ^ (1 << 63)) as i64) };
            Some((value, 9))
        }
        _ => None,
    }
}

/// Length of one part encoded by `key_encode` at the start of `b`, or None
/// if `b` is cut short. Ints, years, bits and floats take 8 bytes, decimals
/// 16 (48 past an i128); text and bytes are escaped up to their (0, 1) terminator.
pub fn key_part_len(b: &[u8], kind: &Kind, desc: bool) -> Option<usize> {
    let at = |i: usize| b.get(i).map(|x| if desc { !*x } else { *x });
    match at(0)? {
        0 => Some(1),
        _ => match kind {
            Kind::Int { .. } | Kind::Bit { .. } | Kind::Year | Kind::Float { .. } => (b.len() >= 9).then_some(9),
            Kind::Dec { .. } => {
                let x = b.get(1..17)?;
                let n = if x[0] == x[1] && matches!(x[0], 0 | 0xff) && x.iter().all(|y| *y == x[0]) { 49 } else { 17 };
                (b.len() >= n).then_some(n)
            }
            _ => {
                let mut i = 1;
                loop {
                    match at(i)? {
                        0 => match at(i + 1)? {
                            1 => return Some(i + 2),
                            0xff => i += 2,
                            _ => return None,
                        },
                        _ => i += 1,
                    }
                }
            }
        },
    }
}

/// The error of a generated column's value: a text its set cannot hold
/// is MySQL's 1366, named by the column.
pub fn generated_error(column: &str, e: String) -> String {
    if e.starts_with("Incorrect string value: '") {
        column_error(column, e, 1)
    } else {
        format!("generated column {}: {}", column, e)
    }
}

const TRUNCATED: &str = "Data truncated";

/// A text that is no number: MySQL tells an integer with more after it
/// apart from no integer at all.
fn no_number(t: &str, what: &str) -> String {
    match crate::adjust::leading_number(t) {
        (Some(_), _) if what == "integer" => TRUNCATED.into(),
        _ => format!("Incorrect {} value: '{}'", what, crate::warn::shown(t)),
    }
}

/// A value a column refuses, in MySQL's words where MySQL has them: a
/// text or bytes too long is "Data too long for column 'c' at row n"
/// (1406; it was "column c: ... is longer than ...", 1105).
pub fn column_error(column: &str, e: String, row: usize) -> String {
    if e.contains(" is longer than ") || e.contains(" is out of range for bits") {
        format!("Data too long for column '{}' at row {}", column, row)
    } else if e.starts_with("Incorrect ") && e.contains(" value: '") || e == TRUNCATED {
        format!("{} for column '{}' at row {}", e, column, row)
    } else if e.ends_with(" is not one of the allowed values") || e.ends_with(" is not a floating-point number") {
        format!("{} for column '{}' at row {}", TRUNCATED, column, row)
    } else if e.contains(" is out of range for ") {
        format!("Out of range value for column '{}' at row {}", column, row)
    } else {
        format!("column {}: {}", column, e)
    }
}

/// The column type as MySQL writes it (for SHOW COLUMNS and drivers).
pub fn type_name(kind: &Kind) -> String {
    match kind {
        Kind::Int { bits, unsigned } => {
            let base = match bits {
                8 => "tinyint",
                16 => "smallint",
                24 => "mediumint",
                32 => "int",
                _ => "bigint",
            };
            if *unsigned { format!("{} unsigned", base) } else { base.to_string() }
        }
        Kind::Dec { precision, scale, unsigned } => format!("decimal({},{}){}", precision, scale, if *unsigned { " unsigned" } else { "" }),
        Kind::Float { single, unsigned } => format!("{}{}", if *single { "float" } else { "double" }, if *unsigned { " unsigned" } else { "" }),
        Kind::Text { members: Some(m), .. } => format!("{}({})", if m.set { "set" } else { "enum" }, m.iter().map(|x| format!("'{}'", x.replace('\'', "''"))).collect::<Vec<_>>().join(",")),
        Kind::Text { max_chars: Some(n), fixed, .. } => format!("{}char({})", if *fixed { "" } else { "var" }, n),
        Kind::Text { max_bytes, .. } => match max_bytes {
            Some(n) if *n <= 255 => "tinytext".into(),
            Some(n) if *n <= 65_535 => "text".into(),
            Some(n) if *n <= 16_777_215 => "mediumtext".into(),
            _ => "longtext".into(),
        },
        Kind::Bytes { max: Some(n), fixed: true } => format!("binary({})", n),
        Kind::Bytes { max, .. } => match max {
            Some(n) if *n <= 255 => format!("varbinary({})", n),
            Some(n) if *n <= 65_535 => "blob".into(),
            Some(n) if *n <= 16_777_215 => "mediumblob".into(),
            _ => "longblob".into(),
        },
        Kind::Json => "json".into(),
        Kind::Date => "date".into(),
        Kind::Time { fsp: 0 } => "time".into(),
        Kind::Time { fsp } => format!("time({})", fsp),
        Kind::DateTime { fsp: 0 } => "datetime".into(),
        Kind::DateTime { fsp } => format!("datetime({})", fsp),
        Kind::Year => "year".into(),
        Kind::Bit { bits } => format!("bit({})", bits),
    }
}

/// Row bytes: version, column count, then (column number, tag, payload) per non-null column.
pub fn row_encode(vals: &[Value]) -> Vec<u8> {
    // (Its room at once: it grew five times for a row of ten numbers.)
    let (mut n, mut room) = (0u16, 3);
    for v in vals {
        n = n.wrapping_add(u16::from(!v.is_null()));
        room += match v {
            Value::Null => 0,
            Value::Int(_) | Value::UInt(_) | Value::Float(_) => 11,
            Value::Dec(..) => 20,
            Value::Big(_) => 64,
            Value::Text(t) | Value::Json(t) => 7 + t.len(),
            Value::Bytes(b) => 7 + b.len(),
        };
    }
    let mut o = Vec::with_capacity(room);
    o.push(WHOLE);
    o.extend_from_slice(&n.to_le_bytes());
    for (i, v) in vals.iter().enumerate().filter(|(_, v)| !v.is_null()) {
        o.extend_from_slice(&(i as u16).to_le_bytes());
        match v {
            Value::Int(x) => {
                o.push(1);
                o.extend_from_slice(&x.to_le_bytes());
            }
            Value::UInt(x) => {
                o.push(2);
                o.extend_from_slice(&x.to_le_bytes());
            }
            Value::Dec(x, s) => {
                o.push(3);
                o.extend_from_slice(&x.to_le_bytes());
                o.push(*s);
            }
            Value::Big(n) => {
                o.push(7);
                n.write(&mut o);
            }
            Value::Float(x) => {
                o.push(4);
                o.extend_from_slice(&x.to_le_bytes());
            }
            Value::Text(t) | Value::Json(t) => {
                o.push(5);
                o.extend_from_slice(&(t.len() as u32).to_le_bytes());
                o.extend_from_slice(t.as_bytes());
            }
            Value::Bytes(b) => {
                o.push(6);
                o.extend_from_slice(&(b.len() as u32).to_le_bytes());
                o.extend_from_slice(b);
            }
            Value::Null => unreachable!(),
        }
    }
    o
}

/// `n` with a point before its last `s` digits, as text.
fn number(n: i128, s: u8) -> String {
    let mut out = Vec::new();
    push_number(&mut out, n, s);
    String::from_utf8(out).unwrap_or_default()
}

/// ... at the end of `out`. (Most of what an answer is made of: by `format!`
/// a DECIMAL took four strings.)
pub fn push_number(out: &mut Vec<u8>, n: i128, s: u8) {
    let (s, neg) = (usize::from(s), n < 0);
    // (39 digits, or as many as are behind the point and one; point, sign.)
    let mut buf = [b'0'; 260];
    let (mut at, mut left) = (buf.len(), n.unsigned_abs());
    let mut put = |d: u8| {
        if s > 0 && 260 - at == s {
            at -= 1;
            buf[at] = b'.';
        }
        at -= 1;
        buf[at] = b'0' + d;
    };
    let mut digits = 0;
    while left > u128::from(u64::MAX) {
        put((left % 10) as u8);
        left /= 10;
        digits += 1;
    }
    // (Much faster than in 128 bits.)
    let mut left = left as u64;
    while left > 0 || digits <= s {
        put((left % 10) as u8);
        left /= 10;
        digits += 1;
    }
    if neg {
        at -= 1;
        buf[at] = b'-';
    }
    out.extend_from_slice(&buf[at..]);
}

/// A stored value where it lies in its row.
#[derive(Clone, Copy, Debug)]
pub enum Raw<'a> {
    Int(i64),
    UInt(u64),
    Dec(i128, u8),
    Big([u8; 2], &'a [u8]),
    Float(f64),
    Text(&'a [u8]),
    Bytes(&'a [u8]),
    /// A long value left out of a short row (`shorten`): it is there, and is
    /// not NULL, but what it is only the whole row says.
    Cut,
}

/// What a short row says when it is asked for a value it does not hold. Never
/// NULL: that would be a wrong answer.
pub const CUT: &str = "a long value was read from the short form of its row";

impl Raw<'_> {
    pub fn value(self) -> Result<Value, String> {
        Ok(match self {
            Raw::Int(x) => Value::Int(x),
            Raw::UInt(x) => Value::UInt(x),
            Raw::Dec(x, s) => Value::Dec(x, s),
            Raw::Big(head, b) => Num::read(head, b).ok_or("corrupt row")?.value(),
            Raw::Float(x) => Value::Float(x),
            Raw::Text(s) => Value::Text(std::str::from_utf8(s).map_err(|_| "corrupt row".to_string())?.to_string()),
            Raw::Bytes(b) => Value::Bytes(b.to_vec()),
            Raw::Cut => return Err(CUT.into()),
        })
    }
}

/// The first byte of a row as `row_encode` writes it, and of a short one.
const WHOLE: u8 = 1;
const SHORT: u8 = 2;
/// The tag of a value that was cut: then its own tag and its length (u32).
/// No more: nothing may ever be decided on it, not even whether two rows
/// are the same.
const CUT_TAG: u8 = 8;
/// From this length on a value is left out of a short row.
pub const LONG: usize = 1 << 10;

/// A row without its long values, and `cut` is told their columns. None:
/// there are none (or it is no whole row), it stays as it is.
pub fn shorten(b: &[u8], cut: &mut dyn FnMut(usize)) -> Option<Vec<u8>> {
    if b.len() < LONG { None } else { shorten_by(b, &|_, len| len >= LONG, cut) }
}

/// ... without the values of which `long(column, length)`.
pub(crate) fn shorten_by(b: &[u8], long: &dyn Fn(usize, usize) -> bool, cut: &mut dyn FnMut(usize)) -> Option<Vec<u8>> {
    if b.first() != Some(&WHOLE) {
        return None;
    }
    let mut out: Option<Vec<u8>> = None;
    let mut from = 0; // up to here it is in `out`
    row_cells(b, &mut |i, v| {
        if let Raw::Text(s) | Raw::Bytes(s) = v {
            if long(i, s.len()) {
                // (Where it lies: behind its tag and its length.)
                let at = s.as_ptr() as usize - b.as_ptr() as usize;
                let o = out.get_or_insert_with(|| Vec::with_capacity(256));
                o.extend_from_slice(&b[from..at - 5]);
                o.push(CUT_TAG);
                o.extend_from_slice(&b[at - 5..at]);
                from = at + s.len();
                cut(i);
            }
        }
        Ok(true)
    })
    .ok()?;
    let mut o = out?;
    o.extend_from_slice(&b[from..]);
    o[0] = SHORT;
    Some(o)
}

/// Is it a short one? Those are read, never written as a table's row.
pub fn is_short(b: &[u8]) -> bool {
    b.first() == Some(&SHORT)
}

/// Show `f` each non-NULL column of an encoded row (columns ascending, as
/// `row_encode` writes them) until it returns false.
#[inline]
pub fn row_cells<'a>(b: &'a [u8], f: &mut impl FnMut(usize, Raw<'a>) -> Result<bool, String>) -> Result<(), String> {
    let bad = || "corrupt row".to_string();
    if !matches!(b.first(), Some(&(WHOLE | SHORT))) || b.len() < 3 {
        return Err(bad());
    }
    fn take<'a, const N: usize>(b: &mut &'a [u8]) -> Result<[u8; N], String> {
        let (x, rest) = b.split_first_chunk::<N>().ok_or("corrupt row")?;
        *b = rest;
        Ok(*x)
    }
    let (n, short) = (u16::from_le_bytes([b[1], b[2]]), is_short(b));
    let mut b = &b[3..];
    for _ in 0..n {
        let i = u16::from_le_bytes(take(&mut b)?) as usize;
        let v = match take::<1>(&mut b)?[0] {
            1 => Raw::Int(i64::from_le_bytes(take(&mut b)?)),
            2 => Raw::UInt(u64::from_le_bytes(take(&mut b)?)),
            3 => {
                let x = i128::from_le_bytes(take(&mut b)?);
                Raw::Dec(x, take::<1>(&mut b)?[0])
            }
            4 => Raw::Float(f64::from_le_bytes(take(&mut b)?)),
            7 => {
                let head = take(&mut b)?;
                let (s, rest) = b.split_at_checked(Num::len(head).ok_or_else(bad)?).ok_or_else(bad)?;
                b = rest;
                Raw::Big(head, s)
            }
            t @ (5 | 6) => {
                let l = u32::from_le_bytes(take(&mut b)?) as usize;
                if l > b.len() {
                    return Err(bad());
                }
                let (s, rest) = b.split_at(l);
                b = rest;
                if t == 5 { Raw::Text(s) } else { Raw::Bytes(s) }
            }
            CUT_TAG if short => {
                take::<5>(&mut b)?;
                Raw::Cut
            }
            _ => return Err(bad()),
        };
        if !f(i, v)? {
            break;
        }
    }
    Ok(())
}

pub fn row_decode(b: &[u8], ncols: usize) -> Result<Vec<Value>, String> {
    let mut vals = Vec::new();
    row_decode_into(b, ncols, None, &mut vals)?;
    Ok(vals)
}

#[cfg(test)]
thread_local!(pub(crate) static ROWS_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

/// Only the columns `need` marks (all without it); the others read as NULL.
/// Over the row decoded into `vals` before (with the same `need`; or an empty
/// one), so a scan makes one row, not one per row.
pub fn row_decode_into(b: &[u8], ncols: usize, need: Option<&[bool]>, vals: &mut Vec<Value>) -> Result<(), String> {
    if vals.len() != ncols {
        #[cfg(test)]
        ROWS_MADE.set(ROWS_MADE.get() + 1);
        *vals = vec![Value::Null; ncols];
    } else {
        for (i, v) in vals.iter_mut().enumerate() {
            if need.map_or(true, |n| n.get(i) == Some(&true)) {
                *v = Value::Null;
            }
        }
    }
    let end = need.map_or(usize::MAX, |n| n.iter().rposition(|x| *x).map_or(0, |i| i + 1));
    if end == 0 {
        return Ok(());
    }
    row_cells(b, &mut |i, v| {
        // Columns beyond ncols were dropped from the table.
        if i < ncols && need.map_or(true, |n| n.get(i) == Some(&true)) {
            vals[i] = v.value()?;
        }
        Ok(i + 1 < end)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(v: &Value, k: &Kind) -> Vec<u8> {
        let mut o = Vec::new();
        key_encode(&mut o, v, k, None, false);
        o
    }

    #[test]
    fn key_order_matches_value_order() {
        let ik = Kind::Int { bits: 64, unsigned: false };
        let ints = [i64::MIN, -5, -1, 0, 1, 7, i64::MAX];
        for w in ints.windows(2) {
            assert!(key(&Value::Int(w[0]), &ik) < key(&Value::Int(w[1]), &ik));
        }
        let fk = Kind::Float { single: false, unsigned: false };
        let fl = [-1e300, -2.5, -0.0, 0.5, 3.0, 1e300];
        for w in fl.windows(2) {
            assert!(key(&Value::Float(w[0]), &fk) <= key(&Value::Float(w[1]), &fk), "{} {}", w[0], w[1]);
        }
        let dk = Kind::Dec { precision: 10, scale: 2, unsigned: false };
        assert!(key(&Value::Dec(-150, 2), &dk) < key(&Value::Dec(-1, 2), &dk));
        assert!(key(&Value::Dec(-1, 2), &dk) < key(&Value::Dec(0, 2), &dk));
        let tk = Kind::Text { max_chars: Some(50), max_bytes: None, mode: TextMode::Exact { pad: false }, members: None, cs: crate::value::Charset::Full, fixed: false };
        let ts = ["", "a", "a\0", "a\0b", "ab", "b"];
        for w in ts.windows(2) {
            assert!(key(&Value::Text(w[0].into()), &tk) < key(&Value::Text(w[1].into()), &tk), "{:?} {:?}", w[0], w[1]);
        }
        assert!(key(&Value::Null, &ik) < key(&Value::Int(i64::MIN), &ik));
    }

    #[test]
    fn folded_text_is_case_and_accent_blind() {
        let k = Kind::Text { max_chars: Some(50), max_bytes: None, mode: TextMode::from_collation("utf8mb4_unicode_ci"), members: None, cs: crate::value::Charset::Full, fixed: false };
        assert_eq!(key(&Value::Text("Bob@Example.com".into()), &k), key(&Value::Text("bob@example.com".into()), &k));
        assert_eq!(key(&Value::Text("Café ".into()), &k), key(&Value::Text("cafe".into()), &k)); // PAD SPACE collation
        let k9 = Kind::Text { max_chars: Some(50), max_bytes: None, mode: TextMode::from_collation("utf8mb4_0900_ai_ci"), members: None, cs: crate::value::Charset::Full, fixed: false };
        assert_ne!(key(&Value::Text("cafe ".into()), &k9), key(&Value::Text("cafe".into()), &k9)); // NO PAD
        let kb = Kind::Text { max_chars: Some(50), max_bytes: None, mode: TextMode::from_collation("utf8mb4_bin"), members: None, cs: crate::value::Charset::Full, fixed: false };
        assert_ne!(key(&Value::Text("A".into()), &kb), key(&Value::Text("a".into()), &kb));
    }

    #[test]
    fn coercion() {
        let d = Kind::Dec { precision: 6, scale: 2, unsigned: false };
        assert_eq!(Value::Text("1.005".into()).coerce(&d).unwrap(), Value::Dec(101, 2));
        assert_eq!(Value::Int(-3).coerce(&d).unwrap().to_text().unwrap(), "-3.00");
        assert!(Value::Int(10_000).coerce(&d).is_err());
        assert!(Value::Int(300).coerce(&Kind::Int { bits: 8, unsigned: true }).is_err());
        assert_eq!(Value::Text("2026-1-2 3:04:05.123456".into()).coerce(&Kind::DateTime { fsp: 3 }).unwrap(), Value::Text("2026-01-02 03:04:05.123".into()));
        let e = Kind::Text { max_chars: None, max_bytes: None, mode: TextMode::Exact { pad: true }, members: Some(Members { set: false, names: vec!["info".into(), "warning".into()] }), cs: crate::value::Charset::Full, fixed: false };
        assert_eq!(Value::Text("WARNING".into()).coerce(&e).unwrap(), Value::Text("warning".into()));
        assert!(Value::Text("nope".into()).coerce(&e).is_err());
    }

    #[test]
    fn a_short_row_has_all_but_its_long_values() {
        let long = |c: char, n: usize| Value::Text(c.to_string().repeat(n));
        let row = |body: Value| vec![Value::Int(7), body, Value::Text("title".into()), Value::Null, Value::Bytes(vec![9; LONG]), Value::Dec(12345, 2)];
        let whole = row_encode(&row(long('x', 70_000)));
        let mut cut = Vec::new();
        let short = shorten(&whole, &mut |c| cut.push(c)).unwrap();
        assert!(cut == [1, 4] && short.len() < 160 && is_short(&short) && !is_short(&whole), "{cut:?}, {} bytes", short.len());
        // What it has reads as in the whole row, between and behind them too.
        let need = [true, false, true, true, false, true];
        let read = |b: &[u8], need: Option<&[bool]>| {
            let mut v = Vec::new();
            row_decode_into(b, 6, need, &mut v).map(|()| v)
        };
        assert_eq!(read(&short, Some(&need)).unwrap(), read(&whole, Some(&need)).unwrap());
        // What it has not is an error, in any way of reading; never a NULL.
        assert_eq!(read(&short, None).unwrap_err(), CUT);
        assert_eq!(row_decode(&short, 6).unwrap_err(), CUT);
        assert_eq!(read(&short, Some(&[false, false, false, false, true, false])).unwrap_err(), CUT);
        // The length decides, to the byte.
        assert!(shorten(&row_encode(&[long('x', LONG - 1), long('y', LONG - 1)]), &mut |_| panic!()).is_none());
        assert!(shorten(&row_encode(&[long('x', LONG)]), &mut |_| ()).is_some());
        // Neither a short row nor anything else is made shorter.
        assert!(shorten(&short, &mut |_| ()).is_none() && shorten(&[7; 5000], &mut |_| ()).is_none() && shorten(&[], &mut |_| ()).is_none());
        // A cut value in a row that says it is whole is damage.
        let mut odd = short.clone();
        odd[0] = WHOLE;
        assert_eq!(row_decode(&odd, 6).unwrap_err(), "corrupt row");
    }

    #[test]
    fn row_round_trip() {
        let big = parse_number("-1234567890123456789012345678901234567890.5").unwrap();
        assert!(matches!(big, Value::Big(_)));
        let vals = vec![Value::Int(-1), Value::Null, Value::Dec(12345, 2), big, Value::Text("héllo".into()), Value::Bytes(vec![0, 1]), Value::Float(2.5), Value::UInt(9)];
        assert_eq!(row_decode(&row_encode(&vals), vals.len()).unwrap(), vals);
    }
}

#[cfg(test)]
mod float_tests {
    use super::*;

    #[test]
    fn a_float_column_takes_finite_numbers_only() {
        let k = |single, unsigned| Kind::Float { single, unsigned };
        let t = |x: &str| Value::Text(x.into());
        let max = f64::from(f32::MAX);
        for v in [Value::Float(max), Value::Float(-max), Value::Float(1e-60), t(" 12 "), t("+1.5"), t(".5"), t("5.")] {
            assert!(v.clone().coerce(&k(true, false)).is_ok(), "{:?}", v);
        }
        for v in [Value::Float(3.4028235e38), Value::Float(-1e39), Value::Float(f64::NAN), t("1e39"), t("inf"), t("nan"), t(""), t("abc"), t("12abc"), t("0x10"), t("1e")] {
            assert!(v.clone().coerce(&k(true, false)).is_err(), "{:?}", v);
        }
        assert!(Value::Float(f64::MAX).coerce(&k(false, false)).is_ok());
        for v in [Value::Float(f64::INFINITY), Value::Float(f64::NEG_INFINITY), t("1e309"), t("-1e309")] {
            assert!(v.clone().coerce(&k(false, false)).unwrap_err().contains("out of range"), "{:?}", v);
        }
        // More digits than a decimal holds: they were stored as 0.
        assert_eq!(t(&"9".repeat(41)).coerce(&k(false, false)), Ok(Value::Float(1e41)));
        assert!(Value::Int(-1).coerce(&k(false, true)).is_err());
        assert!(Value::Float(-0.0).coerce(&k(false, true)).is_ok());
        let d = Kind::Dec { precision: 10, scale: 2, unsigned: true };
        assert!(Value::Dec(-1, 3).coerce(&d).is_err(), "-0.001 is refused before it rounds to 0");
        assert!(Value::Int(1).coerce(&d).is_ok());
    }

    /// CHAR(n), ENUM and YEAR as MySQL 8.0.45 stores and finds them.
    #[test]
    fn char_keeps_no_spaces_at_the_end() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE c (id INT PRIMARY KEY, a CHAR(5), b CHAR(5) COLLATE utf8mb4_bin, z CHAR(5) COLLATE utf8mb4_0900_bin, n BINARY(5), v VARCHAR(5), UNIQUE KEY ua (a), UNIQUE KEY ub (b), KEY kz (z))");
        d.ok("INSERT INTO c VALUES (1,'ab ','ab ','ab ','ab ','ab '),(2,' x','x  ','x ','x','x'),(3,'abcde   ','','  ','','')");
        assert_eq!(d.q("SELECT id, CONCAT(a,'|'), CONCAT(b,'|'), LENGTH(z), HEX(n), LENGTH(v) FROM c ORDER BY id"), "1|ab||ab||2|6162200000|3, 2| x||x||1|7800000000|1, 3|abcde||||0|0000000000|0");
        for (sql, key) in [("(4,'AB ',NULL)", "AB' for key 'c.ua"), ("(4,NULL,'ab  ')", "ab' for key 'c.ub")] {
            assert_eq!(d.err(&format!("INSERT INTO c (id,a,b) VALUES {}", sql)), format!("Duplicate entry '{}'", key));
        }
        // 0900 collations tell 'ab ' from 'ab', the others do not.
        for (cond, ids) in [("a = 'ab'", "1"), ("a = 'ab '", ""), ("a LIKE 'ab '", ""), ("b = 'ab  '", "1"), ("z = 'ab'", "1"), ("z = 'ab '", ""), ("z IN ('ab ','')", "3"), ("a BETWEEN 'ab ' AND 'ac'", "3")] {
            assert_eq!(d.q(&format!("SELECT id FROM c WHERE {}", cond)), ids, "{}", cond);
        }
        assert_eq!(d.err("INSERT INTO c (id,a) VALUES (4,'abcd f')"), "Data too long for column 'a' at row 1");
        let o = d.ok("INSERT INTO c (id,a,v) VALUES (4,'q    ','abcd    ')");
        assert_eq!(o.warned.list.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Data truncated for column 'v' at row 1"]);
        assert_eq!(d.q("SELECT CONCAT(v,'|') FROM c WHERE id = 4"), "abcd |");
        // To VARCHAR nothing comes back, to CHAR the spaces go, and with
        // them the difference between two keys.
        d.ok("ALTER TABLE c MODIFY a VARCHAR(9), ADD UNIQUE KEY uv (v)");
        d.ok("UPDATE c SET v = 'ab' WHERE id = 2");
        assert_eq!(d.err("ALTER TABLE c MODIFY v CHAR(5)"), "Duplicate entry 'ab' for key 'c.uv'");
        assert_eq!(d.err("ALTER TABLE c MODIFY v VARCHAR(4)"), "Data truncated for column 'v' at row 4");
    }

    #[test]
    fn rows_of_an_older_version_are_told_and_mended() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE c (a VARCHAR(5) PRIMARY KEY, b INT, KEY (b, a))");
        d.ok("INSERT INTO c VALUES ('x ',1),('y',2)");
        let key = crate::catalog::catalog_table_key("app.c");
        let sql = String::from_utf8(crate::catalog::Reader::get(&d, &key).unwrap()).unwrap();
        d.put(key, sql.replace("VARCHAR", "CHAR").into_bytes());
        assert_eq!((d.q("SELECT b FROM c WHERE a = 'x'"), d.q("SELECT LENGTH(a) FROM c WHERE b = 1")), ("".into(), "2".into()));
        let old = || {
            let t = d.cat().get("app.c").unwrap().clone();
            crate::catalog::Reader::scan(&d, &crate::catalog::prefix(t.id, 0), &crate::catalog::prefix(t.id, 1), 9).iter().filter(|(_, v)| crate::upkeep::holds_spaces(&t, v)).count()
        };
        assert_eq!(old(), 1);
        d.ok("ALTER TABLE c FORCE");
        assert_eq!((d.q("SELECT b FROM c WHERE a = 'x'"), d.q("SELECT LENGTH(a) FROM c WHERE b = 1"), old()), ("1".into(), "1".into(), 0));
    }

    #[test]
    fn enums_and_years_as_written() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE e (id INT PRIMARY KEY, e ENUM('a','b '), s SET('a','b'), y YEAR, KEY (y))");
        for bad in ["''", "' '", "' a'", "0", "'c'", "3"] {
            assert_eq!(d.err(&format!("INSERT INTO e (id,e) VALUES (1,{})", bad)), "Data truncated for column 'e' at row 1", "{}", bad);
        }
        d.ok("INSERT INTO e (id,e,s) VALUES (1,'a ',''),(2,'b','a,b '),(3,'0','a '),(4,'1 ','0')");
        assert_eq!(d.q("SELECT e, s FROM e ORDER BY id"), "a|, b|a,b, |a, a|");
        d.ok("DELETE FROM e");
        let given = ["5", "99", "70", "69", "0", "'0'", "'00'", "'000'", "'0000'", "'99'", "' 7 '", "1.5", "'5.4'", "0.4"];
        for (i, y) in given.iter().enumerate() {
            d.ok(&format!("INSERT INTO e (id,y) VALUES ({},{})", i, y));
        }
        assert_eq!(d.q("SELECT y FROM e ORDER BY id"), "2005, 1999, 1970, 2069, 0, 2000, 2000, 2000, 0, 1999, 2007, 2002, 2005, 0");
        for (bad, why) in [("100", "Out of range value"), ("-1", "Out of range value"), ("2156", "Out of range value"), ("99.6", "Out of range value"), ("''", "Incorrect integer value: ''"), ("'a'", "Incorrect integer value: 'a'"), ("'5a'", "Data truncated")] {
            assert_eq!(d.err(&format!("INSERT INTO e (id,y) VALUES (99,{})", bad)), format!("{} for column 'y' at row 1", why));
        }
        // A single constant takes the YEAR type. A list keeps its own type.
        for (cond, n) in [("y = 5", "2"), ("'5' = y", "2"), ("y = 0", "3"), ("y = '0'", "3"), ("y IN (5,99)", "0"), ("y IN ('5','99')", "0"), ("y IN ('0000','99')", "3"), ("y > 99", "8"), ("y BETWEEN 1 AND 5", "3"), ("y <> 5", "12"), ("y + 0 = 5", "0")] {
            assert_eq!(d.q(&format!("SELECT COUNT(*) FROM e WHERE {}", cond)), n, "{}", cond);
        }
    }

    /// Keys of decimals past an i128 stand round the ones there always were.
    #[test]
    fn a_number_is_written_as_format_writes_it() {
        let plain = |v: i128, s: u8| {
            if s == 0 {
                return v.to_string();
            }
            let a = format!("{:0>w$}", v.unsigned_abs().to_string(), w = s as usize + 1);
            let (i, f) = a.split_at(a.len() - s as usize);
            format!("{}{}.{}", if v < 0 { "-" } else { "" }, i, f)
        };
        let mut x = 7u128;
        let some = (0..20_000).map(|i| {
            x = x.wrapping_mul(0x2360_ED05_1FC6_5DA4_4385_DF64_9FCC_F645).wrapping_add(11);
            (x >> (i % 128)) as i128
        });
        for v in [0, 1, -1, 9, 10, -10, 99, 100, i128::MAX, i128::MIN, u64::MAX as i128, u64::MAX as i128 + 1, i64::MIN as i128].into_iter().chain(some) {
            for s in [0, 1, 2, 6, 30, 38, 39, 255] {
                assert_eq!(number(v, s), plain(v, s), "{v} {s}");
            }
        }
    }

    #[test]
    fn keys_of_large_decimals() {
        let k = Kind::Dec { precision: 65, scale: 2, unsigned: false };
        let max = i128::MAX.to_string();
        let texts = ["-999999999999999999999999999999999999999999999999999999999999999.99".to_string(), format!("-{}00.01", max), format!("-{}00.00", max), "-1701411834604692317316873037158841057.28".into(), "-1701411834604692317316873037158841057.27".into(), "-1701411834604692317316873037158841057.26".into(), "-1".into(), "0".into(), "0.01".into(), "1701411834604692317316873037158841057.26".into(), "1701411834604692317316873037158841057.27".into(), "1701411834604692317316873037158841057.28".into(), format!("{}00.00", max), format!("{}00.01", max), "999999999999999999999999999999999999999999999999999999999999999.99".into()];
        let vals: Vec<Value> = texts.iter().map(|t| Value::Text(t.clone()).coerce(&k).unwrap()).collect();
        for desc in [false, true] {
            let keys: Vec<Vec<u8>> = vals.iter().map(|v| {
                let mut o = Vec::new();
                key_encode(&mut o, v, &k, None, desc);
                assert_eq!(key_part_len(&o, &k, desc), Some(o.len()), "{:?}", v);
                assert!(key_part_len(&o[..o.len() - 1], &k, desc).is_none());
                o
            }).collect();
            assert!(keys.windows(2).all(|w| if desc { w[0] > w[1] } else { w[0] < w[1] }), "{:?}", keys);
        }
        for (v, from, want) in [(i128::MAX - 1, 38, 2), (149_999_999_999_999_999_999_999_999_999_999_999_999, 38, 1), (-(i128::MAX - 1), 38, -2), (i128::MAX - 1, 39, 0), (5, 1, 1), (4, 1, 0)] {
            assert_eq!(rescale(v, from, 0), want, "{} {}", v, from);
        }
        // What was there before keeps its bytes.
        let mut o = Vec::new();
        key_encode(&mut o, &Value::Dec(-1, 2), &k, None, false);
        assert_eq!(o, [&[1u8, 0x7f][..], &[0xff; 15]].concat());
        for (t, scale) in [("1e63", 2), ("9999999999999999999999999999999999999999999999999999999999999999", 2)] {
            assert!(Value::Text(t.into()).coerce(&Kind::Dec { precision: 65, scale, unsigned: false }).unwrap_err().contains("out of range"), "{}", t);
        }
    }
}
