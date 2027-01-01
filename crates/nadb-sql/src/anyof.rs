//! A condition with OR read by keys: `a = 1 OR b = 2` reads the entries each
//! arm finds in an index of its own, puts the rows' primary keys together,
//! each once, and reads those rows in the order of the table.
//!
//! Only what the planner says of a condition without OR is used, once for
//! each arm (with what is ANDed to the OR), so each arm finds every row it is
//! true for. More does no harm: the caller checks the whole WHERE on each row,
//! as it does for all of the table. The rows come in the order in which a
//! read of the whole table gives them, so a LIMIT keeps the same ones.
//!
//! If one arm has no key, there is no such plan and the table is read.

use super::*;

/// So many arms at most.
const ARMS: usize = 2000;
/// What planning may take: a condition, a value of a list and a key looked at
/// for an arm are 1 each. It may run on the event loop, so it must be over in
/// some milliseconds; beyond it the table is read.
const WORK: usize = 20_000;
/// What the primary keys found may take, with what holds each. Beyond it the
/// table is read.
const HELD: usize = 16 << 20;
const EACH: usize = 48;
const ESTIMATED_ENTRY: f64 = 24.0;
/// Rows of an inner table are asked for by OR once for each row before them:
/// not of a table so small that it is better held.
const LONG: u64 = WIDE_FROM;

/// One plan for each key that is used, its ranges of all arms.
pub(super) struct AnyOf {
    pub arms: Vec<Plan>,
    /// What part of the table it finds, and about how many rows and bytes of
    /// rows (None: not known).
    size: Option<Size>,
}

#[derive(Clone, Copy)]
struct Size { part: f64, rows: f64, bytes: f64 }

/// What it found, before a row is given out.
pub(super) enum Found {
    /// All by the primary key: ranges of the rows themselves, ascending and
    /// apart in the order in which they are stored.
    Ranges(Plan),
    /// One covering index, in primary key order.
    Covered(cover::Held),
    /// Keys of rows, ascending, each once.
    Keys(Vec<Vec<u8>>, #[allow(dead_code)] Charge),
}

fn is_or(e: &Expr) -> bool {
    matches!(e, Expr::Binary(op, ..) if op == "or")
}

/// Is it a condition with OR and more than a thousand parts?
pub(super) fn long(e: &Expr) -> bool {
    let (mut or, mut parts) = (false, 0);
    walk(e, &mut |x| (or, parts) = (or || is_or(x), parts + 1));
    or && parts > 1000
}

fn split<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    match e {
        Expr::Binary(op, a, b) if op == "or" => {
            split(a, out);
            split(b, out);
        }
        e => out.push(e),
    }
}

/// Can no row make this an error? A strict write is refused by a row that
/// is one: then every row must be looked at, as before.
pub(super) fn calm(e: &Expr, si: usize, sources: &Sources, ctx: &mut Ctx) -> bool {
    match e {
        Expr::Binary(op, a, b) if op == "or" || op == "and" => calm(a, si, sources, ctx) && calm(b, si, sources, ctx),
        // (As an error, `<=>` is `=`.)
        Expr::Binary(op, a, b) if op == "<=>" => calm(&Expr::Binary("=".into(), a.clone(), b.clone()), si, sources, ctx),
        // (Numbers beside a number, texts beside a text: however many.)
        Expr::In { e: c, list, .. } if list.len() > 16 && matches!(**c, Expr::Col(..)) && cell_of(c, sources).is_some_and(|(s, c)| s == si && match sources[si].def.columns[c].kind {
            Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. } => list.iter().all(|x| matches!(x, Expr::Lit(Lit::Num(_))) && !crate::binfn::is_hex(x)),
            Kind::Text { members: None, .. } => list.iter().all(|x| matches!(x, Expr::Lit(Lit::Str(_)))),
            _ => false,
        }) => true,
        e if listed(e) > LIST => false,
        e => !join::may_fail(e, ctx) && Test::new(e, si, sources, ctx).is_some_and(|t| suits(e, &sources[si].def.columns[t.col].kind, ctx)),
    }
}

/// Does no constant of this simple condition warn beside a value of the
/// column (a number beside 'x', a text beside 5)? In a strict write that is an
/// error of the first row that comes to it.
fn suits(e: &Expr, kind: &Kind, ctx: &mut Ctx) -> bool {
    let sample = match kind {
        Kind::Json => return false,
        Kind::Text { .. } | Kind::Bytes { .. } => Value::Text("x".into()),
        Kind::Date => Value::Text("2024-01-01".into()),
        Kind::DateTime { .. } => Value::Text("2024-01-01 00:00:00".into()),
        Kind::Time { .. } => Value::Text("01:00:00".into()),
        _ => Value::Int(0),
    };
    let (column, others): (&Expr, Vec<&Expr>) = match e {
        Expr::Binary(_, a, b) if matches!(**a, Expr::Col(..)) => (a, vec![b]),
        Expr::Binary(_, a, b) => (b, vec![a]),
        Expr::In { e, list, .. } => (e, list.iter().collect()),
        Expr::Between { e, lo, hi, .. } => (e, vec![lo, hi]),
        _ => return true,
    };
    others.into_iter().all(|x| {
        let (mut said, pair) = (Vec::new(), Expr::Binary("=".into(), Box::new(column.clone()), Box::new(x.clone())));
        ahead_quietly(ctx, &mut said, |ctx| eval(&pair, &|_, _| Some(sample.clone()), ctx)).is_ok() && said.is_empty()
    })
}

type ByCol = HashMap<usize, Vec<Cond>>;

/// `all` is what every arm has: the conditions beside the OR, worked out once.
struct Search<'a> { rd: &'a dyn Reader, src: &'a Source, si: usize, sources: &'a Sources, bound: &'a Row<'a>, left: usize, all: ByCol, out: Vec<Plan> }

/// A list of more values narrows no key (`plan_from`): it is not worked out.
const LIST: usize = 1000;

fn listed(c: &Expr) -> usize {
    if let Expr::In { list, .. } = c { list.len() } else { 0 }
}

fn all_of<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    match e {
        Expr::Binary(op, a, b) if op == "and" => {
            all_of(a, out);
            all_of(b, out);
        }
        e => out.push(e),
    }
}

impl Search<'_> {
    fn conditions(&mut self, conds: &[&Expr], arm: bool, ctx: &mut Ctx) -> Option<ByCol> {
        let few = || conds.iter().copied().filter(|c| listed(c) <= LIST);
        self.left = self.left.checked_sub(few().map(|c| 1 + listed(c)).sum())?;
        Some(conditions_of(self.si, few(), self.sources, self.bound, arm, ctx))
    }

    /// Keys for each arm of `or`, into `out`. None: one has none.
    fn arms(&mut self, or: &Expr, ctx: &mut Ctx) -> Option<()> {
        let mut arms = Vec::new();
        split(or, &mut arms);
        for arm in arms {
            // (`:x IS NULL OR a = :x`: an arm without a column is true for
            // every row or for none.)
            if is_steady(arm) {
                let v = ahead_quietly(ctx, &mut Vec::new(), |ctx| eval(arm, &|_, _| None, ctx));
                if matches!(&v, Ok(v) if !truthy(v)) {
                    continue;
                }
                return None;
            }
            self.arm(arm, ctx)?;
        }
        Some(())
    }

    /// A key that serves all of an arm, or keys for an OR in it.
    fn arm(&mut self, arm: &Expr, ctx: &mut Ctx) -> Option<()> {
        let mut conds = Vec::new();
        all_of(arm, &mut conds);
        self.left = self.left.checked_sub(1 + self.src.def.indexes.len())?;
        // Its conditions go before those of all, and away again after it.
        let mine = self.conditions(&conds, true, ctx)?;
        let added: Vec<(usize, usize)> = mine.into_iter().map(|(col, cs)| {
            let n = cs.len();
            self.all.entry(col).or_default().splice(..0, cs);
            (col, n)
        }).collect();
        let found = match chosen(self.src, &self.all, self.rd) {
            Some(p) => {
                self.out.push(p);
                (self.out.len() <= ARMS).then_some(())
            }
            None => self.one_of(conds.into_iter(), ctx),
        };
        for (col, n) in added {
            self.all.get_mut(&col).expect("added").drain(..n);
        }
        found
    }

    /// Keys for the first OR among `conds` that has one for each arm.
    fn one_of<'e>(&mut self, conds: impl Iterator<Item = &'e Expr>, ctx: &mut Ctx) -> Option<()> {
        let from = self.out.len();
        for or in conds.filter(|c| is_or(c)) {
            if self.arms(or, ctx).is_some() {
                return Some(());
            }
            self.out.truncate(from);
        }
        None
    }
}

/// Two orders of a key: the bytes in the session's zone are not in the order
/// of the moments where a clock is put back or forward, so ranges cannot be
/// put together by them, and overlap where they seem not to.
fn turns(t: &TableDef, parts: &[Part]) -> bool {
    crate::zone::named() && parts.iter().any(|p| t.columns[p.col].stamp)
}

/// Keys for the ORs among `conds`, for a table that no one key serves. None:
/// there are none, or they find so much that the table is read sooner.
pub(super) fn plan(src: &Source, si: usize, conds: &[Expr], sources: &Sources, bound: &Row, rd: &dyn Reader, ctx: &mut Ctx) -> Option<AnyOf> {
    let start = prefix(src.def.id, 0);
    plan_for_reader(src, si, conds, sources, bound, conds.iter().any(is_or) && rd.about(&start, &prefix_end(&start)).is_none(), rd, ctx)
}

/// `noted`: what is read is noted or locked, so that few rows matter more
/// than time.
pub(super) fn plan_for_reader(src: &Source, si: usize, conds: &[Expr], sources: &Sources, bound: &Row, noted: bool, rd: &dyn Reader, ctx: &mut Ctx) -> Option<AnyOf> {
    if !conds.iter().any(is_or) {
        return None;
    }
    // (What a constant warns of is said where rows are read, as without a
    // key: in a strict write it would refuse the statement.)
    ahead_quietly(ctx, &mut Vec::new(), |ctx| look(src, si, conds, sources, bound, noted, rd, ctx))
}

fn look(src: &Source, si: usize, conds: &[Expr], sources: &Sources, bound: &Row, noted: bool, rd: &dyn Reader, ctx: &mut Ctx) -> Option<AnyOf> {
    if (STRICT_WRITE.get() || ctx.div0.is_some()) && !conds.iter().all(|c| calm(c, si, sources, ctx)) {
        return None;
    }
    let t = &src.def;
    let mut arms: Vec<Plan> = Vec::new();
    let mut search = Search { rd, src, si, sources, bound, left: WORK, all: HashMap::new(), out: Vec::new() };
    let beside: Vec<&Expr> = conds.iter().filter(|c| !is_or(c)).chain(src.policy.iter().flatten()).collect();
    search.all = search.conditions(&beside, false, ctx)?;
    search.one_of(conds.iter(), ctx)?;
    for p in search.out {
        if p.score.0 == usize::MAX {
            continue; // never true
        }
        match arms.iter_mut().find(|a| a.index == p.index) {
            Some(a) => {
                a.ranges.extend(p.ranges);
                a.score = (a.score.0.max(p.score.0), a.score.1 || p.score.1, a.score.2 && p.score.2);
            }
            None => arms.push(p),
        }
    }
    for a in &mut arms {
        if turns(t, a.index.map_or(&t.pk, |i| &t.indexes[i].parts)) {
            a.ranges.sort();
            a.ranges.dedup();
        } else {
            a.ranges = merge_ranges(&a.ranges);
        }
    }
    let size = size(t, &arms, rd);
    let known = size.is_some_and(|s| s.bytes / s.part.max(1e-9) >= WIDE_FROM as f64);
    // (A row is locked when it is read: not one that is then not looked up.)
    let by_rows = arms.iter().all(|a| a.index.is_none());
    if rd.takes() && (!by_rows || turns(t, &t.pk)) && arms.iter().any(|a| a.index.is_none()) {
        return None;
    }
    if known && !noted && !src.hints[0].force && arms.iter().any(|a| too_wide(t, a, rd)) {
        return None;
    }
    // (Ranges of the rows themselves: up to a quarter, as all threads read
    // the table; noted, they are read by one either way.)
    let wide = |s: &Size| s.part * match (by_rows, noted) { (true, true) => 0.0, (true, false) => 4.0, (false, true) => 3.0, (false, false) => 12.0 } > 1.0;
    if known && !src.hints[0].force && size.as_ref().is_some_and(wide) {
        return None;
    }
    Some(AnyOf { arms, size })
}

fn size(t: &TableDef, arms: &[Plan], rd: &dyn Reader) -> Option<Size> {
    let all = |id| rd.rough(&prefix(t.id, id), &prefix_end(&prefix(t.id, id)));
    let table = all(0)? as f64;
    let (mut part, mut rows) = (0.0, 0.0);
    for a in arms {
        let read = a.ranges.iter().map(|(a, b)| rd.rough(a, b)).sum::<Option<u64>>()? as f64;
        let of = match a.index {
            None => table,
            Some(i) => all(t.indexes[i].id)? as f64,
        };
        part += read / of.max(1.0);
        // (An entry takes some 24 bytes, a row more.)
        rows += read / ESTIMATED_ENTRY;
    }
    Some(Size { part, rows, bytes: part * table })
}

/// Do the keys lead to so few rows that sorting them costs less than walking
/// the table in the order asked for until `want` are found?
pub(super) fn sooner(src: &Source, conds: &[Expr], sources: &Sources, want: u64, rd: &dyn Reader, ctx: &mut Ctx) -> bool {
    let Some(AnyOf { size: Some(s), .. }) = plan(src, 0, conds, sources, &vec![None], rd, ctx) else { return false };
    // (A row by its key costs as much as 12 on the way. That way is as long
    // as it looks only if nothing else refuses rows, so 8 times that is
    // still not taken.)
    s.bytes <= FEW as f64 && 12.0 * s.part * s.rows < 8.0 * want as f64
}

/// Is the first table read by such a plan? (Then it is not read by several
/// threads.)
pub(super) fn serves(sources: &Sources, conds: &[Expr], rd: &dyn Reader, ctx: &mut Ctx) -> bool {
    plan(&sources[0], 0, conds, sources, &vec![None; sources.len()], rd, ctx).is_some()
}

/// `plan` for an inner table, for one row of the tables before it.
pub(super) fn inner(src: &Source, j: usize, conds: &[Expr], sources: &Sources, bound: &Row, rd: &dyn Reader, ctx: &mut Ctx) -> Option<AnyOf> {
    let start = prefix(src.def.id, 0);
    if !conds.iter().any(is_or) || rd.rough(&start, &prefix_end(&start)).is_none_or(|n| n < LONG) {
        return None;
    }
    plan(src, j, conds, sources, bound, rd, ctx)
}

/// Rows of a first table that each look up the second's by an OR, sooner
/// than all of the second's are read.
const FIRST: usize = 200;

/// Has the first table so few rows, and is the second read by an OR for them?
/// (Asked of the first row; `conds`: of the second.)
pub(super) fn follows(sources: &Sources, conds: &[Expr], rd: &dyn Reader, ctx: &mut Ctx) -> bool {
    if !conds.iter().any(is_or) {
        return false;
    }
    let t = &sources[0].def;
    let start = prefix(t.id, 0);
    // (Not where what is read is noted.)
    if rd.about(&start, &prefix_end(&start)).is_none() {
        return false;
    }
    let rows = rd.scan(&start, &prefix_end(&start), FIRST + 1);
    let Some((_, first)) = rows.first().filter(|_| rows.len() <= FIRST) else { return false };
    let mut vals = Vec::new();
    if Pick::new(0, std::iter::empty(), sources, ctx).0.decode_into(first, t.columns.len(), &mut vals).is_err() {
        return false;
    }
    let mut row: Row = vec![None; sources.len()];
    row[0] = Some(vals.into());
    inner(&sources[1], 1, conds, sources, &row, rd, ctx).is_some()
}

/// For a LIMIT without an order: the table itself, if its first `want` rows
/// are there sooner than all the keys are read. (A key costs half a row on
/// the way; 8 times as above.)
pub(super) fn along(src: &Source, conds: &[Expr], sources: &Sources, want: u64, rd: &dyn Reader, ctx: &mut Ctx) -> Option<Plan> {
    if src.hints[0].force { return None; }
    let id = src.def.id;
    plan(src, 0, conds, sources, &vec![None], rd, ctx)?.size.filter(|s| 0.5 * s.part * s.rows > 8.0 * want as f64)?;
    Some(Plan { index: None, ranges: vec![(prefix(id, 0), prefix(id, 1))], score: (0, false, false), nulls: false, any: false })
}

impl AnyOf {
    /// To keep primary order we would hold every entry. Skip the first
    /// pass if the estimate already exceeds the budget. The actual charge
    /// still applies when the estimate is low or missing.
    pub(super) fn buffered_index(&self, src: &Source) -> Option<usize> {
        let [p] = &self.arms[..] else { return None };
        let bytes = ESTIMATED_ENTRY + cover::ENTRY_OVERHEAD as f64;
        p.index.filter(|_| cover::serves(src, p) && self.size.is_none_or(|s| s.rows * bytes <= HELD as f64))
    }

    pub fn find_for(self, src: &Source, rd: &dyn Reader, ctx: &Ctx) -> Result<Option<Found>, String> {
        if let Some(i) = self.buffered_index(src) {
            if let Some(held) = cover::collect(&src.def, i, &self.arms[0].ranges, rd, ctx, HELD)? {
                return Ok(Some(Found::Covered(held)));
            }
            // Retry with just primary keys. No row has been returned.
        }
        self.find(&src.def, rd, ctx)
    }

    /// Read the keys. None: more than may be held; read the table.
    pub fn find(self, t: &TableDef, rd: &dyn Reader, ctx: &Ctx) -> Result<Option<Found>, String> {
        let mut arms = self.arms;
        if arms.iter().all(|a| a.index.is_none()) && !turns(t, &t.pk) {
            return Ok(Some(Found::Ranges(arms.pop().unwrap_or(Plan { index: None, ranges: Vec::new(), score: (usize::MAX, false, true), nulls: false, any: false }))));
        }
        let charge = Charge::default();
        let (mut keys, mut held) = (Vec::new(), 0);
        for a in &arms {
            for (start, end) in &a.ranges {
                let mut from = start.clone();
                loop {
                    ctx.more.go_on()?;
                    let (page, more) = rd.scan_page(&from, end, PAGE, false);
                    let mut size = 0;
                    for (k, v) in &page {
                        let key = match a.index {
                            None => k.clone(),
                            Some(i) => row_key(t, &pk_of_entry(t, &t.indexes[i], k, v).ok_or("index entry is unreadable")?),
                        };
                        size += key.len() + EACH;
                        keys.push(key);
                    }
                    held += size;
                    if held > HELD || charge.add(size).is_err() {
                        return Ok(None);
                    }
                    let Some((last, _)) = page.last().filter(|_| more) else { break };
                    from.clone_from(last);
                    from.push(0);
                }
            }
        }
        keys.sort_unstable();
        keys.dedup();
        Ok(Some(Found::Keys(keys, charge)))
    }
}

/// `f` for each row that comes after the last one: ranges that are apart give
/// rows in rising order, and if they were not, no row comes twice.
fn rising<'f>(f: &'f mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>) -> impl FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String> + 'f {
    let mut last: Option<Vec<u8>> = None;
    move |pk, vals| {
        match &mut last {
            Some(l) if pk <= l.as_slice() => return Ok(true),
            Some(l) => {
                l.clear();
                l.extend_from_slice(pk);
            }
            None => last = Some(pk.to_vec()),
        }
        f(pk, vals)
    }
}

impl Found {
    /// `rows`, holding one at a time: for a client that may be slow to take
    /// them.
    pub fn one_by_one(&self, t: &TableDef, pick: &Pick, rd: &dyn Reader, f: &mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>) -> Result<(), String> {
        let by = RowsBy::new(t, pick.need.as_deref(), rd);
        let rd = by.rd();
        let ranges = match self {
            Found::Covered(held) => return held.rows(t, pick, rd, f),
            Found::Ranges(p) => &p.ranges,
            Found::Keys(keys, _) => {
                for key in keys {
                    let Some(row) = rd.get(key) else { continue };
                    if !visit_page(t, None, &[(key.clone(), row)], pick, rd, &mut 0, f)? {
                        break;
                    }
                }
                return Ok(());
            }
        };
        let f = &mut rising(f);
        for (start, end) in ranges {
            let mut from = start.clone();
            loop {
                let (page, more) = rd.scan_page(&from, end, PAGE, false);
                if !visit_page(t, None, &page, pick, rd, &mut 0, f)? {
                    return Ok(());
                }
                let Some((last, _)) = page.last().filter(|_| more) else { break };
                from.clone_from(last);
                from.push(0);
            }
        }
        Ok(())
    }

    /// `scan_rows` of what was found.
    pub fn rows(&self, t: &TableDef, pick: &Pick, rd: &dyn Reader, f: &mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>) -> Result<(), String> {
        let keys = match self {
            Found::Covered(held) => return held.rows(t, pick, rd, f),
            Found::Ranges(p) => return scan_rows(t, Some(p), pick, rd, &mut rising(f)),
            Found::Keys(keys, _) => keys,
        };
        let by = RowsBy::new(t, pick.need.as_deref(), rd);
        let rd = by.rd();
        // (Few at first: `f` may stop early.)
        let (mut left, mut ahead) = (&keys[..], 16);
        while !left.is_empty() {
            let (now, rest) = left.split_at(left.len().min(ahead));
            (left, ahead) = (rest, (ahead * 4).min(4 * PAGE));
            let sorted: Vec<&[u8]> = now.iter().map(Vec::as_slice).collect();
            let mut found = if now.len() < TOGETHER { None } else { rd.get_sorted(&sorted) }.unwrap_or_default().into_iter();
            for key in now {
                let row = found.next().flatten().unwrap_or_else(|| rd.get(key));
                // (No row: an entry of a row that is gone.)
                let Some(row) = row else { continue };
                if !visit_page(t, None, &[(key.clone(), row)], pick, rd, &mut 0, f)? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

/// The rows `found` by the arms of an OR, or those of one plan, or all.
pub(super) fn read(t: &TableDef, plan: Option<&Plan>, found: Option<&Found>, pick: &Pick, rd: &dyn Reader, f: &mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>) -> Result<(), String> {
    match found {
        Some(x) => x.rows(t, pick, rd, f),
        None => scan_rows(t, plan, pick, rd, f),
    }
}

/// The bounds that every arm of an OR sets on a column, together: from the
/// lowest to the highest. `at < x OR (at = x AND id < y)` is only true where
/// `at <= x`, so a key in the order of `at` is walked from there.
pub(super) fn hull(conds: &[Expr], sources: &Sources, ctx: &mut Ctx) -> Vec<(usize, Cond)> {
    if !conds.iter().any(is_or) {
        return Vec::new();
    }
    ahead_quietly(ctx, &mut Vec::new(), |ctx| bounds(conds, sources, ctx))
}

fn bounds(conds: &[Expr], sources: &Sources, ctx: &mut Ctx) -> Vec<(usize, Cond)> {
    let t = &sources[0].def;
    let mut out = Vec::new();
    for c in conds.iter().filter(|c| is_or(c)) {
        let mut arms = Vec::new();
        split(c, &mut arms);
        if arms.len() > 64 {
            continue;
        }
        let arms: Vec<_> = arms.into_iter().map(|arm| {
            let mut all = Vec::new();
            all_of(arm, &mut all);
            conditions_of(0, all.into_iter().filter(|c| listed(c) <= LIST), sources, &vec![None], true, ctx)
        }).collect();
        for &col in arms[0].keys() {
            let column = &t.columns[col];
            // (A moment that is there twice has two keys.)
            if column.stamp && crate::zone::named() {
                continue;
            }
            let key = |v: &Value| match text_key(&column.kind) {
                TextKey::No => {
                    let mut k = Vec::new();
                    key_encode(&mut k, &exact(v, &column.kind)?, &column.kind, None, false);
                    Some(k)
                }
                TextKey::Same | TextKey::Spaces => text_form(v, &column.kind, None),
                TextKey::Never | TextKey::Exact => None,
            };
            type End = Option<(Vec<u8>, Value)>;
            let ends = |cs: &Vec<Cond>| -> (End, End) {
                let end = |v: &Value| key(v).map(|k| (k, v.clone()));
                for c in cs {
                    match c {
                        Cond::Eq(v) if !v.is_empty() => {
                            let Some(all) = v.iter().map(end).collect::<Option<Vec<_>>>() else { continue };
                            return (all.iter().min_by(|a, b| a.0.cmp(&b.0)).cloned(), all.iter().max_by(|a, b| a.0.cmp(&b.0)).cloned());
                        }
                        Cond::Range { lo, hi } => return (lo.as_ref().and_then(|x| end(&x.0)), hi.as_ref().and_then(|x| end(&x.0))),
                        _ => {}
                    }
                }
                (None, None)
            };
            let Some(ends) = arms.iter().map(|a| a.get(&col).map(ends)).collect::<Option<Vec<_>>>() else { continue };
            let lo = ends.iter().map(|e| e.0.as_ref()).collect::<Option<Vec<_>>>().and_then(|v| v.into_iter().min_by(|a, b| a.0.cmp(&b.0)));
            let hi = ends.iter().map(|e| e.1.as_ref()).collect::<Option<Vec<_>>>().and_then(|v| v.into_iter().max_by(|a, b| a.0.cmp(&b.0)));
            if lo.is_some() || hi.is_some() {
                out.push((col, Cond::Range { lo: lo.map(|x| (x.1.clone(), true)), hi: hi.map(|x| (x.1.clone(), true)) }));
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "anyof_tests.rs"]
mod tests;
