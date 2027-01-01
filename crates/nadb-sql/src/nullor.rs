//! What a condition with OR or NOT says of the keys of one table.
//!
//! `c IS NULL OR c > 5` is asked of a key `(a, c)` in two ranges after
//! `a = 1`: the NULLs, and from 5 on. And of a column that cannot be NULL,
//! `c IS NULL` is never true and `c IS NOT NULL` always: what is left of the
//! condition then says more (here `c > 5` alone).
//!
//! This only narrows what is read. The condition itself stays as written and
//! is asked of every row read, so a condition that is not understood here is
//! one that says nothing, and no row is lost by it. What holds: every row for
//! which the condition is true is in the ranges. (NULL counts as not true, so
//! a NOT is first moved down to the columns.)

use super::*;
use crate::infoschema::is_info_schema;
use std::borrow::Cow;

/// A condition of more parts is left to `anyof.rs`, which counts its work: this
/// is asked again for each row of the tables before.
const PARTS: usize = 200;
/// So many ranges of one part of a key at most.
pub(super) const RANGES: usize = 64;

/// May the column hold no NULL, whatever is read? (Not of a derived table or
/// of the server's own: what those say of their columns is for show. That an
/// outer join adds NULLs is no matter: what narrows a table is asked of its
/// rows before they are joined.)
pub(super) fn never_null(src: &Source, col: usize) -> bool {
    src.db != DERIVED_DB && !is_info_schema(&src.db) && !src.def.columns[col].nullable
}

/// Before rows are read for `conds` and the ONs of `sources`: may an OR narrow
/// that in a strict write? Not if a row can make one of the conditions an error:
/// a row that is passed would not refuse the write.
pub(super) fn heed(sources: &Sources, conds: &[Expr], ctx: &mut Ctx) {
    if !STRICT_WRITE.get() && ctx.div0.is_none() {
        return;
    }
    let calm = conds.iter().all(|c| quiet(c, sources, ctx))
        && sources.iter().all(|s| s.on.iter().chain(s.groups.iter().filter_map(|g| g.on.as_ref())).chain(s.policy.iter().flatten()).all(|c| quiet(c, sources, ctx)));
    sources.calm.set(calm);
}

/// `f` worked out on trial, before a row asks for it: what it warns of, and a
/// division by 0 that a strict write would refuse at its end, are taken back.
/// Also whether there was nothing of either.
pub(super) fn trial<T>(ctx: &mut Ctx, f: impl FnOnce(&mut Ctx) -> T) -> (T, bool) {
    let mut said = Vec::new();
    let divided = ctx.div0.as_ref().map(|d| d.swap(0, Ordering::Relaxed));
    let v = ahead_quietly(ctx, &mut said, f);
    let failed = match (&ctx.div0, divided) {
        (Some(d), Some(was)) => d.swap(was, Ordering::Relaxed) != 0,
        _ => false,
    };
    (v, said.is_empty() && !failed)
}

/// Can no row make it an error? (Nor its constants: what they warn of is an
/// error of the first row that comes to them.)
pub(super) fn quiet(c: &Expr, sources: &Sources, ctx: &mut Ctx) -> bool {
    if settled::whole_numbers(c, sources) {
        if crate::template::checking() {
            assert!(quiet_fully(c, sources, ctx), "settled: {c:?} is not quiet");
        }
        return true;
    }
    quiet_fully(c, sources, ctx)
}

fn quiet_fully(c: &Expr, sources: &Sources, ctx: &mut Ctx) -> bool {
    match c {
        Expr::Unary("not", a) => quiet(a, sources, ctx),
        Expr::Binary(op, a, b) if op == "and" || op == "or" => quiet(a, sources, ctx) && quiet(b, sources, ctx),
        Expr::Is { e, what: Lit::Null, .. } if matches!(**e, Expr::Col(..)) => true,
        c if is_steady(c) => {
            let (v, clean) = trial(ctx, |ctx| eval(c, &|_, _| None, ctx));
            v.is_ok() && clean && !join::may_fail(c, ctx)
        }
        c => {
            // (Two columns of one kind: nothing is made into anything.)
            if let Expr::Binary(op, a, b) = c {
                if let (Some((s, a)), Some((t, b))) = (cell_of(a, sources), cell_of(b, sources)) {
                    let (a, b) = (&sources[s].def.columns[a].kind, &sources[t].def.columns[b].kind);
                    return matches!(op.as_str(), "=" | "<=>" | "<>" | "<" | "<=" | ">" | ">=") && !matches!(a, Kind::Json) && std::mem::discriminant(a) == std::mem::discriminant(b);
                }
            }
            (0..sources.len()).any(|si| {
                let (calm, clean) = trial(ctx, |ctx| anyof::calm(c, si, sources, ctx));
                calm && clean
            })
        }
    }
}

enum Tree<'e> {
    Never,
    /// Always true, or nothing is known.
    Any,
    Leaf(Cow<'e, Expr>),
    All(Vec<Tree<'e>>),
    One(Vec<Tree<'e>>),
}

/// `e`, or with `neg` what is true where `e` is false.
fn tree<'e>(e: &'e Expr, neg: bool, null: &dyn Fn(&Expr) -> bool, ctx: &mut Ctx) -> Tree<'e> {
    let leaf = |x: Expr| Tree::Leaf(Cow::Owned(x));
    match e {
        Expr::Unary("not", a) => tree(a, !neg, null, ctx),
        Expr::Binary(op, a, b) if op == "and" || op == "or" => {
            let all = (op == "and") != neg;
            let mut out = Vec::new();
            for x in [a, b] {
                match (tree(x, neg, null, ctx), all) {
                    (Tree::Never, true) => return Tree::Never,
                    (Tree::Any, false) => return Tree::Any,
                    (Tree::Never, false) | (Tree::Any, true) => {}
                    (Tree::All(l), true) | (Tree::One(l), false) => out.extend(l),
                    (t, _) => out.push(t),
                }
            }
            match (out.len(), all) {
                (0, true) => Tree::Any,
                (0, false) => Tree::Never,
                (1, _) => out.pop().expect("one"),
                (_, true) => Tree::All(out),
                (_, false) => Tree::One(out),
            }
        }
        Expr::Is { e: of, what: Lit::Null, not } if matches!(**of, Expr::Col(..)) => match (null(of), *not != neg) {
            (true, false) => Tree::Never,
            (_, true) => Tree::Any,
            (false, false) if neg => leaf(Expr::Is { e: of.clone(), what: Lit::Null, not: false }),
            (false, false) => Tree::Leaf(Cow::Borrowed(e)),
        },
        // (`? IS NULL OR c > ?`: of no row. What it warns of or refuses is
        // said where rows are read.)
        e if is_steady(e) => match trial(ctx, |ctx| eval(e, &|_, _| None, ctx)).0 {
            Ok(v) if v.is_null() || truthy(&v) == neg => Tree::Never,
            _ => Tree::Any,
        },
        e if !neg => Tree::Leaf(Cow::Borrowed(e)),
        Expr::Binary(op, a, b) => match op.as_str() {
            "<" => leaf(Expr::Binary(">=".into(), a.clone(), b.clone())),
            "<=" => leaf(Expr::Binary(">".into(), a.clone(), b.clone())),
            ">" => leaf(Expr::Binary("<=".into(), a.clone(), b.clone())),
            ">=" => leaf(Expr::Binary("<".into(), a.clone(), b.clone())),
            "<>" => leaf(Expr::Binary("=".into(), a.clone(), b.clone())),
            _ => Tree::Any,
        },
        Expr::In { e, list, not: true } => leaf(Expr::In { e: e.clone(), list: list.clone(), not: false }),
        Expr::Between { e, lo, hi, not: true } => leaf(Expr::Between { e: e.clone(), lo: lo.clone(), hi: hi.clone(), not: false }),
        _ => Tree::Any,
    }
}

type ByCol = HashMap<usize, Vec<Cond>>;

/// What an OR or a NOT says of each column of table `si`. `leaf`: what a
/// condition without them says. A condition that is never true says
/// `Cond::Never`.
pub(super) fn said(e: &Expr, si: usize, sources: &Sources, ctx: &mut Ctx, leaf: &dyn Fn(&Expr, &mut Ctx) -> ByCol) -> ByCol {
    let mut parts = 0;
    walk(e, &mut |x| parts += if let Expr::In { list, .. } = x { 1 + list.len() } else { 1 });
    if parts > PARTS {
        return ByCol::new();
    }
    let null = |c: &Expr| cell_of(c, sources).is_some_and(|(s, c)| s == si && never_null(&sources[si], c));
    let t = tree(e, false, &null, ctx);
    gather(&t, ctx, leaf).unwrap_or_else(|| ByCol::from([(0, vec![Cond::Never])]))
}

/// None: it is never true.
fn gather(t: &Tree, ctx: &mut Ctx, leaf: &dyn Fn(&Expr, &mut Ctx) -> ByCol) -> Option<ByCol> {
    match t {
        Tree::Never => None,
        Tree::Any => Some(ByCol::new()),
        Tree::Leaf(e) => {
            let of = leaf(e, ctx);
            (!never(&of)).then_some(of)
        }
        Tree::All(l) => {
            let mut all = ByCol::new();
            for t in l {
                for (c, conds) in gather(t, ctx, leaf)? {
                    all.entry(c).or_default().extend(conds);
                }
            }
            Some(all)
        }
        Tree::One(l) => {
            // (Of a column that each arm says something of.)
            let mut one: Option<HashMap<usize, Vec<Vec<Cond>>>> = None;
            for t in l {
                let Some(mut arm) = gather(t, ctx, leaf) else { continue };
                one = Some(match one {
                    None => arm.into_iter().map(|(c, x)| (c, vec![x])).collect(),
                    Some(mut o) => {
                        o.retain(|c, arms| arm.remove(c).map(|x| arms.push(x)).is_some());
                        o
                    }
                });
                if one.as_ref().is_some_and(HashMap::is_empty) {
                    return Some(ByCol::new());
                }
            }
            Some(one?.into_iter().map(|(c, mut arms)| (c, if arms.len() == 1 { arms.pop().expect("one") } else { vec![Cond::Any(arms)] })).collect())
        }
    }
}

/// Is one of them never true?
pub(super) fn never(by_col: &ByCol) -> bool {
    by_col.values().flatten().any(|c| match c {
        Cond::Never => true,
        Cond::Eq(v) => v.is_empty(),
        _ => false,
    })
}

/// A piece of one part of a key: from, and up to (None: open).
type Piece = (Vec<u8>, Option<Vec<u8>>);

/// Where in a key the values lie that all of `conds` allow, in order and
/// apart, and whether each piece is one value. None: they say nothing of it.
pub(super) fn pieces(conds: &[Cond], col: &ColDef, desc: bool) -> Option<(Vec<Piece>, bool)> {
    if col.stamp && crate::zone::named() {
        return moments(conds, col, desc);
    }
    let mut all: Option<(Vec<Piece>, bool)> = None;
    for (p, points) in conds.iter().filter_map(|c| piece(c, col, desc)) {
        all = Some(match all {
            None => (p, points),
            Some((q, _)) => (both(&q, &p), false),
        });
    }
    all.filter(|(p, _)| p.len() <= RANGES)
}

/// By the clock of a zone that puts it back, two pieces may overlap where
/// their bytes do not: only the NULLs are surely apart from the rest.
fn moments(conds: &[Cond], col: &ColDef, desc: bool) -> Option<(Vec<Piece>, bool)> {
    let [Cond::Any(arms)] = conds else { return None };
    let (nulls, rest): (Vec<_>, Vec<_>) = arms.iter().partition(|a| a.iter().any(|c| matches!(c, Cond::Null)));
    let [[one @ Cond::Range { .. }]] = rest.iter().map(|a| &a[..]).collect::<Vec<_>>()[..] else { return None };
    let mut out = range_piece(one, col, desc)?;
    if !nulls.is_empty() {
        out.extend(piece(&Cond::Null, col, desc)?.0);
    }
    out.sort();
    Some((out, false))
}

fn range_piece(c: &Cond, col: &ColDef, desc: bool) -> Option<Vec<Piece>> {
    let (lo, hi) = part_range(std::iter::once(c), &col.kind, desc)?;
    Some(vec![(lo.unwrap_or_default(), hi)])
}

fn piece(c: &Cond, col: &ColDef, desc: bool) -> Option<(Vec<Piece>, bool)> {
    let kind = &col.kind;
    let tk = text_key(kind);
    if tk == TextKey::Never {
        return None;
    }
    let point = |k: Vec<u8>| { let end = prefix_end(&k); (k, Some(end)) };
    match c {
        Cond::Never => Some((Vec::new(), true)),
        Cond::Null => {
            let mut k = Vec::new();
            key_encode(&mut k, &Value::Null, kind, None, desc);
            // (None after it: of a key that falls, NULL is the last.)
            Some((vec![(k, if desc { None } else { Some(vec![1]) })], true))
        }
        Cond::Eq(vals) => {
            let of = |v: &Value| match tk {
                TextKey::No | TextKey::Exact => {
                    let mut k = Vec::new();
                    key_encode(&mut k, &exact(v, kind)?, kind, None, desc);
                    Some(point(k))
                }
                TextKey::Same => {
                    let mut f = text_form(v, kind, None)?;
                    f.extend_from_slice(&[0, 1]);
                    Some(point(turned(f, desc)))
                }
                _ => {
                    let f = turned(text_form(v, kind, None)?, desc);
                    let (lo, hi) = space_range(desc);
                    let end = hi.map_or_else(|| prefix_end(&f), |h| [&f[..], &h].concat());
                    Some(([&f[..], &lo.unwrap_or_default()].concat(), Some(end)))
                }
            };
            let mut out = vals.iter().map(of).collect::<Option<Vec<_>>>()?;
            out.sort();
            out.dedup();
            Some((out, tk != TextKey::Spaces))
        }
        Cond::Range { .. } | Cond::Begins(_) => Some((range_piece(c, col, desc)?, false)),
        Cond::Any(arms) => {
            let (mut out, mut points) = (Vec::new(), true);
            for a in arms {
                let (p, one) = pieces(a, col, desc)?;
                out.extend(p);
                points &= one;
            }
            out.sort();
            out.dedup();
            Some((if points { out } else { joined(out) }, points))
        }
    }
}

/// Is `a` before `b`, as the end of a piece? (None: after all.)
fn sooner<'a>(a: &'a Option<Vec<u8>>, b: &'a Option<Vec<u8>>) -> &'a Option<Vec<u8>> {
    match (a, b) {
        (Some(x), Some(y)) => if x <= y { a } else { b },
        (None, _) => b,
        _ => a,
    }
}

/// Pieces in order, those that touch made one.
fn joined(sorted: Vec<Piece>) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    for (lo, hi) in sorted.into_iter().filter(|(lo, hi)| hi.as_ref().is_none_or(|h| lo < h)) {
        match out.last_mut() {
            Some((_, end)) if end.as_ref().is_none_or(|e| lo <= *e) => {
                if sooner(end, &hi) == &*end { *end = hi; }
            }
            _ => out.push((lo, hi)),
        }
    }
    out
}

/// What lies in a piece of each.
fn both(a: &[Piece], b: &[Piece]) -> Vec<Piece> {
    let mut out: Vec<Piece> = a.iter().flat_map(|(l, h)| b.iter().map(move |(m, i)| (l.max(m).clone(), sooner(h, i).clone()))).collect();
    out.sort();
    joined(out)
}

#[cfg(test)]
#[path = "nullor_tests.rs"]
mod tests;
