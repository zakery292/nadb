//! AES (FIPS 197) for AES_ENCRYPT and AES_DECRYPT: keys folded as MySQL
//! folds them, ECB or CBC, PKCS #7 padding.

use std::sync::OnceLock;

/// The values of `block_encryption_mode` nadb takes, by the number a
/// session carries (session::cipher_bits).
pub const MODES: [&str; 6] = ["aes-128-ecb", "aes-192-ecb", "aes-256-ecb", "aes-128-cbc", "aes-192-cbc", "aes-256-cbc"];

/// The initialization vector of a mode that has one is this long.
pub const IV: usize = 16;

pub fn has_iv(mode: u8) -> bool {
    mode >= 3
}

fn key_len(mode: u8) -> usize {
    16 + 8 * usize::from(mode % 3)
}

fn double(x: u8) -> u8 {
    x << 1 ^ if x & 0x80 != 0 { 0x1b } else { 0 }
}

fn times(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        a = double(a);
        b >>= 1;
    }
    r
}

/// The substitution box and its inverse.
fn boxes() -> &'static ([u8; 256], [u8; 256]) {
    static B: OnceLock<([u8; 256], [u8; 256])> = OnceLock::new();
    B.get_or_init(|| {
        let (mut s, mut inv) = ([0u8; 256], [0u8; 256]);
        // p runs through all values but 0, q is its inverse.
        let (mut p, mut q) = (1u8, 1u8);
        loop {
            p ^= double(p);
            q ^= q << 1;
            q ^= q << 2;
            q ^= q << 4;
            if q & 0x80 != 0 {
                q ^= 0x09;
            }
            s[p as usize] = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
            if p == 1 {
                break;
            }
        }
        s[0] = 0x63;
        for (i, &v) in s.iter().enumerate() {
            inv[v as usize] = i as u8;
        }
        (s, inv)
    })
}

struct Aes {
    /// The round keys, 16 bytes each.
    keys: Vec<[u8; 16]>,
}

impl Aes {
    /// MySQL's key: its bytes laid over each other in the key's length.
    fn new(key: &[u8], len: usize) -> Aes {
        let s = &boxes().0;
        let mut w = vec![0u8; len];
        for (i, b) in key.iter().enumerate() {
            w[i % len] ^= b;
        }
        let rounds = len / 4 + 6;
        let mut r = 1u8;
        while w.len() < 16 * (rounds + 1) {
            let at = w.len();
            let mut t: [u8; 4] = w[at - 4..].try_into().expect("four");
            if at % len == 0 {
                t = [s[t[1] as usize] ^ r, s[t[2] as usize], s[t[3] as usize], s[t[0] as usize]];
                r = double(r);
            } else if len == 32 && at % len == 16 {
                t = t.map(|b| s[b as usize]);
            }
            for (i, b) in t.iter().enumerate() {
                w.push(w[at - len + i] ^ b);
            }
        }
        Aes { keys: w.chunks(16).take(rounds + 1).map(|c| c.try_into().expect("sixteen")).collect() }
    }

    fn encrypt(&self, b: &mut [u8; 16]) {
        let s = &boxes().0;
        let last = self.keys.len() - 1;
        xor(b, &self.keys[0]);
        for (n, k) in self.keys.iter().enumerate().skip(1) {
            let was = *b;
            for (i, x) in b.iter_mut().enumerate() {
                *x = s[was[(i + 4 * (i % 4)) % 16] as usize];
            }
            if n != last {
                for c in b.chunks_mut(4) {
                    let all = c[0] ^ c[1] ^ c[2] ^ c[3];
                    let first = c[0];
                    for i in 0..4 {
                        let next = if i == 3 { first } else { c[i + 1] };
                        c[i] ^= all ^ double(c[i] ^ next);
                    }
                }
            }
            xor(b, k);
        }
    }

    fn decrypt(&self, b: &mut [u8; 16]) {
        let inv = &boxes().1;
        let last = self.keys.len() - 1;
        for (n, k) in self.keys.iter().enumerate().skip(1).rev() {
            xor(b, k);
            if n != last {
                for c in b.chunks_mut(4) {
                    let was: [u8; 4] = (&*c).try_into().expect("four");
                    for i in 0..4 {
                        c[i] = times(was[i], 14) ^ times(was[(i + 1) % 4], 11) ^ times(was[(i + 2) % 4], 13) ^ times(was[(i + 3) % 4], 9);
                    }
                }
            }
            let was = *b;
            for (i, x) in was.iter().enumerate() {
                b[(i + 4 * (i % 4)) % 16] = inv[*x as usize];
            }
        }
        xor(b, &self.keys[0]);
    }
}

fn xor(a: &mut [u8; 16], b: &[u8; 16]) {
    a.iter_mut().zip(b).for_each(|(x, y)| *x ^= y);
}

/// `iv` is not read by a mode without one.
pub fn encrypt(data: &[u8], key: &[u8], iv: &[u8], mode: u8) -> Vec<u8> {
    let aes = Aes::new(key, key_len(mode));
    let pad = 16 - data.len() % 16;
    let mut out = data.to_vec();
    out.resize(data.len() + pad, pad as u8);
    let mut before: [u8; 16] = if has_iv(mode) { iv[..IV].try_into().expect("checked") } else { [0; 16] };
    for c in out.chunks_mut(16) {
        let mut b: [u8; 16] = (&*c).try_into().expect("whole");
        if has_iv(mode) {
            xor(&mut b, &before);
        }
        aes.encrypt(&mut b);
        c.copy_from_slice(&b);
        before = b;
    }
    out
}

/// None where the length or the padding is wrong.
pub fn decrypt(data: &[u8], key: &[u8], iv: &[u8], mode: u8) -> Option<Vec<u8>> {
    if data.is_empty() || !data.len().is_multiple_of(16) {
        return None;
    }
    let aes = Aes::new(key, key_len(mode));
    let mut out = data.to_vec();
    let mut before: [u8; 16] = if has_iv(mode) { iv[..IV].try_into().expect("checked") } else { [0; 16] };
    for c in out.chunks_mut(16) {
        let read: [u8; 16] = (&*c).try_into().expect("whole");
        let mut b = read;
        aes.decrypt(&mut b);
        if has_iv(mode) {
            xor(&mut b, &before);
        }
        c.copy_from_slice(&b);
        before = read;
    }
    let pad = usize::from(*out.last()?);
    if !(1..=16).contains(&pad) || out[out.len() - pad..].iter().any(|b| usize::from(*b) != pad) {
        return None;
    }
    out.truncate(out.len() - pad);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hashfn::hex;

    /// (Answers of MySQL 8.0.45.)
    #[test]
    fn as_mysql_encrypts() {
        let long: &[u8] = b"a key that is longer than thirty-two bytes!";
        let iv = b"0123456789abcdef";
        for (data, key, mode, want) in [
            (&b"text"[..], &b"mykeystring"[..], 0, "0ed30393b0d2210263cdaf07929ec2dd"),
            (b"", b"k", 0, "932f1b1e9189536b938a6b67666d4031"),
            (b"a", b"", 0, "8e4a3d4beb92d54c7e95f67d41daed59"),
            (b"0123456789abcdef", b"a key that is longer than sixteen bytes", 0, "6b546fb4cd3af9206c665b18e914b6d557b34867c663ec9d3d23eb13ee5443fb"),
            (b"text", long, 1, "8ff14a870c8f60419b37db8544f69342"),
            (b"text", b"mykeystring", 5, "e9ad2470c5f173b97c5b7f6f6eb9eb29"),
            (b"0123456789abcdef", long, 5, "f8502835208011f240bdd37b2ce4c96befa0edcb11b536cd9852e2846e6e69f3"),
            (b"text", b"k", 3, "069fce95b8581cd4600f0869835a84da"),
        ] {
            let got = encrypt(data, key, iv, mode);
            assert_eq!(hex(&got), want);
            assert_eq!(decrypt(&got, key, iv, mode).as_deref(), Some(data));
        }
        for mode in 0..6 {
            for n in 0..50usize {
                let data: Vec<u8> = (0..n).map(|i| (i * 37 + usize::from(mode)) as u8).collect();
                assert_eq!(decrypt(&encrypt(&data, long, iv, mode), long, iv, mode), Some(data));
            }
        }
        assert_eq!(decrypt(&encrypt(b"text", b"k", iv, 0), b"z", iv, 0), None);
        assert_eq!(decrypt(b"abc", b"k", iv, 0), None);
    }
}
