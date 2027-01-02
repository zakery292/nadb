//! An expression in the words MySQL's INFORMATION_SCHEMA has for it
//! (GENERATION_EXPRESSION): every operator in brackets, names in backquotes,
//! texts with their character set. Tools compare it with what they made the
//! column from, and read it to make it again.

use crate::ast::{Expr, Lit};

/// As the column GENERATION_EXPRESSION says it: the text once more escaped.
pub(crate) fn generation(e: &Expr) -> String {
    text(e).replace('\\', "\\\\").replace('\'', "\\'")
}

pub(crate) fn text(e: &Expr) -> String {
    let list = |l: &[Expr]| l.iter().map(text).collect::<Vec<_>>().join(",");
    match e {
        Expr::Lit(Lit::Null) => "NULL".into(),
        Expr::Lit(Lit::Bool(b)) => b.to_string(),
        Expr::Lit(Lit::Num(n)) => n.strip_prefix('-').map_or(n.clone(), |n| format!("-({})", n)),
        Expr::Lit(Lit::Str(s)) => format!("_utf8mb4'{}'", s.replace('\\', "\\\\").replace('\'', "\\'").replace('\n', "\\n").replace('\0', "\\0")),
        Expr::Lit(Lit::Param(_)) => "?".into(),
        Expr::Col(_, n) => format!("`{}`", n.replace('`', "``")),
        Expr::Unary("not", a) => not(a),
        Expr::Unary(o, a) => format!("{}({})", o, text(a)),
        Expr::Binary(o, a, b) if o == "and" || o == "or" => {
            let mut all = Vec::new();
            chain(o, a, &mut all);
            chain(o, b, &mut all);
            format!("({})", all.into_iter().map(truth).collect::<Vec<_>>().join(&format!(" {} ", o)))
        }
        Expr::Binary(o, a, b) if o == "xor" => format!("({} xor {})", truth(a), truth(b)),
        Expr::Binary(o, a, b) => format!("({} {} {})", text(a), match o.as_str() { "div" => "DIV", "mod" => "%", o => o }, text(b)),
        Expr::In { e, list: l, not } => match l.as_slice() {
            [x] if !matches!(x, Expr::Subquery(_)) => format!("({} {} {})", text(e), if *not { "<>" } else { "=" }, text(x)),
            l => format!("({} {}in ({}))", text(e), if *not { "not " } else { "" }, list(l)),
        },
        Expr::Between { e, lo, hi, not } => format!("({} {}between {} and {})", text(e), if *not { "not " } else { "" }, text(lo), text(hi)),
        Expr::Like { e, pat, not } => {
            let (pat, escape) = match &**pat {
                Expr::Func(n, a) if n == crate::parser::rows::ESCAPED && a.len() == 2 => (text(&a[0]), format!(" escape {}", text(&a[1]))),
                p => (text(p), String::new()),
            };
            let like = format!("({} like {}{})", text(e), pat, escape);
            if *not { format!("(not({}))", like) } else { like }
        }
        Expr::Is { e, what, not } => {
            let of = if matches!(what, Lit::Null) { text(e) } else { truth(e) };
            format!("({} is {}{})", of, if *not { "not " } else { "" }, match what { Lit::Bool(b) => b.to_string(), _ => "null".into() })
        }
        Expr::Case { operand, arms, otherwise } => {
            let mut s = String::from("(case");
            operand.iter().for_each(|o| s += &format!(" {}", text(o)));
            arms.iter().for_each(|(w, t)| s += &format!(" when {} then {}", text(w), text(t)));
            otherwise.iter().for_each(|o| s += &format!(" else {}", text(o)));
            s + " end)"
        }
        Expr::Cast { e, ty } if ty == crate::eval::LITERAL_BYTES => text(e).replacen("utf8mb4", "binary", 1),
        Expr::Cast { e, ty } => cast(&text(e), ty),
        Expr::Json { e, path, unquote } => {
            let x = format!("json_extract({},{})", text(e), text(&Expr::Lit(Lit::Str(path.clone()))));
            if *unquote { format!("json_unquote({})", x) } else { x }
        }
        // (_latin1'x' with its own set, where a plain text has utf8mb4.)
        Expr::Func(n, a) if n == crate::eval::INTRODUCED => match a.as_slice() {
            [x, Expr::Lit(Lit::Str(c))] => text(x).replacen("utf8mb4", c.split('_').next().unwrap_or(c), 1),
            a => list(a),
        },
        Expr::Func(..) if crate::functions::called(e).is_some() => {
            let (n, a) = crate::functions::called(e).expect("just asked");
            format!("`{}`({})", n.rsplit('.').next().unwrap_or(n), list(a))
        }
        Expr::Func(n, a) => call(n, a),
        Expr::Keyword(k, p) => format!("{}({})", if k.eq_ignore_ascii_case("CURRENT_TIMESTAMP") { "now".into() } else { k.to_lowercase() }, p.map_or(String::new(), |p| p.to_string())),
        // (No generated column has them.)
        Expr::Star | Expr::Subquery(_) | Expr::Exists(_) => crate::query::expr_text(e),
    }
}

/// a AND b AND c is one list.
fn chain<'a>(op: &str, e: &'a Expr, all: &mut Vec<&'a Expr>) {
    match e {
        Expr::Binary(o, a, b) if o == op => {
            chain(op, a, all);
            chain(op, b, all);
        }
        e => all.push(e),
    }
}

fn is_truth(e: &Expr) -> bool {
    match e {
        Expr::Binary(o, ..) => matches!(o.as_str(), "=" | "<>" | "<" | "<=" | ">" | ">=" | "<=>" | "and" | "or" | "xor"),
        Expr::Func(n, _) => matches!(n.as_str(), "regexp_like" | "isnull"),
        Expr::Unary(o, _) => *o == "not",
        Expr::In { .. } | Expr::Between { .. } | Expr::Like { .. } | Expr::Is { .. } => true,
        _ => false,
    }
}

/// Where a condition stands: what is none is compared with 0.
fn truth(e: &Expr) -> String {
    if is_truth(e) { text(e) } else { format!("(0 <> {})", text(e)) }
}

/// NOT is worked into what it stands before.
fn not(e: &Expr) -> String {
    let bx = |e: &Expr| Box::new(e.clone());
    match e {
        Expr::Binary(o, a, b) if o == "and" || o == "or" => {
            let n = |x: &Expr| Box::new(Expr::Unary("not", bx(x)));
            text(&Expr::Binary(if o == "and" { "or" } else { "and" }.into(), n(a), n(b)))
        }
        Expr::Binary(o, a, b) => match ["=", "<>", "<", ">=", ">", "<="].iter().position(|x| x == o) {
            Some(i) => format!("({} {} {})", text(a), ["<>", "=", ">=", "<", "<=", ">"][i], text(b)),
            None if is_truth(e) => format!("(not({}))", text(e)),
            None => format!("(0 = {})", text(e)),
        },
        Expr::Unary("not", a) => truth(a),
        Expr::In { e, list, not } => text(&Expr::In { e: e.clone(), list: list.clone(), not: !not }),
        Expr::Between { e, lo, hi, not } => text(&Expr::Between { e: e.clone(), lo: lo.clone(), hi: hi.clone(), not: !not }),
        Expr::Is { e, what, not } => text(&Expr::Is { e: e.clone(), what: what.clone(), not: !not }),
        e if is_truth(e) => format!("(not({}))", text(e)),
        e => format!("(0 = {})", text(e)),
    }
}

fn cast(e: &str, ty: &str) -> String {
    let ty = ty.to_ascii_lowercase();
    let (word, rest) = ty.split_at(ty.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(ty.len()));
    match word {
        "char" if !rest.contains("char") => format!("cast({} as char{} charset utf8mb4)", e, rest),
        "binary" => format!("cast({} as char{} charset binary)", e, rest),
        "integer" | "int" => format!("cast({} as signed)", e),
        "signed" | "unsigned" => format!("cast({} as {})", e, word),
        _ => format!("cast({} as {})", e, ty.replace(", ", ",")),
    }
}

fn call(n: &str, a: &[Expr]) -> String {
    let word = |e: &Expr| if let Expr::Lit(Lit::Str(s)) = e { s.to_ascii_lowercase() } else { text(e) };
    let args = |a: &[Expr]| a.iter().map(text).collect::<Vec<_>>().join(",");
    match (n, a) {
        ("collate", [e, c]) => format!("({} collate {})", text(e), word(c)),
        ("date_add" | "date_sub" | "adddate" | "subdate", [d, rest @ ..]) if !rest.is_empty() => {
            let sign = if n.ends_with("add") || n.starts_with("add") { '+' } else { '-' };
            format!("({} {} interval {} {})", text(d), sign, text(&rest[0]), rest.get(1).map_or("day".into(), word))
        }
        ("mod", [x, y]) => format!("({} % {})", text(x), text(y)),
        ("isnull", [x]) => format!("({} is null)", text(x)),
        ("date" | "time", [x]) => format!("cast({} as {})", text(x), n),
        ("datediff", [x, y]) => format!("(to_days({}) - to_days({}))", text(x), text(y)),
        ("extract", [u, x]) => format!("extract({} from {})", word(u), text(x)),
        ("timestampdiff", [u, rest @ ..]) => format!("timestampdiff({},{})", word(u).to_uppercase(), args(rest)),
        ("timestampadd", [u, n, d]) => format!("({} + interval {} {})", text(d), text(n), word(u)),
        ("trim", [side, x, s]) => format!("trim({} {} from {})", word(side), text(x), text(s)),
        ("instr", [s, x]) => format!("locate({},{})", text(x), text(s)),
        ("round", [x]) => format!("round({},0)", text(x)),
        ("week" | "yearweek", [x]) => format!("{}({},0)", n, text(x)),
        ("rand", [x, ..]) => format!("rand({})", text(x)),
        _ => {
            let name = match n {
                "lcase" => "lower",
                "ucase" => "upper",
                "substring" | "mid" => "substr",
                "position" => "locate",
                "ceil" => "ceiling",
                "power" => "pow",
                "day" => "dayofmonth",
                "character_length" => "char_length",
                "octet_length" => "length",
                "sha1" => "sha",
                n => n,
            };
            format!("{}({})", name.to_ascii_lowercase(), args(a))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn as_mysql_says_it() {
        // (Each of them asked of MySQL 8.0.46.)
        for (sql, want) in [
            ("d IN (0,6)", "(`d` in (0,6))"),
            ("d NOT IN (1)", "(`d` <> 1)"),
            ("(d+1)*2", "((`d` + 1) * 2)"),
            ("NOT (d>1 AND e<2)", "((`d` <= 1) or (`e` >= 2))"),
            ("d AND e=1", "((0 <> `d`) and (`e` = 1))"),
            ("NOT d", "(0 = `d`)"),
            ("s NOT LIKE 'a%'", "(not((`s` like _utf8mb4'a%')))"),
            ("CASE WHEN d=1 THEN 'x' ELSE 'it''s' END", "(case when (`d` = 1) then _utf8mb4'x' else _utf8mb4'it\\'s' end)"),
            ("j->>'$.a'", "json_unquote(json_extract(`j`,_utf8mb4'$.a'))"),
            ("CAST(d AS CHAR(5))", "cast(`d` as char(5) charset utf8mb4)"),
            ("CONCAT(s, _latin1'x', _utf8mb4'y')", "concat(`s`,_latin1'x',_utf8mb4'y')"),
            ("CONCAT(s, _binary'x')", "concat(`s`,_binary'x')"),
            ("dt - INTERVAL 1 MONTH", "(`dt` - interval 1 month)"),
        ] {
            assert_eq!(super::text(&crate::parser::Parser::new(sql).unwrap().expr().unwrap()), want, "{}", sql);
        }
    }
}
