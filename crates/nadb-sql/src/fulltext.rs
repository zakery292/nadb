//! InnoDB default-parser word rules for utf8mb4_0900_ai_ci (doc 19).
//! The measured character set and the collation form are both part of the key.

use crate::ast::Expr;
use crate::catalog::{prefix, IdxDef, TableDef};
use crate::collate::Coll;
use crate::value::Value;
use std::collections::BTreeSet;

pub(crate) const MATCH: &str = "\u{1}match";
pub const UNSUPPORTED: &str = "This use of MATCH is not supported yet";

pub(crate) fn predicate(e: &Expr) -> bool {
    match e {
        Expr::Func(n, _) => n == MATCH,
        Expr::Binary(op, a, b) if op == "and" => predicate(a) || predicate(b),
        _ => false,
    }
}

pub const VERSION: u8 = 1;
const WORD: &[u8; 8192] = include_bytes!("weights/fulltext-v1.bin");

// A 0.1.4 reader rejects the FULLTEXT definition itself. Before an
// ALTER swaps definitions, keep a marker that an old view decoder will
// reject (as for triggers). Its name cannot be a SQL view name.
const COPYING: &str = "\0fulltext-copy-";

pub(crate) fn copy_key(old: u32) -> Vec<u8> {
    crate::views::view_key(&format!("{COPYING}{old}"))
}

pub(crate) fn copy_marker(name: &str, value: &[u8]) -> bool {
    name.starts_with(COPYING) && value == [0, VERSION]
}

/// Both a backup catalog and a DDL batch use the same representation.
pub fn needs_feature(key: &[u8], value: &[u8]) -> bool {
    match key.strip_prefix(&[0; 6]) {
        Some([b'T', ..]) => value.get(4..).is_some_and(|s| s.starts_with(b"/*nadb-fulltext-")),
        Some([b'V', name @ ..]) => name.starts_with(COPYING.as_bytes()),
        _ => false,
    }
}

/// Check the actual catalog puts so CREATE LIKE, ALTER and restore all
/// pass the same gate. Once admitted, a copy can finish with a peer down.
pub fn makes(stmt: &crate::ast::Stmt, batch: &crate::exec::Batch) -> bool {
    use crate::ast::Stmt;
    match stmt {
        Stmt::AlterStep => false,
        Stmt::Load(l) if matches!(l.step, crate::load::Step::BeginFulltext) => true,
        _ => batch.changes.iter().take_while(|(k, _)| k.starts_with(&[0; 6]))
            .any(|(k, v)| v.as_deref().is_some_and(|v| needs_feature(k, v))),
    }
}

// The catalog and the in-progress ALTER both store CREATE text. Strip the
// version on load so it cannot leak into SHOW CREATE or a logical dump.
pub(crate) fn versioned(t: &TableDef, sql: String) -> String {
    if t.indexes.iter().any(|i| i.fulltext) {
        format!("/*nadb-fulltext-{VERSION}*/ {sql}")
    } else {
        sql
    }
}

pub(crate) fn unversioned<'a>(t: &TableDef, sql: &'a str) -> Result<&'a str, String> {
    if t.indexes.iter().any(|i| i.fulltext) {
        return sql.strip_prefix(&format!("/*nadb-fulltext-{VERSION}*/ "))
            .ok_or_else(|| format!("Unknown FULLTEXT version for {}", t.name));
    }
    Ok(sql)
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
    let text = match &vals[ix.parts[0].col] {
        Value::Text(s) => s.as_str(),
        _ => "",
    };
    charge(0, text.len());
    let start = prefix(t.id, ix.id);
    stored(text).map(move |word| {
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
    let i = ix.parts[0].col;
    if old_pk == pk && old[i] == new[i] {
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
    let mut words: Vec<_> = parts(text).filter(|w| (3..=84).contains(&w.chars().count())).map(|w| (Coll::Ai.form(w), !stop(w))).collect();
    words.sort_by(|a, b| a.0.cmp(&b.0));
    words.dedup_by(|a, b| a.0 == b.0);
    words.into_iter().filter_map(|(word, keep)| keep.then_some(word))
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
        // MySQL accepts punctuation after the final wildcard.
        let text = text.trim_end_matches(['.', ',', '%']).trim_end_matches([' ', '\n']);
        let stem = text.strip_suffix('*');
        let rest = stem.unwrap_or(text);
        if text == "*" || text.contains("**") {
            return Err("You have an error in your SQL syntax in the full-text search".into());
        }
        if rest.contains(['*', '+', '-', '~', '@', '<', '>', '(', ')', '"']) {
            return Err("This full-text Boolean operator is not supported yet".into());
        }
        let mut words = rest.split([' ', '\n', '%']).flat_map(|unit| {
            // Other separators continue this term, including tab and CR:
            // "foo.b*" prefixes foo, while "foo b*" prefixes b.
            parts(unit).enumerate().filter_map(|(i, w)| (i == 0 || w.chars().count() >= 3).then_some(w))
        }).collect::<Vec<_>>();
        let prefix = if stem.is_some() { words.pop().map(|w| Coll::Ai.form_start(w)) } else { None };
        let exact = words.into_iter().map(|w| Coll::Ai.form(w)).collect();
        Ok(Self { exact, prefix })
    }

    pub fn matches(&self, text: &str) -> bool {
        let hit = |w: &str| self.exact.contains(w) || self.prefix.as_ref().is_some_and(|p| w.starts_with(p));
        // Only a non-ASCII spelling could collide with an accented
        // stopword. For ASCII we may decide on the first matching token.
        if text.is_ascii() {
            let weights = Coll::ascii_ai();
            let mut buf = [0u8; 84];
            for word in parts(text).filter(|w| (3..=84).contains(&w.len()) && !stop(w)) {
                let form = &mut buf[..word.len()];
                for (b, &c) in form.iter_mut().zip(word.as_bytes()) {
                    *b = weights[c as usize];
                }
                if form.iter().any(|&b| b == 0 || b >= 128) {
                    if hit(&Coll::Ai.form(word)) { return true; }
                } else if hit(std::str::from_utf8(form).expect("ASCII weights")) {
                    return true;
                }
            }
            return false;
        }
        stored(text).any(|w| hit(&w))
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
    fn boolean_separators_and_trailing_punctuation() {
        for sep in [' ', '\n', '%', '\t', '\r', '\x0b', '\x0c'] {
            let q = Search::parse(&format!("red{sep}fo*")).unwrap();
            let fresh = matches!(sep, ' ' | '\n' | '%');
            assert_eq!(q.matches("fox"), fresh, "{sep:?}");
            assert_eq!(q.matches("reddish"), !fresh, "{sep:?}");
        }
        for s in ["re*.", "re*,", "re*%"] {
            assert!(Search::parse(s).unwrap().matches("red"));
        }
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

#[cfg(test)]
mod maintenance {
    use super::{copy_key, needs_feature};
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
        assert!(d.err("SELECT MATCH(b) AGAINST('red' IN BOOLEAN MODE) FROM m").contains("not supported"));
        assert!(d.err("SELECT id FROM m WHERE MATCH(b) AGAINST('red')").contains("not supported"));
        assert!(d.q("SELECT id FROM m WHERE MATCH(b) AGAINST('+red' IN BOOLEAN MODE)").contains("not supported"));
        assert!(d.q("SELECT id FROM m WHERE MATCH(b) AGAINST('foo**' IN BOOLEAN MODE)").contains("syntax"));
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
        assert!(needs_feature(&marker, &bytes));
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
        assert!(needs_feature(&k, &bytes));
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

    #[test]
    fn deferred_forms_are_refused() {
        let d = Db::new();
        for sql in ["CREATE TABLE m(b INT, FULLTEXT f(b))", "CREATE TABLE m(b TEXT COLLATE utf8mb4_bin, FULLTEXT f(b))",
            "CREATE TABLE m(b TEXT,c TEXT,FULLTEXT f(b,c))", "CREATE TABLE m(b CHAR(9),FULLTEXT f(b))", "CREATE TABLE m(b VARCHAR(9) COLLATE utf8mb4_bin, FULLTEXT f(b))"] {
            assert!(d.err(sql).contains("not supported"));
        }
    }
}
