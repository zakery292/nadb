//! Loading a backup into an empty cluster (`nadb backup restore`, doc 11):
//! raw keys and values, through the log like any write.
//!
//! A mark in the catalog says which backup is being loaded. While it stands
//! every statement is refused, so a restore that broke off is seen; only
//! pieces of that same backup are taken, and writing one twice changes
//! nothing. `End` removes it, and with that the tables are there.

use std::sync::Arc;

use crate::catalog::{prefix, Reader};
use crate::exec::{Batch, Outcome};

/// 'R' in the catalog: the id of the backup being loaded.
pub fn mark_key() -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'R');
    k
}

/// Above every key there is (table ids are given out from 1 up).
pub const LAST_KEY: [u8; 8] = [0xff; 8];

#[derive(Clone, Debug, PartialEq)]
pub struct Load {
    /// Which backup.
    pub id: String,
    pub step: Step,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Begin,
    BeginFulltext,
    BeginDatabases { fulltext: bool },
    Rows(Arc<Vec<(Vec<u8>, Vec<u8>)>>),
    End,
}

impl Load {
    /// It must see everything before it, and nothing may run beside it.
    pub fn alone(&self) -> bool {
        !matches!(self.step, Step::Rows(_))
    }
}

pub fn unfinished(id: &str) -> String {
    format!("this cluster holds an unfinished restore of backup {}: run `nadb backup restore` with the same file again. The database holds only what has been restored so far. To start over, copy the old directories first if they contain anything else. Then start with empty data directories.", id)
}

pub fn run(l: &Load, rd: &dyn Reader) -> Result<(Batch, Outcome), String> {
    let mut batch = Batch::default();
    let mark = rd.get(&mark_key()).map(|v| String::from_utf8_lossy(&v).into_owned());
    match (&l.step, mark) {
        (Step::Begin | Step::BeginFulltext | Step::BeginDatabases { .. }, None) => {
            // (The marks of a Peacekeeper are in every cluster.)
            let marks = crate::rules::marks(rd).len();
            if rd.scan(&[], &LAST_KEY, marks + 1).len() > marks {
                return Err("this cluster is not empty (a table, or the traces of one that was dropped): a backup is restored only into a cluster with new data directories; nothing was changed".into());
            }
            batch.put(mark_key(), l.id.clone().into_bytes());
        }
        (_, Some(m)) if m != l.id => return Err(unfinished(&m)),
        (_, None) => return Err(format!("no restore of backup {} is under way here", l.id)),
        (Step::Begin | Step::BeginFulltext | Step::BeginDatabases { .. }, Some(_)) => {} // the same one, started again
        (Step::Rows(rows), Some(_)) => {
            for (k, v) in rows.iter() {
                if *k == mark_key() {
                    return Err("a backup cannot hold the mark of an unfinished restore".into());
                }
                batch.put(k.clone(), v.clone());
            }
        }
        (Step::End, Some(_)) => {
            batch.del(mark_key());
            // Its rows were written elsewhere, by whatever version: no table
            // of it is known to be clean.
            crate::rules::marks(rd).into_iter().for_each(|k| batch.del(k));
        }
    }
    Ok((batch, Outcome::default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;
    use crate::testkit::Db;

    fn go(db: &Db, id: &str, step: Step) -> Result<(), String> {
        run(&Load { id: id.into(), step }, db).map(|(b, _)| db.apply(&b))
    }

    #[test]
    fn only_into_empty_and_only_one_backup() {
        let from = Db::new();
        from.ok("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a VARCHAR(9), UNIQUE KEY (a))");
        from.ok("INSERT INTO t (a) VALUES ('x'), ('y')");
        assert!(go(&from, "one", Step::Begin).unwrap_err().contains("not empty"));
        let all = Arc::new(from.scan(&[], &LAST_KEY, usize::MAX));

        let to = Db::new();
        assert!(go(&to, "one", Step::Rows(all.clone())).unwrap_err().contains("no restore"));
        go(&to, "one", Step::Begin).unwrap();
        go(&to, "one", Step::Rows(all.clone())).unwrap();
        // Unfinished: no table is seen, and another backup is refused.
        assert_eq!(to.cat().unfinished.as_deref(), Some("one"));
        assert!(to.cat().tables.is_empty());
        assert!(go(&to, "two", Step::Begin).unwrap_err().contains("backup one"));
        assert!(go(&to, "two", Step::Rows(all.clone())).is_err());
        assert!(go(&to, "two", Step::End).is_err());
        // The same one again from the start, then the end.
        go(&to, "one", Step::Begin).unwrap();
        go(&to, "one", Step::Rows(all.clone())).unwrap();
        go(&to, "one", Step::End).unwrap();
        assert!(Catalog::load(&to).unwrap().unfinished.is_none());
        assert_eq!(to.scan(&[], &LAST_KEY, usize::MAX), *all);
        assert!(go(&to, "one", Step::Rows(all.clone())).is_err());
        assert!(to.err("INSERT INTO t (a) VALUES ('x')").contains("Duplicate entry"));
        to.ok("INSERT INTO t (a) VALUES ('z')");
        assert_eq!(to.q("SELECT id, a FROM t ORDER BY id"), "1|x, 2|y, 3|z");
        // The mark itself is never loaded.
        let two = Db::new();
        go(&two, "one", Step::Begin).unwrap();
        assert!(go(&two, "one", Step::Rows(Arc::new(vec![(mark_key(), b"z".to_vec())]))).is_err());
    }
}
