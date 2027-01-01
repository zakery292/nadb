//! The two access paths share the ordinary WHERE test. The index only
//! narrows the candidate rows, never decides their visibility or join count.
use super::*;
use crate::fulltext::{MATCH, Search, UNSUPPORTED};

fn arguments(conds: &[Expr]) -> Option<&[Expr]> {
    conds.iter().find_map(|e| match e {
        Expr::Func(n, a) if n == MATCH => Some(a.as_slice()),
        _ => None,
    })
}

pub(super) fn bind(sources: &Sources, filter: &[Expr], ctx: &mut Ctx) -> Result<bool, String> {
    let Some(args) = arguments(filter) else { return Ok(false) };
    let [Expr::Col(q, n), term] = args else { return Err(UNSUPPORTED.into()) };
    let (si, col) = locate(sources, q.as_deref(), n).ok_or(UNSUPPORTED)?;
    let src = &sources[si];
    if src.db == DERIVED_DB {
        return Err(UNSUPPORTED.into());
    }
    let named = src.hints[0].allowed.as_ref().filter(|keys| !keys.is_empty());
    if !src.def.indexes.iter().enumerate().any(|(i, ix)| ix.fulltext && ix.parts[0].col == col && named.is_none_or(|keys| keys.contains(&Some(i)))) {
        return Err("Can't find FULLTEXT index matching the column list".into());
    }
    if src.policy.is_some() || src.outer {
        return Err(UNSUPPORTED.into());
    }
    let search = match term {
        Expr::Lit(Lit::Str(s)) => Search::parse(s)?,
        Expr::Lit(Lit::Null) => Search::default(),
        _ => return Err(UNSUPPORTED.into()),
    };
    ctx.more.search = Some(Arc::new(search));
    Ok(true)
}

fn cost(p: &Plan, rd: &dyn Reader) -> Option<u64> {
    merge_ranges(&p.ranges).iter().try_fold(0u64, |n, (a,b)| {
        Some(n.saturating_add(rd.about(a, b).or_else(|| rd.rough(a, b))?))
    })
}

pub(super) fn choose(src: &Source, conds: &[Expr], sources: &Sources, rd: &dyn Reader, ctx: &Ctx, usual: Option<Plan>) -> Option<Plan> {
    if usual.as_ref().is_some_and(|p| p.score.2 || p.ranges.is_empty()) { return usual; }
    let Some([Expr::Col(q, n), _]) = arguments(conds) else { return usual };
    let Some((0, col)) = locate(sources, q.as_deref(), n) else { return usual };
    let t = &src.def;
    let Some(i) = t.indexes.iter().position(|ix| ix.fulltext && ix.parts[0].col == col) else { return usual };
    if !src.hints[0].allows(Some(i)) { return usual; }
    let search = ctx.more.search.as_ref()?;
    let range = |word: &str, exact: bool| {
        let mut k = prefix(t.id, t.indexes[i].id);
        k.push(1);
        push_escaped(&mut k, word.as_bytes());
        if !exact { k.truncate(k.len() - 2); }
        let end = prefix_end(&k);
        (k, end)
    };
    let ranges = search.exact.iter().map(|w| range(w, true)).chain(search.prefix.iter().map(|w| range(w, false))).collect();
    let terms = Plan { index: Some(i), ranges, score: (1, false, false), nulls: false, any: false };
    // Compare bytes of postings and ordinary ranges. Both secondary keys
    // require a row fetch. An ordered primary scan avoids random reads.
    let read = cost(&terms, rd);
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
