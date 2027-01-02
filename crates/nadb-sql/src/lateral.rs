//! LATERAL: a derived table that names columns of the tables before it. It
//! is run once for each different set of values they have, and held with
//! those values as a key ([`KEY`]) that the join then asks for.

use super::*;
use crate::jsonfn::table as json;

/// The held table's columns that say for which rows before it a row is: this,
/// and with a number behind it.
pub(super) const KEY: &str = "\0lateral";

pub(super) struct Runs {
    pub rs: ResultSet,
    /// Each row's key.
    pub keys: Vec<Vec<Value>>,
    /// Of what type its parts are, where a column has them.
    pub kinds: Vec<Option<Kind>>,
    /// What the join asks: the key of the tables before it is the row's.
    pub on: Expr,
}

/// Which of the values that were run (`Ran`) a row before it has: a function
/// of a number for the map, and of what tells that row apart.
pub(crate) const VALUE: &str = "\0value";

/// What `VALUE` looks up: a row's key, and the number of its value.
pub(crate) type Values = HashMap<Vec<u8>, u32>;

/// What was run: each different value once, however many rows have it.
#[derive(Default)]
struct Ran {
    /// The value of each row before it, by what tells that row apart.
    rows: Values,
    /// The values' hashes, where a row is not told apart by its value.
    hashes: HashMap<Vec<u8>, u32>,
    /// The first row of each value.
    firsts: Vec<Vec<Value>>,
    /// The value of each row held.
    held: Vec<u32>,
}

impl Ran {
    /// Is it the first row with these values (None: with this key)?
    fn is_new(&mut self, key: Vec<Value>, values: Option<&[Value]>, charge: &Charge) -> Result<bool, String> {
        let row = row_encode(&key);
        if self.rows.contains_key(&row) {
            return Ok(false);
        }
        let next = self.firsts.len() as u32;
        let n = values.map_or(next, |v| *self.hashes.entry(crate::hashfn::sha256(&row_encode(v))).or_insert(next));
        charge.add(row.len() + 64)?;
        self.rows.insert(row, n);
        if n == next {
            charge.add(row_bytes(&key) + 64)?;
            self.firsts.push(key);
        }
        Ok(n == next)
    }

    /// `count` rows are held now.
    fn holds(&mut self, count: usize) {
        self.held.resize(count, self.firsts.len().saturating_sub(1) as u32);
    }

    /// Joined by the rows' own keys if no two share a value, else by its
    /// number, which is looked up once for each row before it.
    fn runs(self, rs: ResultSet, key: Vec<Expr>, kinds: Vec<Option<Kind>>, table: &str, ov: &mut Derived, ctx: &Ctx) -> Runs {
        let equal = |(i, k): (usize, Expr)| Expr::Binary("=".into(), Box::new(k), Box::new(Expr::Col(Some(table.to_string()), key_name(i))));
        let (key, kinds, keys) = if self.firsts.len() == self.rows.len() {
            (key, kinds, self.held.iter().map(|&n| self.firsts[n as usize].clone()).collect())
        } else {
            let id = ctx.more.keep_values(self.rows);
            ov.values.push((ctx.more.clone(), id));
            let args = std::iter::once(Expr::Lit(Lit::Num(id.to_string()))).chain(key).collect();
            (vec![Expr::Func(VALUE.into(), args)], vec![Some(Kind::Int { bits: 64, unsigned: false })], self.held.iter().map(|&n| vec![Value::Int(n.into())]).collect())
        };
        let on = key.into_iter().enumerate().map(equal).reduce(|a, b| Expr::Binary("and".into(), Box::new(a), Box::new(b))).expect("it reads something");
        Runs { rs, keys, kinds, on }
    }
}

/// Run `sub`, the table number `at` of `sel`; None if it names nothing of
/// the tables before it (then it is as any derived table).
pub(super) fn run(sel: &Select, at: usize, sub: &Select, ov: &mut Derived, ctx: &mut Ctx, s: &Session) -> Result<Option<Runs>, String> {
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
    let (key, kinds): (Vec<Expr>, Vec<Option<Kind>>) = keys_of(&reads, sub.table.is_some(), &before).into_iter().unzip();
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
    let table = binding(&sel.joins[own].table);
    let mut ran = Ran::default();
    let outside = || reads.iter().any(|r| r.0 < first).then(|| "LATERAL in brackets that names a table outside them is not supported yet".to_string());
    if let Some(t) = &sub.table {
        if let Some(e) = outside() {
            return Err(e.replace("LATERAL", "JSON_TABLE"));
        }
        let mut rs = json_rows(t);
        if !explain::on() {
            let items = document(sub).into_iter().chain(&key).enumerate().map(|(i, e)| SelItem::Expr(e.clone(), Some(format!("\0{}", i)))).collect();
            let saved = ctx.modes.clone();
            let rows = select(&Select { items, from: Some(from.clone()), joins, filter, ..Select::nothing() }, &ov.cat, &*ov, ctx, s);
            ctx.modes = saved;
            let mut rows = rows?;
            let kind = rows.columns[0].kind.clone();
            let ready = json::ready(t, s, &ctx.more)?;
            let charge = rs.charge.clone().unwrap_or_default();
            // (Each document is let go when its rows are there.)
            for mut row in rows.rows.drain(..) {
                let k = row.split_off(1);
                if ran.is_new(k, Some(&row), &charge)? {
                    expand(&ready, row.pop().unwrap_or(Value::Null), kind.as_ref(), &mut rs, ctx, s)?;
                    ran.holds(rs.rows.len());
                }
            }
        }
        return Ok(Some(ran.runs(rs, key, kinds, table, ov, ctx)));
    }
    let items = cols.iter().chain(&key).enumerate().map(|(i, e)| SelItem::Expr(e.clone(), Some(format!("\0{}", i)))).collect();
    let saved = ctx.modes.clone();
    let rows = select(&Select { items, from: Some(from.clone()), joins, filter, ..Select::nothing() }, &ov.cat, &*ov, ctx, s);
    ctx.modes = saved.clone();
    let mut rows = rows?;

    let heads = std::cell::RefCell::new(Vec::<Column>::new());
    let runner = subquery_runner_with(&ov.cat, &*ov, s, Some(&heads));
    let mut rs = ResultSet { columns: Vec::new(), rows: Vec::new(), charge: Some(Arc::new(Charge::default())), found: None, flags: Vec::new() };
    let charge = rs.charge.clone().unwrap_or_default();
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
    let long = reads.iter().any(|&(t, c)| !short(&before[t].def.columns[c].kind));
    for row in rows.rows.iter_mut() {
        let k = row.split_off(cols.len());
        if ran.is_new(k, long.then_some(&**row), &charge)? {
            for r in one(row, ctx)? {
                charge.add(row_bytes(&r))?;
                rs.rows.push(r);
            }
            ran.holds(rs.rows.len());
        }
    }
    if ran.rows.is_empty() {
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
    drop(runner);
    Ok(Some(ran.runs(rs, key, kinds, table, ov, ctx)))
}

pub(super) fn key_name(i: usize) -> String {
    if i == 0 { KEY.into() } else { format!("{}{}", KEY, i) }
}

/// What tells apart the rows before it, and the types of it. The join asks it
/// of every row, so it is never long and never made of something long: of a
/// table whose columns are short it is their values (equal ones are run once),
/// else, and for a JSON_TABLE, which row it is.
fn keys_of(reads: &[(usize, usize)], document: bool, before: &Sources) -> Vec<(Expr, Option<Kind>)> {
    let mut out = Vec::new();
    for of in reads.chunk_by(|a, b| a.0 == b.0) {
        let t = of[0].0;
        let (at, def) = (&before[t], &before[t].def);
        let col = |n: &str| Expr::Col(Some(at.binding.clone()), n.to_string());
        let short = of.iter().all(|&(_, c)| short(&def.columns[c].kind));
        let row = if short && !document { None } else { row_of(def) };
        if let Some(names) = row {
            // (Of a LEFT JOINed one there may be no row.)
            out.extend(names.into_iter().map(|(n, kind)| match kind {
                Some(kind) if !at.outer => (col(&n), Some(kind)),
                _ => (bytes_of(col(&n)), None),
            }));
            continue;
        }
        for &(_, c) in of {
            let c = &def.columns[c];
            out.push(match &c.kind {
                Kind::Int { .. } if !c.nullable && !at.outer => (col(&c.name), Some(c.kind.clone())),
                // (HEX() of more than 32 MiB is NULL: all would be one.)
                k if !self::short(k) => (or_none(Expr::Func("sha2".into(), vec![col(&c.name), Expr::Lit(Lit::Num("256".into()))])), None),
                _ => (bytes_of(col(&c.name)), None),
            });
        }
    }
    out
}

/// Which row of a table it is: its primary key, or the hidden column that
/// numbers it. None: not known (information_schema). A column without a type
/// can be NULL.
fn row_of(def: &TableDef) -> Option<Vec<(String, Option<Kind>)>> {
    let number = || def.column(crate::catalog::WHICH).map(|c| vec![(crate::catalog::WHICH.to_string(), Some(def.columns[c].kind.clone()))]);
    if def.pk.iter().all(|p| hidden(&def.columns[p.col].name)) {
        return number();
    }
    let mut out = Vec::new();
    for c in def.pk.iter().map(|p| &def.columns[p.col]) {
        out.push((c.name.clone(), Some(c.kind.clone())));
        // (Two TIMESTAMPs may be one time of the clock.)
        let second = crate::zone::second_of(&c.name);
        if c.stamp && def.column(&second).is_some() {
            out.push((second, None));
        }
    }
    Some(out)
}

/// At most some hundred bytes.
fn short(k: &Kind) -> bool {
    match k {
        Kind::Json => false,
        Kind::Text { members: Some(_), .. } => true,
        Kind::Text { max_chars, max_bytes, .. } => max_chars.map(u64::from).or(*max_bytes).is_some_and(|n| n <= 1024),
        Kind::Bytes { max, .. } => max.is_some_and(|n| n <= 1024),
        _ => true,
    }
}

/// A value as its bytes: no two that differ may be one, whatever their
/// collation.
fn bytes_of(c: Expr) -> Expr {
    or_none(Expr::Func("hex".into(), vec![Expr::Func("concat".into(), vec![c])]))
}

fn or_none(e: Expr) -> Expr {
    Expr::Func("ifnull".into(), vec![e, Expr::Lit(Lit::Str("N".into()))])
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
