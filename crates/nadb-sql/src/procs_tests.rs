use super::*;

fn made(sql: &str, mode: &str) -> Procedure {
    let c = read(&crate::ansi::read(sql, Some(mode)).unwrap(), "d").unwrap_or_else(|e| panic!("{}: {}", sql, e));
    let raw = Procedure::encode(&c, &c.place(&Session { database: "d".into(), ..Session::default() }).1, "root@%", mode, "2026-01-01 00:00:00.000000");
    let p = Procedure::decode("d", &raw).unwrap_or_else(|e| panic!("{}: {}", sql, e));
    assert!(p.made.same(&c), "{}\n{:?}\n{:?}", sql, p.made, c);
    p
}

/// As the client wrote it, in the mode it wrote it in, and it does the same.
#[test]
fn what_is_kept_reads_back() {
    for (sql, mode) in [
        ("CREATE PROCEDURE a() SELECT \"x\" FROM t", "ANSI_QUOTES"),
        ("CREATE PROCEDURE \"a b\"(IN \"p q\" INT, b CHAR(3)) COMMENT 'it''s \\\\ so' BEGIN SELECT \"p q\" || 'q' || b FROM t; END", "ANSI_QUOTES,PIPES_AS_CONCAT"),
        ("CREATE PROCEDURE a(OUT n INT) SQL SECURITY INVOKER DETERMINISTIC NO SQL BEGIN /* said */ SET n = 1; -- end\n END", ""),
    ] {
        let p = made(sql, mode);
        let (head, tail) = (p.made.text.split_whitespace().next().unwrap(), &p.made.text[p.made.text.len() - 3..]);
        assert!(sql.contains(head) && sql.ends_with(tail), "{}", p.made.text);
        assert!(!p.create_sql().contains(crate::parser::procedure::VAR), "{}", p.create_sql());
    }
    let p = made("CREATE PROCEDURE a(x INT) SELECT x", "");
    assert_eq!(p.create_sql(), "CREATE DEFINER=`root`@`%` PROCEDURE `a`(x INT)\nSELECT x");
    assert!(of_code("d", &match &p.code()[4] { Value::Text(t) => t.clone(), _ => String::new() }).is_ok_and(|q| q == p));
    for n in 0..p.raw.len() {
        assert!(Procedure::decode("d", &p.raw[..n]).is_err(), "cut at {}", n);
    }
}
