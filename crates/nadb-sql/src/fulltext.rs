//! InnoDB default-parser word rules for utf8mb4_0900_ai_ci (doc 19).
//! The measured character set and the collation form are both part of the key.

use crate::ast::Expr;
use crate::catalog::{prefix, IdxDef, TableDef};
use crate::collate::Coll;
use crate::value::Value;
use std::sync::Arc;

pub use crate::search_terms::{Mode, Search};

/// MATCH ... AGAINST is a call with the text it looks for and then its
/// columns. The name says the mode and, once the search is made ready
/// (query/search.rs), where that is.
const MATCH: &str = "\u{1}match";
pub const UNSUPPORTED: &str = "This use of MATCH is not supported yet";

pub(crate) fn call(mode: Mode, slot: Option<usize>) -> String {
    let mode = if mode == Mode::Boolean { 'b' } else { 'n' };
    slot.map_or_else(|| format!("{MATCH}{mode}"), |n| format!("{MATCH}{mode}{n}"))
}

/// Is a function of this name a MATCH, and how does it read its text?
pub(crate) fn mode(name: &str) -> Option<Mode> {
    match name.strip_prefix(MATCH)?.as_bytes().first()? {
        b'b' => Some(Mode::Boolean),
        _ => Some(Mode::Natural),
    }
}

pub(crate) fn is_match(e: &Expr) -> bool {
    matches!(e, Expr::Func(n, _) if mode(n).is_some())
}

/// The search of a MATCH that was made ready.
pub(crate) fn ready<'a>(name: &str, ctx: &'a crate::eval::Ctx) -> Option<&'a Arc<Search>> {
    let slot: usize = name.strip_prefix(MATCH)?.get(1..)?.parse().ok()?;
    ctx.more.searches.as_ref()?.get(slot).map(|s| &s.search)
}

/// The score of a row, or only whether it is found where no score was asked.
pub(crate) fn value(name: &str, fields: &[Value], ctx: &crate::eval::Ctx) -> Result<Value, String> {
    let q = ready(name, ctx).ok_or(UNSUPPORTED)?;
    let fields: Vec<Option<&str>> = fields.iter().map(|v| if let Value::Text(t) = v { Some(t.as_str()) } else { None }).collect();
    Ok(if q.is_scored() { Value::Float(q.score(&fields).map_or(0.0, f64::from)) } else { Value::Int(q.matches(&fields) as i64) })
}

/// A search made ready, and for what.
#[derive(Clone, Debug)]
pub struct Bound {
    pub serial: u64,
    pub table: u32,
    pub columns: Vec<usize>,
    pub mode: Mode,
    pub text: Option<String>,
    pub search: Arc<Search>,
}

/// How an index is kept. 1: of one column, as since 0.1.6. 2: of several,
/// which 0.1.7 cannot read.
pub(crate) fn version(ix: &IdxDef) -> u8 {
    if ix.parts.len() > 1 { 2 } else { 1 }
}

/// Of a table: the highest of its indexes, 0 without one.
pub(crate) fn version_of(t: &TableDef) -> u8 {
    t.indexes.iter().filter(|i| i.fulltext).map(version).max().unwrap_or(0)
}

const WORD: &[u8; 8192] = include_bytes!("weights/fulltext-v1.bin");

// A 0.1.4 reader rejects the FULLTEXT definition itself. Before an
// ALTER swaps definitions, keep a marker that an old view decoder will
// reject (as for triggers). Its name cannot be a SQL view name.
const COPYING: &str = "\0fulltext-copy-";

pub(crate) fn copy_key(old: u32) -> Vec<u8> {
    crate::views::view_key(&format!("{COPYING}{old}"))
}

pub(crate) fn copy_marker(name: &str, value: &[u8]) -> bool {
    name.starts_with(COPYING) && matches!(value, [0, 1 | 2])
}

/// What every data node must know before this entry of the catalog is written:
/// 0 nothing, 1 full-text indexes as since 0.1.6 (FEATURE_FULLTEXT), 2 those
/// of several columns, and a MATCH in a procedure or trigger: 0.1.7 reads its
/// text with the catalog and ends over a mode or a place it does not know.
/// Both a backup catalog and a DDL batch use the same representation.
pub fn needs(key: &[u8], value: &[u8]) -> u8 {
    match key.strip_prefix(&[0; 6]) {
        Some([b'T', ..]) => match value.get(4..).map(|s| s.strip_prefix(crate::alter::NUMBERED.as_bytes()).unwrap_or(s)).and_then(|s| s.strip_prefix(b"/*nadb-fulltext-")) {
            Some([b'1', ..]) => 1,
            Some(_) => 2,
            None => 0,
        },
        Some([b'V', name @ ..]) if name.starts_with(COPYING.as_bytes()) => value.get(1).copied().unwrap_or(2),
        Some([b'V', ..]) if searches(value) => 2,
        _ => 0,
    }
}

/// Is there `MATCH ... AGAINST (` in a stored text? (In a comment too: then
/// the statement only waits for the upgrade.)
fn searches(text: &[u8]) -> bool {
    let at = |from: &[u8], w: &[u8]| from.windows(w.len()).position(|s| s.eq_ignore_ascii_case(w)).map(|i| i + w.len());
    at(text, b"match").and_then(|i| at(&text[i..], b"against")).is_some()
}

/// Check the actual catalog puts so CREATE LIKE, ALTER and restore all
/// pass the same gate. Once admitted, a copy can finish with a peer down.
pub fn makes(stmt: &crate::ast::Stmt, batch: &crate::exec::Batch) -> u8 {
    use crate::ast::Stmt;
    match stmt {
        Stmt::AlterStep => 0,
        Stmt::Load(crate::load::Load { step: crate::load::Step::BeginFulltext(n), .. }) => *n,
        _ => batch.changes.iter().take_while(|(k, _)| k.starts_with(&[0; 6]))
            .filter_map(|(k, v)| v.as_deref().map(|v| needs(k, v))).max().unwrap_or(0),
    }
}

// The catalog and the in-progress ALTER both store CREATE text. Strip the
// version on load so it cannot leak into SHOW CREATE or a logical dump.
pub(crate) fn versioned(t: &TableDef, sql: String) -> String {
    let word = if t.numbered { crate::alter::NUMBERED } else { "" };
    match version_of(t) {
        0 => format!("{word}{sql}"),
        v => format!("{word}/*nadb-fulltext-{v}*/ {sql}"),
    }
}

pub(crate) fn unversioned<'a>(t: &TableDef, sql: &'a str) -> Result<&'a str, String> {
    match version_of(t) {
        0 => Ok(sql),
        v => sql.strip_prefix(&format!("/*nadb-fulltext-{v}*/ ")).ok_or_else(|| format!("Unknown FULLTEXT version for {}", t.name)),
    }
}

/// ... without asking which version it is: of a text just made here.
pub(crate) fn bare(sql: &str) -> &str {
    sql.strip_prefix("/*nadb-fulltext-").and_then(|s| s.split_once("*/ ")).map_or(sql, |(_, s)| s)
}

// A single TEXT can have over 13,000 keys. As with a long scan, abandon
// the trial and redo the entire statement on a write thread. Count inside
// the row, and charge the input before splitting a very large text.
#[derive(Clone, Copy)]
struct Budget {
    start: std::time::Instant,
    keys: usize,
    bytes: usize,
}

thread_local! {
    static TRIAL: std::cell::Cell<Option<Budget>> = const { std::cell::Cell::new(None) };
}

pub struct ManyWords;

pub fn trial<T>(already: usize, run: impl FnOnce() -> T) -> T {
    struct Reset(Option<Budget>);
    impl Drop for Reset {
        fn drop(&mut self) { TRIAL.set(self.0); }
    }
    let _reset = Reset(TRIAL.replace(Some(Budget { start: std::time::Instant::now(), keys: already, bytes: 0 })));
    run()
}

/// An expensive expression can be implicit in a write, for example in
/// a generated column. Restart the trial on a worker before evaluating it.
pub(crate) fn defer_to_worker() {
    if TRIAL.get().is_some() {
        std::panic::resume_unwind(Box::new(ManyWords));
    }
}

fn charge(keys: usize, bytes: usize) {
    let Some(mut b) = TRIAL.get() else { return };
    b.keys += keys;
    b.bytes += bytes;
    if b.keys >= 4096 || b.bytes >= 512 * 1024 || (keys == 0 && bytes > 32768)
        || (keys != 0 && b.keys % 2048 == 0 && b.start.elapsed() >= std::time::Duration::from_millis(4))
    {
        std::panic::resume_unwind(Box::new(ManyWords));
    }
    TRIAL.set(Some(b));
}

// Use the ordinary non-NULL text encoding so PK decoding and time-zone
// conversion see the same layout as for any other nonunique index.
pub(crate) fn postings<'a>(t: &TableDef, ix: &IdxDef, vals: &[Value], pk: &'a [u8]) -> impl Iterator<Item = Vec<u8>> + 'a {
    let texts = ix.parts.iter().filter_map(|p| match &vals[p.col] {
        Value::Text(s) => Some(s.as_str()),
        _ => None,
    });
    charge(0, texts.clone().map(str::len).sum());
    let start = prefix(t.id, ix.id);
    stored_of(texts).map(move |word| {
        let mut k = Vec::with_capacity(start.len() + word.len() + 3 + pk.len());
        k.extend_from_slice(&start);
        k.push(1);
        crate::value::push_escaped(&mut k, word.as_bytes());
        k.extend_from_slice(pk);
        charge(1, 9 + k.len());
        k
    })
}

/// An edit need only write the symmetric difference. For a soft delete
/// or other metadata change avoid even tokenizing the text.
pub(crate) fn update(t: &TableDef, ix: &IdxDef, old: &[Value], old_pk: &[u8], new: &[Value], pk: &[u8], batch: &mut crate::exec::Batch) {
    if old_pk == pk && ix.parts.iter().all(|p| old[p.col] == new[p.col]) {
        return;
    }
    // The escaped word preserves sort order, with a fixed PK on
    // each side. Merge the two streams without cloning either set.
    let mut was = postings(t, ix, old, old_pk).peekable();
    let mut now = postings(t, ix, new, pk).peekable();
    while let (Some(a), Some(b)) = (was.peek(), now.peek()) {
        match a.cmp(b) {
            std::cmp::Ordering::Less => batch.word(was.next().unwrap(), None),
            std::cmp::Ordering::Greater => batch.word(now.next().unwrap(), Some(Vec::new())),
            std::cmp::Ordering::Equal => { was.next(); now.next(); }
        }
    }
    for k in was { batch.word(k, None); }
    for k in now { batch.word(k, Some(Vec::new())); }
}

pub(crate) fn parts(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| {
        let n = c as usize;
        n >= 65536 || WORD[n / 8] & (1 << (n % 8)) == 0
    })
    .filter(|w| !w.is_empty())
}

// The default list from INNODB_FT_DEFAULT_STOPWORD, omitting words shorter
// than three characters. Case folds here, but an accent still matters.
pub(crate) fn stop(w: &str) -> bool {
    const STOP: &[&str] = &[
        "about", "are", "com", "for", "from", "how", "that", "the", "this", "was",
        "what", "when", "where", "who", "will", "with", "und", "www",
    ];
    matches!(w.len(), 3..=5) && STOP.iter().any(|s| w.eq_ignore_ascii_case(s))
}

/// Is the word of a length that an index has? (Before it is folded.)
pub(crate) fn counted(w: &str) -> bool {
    (3..=84).contains(&w.chars().count())
}

/// InnoDB collects distinct words within a document before consulting its
/// stoplist. The first spelling wins, including for "the thé" vs "thé the".
/// The columns of an index are one document, in the order of the index.
pub fn stored(text: &str) -> std::vec::IntoIter<String> {
    stored_of([text].into_iter())
}

fn stored_of<'t>(texts: impl Iterator<Item = &'t str>) -> std::vec::IntoIter<String> {
    let mut words: Vec<_> = texts.flat_map(parts).filter(|w| counted(w)).map(|w| (Coll::Ai.form(w), !stop(w))).collect();
    words.sort_by(|a, b| a.0.cmp(&b.0));
    words.dedup_by(|a, b| a.0 == b.0);
    words.into_iter().filter_map(|(word, keep)| keep.then_some(word)).collect::<Vec<_>>().into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Find(Search);
    impl Find {
        fn matches(&self, text: &str) -> bool { self.0.matches(&[Some(text)]) }
    }
    fn find(s: &str) -> Find {
        Find(Search::parse(s, Mode::Boolean).unwrap())
    }

    #[test]
    fn measured_characters_and_raw_lengths() {
        assert_eq!(WORD.iter().map(|x| x.count_ones()).sum::<u32>(), 48109);
        let text = "ab a\u{301}b foo².Ⅷbar\u{371}baz\u{10400}qqq😀zzz";
        assert_eq!(parts(text).collect::<Vec<_>>(), ["ab", "a\u{301}b", "foo²", "Ⅷbar", "baz", "qqq", "zzz"]);
        assert_eq!(stored(text).count(), 6);
        assert!(find("ab").matches(text));
        for len in [2, 3, 84, 85] {
            assert_eq!(stored(&"数".repeat(len)).count(), usize::from((3..=84).contains(&len)));
        }
    }

    #[test]
    fn stopwords_apply_only_on_storage() {
        let q = find("the from");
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
            let q = find(s);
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
    fn boolean_separators_and_trailing_punctuation() {
        for sep in [' ', '\n', '%', '\t', '\r', '\x0b', '\x0c'] {
            let q = find(&format!("red{sep}fo*"));
            let fresh = matches!(sep, ' ' | '\n' | '%');
            assert_eq!(q.matches("fox"), fresh, "{sep:?}");
            assert_eq!(q.matches("reddish"), !fresh, "{sep:?}");
        }
        for s in ["re*.", "re*,", "re*%"] {
            assert!(find(s).matches("red"));
        }
    }

    #[test]
    fn what_is_no_search() {
        for s in ["*", "last**", "+-foo", "(foo", "foo)", "foo@3", "\"foo bar\"@x", "\"foo bar\"*", "+"] {
            assert!(Search::parse(s, Mode::Boolean).unwrap_err().starts_with("You have an error in your SQL syntax"), "{s}");
        }
        assert!(Search::parse("+-foo (foo@3", Mode::Natural).is_ok());
    }

    /// Answers of MySQL 9.7.4 to questions made at random: compat/fulltext-scores.py.
    #[test]
    #[ignore]
    fn as_mysql_answers() {
        let all = std::fs::read_to_string(std::env::var("FT_ORACLE").unwrap()).unwrap();
        let mut docs: Vec<Vec<Option<String>>> = Vec::new();
        let (mut asked, mut wrong, mut rows) = (0, 0, 0);
        for line in all.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let text = |s: &str| (s != "\\N").then(|| s.replace("\\t", "\t").replace("\\n", "\n"));
            match f[0] {
                "N" => docs.clear(),
                "D" => docs.push(f[1..].iter().map(|s| text(s)).collect()),
                _ => {
                    asked += 1;
                    let mode = if f[0] == "B" { Mode::Boolean } else { Mode::Natural };
                    let q = text(f[1]).unwrap();
                    let got = Search::parse(&q, mode).map(|mut s| {
                        let words: Vec<Vec<String>> = docs.iter().map(|d| stored(&d.iter().flatten().cloned().collect::<Vec<_>>().join(" ")).collect()).collect();
                        s.score_by(&mut |l| words.iter().flatten().filter(|w| if l.prefix { w.starts_with(&l.word) } else { **w == l.word }).count() as u64, &|| docs.len() as u64);
                        docs.iter().map(|d| s.score(&d.iter().map(|x| x.as_deref()).collect::<Vec<_>>()).map_or(0.0, f64::from)).collect::<Vec<f64>>()
                    });
                    let want: Result<Vec<f64>, &str> = if f[2] == "ERR" { Err(f[3]) } else { Ok(f[2..].iter().map(|x| x.parse().unwrap()).collect()) };
                    let same = match (&got, &want) {
                        (Ok(a), Ok(b)) => a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 2e-7_f64.min(2e-7 * b.abs().max(1e-3)).max(if mode == Mode::Boolean { 2.5e-7 } else { 0.0 })),
                        (Err(_), Err(_)) => true,
                        _ => false,
                    };
                    rows += docs.len();
                    if !same {
                        wrong += 1;
                        if wrong <= 25 { println!("{line}\n  got {got:?}"); }
                    }
                }
            }
        }
        println!("{asked} asked, {rows} rows, {wrong} wrong");
        // (What InnoDB does not count depends in rare queries on what it found.)
        assert!(wrong * 200 <= asked);
    }
}

#[cfg(test)]
mod maintenance {
    use super::{copy_key, needs};
    use crate::catalog::{prefix, Reader};
    use crate::exec::Batch;
    use crate::testkit::Db;

    fn entries(d: &Db) -> Vec<(Vec<u8>, Vec<u8>)> {
        let cat = d.cat();
        let t = cat.get("app.m").unwrap();
        let index = t.indexes.iter().find(|i| i.name == "f").unwrap();
        d.scan(&prefix(t.id, index.id), &prefix(t.id, index.id + 1), usize::MAX)
    }

    #[test]
    fn trigger_body_writes_words() {
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY, b TEXT, FULLTEXT f(b))");
        d.ok("CREATE TABLE c(id INT PRIMARY KEY, b TEXT)");
        d.ok("CREATE TRIGGER ci AFTER INSERT ON c FOR EACH ROW INSERT INTO m VALUES (NEW.id,NEW.b)");
        d.ok("INSERT INTO c VALUES(1,'red fox red'),(2,'the quick fox')");
        assert_eq!(entries(&d).len(), 4);
        assert_eq!(d.show_check("m"), "status|OK");
    }

    #[test]
    fn cascade_moves_and_removes_words() {
        let d = Db::new();
        d.ok("CREATE TABLE p(id INT PRIMARY KEY)");
        d.ok("CREATE TABLE m(id INT PRIMARY KEY, b TEXT, FULLTEXT f(b), FOREIGN KEY(id) REFERENCES p(id) ON UPDATE CASCADE ON DELETE CASCADE)");
        d.ok("INSERT INTO p VALUES (1),(2)");
        d.ok("INSERT INTO m VALUES(1,'red fox'),(2,'the quick fox')");
        let old = entries(&d);
        d.ok("UPDATE p SET id=3 WHERE id=1");
        assert_ne!(old, entries(&d));
        assert_eq!(d.show_check("m"), "status|OK");
        d.ok("DELETE FROM p WHERE id=3");
        assert_eq!(entries(&d).len(), 2);
        assert_eq!(d.show_check("m"), "status|OK");
    }

    #[test]
    fn where_only() {
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY, b TEXT, FULLTEXT f(b))");
        d.ok("INSERT INTO m VALUES (1,'red fox red'),(2,'red quick fox'),(3,'fox blue'),(4,'fox red'),(5,''),(6,NULL)");
        assert_eq!(d.q("SELECT id FROM m WHERE MATCH(b) AGAINST('red' IN BOOLEAN MODE) ORDER BY id"), "1, 2, 4");
        let stmt = Db::stmt("SELECT id FROM m WHERE MATCH(b) AGAINST('red' IN BOOLEAN MODE)");
        let rs = crate::query::explain::explain(&stmt, None, &d.cat(), &d, &mut crate::eval::Ctx::new(1, 1), &d.s).unwrap();
        assert_eq!(rs.rows[0][4].to_text().unwrap(), "fulltext");
        assert_eq!(d.q("SELECT id FROM m WHERE MATCH(m.b) AGAINST('red f*' IN BOOLEAN MODE) ORDER BY id"), "1, 2, 3, 4");
        assert_eq!(d.q("SELECT COUNT(*) FROM m WHERE id>1 AND MATCH(b) AGAINST('red q*' IN BOOLEAN MODE)"), "2");
        assert_eq!(d.q("SELECT COUNT(*) FROM m WHERE MATCH(b) AGAINST(NULL IN BOOLEAN MODE)"), "0");
        assert!(d.q("SELECT id FROM m WHERE MATCH(id) AGAINST('foo' IN BOOLEAN MODE)").contains("FULLTEXT index"));
        for sql in ["SELECT id FROM m WHERE MATCH(b) AGAINST('red' WITH QUERY EXPANSION)", "SELECT MATCH(b) AGAINST('red' IN NATURAL LANGUAGE MODE WITH QUERY EXPANSION) FROM m"] {
            assert!(d.err(sql).contains("not supported yet: WITH QUERY EXPANSION"));
        }
        for sql in ["UPDATE m SET b='x' WHERE MATCH(b) AGAINST('red')", "DELETE FROM m WHERE MATCH(b) AGAINST('red')", "SELECT id FROM m WHERE MATCH(b) AGAINST('red') FOR UPDATE", "SELECT id FROM m WHERE MATCH(b) AGAINST(b)"] {
            assert!(d.err(sql).contains("not supported"), "{sql}");
        }
        assert!(d.q("SELECT id FROM m WHERE MATCH(b) AGAINST('foo**' IN BOOLEAN MODE)").contains("syntax"));
    }

    /// As MySQL 9.7.4 answered, after ANALYZE TABLE (doc 19, section 4).
    #[test]
    fn scores() {
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY, k INT, b TEXT, KEY(k), FULLTEXT f(b))");
        d.ok("INSERT INTO m VALUES (9,1,'red fox red'),(2,2,'red quick fox'),(3,1,'fox blue'),(4,2,'fox red'),(5,1,''),(6,2,NULL),(1,1,'green red'),(7,1,'red red red')");
        for (sql, want) in [
            ("SELECT id,MATCH(b) AGAINST('red') s FROM m WHERE MATCH(b) AGAINST('red')", "7|0.1249949038028717, 9|0.083329938352108, 1|0.041664969176054, 2|0.041664969176054, 4|0.041664969176054"),
            ("SELECT id,MATCH(b) AGAINST('red fox') s FROM m ORDER BY s DESC,id LIMIT 3", "9|0.1739490032196045, 2|0.1322840303182602, 4|0.1322840303182602"),
            ("SELECT id,MATCH(b) AGAINST('red red') FROM m ORDER BY id LIMIT 3", "1|0.009391550906002522, 2|0.009391550906002522, 3|0"),
            ("SELECT id FROM m WHERE MATCH(b) AGAINST('\"red fox\"')", "9"),
            ("SELECT id FROM m WHERE MATCH(b) AGAINST('red') ORDER BY MATCH(b) AGAINST('red') DESC, id DESC", "7, 9, 4, 2, 1"),
            ("SELECT id FROM m WHERE MATCH(b) AGAINST('red' IN BOOLEAN MODE)", "7, 9, 1, 2, 4"),
            // Nobody asks for the score, and there is a LIMIT: as the rows lie.
            ("SELECT id FROM m WHERE MATCH(b) AGAINST('red' IN BOOLEAN MODE) LIMIT 2", "1, 2"),
            ("SELECT id FROM m WHERE MATCH(b) AGAINST('red' IN NATURAL LANGUAGE MODE) LIMIT 2", "7, 9"),
            ("SELECT id FROM m WHERE MATCH(b) AGAINST('red') > 0.05", "7, 9"),
            ("SELECT id FROM m WHERE 0.04 < MATCH(b) AGAINST('red') AND k=2", "2, 4"),
            ("SELECT id FROM m WHERE MATCH(b) AGAINST('red') < 0.05", "1, 2, 3, 4, 5, 6"),
            ("SELECT id,MATCH(b) AGAINST('red') s FROM m HAVING s>0.05", "7|0.1249949038028717, 9|0.083329938352108"),
            ("SELECT id FROM m WHERE NOT MATCH(b) AGAINST('red')", "3, 5, 6"),
            ("SELECT id FROM m WHERE MATCH(b) AGAINST('blue') OR id=2", "2, 3"),
            ("SELECT id,MATCH(b) AGAINST('fox') FROM m WHERE MATCH(b) AGAINST('red')", "7|0, 9|0.0906190574169159, 1|0, 2|0.0906190574169159, 4|0.0906190574169159"),
            ("SELECT id,MATCH b AGAINST ('red')*2+MATCH(m.b) AGAINST('fox') AS r FROM m ORDER BY r DESC LIMIT 3", "9|0.2572789341211319, 7|0.2499898076057434, 2|0.1739489957690239"),
            ("SELECT COUNT(*) FROM m WHERE MATCH(b) AGAINST('red')", "5"),
            ("SELECT k,MAX(MATCH(b) AGAINST('red')) FROM m GROUP BY k", "1|0.1249949038028717, 2|0.041664969176054"),
            ("SELECT x.id FROM (SELECT id,MATCH(b) AGAINST('red') s FROM m) x WHERE x.s>0.05 ORDER BY x.s DESC", "7, 9"),
            ("SELECT id FROM m WHERE id IN (SELECT id FROM m WHERE MATCH(b) AGAINST('fox')) AND MATCH(b) AGAINST('blue')", "3"),
            ("SELECT id FROM m WHERE MATCH(b) AGAINST('fox') UNION SELECT id FROM m WHERE MATCH(b) AGAINST('blue')", "2, 3, 4, 9"),
            ("SELECT id FROM m WHERE MATCH(b) AGAINST('+red -fox' IN BOOLEAN MODE)", "7, 1"),
            ("SELECT id,MATCH(b) AGAINST('fox ~red' IN BOOLEAN MODE) s FROM m WHERE MATCH(b) AGAINST('fox ~red' IN BOOLEAN MODE)", "3|0.0906190574169159, 9|-0.8260509967803955, 2|-0.8677159547805786, 4|-0.8677159547805786"),
            ("SELECT a.id,c.id FROM m a JOIN m c ON c.k=a.k AND c.id<4 WHERE MATCH(a.b) AGAINST('+red +green' IN BOOLEAN MODE) ORDER BY c.id", "1|1, 1|3"),
            ("SELECT c.id FROM m a JOIN m c ON c.id=a.id WHERE a.id<5 AND MATCH(c.b) AGAINST('red')", "1, 2, 4"),
            ("SELECT a.id, MATCH(c.b) AGAINST('red') s FROM m a LEFT JOIN m c ON c.id=a.id+2 WHERE a.id>6 ORDER BY a.id", "7|0.083329938352108, 9|0"),
        ] {
            assert_eq!(d.q(sql), want, "{sql}");
        }
        assert_eq!(d.q("SELECT (SELECT COUNT(*) FROM m c WHERE c.k=a.k AND MATCH(c.b) AGAINST('red')) n FROM m a WHERE a.id<3"), "3, 2");
        assert!(d.q("SELECT MATCH(b,k) AGAINST('red') FROM m").contains("FULLTEXT index"));
    }

    /// 0.1.7 ends over the text of such a procedure when it reads the catalog.
    #[test]
    fn a_procedure_with_a_search_waits_for_every_node() {
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY,b TEXT,FULLTEXT f(b))");
        let makes = |sql: &str| {
            let st = Db::stmt(sql);
            let mut ctx = crate::eval::Ctx::new(crate::testkit::NOW, 42);
            let (b, _) = crate::exec::execute(&st, sql, &d.cat(), &d, &mut ctx, &d.s).unwrap();
            super::makes(&st, &b)
        };
        assert_eq!(makes("CREATE PROCEDURE p() SELECT id, MATCH(b) AGAINST('red') FROM m"), 2);
        assert_eq!(makes("CREATE PROCEDURE p() SELECT id FROM m"), 0);
        assert_eq!(makes("CREATE TABLE n(b TEXT, FULLTEXT f(b))"), 1);
        assert_eq!(makes("INSERT INTO m VALUES(1,'match against (')"), 0);
    }

    #[test]
    fn fulltext_hints() {
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY,b TEXT,FULLTEXT f(b))");
        d.ok("INSERT INTO m VALUES(1,'red'),(2,'blue')");
        let matching = " WHERE MATCH(b) AGAINST('red' IN BOOLEAN MODE)";
        for hint in ["USE INDEX(f)", "FORCE INDEX(f)", "IGNORE INDEX(f)", "IGNORE INDEX(PRIMARY)", "IGNORE INDEX FOR ORDER BY(f)"] {
            let q = format!("SELECT id FROM m {hint}");
            assert_eq!(d.q(&format!("{q} ORDER BY id")), "1, 2");
            let result = d.q(&format!("{q}{matching}"));
            if hint == "IGNORE INDEX(f)" {
                assert!(result.contains("FULLTEXT index"), "{result}");
            } else {
                assert_eq!(result, "1", "{hint}");
            }
        }
    }

    #[test]
    fn fulltext_derived_is_unsupported() {
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY,b TEXT,FULLTEXT f(b))");
        for q in ["SELECT b FROM (SELECT b FROM m) x", "WITH x AS (SELECT b FROM m) SELECT b FROM x"] {
            let result = d.q(&format!("{q} WHERE MATCH(b) AGAINST('red' IN BOOLEAN MODE)"));
            assert!(result.contains("not supported"), "{result}");
        }
    }

    #[test]
    fn alter_add_and_maintain_postings() {
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY, b TEXT, KEY f(b))");
        d.ok("INSERT INTO m VALUES (1,'red fox red'),(2,'red quick fox'),(3,'fox blue'),(4,'fox red'),(5,''),(6,NULL)");
        d.ok("ALTER TABLE m DROP INDEX f, ADD FULLTEXT f(b)");
        assert_eq!(entries(&d).len(), 9);
        assert_eq!(d.q("SELECT COUNT(*) FROM m"), "6");
        assert_eq!(d.q("SELECT id FROM m WHERE b='fox blue'"), "3");
        assert!(d.q("SHOW CREATE TABLE m").contains("FULLTEXT KEY `f` (`b`)"));
        assert!(d.q("SHOW INDEX FROM m").contains("f|1|b|NULL|NULL|NULL|NULL|YES|FULLTEXT"));
        d.ok("UPDATE m SET b='red blue' WHERE id=2");
        d.ok("UPDATE m SET id=7 WHERE id=4");
        d.ok("DELETE FROM m WHERE id=1");
        d.ok("INSERT INTO m VALUES (8,'the foo food foo')");
        assert_eq!(entries(&d).len(), 8);
        assert_eq!(d.show_check("m"), "status|OK");
        d.ok("ALTER TABLE m DROP INDEX f, ADD INDEX f(b)");
        assert_eq!(entries(&d).len(), 6);
        assert_eq!(d.show_check("m"), "status|OK");
    }

    #[test]
    fn check_hidden_primary_key_and_detect_corruption() {
        let d = Db::new();
        d.ok("CREATE TABLE m(b TEXT NULL, FULLTEXT KEY f(b))");
        d.ok("INSERT INTO m VALUES ('red red fox'),('red'),(NULL),('the')");
        let keys = entries(&d);
        assert_eq!(keys.len(), 3);
        assert_eq!(d.show_check("m"), "status|OK");
        let mut b = Batch::default();
        b.del(keys[0].0.clone());
        b.put([keys[1].0.as_slice(), &[9]].concat(), vec![]);
        d.apply(&b);
        let result = d.show_check("m");
        assert!(result.contains("lacks") && result.contains("without a row"), "{result}");
    }

    #[test]
    fn prepared_writes_and_the_write_log_agree() {
        use crate::exec::{commit_prepared, entries_moved, prepare_insert};
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY, b TEXT, deleted_at INT, FULLTEXT f(b))");
        let cat = d.cat();
        let t = cat.get("app.m").unwrap();
        let crate::ast::Stmt::Insert(ins) = Db::stmt("INSERT INTO m VALUES (1,'red fox red',NULL),(2,NULL,NULL),(3,'the',NULL)") else { panic!() };
        let p = prepare_insert(&ins, &cat, &d.s, "2026-01-01 00:00:00", 2, 7).unwrap().unwrap();
        let mut b = Batch::default();
        commit_prepared(&ins, p, &cat, &d, &mut b).unwrap();
        d.apply(&Batch::decode(&b.encode()).unwrap());
        assert_eq!(entries(&d).len(), 2);
        assert_eq!(d.show_check("m"), "status|OK");
        let delta = |sql: &str| {
            let mut ctx = crate::eval::Ctx::new(crate::testkit::NOW, 42);
            let (b, _) = crate::exec::execute(&Db::stmt(sql), sql, &cat, &d, &mut ctx, &d.s).unwrap();
            let (k, row) = b.changes.iter().find(|(k, _)| k.starts_with(&prefix(t.id, 0))).unwrap();
            let moved = entries_moved(&cat, k, d.get(k).as_deref(), row.as_deref());
            let changes = b.changes.iter().filter(|(k, _)| k.starts_with(&prefix(t.id, 1))).count();
            assert_eq!(moved.len(), changes);
            for (k, v) in moved {
                assert_eq!(b.changes.get(&k), Some(&v));
            }
            d.apply(&b);
            assert_eq!(d.show_check("m"), "status|OK");
            changes
        };
        assert_eq!(delta("UPDATE m SET deleted_at=1 WHERE id=1"), 0);
        assert_eq!(delta("UPDATE m SET b='red blue' WHERE id=1"), 2);
        assert_eq!(delta("UPDATE m SET b=NULL WHERE id=1"), 2);
        assert_eq!(delta("UPDATE m SET b='fox' WHERE id=1"), 1);
        assert_eq!(delta("DELETE FROM m WHERE id=1"), 1);
    }

    #[test]
    fn fixed_test_chunk_ignores_elapsed_time() {
        use crate::alter::{step, Step, TEST_CHUNK_ROWS};
        struct Delayed(Db);
        impl Reader for Delayed {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> { self.0.get(k) }
            fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                std::thread::sleep(std::time::Duration::from_millis(55));
                self.0.scan(start, end, limit)
            }
        }
        let d = Delayed(Db::new());
        d.0.ok("CREATE TABLE m(id INT PRIMARY KEY, b TEXT)");
        d.0.ok("INSERT INTO m VALUES(1,'red'),(2,'blue'),(3,'green')");
        TEST_CHUNK_ROWS.with(|n| n.set(2));
        d.0.ok("ALTER TABLE m ADD FULLTEXT f(b)");
        let first = step(&d.0.cat(), &d).unwrap();
        TEST_CHUNK_ROWS.with(|n| n.set(0));
        assert!(matches!(first, Step::Chunk { rows: 2, .. }));
    }

    #[test]
    fn copy_splits_before_wide_row() {
        use crate::alter::{step, Step, TEST_CHUNK_ROWS, MAX_COPY_ENTRY};
        let d = Db::new();
        d.ok("CREATE TABLE m(id VARBINARY(3000) PRIMARY KEY, b TEXT)");
        let text = (0..10200).map(|i| format!("{i:04x} ")).collect::<String>();
        let pk = "00".repeat(2999);
        d.ok(&format!("INSERT INTO m VALUES (X'00{pk}','{}'),(X'01{pk}','{text}'),(X'02',NULL)", &text[..5000]));
        TEST_CHUNK_ROWS.with(|n| n.set(2));
        d.ok("ALTER TABLE m ADD FULLTEXT f(b)");
        let first = step(&d.cat(), &d).unwrap();
        TEST_CHUNK_ROWS.with(|n| n.set(0));
        let Step::Chunk { batch, rows: 1, .. } = first else { panic!("the first row fits alone") };
        assert!(batch.encoded_len() <= MAX_COPY_ENTRY);
        d.apply(&batch);
        let Step::Chunk { batch, rows: 2, .. } = step(&d.cat(), &d).unwrap() else { panic!("the second row fits alone") };
        assert!(batch.encoded_len() <= MAX_COPY_ENTRY);
    }

    #[test]
    fn oversized_copy_releases_table() {
        use crate::alter::{step, Step, TEST_CHUNK_ROWS};
        let d = Db::new();
        d.ok("CREATE TABLE m(id VARBINARY(3000) PRIMARY KEY, b TEXT)");
        // Binary zeroes are escaped in the key and repeated for every word.
        let text = (0..12000).map(|i| format!("{i:04x} ")).collect::<String>();
        d.ok(&format!("INSERT INTO m VALUES (X'{}','{text}'),(X'01',NULL)", "00".repeat(3000)));
        TEST_CHUNK_ROWS.with(|n| n.set(1));
        let result = d.run("ALTER TABLE m ADD FULLTEXT f(b)");
        TEST_CHUNK_ROWS.with(|n| n.set(0));
        result.unwrap();
        let marker = copy_key(d.cat().get("app.m").unwrap().id);
        assert!(d.get(&marker).is_some());
        match step(&d.cat(), &d).unwrap() {
            Step::Failed { error, batch, .. } => {
                assert!(error.starts_with("Multi-statement transaction required more than"), "{error}");
                d.apply(&batch);
            }
            Step::Chunk { batch, .. } => panic!("oversized chunk of {} bytes", batch.encode().len()),
            Step::Done { .. } => panic!("oversized copy succeeded"),
        }
        assert!(d.get(&marker).is_none());
        assert!(step(&d.cat(), &d).is_none());
        d.ok("INSERT INTO m VALUES (X'02','blue')");
        assert_eq!(d.q("SELECT COUNT(*) FROM m"), "3");
        assert_eq!(d.show_check("m"), "status|OK");
    }

    #[test]
    fn copy_metadata_and_catalog_version() {
        use crate::alter::{step, Step, TEST_CHUNK_ROWS};
        use crate::catalog::{catalog_table_key, Catalog};
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY, b TEXT)");
        d.ok("INSERT INTO m VALUES (1,'red fox'),(2,'red quick fox'),(3,NULL)");
        TEST_CHUNK_ROWS.with(|n| n.set(1));
        let result = d.run("CREATE FULLTEXT INDEX f ON m(b)");
        TEST_CHUNK_ROWS.with(|n| n.set(0));
        result.unwrap();
        assert!(d.cat().get("app.m").unwrap().indexes.is_empty());
        let marker = copy_key(d.cat().get("app.m").unwrap().id);
        let bytes = d.get(&marker).unwrap();
        assert_eq!(needs(&marker, &bytes), 1);
        assert!(crate::views::View::decode("copy", &bytes).is_err());
        for _ in 0..12 {
            TEST_CHUNK_ROWS.with(|n| n.set(1));
            let next = step(&d.cat(), &d);
            TEST_CHUNK_ROWS.with(|n| n.set(0));
            match next.unwrap() {
                Step::Chunk { batch, .. } => d.apply(&batch),
                Step::Done { batch, .. } => { d.apply(&batch); break; }
                Step::Failed { error, .. } => panic!("{error}"),
            }
        }
        assert!(d.get(&marker).is_none());
        assert_eq!(entries(&d).len(), 5);
        d.ok("ALTER TABLE m RENAME COLUMN b TO body");
        d.ok("RENAME TABLE m TO other");
        d.ok("CREATE TABLE m LIKE other");
        d.ok("INSERT INTO m SELECT * FROM other");
        assert_eq!(entries(&d).len(), 5);
        assert_eq!(d.show_check("m"), "status|OK");
        assert_eq!(d.q("SELECT index_type,collation FROM information_schema.statistics WHERE table_schema='app' AND table_name='m' AND index_name='f'"), "FULLTEXT|NULL");
        d.ok("TRUNCATE TABLE m");
        assert!(entries(&d).is_empty());
        let k = catalog_table_key("app.m");
        let mut bytes = d.get(&k).unwrap();
        assert!(bytes[4..].starts_with(b"/*nadb-fulltext-1*/"));
        assert_eq!(needs(&k, &bytes), 1);
        bytes[4 + b"/*nadb-fulltext-".len()] = b'2';
        d.put(k, bytes);
        assert!(matches!(Catalog::load(&d), Err(e) if e.contains("FULLTEXT version")));
    }

    #[test]
    fn two_indexes_and_varchar() {
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY, a VARCHAR(40), b TEXT, FULLTEXT f(a), FULLTEXT g(b), FULLTEXT h(b))");
        d.ok("INSERT INTO m VALUES (1,'red fox','blue'),(2,'blue','red fox'),(3,NULL,'green')");
        let find = |hint: &str, c: &str, w: &str| {
            let q = format!("SELECT id FROM m {hint} WHERE MATCH({c}) AGAINST('{w}' IN BOOLEAN MODE)");
            let rs = crate::query::explain::explain(&Db::stmt(&q), None, &d.cat(), &d, &mut crate::eval::Ctx::new(1, 1), &d.s).unwrap();
            (d.q(&q), rs.rows[0][6].to_text().unwrap().to_string())
        };
        assert_eq!(find("", "a", "red"), ("1".into(), "f".into()));
        assert_eq!(find("", "b", "red"), ("2".into(), "g".into()));
        assert_eq!(find("USE INDEX(h)", "b", "red"), ("2".into(), "h".into()));
        let words = |d: &Db| { let id = d.cat().get("app.m").unwrap().id; (1..4).map(|i| d.count(&prefix(id, i), &prefix(id, i + 1))).collect::<Vec<_>>() };
        assert_eq!(words(&d), [3, 4, 4]);
        // A change of one column leaves the words of the other alone.
        d.ok("UPDATE m SET a='grey fox' WHERE id=1");
        assert_eq!(find("", "a", "red").0, "");
        assert_eq!(find("", "b", "blue").0, "1");
        d.ok("ALTER TABLE m DROP INDEX h, MODIFY a VARCHAR(80)");
        assert_eq!(find("", "a", "gre*").0, "1");
        assert_eq!(d.show_check("m"), "status|OK");
        d.ok("DELETE FROM m");
        assert_eq!(words(&d), [0, 0, 0]);
    }

    /// Answers of MySQL 9.7.4, after ANALYZE TABLE.
    #[test]
    fn several_columns() {
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY, at TIMESTAMP NULL, a VARCHAR(40), b TEXT, FULLTEXT f(a,b), FULLTEXT g(b))");
        d.ok("INSERT INTO m(id,a,b) VALUES (1,'red fox','blue red'),(2,'red','fox'),(3,NULL,'the fox red'),(4,'green',NULL),(5,'thé','the'),(6,'the','thé')");
        for (sql, want) in [
            ("SELECT id,MATCH(a,b) AGAINST('red fox') s FROM m ORDER BY id", "1|0.2718571722507477, 2|0.1812381148338318, 3|0.1812381148338318, 4|0, 5|0, 6|0"),
            ("SELECT id,MATCH(b,a) AGAINST('red fox') s FROM m WHERE MATCH(b,a) AGAINST('red fox')", "1|0.2718571722507477, 2|0.1812381148338318, 3|0.1812381148338318"),
            ("SELECT id FROM m WHERE MATCH(a,b) AGAINST('\"red fox\"' IN BOOLEAN MODE)", "1"),
            ("SELECT id FROM m WHERE MATCH(a,b) AGAINST('\"red fox\"@2' IN BOOLEAN MODE) ORDER BY id", "1, 2, 3"),
            ("SELECT id FROM m WHERE MATCH(b,a) AGAINST('\"fox blue\"@2' IN BOOLEAN MODE) ORDER BY id", "1"),
            ("SELECT id FROM m WHERE MATCH(b,a) AGAINST('+red -blue' IN BOOLEAN MODE) ORDER BY id", "2, 3"),
            ("SELECT id,MATCH(b) AGAINST('red') FROM m WHERE MATCH(a,b) AGAINST('blue green') ORDER BY id", "1|0.22764469683170319, 4|0"),
            ("SELECT id FROM m WHERE MATCH(a,b) AGAINST('the') ORDER BY id", "5"),
        ] {
            assert_eq!(d.q(sql), want, "{sql}");
        }
        assert!(d.q("SELECT id FROM m WHERE MATCH(a) AGAINST('red')").contains("FULLTEXT index"));
        assert_eq!(d.q("SHOW CREATE TABLE m").matches("FULLTEXT KEY `f` (`a`,`b`)").count(), 1);
        // 'thé the' has the word and 'the thé' has not: the first spelling.
        assert_eq!(entries(&d).len(), 3 + 2 + 2 + 1 + 1);
        d.ok("UPDATE m SET a='grey' WHERE id=1");
        d.ok("UPDATE m SET at='2027-01-01 00:00:00' WHERE id=2");
        assert_eq!(d.q("SELECT id FROM m WHERE MATCH(a,b) AGAINST('+red +blue' IN BOOLEAN MODE)"), "1");
        assert_eq!(d.q("SELECT id FROM m WHERE MATCH(a,b) AGAINST('+red +fox' IN BOOLEAN MODE) ORDER BY id"), "2, 3");
        assert_eq!(d.show_check("m"), "status|OK");
        // 0.1.7 cannot read it, and the table says so.
        let k = crate::catalog::catalog_table_key("app.m");
        let bytes = d.get(&k).unwrap();
        assert!(bytes[4..].starts_with(b"/*nadb-fulltext-2*/"));
        assert_eq!(needs(&k, &bytes), 2);
        d.ok("ALTER TABLE m DROP COLUMN a");
        assert!(d.q("SHOW CREATE TABLE m").contains("FULLTEXT KEY `f` (`b`)"));
        assert_eq!(needs(&k, &d.get(&k).unwrap()), 1);
        assert_eq!(d.show_check("m"), "status|OK");
        d.ok("ALTER TABLE m ADD c VARCHAR(9), DROP INDEX f, ADD FULLTEXT f(c,b)");
        d.ok("CREATE TABLE n LIKE m");
        assert_eq!(needs(&crate::catalog::catalog_table_key("app.n"), &d.get(&crate::catalog::catalog_table_key("app.n")).unwrap()), 2);
        d.ok("DELETE FROM m");
        assert!(entries(&d).is_empty());
        for (sql, why) in [("CREATE TABLE x(a TEXT, FULLTEXT(a,a))", "Duplicate column name 'a'"), ("CREATE TABLE x(a TEXT,b INT, FULLTEXT(a,b))", "not supported")] {
            assert!(d.err(sql).contains(why));
        }
    }

    #[test]
    fn deferred_forms_are_refused() {
        let d = Db::new();
        for sql in ["CREATE TABLE m(b INT, FULLTEXT f(b))", "CREATE TABLE m(b TEXT COLLATE utf8mb4_bin, FULLTEXT f(b))",
            "CREATE TABLE m(b TEXT,c INT,FULLTEXT f(b,c))", "CREATE TABLE m(b TEXT,c TEXT COLLATE utf8mb4_bin,FULLTEXT f(b,c))", "CREATE TABLE m(b TEXT,c TEXT,FULLTEXT f(b,c)) COLLATE utf8mb4_bin", "CREATE TABLE m(b CHAR(9),FULLTEXT f(b))", "CREATE TABLE m(b VARCHAR(9) COLLATE utf8mb4_bin, FULLTEXT f(b))"] {
            assert!(d.err(sql).contains("not supported"));
        }
    }
}
