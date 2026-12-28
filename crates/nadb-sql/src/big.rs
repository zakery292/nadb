//! Decimals that an i128 does not hold (`Value::Big`), as MySQL works them
//! out: nine groups of nine digits, those before the point first. What does
//! not fit behind the point is cut off, what does not fit before it is an
//! error (1690). Everything smaller stays a `Value::Dec`: `value` sees to it
//! that no number has two forms.

use crate::value::Value;
use std::cmp::Ordering;

const GROUPS: usize = 9;
const BASE: u64 = 1_000_000_000;
/// Digits a DECIMAL type may have, and those behind the point.
pub const DIGITS: u8 = 65;
pub const PLACES: u8 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Num {
    neg: bool,
    /// Groups before the point (the first is not 0), digits behind it.
    int: u8,
    frac: u8,
    w: [u32; GROUPS],
}

fn groups(digits: usize) -> usize {
    digits.div_ceil(9)
}

/// Cut a number of `int` + `frac` groups to nine; None: too large.
fn fit(int: usize, frac: usize) -> Option<usize> {
    (int <= GROUPS).then(|| frac.min(GROUPS - int))
}

fn digits_of(w: u32) -> usize {
    w.checked_ilog10().map_or(0, |d| d as usize + 1)
}

/// A product of groups, the last one worth BASE^-(frac groups of both).
fn times(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = vec![0u32; a.len() + b.len()];
    for (i, x) in a.iter().enumerate().rev() {
        let mut carry = 0;
        for (j, y) in b.iter().enumerate().rev() {
            let t = u64::from(*x) * u64::from(*y) + u64::from(out[i + j + 1]) + carry;
            (out[i + j + 1], carry) = ((t % BASE) as u32, t / BASE);
        }
        out[i] = carry as u32;
    }
    out
}

fn strip(a: &[u32]) -> &[u32] {
    &a[a.iter().take_while(|x| **x == 0).count()..]
}

fn order(a: &[u32], b: &[u32]) -> Ordering {
    let (a, b) = (strip(a), strip(b));
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// `a -= b`, where a is not the smaller one.
fn take_off(a: &mut [u32], b: &[u32]) {
    let b = strip(b);
    let (mut less, from) = (0, a.len() - b.len().min(a.len()));
    for i in (0..a.len()).rev() {
        let t = i64::from(a[i]) - less - if i >= from { i64::from(b[i - from]) } else { 0 };
        (a[i], less) = if t < 0 { ((t + BASE as i64) as u32, 1) } else { (t as u32, 0) };
        if less == 0 && i <= from {
            break;
        }
    }
}

/// Whole quotient and remainder. `b` is not 0.
fn divided(a: &[u32], b: &[u32]) -> (Vec<u32>, Vec<u32>) {
    let b = strip(b);
    let (mut q, mut r) = (Vec::with_capacity(a.len()), Vec::<u32>::with_capacity(b.len() + 2));
    for x in a {
        r.push(*x);
        let lead = r.iter().take_while(|x| **x == 0).count();
        r.drain(..lead);
        // The largest group that goes in, by halves.
        let (mut lo, mut hi) = (0u32, BASE as u32 - 1);
        if r.len() < b.len() {
            hi = 0;
        } else {
            // (Not more than what the first groups say.)
            let first = |v: &[u32], n: usize| v.iter().take(n).fold(0u128, |s, x| s * u128::from(BASE) + u128::from(*x));
            let more = r.len() - b.len();
            let n = b.len().min(3);
            let (x, y) = (first(&r, n + more), first(b, n));
            hi = hi.min((x / y).min(u128::from(hi)) as u32);
            lo = lo.max((x / (y + 1)).min(u128::from(hi)) as u32);
        }
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if order(&times(b, &[mid]), &r).is_le() { lo = mid } else { hi = mid - 1 }
        }
        if lo > 0 {
            let t = times(b, &[lo]);
            take_off(&mut r, &t);
        }
        q.push(lo);
    }
    (q, r)
}

impl Num {
    /// Groups around the point, cut to nine of them. `frac`: digits.
    fn made(neg: bool, int: &[u32], behind: &[u32], frac: usize) -> Option<Num> {
        let int = strip(int);
        let f = fit(int.len(), behind.len())?;
        let mut w = [0; GROUPS];
        w[..int.len()].copy_from_slice(int);
        w[int.len()..int.len() + f].copy_from_slice(&behind[..f]);
        let frac = frac.min(f * 9);
        // (No digit behind the last one that counts.)
        let last = frac.div_ceil(9);
        w[int.len() + last..].fill(0);
        if frac % 9 != 0 {
            let x = &mut w[int.len() + last - 1];
            *x -= *x % 10u32.pow(9 - (frac % 9) as u32);
        }
        Some(Num { neg: neg && w.iter().any(|x| *x != 0), int: int.len() as u8, frac: frac as u8, w })
    }

    fn int(&self) -> &[u32] {
        &self.w[..self.int as usize]
    }

    fn behind(&self) -> &[u32] {
        &self.w[self.int as usize..][..groups(self.frac as usize)]
    }

    fn all(&self) -> &[u32] {
        &self.w[..self.int as usize + groups(self.frac as usize)]
    }

    /// Digits before the point.
    fn whole_digits(&self) -> usize {
        self.int().first().map_or(0, |w| digits_of(*w) + (self.int as usize - 1) * 9)
    }

    pub fn of(v: &Value) -> Option<Num> {
        match v {
            Value::Int(i) => Num::scaled(i128::from(*i), 0),
            Value::UInt(u) => Num::scaled(i128::from(*u), 0),
            Value::Dec(v, s) => Num::scaled(*v, *s),
            Value::Big(n) => Some(**n),
            _ => None,
        }
    }

    pub fn scaled(v: i128, scale: u8) -> Option<Num> {
        let f = groups(scale as usize);
        // The last group is filled up with zeros.
        let up = 10u32.pow((f * 9 - scale as usize) as u32);
        let (mut w, mut rest, mut carry) = ([0u32; 16], v.unsigned_abs(), 0u64);
        for x in w.iter_mut().rev() {
            let t = (rest % u128::from(BASE)) as u64 * u64::from(up) + carry;
            rest /= u128::from(BASE);
            (*x, carry) = ((t % BASE) as u32, t / BASE);
        }
        Num::made(v < 0, &w[..w.len() - f], &w[w.len() - f..], scale as usize)
    }

    /// The number, in its one form.
    pub fn value(self) -> Value {
        let mut m = 0u128;
        let w = self.all();
        let last = 9 * groups(self.frac as usize) - self.frac as usize;
        for (i, x) in w.iter().enumerate() {
            let (by, x) = if i + 1 == w.len() { (10u128.pow(9 - last as u32), x / 10u32.pow(last as u32)) } else { (u128::from(BASE), *x) };
            match m.checked_mul(by).and_then(|m| m.checked_add(u128::from(x))) {
                Some(n) if n < i128::MAX as u128 => m = n,
                _ => return Value::Big(Box::new(self)),
            }
        }
        Value::Dec(if self.neg { -(m as i128) } else { m as i128 }, self.frac)
    }

    /// "-12.50", as many digits as there are; those too many behind the
    /// point are cut off. None: no number, or too large.
    pub fn parse(t: &str) -> Option<Num> {
        let (neg, t) = match t.as_bytes().first()? {
            b'-' => (true, &t[1..]),
            b'+' => (false, &t[1..]),
            _ => (false, t),
        };
        let (i, f) = t.split_once('.').unwrap_or((t, ""));
        if i.is_empty() && f.is_empty() || !i.bytes().chain(f.bytes()).all(|b| b.is_ascii_digit()) {
            return None;
        }
        let i = i.trim_start_matches('0');
        let read = |b: &[u8]| b.iter().fold(0u32, |s, x| s * 10 + u32::from(x - b'0'));
        let int: Vec<u32> = i.as_bytes().rchunks(9).rev().map(read).collect();
        let behind: Vec<u32> = f.as_bytes().chunks(9).take(GROUPS).map(|c| read(c) * 10u32.pow(9 - c.len() as u32)).collect();
        Num::made(neg, &int, &behind, f.len())
    }

    pub fn text(&self) -> String {
        let int: String = self.int().iter().map(|x| format!("{:09}", x)).collect();
        let int = int.trim_start_matches('0');
        let mut t = format!("{}{}", if self.neg { "-" } else { "" }, if int.is_empty() { "0" } else { int });
        if self.frac > 0 {
            let f: String = self.behind().iter().map(|x| format!("{:09}", x)).collect();
            t.push('.');
            t.push_str(&f[..self.frac as usize]);
        }
        t
    }

    pub fn places(&self) -> u8 {
        self.frac
    }

    /// Without zeros at the end behind the point.
    pub fn short(&self) -> Num {
        let t = self.text();
        let zeros = if self.frac > 0 { t.len() - t.trim_end_matches('0').len() } else { 0 };
        self.round(i32::from(self.frac) - zeros as i32, true).unwrap_or(*self)
    }

    pub fn negative(&self) -> bool {
        self.neg
    }

    pub fn is_zero(&self) -> bool {
        self.w.iter().all(|x| *x == 0)
    }

    pub fn minus(mut self) -> Num {
        self.neg = !self.neg && !self.is_zero();
        self
    }

    pub fn abs(mut self) -> Num {
        self.neg = false;
        self
    }

    /// More than a type of so many digits, `scale` of them behind the point,
    /// holds?
    pub fn past(&self, precision: u8, scale: u8) -> bool {
        self.whole_digits() > precision.saturating_sub(scale) as usize
    }

    fn size(&self, o: &Num) -> Ordering {
        // (What is not there is 0.)
        self.int.cmp(&o.int).then_with(|| self.w.cmp(&o.w))
    }

    pub fn compare(&self, o: &Num) -> Ordering {
        match (self.neg, o.neg) {
            (false, false) => self.size(o),
            (true, true) => o.size(self),
            (a, _) => if a { Ordering::Less } else { Ordering::Greater },
        }
    }

    pub fn plus(&self, o: &Num) -> Option<Num> {
        let mut int = self.int.max(o.int) as usize;
        let same = self.neg == o.neg;
        if same && int > 0 {
            // (A group more where a carry may need one.)
            let top = |n: &Num| if n.int as usize == int { n.w[0] } else { 0 };
            int += usize::from(u64::from(top(self)) + u64::from(top(o)) > BASE - 2);
        }
        let frac = fit(int, groups(self.frac.max(o.frac) as usize))?;
        let lay = |n: &Num| {
            let mut out = vec![0u32; int + frac];
            for (i, x) in n.int().iter().enumerate() {
                out[int - n.int as usize + i] = *x;
            }
            for (i, x) in n.behind().iter().take(frac).enumerate() {
                out[int + i] = *x;
            }
            out
        };
        let (mut a, mut b, mut neg) = (lay(self), lay(o), self.neg);
        if same {
            let mut carry = 0;
            for (x, y) in a.iter_mut().zip(&b).rev() {
                let t = *x + y + carry;
                (*x, carry) = if t >= BASE as u32 { (t - BASE as u32, 1) } else { (t, 0) };
            }
            // (No group before the point, and the sum has one.)
            if carry > 0 {
                a.insert(0, 1);
                int += 1;
            }
        } else {
            if order(&a, &b).is_lt() {
                std::mem::swap(&mut a, &mut b);
                neg = o.neg;
            }
            take_off(&mut a, &b);
        }
        Num::made(neg, &a[..int], &a[int..], self.frac.max(o.frac) as usize)
    }

    pub fn times(&self, o: &Num) -> Option<Num> {
        let (fa, fb) = (groups(self.frac as usize), groups(o.frac as usize));
        let int = groups(self.whole_digits() + o.whole_digits());
        let frac = fit(int, fa + fb)?;
        // MySQL leaves groups out before it multiplies.
        let cut = fa + fb - frac;
        let (mut ca, mut cb) = (cut / 2, cut - cut / 2);
        if fa > fb {
            std::mem::swap(&mut ca, &mut cb);
        }
        let less = |n: &Num, c: usize| n.all()[..n.all().len().saturating_sub(c)].to_vec();
        let mut p = times(&less(self, ca), &less(o, cb));
        while p.len() < frac {
            p.insert(0, 0);
        }
        let at = p.len() - frac;
        // (31 digits count from here on, and what is in their groups.)
        Num::made(self.neg != o.neg, &p[..at], &p[at..], (self.frac as usize + o.frac as usize).min(36))
    }

    /// None: too large. (By 0: the caller asks first.) The quotient has the
    /// digits of both and four more, up to the end of a group.
    pub fn over(&self, o: &Num) -> Option<Num> {
        let (fa, fb) = (groups(self.frac as usize) * 9, groups(o.frac as usize) * 9);
        let more = usize::from(crate::rare::div()).saturating_sub(fa - self.frac as usize + fb - o.frac as usize);
        let frac = groups(fa + fb + more);
        // a / 10^fa over b / 10^fb, in groups.
        let mut a = self.all().to_vec();
        let up = frac as i32 + fb as i32 / 9 - fa as i32 / 9;
        a.resize((a.len() as i32 + up) as usize, 0);
        let (q, _) = divided(&a, o.all());
        let mut q = strip(&q).to_vec();
        while q.len() < frac {
            q.insert(0, 0);
        }
        let at = q.len() - frac;
        Num::made(self.neg != o.neg, &q[..at], &q[at..], frac * 9)
    }

    /// The remainder, with the sign of the left side.
    pub fn rest(&self, o: &Num) -> Option<Num> {
        let frac = groups(self.frac.max(o.frac) as usize);
        let lay = |n: &Num| {
            let mut a = n.all().to_vec();
            a.resize(n.int as usize + frac, 0);
            a
        };
        let (_, mut r) = divided(&lay(self), &lay(o));
        while r.len() < frac {
            r.insert(0, 0);
        }
        let at = r.len() - frac;
        Num::made(self.neg, &r[..at], &r[at..], self.frac.max(o.frac) as usize)
    }

    /// `places` digits behind the point (before it, if negative): cut off, or
    /// rounded half away from zero. None: too large.
    pub fn round(&self, places: i32, cut: bool) -> Option<Num> {
        let t = self.abs().text();
        let (i, f) = t.split_once('.').unwrap_or((&t, ""));
        if places >= f.len() as i32 {
            // (As many of the digits asked for as there is room for.)
            return Num::made(self.neg, self.int(), &[self.behind(), &[0; GROUPS]].concat(), places as usize);
        }
        let keep = i.len() as i32 + places;
        let digits: Vec<u8> = i.bytes().chain(f.bytes()).collect();
        let mut out: Vec<u8> = digits.iter().take(keep.max(0) as usize).copied().collect();
        if !cut && keep >= 0 && digits[keep as usize] >= b'5' {
            match out.iter().rposition(|d| *d != b'9') {
                Some(at) => {
                    out[at] += 1;
                    out[at + 1..].fill(b'0');
                }
                None => {
                    out.fill(b'0');
                    out.insert(0, b'1');
                }
            }
        }
        let mut out = String::from_utf8(out).ok()?;
        if places < 0 {
            out.push_str(&"0".repeat(-places as usize));
        } else {
            out.insert(out.len() - places as usize, '.');
        }
        let n = Num::parse(&format!("0{}", out))?;
        Some(if self.neg { n.minus() } else { n })
    }

    /// The nearest whole number that an i128 has.
    pub fn to_i128(self) -> i128 {
        let end = if self.neg { i128::MIN } else { i128::MAX };
        match self.round(0, false).map(Num::value) {
            Some(Value::Dec(v, 0)) => v,
            _ => end,
        }
    }

    pub fn to_f64(self) -> f64 {
        self.text().parse().unwrap_or(0.0)
    }

    /// As its bytes sort, for numbers with the same digits behind the point.
    pub fn key(&self) -> [u8; 32] {
        let digits = self.text().replace(['-', '.'], "");
        let mut out = [0; 32];
        for (i, c) in digits.as_bytes().rchunks(9).enumerate().take(8) {
            let x = c.iter().fold(0u32, |s, x| s * 10 + u32::from(x - b'0'));
            out[28 - 4 * i..32 - 4 * i].copy_from_slice(&if self.neg { !x } else { x }.to_be_bytes());
        }
        if self.neg {
            out[..32 - 4 * digits.len().div_ceil(9).min(8)].fill(0xff);
        }
        out
    }

    /// In a row: sign and digits behind the point, groups before it, then all
    /// groups.
    pub fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[self.frac | if self.neg { 128 } else { 0 }, self.int]);
        self.all().iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
    }

    /// The bytes `write` made with these first two.
    pub fn len(head: [u8; 2]) -> Option<usize> {
        let n = head[1] as usize + groups((head[0] & 127) as usize);
        (n <= GROUPS).then_some(n * 4)
    }

    pub fn read(head: [u8; 2], b: &[u8]) -> Option<Num> {
        if Num::len(head)? != b.len() {
            return None;
        }
        let w: Vec<u32> = b.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
        if w.iter().any(|x| u64::from(*x) >= BASE) {
            return None;
        }
        Num::made(head[0] & 128 != 0, &w[..head[1] as usize], &w[head[1] as usize..], (head[0] & 127) as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(t: &str) -> Num {
        Num::parse(t).unwrap_or_else(|| panic!("{}", t))
    }

    const MOST: &str = "99999999999999999999999999999999999999999999999999999999999999999";

    /// Each of these answers is MySQL 8.0's.
    #[test]
    fn as_mysql_works_them_out() {
        let t = |x: Option<Num>, places: i32| x.map_or("1690".into(), |x| x.round(places, false).unwrap().text());
        assert_eq!(t(n(MOST).plus(&n("1")), 0), format!("1{}", "0".repeat(65)));
        assert_eq!(t(n(MOST).times(&n("1000000000000000")), 0), format!("{}{}", MOST, "0".repeat(15)));
        assert_eq!(t(n(MOST).times(&n("1000000000000000000")), 0), "1690");
        assert_eq!(t(n(MOST).over(&n("3")), 4), format!("{}.0000", "3".repeat(65)));
        assert_eq!(t(n("99999999999999999999999999999999999.999999999999999999999999999999").over(&n("3.000000000000000000000000000007")), 30), "33333333333333333333333333333255555.555555555555555555555555737037");
        assert_eq!(t(n(MOST).rest(&n("7.3")), 1), "1.7");
        assert_eq!(t(n("12345678901234567890123456789012345678901234567890").rest(&n("1.000000000000000000000000000007")), 30), "0.135802477518518513851851851387");
        let sq = n("0.12345678901234567890").times(&n("0.12345678901234567890")).unwrap();
        assert_eq!(t(sq.times(&n("1000000000000000000000000000000")), 30), "15241578753238836750190519987.501905000000000000000000000000");
        let third = |a: &str| n("1").over(&n(a)).unwrap();
        let p = third("3").times(&third("7")).unwrap().times(&third("11")).unwrap().times(&third("13")).unwrap();
        assert_eq!(t(p.times(&n("1000000000000000000000")), 16), "333000323343323436.5634362397602400");
        assert_eq!(t(Some(n("99999999999999999999999999999999999.999999999999999999999999999999")), 29), format!("1{}.{}", "0".repeat(35), "0".repeat(29)));
        assert_eq!(n(MOST).round(-3, true).unwrap().text(), format!("{}000", "9".repeat(62)));
        assert!(Num::parse(&"9".repeat(82)).is_none());
        assert_eq!(n(&format!("1.{}", "123456789".repeat(10))).text(), format!("1.{}", "123456789".repeat(8)));
    }

    /// Against i128, where that holds the answers.
    #[test]
    fn as_small_numbers_do() {
        let mut x = 88172645463325252u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..20_000 {
            let mut one = || {
                let v = i128::from(next() >> (next() % 60)) * if next() % 2 == 0 { 1 } else { -1 };
                (v, (next() % 12) as u8)
            };
            let ((a, s), (b, u)) = (one(), one());
            let (x, y) = (Num::scaled(a, s).unwrap(), Num::scaled(b, u).unwrap());
            assert_eq!(x.value(), Value::Dec(a, s));
            assert_eq!(Num::parse(&x.text()), Some(x));
            let m = s.max(u);
            let up = |v: i128, s: u8| v * 10i128.pow((m - s) as u32);
            let (p, q) = (up(a, s), up(b, u));
            assert_eq!(x.plus(&y).unwrap().value(), Value::Dec(p + q, m), "{:?} {:?}", x, y);
            assert_eq!(x.plus(&y.minus()).unwrap().value(), Value::Dec(p - q, m), "{:?} {:?}", x, y);
            assert_eq!(x.compare(&y), p.cmp(&q));
            if let Some(t) = a.checked_mul(b) {
                assert_eq!(x.times(&y).unwrap().value(), Value::Dec(t, s + u), "{:?} {:?}", x, y);
            }
            if b != 0 {
                assert_eq!(x.rest(&y).unwrap().value(), Value::Dec(p % q, m), "{:?} {:?}", x, y);
                let t = x.over(&y).unwrap();
                // t * y is x but for less than the last digit of t.
                if let (Value::Dec(v, f), Some(k)) = (t.value(), 10i128.checked_pow(t.places() as u32)) {
                    if let Some(want) = p.checked_mul(k) {
                        assert_eq!((v, f), (want / q, t.places()));
                    }
                }
            }
            let mut row = Vec::new();
            x.write(&mut row);
            assert_eq!(Num::read([row[0], row[1]], &row[2..]), Some(x));
            let (c, d) = (Num::scaled(p, m).unwrap(), Num::scaled(q, m).unwrap());
            if c.negative() == d.negative() {
                assert_eq!(c.key().cmp(&d.key()), p.cmp(&q));
            }
        }
    }
}
