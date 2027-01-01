//! What an OR says although it is one: each of its arms holds the same
//! condition (`(a.x = b.x AND a.y = 1) OR (a.x = b.x AND b.z = 2)` joins by
//! `a.x = b.x`), or each narrows the same table (`(a.y = 1 AND b.z = 1) OR
//! (a.y = 2 AND b.z = 2)` reads of `a` only 1 and 2). The first is taken out of
//! the OR (`x AND y OR x AND z` is `x AND (y OR z)`, with NULLs too), the
//! second is said beside it: a row for which the OR is true has met it.
use super::*;

/// Conditions in an OR that are looked through at most, with each other.
const PARTS: usize = 200;

fn split<'e>(e: &'e Expr, by: &str, out: &mut Vec<&'e Expr>) {
    match e {
        Expr::Binary(op, a, b) if op == by => {
            split(a, by, out);
            split(b, by, out);
        }
        e => out.push(e),
    }
}

/// The same condition, `b = a` for `a = b` too?
fn same(x: &Expr, y: &Expr) -> bool {
    x == y || matches!((x, y), (Expr::Binary(p, a, b), Expr::Binary(q, c, d)) if p == q && matches!(p.as_str(), "=" | "<>" | "<=>") && a == d && b == c)
}

fn joined(op: &str, of: Vec<Expr>) -> Option<Expr> {
    of.into_iter().reduce(|a, b| Expr::Binary(op.into(), Box::new(a), Box::new(b)))
}

/// `filter` with what its ORs over several tables imply. None: nothing new.
/// (An OR in which a row could warn or fail is left alone: it is asked of
/// fewer rows then.)
pub(super) fn widened(filter: &Expr, sources: &Sources, ctx: &mut Ctx) -> Option<Expr> {
    if sources.len() < 2 {
        return None;
    }
    let mut all = Vec::new();
    split(filter, "and", &mut all);
    let mut more: Vec<Expr> = Vec::new();
    // The conditions in their order, an OR without what was taken out of it.
    let mut left: Vec<Option<Expr>> = all.iter().map(|c| Some((*c).clone())).collect();
    for (at, or) in all.iter().enumerate().filter(|(_, c)| matches!(c, Expr::Binary(op, ..) if op == "or")) {
        let tables = match refs(or, sources) {
            Some(mut r) if join::pure(or) => {
                r.sort_unstable();
                r.dedup();
                r
            }
            _ => continue,
        };
        let mut arms = Vec::new();
        split(or, "or", &mut arms);
        let arms: Vec<Vec<&Expr>> = arms.into_iter().map(|a| {
            let mut out = Vec::new();
            split(a, "and", &mut out);
            out
        }).collect();
        if tables.len() < 2 || arms.iter().map(Vec::len).sum::<usize>() > PARTS {
            continue;
        }
        let common: Vec<&Expr> = arms[0].iter().copied().filter(|c| arms[1..].iter().all(|a| a.iter().any(|x| same(x, c)))).collect();
        let mut said: Vec<Expr> = common.iter().map(|c| (*c).clone()).collect();
        for &t in &tables {
            // (One table's part of each arm; an arm without one allows all.)
            let own = |a: &Vec<&Expr>| joined("and", a.iter().filter(|c| !common.iter().any(|x| same(x, c)) && refs(c, sources).is_some_and(|r| !r.is_empty() && r.iter().all(|&x| x == t))).map(|c| (*c).clone()).collect());
            if let Some(each) = arms.iter().map(own).collect::<Option<Vec<_>>>() {
                let mut kinds: Vec<Expr> = Vec::new();
                each.into_iter().for_each(|e| if !kinds.contains(&e) { kinds.push(e) });
                said.extend(joined("or", kinds));
            }
        }
        said.retain(|c| !all.iter().any(|x| same(x, c)) && !more.iter().any(|x| same(x, c)));
        if !said.is_empty() && nullor::quiet(or, sources, ctx) {
            more.extend(said);
            if !common.is_empty() {
                let rest = |a: &Vec<&Expr>| joined("and", a.iter().filter(|c| !common.iter().any(|x| same(x, c))).map(|c| (*c).clone()).collect());
                // (An arm that says no more than all of them is true by then.)
                left[at] = arms.iter().map(rest).collect::<Option<Vec<_>>>().and_then(|a| joined("or", a));
            }
        }
    }
    if more.is_empty() {
        return None;
    }
    more.extend(left.into_iter().flatten());
    joined("and", more)
}

/// The same for each ON.
pub(super) fn widened_ons(sources: &mut Sources, ctx: &mut Ctx) {
    for j in 0..sources.len() {
        if let Some(on) = sources[j].on.clone().and_then(|on| widened(&on, sources, ctx)) {
            sources.list[j].on = Some(on);
        }
    }
}
