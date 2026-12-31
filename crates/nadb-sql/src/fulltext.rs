//! InnoDB default-parser word rules for utf8mb4_0900_ai_ci (doc 19).
//! The measured character set and the collation form are both part of the key.

use crate::collate::Coll;
use std::collections::{BTreeMap, BTreeSet};

pub const VERSION: u8 = 1;
const WORD: &[u8; 8192] = include_bytes!("weights/fulltext-v1.bin");

fn parts(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| {
        let n = c as usize;
        n >= 65536 || WORD[n / 8] & (1 << (n % 8)) == 0
    })
    .filter(|w| !w.is_empty())
}

// The default list from INNODB_FT_DEFAULT_STOPWORD, omitting words shorter
// than three characters. Case folds here, but an accent still matters.
fn stop(w: &str) -> bool {
    const STOP: &[&str] = &[
        "about", "are", "com", "for", "from", "how", "that", "the", "this", "was",
        "what", "when", "where", "who", "will", "with", "und", "www",
    ];
    matches!(w.len(), 3..=5) && STOP.iter().any(|s| w.eq_ignore_ascii_case(s))
}

/// InnoDB collects distinct words within a document before consulting its
/// stoplist. The first spelling wins, including for "the thé" vs "thé the".
pub fn stored(text: &str) -> impl Iterator<Item = String> {
    let mut words = BTreeMap::new();
    for w in parts(text).filter(|w| (3..=84).contains(&w.chars().count())) {
        words.entry(Coll::Ai.form(w)).or_insert_with(|| !stop(w));
    }
    words.into_iter().filter_map(|(w, keep)| keep.then_some(w))
}

/// Optional terms in Boolean mode. The prefix, if any, applies to one word.
#[derive(Debug, Default)]
pub struct Search {
    pub exact: BTreeSet<String>,
    pub prefix: Option<String>,
}

impl Search {
    pub fn parse(input: &str) -> Result<Self, String> {
        let text = input.split('\0').next().unwrap().trim_end_matches(|c: char| c.is_ascii_whitespace());
        let stem = text.strip_suffix('*');
        let rest = stem.unwrap_or(text);
        if text == "*" || text.contains("**") {
            return Err("You have an error in your SQL syntax in the full-text search".into());
        }
        if rest.contains(['*', '+', '-', '~', '@', '<', '>', '(', ')', '"']) {
            return Err("This full-text Boolean operator is not supported yet".into());
        }
        let mut words = rest.split_ascii_whitespace().flat_map(|unit| {
            // A space starts a fresh term. Punctuation continues this one:
            // "foo.b*" prefixes foo, while "foo b*" prefixes b.
            parts(unit).enumerate().filter_map(|(i, w)| (i == 0 || w.chars().count() >= 3).then_some(w))
        }).collect::<Vec<_>>();
        let prefix = if stem.is_some() { words.pop().map(|w| Coll::Ai.form_start(w)) } else { None };
        let exact = words.into_iter().map(|w| Coll::Ai.form(w)).collect();
        Ok(Self { exact, prefix })
    }

    pub fn matches(&self, text: &str) -> bool {
        stored(text).any(|w| self.exact.contains(&w) || self.prefix.as_ref().is_some_and(|p| w.starts_with(p)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_characters_and_raw_lengths() {
        assert_eq!(WORD.iter().map(|x| x.count_ones()).sum::<u32>(), 48109);
        let text = "ab a\u{301}b foo².Ⅷbar\u{371}baz\u{10400}qqq😀zzz";
        assert_eq!(parts(text).collect::<Vec<_>>(), ["ab", "a\u{301}b", "foo²", "Ⅷbar", "baz", "qqq", "zzz"]);
        assert_eq!(stored(text).count(), 6);
        assert!(Search::parse("ab").unwrap().matches(text));
        for len in [2, 3, 84, 85] {
            assert_eq!(stored(&"数".repeat(len)).count(), usize::from((3..=84).contains(&len)));
        }
    }

    #[test]
    fn stopwords_apply_only_on_storage() {
        let q = Search::parse("the from").unwrap();
        assert!(!q.matches("THE FROM"));
        assert!(q.matches("thé"));
        assert!(q.matches("fröm"));
        assert!(!q.matches("the.thé:last ab/foo the"));
        assert!(q.matches("thé the"));
        assert_eq!(stored("node nodes NODE").count(), 2);
    }

    #[test]
    fn last_retained_part_is_the_prefix() {
        let texts = ["node", "nodes", "json", "foo", "food", "bar", "barrel", "a\u{301}b"];
        let hits = |s| {
            let q = Search::parse(s).unwrap();
            texts.iter().copied().filter(|t| q.matches(t)).collect::<Vec<_>>()
        };
        assert_eq!(hits("node.js*"), ["node", "nodes"]);
        assert_eq!(hits("foo.b*"), ["foo", "food"]);
        assert_eq!(hits("bar.foo.b*"), ["foo", "food", "bar"]);
        assert_eq!(hits("foo b*"), ["foo", "bar", "barrel"]);
        assert_eq!(hits("ab.test"), ["a\u{301}b"]);
        assert_eq!(hits("foo\0bar"), ["foo"]);
        assert_eq!(hits("no *"), hits("no*"));
        assert!(hits("").is_empty());
    }

    #[test]
    fn refuse_operators_instead_of_ignoring_them() {
        for s in ["*", "last**"] {
            assert!(Search::parse(s).unwrap_err().starts_with("You have an error in your SQL syntax"));
        }
        for s in ["*last", "foo* bar", "+foo", "-bar", "~foo", "@3", ">foo", "<foo", "(foo)", "\"foo bar\""] {
            assert!(Search::parse(s).unwrap_err().contains("not supported"));
        }
    }
}
