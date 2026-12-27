//! Sums of floating-point numbers that do not depend on the order: kept
//! exactly and rounded once. A sum taken in parts by several threads, or by
//! another node whose table is cut differently, gives the same bits.

/// 32-bit digits of a fixed-point number from 2^-1074 (the smallest f64) up,
/// with room for 2^63 of the largest. Each is an i64, so digits can be added
/// many times before carrying.
const DIGITS: usize = 69;

#[derive(Clone, Debug)]
pub struct FSum {
    /// The sum, while every addition was exact.
    small: f64,
    big: Option<Box<Big>>,
}

#[derive(Clone, Debug)]
struct Big {
    digit: [i64; DIGITS],
    /// Additions since the last carry.
    adds: u32,
    /// Infinities and NaNs, which have no digits.
    odd: Option<f64>,
}

impl FSum {
    pub fn new(x: f64) -> FSum {
        let mut s = FSum { small: x, big: None };
        if !x.is_finite() {
            s.small = 0.0;
            s.grow().add(x);
        }
        s
    }

    pub fn add(&mut self, x: f64) {
        if self.big.is_none() {
            // Two-sum: `lost` is exactly what rounding dropped.
            let a = self.small;
            let s = a + x;
            let b = s - a;
            let lost = (a - (s - b)) + (x - b);
            if lost == 0.0 && s.is_finite() {
                self.small = s;
                return;
            }
        }
        self.grow().add(x);
    }

    fn grow(&mut self) -> &mut Big {
        let small = self.small;
        self.big.get_or_insert_with(|| {
            let mut b = Box::new(Big { digit: [0; DIGITS], adds: 0, odd: None });
            b.add(small);
            b
        })
    }

    pub fn merge(&mut self, other: &FSum) {
        let Some(o) = &other.big else { return self.add(other.small) };
        let b = self.grow();
        let mut o = o.clone();
        o.carry();
        b.carry();
        for (x, y) in b.digit.iter_mut().zip(o.digit) {
            *x += y;
        }
        b.adds = 2;
        if let Some(y) = o.odd {
            b.add(y);
        }
    }

    /// The sum rounded to the nearest f64 (ties to even).
    pub fn value(&self) -> f64 {
        match &self.big {
            None => self.small,
            Some(b) => b.clone().value(),
        }
    }

    /// Bytes held besides the struct itself.
    pub fn extra(&self) -> usize {
        self.big.as_ref().map_or(0, |_| std::mem::size_of::<Big>())
    }
}

impl Big {
    fn add(&mut self, x: f64) {
        if !x.is_finite() {
            self.odd = Some(self.odd.map_or(x, |o| o + x));
            return;
        }
        let bits = x.to_bits();
        let (e, frac) = ((bits >> 52 & 0x7ff) as usize, bits & ((1 << 52) - 1));
        // x = m * 2^(at - 1074)
        let (m, at) = if e == 0 { (frac, 0) } else { (frac | 1 << 52, e - 1) };
        let wide = (m as u128) << (at % 32);
        for i in 0..3 {
            let d = (wide >> (32 * i)) as u32 as i64;
            self.digit[at / 32 + i] += if x < 0.0 { -d } else { d };
        }
        self.adds += 1;
        if self.adds == 1 << 30 {
            self.carry();
        }
    }

    /// Every digit but the last into 0..2^32; the last keeps the sign.
    fn carry(&mut self) {
        let mut c = 0;
        for d in &mut self.digit[..DIGITS - 1] {
            let v = *d + c;
            *d = v & 0xffff_ffff;
            c = v >> 32;
        }
        self.digit[DIGITS - 1] += c;
        self.adds = 1;
    }

    fn value(&mut self) -> f64 {
        if let Some(o) = self.odd {
            return o;
        }
        self.carry();
        let negative = self.digit[DIGITS - 1] < 0;
        if negative {
            self.digit.iter_mut().for_each(|d| *d = -*d);
            self.carry();
        }
        let Some(top) = self.digit.iter().rposition(|d| *d != 0) else { return 0.0 };
        // The top four digits (97 bits or more) and whether anything is
        // below: enough to round right.
        let low = top.saturating_sub(3);
        let mut n = self.digit[low..=top].iter().rev().fold(0u128, |a, d| a << 32 | *d as u128);
        n |= u128::from(self.digit[..low].iter().any(|d| *d != 0));
        // Scale in two steps, each a power of two within range.
        let pow2 = |e: i32| f64::from_bits(((e + 1023) as u64) << 52);
        let e = 32 * low as i32 - 1074;
        let v = n as f64 * pow2(e / 2) * pow2(e - e / 2);
        if negative { -v } else { v }
    }
}

#[cfg(test)]
mod tests {
    use super::FSum;

    fn sum(xs: &[f64]) -> f64 {
        let mut s = FSum::new(xs[0]);
        xs[1..].iter().for_each(|x| s.add(*x));
        s.value()
    }

    #[test]
    fn exact_and_rounded_once() {
        assert_eq!(sum(&[0.1; 10]), 1.0);
        assert_eq!(sum(&[1e308, 1e308, -1e308, -1e308, 3.5]), 3.5);
        assert_eq!(sum(&[1e16, 1.0, -1e16]), 1.0);
        assert_eq!(sum(&[1.0, 2f64.powi(-53)]), 1.0); // a tie goes to even
        assert_eq!(sum(&[1.0, 2f64.powi(-53), 5e-324]), 1.0 + f64::EPSILON); // and just above it
        assert_eq!(sum(&[-1.0, -2f64.powi(-53), -5e-324]), -1.0 - f64::EPSILON);
        assert_eq!(sum(&[5e-324, 1e300, -1e300, 5e-324]), 1e-323);
        assert_eq!(sum(&[f64::MIN_POSITIVE, 1.0, -5e-324, -1.0]), f64::MIN_POSITIVE - 5e-324);
        assert_eq!(sum(&[f64::MAX, f64::MAX, -f64::MAX]), f64::MAX);
        assert_eq!(sum(&[f64::MAX, f64::MAX]), f64::INFINITY);
        assert_eq!(sum(&[1.0, f64::INFINITY]), f64::INFINITY);
        assert!(sum(&[f64::INFINITY, 1.0, f64::NEG_INFINITY]).is_nan());
        assert!(sum(&[-0.0, -0.0]).is_sign_negative());
    }

    #[test]
    fn order_and_parts_do_not_matter() {
        let mut x = 7u64;
        let mut next = || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            x >> 11
        };
        for round in 0..300 {
            // Integers scaled by a power of two: the true sum is known.
            let n = 1 + (next() % 400) as usize;
            let spread = [0, 20, 60][round % 3];
            let ks: Vec<(i128, u32)> = (0..n).map(|_| ((next() as i64 as i128 >> 8) * if next() % 2 == 0 { 1 } else { -1 }, (next() % (spread + 1)) as u32)).collect();
            let mut xs: Vec<f64> = ks.iter().map(|(k, s)| (k << s) as f64 * 2f64.powi(-70)).collect();
            let want = ks.iter().map(|(k, s)| k << s).sum::<i128>() as f64 * 2f64.powi(-70);
            assert_eq!(sum(&xs), want);
            for i in (1..n).rev() {
                xs.swap(i, next() as usize % (i + 1));
            }
            let mut parts: Vec<FSum> = xs.chunks(1 + next() as usize % 50).map(|c| {
                let mut s = FSum::new(c[0]);
                c[1..].iter().for_each(|x| s.add(*x));
                s
            }).collect();
            let mut all = parts.swap_remove(next() as usize % parts.len());
            parts.iter().for_each(|p| all.merge(p));
            assert_eq!(all.value(), want);
        }
    }
}
