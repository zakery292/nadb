//! Stored values that an expression made, and the version of the rules that
//! made them (doc 10, "Values of expressions of an older version").
//!
//! A generated column, the hidden column of a key on an expression and the
//! word of a CHECK are worked out once, when the row is written. Where a
//! later version of nadb gives such an expression another value (it had a
//! fault), the rows there are keep the old one: a key does not find them, a
//! UNIQUE one takes duplicates. So a table is *clean* only when it was looked
//! through by the version that reads it, and since then every row was
//! written by that version:
//!
//! - `RULES` counts the changes of what expressions give.
//! - The mark of the whole ('E' in the catalog): the rules of the
//!   Peacekeeper, its term, and an epoch. A new Peacekeeper carries the epoch
//!   on only if the term before its own is the one in the mark, with its own
//!   rules: else rows may have been written by others, and it begins a new
//!   one. A version that knows no marks leaves its term in the log and not
//!   in the mark.
//! - The mark of a table ('E' + its id): the rules and the epoch it was found
//!   clean in.
//!
//! A table is trusted while its mark is that of the whole, and that one is
//! of the term of the last entry this node has applied. Anything else, and
//! anything not known, is not clean: then no condition is answered from the
//! hidden column of a key on an expression (query::conditions).

use std::sync::Arc;

use crate::ast::Expr;
use crate::catalog::{prefix, prefix_end, Catalog, Reader, TableDef, HIDDEN_EXPR};
use crate::eval::{Ctx, Writes};
use crate::exec::Batch;
use crate::value::{row_decode, row_encode, Value};

/// To be raised by every change after which some expression gives another
/// value, or an error, for the same row: `rules.txt` holds what they give,
/// and its test fails where that changed and this did not. (No mark: 0.1.0,
/// or older.)
pub const RULES: u32 = 9;

/// How long a table's mark is.
pub(crate) const MARK: usize = 12;

/// 'E' in the catalog; with a table's id after it, that table's.
fn mark_key() -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'E');
    k
}

fn table_key(id: u32) -> Vec<u8> {
    [mark_key(), id.to_be_bytes().to_vec()].concat()
}

/// Is it one of these marks? (They say what one cluster's nodes did, so no
/// backup holds them.)
pub fn is_mark(key: &[u8]) -> bool {
    key.starts_with(&mark_key())
}

/// The marks there are.
pub fn marks(rd: &dyn Reader) -> Vec<Vec<u8>> {
    rd.scan(&mark_key(), &prefix_end(&mark_key()), usize::MAX).into_iter().map(|(k, _)| k).collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Whole {
    rules: u32,
    epoch: u64,
    term: u64,
}

impl Whole {
    fn read(rd: &dyn Reader) -> Option<Whole> {
        let v = rd.get(&mark_key())?;
        let (rules, rest) = v.split_first_chunk::<4>()?;
        let (epoch, rest) = rest.split_first_chunk::<8>()?;
        Some(Whole { rules: u32::from_be_bytes(*rules), epoch: u64::from_be_bytes(*epoch), term: u64::from_be_bytes(*rest.first_chunk::<8>()?) })
    }

    fn encode(&self) -> Vec<u8> {
        [&self.rules.to_be_bytes()[..], &self.epoch.to_be_bytes(), &self.term.to_be_bytes()].concat()
    }

    /// What the mark of a table found clean now says (MARK bytes).
    fn clean(&self) -> Vec<u8> {
        [&self.rules.to_be_bytes()[..], &self.epoch.to_be_bytes()].concat()
    }
}

/// Does a row of `t` hold what an expression gave when it was written?
pub fn stores(t: &TableDef) -> bool {
    t.columns.iter().any(|c| c.generated.is_some()) || t.checks.iter().any(|c| c.active())
}

fn has_key_on_expr(t: &TableDef) -> bool {
    t.columns.iter().any(|c| c.name.starts_with(HIDDEN_EXPR))
}

/// What a catalog knows of the marks (`judge`).
#[derive(Clone, Debug, Default)]
pub struct Judged {
    /// The epoch, if the mark of the whole is of these rules and of the term
    /// asked about.
    pub epoch: Option<u64>,
    /// The tables with such values that are not known to be clean.
    pub open: Vec<Arc<TableDef>>,
}

/// Which tables of `cat` are clean, by the marks in `rd`, for a node whose
/// last applied entry is of `term` (None: not known)?
pub fn judge(cat: &mut Catalog, rd: &dyn Reader, term: Option<u64>) {
    let whole = Whole::read(rd).filter(|w| w.rules == RULES && Some(w.term) == term);
    let clean = |t: &TableDef| whole.is_some_and(|w| rd.get(&table_key(t.id)) == Some(w.clean()));
    let mut open = Vec::new();
    for t in Arc::make_mut(&mut cat.tables).values_mut().filter(|t| stores(t)) {
        let is = clean(t);
        if !is {
            open.push(t.clone());
        }
        if has_key_on_expr(t) && t.trusted != is {
            Arc::make_mut(t).trusted = is;
        }
    }
    cat.judged = Some(Judged { epoch: whole.map(|w| w.epoch), open });
}

/// From the Peacekeeper to itself: it leads in `term`, and the entry before
/// its own first one was of `before`. `clean`: tables looked through, and in
/// which epoch.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub term: u64,
    pub before: Option<u64>,
    pub clean: Vec<(u32, u64)>,
}

pub fn run(s: &Step, cat: &Catalog, rd: &dyn Reader) -> Batch {
    let mut batch = Batch::default();
    let there = Whole::read(rd);
    let goes_on = there.is_some_and(|w| w.rules == RULES && (w.term == s.term || Some(w.term) == s.before));
    let now = Whole { rules: RULES, term: s.term, epoch: there.map_or(1, |w| if goes_on { w.epoch } else { w.epoch + 1 }) };
    if there != Some(now) {
        batch.put(mark_key(), now.encode());
    }
    for (id, _) in s.clean.iter().filter(|(id, epoch)| *epoch == now.epoch && cat.tables.values().any(|t| t.id == *id)) {
        batch.put(table_key(*id), now.clean());
    }
    // (Those of dropped tables go.)
    for k in marks(rd) {
        let id = k[mark_key().len()..].first_chunk::<4>().map(|b| u32::from_be_bytes(*b));
        if id.is_some_and(|id| !cat.tables.values().any(|t| t.id == id)) {
            batch.del(k);
        }
    }
    batch
}

/// The mark for a table whose every row comes from now on, or is written
/// anew by this statement; None if this cluster has none for these rules.
/// (Should another Peacekeeper have come between, its epoch is over.)
pub(crate) fn fresh(rd: &dyn Reader) -> Option<Vec<u8>> {
    Whole::read(rd).filter(|w| w.rules == RULES).map(|w| w.clean())
}

/// ... put into the batch that makes it.
pub(crate) fn begin(t: &TableDef, rd: &dyn Reader, batch: &mut Batch) {
    if stores(t) && !t.temporary {
        if let Some(m) = fresh(rd) {
            put(t.id, m, batch);
        }
    }
}

pub(crate) fn put(id: u32, mark: Vec<u8>, batch: &mut Batch) {
    batch.put(table_key(id), mark);
}

/// The rows of one table held against what its expressions give now.
pub struct Look<'a> {
    t: &'a TableDef,
    pub rows: u64,
    /// Rows with another value, or whose value is an error now.
    pub other: u64,
    /// Per column: how many, and the first error.
    columns: Vec<(u64, Option<String>)>,
    /// Per CHECK.
    checks: Vec<u64>,
}

/// One way a row may have been written: without STRICT, and how far from UTC.
type Way = (bool, i32);

impl<'a> Look<'a> {
    pub fn new(t: &'a TableDef) -> Look<'a> {
        Look { t, rows: 0, other: 0, columns: vec![(0, None); t.columns.len()], checks: vec![0; t.checks.len()] }
    }

    /// One more row, as it is stored.
    pub fn row(&mut self, bytes: &[u8]) {
        self.rows += 1;
        // (One that cannot be read is told of by CHECK TABLE.)
        let Ok(vals) = row_decode(bytes, self.t.columns.len()) else { return };
        // Which sql_mode and time_zone the writer had is not known: a value
        // that any of them gives is right.
        let first = self.held(&vals, (true, 0));
        if first.0.is_empty() && first.1.is_empty() {
            return;
        }
        let right = |way| {
            let (c, k) = self.held(&vals, way);
            c.is_empty() && k.is_empty()
        };
        let zones = if crate::zone::has_stamp(self.t) { 56 } else { 0 };
        if right((false, 0)) || (1..=zones).any(|q| [q, -q].iter().any(|q| right((true, q * 15)) || right((false, q * 15)))) {
            return;
        }
        self.other += 1;
        for (c, e) in first.0 {
            self.columns[c].0 += 1;
            if self.columns[c].1.is_none() {
                self.columns[c].1 = e;
            }
        }
        for k in first.1 {
            self.checks[k] += 1;
        }
    }

    /// The columns that hold something else (with the error, if it is one
    /// now) and the CHECKs that refuse the row.
    fn held(&self, stored: &[Value], (lax, minutes): Way) -> (Vec<(usize, Option<String>)>, Vec<usize>) {
        let _strict = crate::exec::StrictWrite::set(!lax);
        let writes = Writes { lax, row: 1, ..Writes::default() };
        let mut ctx = Ctx { writes, ..Ctx::default() };
        let mut vals = stored.to_vec();
        if minutes != 0 {
            for (v, _) in vals.iter_mut().zip(&self.t.columns).filter(|(_, c)| c.stamp) {
                if let Value::Text(t) = v {
                    *t = crate::zone::shifted(t, minutes);
                }
            }
        }
        let mut other = Vec::new();
        for (i, c) in self.t.columns.iter().enumerate() {
            let Some((e, _)) = &c.generated else { continue };
            match crate::query::generate(e, c, self.t, &vals, (1, writes), &mut ctx) {
                Ok(v) => {
                    if row_encode(std::slice::from_ref(&v)) != row_encode(std::slice::from_ref(&stored[i])) {
                        other.push((i, None));
                    }
                    vals[i] = v;
                }
                Err(e) => other.push((i, Some(e))),
            }
        }
        let refused = |c: &crate::checks::CheckDef, ctx: &mut Ctx| c.active() && crate::checks::check_some(self.t, &[c], &vals, ctx).is_err();
        let checks = (0..self.t.checks.len()).filter(|&k| refused(&self.t.checks[k], &mut ctx)).collect();
        (other, checks)
    }

    /// What the log and CHECK TABLE say; nothing if all is as it is now.
    pub fn told(&self) -> Vec<String> {
        let t = self.t;
        if self.other == 0 {
            return Vec::new();
        }
        let name = t.name.split('.').map(quoted).collect::<Vec<_>>().join(".");
        let mut of = Vec::new();
        for (c, (n, error)) in t.columns.iter().zip(&self.columns).filter(|(_, x)| x.0 > 0) {
            let what = match c.name.strip_prefix(HIDDEN_EXPR) {
                Some(e) => format!("a key on {}", e.trim_start_matches('\u{1}')),
                None => format!("generated column {}", quoted(&c.name)),
            };
            of.push(format!("{}: {}{}", what, n, error.as_ref().map(|e| format!(" (now an error: {})", e)).unwrap_or_default()));
        }
        let mut out = Vec::new();
        for (c, n) in t.checks.iter().zip(&self.checks).filter(|(_, n)| **n > 0) {
            of.push(format!("CHECK {} refuses: {}", quoted(&c.name), n));
            out.push(format!("CHECK {} refuses rows that are there, and ALTER TABLE ... FORCE and every UPDATE of them with it: SELECT * FROM {} WHERE NOT ({}) finds them", quoted(&c.name), name, crate::exprtext::text(&self.plain(&c.expr))));
        }
        let mends = if self.columns.iter().any(|c| c.0 > 0) { format!(": ALTER TABLE {} FORCE works them out again (under the sql_mode the rows were written with)", name) } else { String::new() };
        out.insert(0, format!("{} of {} rows hold values that this version of nadb works out otherwise than the one that wrote them ({}){}", self.other, self.rows, of.join("; "), mends));
        let changed = |p: &crate::catalog::Part| self.columns[p.col].0 > 0;
        let unique = t.indexes.iter().filter(|x| x.unique).map(|x| (x.name.as_str(), &x.parts)).chain([("PRIMARY", &t.pk)]);
        for (key, parts) in unique.filter(|(_, parts)| parts.iter().any(changed)) {
            let by: Vec<String> = parts.iter().map(|p| self.part(p)).collect();
            let places = (1..=by.len()).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
            let some = by.iter().map(|b| format!("{} IS NOT NULL", b)).collect::<Vec<_>>().join(" AND ");
            out.push(format!("the unique key {} may hold duplicates, and FORCE is refused (1062) while it does: SELECT {}, COUNT(*) FROM {} WHERE {} GROUP BY {} HAVING COUNT(*) > 1 finds them", quoted(key), by.join(", "), name, some, places));
        }
        out
    }

    /// A part of a key as a query can work it out anew.
    fn part(&self, p: &crate::catalog::Part) -> String {
        let c = &self.t.columns[p.col];
        let e = match &c.generated {
            Some((e, _)) => crate::exprtext::text(&self.plain(e)),
            None => quoted(&c.name),
        };
        match p.prefix {
            Some(n) => format!("LEFT({}, {})", e, n),
            None => e,
        }
    }

    /// `e` with the generated columns in it written out: what they hold is
    /// in doubt too.
    fn plain(&self, e: &Expr) -> Expr {
        crate::query::map_cols(e, &mut |_, n| {
            let (g, _) = self.t.columns[self.t.column(n)?].generated.as_ref()?;
            Some(self.plain(g))
        })
    }
}

fn quoted(n: &str) -> String {
    format!("`{}`", n.replace('`', "``"))
}

impl Catalog {
    /// Tests that do not ask about marks: every table is clean.
    #[cfg(test)]
    pub(crate) fn trust(&mut self) {
        Arc::make_mut(&mut self.tables).values_mut().for_each(|t| Arc::make_mut(t).trusted = true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Stmt;
    use crate::testkit::Db;

    const COLUMNS: &str = "id INT PRIMARY KEY, ts TIMESTAMP NULL, d DATE, d3 DATETIME(3), tm TIME, s VARCHAR(20), m DECIMAL(9,2), i INT, y YEAR, e VARCHAR(9), f DOUBLE, big DOUBLE, j JSON, b BIGINT UNSIGNED, fl FLOAT, en ENUM('a','2'), bi VARBINARY(9)";
    const ROWS: [&str; 7] = [
        "'2024-01-01 10:11:12','2024-01-01','2024-01-01 10:11:12.6','00:05:00','2x',9.5,7,2024,'',2.5,1234567890123456.25,'{\"a\": [1]}',18446744073709551615,0.1,'a','ab'",
        "'2024-05-13','2024-01-02','2024-01-01','10:00:00','2024-01-02',0,0,1999,'12',1,5,'[1]',0,1.5,'2','12'",
        "NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL",
        "'2024-02-29','2023-05-06','2024-01-01 10:00:00','-01:00:00','abc',-3.25,20240101,2000,'x',0,0,'5',5,-2.25,'a','x'",
        "NULL,'0000-00-00','2024-05-13','838:59:59','',0,-5,0,'',0,0,'\"q\"',7,0,'a',''",
        "'2001-03-02','2024-05-00',NULL,'00:00:05','2024-05-00',5,5,2024,'',0,0,'null',9,3,'2','0'",
        "'2024-03-01','2024-02-29','2001-03-02 10:00','00:00:00','x',1,1,2024,'',0,0,'{}',1,1,'a','1'",
    ];

    /// What is asked: each operator with each type and what it meets, each
    /// function with each type, and those that once had another value.
    fn expressions() -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        let dates = ["'2024-05-00'", "'2024-02-31'", "'x'", "''", "'0'", "0", "20240231", "99999999", "20240101", "20240101101112", "TRUE", "-5", "'2024-01-01'", "'2024-01-01 10:11:12.6'", "240101", "5.5", "1e30", "NULL", "tm", "d", "s", "i", "m", "CONCAT('x', '')", "TIME '10:00:00'"];
        let times = ["'x'", "''", "'10:00'", "'25:61:00'", "6000", "8400000", "20240101101112", "TRUE", "-5", "'2024-01-01 10:00:00'", "5.5", "NULL", "s", "d", "i", "m"];
        let numbers = ["''", "'x'", "'9.5'", "' 7x'", "9.5", "0.1", "s", "TRUE", "0x05", "d", "tm", "1e30", "NULL", "bi", "18446744073709551615"];
        let sides: [(&str, &[&str]); 13] = [("d", &dates), ("d3", &dates), ("ts", &dates), ("DATE(d3)", &dates), ("tm", &times), ("m", &numbers), ("i", &numbers), ("y", &numbers), ("f", &numbers), ("fl", &numbers), ("b", &numbers), ("s", &numbers), ("en", &numbers)];
        for (c, with) in sides {
            for (n, x) in with.iter().enumerate() {
                all.extend(["=", "<", ">=", "<=>"].map(|o| format!("{} {} {}", c, o, x)));
                all.extend([format!("{} > {}", x, c), format!("{} IN ({}, {})", c, x, with[(n + 3) % with.len()]), format!("NULLIF({}, {})", c, x), format!("LEAST({}, {})", c, x), format!("CASE {} WHEN {} THEN 1 ELSE 2 END", c, x)]);
                for step in [1, 4, 7] {
                    all.push(format!("{} BETWEEN {} AND {}", c, x, with[(n + step) % with.len()]));
                }
                all.push(format!("NOT ({} BETWEEN {} AND {})", c, with[(n + 2) % with.len()], x));
            }
        }
        let functions = "ABS CEIL FLOOR ROUND SIGN CRC32 BIN OCT HEX ASCII ORD LENGTH CHAR_LENGTH LOWER UPPER TRIM REVERSE QUOTE SPACE SOUNDEX MD5 YEAR MONTH DAY DAYOFWEEK WEEKDAY DAYOFYEAR WEEK WEEKOFYEAR YEARWEEK QUARTER HOUR MINUTE SECOND MICROSECOND DATE TIME TIMESTAMP TO_DAYS FROM_DAYS TO_SECONDS TIME_TO_SEC SEC_TO_TIME LAST_DAY MONTHNAME DAYNAME INET_ATON INET_NTOA BIT_COUNT ISNULL NOT - ~ JSON_TYPE JSON_VALID JSON_LENGTH JSON_DEPTH JSON_KEYS JSON_QUOTE JSON_UNQUOTE TO_BASE64";
        let forms = ["CAST(# AS SIGNED)", "CAST(# AS UNSIGNED)", "CAST(# AS CHAR)", "CAST(# AS DATE)", "CAST(# AS DATETIME)", "CAST(# AS TIME)", "CAST(# AS DECIMAL(10,2))", "CAST(# AS DOUBLE)", "# + 1", "# * 1.5", "# / 3", "# DIV 2", "# % 3", "# & 255", "# | 1", "# << 1", "CONCAT(#)", "CONCAT(#, 'a')", "IF(#, 1, 0)", "# IS TRUE", "# AND 1", "CASE WHEN # THEN 1 ELSE 0 END", "# LIKE '2%'", "# REGEXP '^2'", "IFNULL(#, 5) + 0", "COALESCE(#, 'z')", "LEFT('abcdef', #)", "REPEAT('a', #)", "ROUND(1.234, #)", "FORMAT(#, 1)", "LPAD(#, 5, '*')", "SUBSTR(#, 2)", "# + INTERVAL 1 DAY", "ROUND(SQRT(#), 9)", "ROUND(SIN(#), 9)", "MOD(#, 3)", "CHAR(#, 65)", "ELT(#, 'a', 'b')", "INTERVAL(#, 5, 1000)", "GREATEST(#, 1)", "DATE_FORMAT(#, '%Y-%m')", "DATEDIFF(#, '2024-01-01')", "JSON_ARRAY(#)", "FIELD(#, 2)"];
        for c in ["d", "d3", "tm", "s", "m", "i", "y", "f", "fl", "b", "j", "en", "bi", "e"] {
            all.extend(functions.split(' ').map(|f| format!("{}({})", f, c)));
            all.extend(forms.iter().map(|f| f.replace('#', c)));
        }
        // Two values of different kinds in one.
        let kinds = ["d", "d3", "tm", "s", "m", "i", "y", "f", "j", "en", "b"];
        for (n, a) in kinds.iter().enumerate() {
            for b in kinds.iter().skip(n + 1) {
                all.extend([format!("IF(id % 2, {}, {})", a, b), format!("IFNULL({}, {}) = 5", a, b), format!("CASE WHEN COALESCE({}, {}) THEN 1 ELSE 0 END", b, a), format!("GREATEST({}, {})", a, b)]);
                // (The type of the whole.)
                all.extend(["IF(id % 2, #, @) = 'x'", "IFNULL(#, @) > '2'", "COALESCE(@, #) LIKE '%0'", "IF(id % 2, #, @) + 0", "LENGTH(CASE WHEN id % 2 THEN # ELSE @ END)", "IFNULL(#, @) IN ('x', '5')"].map(|f| f.replace('#', a).replace('@', b)));
            }
            all.extend(["IFNULL(#, 0) = 'x'", "NULLIF(#, 5) + 0", "NULLIF(#, 0) = 2024", "NULLIF(#, 0) = '2024'", "IFNULL(NULLIF(#, 0), 'x')"].map(|f| f.replace('#', a)));
        }
        all.extend(
            ["d3 | 0", "SUBSTR('abcdef', s)", "INSERT('abcd', 1, s, 'x')", "SUBSTRING_INDEX('a.b.c', '.', s)", "WEEK(d, s)", "MAKEDATE(2024, s)", "MAKETIME(s, 1, 1)", "CONV(e, 10, 16)", "MAKETIME(1, 1, 60)", "MAKEDATE(-1, 1)", "FROM_DAYS(4000000)", "WEEK(d, NULL)", "DATE('2024-01-01' + INTERVAL f SECOND)", "CONCAT('2024-01-01' + INTERVAL f SECOND)", "CONCAT(big)", "JSON_ARRAY_INSERT(j, '$[0].a[5]', 9)", "j->'$.a[0]'", "JSON_CONTAINS(j, '1')", "JSON_SET(j, '$.b', d)", "STR_TO_DATE(s, '%Y-%m-%d')", "TIMEDIFF(tm, '01:00:00')", "ADDTIME(d3, tm)", "PERIOD_ADD(202401, i)", "REPLACE(s, 'x', m)", "s = e", "s < BINARY 'b'", "s COLLATE utf8mb4_bin = 'ABC'", "TRUNCATE(m, i)", "i ^ b", "m - big", "TIMESTAMPDIFF(DAY, d, d3)"]
                .map(String::from),
        );
        all.extend([
            "d BETWEEN s AND 20240101101112",
            "d3 BETWEEN s AND 20240231",
            "y BETWEEN CAST('7' AS JSON) AND tm",
            "NULLIF(DATE'2024-05-06', tm) = 0",
            "IF(id % 2, i, s) IN ('', DATE'2024-05-06')",
            "GREATEST(d, j) BETWEEN 9.5 AND 'abc'",
            "GREATEST(d, j) BETWEEN COALESCE(m, s, s) AND en",
            "GREATEST(d, CAST('7' AS JSON))",
            "LEAST(d, 0x05)",
            "d IN ('2024-05-00', '2024-01-01')",
            "d BETWEEN s AND 20240101",
        ].map(String::from));
        all
    }

    /// The answers for the seven rows without STRICT; with it, if they are
    /// others; and whether a CHECK (made NOT NULL) takes them. `E`: an
    /// error, `-`: refused by CREATE TABLE.
    fn answers(e: &str) -> String {
        let mut said = Vec::new();
        for (lax, what) in [(true, format!("g VARCHAR(255) AS ({}) STORED", e)), (false, format!("g VARCHAR(255) AS ({}) STORED", e)), (true, format!("CHECK ({})", e))] {
            let mut d = Db::new();
            d.s.lax = lax;
            let sql = format!("CREATE TABLE t ({}, {})", COLUMNS, what);
            if crate::parse_in(&sql, "app").is_err() || d.run(&sql).is_err() {
                said.push("-".to_string());
                continue;
            }
            let names = "ts,d,d3,tm,s,m,i,y,e,f,big,j,b,fl,en,bi";
            let rows = ROWS.iter().enumerate().map(|(n, r)| match d.run(&format!("INSERT INTO t (id,{}) VALUES ({},{})", names, n + 1, r)) {
                Err(_) => "E".to_string(),
                Ok(_) if what.starts_with('C') => "y".into(),
                Ok(_) => d.q(&format!("SELECT QUOTE(g) FROM t WHERE id = {}", n + 1)),
            });
            said.push(rows.collect::<Vec<_>>().join(if what.starts_with('C') { "" } else { "|" }));
        }
        if said[1] == said[0] {
            said[1] = "=".into();
        }
        said.join("\t").replace(['\n', '\r', '\0'], "?")
    }

    /// `rules.txt` holds what the expressions gave when RULES was last
    /// raised. Another answer without another RULES: tables written before
    /// would go on as clean.
    #[test]
    fn other_answers_need_another_number() {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/src/rules.txt");
        let held = std::fs::read_to_string(file).unwrap_or_default();
        let (head, held) = held.split_once('\n').unwrap_or_default();
        let number: u32 = head.strip_prefix("RULES ").and_then(|n| n.parse().ok()).unwrap_or(0);
        let all = expressions();
        let part = all.len().div_ceil(4);
        let mut now: Vec<String> = Vec::new();
        std::thread::scope(|s| {
            let parts: Vec<_> = all.chunks(part).map(|c| s.spawn(|| c.iter().map(|e| format!("{}\t{}", e, answers(e))).collect::<Vec<_>>())).collect();
            now.extend(parts.into_iter().flat_map(|p| p.join().unwrap()));
        });
        let was: std::collections::HashMap<&str, &str> = held.lines().filter_map(|l| l.split_once('\t')).collect();
        let other: Vec<String> = now.iter().filter_map(|l| l.split_once('\t')).filter_map(|(e, a)| was.get(e).filter(|w| **w != a).map(|w| format!("{}\n  was {}\n  is  {}", e, w, a))).collect();
        assert!(number != RULES || other.is_empty(), "{} expressions give something else than when RULES was {}:\n{}\nRaise RULES in rules.rs (then NADB_RULES=write cargo test -p nadb-sql other_answers writes rules.txt)", other.len(), RULES, other.iter().take(20).cloned().collect::<Vec<_>>().join("\n"));
        let text = format!("RULES {}\n{}\n", RULES, now.join("\n"));
        if std::env::var("NADB_RULES").as_deref() == Ok("write") {
            std::fs::write(file, text).unwrap();
            return;
        }
        assert!(text == format!("{}\n{}", head, held), "rules.txt is of RULES {} or of other expressions: NADB_RULES=write cargo test -p nadb-sql other_answers", number);
    }

    fn step(d: &Db, term: u64, before: Option<u64>, clean: Vec<(u32, u64)>) {
        d.apply(&run(&Step { term, before, clean }, &Catalog::load(d).unwrap(), d));
    }

    /// (The epoch, the tables not known to be clean.)
    fn judged(d: &Db, term: Option<u64>) -> (Option<u64>, Vec<String>) {
        let mut cat = Catalog::load(d).unwrap();
        judge(&mut cat, d, term);
        let j = cat.judged.unwrap();
        for t in cat.tables.values().filter(|t| has_key_on_expr(t)) {
            assert_eq!(t.trusted, !j.open.iter().any(|o| o.id == t.id), "{}", t.name);
        }
        (j.epoch, j.open.iter().map(|t| t.name.trim_start_matches("app.").to_string()).collect())
    }

    #[test]
    fn who_wrote_the_rows() {
        let d = Db::new();
        d.ok("CREATE TABLE a (id INT PRIMARY KEY, s VARCHAR(9), KEY k ((LOWER(s))))");
        d.ok("CREATE TABLE n (id INT PRIMARY KEY, s VARCHAR(9))");
        let a = d.cat().get("app.a").unwrap().id;
        let open = || vec!["a".to_string()];
        // No mark: an older version.
        assert_eq!(judged(&d, Some(3)), (None, open()));
        step(&d, 3, Some(2), vec![]);
        assert_eq!(judged(&d, Some(3)), (Some(1), open()));
        // Found clean in another epoch: not now.
        step(&d, 3, Some(2), vec![(a, 7)]);
        assert_eq!(judged(&d, Some(3)), (Some(1), open()));
        step(&d, 3, Some(2), vec![(a, 1)]);
        assert_eq!(judged(&d, Some(3)), (Some(1), vec![]));
        // What this node has not seen, or an entry of another Peacekeeper.
        assert_eq!(judged(&d, None), (None, open()));
        assert_eq!(judged(&d, Some(4)), (None, open()));
        // The next Peacekeeper right after that one: it stays clean.
        step(&d, 5, Some(3), vec![]);
        assert_eq!(judged(&d, Some(5)), (Some(1), vec![]));
        // One of an older version was between them, term 6: not clean.
        step(&d, 7, Some(6), vec![]);
        assert_eq!(judged(&d, Some(7)), (Some(2), open()));
        // Found clean by the one before: too late.
        step(&d, 7, Some(6), vec![(a, 1)]);
        assert_eq!(judged(&d, Some(7)), (Some(2), open()));
        step(&d, 7, Some(6), vec![(a, 2)]);
        assert_eq!(judged(&d, Some(7)), (Some(2), vec![]));
        // It does not know what came before it.
        step(&d, 8, None, vec![]);
        assert_eq!(judged(&d, Some(8)), (Some(3), open()));
        // Another version that knows marks, with rules of its own.
        step(&d, 8, None, vec![(a, 3)]);
        d.put(mark_key(), Whole { rules: RULES + 1, epoch: 3, term: 9 }.encode());
        assert_eq!(judged(&d, Some(9)), (None, open()));
        step(&d, 10, Some(9), vec![]);
        assert_eq!(judged(&d, Some(10)), (Some(4), open()));
        // The mark of a dropped table goes.
        step(&d, 10, Some(9), vec![(a, 4)]);
        assert_eq!(marks(&d).len(), 2);
        d.ok("DROP TABLE a");
        step(&d, 10, Some(9), vec![]);
        assert_eq!(marks(&d), [mark_key()]);
    }

    /// Row `id` of a table as another version would have left it: column `c`
    /// holds `v`, in the keys too.
    fn spoil(d: &Db, table: &str, id: i32, c: &str, v: Value) {
        let t = d.cat().get(&format!("app.{}", table)).unwrap().clone();
        for (k, bytes) in d.scan(&prefix(t.id, 0), &prefix(t.id, 1), usize::MAX) {
            let mut vals = row_decode(&bytes, t.columns.len()).unwrap();
            if vals[0].as_i128() != Some(id as i128) {
                continue;
            }
            let mut b = Batch::default();
            for ix in &t.indexes {
                b.del(crate::exec::index_entry(&t, ix, &vals, &k[6..]).0);
            }
            let at = t.columns.iter().position(|x| x.name == c || c.is_empty() && x.name.starts_with(HIDDEN_EXPR)).unwrap();
            vals[at] = v.clone();
            b.put(k.clone(), row_encode(&vals));
            for ix in &t.indexes {
                let (k, v, _) = crate::exec::index_entry(&t, ix, &vals, &k[6..]);
                b.put(k, v);
            }
            d.apply(&b);
        }
    }

    fn look(d: &Db, table: &str) -> Vec<String> {
        let t = d.cat().get(&format!("app.{}", table)).unwrap().clone();
        let mut l = Look::new(&t);
        d.visit(&prefix(t.id, 0), &prefix(t.id, 1), &mut |_, v| {
            l.row(v);
            true
        });
        l.told()
    }

    fn clean_now(d: &Db, table: &str, term: u64) -> bool {
        !judged(d, Some(term)).1.contains(&table.to_string())
    }

    /// Values another version left: they are told of, no condition is
    /// answered from them, and FORCE mends them, in one step and in many.
    #[test]
    fn values_of_another_version() {
        let mut d = Db::new();
        d.ok("CREATE TABLE a (id INT PRIMARY KEY, s VARCHAR(9), u INT AS (id * 2) STORED, KEY k ((LOWER(s))), UNIQUE KEY uu (u))");
        d.ok("INSERT INTO a (id, s) VALUES (1,'A'),(2,'b'),(3,'C'),(4,NULL)");
        assert!(look(&d, "a").is_empty());
        spoil(&d, "a", 1, "", Value::Text("zz".into()));
        spoil(&d, "a", 2, "u", Value::Int(3));
        assert_eq!(look(&d, "a"), [
            "2 of 4 rows hold values that this version of nadb works out otherwise than the one that wrote them (generated column `u`: 1; a key on LOWER(s): 1): ALTER TABLE `app`.`a` FORCE works them out again (under the sql_mode the rows were written with)",
            "the unique key `uu` may hold duplicates, and FORCE is refused (1062) while it does: SELECT (`id` * 2), COUNT(*) FROM `app`.`a` WHERE (`id` * 2) IS NOT NULL GROUP BY 1 HAVING COUNT(*) > 1 finds them",
        ]);
        let said = d.show_check("a");
        assert!(said.contains("warning|2 of 4 rows") && said.contains("warning|the unique key") && said.ends_with("status|OK"), "{}", said);
        // The query that finds duplicates can be asked.
        assert_eq!(d.q(look(&d, "a")[1].split_once("does: ").unwrap().1.trim_end_matches(" finds them")), "");
        // Answered from the key it is missed, and not while in doubt.
        let sql = "SELECT id FROM a WHERE LOWER(s) = 'a'";
        assert_eq!(d.q(sql), "");
        let ask = |d: &Db, term| {
            let mut cat = Catalog::load(d).unwrap();
            judge(&mut cat, d, term);
            let Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
            crate::query::select(&sel, &cat, d, &mut Ctx::new(crate::testkit::NOW, 1), &d.s).unwrap().rows.len()
        };
        assert_eq!(ask(&d, None), 1);
        step(&d, 2, Some(1), vec![]);
        assert_eq!(ask(&d, Some(2)), 1);
        // All rows anew: the ALTER itself marks it, at once or in chunks.
        for chunk in [0, 2] {
            spoil(&d, "a", 1, "", Value::Text("zz".into()));
            step(&d, 2 + 2 * chunk as u64, None, vec![]);
            let term = 2 + 2 * chunk as u64;
            if chunk > 0 {
                assert!(!clean_now(&d, "a", term), "another epoch");
            }
            crate::alter::TEST_CHUNK_ROWS.with(|c| c.set(chunk));
            d.ok("ALTER TABLE a FORCE");
            while let Some(s) = crate::alter::step(&d.cat(), &d) {
                d.apply(&s.outcome().0);
            }
            crate::alter::TEST_CHUNK_ROWS.with(|c| c.set(0));
            assert!(look(&d, "a").is_empty());
            assert!(clean_now(&d, "a", term), "chunk {}", chunk);
            assert_eq!(ask(&d, Some(term)), 1);
        }
        // Made or emptied under a mark: clean from the start.
        d.ok("CREATE TABLE b LIKE a");
        d.ok("TRUNCATE TABLE a");
        assert_eq!(judged(&d, Some(6)).1, Vec::<String>::new());
        // A CHECK that refuses a row that is there.
        d.ok("CREATE TABLE c (id INT PRIMARY KEY, n INT, g INT AS (n + 1) STORED, CONSTRAINT k CHECK (g * 2 > 5))");
        d.ok("INSERT INTO c (id, n) VALUES (1, 5)");
        spoil(&d, "c", 1, "n", Value::Int(1));
        let told = look(&d, "c");
        assert_eq!(told[1], "CHECK `k` refuses rows that are there, and ALTER TABLE ... FORCE and every UPDATE of them with it: SELECT * FROM `app`.`c` WHERE NOT ((((`n` + 1) * 2) > 5)) finds them");
        assert_eq!(d.q("SELECT id FROM `app`.`c` WHERE NOT ((((`n` + 1) * 2) > 5))"), "1");
        // How its writer worked is not known: neither the sql_mode ...
        d.ok("CREATE TABLE z (id INT PRIMARY KEY, s VARCHAR(20), g INT AS (s + 1) STORED, t TIMESTAMP NULL, h VARCHAR(30) AS (CONCAT(t, '')) STORED)");
        d.s.lax = true;
        d.ok("INSERT INTO z (id, s) VALUES (1, '2x')");
        d.s.lax = false;
        assert!(look(&d, "z").is_empty());
        // ... nor the time_zone.
        d.ok("INSERT INTO z (id, t) VALUES (2, '2024-01-01 10:00:00')");
        spoil(&d, "z", 2, "h", Value::Text("2024-01-01 15:45:00".into()));
        assert!(look(&d, "z").is_empty());
        spoil(&d, "z", 2, "h", Value::Text("2024-01-01 15:44:00".into()));
        assert_eq!(look(&d, "z").len(), 1);
    }

    /// A restored table was written elsewhere: not clean, whatever the marks
    /// of the backup or of this cluster say.
    #[test]
    fn a_restored_table() {
        use crate::load::{run as load, Load, Step as Piece};
        let from = Db::new();
        from.ok("CREATE TABLE a (id INT PRIMARY KEY, s VARCHAR(9), KEY k ((LOWER(s))))");
        let a = from.cat().get("app.a").unwrap().id;
        step(&from, 3, None, vec![(a, 1)]);
        step(&from, 3, None, vec![(a, 1)]);
        assert!(clean_now(&from, "a", 3));
        let to = Db::new();
        step(&to, 3, None, vec![]);
        let all = Arc::new(from.data().into_iter().collect::<Vec<_>>());
        for piece in [Piece::Begin, Piece::Rows(all), Piece::End] {
            let (b, _) = load(&Load { id: "x".into(), step: piece }, &to).unwrap();
            to.apply(&b);
        }
        assert!(marks(&to).is_empty());
        assert!(!clean_now(&to, "a", 3));
        step(&to, 3, Some(2), vec![]);
        assert!(!clean_now(&to, "a", 3));
    }

    /// Clean or not is no part of a definition: `nadb restore` compares it
    /// with that of a server of another version.
    #[test]
    fn a_definition_has_the_same_shape() {
        let d = Db::new();
        d.ok("CREATE TABLE a (id INT PRIMARY KEY, s VARCHAR(9), KEY k ((LOWER(s))))");
        let mut t = (**d.cat().get("app.a").unwrap()).clone();
        let mut shapes = Vec::new();
        for trusted in [true, false] {
            t.trusted = trusted;
            shapes.push(t.shape());
        }
        // (The second as versions before this field had it.)
        assert_eq!(shapes, ["db99f48290d7be73", "db99f48290d7be73"]);
    }
}
