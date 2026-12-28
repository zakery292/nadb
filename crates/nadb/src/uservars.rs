//! `@v := expr` in a statement. What can be answered with certainty is
//! rewritten to a statement without it: a SELECT that reads no table, item
//! by item, and one whose selected columns are assigned and read nowhere
//! else in it. Everything else (counters over rows, whose values depend on
//! how MySQL happens to read them) is refused.

use nadb_sql::lexer::{tokenize, Tok, Token};

pub const REFUSED: &str = "a user variable set with := inside this statement is not supported yet";

#[derive(Debug, PartialEq)]
pub enum Plan {
    /// Of a SELECT without a table: each item in order.
    Items(Vec<Item>),
    /// The statement without the assignments, the columns whose last row
    /// each variable is set to (counted from the first, or from the last if
    /// a `*` comes before), and whether that is certain with several rows:
    /// the last one is then the one MySQL assigns last.
    /// SELECT ... INTO @a, @b: without the INTO, and the variables.
    Into { sql: String, names: Vec<String> },
    Reads { sql: String, sets: Vec<(usize, bool, String)>, many: bool },
}

/// SELECT ... INTO @a, @b, after the list of what it reads or at its end.
fn into(sql: &str) -> Option<Result<Plan, ()>> {
    let first = sql.trim_start_matches(|c: char| c.is_whitespace() || c == '(').get(..6)?;
    if !(first.eq_ignore_ascii_case("SELECT") || first.get(..4).is_some_and(|w| w.eq_ignore_ascii_case("WITH"))) || !sql.contains('@') || !sql.as_bytes().windows(4).any(|w| w.eq_ignore_ascii_case(b"INTO")) {
        return None;
    }
    let toks = tokenize(sql).ok()?;
    let mut depth = 0;
    let at = toks.iter().position(|t| {
        match t.tok {
            Tok::Sym("(") => depth += 1,
            Tok::Sym(")") => depth -= 1,
            _ => {}
        }
        depth == 0 && word(&t.tok, "INTO")
    })?;
    let (mut names, mut i) = (vec![variable(&toks.get(at + 1)?.tok)?], at + 2);
    while matches!(toks[i].tok, Tok::Sym(",")) {
        names.push(variable(&toks.get(i + 1)?.tok)?);
        i += 2;
    }
    if sql.contains(":=") {
        return Some(Err(()));
    }
    Some(Ok(Plan::Into { sql: format!("{} {}", &sql[..toks[at].start], &sql[toks[i - 1].end..]), names }))
}

impl Plan {
    /// The statement without its assignments.
    pub fn text(&self) -> String {
        match self {
            Plan::Items(l) => format!("SELECT {}", l.iter().map(|i| format!("({}) AS {}", i.text, quoted(i.alias.as_ref().unwrap_or(&i.title)))).collect::<Vec<_>>().join(", ")),
            Plan::Reads { sql, .. } | Plan::Into { sql, .. } => sql.clone(),
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Item {
    pub set: Option<String>,
    /// The expression, and what the column is called if it says so.
    pub text: String,
    pub alias: Option<String>,
    /// As written.
    pub title: String,
}

fn word(t: &Tok, x: &str) -> bool {
    matches!(t, Tok::Word(w) if w.eq_ignore_ascii_case(x))
}

fn variable(t: &Tok) -> Option<String> {
    match t {
        Tok::Word(w) if w.starts_with('@') && !w.starts_with("@@") => Some(w.to_ascii_lowercase()),
        _ => None,
    }
}

/// None: no variable is assigned in it (SET's own assignments are not
/// meant). An error: one is, where it cannot be answered.
pub fn plan(sql: &str) -> Option<Result<Plan, ()>> {
    if let Some(p) = into(sql) {
        return Some(p);
    }
    if !sql.contains(":=") {
        return None;
    }
    let mut toks = tokenize(sql).ok()?;
    toks.retain(|t| !matches!(t.tok, Tok::End | Tok::Sym(";")));
    let first = &toks.first()?.tok;
    let set = word(first, "SET");
    let mut depth = 0;
    let mut at = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        match t.tok {
            Tok::Sym("(") => depth += 1,
            Tok::Sym(")") => depth -= 1,
            Tok::Sym(":=") if i > 0 && variable(&toks[i - 1].tok).is_some() && !(set && depth == 0) => at.push((i - 1, depth)),
            _ => {}
        }
    }
    if at.is_empty() {
        return None;
    }
    Some(select(sql, &toks, &at).ok_or(()))
}

fn select(sql: &str, toks: &[Token], at: &[(usize, i32)]) -> Option<Plan> {
    if !word(&toks[0].tok, "SELECT") || at.iter().any(|a| a.1 != 0) {
        return None;
    }
    // Where the list ends, and what the rest of the statement says.
    let (mut depth, mut end, mut commas) = (0, None, Vec::new());
    let (mut order, mut limit, mut plain, mut from) = (false, false, true, false);
    for (i, t) in toks.iter().enumerate() {
        match &t.tok {
            Tok::Sym("(") => {
                depth += 1;
                plain &= !order; // (RAND() there makes MySQL assign first, then sort.)
            }
            Tok::Sym(")") => depth -= 1,
            Tok::Sym(",") if depth == 0 && end.is_none() => commas.push(i),
            Tok::Sym(",") if depth == 0 && from && !order => plain = false,
            w @ Tok::Word(_) if depth == 0 => {
                if ["UNION", "EXCEPT", "INTERSECT", "INTO", "HAVING", "WINDOW", "GROUP", "DISTINCT", "DISTINCTROW", "OVER", "SQL_CALC_FOUND_ROWS"].iter().any(|k| word(w, k)) {
                    return None;
                }
                order |= word(w, "ORDER");
                limit |= word(w, "LIMIT");
                from |= word(w, "FROM");
                plain &= !["JOIN", "STRAIGHT_JOIN"].iter().any(|k| word(w, k));
                if ["FROM", "WHERE", "ORDER", "LIMIT", "FOR"].iter().any(|k| word(w, k)) {
                    end = end.or(Some(i));
                }
            }
            _ => {}
        }
    }
    let reads = end.is_some_and(|e| word(&toks[e].tok, "FROM"));
    if end.is_some() && !reads {
        return None;
    }
    let end = end.unwrap_or(toks.len());
    let mut ranges = Vec::new();
    let mut from = 1;
    for c in commas.into_iter().chain([end]) {
        if c <= from {
            return None;
        }
        ranges.push((from, c));
        from = c + 1;
    }
    // Each assignment is an item of its own.
    let items: Vec<(usize, usize, Option<String>)> = ranges.iter().map(|&(a, b)| (a, b, at.iter().any(|x| x.0 == a).then(|| variable(&toks[a].tok)).flatten())).collect();
    if items.iter().filter(|x| x.2.is_some()).count() != at.len() || items.iter().any(|x| x.2.is_some() && x.1 < x.0 + 3) {
        return None;
    }
    let text = |a: usize, b: usize| sql[toks[a].start..toks[b - 1].end].to_string();
    // (With the blanks after a name, as MySQL; see the parser.)
    let title = |a: usize, b: usize| {
        let to = match (&toks[b - 1].tok, toks.get(b)) {
            (Tok::Word(w), Some(n)) if !w.starts_with('@') && sql[toks[b - 1].end..n.start].bytes().all(|c| c.is_ascii_whitespace()) => n.start,
            _ => toks[b - 1].end,
        };
        sql[toks[a].start..to].to_string()
    };
    // `expr AS name`, `expr name`.
    let named = |a: usize, b: usize| -> (usize, Option<String>) {
        if b < a + 2 {
            return (b, None);
        }
        let name = match &toks[b - 1].tok {
            Tok::Word(w) if !w.starts_with('@') => w,
            Tok::Quoted(w) | Tok::Str(w) => w,
            _ => return (b, None),
        };
        if word(&toks[b - 2].tok, "AS") && b >= a + 3 {
            return (b - 2, Some(name.clone()));
        }
        let value = match &toks[b - 2].tok {
            Tok::Sym(s) => *s == ")",
            Tok::Num(_) | Tok::Str(_) | Tok::Quoted(_) => true,
            t => variable(t).is_some(),
        };
        if value && !word(&toks[b - 1].tok, "END") { (b - 1, Some(name.clone())) } else { (b, None) }
    };
    if !reads {
        if word(&toks[1].tok, "ALL") {
            return None;
        }
        let item = |(a, b, set): (usize, usize, Option<String>)| {
            let (e, alias) = named(a, b);
            Item { text: text(if set.is_some() { a + 2 } else { a }, e), title: title(a, e), alias, set }
        };
        return Some(Plan::Items(items.into_iter().map(item).collect()));
    }
    // (A join is sorted after its rows are assigned.)
    if order && limit && !plain {
        return None;
    }
    let names: Vec<&String> = items.iter().filter_map(|x| x.2.as_ref()).collect();
    if names.iter().any(|n| toks.iter().filter(|t| variable(&t.tok).as_ref() == Some(n)).count() > 1) {
        return None;
    }
    let star = |x: &(usize, usize, Option<String>)| x.2.is_none() && matches!(toks[x.1 - 1].tok, Tok::Sym("*"));
    let (mut out, mut done, mut sets) = (String::new(), 0, Vec::new());
    for (i, x) in items.iter().enumerate() {
        let Some(name) = &x.2 else { continue };
        let (e, alias) = named(x.0, x.1);
        out.push_str(&sql[done..toks[x.0].start]);
        out.push_str(&format!("{} AS {}", text(x.0 + 2, e), quoted(&alias.unwrap_or_else(|| title(x.0, e)))));
        done = toks[x.1 - 1].end;
        let back = items[..i].iter().any(star);
        if back && items[i..].iter().any(star) {
            return None;
        }
        sets.push((if back { items.len() - 1 - i } else { i }, back, name.clone()));
    }
    out.push_str(&sql[done..]);
    Some(Plan::Reads { sql: out, sets, many: order && plain })
}

/// A variable whose value before the statement was `was`, given `now` in it:
/// what a later item reads. MySQL reads it by the type it had before; None
/// where that would turn it into another value.
pub fn seen(was: Option<&String>, now: &str) -> Option<String> {
    let class = |t: &str| match parts(t).0.trim_matches(['(', ')']) {
        "NULL" => 'n',
        _ if t.starts_with('\'') => 't',
        n if n.starts_with("0x") => 'b',
        n if n.contains(['e', 'E']) => 'f',
        n if n.contains('.') => 'd',
        _ => 'i',
    };
    match (was.map_or('t', |w| class(w)), class(now)) {
        (_, 'n') => Some(now.to_string()),
        (a, b) if a == b => Some(now.to_string()),
        ('t', 'i' | 'd' | 'f') => Some(format!("CONCAT({})", now)),
        _ => None,
    }
}

/// A text's literal with the collation that a variable keeps with it.
pub fn tagged(lit: String, collation: &str) -> String {
    if lit.starts_with('\'') || lit == "NULL" { format!("{}\u{1}{}", lit, collation) } else { lit }
}

/// `now` as the value of a variable that was `was`: NULL leaves it the
/// collation it had.
pub fn after(was: Option<&String>, now: String) -> String {
    match was.and_then(|w| if w.starts_with("0x") { Some("binary") } else { parts(w).1 }) {
        Some(c) if now == "NULL" => tagged(now, c),
        _ => now,
    }
}

/// The literal, and the collation if one is kept.
pub fn parts(v: &str) -> (&str, Option<&str>) {
    match v.rsplit_once('\u{1}') {
        Some((lit, c)) if !v.ends_with('\'') && (v.starts_with('\'') || lit == "NULL") => (lit, Some(c)),
        _ => (v, None),
    }
}

/// Does `sql` name one of `vars`?
pub fn reads(sql: &str, vars: &std::collections::HashSet<String>) -> bool {
    !vars.is_empty() && tokenize(sql).is_ok_and(|l| l.iter().any(|t| variable(&t.tok).is_some_and(|v| vars.contains(&v))))
}

/// A name after AS: in backticks, or as a text where it holds what a name
/// cannot (lexer.rs).
pub fn quoted(name: &str) -> String {
    if name.bytes().any(|b| b < 4) {
        return crate::mysql::quote(name.as_bytes());
    }
    format!("`{}`", name.replace('`', "``"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collations_of_variables() {
        assert_eq!(parts(&tagged("'a\u{1}b'".into(), "utf8mb4_bin")), ("'a\u{1}b'", Some("utf8mb4_bin")));
        for v in ["'a\u{1}b'", "(5)", "NULL"] {
            assert_eq!(parts(v), (v, None));
        }
        let was = tagged("'a'".into(), "utf8mb4_bin");
        assert_eq!(parts(&after(Some(&was), "NULL".into())), ("NULL", Some("utf8mb4_bin")));
        assert_eq!(after(Some(&"(5)".to_string()), "NULL".into()), "NULL");
        assert_eq!(tagged("(5)".into(), "binary"), "(5)");
    }

    #[test]
    fn plans() {
        assert_eq!(plan("SELECT @a = 1"), None);
        assert_eq!(plan("SET @a := 1, @b := 2"), None);
        assert_eq!(plan("SELECT ':='"), None);
        for q in [
            "SELECT id, @r:=@r+1 FROM t, (SELECT @r:=0) i",
            "SELECT id FROM t WHERE (@z:=id) > 2",
            "SELECT @r:=@r+id FROM t",
            "SELECT @r:=id, @r FROM t",
            "SELECT (@a:=1)+@a",
            "UPDATE t SET x=(@q:=x)+1",
            "SET @p := (SELECT @q := 4)",
            "INSERT INTO t VALUES (@i:=5, @i+1)",
            "SELECT @a:=1 UNION SELECT 2",
            "SELECT *, @a:=id, t.* FROM t",
            "SELECT @a:=1 LIMIT 0",
            "SELECT @a:=id FROM t GROUP BY id",
            "SELECT DISTINCT @a:=id FROM t",
            "SELECT @a:=id FROM t ORDER BY RAND(3) LIMIT 1",
            "SELECT @a:=t.id FROM t JOIN u ON t.id=u.id ORDER BY u.x LIMIT 1",
            "SELECT @a:=t.id FROM t, u ORDER BY u.x LIMIT 1",
            "SELECT @a:=1 WHERE 0",
        ] {
            assert_eq!(plan(q), Some(Err(())), "{}", q);
        }
        let Some(Ok(Plan::Items(l))) = plan("SELECT @v:=5, @v, @w := IF(1, 2, 3) AS k;") else { panic!() };
        let got: Vec<_> = l.iter().map(|i| (i.set.as_deref(), i.text.as_str(), i.alias.as_deref(), i.title.as_str())).collect();
        assert_eq!(got, [(Some("@v"), "5", None, "@v:=5"), (None, "@v", None, "@v"), (Some("@w"), "IF(1, 2, 3)", Some("k"), "@w := IF(1, 2, 3)")]);
        let reads = |q: &str| match plan(q) {
            Some(Ok(Plan::Reads { sql, sets, many })) => (sql, sets, many),
            x => panic!("{:?}", x),
        };
        assert_eq!(reads("SELECT x, @V := MAX(id), @w:=1 FROM t"), ("SELECT x, MAX(id) AS `@V := MAX(id)`, 1 AS `@w:=1` FROM t".into(), vec![(1, false, "@v".into()), (2, false, "@w".into())], false));
        assert_eq!(reads("SELECT @v:=id  FROM t LIMIT 1").0, "SELECT id AS `@v:=id  `  FROM t LIMIT 1");
        for (q, sql, names) in [("SELECT 1, 2 INTO @a, @B", "SELECT 1, 2  ", vec!["@a", "@b"]), ("SELECT id INTO @a FROM t WHERE x = 'INTO @c'", "SELECT id   FROM t WHERE x = 'INTO @c'", vec!["@a"])] {
            assert_eq!(plan(q), Some(Ok(Plan::Into { sql: sql.into(), names: names.into_iter().map(String::from).collect() })), "{}", q);
        }
        assert_eq!(plan("SELECT 1 INTO OUTFILE '@a'"), None);
        assert_eq!(plan("INSERT INTO t VALUES (@a)"), None);
        let five = "(5)".to_string();
        assert_eq!(seen(None, "(5)").as_deref(), Some("CONCAT((5))"));
        assert_eq!(seen(Some(&five), "(7)").as_deref(), Some("(7)"));
        assert_eq!(seen(Some(&five), "(7.5)"), None);
        assert_eq!(seen(Some(&five), "'a'"), None);
        assert_eq!(reads("SELECT *, @v:=id FROM t ORDER BY id"), ("SELECT *, id AS `@v:=id ` FROM t ORDER BY id".into(), vec![(0, true, "@v".into())], true));
    }
}
