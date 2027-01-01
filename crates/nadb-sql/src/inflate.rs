//! Reading a zlib stream (RFC 1950 and 1951), for UNCOMPRESS.

struct Bits<'a> {
    b: &'a [u8],
    at: usize,
    held: u32,
    n: u32,
}

impl Bits<'_> {
    fn take(&mut self, n: u32) -> Option<u32> {
        while self.n < n {
            self.held |= u32::from(*self.b.get(self.at)?) << self.n;
            (self.at, self.n) = (self.at + 1, self.n + 8);
        }
        let v = self.held & ((1u32 << n) - 1);
        (self.held, self.n) = (self.held >> n, self.n - n);
        Some(v)
    }
}

/// A Huffman code: how many codes of each length, and their symbols in order.
struct Code {
    count: [u16; 16],
    symbols: Vec<u16>,
}

impl Code {
    fn new(lengths: &[u8]) -> Option<Code> {
        let mut count = [0u16; 16];
        lengths.iter().for_each(|&l| count[l as usize] += 1);
        count[0] = 0;
        let mut left = 1i32;
        for c in &count[1..] {
            left = left * 2 - i32::from(*c);
            if left < 0 {
                return None;
            }
        }
        let mut symbols: Vec<u16> = (0..lengths.len() as u16).filter(|&i| lengths[i as usize] > 0).collect();
        symbols.sort_by_key(|&i| lengths[i as usize]);
        Some(Code { count, symbols })
    }
    fn read(&self, b: &mut Bits) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for c in &self.count[1..] {
            code |= b.take(1)? as i32;
            let c = i32::from(*c);
            if code - c < first {
                return self.symbols.get((index + code - first) as usize).copied();
            }
            index += c;
            first = (first + c) << 1;
            code <<= 1;
        }
        None
    }
}

const LENGTHS: [(u16, u32); 29] = [
    (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (10, 0), (11, 1), (13, 1), (15, 1), (17, 1), (19, 2), (23, 2), (27, 2), (31, 2), (35, 3), (43, 3), (51, 3), (59, 3), (67, 4), (83, 4), (99, 4), (115, 4), (131, 5), (163, 5), (195, 5),
    (227, 5), (258, 0),
];

/// The data in a zlib stream; None where it is none, or longer than `most`.
pub fn zlib(b: &[u8], most: usize, full: &mut bool) -> Option<Vec<u8>> {
    let (head, body) = b.split_at_checked(2)?;
    if head[0] & 15 != 8 || head[0] >> 4 > 7 || (u32::from(head[0]) << 8 | u32::from(head[1])) % 31 != 0 || head[1] & 32 != 0 {
        return None;
    }
    let mut r = Bits { b: body, at: 0, held: 0, n: 0 };
    // (No growth by doubling: the caller has room for `most`, no more.)
    let mut out: Vec<u8> = Vec::with_capacity(most);
    loop {
        let last = r.take(1)? == 1;
        let (lit, dist) = match r.take(2)? {
            0 => {
                (r.held, r.n) = (0, 0);
                let h = body.get(r.at..r.at + 4)?;
                let n = usize::from(u16::from_le_bytes([h[0], h[1]]));
                if u16::from_le_bytes([h[2], h[3]]) != !(n as u16) {
                    return None;
                }
                if out.len() + n > most {
                    *full = true;
                    return None;
                }
                out.extend(body.get(r.at + 4..r.at + 4 + n)?);
                r.at += 4 + n;
                if last {
                    break;
                }
                continue;
            }
            1 => {
                let l: Vec<u8> = (0..288).map(|i| match i { 0..=143 => 8, 144..=255 => 9, 256..=279 => 7, _ => 8 }).collect();
                (Code::new(&l)?, Code::new(&[5; 30])?)
            }
            2 => {
                let (nl, nd, nc) = (r.take(5)? as usize + 257, r.take(5)? as usize + 1, r.take(4)? as usize + 4);
                let mut l = [0u8; 19];
                for i in [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15].into_iter().take(nc) {
                    l[i] = r.take(3)? as u8;
                }
                let code = Code::new(&l)?;
                let mut l: Vec<u8> = Vec::new();
                while l.len() < nl + nd {
                    let (v, n) = match code.read(&mut r)? {
                        16 => (*l.last()?, 3 + r.take(2)?),
                        17 => (0, 3 + r.take(3)?),
                        18 => (0, 11 + r.take(7)?),
                        v => (v as u8, 1),
                    };
                    l.extend(std::iter::repeat_n(v, n as usize));
                }
                if l.len() > nl + nd {
                    return None;
                }
                (Code::new(&l[..nl])?, Code::new(&l[nl..])?)
            }
            _ => return None,
        };
        loop {
            match lit.read(&mut r)? {
                256 => break,
                v @ 0..=255 if out.len() < most => out.push(v as u8),
                0..=255 => {
                    *full = true;
                    return None;
                }
                v => {
                    let (base, more) = *LENGTHS.get(usize::from(v) - 257)?;
                    let n = usize::from(base) + r.take(more)? as usize;
                    let d = u32::from(dist.read(&mut r)?);
                    let more = (d / 2).saturating_sub(1);
                    let d = if d < 4 { d + 1 } else { ((2 + d % 2) << more) + 1 + r.take(more)? } as usize;
                    if d > out.len() {
                        return None;
                    }
                    if out.len() + n > most {
                        *full = true;
                        return None;
                    }
                    // (A copy may reach into itself: what is there repeats.)
                    let (from, end) = (out.len() - d, out.len() + n);
                    while out.len() < end {
                        let k = (out.len() - from).min(end - out.len());
                        out.extend_from_within(from..from + k);
                    }
                }
            }
        }
        if last {
            break;
        }
    }
    // (Adler-32 of the data, after the last whole byte.)
    let at = r.at - (r.n / 8) as usize;
    let sum = u32::from_be_bytes(body.get(at..at + 4)?.try_into().ok()?);
    let (mut x, mut y) = (1u32, 0u32);
    // (5,552 bytes: the most before a u32 may overflow.)
    for part in out.chunks(5552) {
        for v in part {
            x += u32::from(*v);
            y += x;
        }
        (x, y) = (x % 65_521, y % 65_521);
    }
    (sum == y << 16 | x).then_some(out)
}
