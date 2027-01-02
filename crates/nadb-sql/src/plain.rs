//! The short way of a SELECT that asks columns of one table, with plain
//! comparisons or none: from its parsed form straight to the rows. What the
//! long way works out for such a one is known beforehand, and here is only
//! that. Nothing is kept from one statement to the next. Anything else, and
//! anything that will be an error, is left to the long way.
//!
//! With `NADB_TEMPLATES=check` the long way is taken all the same, and has to
//! come to the same point with the same in hand.

use super::*;

/// All that `stream::walk` asks for.
pub(super) struct Ready {
    pub sources: Sources,
    pub cols: Vec<Column>,
    pub exprs: Vec<Expr>,
    pub filter: Vec<Expr>,
    pub ordered: Option<(Plan, bool, u64)>,
}

pub(super) fn ready(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Option<Ready> {
    let from = sel.from.as_ref()?;
    if from.sub.is_some() || !sel.joins.is_empty() || !sel.group_by.is_empty() || sel.having.is_some() || !sel.order_by.is_empty() || !sel.union.is_empty()
        || sel.distinct || sel.calc || sel.lock.is_some() || sel.limit == Some(0) || ctx.more.shape || ctx.more.searches.is_some()
        || explain::on() || STRICT_WRITE.get() || crate::zone::named() || crate::infoschema::is_info_schema(from.db.as_deref().unwrap_or(&s.database))
        || !sel.items.iter().all(|i| matches!(i, SelItem::Wild(None) | SelItem::Expr(Expr::Col(..), _)))
    {
        return None;
    }
    let mut sources = resolve_sources(from, &[], cat, s).ok()?;
    let src = &sources[0];
    if src.policy.is_some() || !sel.filter.as_ref().is_none_or(|f| settled::condition(f, &sources) && !about::meets(f, &sources)) {
        return None;
    }
    let mut need = vec![false; src.def.columns.len()];
    let (mut cols, mut exprs) = (Vec::with_capacity(sel.items.len()), Vec::with_capacity(sel.items.len()));
    for item in &sel.items {
        match item {
            SelItem::Expr(e @ Expr::Col(q, n), alias) => {
                let (_, c) = locate(&sources, q.as_deref(), n).filter(|_| !n.starts_with('@'))?;
                let mut col = column_of(src, &src.def.columns[c]);
                if let Some(a) = alias {
                    col.name = a.clone();
                }
                need[c] = true;
                cols.push(col);
                exprs.push(e.clone());
            }
            _ => for (i, c) in src.def.columns.iter().enumerate().filter(|(_, c)| !hidden(&c.name)) {
                need[i] = true;
                cols.push(column_of(src, c));
                exprs.push(Expr::Col(Some(src.binding.clone()), c.name.clone()));
            },
        }
    }
    // (A document is made ready first.)
    if !exprs.iter().all(|e| settled::settled(e, &sources, false)) {
        return None;
    }
    let mut filter = Vec::new();
    if let Some(f) = &sel.filter {
        walk(f, &mut |x| if let Expr::Col(q, n) = x {
            need[locate(&sources, q.as_deref(), n).expect("a settled condition").1] = true;
        });
        conjuncts(f, &mut filter);
    }
    ctx.modes = modes_for(&sources);
    let def = sources[0].def.clone();
    sources.list[0].need = Some(need);
    if !def.indexes.is_empty() && !rd.takes() && !rd.recorded() && rd.index_only(def.id) {
        sources.list[0].cover = Some(cover::order(sel, &exprs, &sources));
    }
    nullor::heed(&sources, &filter, ctx);
    let ordered = sel.limit.map(|l| l.saturating_add(sel.offset)).and_then(|w| {
        anyof::along(&sources[0], &filter, &sources, w, rd, ctx).filter(|_| plan_worth(&sources[0], 0, &filter, &sources, &vec![None], rd, ctx).is_none()).map(|p| (p, false, w))
    });
    Some(Ready { sources, cols, exprs, filter, ordered })
}

thread_local! {
    /// What the short way had in hand, until the long way comes there.
    static HELD: std::cell::RefCell<Option<Ready>> = const { std::cell::RefCell::new(None) };
}

/// The long way, which has to call `compare`.
pub(super) fn compared(r: Ready, long: impl FnOnce() -> Result<ResultSet, String>) -> Result<ResultSet, String> {
    HELD.with(|h| *h.borrow_mut() = Some(r));
    let done = long();
    let left = HELD.with(|h| h.borrow_mut().take());
    assert!(left.is_none(), "settled: the long way went elsewhere: {:?}", done.as_ref().map(|r| r.rows.len()));
    done
}

pub(super) fn compare(sources: &Sources, cols: &[Column], exprs: &[Expr], filter: &[Expr], ordered: &Option<(Plan, bool, u64)>) {
    let Some(r) = HELD.with(|h| h.borrow_mut().take()) else { return };
    let (a, b) = (&r.sources[0], &sources[0]);
    let plan = |o: &Option<(Plan, bool, u64)>| o.as_ref().map(|(p, back, w)| (p.index, p.ranges.clone(), p.score, *back, *w));
    assert!(sources.len() == 1 && std::sync::Arc::ptr_eq(&a.def, &b.def) && a.need == b.need && a.binding == b.binding, "settled: another table: {:?} {:?}", a.need, b.need);
    assert!(a.cover.as_ref().map(std::mem::discriminant) == b.cover.as_ref().map(std::mem::discriminant) && r.sources.calm.get() == sources.calm.get(), "settled: another cover of {:?}", exprs);
    assert!(format!("{:?}", r.cols) == format!("{:?}", cols), "settled: other columns\n  {:?}\n  {:?}", r.cols, cols);
    assert!(r.exprs == exprs && r.filter == filter, "settled: {:?} {:?}\n  long: {:?} {:?}", r.exprs, r.filter, exprs, filter);
    assert!(plan(&r.ordered) == plan(ordered), "settled: another order");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{Db, NOW};

    /// The review of 63644b82: where two collations or character sets meet, one
    /// gives way or it is an error, also if no row is read.
    #[test]
    fn texts_of_two_kinds_go_the_long_way() {
        let db = Db::new();
        db.ok("CREATE TABLE c (id INT PRIMARY KEY, a VARCHAR(9), g VARCHAR(9) COLLATE utf8mb4_general_ci, l VARCHAR(9) CHARACTER SET latin1, s VARCHAR(9) CHARACTER SET ascii)");
        struct Rows(usize);
        impl stream::Sink for Rows {
            fn fields(&mut self, _: &ResultSet) -> Result<(), String> { Ok(()) }
            fn row(&mut self, _: Vec<Value>) -> Result<(), String> { self.0 += 1; Ok(()) }
        }
        let read = |w: &str| {
            let Stmt::Select(sel) = Db::stmt(&format!("SELECT id FROM c WHERE {w}")) else { panic!() };
            let short = ready(&sel, &db.cat(), &db, &mut Ctx::new(NOW, 1), &db.s).is_some();
            let mut rows = Rows(0);
            (short, stream::select_to(&sel, &db.cat(), &db, &mut Ctx::new(NOW, 1), &db.s, &mut rows).map(|_| rows.0))
        };
        let wrong = |w: &str| {
            let (short, r) = read(w);
            assert!(!short && r.as_ref().is_err_and(|e| e.contains("Illegal mix of collations")), "{w}: {short} {r:?}");
        };
        wrong("a = g");
        db.ok("INSERT INTO c VALUES (1, 'e', 'e', 'e', 'e'), (2, 'x', 'y', 'z', 'w')");
        ["a = g", "a BETWEEN 'a' AND g", "a IN ('q', g)", "s = 'é'", "id = 1 AND a < g"].iter().for_each(|w| wrong(w));
        assert_eq!((read("a = l"), read("l = s")), ((false, Ok(1)), (false, Ok(1))));
        for w in ["a = 'e'", "g = 'E'", "a = 'é'", "l = 'e'", "s > 'a' AND s < 'f'"] {
            assert_eq!(read(w), (true, Ok(1)), "{w}");
        }
    }

    /// Which statements take it. (That it is right is asked wherever one is
    /// taken: these tests run with the check.)
    #[test]
    fn columns_of_one_table_go_the_short_way() {
        let db = Db::new();
        db.ok("CREATE TABLE t (id INT PRIMARY KEY, k INT, s VARCHAR(20), d DATE, j JSON, KEY(k))");
        db.ok("INSERT INTO t VALUES (1, 10, 'a', '2024-01-02', '[1]'), (2, 20, 'b', NULL, NULL), (3, 20, 'c', NULL, NULL)");
        db.ok("CREATE VIEW v AS SELECT id FROM t");
        struct Rows(Vec<Vec<Value>>);
        impl stream::Sink for Rows {
            fn fields(&mut self, _: &ResultSet) -> Result<(), String> { Ok(()) }
            fn row(&mut self, cells: Vec<Value>) -> Result<(), String> { self.0.push(cells); Ok(()) }
        }
        let short = |sql: &str| {
            let Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
            let cat = db.cat();
            let is = ready(&sel, &cat, &db, &mut Ctx::new(NOW, 1), &db.s).is_some();
            let mut rows = Rows(Vec::new());
            let _ = stream::select_to(&sel, &cat, &db, &mut Ctx::new(NOW, 1), &db.s, &mut rows);
            // The short way itself, without the check.
            if let Some(r) = ready(&sel, &cat, &db, &mut Ctx::new(NOW, 1), &db.s) {
                let (mut own, mut ctx) = (Rows(Vec::new()), Ctx::new(NOW, 1));
                ctx.modes = modes_for(&r.sources);
                stream::walk(&mut own, &sel, &cat, &db, &mut ctx, &r.sources, r.cols, &r.exprs, &r.filter, r.ordered).unwrap();
                assert_eq!(own.0, rows.0, "{sql}");
            }
            is
        };
        for yes in ["SELECT s FROM t WHERE id = 1", "SELECT t.s x, d, s FROM t WHERE k = 20 AND s <> 'b'", "SELECT id, s FROM t a WHERE a.k BETWEEN 5 AND 20 LIMIT 1", "SELECT k FROM t WHERE k > 10", "SELECT s FROM t", "SELECT id FROM t WHERE id = 1 OR k = 20 LIMIT 2, 5"] {
            assert!(short(yes), "{yes}");
        }
        for no in ["SELECT * FROM t WHERE id = 1", "SELECT j FROM t", "SELECT s FROM t WHERE id = '1'", "SELECT k + 1 FROM t", "SELECT s FROM t ORDER BY k", "SELECT DISTINCT k FROM t", "SELECT s FROM t WHERE id = 1 FOR UPDATE", "SELECT a.s FROM t a JOIN t b ON a.id = b.id",
            "SELECT COUNT(*) FROM t", "SELECT nosuch FROM t", "SELECT s FROM t LIMIT 0", "SELECT s FROM nosuch", "SELECT x.s FROM t", "SELECT s FROM t WHERE d = '2024-01-02'", "SELECT id FROM v WHERE id = 1"] {
            assert!(!short(no), "{no}");
        }
        db.ok("ALTER TABLE t DROP COLUMN j");
        assert!(short("SELECT * FROM t WHERE id = 1"));
    }
}
