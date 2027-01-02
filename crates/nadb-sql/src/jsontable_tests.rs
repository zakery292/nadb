//! JSON_TABLE. Every answer here is MySQL 9.7.4's, asked with the same
//! statement, unless a line says otherwise.

use crate::testkit::Db;

fn db() -> Db {
    let d = Db::new();
    d.ok("CREATE TABLE o (id INT PRIMARY KEY, shop INT, items JSON, note LONGTEXT, KEY (shop))");
    d.ok(r#"INSERT INTO o VALUES (1, 1, '[{"sku":"a","q":2,"tags":["x","y"]},{"sku":"b","q":1,"tags":[]}]', '[{"sku":"n"}]'), (2, 1, '[{"sku":"a","q":5}]', NULL), (3, 2, '[]', '[]'), (4, 2, NULL, NULL), (5, 3, '{"sku":"z","q":"7"}', NULL)"#);
    d.ok("CREATE TABLE p (sku VARCHAR(10) PRIMARY KEY, price DECIMAL(8,2), stock INT)");
    d.ok("INSERT INTO p VALUES ('a', 1.5, 10), ('b', 2.25, 20), ('c', 9, 30)");
    d
}

/// `LINES` of `JSON_TABLE(o.items, '$[*]' COLUMNS (...)) j`.
const LINES: &str = "JSON_TABLE(o.items, '$[*]' COLUMNS (n FOR ORDINALITY, sku VARCHAR(10) PATH '$.sku', q INT PATH '$.q')) j";

fn all(d: &Db, asked: &[(&str, &str)]) {
    for (q, want) in asked {
        assert_eq!(d.q(&q.replace("LINES", LINES)), *want, "{}", q);
    }
}

/// The values `doc` has as `column`, without the brackets.
fn col(d: &Db, column: &str, doc: &str) -> String {
    d.q(&format!("SELECT a FROM JSON_TABLE('{}', '$[*]' COLUMNS (a {})) j", doc, column))
}

#[test]
fn rows_numbers_and_nested_columns() {
    all(&db(), &[
        ("SELECT * FROM JSON_TABLE('[3, 4]', '$[*]' COLUMNS (n FOR ORDINALITY, v INT PATH '$')) AS j", "1|3, 2|4"),
        ("SELECT * FROM JSON_TABLE('{\"a\": 1}', '$' COLUMNS (a INT PATH '$.a', b CHAR(3) PATH '$.b', c INT EXISTS PATH '$.a', d INT EXISTS PATH '$.b')) j", "1|NULL|1|0"),
        ("SELECT * FROM JSON_TABLE(NULL, '$[*]' COLUMNS (v INT PATH '$')) j", ""),
        ("SELECT * FROM JSON_TABLE('[]', '$[*]' COLUMNS (v INT PATH '$')) j", ""),
        // The numbers begin anew under each parent.
        ("SELECT * FROM JSON_TABLE('[{\"a\":1,\"b\":[11,12]},{\"a\":2,\"b\":[]},{\"a\":3,\"b\":[31]}]', '$[*]' COLUMNS (n FOR ORDINALITY, a INT PATH '$.a', NESTED PATH '$.b[*]' COLUMNS (m FOR ORDINALITY, b INT PATH '$'))) j", "1|1|1|11, 1|1|2|12, 2|2|NULL|NULL, 3|3|1|31"),
        // Two beside each other: one's rows, then the other's.
        ("SELECT * FROM JSON_TABLE('[{\"b\":[1,2],\"c\":[3]},{\"c\":[4]},{}]', '$[*]' COLUMNS (n FOR ORDINALITY, NESTED PATH '$.b[*]' COLUMNS (b INT PATH '$'), NESTED PATH '$.c[*]' COLUMNS (c INT PATH '$'))) j", "1|1|NULL, 1|2|NULL, 1|NULL|3, 2|NULL|4, 3|NULL|NULL"),
        ("SELECT * FROM JSON_TABLE('{\"a\":{\"x\":1},\"b\":[{\"x\":2}]}', '$**.x' COLUMNS (x INT PATH '$')) j", "1, 2"),
        ("SELECT * FROM JSON_TABLE('[1,2,3,4]', '$[1 to last-1]' COLUMNS (x INT PATH '$')) j", "2, 3"),
    ]);
}

#[test]
fn a_value_as_a_column() {
    let d = db();
    for (ty, doc, want) in [
        ("INT PATH '$'", r#"["+5", " 7", "7 ", "1.4", "", 2.5, 3.5, true, null, 4000000000, [1]]"#, "5, 7, NULL, NULL, NULL, 2, 4, 1, NULL, NULL, NULL"),
        ("BIGINT UNSIGNED PATH '$'", r#"["-5", -1, 18446744073709551615]"#, "18446744073709551611, NULL, 18446744073709551615"),
        ("DECIMAL(5,2) PATH '$'", r#"["1.239", 1e2, 1000, "x", true]"#, "1.24, 100.00, NULL, NULL, 1.00"),
        ("DOUBLE PATH '$'", r#"["", "1e2", "1 ", 1.5]"#, "0, 100, NULL, 1.5"),
        ("VARCHAR(3) PATH '$'", r#"["abc", "abcd", "abc  ", 12, 1234, true, "é\\"x", {"a":1}]"#, "abc, NULL, abc, 12, NULL, NULL, é\"x, NULL"),
        ("JSON PATH '$'", r#"["a", 1, null, {"b":1,"a":2}]"#, r#""a", 1, NULL, {"a": 2, "b": 1}"#),
        ("JSON PATH '$[*]'", "[[1,2],[3],[]]", "[1, 2], 3, NULL"),
        ("INT PATH '$[*]'", "[[1,2],[3],[]]", "NULL, 3, NULL"),
        ("DATE PATH '$'", r#"["2024-02-29", "2023-02-29", "0000-00-00", "x"]"#, "2024-02-29, NULL, NULL, NULL"),
        ("DATETIME(1) PATH '$'", r#"["2024-02-29 10:11:12.25"]"#, "2024-02-29 10:11:12.3"),
        ("TIME PATH '$'", r#"["10:11:12abc", "1:2", "x", 101112]"#, "10:11:12, 01:02:00, NULL, 10:11:12"),
        ("ENUM('a','b') PATH '$'", r#"["a", "B", 2]"#, "a, b, b"),
        ("SET('a','b') PATH '$'", r#"["b,a", "a,z", "z"]"#, "a,b, a, NULL"),
        ("INT PATH '$' NULL ON EMPTY DEFAULT '7' ON ERROR", r#"["x", 1]"#, "7, 1"),
        ("INT PATH '$.a' DEFAULT '7' ON EMPTY", r#"[{}, {"a":null}, {"a":"x"}]"#, "7, NULL, NULL"),
        ("INT PATH '$' ERROR ON ERROR", r#"["x"]"#, "ERR Invalid JSON value for CAST to INTEGER from column a at row 1"),
        ("TINYINT PATH '$' ERROR ON ERROR", "[300]", "ERR Value is out of range for JSON_TABLE's column 'a'"),
        ("INT PATH '$' ERROR ON ERROR", "[[1]]", "ERR Can't store an array or an object in the scalar JSON_TABLE column 'a'"),
        ("INT PATH '$.a' ERROR ON EMPTY", "[1]", "ERR Missing value for JSON_TABLE column 'a'"),
        ("INT PATH '$' DEFAULT '[1]' ON ERROR", "[1]", "ERR Invalid default value for 'a'"),
        ("ENUM('a','b') PATH '$'", r#"["c", ""]"#, ", "),
        ("ENUM('a','b') PATH '$' ERROR ON ERROR", r#"["c"]"#, "ERR Value is out of range for JSON_TABLE's column 'a'"),
        ("ENUM('a','b') PATH '$' ERROR ON ERROR", r#"[""]"#, "ERR Value is out of range for JSON_TABLE's column 'a'"),
        ("ENUM('a','','b') PATH '$' ERROR ON ERROR", r#"["", "b"]"#, ", b"),
        ("ENUM('a','b') PATH '$' DEFAULT '5' ON ERROR", "[]", "ERR Value is out of range for JSON_TABLE's column 'a'"),
        ("VARCHAR(9) PATH '$.a' DEFAULT 'null' ON EMPTY", "[1]", "null"),
    ] {
        assert_eq!(col(&d, ty, doc), want, "{} of {}", ty, doc);
    }
}

#[test]
fn joined_to_what_stands_before_it() {
    all(&db(), &[
        ("SELECT o.id, j.*, p.price * j.q FROM o JOIN LINES JOIN p ON p.sku = j.sku ORDER BY o.id, j.n", "1|1|a|2|3.00, 1|2|b|1|2.25, 2|1|a|5|7.50"),
        ("SELECT o.id, j.sku FROM o, LINES WHERE o.id = 1", "1|a, 1|b"),
        ("SELECT o.id, j.sku FROM o LEFT JOIN LINES ON TRUE ORDER BY o.id, j.sku", "1|a, 1|b, 2|a, 3|NULL, 4|NULL, 5|NULL"),
        ("SELECT o.id, j.sku FROM o LEFT JOIN LINES ON j.q > 1 WHERE o.shop < 3 ORDER BY o.id", "1|a, 2|a, 3|NULL, 4|NULL"),
        // The table it reads is never put behind it, whatever is smaller.
        ("SELECT STRAIGHT_JOIN o.id, j.sku FROM p JOIN o JOIN LINES ON j.sku = p.sku WHERE p.sku = 'b'", "1|b"),
        ("SELECT p.sku, SUM(j.q) s FROM p LEFT JOIN (o JOIN LINES) ON j.sku = p.sku GROUP BY p.sku ORDER BY 1", "a|7, b|1, c|NULL"),
        ("SELECT o.id, a.sku, b.tag FROM o, JSON_TABLE(o.items, '$[*]' COLUMNS (sku VARCHAR(10) PATH '$.sku', tags JSON PATH '$.tags')) a, JSON_TABLE(a.tags, '$[*]' COLUMNS (tag VARCHAR(10) PATH '$')) b ORDER BY 1, 2, 3", "1|a|x, 1|a|y"),
        ("SELECT o.id, j.v FROM JSON_TABLE('[1,3,9]', '$[*]' COLUMNS (v INT PATH '$')) j LEFT JOIN o ON o.id = j.v ORDER BY v", "1|1, 3|3, NULL|9"),
        ("SELECT o.id, k.name FROM o, JSON_TABLE(JSON_KEYS(o.items), '$[*]' COLUMNS (name VARCHAR(10) PATH '$')) k ORDER BY 1, 2", "5|q, 5|sku"),
        // Once for each row, by its number, also where two have the same document.
        ("SELECT a.id, b.id, j.v FROM o a JOIN o b ON b.id = a.id + 1, JSON_TABLE(JSON_ARRAY(a.id, a.shop), '$[0]' COLUMNS (v INT PATH '$')) j WHERE a.id < 4 ORDER BY 1", "1|2|1, 2|3|2, 3|4|3"),
        ("SELECT a.id, b.id, j.v FROM o a JOIN o b ON b.id = a.id + 1, JSON_TABLE(JSON_ARRAY(a.id, b.id), '$[1]' COLUMNS (v INT PATH '$')) j WHERE a.id < 4 ORDER BY 1", "1|2|2, 2|3|3, 3|4|4"),
        // An index has only the keys, the document is not in it.
        ("SELECT o.shop, j.sku FROM o USE INDEX (shop), LINES WHERE o.shop = 1 ORDER BY 2", "1|a, 1|a, 1|b"),
    ]);
}

#[test]
fn within_other_queries() {
    let d = db();
    all(&d, &[
        ("SELECT id FROM o WHERE EXISTS (SELECT * FROM LINES WHERE j.q > 4) ORDER BY id", "2"),
        ("SELECT id, (SELECT SUM(j.q) FROM LINES) FROM o ORDER BY id", "1|3, 2|5, 3|NULL, 4|NULL, 5|NULL"),
        ("SELECT id FROM o WHERE id IN (SELECT v FROM JSON_TABLE('[1,3,9]', '$[*]' COLUMNS (v INT PATH '$')) j) ORDER BY 1", "1, 3"),
        ("WITH l AS (SELECT o.id, j.sku FROM o, LINES) SELECT a.id, b.id FROM l a JOIN l b ON a.sku = b.sku ORDER BY 1, 2", "1|1, 1|1, 1|2, 2|1, 2|2"),
        ("SELECT o.id, l.* FROM o, LATERAL (SELECT MAX(q) m FROM LINES) l ORDER BY id", "1|2, 2|5, 3|NULL, 4|NULL, 5|NULL"),
        ("SELECT v FROM JSON_TABLE('[1,2]', '$[*]' COLUMNS (v INT PATH '$')) j UNION ALL SELECT 9", "1, 2, 9"),
        ("SELECT v, ROW_NUMBER() OVER (ORDER BY v) FROM JSON_TABLE('[3,1]', '$[*]' COLUMNS (v INT PATH '$')) j ORDER BY v", "1|1, 3|2"),
    ]);
    d.ok(&format!("CREATE VIEW w AS SELECT o.id, j.sku, j.q FROM o, {}", LINES));
    all(&d, &[("SELECT * FROM w WHERE q > 1 ORDER BY id", "1|a|2, 2|a|5"), ("SELECT COUNT(*) FROM w", "3")]);
}

#[test]
fn writes_that_read_one() {
    let d = db();
    let sku = "JSON_TABLE('[{\"s\":\"a\",\"d\":4},{\"s\":\"new\"}]', '$[*]' COLUMNS (s VARCHAR(10) PATH '$.s', d INT PATH '$.d' DEFAULT '1' ON EMPTY)) j";
    d.ok(&format!("INSERT INTO p SELECT j.s, 3, j.d FROM {} ON DUPLICATE KEY UPDATE stock = p.stock + j.d", sku));
    assert_eq!(d.q("SELECT * FROM p ORDER BY sku"), "a|1.50|14, b|2.25|20, c|9.00|30, new|3.00|1");
    d.ok(&format!("UPDATE p JOIN {} ON j.s = p.sku SET p.stock = p.stock - j.d", sku));
    assert_eq!(d.q("SELECT stock FROM p ORDER BY sku"), "10, 20, 30, 0");
    d.ok(&format!("UPDATE p, o, {} SET p.stock = p.stock - 100 WHERE j.sku = p.sku AND o.id = 2", LINES));
    assert_eq!(d.q("SELECT stock FROM p ORDER BY sku"), "-90, 20, 30, 0");
    d.ok(&format!("DELETE p FROM p JOIN {} ON j.s = p.sku", sku));
    d.ok("DELETE FROM p WHERE sku IN (SELECT s FROM JSON_TABLE('[\"c\"]', '$[*]' COLUMNS (s VARCHAR(10) PATH '$')) j)");
    assert_eq!(d.q("SELECT sku FROM p"), "b");
    assert_eq!(d.err(&format!("UPDATE p JOIN {} ON TRUE SET j.d = 1", sku)), "The target table j of the UPDATE is not updatable");
    d.ok("CREATE TABLE made AS SELECT * FROM JSON_TABLE('[1]', '$[*]' COLUMNS (n FOR ORDINALITY, v SMALLINT PATH '$', s VARCHAR(3) PATH '$')) j");
    let made = d.q("SHOW CREATE TABLE made");
    assert!(made.contains("`n` bigint") && made.contains("`v` smallint") && made.contains("`s` varchar(3)"), "{}", made);
}

#[test]
fn refused_as_mysql_refuses() {
    let d = db();
    for (q, want) in [
        ("SELECT * FROM JSON_TABLE(zz, '$' COLUMNS (v INT PATH '$')) j", "ERR Unknown column 'zz' in 'a table function argument'"),
        ("SELECT * FROM JSON_TABLE(o.items, '$' COLUMNS (v INT PATH '$')) j, o", "ERR Unknown table 'o' in a table function argument"),
        ("SELECT * FROM o a, o b, JSON_TABLE(items, '$' COLUMNS (v INT PATH '$')) j", "ERR Column 'items' in a table function argument is ambiguous"),
        ("SELECT * FROM JSON_TABLE('[1', '$' COLUMNS (v INT PATH '$')) j", "ERR Invalid JSON text in argument 1 to function json_table: \"Missing a comma or ] after an array element.\" at position 2"),
        ("SELECT * FROM JSON_TABLE(5, '$' COLUMNS (v INT PATH '$')) j", "ERR Invalid data type for JSON data in argument 1 to function json_table; a JSON string or JSON type is required."),
        // nadb's own: the table is outside the brackets.
        ("SELECT * FROM o LEFT JOIN (p JOIN JSON_TABLE(o.items, '$[*]' COLUMNS (v INT PATH '$')) j) ON TRUE", "ERR JSON_TABLE in brackets that names a table outside them is not supported yet"),
    ] {
        assert_eq!(d.q(q), want, "{}", q);
    }
    for (q, want) in [
        ("SELECT * FROM JSON_TABLE('[1]', '$' COLUMNS (v INT PATH '$'))", "Every table function must have an alias"),
        ("SELECT * FROM JSON_TABLE('[1]', '$' COLUMNS (v INT PATH 'x')) j", "Invalid JSON path expression"),
        ("SELECT * FROM JSON_TABLE((SELECT '[1]'), '$' COLUMNS (v INT PATH '$')) j", "Incorrect arguments to JSON_TABLE"),
        ("SELECT * FROM JSON_TABLE('[1]', '$' COLUMNS (v INT PATH '$', v INT PATH '$')) j", "Duplicate column name 'v'"),
        ("SELECT * FROM JSON_TABLE('[1]', '$' COLUMNS (v INT PATH '$' DEFAULT 7 ON EMPTY)) j", "takes a text in quotes"),
        ("SELECT * FROM JSON_TABLE('[1]', '$' COLUMNS (v INT NOT NULL PATH '$')) j", "only a character set and a collation"),
        ("SELECT * FROM JSON_TABLE('[1]', '$' COLUMNS ()) j", "expected a name"),
    ] {
        let e = crate::parse_in(q, "app").err().map_or_else(|| d.q(q), |e| e.to_string());
        assert!(e.contains(want), "{}: {}", q, e);
    }
}

#[test]
fn texts_compare_as_the_connection_does() {
    let mut d = db();
    let q = "SELECT v = 'a ' FROM JSON_TABLE('[\"a\"]', '$[*]' COLUMNS (v VARCHAR(5) PATH '$')) j";
    assert_eq!(d.q(q), "0");
    d.s.rare.names = crate::rare::connection("utf8mb4_unicode_ci").unwrap();
    assert_eq!(d.q(q), "1");
    assert_eq!(d.q(&q.replace("(5)", "(5) COLLATE utf8mb4_0900_ai_ci")), "0");
}

#[test]
fn what_it_holds_is_counted_and_given_back() {
    // (Of the connection's own ceiling, which no other test can meet.)
    struct Ceiling(usize);
    impl Drop for Ceiling {
        fn drop(&mut self) {
            crate::query::console::BUFFER_LIMIT.set(self.0);
        }
    }
    let d = db();
    let many = format!("[{}]", vec!["1"; 20_000].join(","));
    let asks = [
        format!("SELECT COUNT(*) FROM JSON_TABLE('{}', '$[*]' COLUMNS (v INT PATH '$')) j", many),
        format!("SELECT COUNT(*) FROM JSON_TABLE('{}', '$**.a' COLUMNS (v INT PATH '$')) j", many),
    ];
    assert_eq!(d.q(&asks[0]), "20000");
    assert_eq!(d.q(&asks[1]), "0");
    let _back = Ceiling(crate::query::console::BUFFER_LIMIT.replace(200_000));
    for q in &asks {
        assert!(d.q(q).starts_with("ERR Too much data to hold"), "{}", &q[..40]);
    }
    assert_eq!(d.q("SELECT COUNT(*) FROM JSON_TABLE('[1,2]', '$[*]' COLUMNS (v INT PATH '$')) j"), "2");
}

/// The document is asked for some times for each row before it, never for each
/// row that comes of it: whatever key that row has, or none.
#[test]
fn work_grows_with_the_document_not_its_square() {
    const ITEMS: usize = 1000;
    let d = Db::new();
    let doc = format!("[{}]", vec![r#"{"sku":"abc","q":1}"#; ITEMS].join(","));
    let keys = [
        ("i", "k INT PRIMARY KEY, doc JSON", "1"),
        ("u", "k CHAR(36) PRIMARY KEY, doc JSON", "'a'"),
        ("two", "k CHAR(36), i INT DEFAULT 7, doc JSON, PRIMARY KEY (k, i)", "'a'"),
        ("none", "k INT, doc LONGTEXT", "1"),
        ("stamp", "k TIMESTAMP(3) PRIMARY KEY, doc MEDIUMTEXT", "'2024-01-02 03:04:05.678'"),
    ];
    let j = "JSON_TABLE(x.doc, '$[*]' COLUMNS (q INT PATH '$.q')) j";
    let asked = |q: &str, want: &str| {
        crate::query::COPIED.set(0);
        assert_eq!(d.q(q), want, "{}", q);
        let (copied, most) = (crate::query::COPIED.get(), 12 * doc.len());
        assert!(copied < most, "{} bytes, at most {}: {}", copied, most, q);
    };
    for (t, columns, k) in keys {
        d.ok(&format!("CREATE TABLE {} ({})", t, columns));
        d.ok(&format!("INSERT INTO {} (k, doc) VALUES ({}, '{}')", t, k, doc));
        asked(&format!("SELECT COUNT(*), SUM(j.q) FROM {} x JOIN {}", t, j), "1000|1000");
        asked(&format!("SELECT COUNT(*), SUM(j.q) FROM {} x LEFT JOIN {} ON TRUE", t, j), "1000|1000");
        asked(&format!("SELECT COUNT(*), SUM(j.q) FROM (SELECT 1 a) o LEFT JOIN {} x ON TRUE JOIN {}", t, j), "1000|1000");
        asked(&format!("WITH x AS (SELECT * FROM {}) SELECT COUNT(*), SUM(j.q) FROM x JOIN {}", t, j), "1000|1000");
        asked(&format!("SELECT COUNT(*), SUM(l.q) FROM {} x JOIN LATERAL (SELECT j.q FROM {}) l", t, j), "1000|1000");
    }
    asked(&format!("WITH RECURSIVE x AS (SELECT 1 n, doc FROM u UNION ALL SELECT n + 1, '[]' FROM x JOIN {} WHERE n < 2) SELECT COUNT(*) FROM x", j), "1001");
    d.ok("CREATE TABLE sums (k CHAR(36) PRIMARY KEY, n INT)");
    d.ok("INSERT INTO sums VALUES ('a', 0)");
    d.ok(&format!("UPDATE sums JOIN (SELECT x.k, SUM(j.q) n FROM u x JOIN {} GROUP BY x.k) y ON y.k = sums.k SET sums.n = y.n", j));
    assert_eq!(d.q("SELECT n FROM sums"), "1000");
}

/// Which row it is, whatever its key is made of.
#[test]
fn rows_are_told_apart() {
    let mut d = Db::new();
    let j = "JSON_TABLE(x.doc, '$[*]' COLUMNS (v INT PATH '$')) j";
    for (columns, rows, want) in [
        ("k VARCHAR(9) COLLATE utf8mb4_bin PRIMARY KEY, doc JSON", "('a', '[1]'), ('A', '[2]')", "1, 2"),
        ("k VARCHAR(9) COLLATE latin1_swedish_ci PRIMARY KEY, doc JSON", "('a', '[1]'), ('B', '[2]')", "1, 2"),
        ("k VARBINARY(4) PRIMARY KEY, doc JSON", "(x'FF', '[1]'), (x'FE', '[2]'), (x'EFBFBD', '[3]')", "1, 2, 3"),
        ("k INT, doc JSON", "(1, '[1]'), (1, '[1]'), (NULL, '[2]')", "1, 1, 2"),
        ("k DECIMAL(4,2) PRIMARY KEY, doc JSON", "(1.5, '[1]'), (1.25, '[2]')", "1, 2"),
        ("k DOUBLE PRIMARY KEY, doc JSON", "(0.1, '[1]'), (1e300, '[2]')", "1, 2"),
        ("k ENUM('x','y') PRIMARY KEY, doc JSON", "('x', '[1]'), ('y', '[2]')", "1, 2"),
        ("k BIT(9) PRIMARY KEY, doc JSON", "(b'1', '[1]'), (b'100000001', '[2]')", "1, 2"),
        ("k INT(4) ZEROFILL PRIMARY KEY, doc JSON", "(1, '[1]'), (2, '[2]')", "1, 2"),
        ("k DATE, l TIME(2), doc JSON, PRIMARY KEY (k, l)", "('2024-01-01', '10:00:00.5', '[1]'), ('2024-01-01', '10:00:00.51', '[2]')", "1, 2"),
    ] {
        d.ok(&format!("CREATE TABLE x ({})", columns));
        d.ok(&format!("INSERT INTO x VALUES {}", rows));
        assert_eq!(d.q(&format!("SELECT v FROM x JOIN {} ORDER BY v", j)), want, "{}", columns);
        assert_eq!(d.q(&format!("SELECT j.v FROM (SELECT 1 a) o LEFT JOIN x ON TRUE LEFT JOIN {} ON TRUE ORDER BY v", j)), want, "{}", columns);
        assert_eq!(d.q(&format!("SELECT j.v FROM (SELECT * FROM x) x JOIN {} ORDER BY v", j)), want, "{}", columns);
        assert_eq!(d.q(&format!("SELECT l.v FROM x, LATERAL (SELECT SUM(v) v FROM {}) l ORDER BY 1", j)), want, "{}", columns);
        // The same with one document for all: they share what comes of it.
        d.ok("UPDATE x SET doc = '[7,8]'");
        let n = want.split(", ").count() * 2;
        for from in ["x JOIN", "(SELECT * FROM x) x JOIN", "(SELECT 1 a) o LEFT JOIN x ON TRUE JOIN"] {
            assert_eq!(d.q(&format!("SELECT COUNT(*), SUM(v = 7) FROM {} {}", from, j)), format!("{}|{}", n, n / 2), "{} {}", columns, from);
            assert_eq!(d.q(&format!("SELECT COUNT(*), SUM(v = 7) FROM {} LATERAL (SELECT v FROM {}) l", from, j)), format!("{}|{}", n, n / 2), "{} {}", columns, from);
        }
        d.ok("DROP TABLE x");
    }
    // No row at all on the LEFT JOIN's right, yet a document.
    d.ok("CREATE TABLE x (k VARCHAR(9) PRIMARY KEY, doc JSON)");
    assert_eq!(d.q("SELECT o.a, j.v FROM (SELECT 1 a UNION SELECT 2) o LEFT JOIN x ON TRUE JOIN JSON_TABLE(COALESCE(x.doc, '[8,9]'), '$[*]' COLUMNS (v INT PATH '$')) j ORDER BY 1, 2"), "1|8, 1|9, 2|8, 2|9");
    // The columns that number the rows are nobody's.
    assert_eq!(d.q("SELECT * FROM (SELECT 1 a) o NATURAL JOIN (SELECT 1 a UNION ALL SELECT 1) p JOIN JSON_TABLE(JSON_ARRAY(o.a, p.a), '$[*]' COLUMNS (v INT PATH '$')) j"), "1|1, 1|1, 1|1, 1|1");
    // Two hours of one time of the clock.
    crate::tz::tests::zones(&mut d);
    for (t, key) in [("y", "PRIMARY KEY"), ("z", "")] {
        d.ok(&format!("CREATE TABLE {} (k TIMESTAMP {}, doc JSON)", t, key));
        d.ok(&format!("INSERT INTO {} VALUES ('2026-10-25 00:30:00', '[1]'), ('2026-10-25 01:30:00', '[2]')", t));
    }
    crate::tz::tests::at(&mut d, "Europe/London");
    for t in ["y", "z"] {
        assert_eq!(d.q(&format!("SELECT x.k, v FROM {} x JOIN {} ORDER BY v", t, j)), "2026-10-25 01:30:00|1, 2026-10-25 01:30:00|2");
        assert_eq!(d.q(&format!("SELECT v FROM (SELECT 1 a) o LEFT JOIN {} x ON TRUE JOIN {} ORDER BY v", t, j)), "1, 2");
    }
}

/// (A document over 32 MiB had no key, so all of them had one.)
#[test]
fn very_long_documents_are_told_apart() {
    let d = Db::new();
    d.ok("CREATE TABLE e (k CHAR(36) PRIMARY KEY, a LONGTEXT)");
    for (k, c, n) in [("a", "x", 1), ("b", "y", 2)] {
        d.ok(&format!("INSERT INTO e VALUES ('{}', CONCAT('[\"', REPEAT('{}', 34000000), '\",{}]'))", k, c, n));
    }
    assert_eq!(d.q("SELECT e.k, j.v FROM e JOIN JSON_TABLE(e.a, '$[1]' COLUMNS (v INT PATH '$')) j ORDER BY 1"), "a|1, b|2");
    assert_eq!(d.q("SELECT e.k, l.v FROM e, LATERAL (SELECT RIGHT(e.a, 2) v) l ORDER BY 1"), "a|1], b|2]");
}

/// (A table held for the recursive part hid the rows of the round before:
/// with any derived table beside it only the first rows came.)
#[test]
fn a_recursive_query_goes_on_beside_a_held_table() {
    let d = db();
    for with in ["x JOIN (SELECT 1 a) d", "(SELECT 1 a) d JOIN x", "x JOIN LATERAL (SELECT x.n a) d", "x JOIN JSON_TABLE('[1]', '$[*]' COLUMNS (q INT PATH '$')) d"] {
        assert_eq!(d.q(&format!("WITH RECURSIVE x AS (SELECT 1 n UNION ALL SELECT n + 1 FROM {} WHERE n < 3) SELECT n FROM x", with)), "1, 2, 3", "{}", with);
    }
    let tree = r#"{"id":1,"kids":[{"id":2,"kids":[{"id":3}]},{"id":4}]}"#;
    assert_eq!(d.q(&format!("WITH RECURSIVE x AS (SELECT CAST('{}' AS JSON) node, 1 depth UNION ALL SELECT j.node, depth + 1 FROM x JOIN JSON_TABLE(x.node, '$.kids[*]' COLUMNS (node JSON PATH '$')) j) SELECT node->'$.id' id, depth FROM x ORDER BY id", tree)), "1|1, 2|2, 3|3, 4|2");
}

/// What is held is for each different value, not for each row that has it:
/// with a connection's ceiling that the rows of each would not fit in.
#[test]
fn equal_values_are_held_once() {
    struct Ceiling(usize);
    impl Drop for Ceiling {
        fn drop(&mut self) {
            crate::query::console::BUFFER_LIMIT.set(self.0);
        }
    }
    let d = Db::new();
    d.ok("CREATE TABLE b (id INT PRIMARY KEY, s TEXT, v INT)");
    d.ok("CREATE TABLE a (id INT PRIMARY KEY, s TEXT, w VARCHAR(20), doc JSON)");
    let doc = format!("[{}]", (0..100).map(|i| i.to_string()).collect::<Vec<_>>().join(","));
    d.ok(&format!("INSERT INTO b VALUES {}", (0..300).map(|i| format!("({i}, 's{}', {i})", i % 3)).collect::<Vec<_>>().join(",")));
    d.ok(&format!("INSERT INTO a VALUES {}", (0..600).map(|i| format!("({i}, 's{}', 'S{}', '{doc}')", i % 3, i % 3)).collect::<Vec<_>>().join(",")));
    let _back = Ceiling(crate::query::console::BUFFER_LIMIT.replace(1_500_000));
    // (Each row's own would be 60,000 rows held.)
    assert!(d.q("SELECT COUNT(*) FROM (SELECT a.id, b.v FROM a JOIN b ON b.s = a.s LIMIT 60000) x").starts_with("ERR Too much data to hold"));
    for (q, want) in [
        ("SELECT COUNT(*), SUM(l.v = a.id) FROM a, LATERAL (SELECT b.v FROM b WHERE b.s = a.s) l", "60000|300"),
        ("SELECT COUNT(*) FROM (SELECT id, s FROM a LIMIT 20000) a, LATERAL (SELECT b.v FROM b WHERE b.s = a.s) l WHERE l.v = a.id", "300"),
        ("SELECT a.s, SUM(l.v) FROM a, LATERAL (SELECT b.v FROM b WHERE b.s = a.s) l GROUP BY a.s ORDER BY 1", "s0|2970000, s1|2990000, s2|3010000"),
        ("SELECT COUNT(*) FROM (SELECT LOWER(w) s FROM a) a LEFT JOIN LATERAL (SELECT b.v FROM b WHERE b.s = a.s) l ON TRUE", "60000"),
        ("SELECT COUNT(*), SUM(j.v) FROM a JOIN JSON_TABLE(a.doc, '$[*]' COLUMNS (v INT PATH '$')) j", "60000|2970000"),
    ] {
        assert_eq!(d.q(q), want, "{}", q);
    }
}

/// The number of a value is asked wherever the order of the tables puts it.
#[test]
fn equal_values_in_another_order_of_the_tables() {
    let d = Db::new();
    d.ok("CREATE TABLE a (k CHAR(36) PRIMARY KEY, n INT, v VARCHAR(20))");
    d.ok("INSERT INTO a VALUES ('k1', 1, 'x'), ('k2', 2, 'y'), ('k3', 2, NULL), ('k4', NULL, 'z'), ('k5', 3, 'x')");
    d.ok("CREATE TABLE b (n INT, l INT, v VARCHAR(20), PRIMARY KEY (n, l))");
    d.ok("INSERT INTO b VALUES (1, 1, 'x'), (1, 2, 'y'), (2, 1, 'z'), (2, 2, NULL), (3, 1, 'x')");
    d.ok("CREATE TABLE c (n INT, v VARCHAR(2000))");
    d.ok("INSERT INTO c VALUES (1, 'x'), (1, 'x'), (NULL, NULL), (2, 'y'), (3, 'z')");
    assert_eq!(d.q("SELECT p.n, q.n, l.m, l.w FROM a p JOIN c q ON p.n = q.n JOIN LATERAL (SELECT z.n m, z.v w FROM b z WHERE z.v = q.v OR z.v = p.v) l ON l.m = p.n WHERE p.n < 3"), "1|1|1|x, 1|1|1|x");
}

/// Rows with the same long value have one run of a LATERAL between them.
#[test]
fn equal_long_values_are_run_once() {
    let d = Db::new();
    d.ok("CREATE TABLE b (n INT, t VARCHAR(9))");
    d.ok("INSERT INTO b VALUES (1, 'a'), (2, 'a'), (3, 'b')");
    d.ok("CREATE TABLE a (id INT PRIMARY KEY, t LONGTEXT)");
    d.ok("INSERT INTO a VALUES (1, 'a'), (2, 'b'), (3, 'a'), (4, NULL), (5, 'z'), (6, 'z'), (7, NULL)");
    assert_eq!(d.q("SELECT a.id, l.n FROM a, LATERAL (SELECT b.n FROM b WHERE b.t = a.t) l ORDER BY 1, 2"), "1|1, 1|2, 2|3, 3|1, 3|2");
    assert_eq!(d.q("SELECT a.id, l.n FROM a LEFT JOIN LATERAL (SELECT SUM(b.n) n FROM b WHERE b.t = a.t) l ON TRUE ORDER BY 1"), "1|3, 2|3, 3|3, 4|NULL, 5|NULL, 6|NULL, 7|NULL");
    // (By a value that differs in each run.)
    assert_eq!(d.q("SELECT COUNT(DISTINCT l.u) FROM a, LATERAL (SELECT CONCAT(a.t, UUID()) u) l"), "3");
}
