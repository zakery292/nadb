//! Which ALTERs MySQL runs by writing the table again (ALGORITHM=COPY): it
//! answers those with the number of rows. (How nadb runs them is its own
//! affair.) Worked out from the table before and after.

use crate::ast::{AlterAction, AlterTable, CreateTable, Default as Dflt, OptVal};
use crate::catalog::TableDef;
use crate::describe::{declared_columns, Shown};
use crate::value::Kind;

/// The answer's text for an ALTER of so many rows.
pub(crate) fn records(n: u64) -> String {
    format!("Records: {}  Duplicates: 0  Warnings: 0", n)
}

/// Without a primary key, and without a unique one that could be it.
fn keyless(t: &TableDef) -> bool {
    t.hidden_key() && !t.indexes.iter().any(|x| x.unique && x.parts.iter().all(|p| p.prefix.is_none() && !t.columns[p.col].nullable))
}

/// A column can't become a virtual one, or stop to be one.
pub(crate) fn stays_virtual(old: &TableDef, new: &TableDef, from: &[Option<usize>]) -> Result<(), String> {
    let of = |t: &TableDef, i: usize| matches!(t.columns[i].generated, Some((_, false)));
    match (0..new.shown().len()).any(|i| from[i].is_some_and(|o| of(old, o) != of(new, i))) {
        true => Err("'Changing the STORED status' is not supported for generated columns.".into()),
        false => Ok(()),
    }
}

/// `from`: the old column each new one is.
pub(crate) fn copies(a: &AlterTable, (was, old): (&CreateTable, &TableDef), (is, new): (&CreateTable, &TableDef), from: &[Option<usize>], fk_checks: bool) -> bool {
    let asked = |x: &AlterAction| match x {
        AlterAction::ByCopy => true,
        AlterAction::TableOption(k, OptVal::Word(v) | OptVal::Str(v)) => k == "ENGINE" && !v.eq_ignore_ascii_case("InnoDB"),
        AlterAction::Convert { .. } => old.shown().iter().any(|c| matches!(c.kind, Kind::Text { .. })),
        _ => false,
    };
    if a.actions.iter().any(asked) || !keyless(old) && keyless(new) {
        return true;
    }
    if fk_checks && new.foreign_keys.iter().any(|f| !old.foreign_keys.contains(f)) && new.foreign_keys.len() > old.foreign_keys.len() {
        return true;
    }
    if new.checks.iter().any(|c| c.active() && !old.checks.iter().any(|o| o.active() && o.name.eq_ignore_ascii_case(&c.name))) {
        return true;
    }
    let (before, after) = (declared_columns(was, old), declared_columns(is, new));
    let columns = new.shown().len();
    let virtually = |t: &TableDef, i: usize| matches!(t.columns[i].generated, Some((_, false)));
    for i in 0..columns {
        let c = &new.columns[i];
        let Some(o) = from[i] else {
            // A new column: what each row holds in it is worked out.
            if matches!(c.generated, Some((_, true))) || matches!(c.default, Some(Dflt::Expr(_))) {
                return true;
            }
            // (A virtual one goes last.)
            if virtually(new, i) && from[i..columns].iter().any(Option::is_some) {
                return true;
            }
            continue;
        };
        let c0 = &old.columns[o];
        if c.auto_increment != c0.auto_increment || c.generated != c0.generated {
            return true;
        }
        let keyed = new.pk.iter().chain(new.indexes.iter().flat_map(|x| &x.parts)).any(|p| p.col == i);
        if rewritten((c0, &before[o]), (c, &after[i]), keyed) {
            return true;
        }
    }
    // InnoDB's own limits with virtual columns: other places for them, while
    // an index comes or goes; a new stored column for one that goes.
    let kept: Vec<(usize, usize)> = (0..columns).filter_map(|i| from[i].map(|o| (i, o))).collect();
    let names = |t: &TableDef| -> Vec<(String, Vec<usize>)> { t.indexes.iter().map(|x| (x.name.to_ascii_lowercase(), x.parts.iter().map(|p| p.col).collect())).collect() };
    let same_keys = {
        let (x, y) = (names(old), names(new));
        x.len() == y.len() && y.iter().all(|(n, _)| x.iter().any(|(m, _)| m == n))
    };
    let before_it = |i: usize, o: usize| kept.iter().any(|&(j, p)| (j < i) != (p < o));
    let gone = (0..old.shown().len()).any(|o| virtually(old, o) && !kept.iter().any(|k| k.1 == o));
    let fresh = (0..columns).any(|i| from[i].is_none() && !virtually(new, i));
    // One comes or goes while another column changes, or an index its name.
    if gone || (0..columns).any(|i| from[i].is_none() && virtually(new, i)) {
        let touched = |&(i, o): &(usize, usize)| {
            let (c, c0) = (&new.columns[i], &old.columns[o]);
            c.name != c0.name || c.nullable != c0.nullable || after[i].full != before[o].full
        };
        let lost_before = || (0..old.shown().len()).any(|o| virtually(old, o) && !kept.iter().any(|k| k.1 == o) && (0..o).any(|p| !virtually(old, p) && !kept.iter().any(|k| k.1 == p)));
        if kept.iter().any(touched) || a.actions.iter().any(|x| matches!(x, AlterAction::RenameIndex { .. })) || !same_keys && lost_before() {
            return true;
        }
    }
    kept.iter().any(|&(i, o)| virtually(new, i) && (before_it(i, o) && moved_itself(&kept, i, o) || i != o && !same_keys)) || gone && fresh
}

/// Did the column itself move (not others around it)?
fn moved_itself(kept: &[(usize, usize)], i: usize, o: usize) -> bool {
    // (The others are in their old order without it.)
    let rest: Vec<usize> = kept.iter().filter(|k| **k != (i, o)).map(|k| k.1).collect();
    rest.is_sorted()
}

/// Must every row's value be written another way?
fn rewritten((a, x): (&crate::catalog::ColDef, &Shown), (b, y): (&crate::catalog::ColDef, &Shown), keyed: bool) -> bool {
    let set = |s: &Shown| s.charset.clone().unwrap_or_default();
    if x.collation != y.collation {
        let wider = set(x) == "utf8mb3" && set(y) == "utf8mb4";
        if keyed || set(x) != set(y) && !wider {
            return true;
        }
    }
    // How many bytes a length takes.
    let head = |n: u64| if n > 255 { 2 } else { 1 };
    match (&a.kind, &b.kind) {
        (Kind::Text { members: Some(m), .. }, Kind::Text { members: Some(n), .. }) => {
            let bytes = |k: usize| if m.set { k.div_ceil(8).next_power_of_two() } else { head(k as u64) };
            m.set != n.set || !n.names.starts_with(&m.names) || bytes(m.names.len()) != bytes(n.names.len())
        }
        (Kind::Text { .. } | Kind::Bytes { .. }, _) if x.short == y.short && matches!(x.short.as_str(), "varchar" | "varbinary") => {
            let (Some((n, from)), Some((m, to))) = (x.chars, y.chars) else { return true };
            m < n || head(from) != head(to)
        }
        (Kind::Float { single: p, unsigned: u, .. }, Kind::Float { single: q, unsigned: v, .. }) => (p, u) != (q, v),
        // (TINYINT(1) keeps its width, and is a TINYINT.)
        _ => x.full.replace("tinyint(1)", "tinyint") != y.full.replace("tinyint(1)", "tinyint"),
    }
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;

    /// The rows MySQL 8.0.45 says each of these touched, on a table of three.
    #[test]
    fn rows_of_an_alter() {
        for (sql, copied) in [
            ("ALTER TABLE a ADD COLUMN x INT DEFAULT 5", false),
            ("ALTER TABLE a ADD COLUMN x INT DEFAULT (1+1)", true),
            ("ALTER TABLE a ADD COLUMN x INT AS (n + 1) STORED", true),
            ("ALTER TABLE a ADD COLUMN x INT AS (n + 1) VIRTUAL", false),
            ("ALTER TABLE a ADD COLUMN x INT AS (n + 1) VIRTUAL FIRST", true),
            ("ALTER TABLE a MODIFY n BIGINT", true),
            ("ALTER TABLE a MODIFY n INT(5)", false),
            ("ALTER TABLE a MODIFY n INT NOT NULL", false),
            ("ALTER TABLE a MODIFY v VARCHAR(63)", false),
            ("ALTER TABLE a MODIFY v VARCHAR(64)", true),
            ("ALTER TABLE a MODIFY v VARCHAR(5)", true),
            ("ALTER TABLE a MODIFY e ENUM('a','b','c')", false),
            ("ALTER TABLE a MODIFY e ENUM('b','a')", true),
            ("ALTER TABLE a MODIFY v VARCHAR(10) COLLATE utf8mb4_bin", false),
            ("ALTER TABLE a MODIFY v VARCHAR(10) CHARACTER SET latin1", true),
            ("ALTER TABLE a MODIFY id INT AUTO_INCREMENT", true),
            ("ALTER TABLE a DROP PRIMARY KEY", true),
            ("ALTER TABLE a DROP COLUMN n", false),
            ("ALTER TABLE a ADD INDEX (n)", false),
            ("ALTER TABLE a ADD INDEX (n), ALGORITHM=COPY", true),
            ("CREATE INDEX nn ON a (n)", false),
            ("CREATE INDEX nn ON a (n) ALGORITHM=COPY", true),
            ("ALTER TABLE a ALTER n SET DEFAULT 4", false),
            ("ALTER TABLE a ALTER n SET DEFAULT 4, ALGORITHM=COPY", true),
            ("ALTER TABLE a ADD CHECK (n > 0)", true),
            ("ALTER TABLE a ADD CHECK (n > 0) NOT ENFORCED", false),
            ("ALTER TABLE a CONVERT TO CHARACTER SET utf8mb4", true),
            ("ALTER TABLE a FORCE", false),
            ("ALTER TABLE a ENGINE=MyISAM", true),
            ("ALTER TABLE a DROP COLUMN g, MODIFY n INT NOT NULL", true),
            ("ALTER TABLE a DROP COLUMN g, DROP COLUMN n", false),
            ("ALTER TABLE a DROP PRIMARY KEY, ADD UNIQUE KEY (id)", false),
        ] {
            let d = Db::new();
            d.ok("CREATE TABLE a (id INT PRIMARY KEY, n INT, v VARCHAR(10), e ENUM('a','b'), g INT AS (id + 1) VIRTUAL)");
            d.ok("INSERT INTO a (id, n, v, e) VALUES (1, 1, 'a', 'a'), (2, 2, 'b', 'b'), (3, 3, 'c', 'a')");
            let o = d.ok(sql);
            assert_eq!((o.affected, o.note), (copied as u64 * 3, Some(super::records(copied as u64 * 3))), "{}", sql);
        }
        let d = Db::new();
        d.ok("CREATE TABLE k (id INT PRIMARY KEY)");
        d.ok("ALTER TABLE k DROP PRIMARY KEY");
        assert!(d.err("INSERT INTO k VALUES (NULL)").contains("cannot be null"));
        d.ok("CREATE TABLE a (id INT PRIMARY KEY, n INT, g INT AS (id + 1) VIRTUAL, s INT AS (id + 1) STORED)");
        for sql in ["ALTER TABLE a MODIFY g INT", "ALTER TABLE a MODIFY n INT AS (id) VIRTUAL", "ALTER TABLE a MODIFY s INT AS (id + 1) VIRTUAL"] {
            assert!(d.err(sql).contains("Changing the STORED status"), "{}", sql);
        }
    }
}
