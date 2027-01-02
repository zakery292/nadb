//! Words looked for in the text of a statement, whatever the case of their
//! letters. Each statement is asked for a dozen of them before it runs, and a
//! text of some kilobytes was gone through letter by letter for each.

/// From the letter that is the rarest in statements to the one that is the
/// most common; what is not here is more common than all.
const RARE: &[u8] = b"zqjxkwvybgphfmuc@dolsnriat_e";

/// Where `word` (ASCII, not empty) stands in `text`.
pub fn at<'a>(text: &'a [u8], word: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    // (Only the places of its rarest letter are looked at.)
    let rank = |b: u8| RARE.iter().position(|r| *r == b.to_ascii_lowercase()).unwrap_or(RARE.len());
    let k = (0..word.len()).min_by_key(|i| rank(word[*i])).unwrap_or(0);
    let b = word.get(k).copied().unwrap_or(0);
    let most = if word.is_empty() { 0 } else { (text.len() + 1).saturating_sub(word.len()) };
    memchr::memchr2_iter(b.to_ascii_lowercase(), b.to_ascii_uppercase(), text.get(k..k + most).unwrap_or(&[])).filter(move |i| text[*i..*i + word.len()].eq_ignore_ascii_case(word))
}

pub fn has(text: &[u8], word: &[u8]) -> bool {
    at(text, word).next().is_some()
}

/// Up to 16 words of two letters and more, looked for in one pass.
pub struct Words {
    of: &'static [&'static str],
    /// For each letter, the words that have it first, and second.
    first: [u16; 256],
    second: [u16; 256],
}

impl Words {
    pub fn new(of: &'static [&'static str]) -> Words {
        assert!(of.len() <= 16 && of.iter().all(|w| w.len() > 1));
        let (mut first, mut second) = ([0; 256], [0; 256]);
        for (i, w) in of.iter().map(|w| w.as_bytes()).enumerate() {
            for b in [w[0].to_ascii_lowercase(), w[0].to_ascii_uppercase()] {
                first[usize::from(b)] |= 1 << i;
            }
            for b in [w[1].to_ascii_lowercase(), w[1].to_ascii_uppercase()] {
                second[usize::from(b)] |= 1 << i;
            }
        }
        Words { of, first, second }
    }

    #[cfg(test)]
    pub fn any(&self, text: &[u8]) -> bool {
        self.any_but(text, |_, _| false)
    }

    /// `not`: is this word, with this letter behind it, none after all?
    pub fn any_but(&self, text: &[u8], not: impl Fn(&str, Option<u8>) -> bool) -> bool {
        text.windows(2).enumerate().any(|(i, w)| {
            let mut may = self.first[usize::from(w[0])] & self.second[usize::from(w[1])];
            while may != 0 {
                let w = self.of[may.trailing_zeros() as usize];
                if text[i..].get(..w.len()).is_some_and(|x| x.eq_ignore_ascii_case(w.as_bytes())) && !not(w, text.get(i + w.len()).copied()) {
                    return true;
                }
                may &= may - 1;
            }
            false
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the plain look at every place, in texts made of few letters.
    #[test]
    fn it_finds_what_a_look_at_every_place_finds() {
        static OF: [&str; 6] = ["@@", "ab", "aba", "user", "_lock", "b_a"];
        let (words, mut seed, mut found) = (Words::new(&OF), 7u64, [0, 0]);
        for _ in 0..200_000 {
            let mut next = || {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) as usize
            };
            let n = next() % 12;
            let text: Vec<u8> = (0..n).map(|_| b"aAbB_@ user_LOCK\xff"[next() % 17]).collect();
            let plain = |w: &str| text.windows(w.len()).enumerate().filter(|(_, x)| x.eq_ignore_ascii_case(w.as_bytes())).map(|(i, _)| i).collect::<Vec<_>>();
            for w in OF {
                assert_eq!(at(&text, w.as_bytes()).collect::<Vec<_>>(), plain(w), "{w} in {text:?}");
            }
            let any = OF.iter().any(|w| !plain(w).is_empty());
            assert_eq!(words.any(&text), any, "{text:?}");
            found[usize::from(any)] += 1;
        }
        assert!(found[0] > 10_000 && found[1] > 10_000, "{found:?}");
        assert!(!has(b"abc", b"") && !has(b"", b"a") && !has(b"ab", b"abc") && has(b"abc", b"ABC"));
    }
}
