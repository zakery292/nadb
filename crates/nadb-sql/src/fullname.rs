//! Names of three parts, `database.table.column`: which table of its query
//! each one means. Done once, when a statement has been read, so nothing
//! after it knows more than `table.column`; also what tells two tables of
//! one name in two databases apart.

use crate::ast::{CreateTable, Delete, Expr, Insert, Joined, SelItem, Select, Stmt, TableRef, Update};
use crate::query::upsert::OF_DB;

/// Between the name of a table and its database, where a statement has two of
/// that name (after it nothing: a derived table). No identifier can have it.
const BESIDE: char = '\u{3}';
/// After it: the default database.
pub(crate) const DEFAULT: &str = "\u{3}";

/// `database.table` before a column, until it is known which table it is.
pub(crate) fn full(db: &str, table: &str) -> String {
    format!("{}{}{}", db, OF_DB, table)
}

/// What a table is called that shares its name with one of another database.
pub(crate) fn beside(name: &str, db: &str) -> String {
    format!("{}{}{}", name, BESIDE, db)
}

/// The name a table was given, of the one it goes by.
pub fn shown(binding: &str) -> &str {
    binding.split(BESIDE).next().unwrap_or(binding)
}

/// Does `q` before a column name the table that goes by `binding`? (It may
/// name two; then the one that has the column is meant.)
pub(crate) fn called(binding: &str, q: &str) -> bool {
    binding.eq_ignore_ascii_case(q) || binding.contains(BESIDE) && shown(binding).eq_ignore_ascii_case(q)
}

/// A table of a FROM, as names call it.
#[derive(Clone, PartialEq)]
struct Known {
    name: String,
    /// None: the default database, when that is not known. A derived table
    /// or a WITH name has "".
    db: Option<String>,
    /// What the statement calls it from now on.
    binding: String,
}

impl Known {
    fn derived(&self) -> bool {
        self.db.as_deref() == Some("")
    }
}

struct Names<'d> {
    db: Option<&'d str>,
    /// First every table of the statement is noted here, then names are read.
    seen: Vec<(String, Option<String>)>,
    noting: bool,
    bad: Option<String>,
}

/// `stmt` with the names of three parts in it as names of two, and tables of
/// one name in several databases told apart. `db`: the default database, if
/// it is known. `three`: there are names of three parts in it.
pub(crate) fn resolve(stmt: &mut Stmt, db: Option<&str>, three: bool) -> Result<(), String> {
    let mut n = Names { db, seen: Vec::new(), noting: true, bad: None };
    if !n.stmt(stmt) {
        return if three { Err("a name of the form database.table.column is not supported yet in this statement".into()) } else { Ok(()) };
    }
    n.noting = false;
    n.stmt(stmt);
    n.bad.map_or(Ok(()), Err)
}

impl Names<'_> {
    /// false: names are not looked for in such a statement.
    fn stmt(&mut self, stmt: &mut Stmt) -> bool {
        match stmt {
            Stmt::Select(q) => self.select(q, &mut Vec::new()),
            Stmt::CreateView(v) => self.select(&mut v.select, &mut Vec::new()),
            Stmt::CreateTable(CreateTable { select: Some(q), .. }) => self.select(q, &mut Vec::new()),
            Stmt::Insert(i) => self.insert(i),
            Stmt::Update(u) => self.update(u),
            Stmt::Delete(d) => self.delete(d),
            _ => return false,
        }
        true
    }

    fn known(&mut self, tables: Vec<&mut TableRef>) -> Vec<Known> {
        let mut out: Vec<Known> = Vec::new();
        for t in &tables {
            let name = t.alias.as_deref().unwrap_or(&t.name).to_string();
            let derived = t.sub.is_some() || t.db.as_deref() == Some(crate::query::DERIVED_DB);
            let mut db = if derived { Some("") } else { t.db.as_deref().or(self.db) }.map(str::to_string);
            if db.as_deref().is_some_and(crate::infoschema::is_info_schema) {
                db = Some("information_schema".into());
            }
            out.push(Known { binding: name.clone(), name, db });
        }
        if self.noting {
            self.seen.extend(out.iter().filter(|k| !k.derived()).map(|k| (k.name.clone(), k.db.clone())));
            return out;
        }
        // (Two of the same database are refused later, 1066.)
        let two = |k: &Known| out.iter().any(|o| o.name.eq_ignore_ascii_case(&k.name) && o.db != k.db) || !k.derived() && self.seen.iter().any(|(n, d)| n.eq_ignore_ascii_case(&k.name) && *d != k.db);
        let two: Vec<bool> = out.iter().map(two).collect();
        for ((k, t), _) in out.iter_mut().zip(tables).zip(two).filter(|x| x.1) {
            k.binding = beside(&k.name, k.db.as_deref().unwrap_or(""));
            t.alias = Some(k.binding.clone());
        }
        out
    }

    /// The table that `db.table` means. A derived one is in every database.
    fn find<'k>(&self, d: &str, t: &str, scopes: &'k [Vec<Known>]) -> Option<&'k Known> {
        let info = crate::infoschema::is_info_schema(d);
        let is = |k: &&Known| match &k.db {
            Some(x) if info => x == "information_schema" && k.name.eq_ignore_ascii_case(t),
            x => k.name == t && x.as_deref().is_none_or(|x| x == d),
        };
        scopes.iter().rev().find_map(|s| s.iter().find(is).or(s.iter().find(|k| k.derived() && k.name == t)))
    }

    fn name(&mut self, q: &mut Option<String>, scopes: &[Vec<Known>]) {
        if let Some(t) = q.as_mut().filter(|_| !self.noting) {
            self.table(t, scopes);
        }
    }

    /// What `t` before a column (`table`, or `full`) becomes. What no table
    /// here answers to stays: an error, or upsert.rs knows whose it is.
    fn table(&mut self, t: &mut String, scopes: &[Vec<Known>]) {
        if let Some((d, table)) = t.split_once(OF_DB) {
            if let Some(k) = self.find(d, table, scopes) {
                *t = k.binding.clone();
            }
            return;
        }
        let mut of = scopes.iter().rev().map(|s| s.iter().filter(|k| k.name.eq_ignore_ascii_case(t)).collect::<Vec<_>>()).filter(|s| !s.is_empty());
        let Some(own) = of.next() else { return };
        if own.iter().all(|k| k.binding == own[0].binding) {
            if own[0].binding != own[0].name {
                *t = own[0].binding.clone();
            }
        } else if of.next().is_some() {
            // (Which one it is, the columns say: that is looked up in one FROM.)
            self.bad.get_or_insert(format!("{0}.column, with two tables called {0} here and one in the query around it, is not supported yet: write database.{0}.column", t));
        }
    }

    fn expr(&mut self, e: &mut Expr, scopes: &mut Vec<Vec<Known>>) {
        match e {
            Expr::Col(q, _) => self.name(q, scopes),
            Expr::Lit(_) | Expr::Keyword(..) | Expr::Star => {}
            Expr::Unary(_, a) | Expr::Is { e: a, .. } | Expr::Cast { e: a, .. } | Expr::Json { e: a, .. } => self.expr(a, scopes),
            Expr::Binary(_, a, b) | Expr::Like { e: a, pat: b, .. } => {
                self.expr(a, scopes);
                self.expr(b, scopes);
            }
            Expr::Func(_, a) => self.exprs(a, scopes),
            Expr::In { e, list, .. } => {
                self.expr(e, scopes);
                self.exprs(list, scopes);
            }
            Expr::Between { e, lo, hi, .. } => [e, lo, hi].into_iter().for_each(|x| self.expr(x, scopes)),
            Expr::Case { operand, arms, otherwise } => {
                operand.iter_mut().chain(otherwise).for_each(|x| self.expr(x, scopes));
                arms.iter_mut().flat_map(|(w, v)| [w, v]).for_each(|x| self.expr(x, scopes));
            }
            Expr::Subquery(q) | Expr::Exists(q) => self.select(q, scopes),
        }
    }

    fn exprs<'e>(&mut self, l: impl IntoIterator<Item = &'e mut Expr>, scopes: &mut Vec<Vec<Known>>) {
        l.into_iter().for_each(|e| self.expr(e, scopes));
    }

    /// The tables of a FROM, their own queries read; and their ON conditions.
    fn from(&mut self, mut first: Option<&mut TableRef>, joins: &mut [crate::ast::Join], scopes: &mut Vec<Vec<Known>>) {
        let own = self.known(first.iter_mut().map(|t| &mut **t).chain(joins.iter_mut().map(|j| &mut j.table)).collect());
        scopes.push(own);
        for t in first.into_iter().chain(joins.iter_mut().map(|j| &mut j.table)) {
            let Some(q) = &mut t.sub else { continue };
            // (Only a LATERAL one sees the tables beside it.)
            let own = if t.lateral { None } else { scopes.pop() };
            self.select(q, scopes);
            scopes.extend(own);
        }
        self.exprs(joins.iter_mut().flat_map(|j| j.ons_mut()), scopes);
    }

    fn select(&mut self, q: &mut Select, scopes: &mut Vec<Vec<Known>>) {
        self.from(q.from.as_mut(), &mut q.joins, scopes);
        for i in &mut q.items {
            match i {
                SelItem::Expr(e, _) => self.expr(e, scopes),
                // (The parser's, of `*` over a RIGHT JOIN.)
                SelItem::Wild(Some(t)) if t.contains(BESIDE) => {
                    if !self.noting {
                        *t = self.leaf(t, &scopes[scopes.len() - 1]);
                    }
                }
                SelItem::Wild(Some(t)) if !self.noting => {
                    // (Of its own FROM; and a derived table is in no database here.)
                    let own: Vec<Known> = scopes[scopes.len() - 1].iter().filter(|k| !(t.contains(OF_DB) && k.derived())).cloned().collect();
                    self.table(t, &[own]);
                }
                SelItem::Wild(_) => {}
                SelItem::Joined(j) if !self.noting => self.joined(j, &scopes[scopes.len() - 1]),
                SelItem::Joined(_) => {}
            }
        }
        self.exprs(q.filter.iter_mut().chain(&mut q.group_by).chain(&mut q.having).chain(q.order_by.iter_mut().map(|(e, _)| e)), scopes);
        let own = &scopes[scopes.len() - 1..];
        for t in if self.noting { Vec::new() } else { std::mem::take(&mut q.lock_of) } {
            let mut one = t.clone();
            self.table(&mut one, own);
            // (Two of that name: both.)
            let two: Vec<String> = own[0].iter().filter(|k| one == t && called(&k.binding, &t)).map(|k| k.binding.clone()).collect();
            q.lock_of.extend(if two.is_empty() { vec![one] } else { two });
        }
        scopes.pop();
        q.union.iter_mut().for_each(|(_, m)| self.select(m, scopes));
    }

    /// The parser said of each table which database it has (`beside`), if any.
    fn joined(&self, j: &mut Joined, own: &[Known]) {
        match j {
            Joined::Pair { left, right, .. } => {
                self.joined(left, own);
                self.joined(right, own);
            }
            Joined::Table(t) => *t = self.leaf(t, own),
        }
    }

    fn leaf(&self, t: &str, own: &[Known]) -> String {
        let (name, db) = t.split_once(BESIDE).filter(|x| x.1 != DEFAULT).map_or((shown(t), self.db), |(n, d)| (n, Some(d)));
        let db = db.map(|d| if crate::infoschema::is_info_schema(d) { "information_schema" } else { d });
        let k = own.iter().find(|k| k.name == name && k.db.as_deref() == db);
        k.map_or(name, |k| &k.binding).to_string()
    }

    fn insert(&mut self, i: &mut Insert) {
        // (Its values may name its own columns.)
        let (db, name) = i.table.split_once('.').map_or((self.db, &*i.table), |(d, t)| (Some(d), t));
        let own = Known { name: name.into(), db: db.map(str::to_string), binding: name.into() };
        self.exprs(i.rows.iter_mut().flatten(), &mut vec![vec![own]]);
        if let Some(q) = &mut i.select {
            self.select(q, &mut Vec::new());
        }
        // (upsert.rs knows whose names there are, but those of a subquery's
        // own tables.)
        self.exprs(i.on_duplicate.iter_mut().map(|(_, e)| e), &mut Vec::new());
    }

    fn update(&mut self, u: &mut Update) {
        let mut scopes = Vec::new();
        self.from(Some(&mut u.table), &mut u.joins, &mut scopes);
        for (q, _, e) in &mut u.sets {
            self.name(q, &scopes);
            self.expr(e, &mut scopes);
        }
        self.exprs(u.filter.iter_mut().chain(u.order_by.iter_mut().map(|(e, _)| e)), &mut scopes);
    }

    fn delete(&mut self, d: &mut Delete) {
        let mut scopes = Vec::new();
        self.from(Some(&mut d.table), &mut d.joins, &mut scopes);
        self.exprs(d.filter.iter_mut().chain(d.order_by.iter_mut().map(|(e, _)| e)), &mut scopes);
    }
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;

    fn db() -> Db {
        let db = Db::new();
        for sql in [
            "CREATE TABLE s (id INT PRIMARY KEY, v INT)",
            "CREATE TABLE u (id INT PRIMARY KEY, y INT)",
            "CREATE TABLE two.s (id INT PRIMARY KEY, v INT, w INT)",
            "INSERT INTO s VALUES (1,11),(2,22)",
            "INSERT INTO u VALUES (1,7),(2,8)",
            "INSERT INTO two.s VALUES (1,100,5),(3,300,6)",
        ] {
            db.ok(sql);
        }
        db
    }

    /// All of it as MySQL 8.0.45 answers.
    #[test]
    fn names_of_three_parts() {
        let db = db();
        for (sql, want) in [
            ("SELECT app.s.v FROM s", "11 22"),
            ("SELECT app.x.v FROM s x ORDER BY app.x.v DESC", "22 11"),
            ("SELECT app.s.v FROM s UNION SELECT app.u.y FROM u ORDER BY v", "7 8 11 22"),
            ("SELECT zz.d.v FROM (SELECT v FROM s) d", "11 22"),
            ("SELECT id FROM s WHERE EXISTS (SELECT 1 FROM two.s WHERE two.s.id = app.s.id)", "1"),
            ("SELECT (SELECT MAX(s.v) FROM two.s WHERE app.s.id = s.id) q FROM s", "100 NULL"),
            ("SELECT app.s.v, two.s.v FROM s JOIN two.s ON app.s.id = two.s.id", "11|100"),
            // Two tables called s.
            ("SELECT s.w FROM s JOIN two.s ON app.s.id = two.s.id", "5"),
            ("SELECT s.* FROM s JOIN two.s ON app.s.id = two.s.id", "1|11|1|100|5"),
            ("SELECT two.s.* FROM s JOIN two.s USING (id)", "1|100|5"),
            ("SELECT * FROM s JOIN two.s USING (id)", "1|11|100|5"),
            ("SELECT * FROM two.s RIGHT JOIN s USING (id)", "1|11|100|5 2|22|NULL|NULL"),
            ("SELECT * FROM two.s RIGHT JOIN s ON two.s.id = app.s.id", "1|100|5|1|11 NULL|NULL|NULL|2|22"),
            ("SELECT * FROM s NATURAL LEFT JOIN two.s", "1|11|NULL 2|22|NULL"),
            // (Over USING the last one is meant.)
            ("SELECT s.v FROM s JOIN two.s USING (id)", "100"),
            ("SELECT s.v FROM two.s JOIN s USING (id)", "11"),
            ("SELECT x.w FROM two.s x JOIN (SELECT id FROM s) x WHERE two.x.id = 3", "6 6"),
        ] {
            assert_eq!(db.q(sql).replace(", ", " "), want, "{}", sql);
        }
    }

    #[test]
    fn names_that_are_refused() {
        let db = db();
        for (sql, want) in [
            ("SELECT zz.s.v FROM s", "Unknown column 'zz.s.v' in 'field list'"),
            ("SELECT v FROM s WHERE zz.s.v = 1", "Unknown column 'zz.s.v' in 'where clause'"),
            ("SELECT app.S.v FROM s", "Unknown column 'app.S.v' in 'field list'"),
            ("SELECT app.s.v FROM two.s", "Unknown column 'app.s.v' in 'field list'"),
            ("SELECT zz.s.* FROM s", "Unknown table 'zz.s'"),
            ("SELECT s.id FROM s JOIN two.s", "Column 's.id' in field list is ambiguous"),
            ("SELECT 1 FROM s JOIN two.s WHERE s.id = 1", "Column 's.id' in where clause is ambiguous"),
            ("SELECT 1 FROM s JOIN two.s ORDER BY s.id", "Column 's.id' in order clause is ambiguous"),
            ("SELECT 1 FROM s, app.s", "Not unique table/alias: 's'"),
            ("SELECT id a, v a FROM s ORDER BY a", "Column 'a' in order clause is ambiguous"),
            ("SELECT id a, v a FROM s HAVING a > 1", "Column 'a' in having clause is ambiguous"),
            // (MySQL: an aggregate of the outer query.)
            ("SELECT EXISTS(SELECT SUM(s.id) FROM u) q FROM s", crate::query::OUTER_AGGREGATE),
        ] {
            assert_eq!(db.q(sql).strip_prefix("ERR "), Some(want), "{}", sql);
        }
    }

    #[test]
    fn names_in_writes() {
        let db = db();
        for (sql, want) in [
            ("UPDATE s SET zz.s.v = 1", "Unknown column 'zz.s.v' in 'field list'"),
            ("UPDATE two.s SET app.s.v = 5", "Unknown column 'app.s.v' in 'field list'"),
            ("UPDATE s JOIN two.s ON app.s.id = two.s.id SET s.v = 1", "Column 's.v' in field list is ambiguous"),
            ("DELETE FROM s WHERE id > 50 AND zz.s.id = 2", "Unknown column 'zz.s.id' in 'where clause'"),
        ] {
            assert_eq!(db.err(sql), want, "{}", sql);
        }
        for sql in ["INSERT INTO s (zz.s.id) VALUES (6)", "INSERT INTO s SET zz.s.id = 8", "INSERT INTO two.s (app.s.id) VALUES (6)"] {
            assert!(crate::parse_in(sql, "app").unwrap_err().msg.starts_with("Unknown column '"), "{}", sql);
        }
        db.ok("UPDATE s SET app.s.v = app.s.v + 1 WHERE app.s.id = 1 ORDER BY app.s.id LIMIT 1");
        db.ok("UPDATE s JOIN two.s ON app.s.id = two.s.id SET two.s.v = app.s.v, s.w = 55");
        db.ok("INSERT INTO two.s (two.s.id, s.v) VALUES (9, 9)");
        db.ok("INSERT INTO s VALUES (2, 2) ON DUPLICATE KEY UPDATE app.s.v = (SELECT app.u.y FROM u WHERE app.u.id = app.s.id)");
        assert_eq!(db.q("SELECT * FROM s"), "1|12, 2|8");
        assert_eq!(db.q("SELECT * FROM two.s"), "1|12|55, 3|300|6, 9|9|NULL");
        db.ok("DELETE s FROM s JOIN two.s WHERE two.s.id = 3 AND app.s.id = 2");
        db.ok("DELETE two.s FROM s JOIN two.s ON app.s.id = two.s.id");
        assert_eq!(db.q("SELECT id FROM s"), "1");
        assert_eq!(db.q("SELECT id FROM two.s"), "3, 9");
        // In what belongs to a table, what stands before a column is not read.
        db.ok("CREATE TABLE g (a INT, b INT AS (app.g.a + 1), CHECK (zz.other.a > 0))");
        db.ok("INSERT INTO g (a) VALUES (1)");
        assert_eq!(db.q("SELECT a, b FROM g"), "1|2");
    }

    /// GREATEST and LEAST take the collation of the columns among them.
    #[test]
    fn the_greatest_text() {
        let db = Db::new();
        db.ok("CREATE TABLE g (id INT PRIMARY KEY, a VARCHAR(10), b VARCHAR(10) COLLATE utf8mb4_bin, d VARBINARY(10))");
        db.ok("INSERT INTO g VALUES (1,'a','a','a'),(2,'B','B','B')");
        for (sql, want) in [
            ("SELECT GREATEST(a,'A'), LEAST(a,'A'), GREATEST(a,'b') FROM g", "A|a|b B|A|b"),
            ("SELECT GREATEST(b,'A'), LEAST(b,'A'), GREATEST(b,'b') FROM g", "a|A|b B|A|b"),
            ("SELECT GREATEST(a,'a  '), GREATEST('a  ',a) FROM g WHERE id = 1", "a  |a  "),
            ("SELECT GREATEST('a' COLLATE utf8mb4_bin,'B'), GREATEST('a','B'), LEAST('a',5)", "a|B|5"),
            ("SELECT id FROM g WHERE GREATEST(b,'A') = 'a'", "1"),
        ] {
            assert_eq!(db.q(sql).replace(", ", " "), want, "{}", sql);
        }
    }
}
