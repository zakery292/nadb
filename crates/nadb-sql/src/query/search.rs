//! The two access paths share the ordinary WHERE test. The index only
//! narrows the candidate rows, never decides their visibility or join count.
use super::*;
use crate::fulltext::{self, Mode, Search, UNSUPPORTED};
use crate::search_terms::Leaf;

/// What a condition of WHERE looks for, if every row it finds has one of the
/// words: MATCH by itself, or a score above a number that is not negative.
fn found_by(e: &Expr) -> Option<(&str, &[Expr])> {
    let above = |e: &Expr| matches!(e, Expr::Lit(Lit::Num(n)) if n.parse::<f64>().is_ok_and(|x| x >= 0.0));
    let more = |e: &Expr| matches!(e, Expr::Lit(Lit::Num(n)) if n.parse::<f64>().is_ok_and(|x| x > 0.0));
    let e = match e {
        Expr::Binary(op, a, b) if op == ">" && above(b) || op == ">=" && more(b) => a,
        Expr::Binary(op, a, b) if op == "<" && above(a) || op == "<=" && more(a) => b,
        e => e,
    };
    match e {
        Expr::Func(n, a) if fulltext::mode(n).is_some() => Some((n, a)),
        _ => None,
    }
}

fn conjuncts_of(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    match e {
        Expr::Binary(op, a, b) if op == "and" => {
            conjuncts_of(a, f);
            conjuncts_of(b, f);
        }
        e => f(e),
    }
}

/// MySQL gives the rows of a search by their score where no order is asked
/// for. But of a Boolean one with a LIMIT, where nothing else asks for the
/// score, those that come first in the table (by its row numbers, here by the
/// primary key).
pub(super) fn by_score(sel: &Select) -> Option<Expr> {
    if sel.from.is_none() || !sel.order_by.is_empty() || !sel.group_by.is_empty() || sel.distinct || !sel.union.is_empty() || sel.lock.is_some() {
        return None;
    }
    let (mut first, mut bare, mut all) = (None, 0, 0);
    conjuncts_of(sel.filter.as_ref()?, &mut |e| if let Some((n, _)) = found_by(e) {
        let m = match e { Expr::Binary(_, a, b) => if fulltext::is_match(a) { a } else { b }, e => e };
        bare += usize::from(fulltext::is_match(e) && fulltext::mode(n) == Some(Mode::Boolean));
        first.get_or_insert_with(|| m.clone());
    });
    let first = first?;
    let exprs = select_exprs(sel);
    if exprs.iter().any(|e| has_agg(e)) { return None; }
    exprs.iter().for_each(|e| walk(e, &mut |x| all += usize::from(fulltext::is_match(x))));
    (sel.limit.is_none() || bare != all).then_some(first)
}

/// Make each MATCH of the statement ready: its index, its words, and if its
/// score is asked for how many rows there are and how many have each word. All
/// of it by the reader that the rows are then read by, so it is one state.
pub(super) fn bind(plan: &mut Select, exprs: &mut [Expr], sources: &mut Sources, rd: &dyn Reader, ctx: &mut Ctx) -> Result<bool, String> {
    let mut asked: Vec<(Expr, bool)> = Vec::new();
    let mut note = |e: &Expr, scored: bool| match asked.iter_mut().find(|(x, _)| x == e) {
        Some((_, s)) => *s |= scored,
        None => asked.push((e.clone(), scored)),
    };
    let mut narrows = false;
    for f in plan.filter.iter() {
        conjuncts_of(f, &mut |e| {
            narrows |= found_by(e).is_some();
            if fulltext::is_match(e) { note(e, false) } else { walk(e, &mut |x| if fulltext::is_match(x) { note(x, true) }) }
        });
    }
    let rest = exprs.iter().chain(&plan.having).chain(&plan.group_by).chain(plan.order_by.iter().map(|(e, _)| e));
    for e in rest.chain(sources.iter().flat_map(conditions_of)) {
        walk(e, &mut |x| if fulltext::is_match(x) { note(x, true) });
    }
    if asked.is_empty() { return Ok(false); }
    let mut names = Vec::with_capacity(asked.len());
    for (e, scored) in asked {
        let made = ready(&e, scored, sources, rd, ctx)?;
        names.push((e, made));
    }
    let put = |e: &mut Expr| {
        let mut any = false;
        walk(e, &mut |x| any |= fulltext::is_match(x));
        if any {
            *e = window::replace(e, &mut |x| names.iter().find(|(m, _)| m == x).map(|(_, made)| made.clone()));
        }
    };
    exprs.iter_mut().chain(&mut plan.filter).chain(&mut plan.having).chain(&mut plan.group_by).chain(plan.order_by.iter_mut().map(|(e, _)| e)).for_each(put);
    for src in sources.list.iter_mut() {
        src.on.iter_mut().chain(&mut src.narrow).chain(src.groups.iter_mut().filter_map(|g| g.on.as_mut())).for_each(put);
    }
    Ok(narrows)
}

fn conditions_of(src: &Source) -> impl Iterator<Item = &Expr> {
    src.on.iter().chain(&src.narrow).chain(src.groups.iter().filter_map(|g| g.on.as_ref()))
}

/// MATCH with the place of its search among those of the statement, and its
/// columns in the order of the index: `@N` reads them as one text.
fn ready(e: &Expr, scored: bool, sources: &Sources, rd: &dyn Reader, ctx: &mut Ctx) -> Result<Expr, String> {
    let Expr::Func(name, args) = e else { return Err(UNSUPPORTED.into()) };
    let mode = fulltext::mode(name).ok_or(UNSUPPORTED)?;
    let text = match args.first() {
        Some(Expr::Lit(Lit::Str(s) | Lit::Num(s))) => Some(s.clone()),
        Some(Expr::Lit(Lit::Null)) => None,
        _ => return Err(UNSUPPORTED.into()),
    };
    let (mut at, mut columns) = (None, Vec::new());
    for a in &args[1..] {
        let Expr::Col(q, n) = a else { return Err(UNSUPPORTED.into()) };
        let (si, c) = locate(sources, q.as_deref(), n).ok_or(UNSUPPORTED)?;
        if *at.get_or_insert(si) != si { return Err("Incorrect arguments to MATCH".into()); }
        columns.push(c);
    }
    let src = &sources[at.ok_or(UNSUPPORTED)?];
    if src.db == DERIVED_DB { return Err(UNSUPPORTED.into()); }
    let named = src.hints[0].allowed.as_ref().filter(|keys| !keys.is_empty());
    let i = src.def.indexes.iter().enumerate().position(|(i, ix)| serves(ix, &columns) && named.is_none_or(|keys| keys.contains(&Some(i))))
        .ok_or("Can't find FULLTEXT index matching the column list")?;
    let place = |c: usize| columns.iter().position(|x| *x == c).unwrap_or(0);
    let order: Vec<usize> = src.def.indexes[i].parts.iter().map(|p| place(p.col)).collect();
    let made = |n: usize| Expr::Func(fulltext::call(mode, Some(n)), std::iter::once(0).chain(order.iter().map(|o| o + 1)).map(|a| args[a].clone()).collect());
    let columns: Vec<usize> = order.iter().map(|o| columns[*o]).collect();
    if src.policy.is_some() { return Err(UNSUPPORTED.into()); }
    // (A subquery that is asked again for each row outside it: the same.)
    let (serial, table) = (ctx.more.serial, src.def.id);
    let known = ctx.more.searches.iter().flat_map(|s| s.iter()).position(|b| serial != 0 && b.serial == serial && b.table == table && b.columns == columns
        && b.mode == mode && b.text == text && (b.search.is_scored() || !scored));
    if let Some(n) = known { return Ok(made(n)); }
    let mut search = text.as_deref().map_or_else(|| Ok(Search::nothing()), |t| Search::parse(t, mode))?;
    if scored {
        let idle = ctx.more.shape || explain::on();
        let (from, to) = crate::catalog::count_range(&src.def, |_| true, false);
        let rows = if idle || search.leaves.is_empty() { 0 } else { rd.tally(&from, &to) as u64 };
        search.score_by(rows, &mut |l| if idle { 0 } else {
            let (from, to) = range(&src.def, i, l);
            rd.tally(&from, &to) as u64
        });
    }
    let mut all = ctx.more.searches.take().map_or_else(Vec::new, |s| Arc::try_unwrap(s).unwrap_or_else(|s| s.to_vec()));
    all.push(fulltext::Bound { serial, table, columns, mode, text, search: Arc::new(search) });
    let n = all.len() - 1;
    ctx.more.searches = Some(Arc::new(all));
    Ok(made(n))
}

/// Is it a full-text index on just these columns, in any order?
fn serves(ix: &IdxDef, columns: &[usize]) -> bool {
    ix.fulltext && ix.parts.len() == columns.len() && ix.parts.iter().all(|p| columns.contains(&p.col))
}

/// The entries of a word, or of all that begin so.
fn range(t: &TableDef, i: usize, l: &Leaf) -> Range {
    let mut k = prefix(t.id, t.indexes[i].id);
    k.push(1);
    push_escaped(&mut k, l.word.as_bytes());
    if l.prefix { k.truncate(k.len() - 2); }
    let end = prefix_end(&k);
    (k, end)
}

fn cost(p: &Plan, rd: &dyn Reader) -> Option<u64> {
    merge_ranges(&p.ranges).iter().try_fold(0u64, |n, (a,b)| {
        Some(n.saturating_add(rd.about(a, b).or_else(|| rd.rough(a, b))?))
    })
}

pub(super) fn choose(src: &Source, si: usize, conds: &[Expr], sources: &Sources, rd: &dyn Reader, ctx: &Ctx, usual: Option<Plan>) -> Option<Plan> {
    if usual.as_ref().is_some_and(|p| p.score.2 || p.ranges.is_empty()) { return usual; }
    let t = &src.def;
    // (Of several the one with the fewest entries.)
    let best = conds.iter().filter_map(found_by).filter_map(|(name, args)| {
        let search = fulltext::ready(name, ctx)?;
        let columns = args[1..].iter().map(|a| match a {
            Expr::Col(q, n) => locate(sources, q.as_deref(), n).filter(|(s, _)| *s == si).map(|(_, c)| c),
            _ => None,
        }).collect::<Option<Vec<_>>>()?;
        let i = t.indexes.iter().enumerate().position(|(i, ix)| serves(ix, &columns) && src.hints[0].allows(Some(i)))?;
        let (leaves, _) = search.cover(&|l| {
            let (a, b) = range(t, i, l);
            rd.about(&a, &b).or_else(|| rd.rough(&a, &b)).unwrap_or(1)
        });
        let ranges = leaves.iter().map(|&l| range(t, i, &search.leaves[l])).collect();
        Some(Plan { index: Some(i), ranges, score: (1, false, false), nulls: false, any: false })
    }).map(|p| (cost(&p, rd), p)).min_by_key(|(c, _)| c.unwrap_or(0));
    let Some((read, terms)) = best else { return usual };
    // Compare bytes of postings and ordinary ranges. Both secondary keys
    // require a row fetch. An ordered primary scan avoids random reads.
    let base = prefix(t.id, 0);
    let table = rd.about(&base, &prefix_end(&base)).or_else(|| rd.rough(&base, &prefix_end(&base)));
    if let Some(bytes) = read {
        if usual.as_ref().is_some_and(|u| cost(u, rd).is_some_and(|n| n < bytes)) {
            return usual;
        }
        if table.is_some_and(|n| n > 0 && bytes.saturating_mul(12) > n) {
            return usual;
        }
    }
    Some(terms)
}

/// Avoid the speculative backwards walk for a rare word. The page
/// needs at least OFFSET + LIMIT rows before we can stop that walk.
pub(super) fn prefer_sort(sources: &Sources, filter: &[Expr], rd: &dyn Reader, ctx: &mut Ctx, want: u64) -> bool {
    let p = plan_for_cost(&sources[0], 0, filter, sources, &vec![None; sources.len()], rd, ctx);
    p.is_some_and(|p| p.index.is_some_and(|i| sources[0].def.indexes[i].fulltext)
        && cost(&p, rd).is_none_or(|bytes| bytes <= want.saturating_mul(128).max(64 << 10)))
}

type Range = (Vec<u8>, Vec<u8>);

pub(super) fn read(t: &TableDef, i: usize, ranges: &[Range], pick: &Pick, rd: &dyn Reader,
    f: &mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>) -> Result<(), String>
{
    let mut keys = Vec::new();
    let limit = RESULT_LIMIT.load(Ordering::Acquire) / 4;
    let mut used = 0usize;
    let mut bad = false;
    let charge = Charge::default();
    for (a,b) in ranges {
        let before = used;
        rd.visit(a, b, &mut |k,v| {
            let Some(pk) = pk_of_entry(t, &t.indexes[i], k, v) else { bad = true; return false };
            used = used.saturating_add(pk.len() + 64);
            if used > limit { return false; }
            keys.push(row_key(t, &pk));
            true
        });
        if bad { return Err("index entry is unreadable".into()); }
        if used > limit || charge.add(used - before).is_err() {
            drop((keys, charge));
            return scan_rows(t, None, pick, rd, f);
        }
    }
    keys.sort_unstable();
    keys.dedup();
    anyof::Found::Keys(keys, charge).rows(t, pick, rd, f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Db;

    struct Estimates(u64);

    // A recording reader has only rough estimates.
    impl Reader for Estimates {
        fn get(&self, _: &[u8]) -> Option<Vec<u8>> { None }
        fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> { vec![] }
        fn rough(&self, k: &[u8], _: &[u8]) -> Option<u64> {
            Some(match k[5] {
                0 => 200_000_000,
                3 => self.0,
                2 if k.len() > 15 => 40_000,
                _ => 40_000_000,
            })
        }
    }

    #[test]
    fn rare_by_word_common_by_time_and_channel() {
        let d = Db::new();
        d.ok("CREATE TABLE m(id INT PRIMARY KEY,org BIGINT,channel BIGINT,deleted_at BIGINT,created_at BIGINT,b TEXT,
              KEY recent(org,deleted_at,created_at),KEY by_channel(org,channel,deleted_at,created_at),FULLTEXT f(b))");
        let plan = |estimate, extra: &str| {
            let stmt = Db::stmt(&format!("SELECT id FROM m WHERE org=1 AND deleted_at IS NULL AND MATCH(b) AGAINST('ma*' IN BOOLEAN MODE) {extra} ORDER BY created_at DESC LIMIT 20"));
            let rs = explain::explain(&stmt, None, &d.cat(), &Estimates(estimate), &mut Ctx::new(1, 1), &d.s).unwrap();
            rs.rows[0][6].to_text().unwrap()
        };
        assert_eq!(plan(400, ""), "f");
        assert_eq!(plan(9_000_000, ""), "recent");
        assert_eq!(plan(9_000_000, "AND channel=2"), "by_channel");
    }
}
