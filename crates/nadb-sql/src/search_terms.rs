//! What `AGAINST` asks for, read as InnoDB reads it, and a text's score
//! (doc 19, sections 1 and 4).
//!
//! The query text becomes a list of steps. InnoDB runs each over the sets of
//! rows; every step looks at one row at a time, so here all of them are run
//! for one text. What does not depend on the text (which step goes first,
//! whether one `+` came before another) is settled when the query is read.

use crate::collate::Coll;
use crate::fulltext::{counted, parts, stop};
use std::collections::HashMap;

const SYNTAX: &str = "You have an error in your SQL syntax in the full-text search";

/// InnoDB's limits: words in a phrase, and brackets in a query.
const PHRASE_WORDS: usize = 128;
const BRACKETS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Natural,
    Boolean,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Oper {
    None,
    Exist,
    Ignore,
    Negate,
    Less,
    More,
    /// `+` and `-`, put off to a later pass.
    ExistLater,
    IgnoreLater,
}

#[derive(Debug)]
enum Node {
    Term { word: String, prefix: bool, done: bool },
    Text { words: Vec<String>, near: usize, done: bool },
    Oper(Oper),
    List { nodes: Vec<Node>, oper: Oper },
    Sub { nodes: Vec<Node>, done: bool },
}

/// What one step looks for.
#[derive(Debug)]
enum What {
    Leaf(usize),
    Phrase(usize),
    Sub(Vec<Step>),
}

#[derive(Debug)]
struct Step {
    oper: Oper,
    /// A `+` went before it in these brackets.
    again: bool,
    what: What,
}

/// A word, or all words that begin so, and the key its score counts under.
#[derive(Debug, PartialEq)]
pub struct Leaf {
    pub word: String,
    pub prefix: bool,
    key: usize,
}

#[derive(Debug)]
struct Phrase {
    /// All its words from the first that an index has.
    words: Vec<String>,
    /// Those that an index has, in their order.
    leaves: Vec<usize>,
    /// 0: next to each other. Else within so many words, in any order.
    near: usize,
}

/// `a` and `a*` are one word to the score, as in InnoDB.
#[derive(Debug, Default)]
struct Key {
    leaves: Vec<usize>,
    idf: f64,
}

#[derive(Debug)]
pub struct Search {
    steps: Vec<Step>,
    pub leaves: Vec<Leaf>,
    phrases: Vec<Phrase>,
    /// In the order the query names them: single precision sums differ by it.
    keys: Vec<Key>,
    /// Exact words by their form, when there are many.
    exact: HashMap<String, usize>,
    prefixes: Vec<usize>,
    /// Words without operators: one of them is enough.
    plain: bool,
    /// `<`, `>` or `~` before a prefix: they count for each word it finds.
    kinds: bool,
    scored: bool,
    /// For what is kept from one look at a text to the next.
    id: u64,
}

// ---- Reading the query ----

#[derive(Debug, PartialEq)]
enum Tok<'a> {
    Sign(u8),
    Word(&'a str),
    Number(&'a str),
    Text(&'a str),
}

fn run(s: &str, f: impl Fn(u8) -> bool) -> usize {
    s.bytes().take_while(|&b| f(b)).count()
}

/// The longest token wins, as in InnoDB's scanners: a tab before a word is
/// part of the word.
fn tokens(text: &str, mode: Mode) -> Vec<Tok<'_>> {
    let mut out = Vec::new();
    let mut s = text;
    let sign = |b: u8| mode == Mode::Boolean && b"*()+-<>~@".contains(&b);
    while !s.is_empty() {
        let space = run(s, |b| b == b' ' || b == b'\t');
        let word = run(s, |b| !matches!(b, b'"' | b' ' | b'\n' | b'%') && !sign(b));
        let first = s.as_bytes()[0];
        let n = if space > 0 && space >= word {
            space
        } else if first == b'*' && word <= 1 || sign(first) {
            out.push(Tok::Sign(first));
            1
        } else if word > 0 {
            let w = &s[..word];
            out.push(if mode == Mode::Boolean && w.bytes().all(|b| b.is_ascii_digit()) { Tok::Number(w) } else { Tok::Word(w) });
            word
        } else if let Some(end) = s[1..].find(['"', '\n']).filter(|&e| first == b'"' && s.as_bytes()[1 + e] == b'"') {
            out.push(Tok::Text(&s[1..1 + end]));
            end + 2
        } else {
            1 // (A single quote mark, a line's end or %: passed over.)
        };
        s = &s[n..];
    }
    out
}

struct Reader<'a> {
    toks: std::iter::Peekable<std::vec::IntoIter<Tok<'a>>>,
    brackets: usize,
}

impl Reader<'_> {
    fn sign(&mut self, b: u8) -> bool {
        self.toks.next_if(|t| *t == Tok::Sign(b)).is_some()
    }

    /// None: nothing was written. Some of an empty list: nothing that could
    /// be a word.
    fn list(&mut self, inner: bool) -> Result<Option<Vec<Node>>, String> {
        let mut out: Option<Vec<Node>> = None;
        loop {
            match self.toks.peek() {
                None if !inner => return Ok(out),
                Some(Tok::Sign(b')')) if inner => {
                    self.toks.next();
                    return Ok(out);
                }
                Some(Tok::Sign(b'(')) => {
                    if let Some(n) = self.bracket()? { out.get_or_insert_default().push(n); }
                }
                Some(Tok::Sign(c @ (b'+' | b'-' | b'~' | b'<' | b'>'))) => {
                    let oper = match c {
                        b'+' => Oper::Exist,
                        b'-' => Oper::Ignore,
                        b'~' => Oper::Negate,
                        b'<' => Oper::Less,
                        _ => Oper::More,
                    };
                    self.toks.next();
                    let what = if self.toks.peek() == Some(&Tok::Sign(b'(')) { self.bracket()? } else { self.one()? };
                    let nodes = std::iter::once(Node::Oper(oper)).chain(what).collect();
                    out.get_or_insert_default().push(Node::List { nodes, oper: Oper::None });
                }
                Some(_) => {
                    let n = self.one()?;
                    out.get_or_insert_default().extend(n);
                }
                None => return Err(SYNTAX.into()),
            }
        }
    }

    fn bracket(&mut self) -> Result<Option<Node>, String> {
        self.toks.next();
        self.brackets += 1;
        if self.brackets > BRACKETS {
            return Err(format!("{}: more than {BRACKETS} brackets in one search", crate::fulltext::UNSUPPORTED));
        }
        Ok(self.list(true)?.map(|nodes| Node::Sub { nodes: vec![Node::List { nodes, oper: Oper::None }], done: false }))
    }

    /// A word with its `*`, or a phrase with its distance.
    fn one(&mut self) -> Result<Option<Node>, String> {
        let mut starred = false;
        while self.sign(b'*') { starred = true; } // (Before a word it says nothing.)
        match self.toks.next() {
            Some(Tok::Word(w) | Tok::Number(w)) => {
                let mut words: Vec<Node> = Vec::new();
                for w in parts(w) {
                    let n = w.chars().count();
                    if n <= 84 && (n >= 3 || words.is_empty()) {
                        words.push(Node::Term { word: w.to_string(), prefix: false, done: false });
                    }
                }
                if self.sign(b'*') {
                    if let Some(Node::Term { prefix, .. }) = words.last_mut() { *prefix = true; }
                }
                Ok(if words.len() > 1 { Some(Node::List { nodes: words, oper: Oper::None }) } else { words.pop() })
            }
            Some(Tok::Text(t)) if !starred => {
                let mut near = 0;
                if self.sign(b'@') {
                    let Some(Tok::Number(n)) = self.toks.next() else { return Err(SYNTAX.into()) };
                    near = n.parse().unwrap_or(usize::MAX);
                }
                let mut words: Vec<String> = Vec::new();
                for w in parts(t) {
                    if !words.is_empty() || counted(w) && !stop(w) { words.push(w.to_string()); }
                }
                if t.is_empty() { return Ok(None); }
                Ok(Some(Node::Text { words, near, done: false }))
            }
            _ => Err(SYNTAX.into()),
        }
    }
}

// ---- The order of the steps ----

#[derive(Default)]
struct Builder {
    leaves: Vec<Leaf>,
    phrases: Vec<Phrase>,
    keys: Vec<Key>,
    by_word: HashMap<String, usize>,
    /// A `+` was done in these brackets.
    again: bool,
    kinds: bool,
}

impl Builder {
    fn leaf(&mut self, word: &str, prefix: bool) -> usize {
        let key = *self.by_word.entry(word.to_string()).or_insert_with(|| {
            self.keys.push(Key::default());
            self.keys.len() - 1
        });
        let known = self.keys[key].leaves.iter().copied().find(|&l| self.leaves[l].prefix == prefix);
        known.unwrap_or_else(|| {
            self.leaves.push(Leaf { word: word.to_string(), prefix, key });
            self.keys[key].leaves.push(self.leaves.len() - 1);
            self.leaves.len() - 1
        })
    }

    fn step(&mut self, oper: Oper, node: &mut Node, out: &mut Vec<Step>) -> Result<(), String> {
        let again = self.again;
        let what = match node {
            Node::Term { word, prefix, .. } => What::Leaf({
                self.kinds |= *prefix && matches!(oper, Oper::Negate | Oper::Less | Oper::More);
                self.leaf(&if *prefix { Coll::Ai.form_start(word) } else { Coll::Ai.form(word) }, *prefix)
            }),
            Node::Text { words, near, .. } => {
                let leaves: Vec<usize> = words.iter().filter(|w| counted(w) && !stop(w)).map(|w| self.leaf(&Coll::Ai.form(w), false)).collect();
                if leaves.len() > PHRASE_WORDS {
                    return Err(format!("{}: more than {PHRASE_WORDS} words in a phrase", crate::fulltext::UNSUPPORTED));
                }
                self.phrases.push(Phrase { words: words.iter().map(|w| Coll::Ai.form(w)).collect(), leaves, near: *near });
                What::Phrase(self.phrases.len() - 1)
            }
            Node::Sub { nodes, .. } => {
                self.again = false;
                let mut steps = Vec::new();
                self.visit(Oper::None, nodes, &mut steps)?;
                self.again = again;
                What::Sub(steps)
            }
            Node::Oper(_) | Node::List { .. } => unreachable!("only what can be found"),
        };
        out.push(Step { oper, again, what });
        self.again |= oper == Oper::Exist;
        Ok(())
    }

    /// First all but `+` and `-`, then each `+`, then each `-`. Was one of
    /// them put off to the list around this one?
    fn visit(&mut self, mut oper: Oper, nodes: &mut [Node], out: &mut Vec<Step>) -> Result<bool, String> {
        let pass = match oper { Oper::ExistLater => Oper::Exist, Oper::IgnoreLater => Oper::Ignore, _ => Oper::None };
        let (mut put_off, mut below, mut again) = (false, false, false);
        for node in nodes.iter_mut() {
            match node {
                Node::List { nodes, oper: kept } => {
                    if pass != Oper::None { continue; }
                    below |= self.visit(oper, nodes, out)?;
                    if below {
                        again = true;
                        *kept = oper;
                    }
                }
                Node::Oper(o) => {
                    oper = *o;
                    *o = match *o { Oper::Exist => Oper::ExistLater, Oper::Ignore => Oper::IgnoreLater, o => o };
                }
                Node::Term { done, .. } | Node::Text { done, .. } | Node::Sub { done, .. } => {
                    if *done { continue; }
                    let now = match (oper, pass) {
                        (Oper::Exist | Oper::Ignore, _) => {
                            put_off = true;
                            continue;
                        }
                        (Oper::ExistLater, Oper::Exist) => Oper::Exist,
                        (Oper::IgnoreLater, Oper::Ignore) => Oper::Ignore,
                        (_, Oper::None) => oper,
                        _ => continue,
                    };
                    *done = true;
                    self.step(now, node, out)?;
                }
            }
        }
        if again {
            for later in [Oper::ExistLater, Oper::IgnoreLater] {
                for node in nodes.iter_mut() {
                    if let Node::List { nodes, oper } = node {
                        if later == Oper::IgnoreLater || *oper != Oper::Ignore { self.visit(later, nodes, out)?; }
                    }
                }
            }
        }
        Ok(put_off)
    }
}

// ---- One text ----

/// How often each leaf is in a text, and the text's words if a phrase asks.
struct Seen {
    times: Vec<u32>,
    /// For a prefix: the first in order of the words that begin so.
    first: Vec<String>,
    /// And where a step asks for it: all of them.
    kinds: Vec<Vec<String>>,
    fields: Vec<Vec<String>>,
}

#[derive(Clone, Default)]
struct State {
    rank: f32,
    keys: Vec<bool>,
}

impl State {
    fn add(&mut self, by: f32) {
        self.rank = (self.rank + by).clamp(-1.0, 1.0);
    }
    fn take(&mut self, keys: &[bool]) {
        self.keys.iter_mut().zip(keys).for_each(|(a, b)| *a |= b);
    }
}

thread_local! {
    /// The last text asked about and its answer: a WHERE, the column list
    /// and ORDER BY ask the same.
    #[allow(clippy::type_complexity)]
    static LAST: std::cell::RefCell<[(u64, Vec<Option<String>>, Option<f32>); 4]> = std::cell::RefCell::default();
}

impl Search {
    pub fn parse(input: &str, mode: Mode) -> Result<Self, String> {
        let text = input.split('\0').next().unwrap();
        let mut r = Reader { toks: tokens(text, mode).into_iter().peekable(), brackets: 0 };
        let mut nodes = r.list(false)?.unwrap_or_default();
        let mut b = Builder::default();
        let mut steps = Vec::new();
        b.visit(Oper::None, &mut nodes, &mut steps)?;
        let plain = steps.iter().all(|s| s.oper == Oper::None && matches!(s.what, What::Leaf(_)));
        let kinds = b.kinds;
        let exact = b.leaves.iter().enumerate().filter(|(_, l)| !l.prefix).map(|(i, l)| (l.word.clone(), i)).collect();
        let prefixes = b.leaves.iter().enumerate().filter(|(_, l)| l.prefix).map(|(i, _)| i).collect();
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Search { steps, leaves: b.leaves, phrases: b.phrases, keys: b.keys, exact, prefixes, plain, kinds, scored: false, id })
    }

    /// AGAINST(NULL): finds nothing.
    pub fn nothing() -> Self {
        Self::parse("", Mode::Natural).expect("nothing to read")
    }

    pub fn is_scored(&self) -> bool {
        self.scored
    }

    /// Take in how many rows have each leaf, and how many there are: a count of
    /// the whole table, so not asked for where no word is in any row.
    pub fn score_by(&mut self, with: &mut dyn FnMut(&Leaf) -> u64, rows: &dyn Fn() -> u64) {
        let counts: Vec<u64> = self.leaves.iter().map(with).collect();
        let rows = if counts.iter().any(|n| *n > 0) { rows() } else { 0 };
        let mut asked = vec![0u64; self.keys.len()];
        self.asked(&self.steps, &counts, &mut asked);
        for (key, n) in self.keys.iter_mut().zip(asked) {
            // In all rows: InnoDB wants a little more than 0.
            key.idf = if n == 0 { 0.0 } else if n == rows { 1.0001f64.log10() } else { (rows as f64 / n as f64).log10() };
        }
        self.scored = true;
    }

    /// InnoDB adds up the rows of a word each time it looks the word up: for
    /// `red red` twice. It does not look where nothing can come of it, as for
    /// `-red` while nothing was found. True: these steps may find something.
    fn asked(&self, steps: &[Step], counts: &[u64], to: &mut [u64]) -> bool {
        let mut some = false;
        for s in steps {
            let idle = !some && (s.oper == Oper::Ignore || s.oper == Oper::Exist && s.again);
            let found = match &s.what {
                What::Leaf(_) if idle => false,
                What::Leaf(l) => {
                    to[self.leaves[*l].key] += counts[*l];
                    counts[*l] > 0
                }
                // (Up to the first word that no row has.)
                What::Phrase(p) => {
                    let leaves = &self.phrases[*p].leaves;
                    !leaves.is_empty() && leaves.iter().all(|&l| {
                        to[self.leaves[l].key] += counts[l];
                        counts[l] > 0
                    })
                }
                What::Sub(steps) => self.asked(steps, counts, to),
            };
            match s.oper {
                Oper::Ignore | Oper::Negate => {}
                Oper::Exist => some = found && (some || !s.again),
                _ => some |= found,
            }
        }
        some
    }

    /// The leaves of which every text that is found has at least one, and what
    /// they cost by `cost`.
    pub fn cover(&self, cost: &dyn Fn(&Leaf) -> u64) -> (Vec<usize>, u64) {
        self.cover_of(&self.steps, cost)
    }

    fn cover_of(&self, steps: &[Step], cost: &dyn Fn(&Leaf) -> u64) -> (Vec<usize>, u64) {
        let mut all: (Vec<usize>, u64) = Default::default();
        for s in steps {
            if matches!(s.oper, Oper::Ignore | Oper::Negate) { continue; }
            let one = match &s.what {
                What::Leaf(l) => (vec![*l], cost(&self.leaves[*l])),
                What::Phrase(p) => self.phrases[*p].leaves.iter().map(|&l| (vec![l], cost(&self.leaves[l]))).min_by_key(|x| x.1).unwrap_or_default(),
                What::Sub(steps) => self.cover_of(steps, cost),
            };
            if s.oper != Oper::Exist {
                all.0.extend(one.0);
                all.1 = all.1.saturating_add(one.1);
            } else if !s.again || one.1 < all.1 {
                all = one;
            }
        }
        all.0.sort_unstable();
        all.0.dedup();
        all
    }

    /// Is the text found?
    pub fn matches(&self, fields: &[Option<&str>]) -> bool {
        if self.scored {
            return self.score(fields).is_some();
        }
        if self.plain {
            return fields.iter().flatten().any(|t| self.any(t));
        }
        self.state(&self.seen(fields)).is_some()
    }

    /// Its score, None if it is not found.
    pub fn score(&self, fields: &[Option<&str>]) -> Option<f32> {
        LAST.with_borrow_mut(|last| {
            let slot = &mut last[self.id as usize % 4];
            if slot.0 == self.id && slot.1.len() == fields.len() && slot.1.iter().zip(fields).all(|(a, b)| a.as_deref() == *b) {
                return slot.2;
            }
            let score = self.worked_out(fields);
            slot.0 = self.id;
            slot.1.resize(fields.len(), None);
            for (kept, now) in slot.1.iter_mut().zip(fields) {
                match (kept.as_mut(), now) {
                    // (A long text is not held on to.)
                    (Some(k), Some(n)) if k.capacity() < 1 << 16 => {
                        k.clear();
                        k.push_str(n);
                    }
                    _ => *kept = now.map(str::to_string),
                }
            }
            slot.2 = score;
            score
        })
    }

    fn worked_out(&self, fields: &[Option<&str>]) -> Option<f32> {
        let seen = self.seen(fields);
        let (mut rank, keys) = if self.plain {
            if seen.times.iter().all(|&n| n == 0) { return None; }
            (0.0, None)
        } else {
            let s = self.state(&seen)?;
            (s.rank, Some(s.keys))
        };
        for (i, key) in self.keys.iter().enumerate() {
            if keys.as_ref().is_some_and(|k| !k[i]) { continue; }
            // (The first of `a*` and `a` that the query looked up.)
            let times = key.leaves.iter().map(|&l| seen.times[l]).find(|&n| n > 0).unwrap_or(0);
            if times > 0 { rank += (f64::from(times) * key.idf * key.idf) as f32; }
        }
        Some(rank)
    }

    /// The common question, answered at the first word that will do.
    fn any(&self, text: &str) -> bool {
        let mut found = false;
        words(text, &mut |w| {
            found = self.hit(w).is_some();
            !found
        });
        found
    }

    fn hit(&self, w: &str) -> Option<usize> {
        self.find(w).or_else(|| self.prefixes.iter().copied().find(|&l| w.starts_with(&*self.leaves[l].word)))
    }

    fn find(&self, w: &str) -> Option<usize> {
        if self.exact.len() > 8 { return self.exact.get(w).copied(); }
        self.leaves.iter().position(|l| !l.prefix && l.word == w)
    }

    fn seen(&self, fields: &[Option<&str>]) -> Seen {
        let mut s = Seen { times: vec![0; self.leaves.len()], first: vec![String::new(); if self.prefixes.is_empty() { 0 } else { self.leaves.len() }], kinds: vec![Vec::new(); if self.kinds { self.leaves.len() } else { 0 }], fields: Vec::new() };
        let mut note = |w: &str, n: u32| {
            if let Some(l) = self.find(w) { s.times[l] += n; }
            for &l in &self.prefixes {
                if !w.starts_with(&*self.leaves[l].word) { continue; }
                if let Some(k) = s.kinds.get_mut(l).filter(|k| !k.iter().any(|x| x == w)) { k.push(w.to_string()); }
                // InnoDB keeps how often the first of them is in the text.
                match if s.times[l] == 0 { std::cmp::Ordering::Less } else { w.cmp(&s.first[l]) } {
                    std::cmp::Ordering::Less => {
                        s.first[l].clear();
                        s.first[l].push_str(w);
                        s.times[l] = n;
                    }
                    std::cmp::Ordering::Equal => s.times[l] += n,
                    std::cmp::Ordering::Greater => {}
                }
            }
        };
        if fields.iter().flatten().all(|t| t.is_ascii()) {
            fields.iter().flatten().for_each(|t| words(t, &mut |w| {
                note(w, 1);
                true
            }));
        } else {
            // The first spelling says whether it is a stop word.
            let mut all: HashMap<String, (u32, bool)> = HashMap::new();
            for w in fields.iter().flatten().flat_map(|t| parts(t)).filter(|w| counted(w)) {
                all.entry(Coll::Ai.form(w)).or_insert_with(|| (0, !stop(w))).0 += 1;
            }
            all.iter().filter(|(_, (_, keep))| *keep).for_each(|(w, (n, _))| note(w, *n));
        }
        if self.phrases.iter().any(|p| p.words.len() > 1) {
            // (Only a text with all the words of a phrase is read for it.)
            if self.phrases.iter().any(|p| p.leaves.iter().all(|&l| s.times[l] > 0)) {
                s.fields = fields.iter().flatten().map(|t| parts(t).map(|w| Coll::Ai.form(w)).collect()).collect();
            }
        }
        s
    }

    fn phrase(&self, p: &Phrase, seen: &Seen) -> bool {
        if p.leaves.is_empty() || p.leaves.iter().any(|&l| seen.times[l] == 0) { return false; }
        if p.words.len() == 1 { return true; }
        if p.near == 0 {
            return seen.fields.iter().any(|f| f.windows(p.words.len()).any(|w| w == p.words));
        }
        // Within so many words from the first to the last, in any order. Here
        // the columns are one text.
        let all: Vec<&str> = seen.fields.iter().flatten().map(|w| w.as_str()).collect();
        all.windows(p.near.clamp(1, all.len().max(1))).any(|w| p.leaves.iter().all(|&l| w.contains(&self.leaves[l].word.as_str())))
    }

    fn state(&self, seen: &Seen) -> Option<State> {
        self.run(&self.steps, seen)
    }

    fn run(&self, steps: &[Step], seen: &Seen) -> Option<State> {
        let mut now: Option<State> = None;
        for s in steps {
            let found = match &s.what {
                What::Leaf(l) => (seen.times[*l] > 0).then(|| self.with(&[*l])),
                What::Phrase(p) => self.phrase(&self.phrases[*p], seen).then(|| self.with(&self.phrases[*p].leaves)),
                What::Sub(steps) => self.run(steps, seen),
            };
            let Some(found) = found else {
                if s.oper == Oper::Exist { now = None; }
                continue;
            };
            let times = if let What::Leaf(l) = &s.what { seen.kinds.get(*l).map_or(1, |k| k.len().clamp(1, 2)) } else { 1 };
            match s.oper {
                Oper::None | Oper::Less | Oper::More => {
                    let st = now.get_or_insert_with(|| State { rank: found.rank, keys: vec![false; self.keys.len()] });
                    for _ in 0..times { match s.oper { Oper::Less => st.add(-1.0), Oper::More => st.add(1.0), _ => {} } }
                    st.take(&found.keys);
                }
                Oper::Negate => if let Some(st) = &mut now {
                    for _ in 0..times { st.add(-1.0); }
                    st.take(&found.keys);
                },
                Oper::Ignore => now = None,
                _ => match &mut now {
                    Some(st) => {
                        st.add(found.rank);
                        st.take(&found.keys);
                    }
                    None if s.again => {}
                    None => now = Some(found),
                },
            }
        }
        now
    }

    fn with(&self, leaves: &[usize]) -> State {
        let mut keys = vec![false; self.keys.len()];
        for &l in leaves { keys[self.leaves[l].key] = true; }
        State { rank: 0.0, keys }
    }
}

/// Show `f` the form of each word of the text that an index has, once for
/// each time it is there, until it returns false. Only a spelling that is not
/// ASCII can have the form of a stop word: then the whole text is read first.
fn words(text: &str, f: &mut dyn FnMut(&str) -> bool) {
    if !text.is_ascii() {
        for w in crate::fulltext::stored(text) {
            if !f(&w) { return; }
        }
        return;
    }
    let weights = Coll::ascii_ai();
    let mut buf = [0u8; 84];
    for word in parts(text).filter(|w| (3..=84).contains(&w.len()) && !stop(w)) {
        let form = &mut buf[..word.len()];
        for (b, &c) in form.iter_mut().zip(word.as_bytes()) {
            *b = weights[c as usize];
        }
        let go = if form.iter().any(|&b| b == 0 || b >= 128) { f(&Coll::Ai.form(word)) } else { f(std::str::from_utf8(form).expect("ASCII weights")) };
        if !go { return; }
    }
}
