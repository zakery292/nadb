//! The parameters of a connection's prepared statements, typed as MySQL
//! types them (nadb_sql::query::params): worked out here, once for a
//! statement while the tables stay as they are, so each execution only
//! writes its values as literals of their types.

use nadb_sql::parser::Titles;
use nadb_sql::query::bound::{refused, Bound};
use nadb_sql::query::params::{infer, stands_on, write_in_mode, At, MARK, Param, Sent, Temps, Ty};
use nadb_sql::ast::{AlterAction, AlterTable, CreateTable};
use nadb_sql::catalog::TableDef;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Of one prepared statement.
#[derive(Default)]
pub struct Typed {
    /// For the catalog of this number, the connection's temporary tables
    /// (`Own::changes`) and this database. None inside: they cannot be told,
    /// values go in as they are sent.
    of: Option<(u64, u64, String, Option<Vec<Param>>)>,
    /// Those of them that a date or time column is compared with (bound.rs).
    bound: Vec<Bound>,
    /// The tables of the statement, as they were then (`stands_on`).
    on: u64,
    /// Their types since a value was of another kind, or a table changed
    /// (MySQL prepares again).
    held: Option<Vec<Ty>>,
    /// ... before the values of now, and whether a table had changed then.
    before: (Option<Vec<Ty>>, bool),
    /// The next execution is the first after a change, whatever `on` says.
    redo: bool,
    /// The log index at which those types were still right (None: none is
    /// typed). The Peacekeeper looks whether a table changed after it.
    pub at: Option<u64>,
    /// What the select items with a parameter are called, by where they end
    /// in the statement.
    pub titles: Titles,
    /// Which values of this execution the protocol calls unsigned.
    pub unsigned: Vec<bool>,
}

/// The log entry that last changed each table and view, since this node
/// started. (Two changes that end where they began are changes too: MySQL
/// prepares again.) And one that counts for all others.
static LAST: Mutex<(u64, BTreeMap<String, u64>)> = Mutex::new((0, BTreeMap::new()));

/// `names` were changed by the log entry `index`.
pub fn moved(names: Vec<String>, index: u64) {
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if last.1.len() > 100_000 {
        *last = (index, BTreeMap::new());
    }
    last.1.extend(names.into_iter().map(|n| (n, index)));
}

/// Which tables changed is not known (a snapshot, a rollback): all may have.
pub fn moved_all(index: u64) {
    *LAST.lock().unwrap_or_else(|p| p.into_inner()) = (index, BTreeMap::new());
}

fn changed_at(name: &str) -> u64 {
    let last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    last.1.get(name).copied().unwrap_or(last.0)
}

/// What a parameter of the protocol's type `t` was sent as, by its literal.
pub fn sent(t: u8, lit: &str) -> Sent {
    if lit == "NULL" {
        return Sent::Null;
    }
    match t {
        1..=3 | 8 | 9 | 13 => Sent::Int,
        // (One that is not finite is written as a text.)
        4 | 5 if !lit.starts_with('\'') => Sent::Double,
        0 | 246 if !lit.starts_with('\'') => Sent::Dec,
        10 => Sent::Date,
        7 | 12 => Sent::DateTime,
        11 => Sent::Time,
        249..=252 => Sent::Bytes,
        _ => Sent::Text,
    }
}

/// ... and a user variable, which is kept as a literal.
pub fn sent_variable(lit: &str) -> Sent {
    let l = lit.trim_start_matches(['(', '-']);
    match l.as_bytes().first() {
        _ if lit.eq_ignore_ascii_case("NULL") => Sent::Null,
        _ if lit.starts_with("0x") => Sent::Bytes,
        Some(b'0'..=b'9' | b'.') if l.contains(['e', 'E']) => Sent::Double,
        Some(b'0'..=b'9' | b'.') if l.contains('.') => Sent::Dec,
        Some(b'0'..=b'9') => Sent::Int,
        Some(b'X' | b'x') => Sent::Bytes,
        _ => Sent::Text,
    }
}

/// The connection's temporary tables, as far as their columns go.
#[derive(Default)]
pub struct Own {
    tables: Temps,
    changes: u64,
}

impl Own {
    pub fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }

    pub(super) fn table(&self, name: &str) -> Option<&Arc<TableDef>> {
        self.tables.get(name)?.as_ref()
    }

    pub fn has(&self, name: &str) -> bool {
        self.tables.contains_key(name)
    }

    pub fn clear(&mut self) {
        self.tables.clear();
        self.changes += 1;
    }

    pub fn made(&mut self, name: String, ct: &CreateTable) {
        let plain = ct.select.is_none() && ct.like.is_none() && !ct.if_not_exists;
        let def = plain.then(|| TableDef::new(ct, 1, &name).ok()).flatten().map(|d| Arc::new(TableDef { temporary: true, ..d }));
        self.tables.insert(name, def);
        self.changes += 1;
    }

    /// (Whatever came of the DROP: a table that is still there is only not
    /// known.)
    pub fn gone(&mut self, name: &str, ok: bool) {
        if ok {
            self.tables.remove(name);
        } else if let Some(t) = self.tables.get_mut(name) {
            *t = None;
        }
        self.changes += 1;
    }

    pub fn altered(&mut self, name: &str, a: &AlterTable, full: impl Fn(&str) -> String) {
        if self.tables.contains_key(name) {
            self.tables.insert(name.into(), None);
            for act in &a.actions {
                if let AlterAction::RenameTable(to) = act {
                    self.tables.insert(full(to), None);
                }
            }
            self.changes += 1;
        }
    }
}

/// What a statement is told whose parameters cannot be typed: never by guess.
pub const BEHIND: &str = "this node does not have the last change to a table yet; nothing was done, try again";

impl Typed {
    /// Its parameters get the types that their columns have now, as at a
    /// prepare in MySQL. `index`: the log entry that last changed a table, by
    /// the Peacekeeper. A change that was confirmed through another node is
    /// waited for: typed by the columns before it, `v = ?` found and changed
    /// other rows.
    pub fn first(&mut self, index: u64, sql: &str, at: &[usize], places: &[super::Place], db: &str, own: &Own) -> Result<(), &'static str> {
        let Some((_, home)) = crate::direct::HOME.get() else { return Ok(()) };
        // (Asked for again: a statement of another connection that waited in
        // vain takes the mark away, and a catalog from before would do.)
        for _ in 0..20 {
            crate::server::DEFINED.fetch_max(index, std::sync::atomic::Ordering::AcqRel);
            if self.look(home, sql, at, places, db, own)?.0 >= index {
                return Ok(());
            }
            self.of = None;
        }
        Err(BEHIND)
    }

    /// What stands for the `n` parameters while only the columns are asked
    /// for: a NULL of the type each has, or (`some`) a value of it, for what
    /// takes no NULL.
    pub fn examples(&self, n: usize, places: &[super::Place], some: bool) -> Vec<String> {
        let typed = self.of.as_ref().and_then(|o| o.3.as_ref());
        (0..n).map(|i| match (places.get(i), typed.and_then(|p| p.get(i)).map(|p| p.ty)) {
            (Some(super::Place::Limit), _) => "1",
            (Some(super::Place::Item), _) | (_, None) if some => "'1'",
            (Some(super::Place::Item), _) | (_, None) => "CAST(NULL AS CHAR)",
            (_, Some(ty)) => match (ty, some) {
                (Ty::Int, false) => "CAST(NULL AS SIGNED)",
                (Ty::Dec, false) => "CAST(NULL AS DECIMAL(65,30))",
                (Ty::Double, false) => "CAST(NULL AS DOUBLE)",
                (Ty::Text, false) => "CAST(NULL AS CHAR)",
                (Ty::Bytes, false) => "CAST(NULL AS BINARY)",
                (Ty::Date, false) => "CAST(NULL AS DATE)",
                (Ty::DateTime, false) => "CAST(NULL AS DATETIME(6))",
                (Ty::Time, false) => "CAST(NULL AS TIME(6))",
                (Ty::Json, false) => "CAST(NULL AS JSON)",
                (Ty::Int, true) => "1",
                (Ty::Dec, true) => "1.0",
                (Ty::Double, true) => "1e0",
                (Ty::Text, true) => "'1'",
                (Ty::Bytes, true) => "X'31'",
                (Ty::Date, true) => "DATE'2000-01-01'",
                (Ty::DateTime, true) => "TIMESTAMP'2000-01-01 00:00:00'",
                (Ty::Time, true) => "TIME'01:00:00'",
                (Ty::Json, true) => "CAST('1' AS JSON)",
            },
        }.to_string()).collect()
    }

    /// `lits` as they are written for `sql`, whose parameters stand at `at`.
    pub fn literals(&mut self, sql: &str, at: &[usize], places: &[super::Place], db: &str, own: &Own, sent: &[Sent], lits: Vec<String>, mode: Option<&str>) -> Result<Vec<String>, (u16, &'static str, String)> {
        let Some((_, home)) = crate::direct::HOME.get() else { return Ok(lits) };
        let (now, again) = self.look(home, sql, at, places, db, own).map_err(|e| (1205, "HY000", e.to_string()))?;
        let mode = mode.unwrap_or(nadb_sql::session::DEFAULT_SQL_MODE);
        if let Some(why) = refused(&self.bound, sent, &lits, mode) {
            // (These values leave nothing behind.)
            self.redo |= again;
            return Err((1292, "22007", why));
        }
        // (Taken in either case: left, it made the execution after this one the
        // first after a change as well.)
        let again = std::mem::take(&mut self.redo) || again;
        self.before = (self.held.clone(), again);
        Ok(match &self.of {
            Some((_, _, _, Some(p))) if p.len() == lits.len() => {
                self.at = Some(now);
                let was = self.before.0.as_ref().filter(|_| !again);
                let out = write_in_mode(p, &mut self.held, sent, &lits, again, mode);
                // (An unsigned integer is what a BIT takes: nothing changes.)
                for (i, p) in p.iter().enumerate().filter(|(i, p)| sent[*i] == Sent::Int && p.is_bits() && self.unsigned.get(*i) == Some(&true)) {
                    if let Some(now) = self.held.as_mut().and_then(|h| h.get_mut(i)) {
                        *now = was.and_then(|w| w.get(i).copied()).unwrap_or(p.ty);
                    }
                }
                out
            }
            // (Not typed: maybe only because this node does not have the last
            // change yet, a column that is back. So that is asked as well.)
            _ => {
                self.at = Some(now);
                lits
            }
        })
    }

    /// The statement did not run with the last values: its table is gone or has
    /// no such column (`unknown`), or changed on the way, or a date was compared
    /// with a text that is none. As in MySQL they
    /// leave nothing behind.
    pub fn undo(&mut self, unknown: bool) {
        let (held, again) = std::mem::take(&mut self.before);
        self.held = held;
        self.redo |= again || unknown;
    }

    /// Types by this node's catalog, if it is another one than the last time:
    /// the log index up to which that is right, and whether one changed.
    fn look(&mut self, home: &crate::server::Home, sql: &str, at: &[usize], places: &[super::Place], db: &str, own: &Own) -> Result<(u64, bool), &'static str> {
        let mut again = false;
        let mut now = home.applied();
        if self.of.as_ref().is_none_or(|(n, t, d, _)| Some(*n) != home.catalog_number() || *t != own.changes || d != db) {
            // (Known by where it stands: never by its text, which can also be
            // the user's, P443.)
            let (mut text, mut marks, mut last) = (String::with_capacity(sql.len() + 2 * at.len()), Vec::with_capacity(at.len()), 0);
            let mut written = Vec::with_capacity(at.len());
            for (i, p) in at.iter().enumerate() {
                text.push_str(&sql[last..*p]);
                marks.push(text.len());
                text.push_str(match places.get(i) {
                    Some(super::Place::Limit) => "1",
                    Some(super::Place::Item) => "NULL",
                    _ => MARK,
                });
                written.push(text.len() - marks[i]);
                last = p + 1;
            }
            text.push_str(&sql[last..]);
            let s = nadb_sql::exec::Session { database: db.to_string(), ..Default::default() };
            let (parsed, titles) = nadb_sql::parser::parse_marked(&text, db, &marks).unwrap_or_default();
            // (Each place there is as long as what stands there, here it is one `?`.)
            self.titles = titles.into_iter().map(|(end, t)| {
                let before = marks.partition_point(|m| *m < end);
                (at[before - 1] + 1 + (end - marks[before - 1] - written[before - 1]), t)
            }).collect();
            let mut tries = 0;
            let (number, mut types, bound, on) = loop {
                let Some((number, cat)) = home.catalog() else { return Err(BEHIND) };
                let later = home.applied();
                if home.catalog_number() == Some(number) {
                    now = later;
                }
                let types = match parsed.as_slice() {
                    [one] => infer(&one.stmt, at.len(), &cat, &s, &own.tables),
                    _ => None,
                };
                let (types, bound) = types.map_or((None, Vec::new()), |(t, b)| (Some(t), b));
                let on = parsed.first().map_or(0, |p| stands_on(&p.stmt, &cat, &s, &own.tables, changed_at));
                // (Changed on the way: `on` may count a change that these types
                // do not know, and the next look would not see one.)
                if home.still(number) {
                    break (number, types, bound, on);
                }
                tries += 1;
                if tries > 100 {
                    return Err(BEHIND);
                }
            };
            // (Its tables changed since: the parameters keep the types they
            // have, as in MySQL.)
            let was = std::mem::replace(&mut self.on, on);
            if let Some((_, _, _, Some(p))) = self.of.as_ref() {
                let moment = |t: Ty| matches!(t, Ty::Date | Ty::DateTime | Ty::Time);
                if was != on {
                    again = true;
                    let held = self.held.get_or_insert_with(|| p.iter().map(|p| p.ty).collect());
                    for ((new, old), held) in types.iter_mut().flatten().zip(p).zip(held) {
                        new.dated = old.dated.or(Some(old.ty)).filter(|t| moment(*t) && moment(*held) && !moment(new.ty) && matches!(new.at, At::Compare | At::Range));
                    }
                } else {
                    // (Another table changed, maybe while the statement was sent.)
                    types.iter_mut().flatten().zip(p).for_each(|(new, old)| new.dated = old.dated);
                }
            }
            self.bound = bound;
            self.of = Some((number, own.changes, db.to_string(), types));
        }
        Ok((now, again))
    }
}
