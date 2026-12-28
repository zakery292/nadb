//! Content checksums for restore verification (doc 08 §8).
//!
//! The same canonical bytes are computed on both sides: from the literal a
//! dump wrote (before any column coercion, so a coercion that changes a value
//! shows up as a difference) and from the value nadb stored. A table's
//! checksum is its row count plus the wrapping 64-bit sum of `mix(row_hash)`
//! over its rows: independent of row order, and a changed, lost or extra row
//! changes it.
//!
//! Per column kind:
//! - integers, BIT, YEAR: the integer value
//! - DECIMAL: the text, exactly (dumps print the column's scale: `12.50`)
//! - FLOAT/DOUBLE: the bits of the number (rounded to f32 for FLOAT); text
//!   forms of floating-point numbers are not comparable
//! - text, JSON, dates and times: the text, exactly
//! - binary: the bytes

use crate::value::{parse_number, Kind, Value};

const T_NULL: u8 = 0;
const T_INT: u8 = 1;
const T_TEXT: u8 = 2;
const T_FLOAT: u8 = 3;
const T_BYTES: u8 = 4;
/// A value that has no form for its column (e.g. text in an integer
/// column): hashed as written, so it can only match the same oddity.
const T_ODD: u8 = 5;

fn put(out: &mut Vec<u8>, tag: u8, body: &[u8]) {
    out.push(tag);
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(body);
}

fn as_int(v: &Value) -> Option<i128> {
    match v {
        Value::Int(x) => Some(*x as i128),
        Value::UInt(x) => Some(*x as i128),
        Value::Dec(x, 0) => Some(*x),
        Value::Bytes(b) if b.len() <= 8 => Some(b.iter().fold(0i128, |a, x| (a << 8) | *x as i128)),
        Value::Text(t) => match parse_number(t)? {
            Value::Int(x) => Some(x as i128),
            Value::UInt(x) => Some(x as i128),
            Value::Dec(x, 0) => Some(x),
            _ => None,
        },
        Value::Float(f) if f.fract() == 0.0 && f.abs() < 1e18 => Some(*f as i128),
        _ => None,
    }
}

fn odd(v: &Value, out: &mut Vec<u8>) {
    let t = match v {
        Value::Bytes(b) => b.clone(),
        other => other.to_text().unwrap_or_default().into_bytes(),
    };
    put(out, T_ODD, &t);
}

/// Append the canonical bytes of `v` as a value of a column of `kind`.
pub fn canon(kind: &Kind, v: &Value, out: &mut Vec<u8>) {
    if v.is_null() {
        put(out, T_NULL, &[]);
        return;
    }
    match kind {
        // A text for a BIT is its bytes (value.rs into_column).
        Kind::Bit { .. } if matches!(v, Value::Text(t) if t.len() <= 8) => {
            let bytes = v.to_text().unwrap_or_default().into_bytes();
            canon(kind, &Value::Bytes(bytes), out)
        }
        Kind::Int { .. } | Kind::Year | Kind::Bit { .. } => match as_int(v) {
            Some(i) => put(out, T_INT, &i.to_le_bytes()),
            None => odd(v, out),
        },
        Kind::Dec { .. } => match v {
            Value::Dec(..) | Value::Big(_) | Value::Int(_) | Value::UInt(_) => put(out, T_TEXT, v.to_text().unwrap_or_default().as_bytes()),
            Value::Text(t) => match parse_number(t) {
                Some(n @ (Value::Dec(..) | Value::Big(_) | Value::Int(_) | Value::UInt(_))) => put(out, T_TEXT, n.to_text().unwrap_or_default().as_bytes()),
                _ => odd(v, out),
            },
            _ => odd(v, out),
        },
        Kind::Float { single, .. } => {
            let f = match v {
                Value::Text(t) => t.trim().parse::<f64>().ok(),
                other => other.as_f64(),
            };
            match f {
                Some(f) => {
                    let f = if *single { f as f32 as f64 } else { f };
                    put(out, T_FLOAT, &f.to_bits().to_le_bytes());
                }
                None => odd(v, out),
            }
        }
        Kind::Text { .. } | Kind::Json | Kind::Date | Kind::DateTime { .. } | Kind::Time { .. } => match v {
            Value::Bytes(b) => put(out, T_TEXT, b),
            other => put(out, T_TEXT, other.to_text().unwrap_or_default().as_bytes()),
        },
        Kind::Bytes { .. } => match v {
            Value::Bytes(b) => put(out, T_BYTES, b),
            other => put(out, T_BYTES, other.to_text().unwrap_or_default().as_bytes()),
        },
    }
}

/// FNV-1a over a row's canonical bytes.
pub fn row_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// splitmix64 finaliser: makes the per-row terms of the sum independent, so
/// two wrong rows cannot cancel out the way plain FNV values could.
pub fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Running checksum of a table: row count and order-free sum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sum {
    pub rows: u64,
    pub sum: u64,
}

impl Sum {
    /// Add one row given as (kind, value) pairs in the checksum's column order.
    pub fn add<'a>(&mut self, cols: impl IntoIterator<Item = (&'a Kind, &'a Value)>, buf: &mut Vec<u8>) {
        buf.clear();
        for (k, v) in cols {
            canon(k, v, buf);
        }
        self.rows += 1;
        self.sum = self.sum.wrapping_add(mix(row_hash(buf)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Expr, Stmt};
    use crate::value::TextMode;

    /// Column kinds as the catalog builds them (without its key checks).
    fn kinds_of(ct: &crate::ast::CreateTable) -> Vec<Kind> {
        ct.columns.iter().map(|c| Kind::from_type(&c.ty, TextMode::from_collation("utf8mb4_0900_ai_ci"))).collect()
    }
    use crate::eval::lit_value;
    use crate::value::{row_decode, row_encode};

    /// A table, a dump INSERT for it, and the values an honest restore stores.
    fn sums(create: &str, insert: &str) -> (Sum, Sum) {
        let ct = match crate::Parser::new(create).unwrap().next_stmt().unwrap().unwrap().stmt {
            Stmt::CreateTable(c) => c,
            _ => panic!(),
        };
        let kinds_owned = kinds_of(&ct);
        let ins = match crate::Parser::new(insert).unwrap().next_stmt().unwrap().unwrap().stmt {
            Stmt::Insert(i) => i,
            _ => panic!(),
        };
        let kinds: Vec<&Kind> = kinds_owned.iter().collect();
        let (mut dump, mut stored) = (Sum::default(), Sum::default());
        let mut buf = Vec::new();
        for row in &ins.rows {
            let lits: Vec<Value> = row
                .iter()
                .map(|e| match e {
                    Expr::Lit(l) => lit_value(l),
                    other => panic!("not a literal: {:?}", other),
                })
                .collect();
            dump.add(kinds.iter().copied().zip(lits.iter()), &mut buf);
            // What the executor stores: each literal coerced to its column, then
            // through the row encoding.
            let coerced: Vec<Value> = lits.iter().zip(&kinds).map(|(v, k)| v.clone().coerce(k).unwrap()).collect();
            let back = row_decode(&row_encode(&coerced), coerced.len()).unwrap();
            stored.add(kinds.iter().copied().zip(back.iter()), &mut buf);
        }
        (dump, stored)
    }

    #[test]
    fn honest_restore_matches() {
        let (d, s) = sums(
            "CREATE TABLE t (a int, b bigint unsigned, c decimal(10,2), d double, e float, f varchar(20), g datetime, h datetime(3), i date, j blob, k time, l year, m json, n tinyint)",
            "INSERT INTO t VALUES \
             (-5,18446744073709551615,'12.50',-0.1,3.14159,'héllo ✓','2024-01-02 03:04:05','2024-01-02 03:04:05.120','2024-02-29',0x00FF10,'-12:30:00',2024,'{\"a\": [1, 2]}',-128),\
             (0,0,-0.00,1e-300,0,'','0000-00-00 00:00:00','0000-00-00 00:00:00.000','0000-00-00',0x,'00:00:00',0,'null',0),\
             (NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL),\
             (7,2,'0.01',0.30000000000000004,0.1,'a','2024-01-01 00:00:00','2024-01-01 00:00:00.000','2024-01-01',0x00,'01:00:00',2000,'[]',1),\
             (8,3,'0.02',123456789.12345679,16777217,'b','2024-01-01 00:00:00','2024-01-01 00:00:00.000','2024-01-01',0x00,'01:00:00',2000,'[]',1),\
             (2147483647,1,99999999.99,1.7976931348623157e308,-1.5e-7,'it''s \\\\ \"q\"','9999-12-31 23:59:59','2024-01-01 00:00:00.999','1000-01-01',0x41,'838:59:59',1901,'{}',127);",
        );
        assert_eq!(d.rows, 6);
        assert_eq!(d, s);
    }

    #[test]
    fn doubles_with_17_digits_keep_every_bit() {
        // Values as mysqldump prints them: shortest text that reads back exactly.
        for t in ["0.30000000000000004", "123456789.12345679", "2.2250738585072014e-308", "0.1", "-9007199254740993.0", "1.0000000000000002"] {
            let want: f64 = t.parse().unwrap();
            let v = crate::value::parse_number(t).unwrap().coerce(&Kind::Float { single: false, unsigned: false }).unwrap();
            assert_eq!(v, Value::Float(want), "{} stored as {:?}", t, v);
        }
    }

    #[test]
    fn one_changed_value_is_seen() {
        let base = sums("CREATE TABLE t (a int, c decimal(6,2), f varchar(9))", "INSERT INTO t VALUES (1,'1.50','x'),(2,'2.00','y');").0;
        for other in [
            "INSERT INTO t VALUES (1,'1.50','x'),(2,'2.00','Y');",
            "INSERT INTO t VALUES (1,'1.50','x'),(2,'2.01','y');",
            "INSERT INTO t VALUES (1,'1.50','x'),(3,'2.00','y');",
            "INSERT INTO t VALUES (1,'1.50','x'),(2,'2.00',NULL);",
            "INSERT INTO t VALUES (1,'1.50','x'),(2,'2.00',''),(2,'2.00','y');",
        ] {
            let d = sums("CREATE TABLE t (a int, c decimal(6,2), f varchar(9))", other).0;
            assert_ne!(d, base, "{} not told apart", other);
        }
        // Row order does not matter.
        let swapped = sums("CREATE TABLE t (a int, c decimal(6,2), f varchar(9))", "INSERT INTO t VALUES (2,'2.00','y'),(1,'1.50','x');").0;
        assert_eq!(swapped, base);
    }

    #[test]
    fn kinds_keep_values_apart() {
        let k = |s: &str| {
            let ct = match crate::Parser::new(&format!("CREATE TABLE t (a {})", s)).unwrap().next_stmt().unwrap().unwrap().stmt {
                Stmt::CreateTable(c) => c,
                _ => panic!(),
            };
            kinds_of(&ct)[0].clone()
        };
        let c = |kind: &Kind, v: Value| {
            let mut o = Vec::new();
            canon(kind, &v, &mut o);
            o
        };
        // A decimal's scale is part of its value as the dump wrote it.
        assert_ne!(c(&k("decimal(6,2)"), Value::Dec(150, 2)), c(&k("decimal(6,2)"), Value::Dec(15, 1)));
        // FLOAT is compared at single precision, DOUBLE at full.
        assert_eq!(c(&k("float"), Value::Float(0.1)), c(&k("float"), Value::Float(0.1f32 as f64)));
        assert_ne!(c(&k("double"), Value::Float(0.1)), c(&k("double"), Value::Float(0.1f32 as f64)));
        // NULL is not the empty string, nor zero.
        assert_ne!(c(&k("varchar(3)"), Value::Null), c(&k("varchar(3)"), Value::Text(String::new())));
        assert_ne!(c(&k("int"), Value::Null), c(&k("int"), Value::Int(0)));
        // Negative integers keep their sign; signed and unsigned agree on the value.
        assert_ne!(c(&k("int"), Value::Int(-1)), c(&k("int"), Value::Int(1)));
        assert_eq!(c(&k("bigint unsigned"), Value::UInt(7)), c(&k("bigint unsigned"), Value::Int(7)));
        // BIT from a binary literal and from the stored integer.
        assert_eq!(c(&k("bit(16)"), Value::Bytes(vec![1, 2])), c(&k("bit(16)"), Value::UInt(258)));
        // Bytes are compared as bytes.
        assert_ne!(c(&k("blob"), Value::Bytes(vec![0])), c(&k("blob"), Value::Bytes(vec![])));
    }
}
