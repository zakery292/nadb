//! Present the traditional plan at the MySQL port. The node which chose
//! the plan need not know the client's preferred format.
use crate::mysql::{parse_json, J};
use nadb_sql::ast::{Show, Stmt};
use nadb_sql::lexer::{tokenize, Tok};
use nadb_sql::query::{Column, ResultSet};
use nadb_sql::value::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    Traditional,
    Strict,
    #[default]
    Tree,
    Json,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Self::Traditional => "TRADITIONAL",
            Self::Strict => "TRADITIONAL_STRICT",
            Self::Tree => "TREE",
            Self::Json => "JSON",
        }
    }

    pub fn setting(value: &Value) -> Option<Self> {
        let formats = [Self::Traditional, Self::Strict, Self::Tree, Self::Json];
        match value {
            Value::Text(s) => formats.into_iter().find(|f| f.name().eq_ignore_ascii_case(s)),
            Value::Int(_) | Value::UInt(_) => formats.get(usize::try_from(value.as_i128()?).ok()?).copied(),
            _ => None,
        }
    }
}

/// Ask the planner for its 12 columns. Leave ANALYZE and unknown formats
/// intact so that the parser reports the usual errors.
pub fn request(sql: &str, default: Format) -> (Format, Option<String>) {
    let Some(first) = sql.trim_start().as_bytes().first() else { return (default, None) };
    if !matches!(first.to_ascii_uppercase(), b'E' | b'D' | b'/' | b'-' | b'#') || !sql.contains('=') {
        return (default, None);
    }
    let Ok(t) = tokenize(sql) else { return (default, None) };
    let Some([verb, name, eq, value]) = t.get(..4) else { return (default, None) };
    let keyword = |t: &Tok, k: &str| matches!(t, Tok::Word(w) if w.eq_ignore_ascii_case(k));
    if !["EXPLAIN", "DESCRIBE", "DESC"].iter().any(|k| keyword(&verb.tok, k)) || !keyword(&name.tok, "FORMAT") || eq.tok != Tok::Sym("=") {
        return (default, None);
    }
    let (Tok::Word(f) | Tok::Str(f)) = &value.tok else { return (default, None) };
    let format = match f.to_ascii_uppercase().as_str() {
        "JSON" => Format::Json,
        "TREE" => Format::Tree,
        _ => return (Format::Traditional, None),
    };
    (format, Some(format!("{} TRADITIONAL {}", &sql[..value.start], &sql[value.end..])))
}

fn input(row: &[J]) -> J {
    let at = |i: usize| row[i].str().unwrap_or("");
    let (table, how, key, extra) = (at(2), at(4), at(6), at(11));
    let (what, access) = match how {
        "ALL" => ("Table scan", "table"),
        "index" => ("Index scan", "index"),
        "range" => ("Index range scan", "index"),
        "index_merge" => ("Index merge", "index_merge"),
        "const" | "eq_ref" => ("Single-row index lookup", "index"),
        "ref" => ("Index lookup", "index"),
        "fulltext" => ("Full-text search", "fulltext"),
        _ if table.is_empty() => ("", "other"),
        _ => (at(1), "other"),
    };
    let mut operation = what.to_string();
    let mut fields = vec![("access_type".into(), J::Str(access.into()))];
    if !table.is_empty() {
        operation.push_str(&format!(" on {}", table));
        fields.push(("table_name".into(), row[2].clone()));
    }
    if !key.is_empty() {
        operation.push_str(&format!(" using {}", key));
        fields.push(("index_name".into(), row[6].clone()));
    }
    if let Some(rows) = row[9].str().and_then(|n| n.parse::<u64>().ok()) {
        fields.push(("estimated_rows".into(), J::Num(rows.to_string())));
    }
    if !extra.is_empty() {
        if !operation.is_empty() {
            operation.push_str("  ");
        }
        operation.push_str(extra);
    }
    if operation.is_empty() {
        operation = at(1).into();
    }
    fields.push(("operation".into(), J::Str(operation)));
    J::Obj(fields)
}

fn tree(node: &J, indent: &str, text: &mut String) {
    let op = node.get("operation").and_then(J::str).unwrap_or("");
    text.push_str(&format!("{}-> {}\n", indent, op));
    if let Some(J::Arr(inputs)) = node.get("inputs") {
        for child in inputs {
            tree(child, &format!("    {}", indent), text);
        }
    }
}

pub fn present(st: &Stmt, format: Format, answer: &str) -> Option<String> {
    if matches!(format, Format::Traditional | Format::Strict) {
        return None;
    }
    let Stmt::Show(Show::Explain { stmt, .. }) = st else { return None };
    let kind = match &**stmt {
        Stmt::Select(_) => "select",
        Stmt::Delete(_) => "delete",
        Stmt::Update(_) => "update",
        Stmt::Insert(i) if i.replace => "replace",
        Stmt::Insert(_) => "insert",
        _ => return None,
    };
    let j = parse_json(answer)?;
    let J::Arr(rows) = j.get("rows")? else { return None };
    let mut inputs = Vec::new();
    for row in rows {
        let J::Arr(values) = row else { return None };
        if values.len() != 12 {
            return None;
        }
        inputs.push(input(values));
    }
    // The traditional plan records accesses in order. It does not give a
    // parent for every join or subquery, so keep those inputs as siblings.
    let plan = if inputs.len() == 1 && kind == "select" {
        inputs.pop()?
    } else {
        J::Obj(vec![("operation".into(), J::Str(kind.to_ascii_uppercase())), ("access_type".into(), J::Str(kind.into())), ("inputs".into(), J::Arr(inputs))])
    };
    let text = if format == Format::Tree {
        let mut text = String::new();
        tree(&plan, "", &mut text);
        text
    } else {
        J::Obj(vec![("query_type".into(), J::Str(kind.into())), ("query_plan".into(), plan)]).text()
    };
    let rs = ResultSet { columns: vec![Column::computed("EXPLAIN".into())], rows: vec![vec![Value::Text(text)]], ..Default::default() };
    Some(crate::server::result_json(&rs, 0, 0, &Default::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_only_explain_prefixes() {
        assert_eq!(request("EXPLAIN FORMAT='JSON' SELECT 1", Format::Tree).0, Format::Json);
        assert_eq!(request("EXPLAIN FORMAT=traditional SELECT 1", Format::Tree).0, Format::Traditional);
        for sql in ["EXPLAIN ANALYZE FORMAT=TREE SELECT 1", "EXPLAIN FORMAT=bad SELECT 1", "DESCRIBE t", "DELETE FROM t WHERE format=tree"] {
            assert!(request(sql, Format::Json).1.is_none());
        }
        assert_eq!(Format::setting(&Value::Int(2)), Some(Format::Tree));
        assert_eq!(Format::setting(&Value::Text("default".into())), None);
    }
}
