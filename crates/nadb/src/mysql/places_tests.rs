//! Where the `?` of a statement stand, worked out in one pass: the same as by
//! the way before it, which looked back from each `?` for itself.

use super::{placeholders, Place};

/// The way before, as it was (until 0.1.7).
mod old {
    use super::Place;

    fn counts_rows(toks: &[nadb_sql::lexer::Token], i: usize) -> bool {
        use nadb_sql::lexer::Tok;
        let (mut depth, mut commas) = (0, 0);
        for k in (1..i).rev() {
            match &toks[k].tok {
                Tok::Sym(")") => depth += 1,
                Tok::Sym("(") if depth > 0 => depth -= 1,
                Tok::Sym("(") => {
                    let is = |w: &str| matches!(&toks[k - 1].tok, Tok::Word(x) if x.eq_ignore_ascii_case(w));
                    return commas == 0 && is("NTILE") || commas == 1 && (is("LAG") || is("LEAD") || is("NTH_VALUE"));
                }
                Tok::Sym(",") if depth == 0 => commas += 1,
                _ => {}
            }
        }
        false
    }

    fn sets_variable(toks: &[nadb_sql::lexer::Token], i: usize) -> bool {
        use nadb_sql::lexer::Tok;
        let sym = |i: usize, x: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Sym(s)) if *s == x);
        let word = |i: usize, of: &[&str]| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Word(w)) if of.iter().any(|x| w.eq_ignore_ascii_case(x)));
        let variable = |i: usize| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Word(w)) if w.starts_with('@') && !w.starts_with("@@"));
        let (mut a, mut b) = (i, i + 1);
        loop {
            if a > 1 && word(a - 1, &["SELECT"]) && sym(a - 2, "(") && sym(b, ")") {
                (a, b) = (a - 2, b + 1);
            } else if a > 1 && sym(a - 1, "(") && word(a - 2, &["COALESCE", "IFNULL"]) && sym(b, ",") {
                let mut depth = 1;
                while depth > 0 {
                    depth += i32::from(sym(b, "(")) - i32::from(sym(b, ")"));
                    b += 1;
                    if b >= toks.len() {
                        return false;
                    }
                }
                a -= 2;
            } else if a > 1 && sym(a - 1, "(") && (word(a - 2, &["SELECT"]) || !matches!(toks[a - 2].tok, Tok::Word(_))) && sym(b, ")") {
                (a, b) = (a - 1, b + 1);
            } else {
                break;
            }
        }
        if a == 0 || toks[..a].iter().fold(0, |d, t| d + i32::from(t.tok == Tok::Sym("(")) - i32::from(t.tok == Tok::Sym(")"))) != 0 {
            return false;
        }
        let ends = b >= toks.len() || matches!(toks[b].tok, Tok::End | Tok::Sym("," | ";"));
        if word(0, &["SET"]) {
            return ends && a > 2 && (sym(a - 1, "=") || sym(a - 1, ":=")) && variable(a - 2) && (a == 3 || sym(a - 3, ","));
        }
        let into = |r: std::ops::Range<usize>| r.into_iter().any(|k| word(k, &["INTO"]) && variable(k + 1));
        word(0, &["SELECT"]) && (a == 1 || sym(a - 1, ",") && !(1..a).any(|k| word(k, &["FROM", "INTO"]))) && (ends || word(b, &["INTO", "FROM", "AS"])) && into(b..toks.len())
    }

    fn place(toks: &[nadb_sql::lexer::Token], i: usize) -> Place {
        use nadb_sql::lexer::Tok;
        let word = |t: &Tok, of: &[&str]| matches!(t, Tok::Word(w) if of.iter().any(|x| w.eq_ignore_ascii_case(x)));
        let (mut a, mut b) = (i, i + 1);
        while a > 0 && toks[a - 1].tok == Tok::Sym("(") && toks.get(b).is_some_and(|t| t.tok == Tok::Sym(")")) && !(a > 1 && matches!(toks[a - 2].tok, Tok::Word(_)) && !word(&toks[a - 2].tok, &["BY"])) {
            (a, b) = (a - 1, b + 1);
        }
        // ROWS ? PRECEDING, NTILE(?), LAG(x, ?): a number too.
        if toks.get(i + 1).is_some_and(|t| word(&t.tok, &["PRECEDING", "FOLLOWING"])) || counts_rows(toks, i) {
            return Place::Limit;
        }
        if sets_variable(toks, i) {
            return Place::Kept;
        }
        let ends = toks.get(b).is_none_or(|t| matches!(t.tok, Tok::End | Tok::Sym("," | ")" | ";")) || word(&t.tok, &["ASC", "DESC", "LIMIT", "HAVING", "WITH", "ORDER", "SEPARATOR", "FOR", "OFFSET", "UNION"]));
        if a == 0 || !ends || !(toks[a - 1].tok == Tok::Sym(",") || word(&toks[a - 1].tok, &["BY", "LIMIT", "OFFSET"])) {
            return Place::Plain;
        }
        let mut depth = 0;
        for t in toks[..a].iter().rev() {
            match &t.tok {
                Tok::Sym(")") => depth += 1,
                Tok::Sym("(") if depth == 0 => return Place::Plain,
                Tok::Sym("(") => depth -= 1,
                t if depth == 0 && word(t, &["BY"]) => return Place::Item,
                t if depth == 0 && word(t, &["LIMIT", "OFFSET"]) => return Place::Limit,
                t if depth == 0 && word(t, &["SELECT", "FROM", "WHERE", "SET", "VALUES", "HAVING", "ON"]) => return Place::Plain,
                _ => {}
            }
        }
        Place::Plain
    }

    pub(super) fn places(sql: &str, at: &[usize]) -> Vec<Place> {
        let mut b = sql.as_bytes().to_vec();
        at.iter().for_each(|&i| b[i] = b'0');
        let toks = String::from_utf8(b).ok().and_then(|s| nadb_sql::lexer::tokenize(&s).ok()).unwrap_or_default();
        at.iter().map(|&p| toks.iter().position(|t| t.start == p).map_or(Place::Plain, |i| place(&toks, i))).collect()
    }
}

fn same(q: &str) -> Vec<Place> {
    let at = placeholders(q);
    let new = super::places(q, &at);
    assert_eq!(new, old::places(q, &at), "{q}");
    new
}

#[test]
fn one_pass_finds_what_looking_back_found() {
    for q in [
        "SELECT a FROM t WHERE b IN (?, ?, ?) ORDER BY ?, (?) LIMIT ?, ?",
        "SELECT NTILE(?) OVER (ORDER BY a), LAG(a, ?, ?) OVER (ORDER BY ? ROWS ? PRECEDING) FROM t GROUP BY ? HAVING a > ? LIMIT ? OFFSET ?",
        "SET @a = ?, @b = (SELECT ?), @c = COALESCE(?, (1)), sql_mode = ?",
        "SELECT ?, ? INTO @a, @b",
        "INSERT INTO t VALUES (?, ?), (?, ?) ON DUPLICATE KEY UPDATE a = ?",
        "/*!40101 SELECT ? */ ORDER BY ?",
    ] {
        same(q);
    }
    // Words in any order, with brackets that do not fit too.
    let words = ["?", "?", "?", "(", "(", ")", ")", ",", ",", "SELECT", "FROM", "WHERE", "ORDER BY", "GROUP BY", "LIMIT", "OFFSET", "NTILE(", "LAG(a,", "LEAD(", "NTH_VALUE(a,",
        "SET", "@a =", "@a :=", "INTO @b", "COALESCE(", "IFNULL(", "VALUES", "HAVING", "ON", "AS", "DESC", "ROWS", "PRECEDING", "UNION", "a", "1", "=", ";"];
    let sets = ["?", "?", "?", "(", "(SELECT", "COALESCE(", ")", ")", ",", ", @c =", "+"];
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 11) as usize % n
    };
    let mut seen = [0usize; 4];
    for _ in 0..100_000 {
        let n = 2 + next(22);
        let first = ["SELECT", "SET", "(", ""][next(4)];
        let q = (0..n).fold(first.to_string(), |q, _| q + " " + words[next(words.len())]);
        same(&q).iter().for_each(|p| seen[*p as usize] += 1);
        // And what gives a variable its value, which that hardly ever makes.
        let (first, last) = [("SET @a =", ""), ("SET @a = 1, @b :=", ""), ("SELECT", "INTO @a"), ("SELECT 1,", "INTO @a, @b FROM t")][next(4)];
        let q = (0..1 + next(6)).fold(first.to_string(), |q, _| q + " " + sets[next(sets.len())]) + " " + last;
        same(&q).iter().for_each(|p| seen[*p as usize] += 1);
    }
    assert!(seen.iter().all(|n| *n > 1000), "each place has to come up: {seen:?}");
}

/// Ten times as many take about ten times as long, not a hundred times.
#[test]
fn a_long_list_is_not_slow() {
    let took = |rows: usize| {
        let q = format!("INSERT INTO t (a, b, c, d) VALUES {}", vec!["(?, ?, ?, ?)"; rows].join(", "));
        let at = placeholders(&q);
        (0..5).map(|_| { let t = std::time::Instant::now(); assert_eq!(super::places(&q, &at).len(), rows * 4); t.elapsed() }).min().unwrap()
    };
    let (few, many) = (took(500), took(5000));
    println!("2,000 places: {few:?}, 20,000: {many:?}");
    assert!(many < few * 40, "2,000 places took {few:?} and 20,000 {many:?}");
}
