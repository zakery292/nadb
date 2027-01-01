//! An ordinary secondary entry contains the indexed parts and the primary
//! key, either at the end of the key or in the value (exec::index_entry).
//! Read those bytes only if every requested column can be recovered exactly.
//! The WHERE, including tests on a stored row, still runs on every candidate.

use super::*;

const BAD: &str = "index entry is unreadable";

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Order {
    Keep,
    Either,
}

/// Only an ungrouped reduction with no expression that observes the first
/// row may consume an OR in index order. Integer inputs cannot have a
/// collation tie or warn in these aggregates. The WHERE is checked separately.
pub(super) fn order(sel: &Select, exprs: &[Expr], sources: &Sources) -> Order {
    if !sel.group_by.is_empty() || sel.having.is_some() || !sel.order_by.is_empty() {
        return Order::Keep;
    }
    let reduction = |e: &Expr| {
        let Expr::Func(f, args) = e else { return false };
        match &args[..] {
            [Expr::Star] => f == "count",
            [x] if matches!(f.as_str(), "count" | "min" | "max" | "sum" | "avg") => {
                cell_of(x, sources).is_some_and(|(_, c)| matches!(sources[0].def.columns[c].kind, Kind::Int { .. }))
            }
            _ => false,
        }
    };
    if exprs.iter().all(reduction) { Order::Either } else { Order::Keep }
}

fn exact(kind: &Kind) -> bool {
    match kind {
        Kind::Text { mode: TextMode::Exact { pad: false }, members: None, .. } => true,
        // Collation weights need not tell the original spelling.
        Kind::Text { .. } | Kind::Json => false,
        Kind::Float { .. } => true, // zero requires a get, below
        Kind::Int { .. } | Kind::Year | Kind::Bit { .. } | Kind::Dec { .. }
        | Kind::Bytes { .. } | Kind::Date | Kind::DateTime { .. } | Kind::Time { .. } => true,
    }
}

fn covers(t: &TableDef, i: usize, need: &[bool]) -> bool {
    let ix = &t.indexes[i];
    !ix.fulltext && need.iter().enumerate().all(|(c, &used)| {
        !used || exact(&t.columns[c].kind)
            && ix.parts.iter().chain(&t.pk).any(|p| p.col == c && p.prefix.is_none())
    })
}

pub(super) fn serves(src: &Source, plan: &Plan) -> bool {
    src.cover.is_some() && plan.index.is_some_and(|i| covers(&src.def, i, src.need.as_deref().unwrap()))
}

pub(super) fn explain(src: &Source) -> &'static str {
    if src.need.iter().flatten().zip(&src.def.columns).any(|(&used, col)| used && matches!(col.kind, Kind::Float { .. })) {
        "Using index (row for floating-point zero)"
    } else {
        "Using index"
    }
}

pub(super) fn picked(t: &TableDef, i: usize, pick: &Pick) -> bool {
    pick.cover && pick.most.is_none() && pick.need.as_deref().is_some_and(|n| covers(t, i, n))
}

/// Inverse of Num::key for a decimal past i128. The eight groups hold
/// the scaled magnitude in base 10^9, complemented for negative numbers.
fn large(b: &[u8], neg: bool, desc: bool, scale: u8) -> Option<Value> {
    use std::fmt::Write;
    let mut digits = String::with_capacity(74);
    if neg {
        digits.push('-');
    }
    for part in b.chunks_exact(4) {
        let n = u32::from_be_bytes(part.try_into().ok()?);
        let n = if neg != desc { !n } else { n };
        if n >= 1_000_000_000 {
            return None;
        }
        write!(digits, "{n:09}").ok()?;
    }
    if scale != 0 {
        digits.insert(digits.len().checked_sub(scale as usize)?, '.');
    }
    Some(crate::big::Num::parse(&digits)?.value())
}

/// b is exactly one complete part, checked by key_part_len.
fn value(b: &[u8], kind: &Kind, desc: bool) -> Option<Value> {
    let mask = if desc { 0xff } else { 0 };
    match b[0] ^ mask {
        0 => return Some(Value::Null),
        1 => {}
        _ => return None,
    }
    match kind {
        Kind::Int { unsigned, .. } => Some(key_integer(b, desc, *unsigned)?.0),
        Kind::Year | Kind::Bit { .. } => Some(key_integer(b, desc, true)?.0),
        Kind::Float { .. } => {
            let k = u64::from_be_bytes(b[1..].try_into().ok()?);
            let k = if desc { !k } else { k };
            let bits = if k >> 63 == 0 { !k } else { k ^ (1 << 63) };
            Some(Value::Float(f64::from_bits(bits)))
        }
        Kind::Dec { scale, .. } if b.len() == 49 => large(&b[17..], b[1] == mask, desc, *scale),
        Kind::Dec { scale, .. } => {
            let x = u128::from_be_bytes(b[1..].try_into().ok()?);
            let x = if desc { !x } else { x };
            Some(Value::Dec((x ^ (1 << 127)) as i128, *scale))
        }
        _ => {
            // Each zero before the terminator is followed by ff.
            let mut out = Vec::with_capacity(b.len() - 3);
            let mut at = 1;
            while at < b.len() - 2 {
                let byte = b[at] ^ mask;
                out.push(byte);
                at += if byte == 0 { 2 } else { 1 };
            }
            if matches!(kind, Kind::Bytes { .. }) {
                Some(Value::Bytes(out))
            } else {
                Some(Value::Text(String::from_utf8(out).ok()?))
            }
        }
    }
}

fn parts<'a>(t: &TableDef, parts: &[Part], mut b: &'a [u8], need: &[bool], row: &mut [Value], zero: &mut bool) -> Option<&'a [u8]> {
    for p in parts {
        let kind = &t.columns[p.col].kind;
        let len = key_part_len(b, kind, p.desc)?;
        if need[p.col] && p.prefix.is_none() {
            row[p.col] = value(&b[..len], kind, p.desc)?;
            *zero |= matches!(row[p.col], Value::Float(x) if x == 0.0);
        }
        b = &b[len..];
    }
    Some(b)
}

fn passes(test: &Test, v: &Value) -> Result<bool, String> {
    let mut big = Vec::new();
    let raw = match v {
        Value::Null => return test.passes(None),
        Value::Int(x) => Raw::Int(*x),
        Value::UInt(x) => Raw::UInt(*x),
        Value::Dec(x, s) => Raw::Dec(*x, *s),
        Value::Big(n) => {
            n.write(&mut big);
            Raw::Big([big[0], big[1]], &big[2..])
        }
        Value::Bytes(b) => Raw::Bytes(b),
        Value::Text(s) => Raw::Text(s.as_bytes()),
        Value::Float(x) => Raw::Float(*x),
        Value::Json(_) => return Err(BAD.into()),
    };
    test.passes(Some(raw))
}

type Give<'a> = dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String> + 'a;

pub(super) fn give(t: &TableDef, i: usize, pick: &Pick, rd: &dyn Reader, k: &[u8], v: &[u8], row: &mut Vec<Value>, f: &mut Give) -> Result<bool, String> {
    let need = pick.need.as_deref().unwrap();
    row.resize(t.columns.len(), Value::Null);
    let mut zero = false;
    let tail = parts(t, &t.indexes[i].parts, k.get(6..).ok_or(BAD)?, need, row, &mut zero).ok_or(BAD)?;
    let pk = if v.is_empty() { tail } else { v };
    if t.pk.iter().any(|p| need[p.col]) {
        parts(t, &t.pk, pk, need, row, &mut zero).ok_or(BAD)?;
    }
    // key_encode makes -0 and +0 the same. Return the original bits.
    if zero {
        let bytes = rd.get(&row_key(t, pk)).ok_or(BAD)?;
        pick.decode_into(&bytes, t.columns.len(), row)?;
    }
    for test in &pick.tests {
        if !passes(test, &row[test.col])? {
            return Ok(true);
        }
    }
    f(pk, row)
}

/// An ordinary forward scan borrows the entries from the snapshot. Ordered
/// and streaming SELECTs still control their own page size and direction.
pub(super) fn scan(t: &TableDef, i: usize, pick: &Pick, ranges: &[(Vec<u8>, Vec<u8>)], rd: &dyn Reader, f: &mut Give) -> Result<(), String> {
    pick.lend(|row| {
        for (lo, hi) in ranges {
            let mut go = Ok(true);
            rd.visit(lo, hi, &mut |k, v| {
                go = give(t, i, pick, rd, k, v, row, f);
                matches!(go, Ok(true))
            });
            if !go? {
                break;
            }
        }
        Ok(())
    })
}

/// Across OR arms the old reader gives primary key order, even without
/// ORDER BY. Keep it for LIMIT, the first row of a group and error order.
pub(super) const ENTRY_OVERHEAD: usize = 2 * std::mem::size_of::<Entry>();

struct Entry {
    bytes: Vec<u8>,
    at: usize,
}
impl Entry {
    fn pk(&self) -> &[u8] {
        &self.bytes[self.at..]
    }
}
pub(super) struct Held {
    index: usize,
    entries: Vec<Entry>,
    _charge: Charge,
}

impl Held {
    pub(super) fn rows(&self, t: &TableDef, pick: &Pick, rd: &dyn Reader, f: &mut Give) -> Result<(), String> {
        pick.lend(|row| {
            for e in &self.entries {
                if !give(t, self.index, pick, rd, &e.bytes, &[], row, f)? {
                    break;
                }
            }
            Ok(())
        })
    }
}

pub(super) fn collect(t: &TableDef, index: usize, ranges: &[(Vec<u8>, Vec<u8>)], rd: &dyn Reader, ctx: &Ctx, limit: usize) -> Result<Option<Held>, String> {
    let mut entries = Vec::new();
    let charge = Charge::default();
    let mut held = 0;
    for (start, end) in ranges {
        let mut from = start.clone();
        loop {
            ctx.more.go_on()?;
            let (page, more) = rd.scan_page(&from, end, PAGE, false);
            if page.is_empty() { break; }
            if more {
                from.clone_from(&page.last().unwrap().0);
                from.push(0);
            }
            let mut size = 0;
            for (mut bytes, v) in page {
                let at = if v.is_empty() {
                    let mut at = 6;
                    for p in &t.indexes[index].parts {
                        at += key_part_len(bytes.get(at..).ok_or(BAD)?, &t.columns[p.col].kind, p.desc).ok_or(BAD)?;
                    }
                    at
                } else {
                    let at = bytes.len();
                    bytes.extend_from_slice(&v);
                    at
                };
                size += bytes.capacity() + ENTRY_OVERHEAD;
                entries.push(Entry { bytes, at });
            }
            held += size;
            if held > limit || charge.add(size).is_err() {
                return Ok(None);
            }
            if !more { break; }
        }
    }
    entries.sort_unstable_by(|a, b| a.pk().cmp(b.pk()));
    entries.dedup_by(|a, b| a.pk() == b.pk());
    Ok(Some(Held { index, entries, _charge: charge }))
}

/// A disjunction of intervals on one integer column has the same truth
/// test as membership in their union. Compare in i128 just like eval::compare
/// for two integers. No casts, warnings, functions or other columns here.
/// This is independent of the index bounds, which can be less selective.
pub(super) fn intervals(e: &Expr, sources: &Sources) -> Option<Test> {
    if !matches!(e, Expr::Binary(op, ..) if op == "or") {
        return None;
    }
    integer_test(e, sources)
}

/// A secondary scan that fetches no rows can compete with a table scan
/// on the same terms as a single-threaded primary range (anyof::look).
/// Change a table scan to index order only for an order-independent
/// reduction and filters known to compare integers without warnings.
pub(super) fn worth(src: &Source, p: &Plan, conds: &[Expr], sources: &Sources, rd: &dyn Reader) -> bool {
    src.cover == Some(Order::Either) && serves(src, p)
        && part_of(&src.def, p, rd).is_some_and(|part| 4.0 * part <= 1.0)
        && conds.iter().all(|e| integer_test(e, sources).is_some())
}

fn integer_test(e: &Expr, sources: &Sources) -> Option<Test> {
    fn number(e: &Expr) -> Option<i128> {
        let (sign, e) = match e {
            Expr::Unary("-", x) => (-1, &**x),
            e => (1, e),
        };
        let Expr::Lit(l @ Lit::Num(_)) = e else { return None };
        if crate::binfn::is_hex(e) { return None; }
        match lit_value(l) {
            Value::Int(n) => Some(sign * i128::from(n)),
            Value::UInt(n) if sign == 1 => Some(i128::from(n)),
            _ => None,
        }
    }
    type Span = (i128, i128);
    fn span(e: &Expr, col: &mut impl FnMut(&Expr) -> Option<()>) -> Option<Span> {
        match e {
            Expr::Binary(op, a, b) if op == "and" => {
                let (x, y) = span(a, col)?;
                let (l, h) = span(b, col)?;
                Some((x.max(l), y.min(h)))
            }
            Expr::Between { e, lo, hi, not: false } => {
                col(e)?;
                Some((number(lo)?, number(hi)?))
            }
            Expr::Binary(op, a, b) => {
                col(a)?;
                let v = number(b)?;
                Some(match op.as_str() {
                    "=" => (v, v),
                    "<" => (i128::MIN, v - 1),
                    "<=" => (i128::MIN, v),
                    ">" => (v + 1, i128::MAX),
                    ">=" => (v, i128::MAX),
                    _ => return None,
                })
            }
            _ => None,
        }
    }
    fn add(e: &Expr, col: &mut impl FnMut(&Expr) -> Option<()>, out: &mut Vec<Span>) -> Option<()> {
        match e {
            Expr::Binary(op, a, b) if op == "or" => {
                add(a, col, out)?;
                add(b, col, out)?;
            }
            Expr::In { e, list, not: false } => {
                col(e)?;
                for x in list {
                    let n = number(x)?;
                    out.push((n, n));
                }
            }
            _ => {
                let (lo, hi) = span(e, col)?;
                if lo <= hi { out.push((lo, hi)); }
            }
        }
        Some(())
    }
    let mut column = None;
    let mut spans = Vec::new();
    add(e, &mut |x| {
        let (0, c) = cell_of(x, sources)? else { return None };
        if *column.get_or_insert(c) != c { return None; }
        matches!(sources[0].def.columns[c].kind, Kind::Int { .. }).then_some(())
    }, &mut spans)?;
    spans.sort_unstable();
    let mut n = 0;
    for i in 0..spans.len() {
        let (lo, hi) = spans[i];
        if n > 0 && lo <= spans[n - 1].1 {
            spans[n - 1].1 = spans[n - 1].1.max(hi);
        } else {
            spans[n] = (lo, hi);
            n += 1;
        }
    }
    spans.truncate(n);
    Some(Test { col: column?, op: TestOp::Intervals(spans), mode: None, ints: None })
}
