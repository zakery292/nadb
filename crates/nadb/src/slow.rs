//! Which statements read much: each one's blocks and its wait for the disk, a
//! line in the log for one that took long, and the shapes that read most.
//!
//! What leaves here is a statement's shape: its words, with `?` for every
//! value. The shape is made by the tokenizer that the statement was run by, so
//! what is a value is not guessed anew, and only what is surely a name or a
//! word of the language is kept.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use nadb_sql::infoschema::is_reserved;
use nadb_sql::lexer::{tokenize, Tok, Token};
use nadb_store::cpu::Tally;

/// Longer than this is written to the log, in microseconds; 0: nothing is (`--slow-ms`).
pub static LIMIT: AtomicU64 = AtomicU64::new(1_000_000);
/// Of a statement's text, what its shape is made from.
const TEXT: usize = 16 << 10;
/// Of a shape, what is kept.
const SHAPE: usize = 1000;
/// Shapes kept for `most`, and how many it gives.
const SHAPES: usize = 300;
const MOST: usize = 20;
/// Lines in the log in so many seconds.
const LINES: (u64, Duration) = (10, Duration::from_secs(10));

/// One statement on the node that runs it: over when the last holder of its
/// `Reply` lets go.
pub struct Run {
    pub tally: Arc<Tally>,
    began: Instant,
    /// Its text, or (true) the beginning of it.
    text: String,
    cut: bool,
}

impl Run {
    pub fn new(text: &str) -> Run {
        let mut end = text.len().min(TEXT);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        Run { tally: Arc::default(), began: Instant::now(), text: text[..end].to_string(), cut: end < text.len() }
    }
}

/// A statement that is over, on its way to the thread that names it.
struct Over {
    text: String,
    cut: bool,
    took: Duration,
    tally: Arc<Tally>,
}

/// So many wait for that thread (at `TEXT` each: 4 MB).
const QUEUE: usize = 256;
/// Those that found no place there.
static MISSED: AtomicU64 = AtomicU64::new(0);

impl Drop for Run {
    /// (Often on the main loop: it only hands over. The shape of a long text
    /// takes milliseconds.)
    fn drop(&mut self) {
        let (took, limit) = (self.began.elapsed(), LIMIT.load(Relaxed));
        if (limit == 0 || (took.as_micros() as u64) < limit) && self.tally.read.load(Relaxed) == 0 {
            return;
        }
        static TO: OnceLock<SyncSender<Over>> = OnceLock::new();
        let to = TO.get_or_init(|| {
            let (tx, rx) = sync_channel::<Over>(QUEUE);
            // (No thread: `rx` is gone, and each counts as missed.)
            let _ = crate::limits::thread("slow", 512 << 10, move || {
                crate::prio::background();
                rx.into_iter().for_each(|o| name(&o))
            });
            tx
        });
        hand_over(to, Over { text: std::mem::take(&mut self.text), cut: self.cut, took, tally: self.tally.clone() });
    }
}

/// Never waits.
fn hand_over(to: &SyncSender<Over>, o: Over) {
    if to.try_send(o).is_err() {
        MISSED.fetch_add(1, Relaxed);
    }
}

fn name(o: &Over) {
    let (shape, limit) = (shape(&o.text, o.cut), LIMIT.load(Relaxed));
    if limit > 0 && o.took.as_micros() as u64 >= limit {
        if let Some(before) = may_say(&mut lock(&SAID), Instant::now()) {
            // (Not `eprintln!`: it panics where nobody reads the log.)
            let _ = std::io::Write::write_all(&mut std::io::stderr(), (line(&shape, o.took, &o.tally) + &before + "\n").as_bytes());
        }
    }
    add(&mut lock(&READERS), shape, o.took, &o.tally);
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn line(shape: &str, took: Duration, t: &Tally) -> String {
    format!("nadb: slow statement: {} ms, {} rows given, {} blocks visited, {} blocks read from files, {} ms waiting for those, {} ms in line for a thread or a CPU (all its threads added up): {}", took.as_millis(), t.rows.load(Relaxed), t.visited.load(Relaxed), t.read.load(Relaxed), t.wait_us.load(Relaxed) / 1000, t.line_us.load(Relaxed) / 1000, shape)
}

/// Since when, lines since then, and slow ones without a line.
static SAID: Mutex<(Option<Instant>, u64, u64)> = Mutex::new((None, 0, 0));

/// May one more line be written? With what is to be said of those that were not.
fn may_say(said: &mut (Option<Instant>, u64, u64), now: Instant) -> Option<String> {
    if said.0.is_none_or(|t| now.duration_since(t) >= LINES.1) {
        (said.0, said.1) = (Some(now), 0);
    }
    if said.1 == LINES.0 {
        said.2 += 1;
        return None;
    }
    said.1 += 1;
    Some(match std::mem::take(&mut said.2) {
        0 => String::new(),
        n => format!(" ({n} other slow statements before it are not in the log)"),
    })
}

#[derive(Clone, Copy, Default)]
struct Sum {
    times: u64,
    ms: f64,
    longest_ms: f64,
    rows: u64,
    visited: u64,
    read: u64,
    wait_us: u64,
}

static READERS: Mutex<Option<HashMap<String, Sum>>> = Mutex::new(None);

fn add(all: &mut Option<HashMap<String, Sum>>, shape: String, took: Duration, t: &Tally) {
    let all = all.get_or_insert_default();
    if all.len() >= SHAPES && !all.contains_key(&shape) {
        // The one that read least makes room: a shape of many small reads may
        // start from nothing again, one that reads much stays.
        if let Some(least) = all.iter().min_by_key(|(_, s)| s.read).map(|(k, _)| k.clone()) {
            all.remove(&least);
        }
    }
    let (s, ms) = (all.entry(shape).or_default(), took.as_secs_f64() * 1e3);
    s.times += 1;
    s.ms += ms;
    s.longest_ms = s.longest_ms.max(ms);
    s.rows += t.rows.load(Relaxed);
    s.visited += t.visited.load(Relaxed);
    s.read += t.read.load(Relaxed);
    s.wait_us += t.wait_us.load(Relaxed);
}

/// The shapes that read most blocks from files on this node since it started, as JSON.
pub fn most() -> String {
    let mut all: Vec<(String, Sum)> = lock(&READERS).iter().flatten().map(|(k, s)| (k.clone(), *s)).collect();
    all.sort_by_key(|(_, s)| std::cmp::Reverse(s.read));
    let mut o = format!("{{\"ok\":true,\"missed\":{},\"statements\":[", MISSED.load(Relaxed));
    for (i, (shape, s)) in all.iter().take(MOST).enumerate() {
        let _ = write!(o, "{}{{\"shape\":\"{}\",\"times\":{},\"ms\":{:.1},\"longest_ms\":{:.1},\"rows\":{},\"blocks_visited\":{},\"blocks_read\":{},\"disk_wait_ms\":{:.1}}}", if i > 0 { "," } else { "" }, crate::server::esc(shape), s.times, s.ms, s.longest_ms, s.rows, s.visited, s.read, s.wait_us as f64 / 1e3);
    }
    o + "]}"
}

/// A name that is only that: letters of ASCII, digits, `_` and `$`.
fn plain(w: &str) -> bool {
    !w.starts_with(|c: char| c.is_ascii_digit()) && w.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
}

/// A variable, which is written bare: @a, @@b.c.
fn variable(w: &str) -> bool {
    w.starts_with('@') && w.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'@' | b'.'))
}

/// Which of the tokens are never shown: titles (a pivot makes them from data)
/// where they are given, with AS or without, and wherever they are named.
/// `cut`: the text goes on, and may give titles that are named before.
fn hidden(tokens: &[Token], cut: bool) -> Vec<bool> {
    let sym = |i: usize, s: &str| matches!(tokens.get(i).map(|t| &t.tok), Some(Tok::Sym(x)) if *x == s);
    let dotted = |i: usize| i > 0 && sym(i - 1, ".");
    // A word of the language, where it stands as one.
    let word = |i: usize| match tokens.get(i).map(|t| &t.tok) {
        Some(Tok::Word(w)) if !dotted(i) && (is_reserved(w) || w.eq_ignore_ascii_case("OFFSET") || w.eq_ignore_ascii_case("AGAINST")) => w.to_ascii_uppercase(),
        _ => String::new(),
    };
    let name = |i: usize| match tokens.get(i).map(|t| &t.tok) {
        Some(Tok::Word(w) | Tok::Quoted(w)) if word(i).is_empty() => Some(w.to_ascii_lowercase()),
        _ => None,
    };
    // Something that can have a title ends here.
    let ends = |i: usize| match &tokens[i].tok {
        Tok::Str(_) | Tok::Num(_) => true,
        Tok::Word(w) if w.eq_ignore_ascii_case("SQL_NO_CACHE") || w.eq_ignore_ascii_case("SQL_BUFFER_RESULT") => false,
        Tok::Sym(s) => *s == ")",
        _ => name(i).is_some() || matches!(word(i).as_str(), "END" | "NULL" | "TRUE" | "FALSE" | "CURRENT_DATE" | "CURRENT_TIME" | "CURRENT_TIMESTAMP" | "CURRENT_USER" | "LOCALTIME" | "LOCALTIMESTAMP" | "UTC_DATE" | "UTC_TIME" | "UTC_TIMESTAMP"
            | "DAY_HOUR" | "DAY_MICROSECOND" | "DAY_MINUTE" | "DAY_SECOND" | "HOUR_MICROSECOND" | "HOUR_MINUTE" | "HOUR_SECOND" | "MINUTE_MICROSECOND" | "MINUTE_SECOND" | "SECOND_MICROSECOND" | "YEAR_MONTH")
            || (word(i) == "BINARY" && i > 0 && word(i - 1) == "COLLATE"),
    };
    let mut hide = vec![false; tokens.len()];
    let mut titles = HashSet::new();
    for i in 1..tokens.len() {
        let after_as = word(i - 1) == "AS";
        let unit = i >= 2 && word(i - 2) == "INTERVAL" && matches!(tokens[i].tok, Tok::Word(_));
        let text = match &tokens[i].tok {
            // (Not the value of X'1F'. What else stands before a text may be a column: `date 'a title'`.)
            Tok::Str(_) if tokens[i - 1].end == tokens[i].start && matches!(&tokens[i - 1].tok, Tok::Word(w) if w.eq_ignore_ascii_case("X") || w.eq_ignore_ascii_case("B")) => None,
            Tok::Str(s) => Some(s.to_ascii_lowercase()),
            Tok::Word(w) if after_as => Some(w.to_ascii_lowercase()),
            _ => name(i),
        };
        if let Some(t) = text.filter(|_| after_as || (ends(i - 1) && !unit)) {
            hide[i] = true;
            // (`id AS id` tells nothing that is not there already.)
            let of = i.checked_sub(if after_as { 2 } else { 1 }).and_then(name);
            if of.as_ref() != Some(&t) {
                titles.insert(t);
            }
        }
        // Titles of columns: (SELECT ...) AS q (a, b), and WITH q (a, b) AS (SELECT ...).
        let list = if hide[i] && sym(i + 1, "(") {
            Some(i + 2)
        } else if word(i) == "AS" && sym(i - 1, ")") && sym(i + 1, "(") {
            (0..i).rev().find(|n| sym(*n, "(")).map(|n| n + 1)
        } else {
            None
        };
        // (Names and commas only: `1 a(1 a(` read to its end at each of them.)
        for n in list.into_iter().flat_map(|from| (from..tokens.len()).take_while(|n| name(*n).is_some() || sym(*n, ","))) {
            hide[n] |= name(n).map(|t| titles.insert(t)).is_some();
        }
    }
    let mut selects = false;
    // For each open parenthesis: is it a query's own? (Not that of EXTRACT(YEAR FROM a).)
    let mut open = vec![true];
    for i in 0..tokens.len() {
        selects |= word(i) == "SELECT" || word(i) == "WITH";
        if sym(i, "(") {
            open.push(matches!(word(i + 1).as_str(), "SELECT" | "WITH") || sym(i + 1, "("));
        } else if sym(i, ")") {
            open.pop();
        }
        let Some(t) = name(i).filter(|_| !sym(i + 1, "(")) else { continue };
        let of_table = |i: usize| i > 0 && match word(i - 1).as_str() {
            "FROM" => open.last() != Some(&false),
            "JOIN" | "INTO" | "UPDATE" | "STRAIGHT_JOIN" => true,
            _ => false,
        };
        hide[i] |= titles.contains(&t) || (cut && selects && !of_table(i) && !(dotted(i) && i >= 2 && of_table(i - 2)));
    }
    hide
}

/// `sql` with `?` for each value, and one for a list of them. `cut`: it is
/// only the beginning of the statement.
fn shape(sql: &str, cut: bool) -> String {
    let (tokens, cut) = match tokenize(sql) {
        Ok(t) => (t, cut),
        // (Cut within a text or a comment: up to where that begins.)
        Err(e) => (sql.get(..e.pos).and_then(|s| tokenize(s).ok()).unwrap_or_default(), true),
    };
    let hide = hidden(&tokens, cut);
    let mut out: Vec<String> = Vec::new();
    for (t, hide) in tokens.into_iter().zip(hide) {
        match t.tok {
            Tok::End => break,
            Tok::Word(w) if w.eq_ignore_ascii_case("NULL") && matches!(out.last().map(String::as_str), Some("(" | ",")) => value(&mut out),
            Tok::Word(w) if w.eq_ignore_ascii_case("TRUE") || w.eq_ignore_ascii_case("FALSE") => value(&mut out),
            Tok::Word(w) if !hide && (plain(&w) || variable(&w)) => out.push(w),
            Tok::Quoted(w) if !hide && !w.is_empty() && plain(&w) => out.push(w),
            Tok::Word(_) | Tok::Quoted(_) => out.push("?".into()),
            Tok::Str(_) | Tok::Num(_) => value(&mut out),
            Tok::Sym(s) => {
                out.push(s.into());
                // (?), (?) and so on: the rows of an INSERT.
                let n = out.len();
                if s == ")" && n >= 7 && out[n - 4] == "," && out[n - 7] == "(" && out[n - 6].starts_with('?') && out[n - 5] == ")" && out[n - 3] == "(" && out[n - 2].starts_with('?') {
                    out.truncate(n - 4);
                }
            }
        }
    }
    // Others may name an account or hold a password where no value is: only what they are.
    let first = out.iter().find(|w| *w != "(").map(|w| w.to_ascii_uppercase()).unwrap_or_default();
    if !matches!(first.as_str(), "SELECT" | "WITH" | "TABLE" | "VALUES" | "INSERT" | "REPLACE" | "UPDATE" | "DELETE") {
        return if first.bytes().all(|b| b.is_ascii_alphabetic()) && !first.is_empty() { format!("{first} ...") } else { "...".into() };
    }
    let mut s = String::new();
    for (i, w) in out.iter().enumerate() {
        let tight = matches!(w.as_str(), "," | ")" | "." | ";") || (i > 0 && matches!(out[i - 1].as_str(), "(" | "."));
        if i > 0 && !tight {
            s.push(' ');
        }
        s.push_str(w);
        if s.len() > SHAPE {
            s.truncate(SHAPE); // (all ASCII)
            return s + " ...";
        }
    }
    if cut { s + " ..." } else { s }
}

fn value(out: &mut Vec<String>) {
    let at = |out: &[String], back: usize| out.len().checked_sub(back).map(|i| out[i].clone()).unwrap_or_default();
    // The sign of a number.
    if matches!(at(out, 1).as_str(), "-" | "+") && matches!(at(out, 2).as_str(), "(" | "," | "=" | "<" | ">" | "<=" | ">=" | "<>" | "!=") {
        out.pop();
    }
    if at(out, 1) == "," && at(out, 2).starts_with('?') {
        out.pop();
        if let Some(l) = out.last_mut() {
            *l = "?, ...".into();
        }
    } else {
        out.push("?".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        for (sql, is) in [
            ("SELECT a, `b` FROM t WHERE id = 5 AND n > -7 LIMIT 10", "SELECT a, b FROM t WHERE id = ? AND n > ? LIMIT ?"),
            ("select * from d.t where s in ('x','y''s',\"z\") -- hush", "select * from d.t where s in (?, ...)"),
            ("INSERT INTO t (a, b) VALUES (1,'x'), (-2,NULL), (3,'z')", "INSERT INTO t (a, b) VALUES (?, ...)"),
            ("SELECT SUM(a) AS `Jo Bloggs`, X'41', 0x42, b'1', _utf8mb4'y' FROM t", "SELECT SUM (a) AS ?, X ?, ..., b ?, _utf8mb4 ? FROM t"),
            ("SELECT sum(if(email='bob@example.com',v,0)) AS `bob@example.com`, id AS id FROM t ORDER BY id", "SELECT sum (if (email = ?, v, ?)) AS ?, id AS ? FROM t ORDER BY id"),
            ("SELECT count(*) count, a b FROM d.t WHERE b.id > 1 ORDER BY count", "SELECT count (*) ?, a ? FROM d.t WHERE ?.id > ? ORDER BY ?"),
            ("SELECT q.bob FROM (SELECT max(v) AS bob FROM t) AS q", "SELECT ?.? FROM (SELECT max (v) AS ? FROM t) AS ?"),
            ("SELECT `a@b`, `a.b`, `a_1$`, @a, @@session.sql_mode FROM t WHERE x IS TRUE AND y = false", "SELECT ?, ?, a_1$, @a, @@session.sql_mode FROM t WHERE x IS ? AND y = ?"),
            ("SELECT a FROM t JOIN u ON t.id = u.id LEFT JOIN w USING (id) WHERE d > NOW() - INTERVAL 1 DAY GROUP BY a LIMIT 5 OFFSET 6", "SELECT a FROM t JOIN u ON t.id = u.id LEFT JOIN w USING (id) WHERE d > NOW () - INTERVAL ? DAY GROUP BY a LIMIT ? OFFSET ?"),
            ("CREATE USER jo IDENTIFIED BY 'x'", "CREATE ..."),
            ("SET PASSWORD = 'x'", "SET ..."),
            ("", "..."),
            ("'x'", "..."),
        ] {
            assert_eq!(shape(sql, false), is, "{sql}");
        }
    }

    /// The rule: no value of a statement gets out, wherever it stands and wherever the text is cut.
    #[test]
    fn no_value_is_ever_in_a_shape() {
        let secrets = ["7391", "SeCrEt", "geheim", "4a4b4c"];
        let texts = [
            "SELECT 'SeCrEt', \"SeCrEt\", 7391, -7391, 7391.5, .7391, 7391e7, 0x7391, X'4a4b4c', x'4a4b4c', N'SeCrEt', _latin1'SeCrEt' /* SeCrEt */ -- SeCrEt\n FROM t # SeCrEt",
            "SELECT * FROM t WHERE a = 'it''s SeCrEt' AND b = 'x\\'SeCrEt' AND c LIKE '%SeCrEt%' AND d = DATE'7391-01-01' AND e->'$.SeCrEt' = 7391 AND f REGEXP 'SeCrEt' ESCAPE '7'",
            "INSERT INTO t VALUES (7391,'SeCrEt','\u{e9}SeCrEt'),(7391,'geheim\\\\',NULL) ON DUPLICATE KEY UPDATE a='SeCrEt', b=b+7391",
            "UPDATE t SET a='SeCrEt', b=7391 WHERE `SeCrEt x`=1 AND c IN (7391,7391) LIMIT 7391",
            "/*!40101 SELECT 'SeCrEt' */ ", "WITH q AS (SELECT 7391 AS n) SELECT 'SeCrEt' FROM q", "SELECT 1 AS 'SeCrEt', 1 'SeCrEt', 1 AS `SeCrEt \u{e9}`",
            "CREATE USER 'SeCrEt'@'7391' IDENTIFIED BY 'geheim'", "SET PASSWORD FOR SeCrEt = 'geheim'", "GRANT ALL ON a.* TO SeCrEt", "PREPARE s FROM 'SELECT 7391'", "LOAD DATA INFILE 'SeCrEt' INTO TABLE t", "SELECT 7391SeCrEt, 'x' 'SeCrEt'",
            "SELECT SUM(IF(m='SeCrEt',v,0)) AS `SeCrEt@example.com`, SUM(v) AS SeCrEt, MAX(v) SeCrEt, v `SeCrEt`, a.v \"SeCrEt\", CASE WHEN a THEN 1 END SeCrEt, NULL SeCrEt, a.order SeCrEt, `geheim.x` FROM t GROUP BY m HAVING SeCrEt > 1 ORDER BY `SeCrEt`, secret",
            "SELECT q.SeCrEt, geheim, 1 FROM (SELECT SUM(v) AS SeCrEt, 1 'geheim' FROM t) q WHERE EXTRACT(YEAR FROM geheim) = 1 ORDER BY q.`SeCrEt` DESC",
            "SELECT * FROM (SELECT 1, 2) AS q (SeCrEt, geheim) WHERE SeCrEt = 1", "WITH q (n, SeCrEt) AS (SELECT 1, 2) SELECT SeCrEt FROM q",
            // (One title each: another of the same name would hide it.)
            "SELECT date 'SeCrEt' FROM t ORDER BY SeCrEt", "SELECT date'SeCrEt' FROM t ORDER BY SeCrEt", "SELECT time 'SeCrEt' FROM t ORDER BY SeCrEt", "SELECT timestamp 'SeCrEt' FROM t ORDER BY SeCrEt",
            "SELECT n 'SeCrEt' FROM t ORDER BY SeCrEt", "SELECT _id 'SeCrEt' FROM t ORDER BY SeCrEt", "SELECT x 'SeCrEt' FROM t ORDER BY SeCrEt",
            "SELECT a + INTERVAL '1:2' DAY_MINUTE SeCrEt FROM t", "SELECT a + INTERVAL 1 YEAR_MONTH SeCrEt FROM t", "SELECT a - INTERVAL 1 DAY SeCrEt FROM t", "SELECT b COLLATE binary SeCrEt FROM t",
            "SELECT 'SeCrEt' AS SeCrEt, IF(TRUE, 7391, FALSE) AS SeCrEt FROM t AS SeCrEt JOIN u geheim ON SeCrEt.id = geheim.id",
        ];
        for text in texts {
            for end in (0..=text.len()).filter(|e| text.is_char_boundary(*e)) {
                let s = shape(&text[..end], end < text.len());
                for bad in secrets.iter().chain(&["739", "4a4"]) {
                    assert!(!s.to_lowercase().contains(&bad.to_lowercase()), "{bad} of {:?} is in {s:?}", &text[..end]);
                }
            }
            // The same for one cut because it is long, in the line and in the list.
            let long = format!("SELECT {} {text}", "'SeCrEt', 7391, ".repeat(1200));
            let run = Run::new(&long);
            assert!(run.text.len() <= TEXT);
            let said = line(&shape(&run.text, run.cut), Duration::from_secs(2), &run.tally);
            run.tally.read.store(u64::MAX / 1000, Relaxed);
            name(&Over { text: run.text.clone(), cut: run.cut, took: Duration::ZERO, tally: run.tally.clone() });
            assert!(secrets.iter().all(|s| !said.contains(s)) && said.contains("2000 ms"), "{said}");
        }
        let list = most();
        assert!(secrets.iter().all(|s| !list.contains(s)) && list.contains("SELECT ?, ...") && !list.to_lowercase().contains("secret"), "{list}");
    }

    #[test]
    fn those_that_read_most_stay_and_memory_is_bounded() {
        let mut all = None;
        let t = Tally::default();
        t.read.store(1_000_000, Relaxed);
        add(&mut all, "big".into(), Duration::from_millis(3), &t);
        t.read.store(1, Relaxed);
        for i in 0..5_000 {
            add(&mut all, format!("small {i}"), Duration::ZERO, &t);
        }
        let all = all.unwrap();
        assert!(all.len() == SHAPES && all["big"].read == 1_000_000);
        assert!(shape(&format!("SELECT {} FROM t", "a, ".repeat(1300)), false).len() <= SHAPE + 4);
    }

    /// A list was read to the end of the text at each `(`: 1.2 s for this one.
    #[test]
    fn a_long_text_takes_one_pass() {
        for piece in ["1 a(", "1 a(b,", "a) AS (", "(1) AS q (a,", "((", "a AS b, ", "1,", "'x' "] {
            let text = |n: usize| piece.repeat(n / piece.len());
            let time = |s: String| (0..3).map(|_| { let t = Instant::now(); shape(&s, true); t.elapsed() }).min().unwrap();
            let (some, all) = (time(text(TEXT / 8)), time(text(TEXT)));
            assert!(all < Duration::from_millis(100) && all < some * 30 + Duration::from_millis(5), "{piece:?}: {some:?}, and {all:?} for 8 times as much");
        }
    }

    /// The main loop ends statements: that must not wait, nor make a shape.
    #[test]
    fn the_end_of_a_statement_only_hands_over() {
        let (tx, rx) = sync_channel(2);
        let over = || Over { text: String::new(), cut: false, took: Duration::ZERO, tally: Arc::default() };
        let before = MISSED.load(Relaxed);
        (0..5).for_each(|_| hand_over(&tx, over())); // (nobody takes them)
        assert!(rx.try_iter().count() == 2 && MISSED.load(Relaxed) >= before + 3 && most().contains("\"missed\":"));
        let long = "1 a(b, ".repeat(TEXT / 7);
        let took = (0..50).map(|_| {
            let run = Run::new(&long);
            run.tally.read.store(1, Relaxed);
            let t = Instant::now();
            drop(run);
            t.elapsed()
        }).min().unwrap();
        assert!(took < Duration::from_micros(200), "{took:?}");
    }

    #[test]
    fn a_flood_of_slow_ones_is_ten_lines() {
        let (mut said, now) = ((None, 0, 0), Instant::now());
        assert_eq!((0..1000).filter(|_| may_say(&mut said, now).is_some()).count(), 10);
        let next = may_say(&mut said, now + LINES.1).unwrap();
        assert!(next.contains("990 other"), "{next}");
        assert_eq!(may_say(&mut said, now + LINES.1).unwrap(), "");
    }
}
