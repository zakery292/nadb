//! LATERAL: a derived table that names columns of the tables before it. It
//! is run once for each different set of values they have, and held with
//! those values as a key ([`KEY`]) that the join then asks for.

use super::*;
use crate::jsonfn::table as json;

/// The held table's column that says for which values a row is.
pub(super) const KEY: &str = "\0lateral";

pub(super) struct Runs {
    pub rs: ResultSet,
    /// Each row's key.
    pub keys: Vec<Value>,
    /// What the join asks: the key of the tables before it is the row's.
    pub on: Expr,
}

/// Run `sub`, the table number `at` of `sel`; None if it names nothing of
/// the tables before it (then it is as any derived table).
pub(super) fn run(sel: &Select, at: usize, sub: &Select, ov: &Derived, ctx: &mut Ctx, s: &Session) -> Result<Option<Runs>, String> {
    let (Some(from), Some(own)) = (&sel.from, at.checked_sub(1)) else { return Ok(None) };
    // The tables before it, without the brackets that it is in itself.
    let mut joins = sel.joins[..own].to_vec();
    let mut first = 0;
    for (i, j) in sel.joins[..=own].iter().enumerate() {
        let open = |g: &JoinGroup| i + 1 + g.len > at && !(i == own && g.len == 1);
        if j.groups.iter().any(open) {
            first = i + 1;
        }
        if let Some(b) = joins.get_mut(i) {
            b.groups.retain(|g| !open(g));
        }
    }
    let before = resolve_sources(from, &joins, &ov.cat, s)?;
    let mut names = Vec::new();
    nested_cols(&Select { from: Some(TableRef { db: None, name: String::new(), alias: None, sub: Some(Box::new(sub.clone())), cols: None, shared: None, lateral: true, hints: Vec::new() }), ..Select::nothing() }, &mut names);
    let mut reads: Vec<(usize, usize)> = names.iter().filter_map(|(q, n)| locate(&before, q.as_deref(), n)).collect();
    reads.sort_unstable();
    reads.dedup();
    if reads.is_empty() {
        return Ok(None);
    }
    if explain::on() && sub.table.is_none() {
        return Err("EXPLAIN of LATERAL is not supported yet".into());
    }
    let cols: Vec<Expr> = reads.iter().map(|&(t, c)| Expr::Col(Some(before[t].binding.clone()), before[t].def.columns[c].name.clone())).collect();
    let key = key_of(&reads, &cols, &before);
    // (Every row of a document has the key: that must not be the document.)
    let key = if sub.table.is_none() {
        key
    } else if let Some(row) = row_key(&reads, &before) {
        row
    } else if !matches!(key, Expr::Col(..)) {
        Expr::Func("sha2".into(), vec![key, Expr::Lit(Lit::Num("256".into()))])
    } else {
        key
    };
    // Of the rows before it, those that WHERE leaves.
    let mut filter = Vec::new();
    sel.filter.iter().for_each(|f| conjuncts(f, &mut filter));
    filter.retain(|f| {
        let mut ok = true;
        walk(f, &mut |x| match x {
            Expr::Col(q, n) => ok &= !n.starts_with('@') && locate(&before, q.as_deref(), n).is_some(),
            Expr::Subquery(_) | Expr::Exists(_) => ok = false,
            Expr::Func(n, _) => ok &= !crate::funcs::varies(n),
            _ => {}
        });
        ok
    });
    let filter = filter.into_iter().reduce(|a, b| Expr::Binary("and".into(), Box::new(a), Box::new(b)));
    let held = Expr::Col(Some(binding(&sel.joins[own].table).to_string()), KEY.into());
    let outside = || reads.iter().any(|r| r.0 < first).then(|| "LATERAL in brackets that names a table outside them is not supported yet".to_string());
    if let Some(t) = &sub.table {
        if let Some(e) = outside() {
            return Err(e.replace("LATERAL", "JSON_TABLE"));
        }
        let on = Expr::Binary("=".into(), Box::new(key.clone()), Box::new(held));
        let mut rs = json_rows(t);
        let mut keys = Vec::new();
        if !explain::on() {
            let items = [document(sub), Some(&key)].into_iter().flatten().enumerate().map(|(i, e)| SelItem::Expr(e.clone(), Some(format!("\0{}", i)))).collect();
            let saved = ctx.modes.clone();
            let rows = select(&Select { items, from: Some(from.clone()), joins, filter, ..Select::nothing() }, &ov.cat, ov, ctx, s);
            ctx.modes = saved;
            let mut rows = rows?;
            let kind = rows.columns[0].kind.clone();
            let ready = json::ready(t, s, &ctx.more)?;
            let mut done = std::collections::HashSet::new();
            // (Each document is let go when its rows are there.)
            for mut row in rows.rows.drain(..) {
                let k = row.pop().unwrap_or(Value::Null);
                if done.insert(k.to_text()) {
                    expand(&ready, row.pop().unwrap_or(Value::Null), kind.as_ref(), &mut rs, ctx, s)?;
                    keys.resize(rs.rows.len(), k);
                }
            }
        }
        return Ok(Some(Runs { rs, keys, on }));
    }
    let items = cols.iter().chain([&key]).enumerate().map(|(i, e)| SelItem::Expr(e.clone(), Some(format!("\0{}", i)))).collect();
    let saved = ctx.modes.clone();
    let rows = select(&Select { items, from: Some(from.clone()), joins, filter, ..Select::nothing() }, &ov.cat, ov, ctx, s);
    ctx.modes = saved.clone();
    let mut rows = rows?;

    let heads = std::cell::RefCell::new(Vec::<Column>::new());
    let runner = subquery_runner_with(&ov.cat, ov, s, Some(&heads));
    let mut rs = ResultSet { columns: Vec::new(), rows: Vec::new(), charge: Some(Arc::new(Charge::default())), found: None, flags: Vec::new() };
    let (mut keys, mut done) = (Vec::new(), std::collections::HashSet::new());
    let twice = std::cell::RefCell::new(None::<String>);
    // The columns of `rs` that some run gave a value.
    let mut told: Vec<bool> = Vec::new();
    let mut one = |row: &[Value], ctx: &mut Ctx| -> Result<Vec<Vec<Value>>, String> {
        let near = |q: Option<&str>, n: &str| {
            if ambiguous(&before, q, n) {
                twice.borrow_mut().get_or_insert_with(|| super::told(q, n));
            }
            let at = locate(&before, q, n)?;
            let i = reads.iter().position(|r| *r == at)?;
            Some(match (&row[i], &before[at.0].def.columns[at.1].kind) {
                (Value::Text(t), Kind::Json) => Value::Json(t.clone()),
                (v, _) => v.clone(),
            })
        };
        ctx.modes = modes_for(&before);
        let r = runner(sub, &near, false, ctx);
        ctx.modes = saved.clone();
        if let Some(n) = twice.borrow().as_ref() {
            return Err(format!("Column '{}' in field list is ambiguous", n));
        }
        let r = r?.rows.clone();
        let now = heads.borrow().clone();
        if rs.columns.is_empty() {
            told = vec![false; now.len()];
            rs.columns = now.clone();
        }
        // (A run that gives only NULLs says nothing of a column's type; what
        // differs from run to run is told by all the rows.)
        for (i, n) in now.into_iter().enumerate().filter(|(i, _)| r.iter().any(|r| !r[*i].is_null())) {
            let c = &mut rs.columns[i];
            if !std::mem::replace(&mut told[i], true) {
                *c = n;
            } else if c.kind != n.kind {
                c.kind = None;
            }
        }
        Ok(r)
    };
    for row in rows.rows.iter_mut() {
        let k = row.pop().unwrap_or(Value::Null);
        if done.insert(k.to_text().map(|t| t.to_string())) {
            for r in one(row, ctx)? {
                if let Some(c) = &rs.charge {
                    c.add(row_bytes(&r))?;
                }
                rs.rows.push(r);
                keys.push(k.clone());
            }
        }
    }
    if done.is_empty() {
        // (For its columns.)
        one(&vec![Value::Null; reads.len()], ctx)?;
        rs.rows.clear();
    }
    // A column of a table before it keeps its name and type.
    let own_tables: Vec<&str> = sub.from.iter().chain(sub.joins.iter().map(|j| &j.table)).map(binding).collect();
    if sub.items.len() == rs.columns.len() {
        for (i, c) in sub.items.iter().zip(rs.columns.iter_mut()) {
            let SelItem::Expr(Expr::Col(q, n), alias) = i else { continue };
            if alias.is_none() {
                c.name = n.clone();
            }
            if sub.union.is_empty() && q.as_ref().is_some_and(|q| !own_tables.iter().any(|t| t.eq_ignore_ascii_case(q))) {
                if let Some((t, at)) = locate(&before, q.as_deref(), n) {
                    c.kind = Some(before[t].def.columns[at].kind.clone());
                }
            }
        }
    }
    if let Some(e) = outside() {
        return Err(e);
    }
    Ok(Some(Runs { rs, keys, on: Expr::Binary("=".into(), Box::new(key), Box::new(held)) }))
}

/// One value for all of them: an integer as it is, others as their bytes
/// (no two that differ may be one, whatever their collation).
fn key_of(reads: &[(usize, usize)], cols: &[Expr], before: &Sources) -> Expr {
    let str = |t: &str| Expr::Lit(Lit::Str(t.into()));
    if let [(t, c)] = reads {
        let def = &before[*t].def.columns[*c];
        if matches!(def.kind, Kind::Int { .. }) && !def.nullable && !before[*t].outer {
            return cols[0].clone();
        }
    }
    let f = |n: &str, a: Vec<Expr>| Expr::Func(n.into(), a);
    let parts = cols.iter().map(|c| f("ifnull", vec![f("hex", vec![f("concat", vec![c.clone()])]), str("N")]));
    f("concat_ws", std::iter::once(str("-")).chain(parts).collect())
}

/// The whole number that is the primary key of the one table that is read:
/// it says which row, without a look at the document in it.
fn row_key(reads: &[(usize, usize)], before: &Sources) -> Option<Expr> {
    let t = reads.first().filter(|(t, _)| reads.iter().all(|r| r.0 == *t))?.0;
    let (at, def) = (&before[t], &before[t].def);
    let [part] = def.pk.as_slice() else { return None };
    let c = &def.columns[part.col];
    let plain = part.prefix.is_none() && matches!(c.kind, Kind::Int { .. }) && !c.nullable && !def.hidden_key();
    (plain && !at.outer && at.db != DERIVED_DB).then(|| Expr::Col(Some(at.binding.clone()), c.name.clone()))
}

/// Does `name` belong to a table before the LATERAL one? (Then it is not
/// the outer query's.) A derived table's columns may not be known: a name
/// alone is taken for its, and is an error there if it is not.
pub(super) fn sibling(before: &[TableRef], q: Option<&str>, n: &str, cat: &Catalog, s: &Session) -> bool {
    before.iter().any(|t| match q {
        Some(q) => called(binding(t), q),
        None => match &t.sub {
            Some(q) if q.table.is_some() => q.items.iter().any(|i| matches!(i, SelItem::Expr(_, Some(a)) if a.eq_ignore_ascii_case(n))),
            Some(_) => true,
            None => cat.get(&format!("{}.{}", t.db.as_deref().unwrap_or(&s.database), t.name)).is_none_or(|d| d.column(n).is_some()),
        },
    })
}

// ---------- JSON_TABLE ----------

/// What a JSON_TABLE is asked of.
fn document(sub: &Select) -> Option<&Expr> {
    match sub.items.first()? {
        SelItem::Expr(Expr::Func(_, a), _) => a.get(1),
        _ => None,
    }
}

/// Its columns, without a row.
fn json_rows(t: &JsonTable) -> ResultSet {
    let columns = t.defs().into_iter().zip(t.kinds()).map(|(d, kind)| Column { kind: Some(kind), sort: digits_shown(d), ..Column::computed(d.name.clone()) }).collect();
    ResultSet { columns, rows: Vec::new(), charge: Some(Arc::new(Charge::default())), found: None, flags: Vec::new() }
}

/// The type of the one column of it that `sub` asks for.
pub(super) fn json_kind(sub: &Select) -> Option<Kind> {
    let [SelItem::Expr(Expr::Func(_, a), _)] = sub.items.as_slice() else { return None };
    let Some(Expr::Lit(Lit::Num(n))) = a.first() else { return None };
    sub.table.as_ref()?.kinds().into_iter().nth(n.parse().ok()?)
}

fn expand(ready: &json::Ready, doc: Value, kind: Option<&Kind>, rs: &mut ResultSet, ctx: &Ctx, s: &Session) -> Result<(), String> {
    let Some(doc) = json::document(doc, kind)? else { return Ok(()) };
    let charge = rs.charge.clone().unwrap_or_default();
    charge.add(doc.len())?;
    let r = ready.run(&doc, s, &ctx.more, &charge, &mut |row| {
        charge.add(row_bytes(&row))?;
        if rs.rows.len() >= MAX_RESULT_ROWS {
            return Err(format!("the result has more than {} rows; add a LIMIT", MAX_RESULT_ROWS));
        }
        rs.rows.push(row);
        Ok(())
    });
    charge.sub(doc.len());
    r
}

/// A JSON_TABLE that names nothing of the tables before it.
pub(super) fn alone(sub: &Select, t: &JsonTable, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    let mut rs = json_rows(t);
    if explain::on() {
        return Ok(rs);
    }
    let Some(doc) = document(sub) else { return Err("JSON_TABLE without a document".into()) };
    let ready = json::ready(t, s, &ctx.more)?;
    let mut one = select(&Select { items: vec![SelItem::Expr(doc.clone(), None)], ..Select::nothing() }, cat, rd, ctx, s)?;
    let kind = one.columns[0].kind.clone();
    if let Some(v) = one.rows.pop().and_then(|mut r| r.pop()) {
        expand(&ready, v, kind.as_ref(), &mut rs, ctx, s)?;
    }
    Ok(rs)
}

/// What MySQL says of a name in the document that is not there. `at`: the
/// JSON_TABLE's place among the tables of `sel`.
pub(super) fn argument(e: String, sel: &Select, at: usize) -> String {
    const LIST: &str = "' in 'field list'";
    if let Some(name) = e.strip_prefix("Unknown column '").and_then(|n| n.strip_suffix(LIST)) {
        let after = sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)).skip(at);
        return match name.rsplit_once('.').filter(|(q, _)| after.clone().any(|t| called(binding(t), q))) {
            Some((q, _)) => format!("Unknown table '{}' in a table function argument", q),
            None => format!("Unknown column '{}' in 'a table function argument'", name),
        };
    }
    match e.strip_suffix("in field list is ambiguous") {
        Some(name) => format!("{}in a table function argument is ambiguous", name),
        None => e,
    }
}
