//! Statement execution on the Peacekeeper (doc 08 §4): a statement reads
//! the current state and produces a change batch; replicas only apply batches.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::fire::Rows;
use crate::parser::trigger::Event;
use crate::adjust::At;
use crate::ast::{self, Default as Dflt, Expr, Stmt};
use crate::query::upsert::{Side, Upsert};
use crate::catalog::*;
use crate::eval::{eval, lit_value, Ctx};
use crate::query::policy::{self, Gate, Use};
use crate::value::{key_encode, row_decode, row_encode, Kind, Value};

/// Ordered puts (Some) and deletes (None); a later write to a key wins.
#[derive(Default, Debug, Clone)]
pub struct Batch {
    pub changes: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    // Only during plain DML. Row and constraint lookups never need
    // nonunique word keys. Flush them before returning the batch.
    pub(crate) words: Option<Vec<(Vec<u8>, Option<Vec<u8>>)>>,
}

impl Batch {
    pub const TAG: u8 = 3;

    pub(crate) fn collect_words(&mut self, t: &TableDef, cat: &Catalog, ignore: bool) {
        // Triggers can run another statement and IGNORE has per-row
        // rollback. Keep their intermediate writes in the normal map.
        if !ignore && cat.triggers.is_empty() && t.indexes.iter().any(|ix| ix.fulltext) {
            self.words = Some(Vec::new());
        }
    }

    pub(crate) fn word(&mut self, k: Vec<u8>, v: Option<Vec<u8>>) {
        match &mut self.words {
            Some(words) => words.push((k, v)),
            None => { self.changes.insert(k, v); }
        }
    }

    pub(crate) fn finish_words(&mut self) {
        if let Some(words) = self.words.take().filter(|w| !w.is_empty()) {
            // FromIterator sorts stably and builds the tree in order.
            // A REPLACE can delete, then recreate the same word key.
            self.changes = std::mem::take(&mut self.changes).into_iter().chain(words).collect();
        }
    }

    pub fn put(&mut self, k: Vec<u8>, v: Vec<u8>) {
        // (A row that lacks its long values must never become the row.)
        assert!(!(k.get(4..6) == Some(&[0, 0]) && k[..4] != [0; 4] && crate::value::is_short(&v)), "a short row was about to be written");
        self.changes.insert(k, Some(v));
    }
    pub fn del(&mut self, k: Vec<u8>) {
        self.changes.insert(k, None);
    }
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
    // Catalog keys precede all row and index keys. On ordinary writes
    // the first key rules out every catalog range without building bounds.
    fn past_catalog(&self) -> bool {
        static END: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| prefix_end(&prefix(0, 0)));
        self.changes.first_key_value().is_none_or(|(k, _)| k >= &*END)
    }

    /// The batch changes a table definition. Auto-increment counters live
    /// under the catalog prefix too but are read afresh by every statement,
    /// so they do not count (nor do the ids of dropped tables): a load into such a table must not make every
    /// node reload its catalog after every statement.
    pub fn touches_catalog(&self) -> bool {
        if self.past_catalog() {
            return false;
        }
        let cat = prefix(0, 0);
        // (Nor the state of an ALTER's copy: only its last entry, which
        // writes the new definition, changes the catalog.)
        self.changes.range(cat.clone()..prefix_end(&cat)).any(|(k, _)| !matches!(k.get(cat.len()), Some(b'A' | b'G' | b'L' | b'W')))
    }

    /// The tables and views that it makes, changes or drops (not one
    /// connection's temporary ones).
    pub fn moved_tables(&self) -> Vec<String> {
        if self.past_catalog() {
            return Vec::new();
        }
        let of = |k: Vec<u8>| self.changes.range(k.clone()..prefix_end(&k)).map(|(x, _)| String::from_utf8_lossy(&x[k.len()..]).into_owned()).collect::<Vec<_>>();
        [of(catalog_table_key("")), of(crate::views::view_key("")).into_iter().map(crate::triggers::table_of).collect()].concat()
    }

    /// Of the catalog, does it change accounts and grants only?
    pub fn only_accounts(&self) -> bool {
        let cat = prefix(0, 0);
        self.changes.range(cat.clone()..prefix_end(&cat)).all(|(k, _)| matches!(k.get(cat.len()), Some(b'A' | b'G' | b'C')))
    }

    /// Of the catalog, does it change only which tables are clean (rules.rs)?
    pub fn only_marks(&self) -> bool {
        let cat = prefix(0, 0);
        self.changes.range(cat.clone()..prefix_end(&cat)).all(|(k, _)| crate::rules::is_mark(k) || matches!(k.get(cat.len()), Some(b'A' | b'G')))
    }

    /// Does it change accounts, roles, grants, policies or token mappings:
    /// their rows (acl::mark) or the tables they are in?
    pub fn touches_accounts(&self) -> bool {
        if self.past_catalog() {
            return false;
        }
        let cat = prefix(0, 0);
        self.changes.range(cat.clone()..prefix_end(&cat)).any(|(k, _)| match k.get(cat.len()) {
            Some(b'C') => true,
            Some(b'T') => k[cat.len() + 1..].starts_with(b"nadb_system."),
            _ => false,
        })
    }

    /// Size of encode() without a second copy of a large batch.
    pub fn encoded_len(&self) -> usize {
        5 + self.changes.iter().map(|(k, v)| Self::encoded_change(k.len(), v)).sum::<usize>()
    }

    /// One key in encode(), including the flag and lengths.
    pub fn encoded_change(key_len: usize, v: &Option<Vec<u8>>) -> usize {
        5 + key_len + v.as_ref().map_or(0, |v| 4 + v.len())
    }

    /// Log payload: tag, count, then (key, flag, value).
    pub fn encode(&self) -> Vec<u8> {
        // Growing a large batch can copy it while holding the allocator lock.
        let mut o = Vec::with_capacity(self.encoded_len());
        o.push(Self::TAG);
        o.extend_from_slice(&(self.changes.len() as u32).to_le_bytes());
        for (k, v) in &self.changes {
            o.extend_from_slice(&(k.len() as u32).to_le_bytes());
            o.extend_from_slice(k);
            match v {
                Some(v) => {
                    o.push(1);
                    o.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    o.extend_from_slice(v);
                }
                None => o.push(0),
            }
        }
        o
    }

    /// Feed the encoded changes directly to a private destination. Discard
    /// that destination on error, as a prefix may already have been seen.
    pub fn decode_into(b: &[u8], mut change: impl FnMut(Vec<u8>, Option<Vec<u8>>)) -> Result<(), String> {
        let bad = || "corrupt change batch".to_string();
        if b.first() != Some(&Self::TAG) || b.len() < 5 {
            return Err(bad());
        }
        let n = u32::from_le_bytes(b[1..5].try_into().unwrap()) as usize;
        let mut p = 5;
        let mut take = |k: usize| -> Result<&[u8], String> {
            if p + k > b.len() {
                return Err(bad());
            }
            let s = &b[p..p + k];
            p += k;
            Ok(s)
        };
        if n > (b.len() - 5) / 5 {
            return Err(bad());
        }
        for _ in 0..n {
            let kl = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
            let k = take(kl)?.to_vec();
            let v = match take(1)?[0] {
                0 => None,
                1 => {
                    let vl = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
                    Some(take(vl)?.to_vec())
                }
                _ => return Err(bad()),
            };
            change(k, v);
        }
        Ok(())
    }

    pub fn decode(b: &[u8]) -> Result<Batch, String> {
        let mut batch = Batch::default();
        let n = b.get(1..5).map_or(0, |n| u32::from_le_bytes(n.try_into().unwrap()) as usize);
        let mut sorted = (n >= 32).then(|| Vec::with_capacity(n.min(65536)));
        Self::decode_into(b, |k, v| {
            match &mut sorted {
                Some(keys) => keys.push((k, v)),
                None => { batch.changes.insert(k, v); }
            }
        })?;
        if let Some(keys) = sorted {
            batch.changes = keys.into_iter().collect();
        }
        Ok(batch)
    }
}

/// Reads see the statement's own writes first.
pub(crate) struct Layered<'a> {
    pub(crate) base: &'a dyn Reader,
    pub(crate) batch: &'a Batch,
}

impl Layered<'_> {
    pub(crate) fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        match self.batch.changes.get(k) {
            Some(v) => v.clone(),
            None => self.base.get(k),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Outcome {
    /// Rows changed (UPDATE: only rows whose values changed).
    pub affected: u64,
    /// UPDATE: rows the WHERE matched, changed or not.
    pub matched: u64,
    /// The first id generated for a row that was then inserted (not one that
    /// updated another row, or that IGNORE left out): LAST_INSERT_ID().
    pub last_insert_id: u64,
    /// The AUTO_INCREMENT value the last row had in the end, also one that
    /// was not written: what MySQL's OK packet reports when no id was
    /// generated and any row was `affected`. LAST_INSERT_ID() stays then.
    pub insert_id: u64,
    /// What LAST_INSERT_ID(n) said: the session's from now on.
    pub said_id: Option<u64>,
    pub note: Option<String>,
    /// USE or ALTER DATABASE, read from the same catalog as the operation.
    pub database_collation: Option<String>,
    /// Rows IGNORE left out for a CHECK: no records in MySQL's count.
    pub refused: u64,
    /// The connection's temporary tables changed (temporary.rs).
    pub temporary_changed: bool,
    pub warned: crate::warn::Warned,
}

#[derive(Clone, Debug, Default)]
pub struct Session {
    /// Whether all data nodes keep databases, if they were asked for this
    /// statement (ddl::databases_kept).
    pub databases_kept: Option<bool>,
    /// Database that unqualified table names belong to.
    pub database: String,
    /// For a table-free SELECT or SHOW answered on the connection itself.
    pub database_collation: Option<String>,
    /// The client chose none (`database` is one of the server's then).
    pub no_database: bool,
    /// Only the port formats EXPLAIN. Other nodes get explicit values.
    pub explain_format: Option<&'static str>,
    /// LAST_INSERT_ID() of this connection.
    pub last_insert_id: u64,
    /// ROW_COUNT() and FOUND_ROWS() of this connection's last statement.
    pub row_count: i64,
    pub found_rows: u64,
    /// CONNECTION_ID() and USER(), for drivers that ask.
    pub connection_id: u64,
    pub user: String,
    /// Where it connects from, as its account says (`%`: anywhere).
    pub host: String,
    /// Where it really is, for USER().
    pub from: String,
    /// What USER() says in the body of a trigger, whose `user` is its definer.
    pub caller: Option<String>,
    /// Of the connection only what every statement needs was said.
    pub untold: bool,
    /// A MySQL port asks, to run a CALL: it gets a procedure's text, which
    /// its client does not.
    pub calls: bool,
    /// SET FOREIGN_KEY_CHECKS = 0 on this connection.
    pub no_fk_checks: bool,
    /// A CREATE takes the place of what has its name: of a table, of a view
    /// (nadb restore, for the file's DROP before it).
    pub anew: (bool, bool),
    /// SET autocommit = 0 on this connection (@@autocommit reads it).
    pub manual_commit: bool,
    /// sql_mode: what it allows (session.rs), and as it was set.
    pub modes: u8,
    pub sql_mode: Option<String>,
    /// SET time_zone: its name ("" is SYSTEM) and minutes east of UTC.
    pub time_zone: String,
    pub offset: i32,
    /// SET SESSION TRANSACTION READ ONLY (@@transaction_read_only).
    pub read_only: bool,
    pub isolation: crate::session::Isolation,
    /// The connection's token for its temporary tables (temporary.rs);
    /// None: it has none (CREATE TEMPORARY TABLE is refused).
    pub temp: Option<u64>,
    /// What its account may do (None: everything). What it may not see is
    /// left out of SHOW and information_schema; the check itself was made
    /// before (access.rs).
    pub access: Option<Arc<crate::acl::Access>>,
    /// CURRENT_ROLE(), if not NONE.
    pub roles: Option<String>,
    /// What its token says (policy.rs); checked by who made this.
    pub claims: Option<Arc<policy::Claims>>,
    /// SET timestamp, as microseconds of the epoch: what NOW() says; 0: the
    /// time it is.
    pub stamp: u64,
    /// SET group_concat_max_len; 0: the default.
    pub concat_max: u64,
    pub rare: crate::rare::Rare,
    /// SET sql_select_limit.
    pub select_limit: Option<u64>,
    /// SET sql_safe_updates = 1.
    pub safe_updates: bool,
    /// The sql_mode has neither STRICT_TRANS_TABLES nor STRICT_ALL_TABLES
    /// (on a node, which is not told the mode's words).
    pub lax: bool,
    /// SET max_execution_time, in milliseconds; 0: none.
    pub exec_max: u64,
    /// @@warning_count and @@error_count: of the statement before.
    pub warnings: (u64, u64),
    /// SET sql_notes = 0.
    pub no_notes: bool,
    /// SET max_error_count.
    pub errors_kept: Option<u64>,
    /// TLS of this connection and its node (@@have_ssl, Ssl_cipher).
    pub tls: Option<std::sync::Arc<crate::session::Tls>>,
    /// What this statement is read from (@@nadb_node and the like).
    pub served: crate::session::Served,
}

impl Session {
    /// Is all of it the same, so that what was found with the one holds with
    /// the other? (Every field by name: a new one does not compile until it
    /// is here too. Rights, claims and TLS are the same only if they are the
    /// same object.)
    pub fn same(&self, o: &Session) -> bool {
        fn one<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
            match (a, b) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
        }
        let Session { databases_kept, database, database_collation, no_database, explain_format, last_insert_id, row_count, found_rows, connection_id,
            user, host, from, caller, untold, calls, no_fk_checks, anew, manual_commit, modes, sql_mode, time_zone, offset, read_only, isolation,
            temp, access, roles, claims, stamp, concat_max, rare, select_limit, safe_updates, lax, exec_max, warnings, no_notes, errors_kept, tls,
            served } = self;
        *databases_kept == o.databases_kept
            && *database == o.database
            && *database_collation == o.database_collation
            && *no_database == o.no_database
            && *explain_format == o.explain_format
            && *last_insert_id == o.last_insert_id
            && *row_count == o.row_count
            && *found_rows == o.found_rows
            && *connection_id == o.connection_id
            && *user == o.user
            && *host == o.host
            && *from == o.from
            && *caller == o.caller
            && *untold == o.untold
            && *calls == o.calls
            && *no_fk_checks == o.no_fk_checks
            && *anew == o.anew
            && *manual_commit == o.manual_commit
            && *modes == o.modes
            && *sql_mode == o.sql_mode
            && *time_zone == o.time_zone
            && *offset == o.offset
            && *read_only == o.read_only
            && *isolation == o.isolation
            && *temp == o.temp
            && one(access, &o.access)
            && *roles == o.roles
            && one(claims, &o.claims)
            && *stamp == o.stamp
            && *concat_max == o.concat_max
            && *rare == o.rare
            && *select_limit == o.select_limit
            && *safe_updates == o.safe_updates
            && *lax == o.lax
            && *exec_max == o.exec_max
            && *warnings == o.warnings
            && *no_notes == o.no_notes
            && *errors_kept == o.errors_kept
            && one(tls, &o.tls)
            && *served == o.served
    }
}

pub fn qualify(s: &Session, name: &str) -> String {
    if let Some(name) = name.strip_prefix('\u{2}') {
        return format!("{}.{}", s.database, name);
    }
    if name.contains('.') {
        name.to_string()
    } else {
        format!("{}.{}", s.database, name)
    }
}

pub(crate) fn pk_bytes(t: &TableDef, vals: &[Value]) -> Vec<u8> {
    let mut o = Vec::new();
    for p in &t.pk {
        key_encode(&mut o, &vals[p.col], &t.columns[p.col].kind, None, p.desc);
    }
    o
}

pub(crate) fn row_key(t: &TableDef, pk: &[u8]) -> Vec<u8> {
    let mut k = prefix(t.id, 0);
    k.extend_from_slice(pk);
    k
}

/// (key, value, enforce uniqueness)
pub(crate) fn index_entry(t: &TableDef, ix: &IdxDef, vals: &[Value], pk: &[u8]) -> (Vec<u8>, Vec<u8>, bool) {
    let mut k = prefix(t.id, ix.id);
    let mut any_null = false;
    for p in &ix.parts {
        any_null |= vals[p.col].is_null();
        key_encode(&mut k, &vals[p.col], &t.columns[p.col].kind, p.prefix, p.desc);
    }
    if ix.unique && !any_null {
        (k, pk.to_vec(), true) // unique: one entry per value; NULLs never collide (as in MySQL)
    } else {
        k.extend_from_slice(pk);
        (k, Vec::new(), false)
    }
}

/// Each ordinary index has one entry per row. A full-text index can
/// have none, even for a non-NULL column.
pub(crate) fn index_entries<'a>(t: &TableDef, ix: &IdxDef, vals: &[Value], pk: &'a [u8])
    -> impl Iterator<Item = (Vec<u8>, Vec<u8>, bool)> + 'a
{
    let one = (!ix.fulltext).then(|| index_entry(t, ix, vals, pk));
    let words = ix.fulltext.then(|| crate::fulltext::postings(t, ix, vals, pk));
    one.into_iter().chain(words.into_iter().flatten().map(|k| (k, Vec::new(), false)))
}

/// The entries of a row's indexes that come and go when the row `old` (as
/// stored) under `key` is seen as `new`.
pub fn entries_moved(cat: &Catalog, key: &[u8], old: Option<&[u8]>, new: Option<&[u8]>) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
    let (Some(id), true) = (key.first_chunk::<4>().map(|b| u32::from_be_bytes(*b)), key.get(4..6) == Some(&[0, 0])) else { return Vec::new() };
    let Some(t) = cat.all().find(|t| t.id == id).filter(|t| !t.indexes.is_empty() && old != new) else { return Vec::new() };
    let of = |row: Option<&[u8]>| -> std::collections::BTreeMap<Vec<u8>, Vec<u8>> {
        let vals = row.and_then(|r| row_decode(r, t.columns.len()).ok());
        vals.iter().flat_map(|v| t.indexes.iter().flat_map(move |ix| index_entries(t, ix, v, &key[6..]))).map(|(k, v, _)| (k, v)).collect()
    };
    let (was, is) = (of(old), of(new));
    let gone = was.keys().filter(|k| !is.contains_key(*k)).map(|k| (k.clone(), None));
    gone.chain(is.iter().filter(|(k, v)| was.get(*k) != Some(*v)).map(|(k, v)| (k.clone(), Some(v.clone())))).collect()
}

/// MySQL's 1062, which applications read the key out of. The values as it
/// shows them: a prefix as long as the key's, bytes that are no letters as
/// \xNN, 64 bytes in all, and nothing after a zero byte.
pub(crate) fn duplicate(t: &TableDef, ix: Option<&IdxDef>, vals: &[Value]) -> String {
    let shown = |p: &Part| {
        let kind = &t.columns[p.col].kind;
        let bytes = |b: &[u8]| b.iter().map(|&c| if (0x20..0x7f).contains(&c) { char::from(c).to_string() } else { format!("\\x{:02X}", c) }).collect::<String>();
        let cut = |n: usize| p.prefix.map_or(n, |x| n.min(x as usize));
        match (&vals[p.col], kind) {
            (Value::UInt(n), Kind::Bit { bits }) => bytes(&n.to_be_bytes()[8 - (*bits as usize).div_ceil(8)..]),
            (Value::Bytes(b), Kind::Bytes { fixed, .. }) => {
                let b = &b[..cut(b.len())];
                bytes(if *fixed { &b[..b.iter().rposition(|&c| c != 0).map_or(0, |i| i + 1)] } else { b })
            }
            (Value::Float(f), _) => {
                // (A FLOAT has 6 digits.)
                let f = if matches!(kind, Kind::Float { single: true, .. }) { format!("{:.5e}", f).parse().unwrap_or(*f) } else { *f };
                if f != 0.0 && !(1e-4..1e15).contains(&f.abs()) { format!("{:e}", f) } else { f.to_string() }
            }
            // (Its messages are utf8mb3.)
            (Value::Text(s), _) => s.chars().take(cut(usize::MAX)).map(|c| if c.len_utf8() > 3 { '?' } else { c }).collect(),
            (v, _) => v.to_text().unwrap_or_else(|| "NULL".into()),
        }
    };
    let all = ix.map_or(&t.pk, |ix| &ix.parts).iter().map(shown).fold(String::new(), |s, x| if s.is_empty() { x } else { s + "-" + &x });
    let mut end = all.find('\0').unwrap_or(all.len()).min(64);
    while !all.is_char_boundary(end) {
        end -= 1;
    }
    format!("Duplicate entry '{}' for key '{}.{}'", &all[..end], t.name.split_once('.').map_or(&*t.name, |x| x.1), ix.map_or("PRIMARY", |ix| &ix.name))
}

/// A DEFAULT the column cannot hold: 1067, as MySQL, when the table is
/// made or the default set (not at the first INSERT).
pub(crate) fn check_default(c: &ColDef) -> Result<(), String> {
    if let Some(Dflt::Value(l)) = &c.default {
        let v = lit_value(l);
        if (v.is_null() && !c.nullable) || (!v.is_null() && v.coerce(&c.kind).is_err()) {
            return Err(format!("Invalid default value for '{}'", c.name));
        }
    }
    Ok(())
}

/// A NOT NULL column with no DEFAULT that an INSERT leaves out: 1364, as
/// MySQL in strict mode (it was 1048).
/// The columns of the row itself that a value of INSERT names (`SET a = 1,
/// b = a + 1`): what they were given before it, or their default.
fn row_columns(e: &Expr, t: &TableDef, vals: &[Option<Value>], ctx: &mut Ctx) -> Result<Option<Vec<(usize, Value)>>, String> {
    if matches!(e, Expr::Lit(_)) {
        return Ok(None);
    }
    let short = t.name.rsplit('.').next().unwrap_or(&t.name);
    let mut named = Vec::new();
    crate::query::walk(e, &mut |x| if let Expr::Col(q, n) = x {
        if let Some(i) = t.column(n).filter(|_| q.as_ref().is_none_or(|q| q.eq_ignore_ascii_case(short))) {
            named.push(i);
        }
    });
    // (In a subquery: perhaps a column of its own tables.)
    let mut inner = Vec::new();
    crate::query::upsert::inner_names(e, &mut inner);
    let inner: Vec<usize> = inner.iter().filter(|(q, _)| q.as_ref().is_none_or(|q| q.eq_ignore_ascii_case(short))).filter_map(|(_, n)| t.column(n)).filter(|i| !named.contains(i)).collect();
    if named.is_empty() && inner.is_empty() {
        return Ok(None);
    }
    let mut of = |i: usize| -> Result<(usize, Value), String> {
        let c = &t.columns[i];
        Ok((i, match (&vals[i], &c.default) {
            (Some(v), _) => v.clone(),
            _ if c.auto_increment => Value::Int(0),
            (_, Some(ast::Default::Value(_))) => default_value(c, ctx, &Session::default())?,
            (_, None) if c.nullable && c.generated.is_none() => Value::Null,
            _ => return Err(format!("a value that names column {} before it has one is not supported yet", c.name)),
        }))
    };
    let mut out = named.into_iter().map(&mut of).collect::<Result<Vec<_>, _>>()?;
    out.extend(inner.into_iter().filter_map(|i| of(i).ok()));
    Ok(Some(out))
}

pub(crate) fn omitted_required(c: &ColDef) -> Result<(), String> {
    if c.default.is_none() && !c.nullable && !c.auto_increment && !crate::describe::is_enum(&c.kind) {
        return Err(format!("Field '{}' doesn't have a default value", c.name));
    }
    Ok(())
}

pub(crate) fn default_value(c: &ColDef, ctx: &mut Ctx, s: &Session) -> Result<Value, String> {
    match &c.default {
        Some(Dflt::Value(l)) => match lit_value(l).into_column(&c.kind)? {
            Value::Text(t) if c.stamp => Ok(Value::Text(crate::zone::shown(&t))),
            v => crate::adjust::fitted(v, c),
        },
        Some(Dflt::Keyword(k, p)) => {
            if k == "CURRENT_DATE" || k == "CURDATE" {
                Ok(Value::Text(ctx.now[..10].into()))
            } else {
                let fsp = match c.kind {
                    Kind::DateTime { fsp } => fsp,
                    _ => p.unwrap_or(0) as u8,
                };
                let v = Value::Text(ctx.now_at(fsp)).coerce(&c.kind)?;
                Ok(if c.stamp { crate::zone::present(v) } else { v })
            }
        }
        Some(Dflt::Expr(e)) => {
            // (Of the connection that writes: it is to say who it is.)
            if s.untold && asks_connection(e) {
                return Err(crate::triggers::UNTOLD.into());
            }
            let _usual = crate::rare::Digits::usual();
            eval(crate::query::for_values(e, &c.kind, s)?.as_ref(), &|_, _| None, ctx)?.coerce(&c.kind).and_then(|v| crate::adjust::fitted(v, c))
        }
        Some(Dflt::None) => Err(format!("Field '{}' doesn't have a default value", c.name)),
        // (An ENUM's is its first member.)
        None if !c.nullable && crate::describe::is_enum(&c.kind) => crate::adjust::implicit(c),
        None => Ok(Value::Null),
    }
}

/// Does `e` call a function that only the connection of the client can answer
/// (CONNECTION_ID(), USER())? A statement that names one says who sent it; one
/// that meets it in a column's default or in a view does not.
pub(crate) fn asks_connection(e: &Expr) -> bool {
    let mut any = false;
    crate::query::walk(e, &mut |x| any |= matches!(x, Expr::Func(n, a) if a.is_empty() && matches!(n.as_str(), "connection_id" | "user" | "session_user" | "system_user" | "current_user" | "current_role" | "last_insert_id" | "found_rows" | "row_count")));
    any
}

/// Execute one write statement. Returns the batch to replicate and the result.
pub fn execute(stmt: &Stmt, sql: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    if let Some(r) = crate::temporary::execute(stmt, sql, cat, rd, ctx, s) {
        return r;
    }
    if let Some(old) = in_its_place(stmt, cat, s) {
        if let Stmt::DropTable { names, .. } = &old {
            policy::refuse_to_open(cat, &qualify(s, &names[0]))?;
        }
        // One change of the catalog: if the new one is refused, the old one
        // is still there.
        let (mut batch, _) = execute_made(&old, sql, cat, rd, ctx, s)?;
        let over = crate::zone::Over { rd, batch: &batch };
        let (b, out) = execute_made(stmt, sql, &Catalog::load(&over)?, &over, ctx, s)?;
        batch.changes.extend(b.changes);
        return Ok((batch, out));
    }
    let (mut batch, out) = execute_made(stmt, sql, cat, rd, ctx, s)?;
    if stmt.is_ddl() {
        cat.track_databases(&mut batch, stmt, s);
    }
    Ok((batch, out))
}

/// The DROP a CREATE stands for too (`Session::anew`), if there is something
/// to drop.
fn in_its_place(stmt: &Stmt, cat: &Catalog, s: &Session) -> Option<Stmt> {
    let n = match stmt {
        Stmt::CreateTable(c) if !c.temporary => &c.name,
        Stmt::CreateView(v) => &v.name,
        _ => return None,
    };
    let (name, names) = (qualify(s, n), vec![n.clone()]);
    if s.anew.0 && cat.tables.contains_key(&name) {
        return Some(Stmt::DropTable { names, if_exists: false, temporary: false });
    }
    (s.anew.1 && cat.views.contains_key(&name)).then_some(Stmt::DropView { names, if_exists: false })
}

/// (CREATE TEMPORARY TABLE is then made as a table: temporary.rs.)
pub(crate) fn execute_made(stmt: &Stmt, sql: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    crate::query::refuse_lock_in_write(stmt)?;
    ctx.more.begin(s);
    policy::enter(cat, rd, s, |cat, rd| execute_here(stmt, sql, cat, rd, ctx, s))
}

fn execute_here(stmt: &Stmt, sql: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let _digits = crate::rare::Digits::of(s);
    let _using = crate::fire::Using::of(stmt, cat, s);
    let writing = crate::functions::Writing::of(stmt, cat, s);
    crate::functions::in_definition(stmt)?;
    let called = crate::functions::write(stmt, cat, s)?;
    let stmt = called.as_ref().unwrap_or(stmt);
    let ignore = matches!(stmt, Stmt::CreateTable(ast::CreateTable { duplicate: ast::Duplicate::Ignore, .. }) | Stmt::Insert(ast::Insert { ignore: true, .. }) | Stmt::Update(ast::Update { ignore: true, .. }) | Stmt::Delete(ast::Delete { ignore: true, .. }));
    let run = |rd: &dyn Reader, ctx: &mut Ctx| crate::session::no_zero_divisor(ctx, ignore, s, |ctx| execute_inner(stmt, sql, cat, rd, ctx, s));
    crate::query::COMPARED.with(|c| c.borrow_mut().take());
    let _strict = StrictWrite::set(!ignore && crate::session::is_strict(s) && matches!(stmt, Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_)));
    crate::query::INSERT_SELECT.set(matches!(stmt, Stmt::Insert(ins) if ins.select.is_some()));
    let (mut batch, mut out) = match stmt {
        Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) => crate::zone::write(cat, rd, ctx, s, run),
        Stmt::AlterTable(a) => crate::zone::define(Some(&qualify(s, &a.name)), &qualify(s, &a.name), cat, rd, ctx, s, run),
        Stmt::CreateTable(ct) if ct.select.is_some() => crate::zone::define(None, &qualify(s, &ct.name), cat, rd, ctx, s, run),
        _ => run(rd, ctx),
    }
    // A bad constant in a date comparison is 1525 in permissive
    // mode and with IGNORE. Only a strict write reports 1292.
    .map_err(|e| if crate::query::STRICT_WRITE.get() { compared_in_write(e) } else { e })?;
    // A table an ALTER is copying takes no write and no other DDL until it
    // ends (the server holds them back; this is the last word, unless the
    // server says that there is no such ALTER). Its own
    // steps are what writes there, and a restore of a backup taken
    // meanwhile (P221).
    if !ctx.more.no_copies && !matches!(stmt, Stmt::AlterStep | Stmt::Load(_)) {
        crate::alter::refuse_while_copying(&batch, rd)?;
    }
    policy::follow(stmt, cat, rd, ctx, s, &mut batch)?;
    writing.done(out.matched, out.affected)?;
    out.said_id = ctx.more.last_id();
    out.warned.append(ctx.more.warned());
    Ok((batch, out))
}

/// Restore the enclosing write context on every exit.
pub(crate) struct StrictWrite(bool, bool);
impl StrictWrite {
    pub(crate) fn set(strict: bool) -> StrictWrite {
        StrictWrite(crate::query::STRICT_WRITE.replace(strict), crate::query::INSERT_SELECT.replace(false))
    }
}
impl Drop for StrictWrite {
    fn drop(&mut self) {
        crate::query::STRICT_WRITE.set(self.0);
        crate::query::INSERT_SELECT.set(self.1);
    }
}

/// d = 'x' is another error in a write (1292) than in a query (1525).
pub(crate) fn compared_in_write(e: String) -> String {
    let now = [("Incorrect DATE value: '", "date"), ("Incorrect DATETIME value: '", "datetime")];
    let column = crate::query::COMPARED.with(|c| c.borrow_mut().take()).map_or(String::new(), |c| format!(" for column '{}'", c));
    match now.iter().find_map(|(was, is)| e.strip_prefix(was).map(|t| format!("Incorrect {} value: '{}{} at row 1", is, t, column))) {
        Some(e) => e,
        None => e,
    }
}

fn execute_inner(stmt: &Stmt, sql: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let mut batch = Batch::default();
    let out = match stmt {
        Stmt::EndTemporary { .. } => unreachable!("answered above"),
        Stmt::AlterTable(a) => {
            return match a.actions.as_slice() {
                x if x.iter().any(|x| matches!(x, ast::AlterAction::RenameTable(_))) => crate::refnames::alter_and_rename(a, cat, rd, ctx, s),
                _ => crate::alter::alter(a, cat, rd, ctx, s),
            }
        }
        Stmt::Truncate(n) => return crate::ddl::truncate(n, cat, rd, s),
        Stmt::Sweep => return Ok(crate::ddl::sweep(rd)),
        Stmt::AlterStep => return Ok(crate::alter::step(cat, rd).map_or((batch, Outcome::default()), crate::alter::Step::outcome)),
        Stmt::Rules(r) => return Ok((crate::rules::run(r, cat, rd), Outcome::default())),
        Stmt::Load(l) => return crate::load::run(l, rd),
        Stmt::RenameTable(pairs) => return crate::ddl::rename(pairs, cat, s),
        Stmt::CreateDatabase { name, if_not_exists, options } => {
            if name.is_empty() || name.ends_with(' ') {
                return Err(format!("Incorrect database name '{}'", name));
            }
            if name.chars().count() > 64 {
                return Err(format!("Identifier name '{}' is too long", name));
            }
            if name.eq_ignore_ascii_case("information_schema") || name.eq_ignore_ascii_case("performance_schema") {
                return Err(format!("Access denied for user to database '{}'", name));
            }
            if !if_not_exists && name == "mysql" {
                return Err("Access to system schema 'mysql' is rejected.".into());
            }
            if name.contains('.') {
                return Err("database names containing a dot are not supported".into());
            }
            if !crate::ddl::kept_for(s) {
                if !cat.database_exists(name) {
                    ctx.more.warn(1105, crate::ddl::not_kept(name));
                }
            } else if cat.database_exists(name) {
                Database::default().changed(options)?;
                let msg = format!("Can't create database '{}'; database exists", name);
                if !if_not_exists {
                    return Err(msg);
                }
                ctx.more.note(1007, msg);
            } else {
                batch.put(database_key(name), Database::default().changed(options)?.encode());
            }
            Outcome { affected: 1, ..Default::default() }
        }
        Stmt::AlterDatabase { name, options } => {
            let name = name.as_deref().unwrap_or(&s.database);
            if crate::ddl::system_db(name) || name.contains('.') {
                return Err(format!("Access denied for user to database '{}'", name));
            }
            if !crate::ddl::kept_for(s) {
                return if options.is_default() { Ok((batch, Outcome::default())) } else { Err(crate::ddl::NO_ALTER.into()) };
            }
            if !cat.database_exists(name) {
                return Err(format!("Database '{}' doesn't exist", name));
            }
            let defaults = cat.database(name).changed(options)?;
            batch.put(database_key(name), defaults.encode());
            Outcome { affected: 1, database_collation: Some(defaults.collation), ..Default::default() }
        }
        Stmt::DropDatabase { name, if_exists } => {
            if cat.database_exists(name) {
                return crate::ddl::drop_database(name, cat, s);
            }
            if !crate::ddl::kept_for(s) {
                return Ok((batch, Outcome::default()));
            }
            let msg = format!("Can't drop database '{}'; database doesn't exist", name);
            if !if_exists {
                return Err(msg);
            }
            ctx.more.note(1008, msg);
            Outcome::default()
        }
        Stmt::CreateView(v) => return crate::views::create(v, cat, rd, ctx, s),
        Stmt::DropView { names, if_exists } => return crate::views::drop(names, *if_exists, cat, ctx, s),
        Stmt::CreateTrigger(t) => return crate::triggers::create(t, cat, ctx, s),
        Stmt::CreateProcedure(c) => return crate::procs::create(c, cat, ctx, s),
        Stmt::DropProcedure { name, if_exists, function } => return crate::procs::drop(name, *if_exists, *function, cat, ctx, s),
        Stmt::Event(e) => {
            // (Within the session's zone NOW() is its own time.)
            let utc = ctx.wall.clone().unwrap_or_else(|| ctx.now.clone());
            return crate::zone::read(cat, rd, ctx, s, |_, ctx| crate::events::make(e, &utc, cat, rd, ctx, s));
        }
        Stmt::DropEvent { name, if_exists } => return crate::events::drop(name, *if_exists, cat, ctx, s),
        Stmt::EventDue(c) => return crate::events::claim(c, cat, rd),
        Stmt::DropTrigger { name, if_exists } => return crate::triggers::drop(name, *if_exists, cat, ctx, s),
        Stmt::CreateTable(ct) if ct.select.is_some() => return create_as(ct, cat, rd, ctx, s),
        Stmt::CreateTable(ct) if ct.like.is_some() => return create_like(ct, cat, rd, ctx, s),
        Stmt::CreateTable(ct) => {
            crate::alter::charsets(ct)?;
            let name = qualify(s, &ct.name);
            if !ct.temporary && (cat.get(&name).is_some() || cat.views.contains_key(&name)) {
                if ct.if_not_exists {
                    ctx.more.note(1050, format!("Table '{}' already exists", ct.name.rsplit('.').next().unwrap_or("")));
                    return Ok((batch, Outcome { note: Some(format!("table {} already exists", name)), ..Default::default() }));
                }
                return Err(format!("table {} already exists", name));
            }
            let id = rd.get(&catalog_next_id_key()).map(|v| u32::from_le_bytes(v[..4].try_into().unwrap())).unwrap_or(1);
            let mut stored = crate::alter::unmarked(sql.trim()).into_owned();
            // Freeze the inherited default in the ordinary CREATE text.
            // Old readers and later ALTER DATABASEs see exactly this definition.
            let db = name.split_once('.').map_or("", |(db, _)| db);
            let inherited = cat.database(db).table_defaults(ct)?;
            if let Some(extra) = &inherited {
                let tokens = crate::lexer::tokenize(&stored).map_err(|e| format!("{:?}", e))?;
                let end = tokens.iter().rev().find(|t| !matches!(t.tok, crate::lexer::Tok::End | crate::lexer::Tok::Sym(";"))).ok_or("missing table definition")?.end;
                stored.insert_str(end, extra);
            }
            let normalized_ct = if ct.foreign_keys.is_empty() && inherited.is_none() && ct.indexes.iter().all(|i| i.number.is_none()) {
                None
            } else {
                if !ct.foreign_keys.is_empty() {
                    stored = crate::ddl::qualify_refs(&stored, db, false)?;
                }
                match crate::parse_script(&stored).map_err(|e| e.to_string())?.remove(0).stmt {
                    Stmt::CreateTable(ct) => Some(ct),
                    _ => return Err("normalized CREATE TABLE did not read back".into()),
                }
            };
            let ct = normalized_ct.as_ref().unwrap_or(ct);
            names_once(ct)?;
            crate::catalog::check_column_exprs(ct)?;
            let (def, fk_sql) = as_made(ct, id, &name)?; // validate before writing
            if ct.temporary { crate::checks::validate(&def, &Catalog::default())? } else { crate::checks::validate(&def, cat)? }
            if s.offset != 0 {
                crate::zone::refuse_default(&def, None)?;
            }
            for c in &def.columns {
                check_default(c)?;
            }
            if !s.no_fk_checks {
                crate::fk::check_create(cat, &def)?;
            }
            let mut v = id.to_be_bytes().to_vec();
            v.extend_from_slice(crate::fulltext::versioned(&def, fk_sql.unwrap_or(stored)).as_bytes());
            batch.put(catalog_table_key(&name), v);
            batch.put(catalog_next_id_key(), (id + 1).to_le_bytes().to_vec());
            if !ct.temporary {
                crate::rules::begin(&def, rd, &mut batch);
            }
            if let Some(start) = def.auto_increment_start {
                batch.put(catalog_autoinc_key(id), start.saturating_sub(1).to_le_bytes().to_vec());
            }
            Outcome::default()
        }
        Stmt::DropTable { names, if_exists, .. } => {
            for n in names {
                let name = qualify(s, n);
                let Some(t) = cat.get(&name) else {
                    if *if_exists {
                        ctx.more.note(1051, format!("Unknown table '{}'", name));
                        continue;
                    }
                    return Err(format!("Unknown table '{}'", name));
                };
                if !s.no_fk_checks {
                    let all: Vec<String> = names.iter().map(|n| qualify(s, n)).collect();
                    crate::fk::check_drop(cat, t, &all)?;
                }
                batch.del(catalog_table_key(&name));
                batch.del(catalog_autoinc_key(t.id));
                crate::ddl::leave_rows(t.id, &mut batch);
                if !t.temporary {
                    crate::triggers::drop_of(&name, cat, &mut batch);
                }
            }
            Outcome::default()
        }
        Stmt::Insert(ins) => match &ins.select {
            // INSERT ... SELECT: the query reads what was there before the
            // statement (MySQL reads it whole first too, so a table can be
            // copied into itself); its rows go in as constants.
            Some(sel) => {
                let (rows, side, enums) = crate::query::upsert::rows(ins, sel, cat, rd, ctx, s)?;
                let lit = |i: usize, v: &Value| if enums.get(i) == Some(&true) && matches!(v, Value::Text(t) if t.is_empty()) { Expr::Func(crate::eval::ENUM_ZERO.into(), Vec::new()) } else { crate::query::value_lit(v) };
                let rows: Vec<Vec<Expr>> = rows.iter().map(|r| r.iter().enumerate().map(|(i, v)| lit(i, v)).collect()).collect();
                let out = insert_beside(ins, &rows, side, cat, rd, ctx, s, &mut batch)?;
                Outcome { note: insert_note(ins, rows.len(), &out), ..out }
            }
            None => {
                let out = insert_rows(ins, &ins.rows, cat, rd, ctx, s, &mut batch)?;
                Outcome { note: insert_note(ins, ins.rows.len(), &out), ..out }
            }
        },
        Stmt::Update(u) => return crate::query::update(u, cat, rd, ctx, s),
        Stmt::Delete(d) => return crate::query::delete(d, cat, rd, ctx, s),
        Stmt::Select(_) | Stmt::Show(_) => return Err("a read: run it with query::select / query::show_stmt".into()),
        Stmt::Begin | Stmt::Commit | Stmt::Rollback | Stmt::Savepoint(_) | Stmt::RollbackTo(_) | Stmt::ReleaseSavepoint(_) | Stmt::Use(_) => Outcome::default(),
        Stmt::Other(w) => return Err(format!("{} is not a write statement nadb executes", w)),
    };
    Ok((batch, out))
}

/// The table a CREATE TABLE makes. With it, if it has a foreign key that no
/// index of its own serves, the statement with the one MySQL adds: that is
/// what is stored, so it is made with the table and never at a later load
/// (M3.7).
pub fn as_made(ct: &ast::CreateTable, id: u32, name: &str) -> Result<(TableDef, Option<String>), String> {
    let def = TableDef::new(ct, id, name)?;
    let Some(sql) = crate::alter::with_fk_indexes(ct, &def)? else { return Ok((def, None)) };
    let Some(Stmt::CreateTable(ct)) = crate::parse_script(&sql).map_err(|e| e.to_string())?.into_iter().next().map(|p| p.stmt) else {
        return Err("CREATE TABLE with its foreign-key indexes did not read back".into());
    };
    Ok((TableDef::new(&ct, id, name)?, Some(sql)))
}

/// No column and no key has the name of another. (Asked of a statement, not
/// of a table that is there: one made before this must still open.)
fn names_once(ct: &ast::CreateTable) -> Result<(), String> {
    let twice = |names: Vec<&String>| names.iter().enumerate().find(|(i, n)| names[..*i].iter().any(|m| m.to_lowercase() == n.to_lowercase())).map(|(_, n)| n.to_string());
    if let Some(n) = twice(ct.columns.iter().map(|c| &c.name).collect()) {
        return Err(format!("Duplicate column name '{}'", n));
    }
    match twice(ct.indexes.iter().filter_map(|i| i.name.as_ref()).collect()) {
        Some(n) => Err(format!("Duplicate key name '{}'", n)),
        None => Ok(()),
    }
}

/// Insert `rows` (all or a slice of `ins.rows`) on top of `batch`, which may
/// already hold earlier slices of the same statement: a big INSERT can run in
/// pieces between heartbeats and still become one atomic batch.
pub fn insert_rows(ins: &ast::Insert, rows: &[Vec<Expr>], cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, batch: &mut Batch) -> Result<Outcome, String> {
    insert_beside(ins, rows, Side::default(), cat, rd, ctx, s, batch)
}

/// `side`: what ON DUPLICATE KEY UPDATE reads of the SELECT's tables.
#[allow(clippy::too_many_arguments)]
fn insert_beside(ins: &ast::Insert, rows: &[Vec<Expr>], mut side: Side, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, batch: &mut Batch) -> Result<Outcome, String> {
    // The server enters here directly for a VALUES insert.
    let _using = crate::fire::Using::insert(ins, cat, s);
    let strict = !ins.ignore && crate::session::is_strict(s);
    let _strict = StrictWrite::set(strict);
    crate::query::COMPARED.with(|c| c.borrow_mut().take());
    ctx.more.session(s);
    let mut out = policy::enter(cat, rd, s, |cat, rd| {
        let _digits = crate::rare::Digits::of(s);
        crate::zone::write_more(cat, rd, ctx, s, batch, |rd, ctx, batch| {
            crate::session::no_zero_divisor(ctx, ins.ignore, s, |ctx| {
                if ins.subqueries {
                    return crate::query::upsert::with_runner(cat, rd, s, || insert_rows_inner(ins, rows, &mut side, cat, rd, ctx, s, batch));
                }
                insert_rows_inner(ins, rows, &mut side, cat, rd, ctx, s, batch)
            })
        })
    }).map_err(|e| if strict { compared_in_write(e) } else { e })?;
    ctx.rows_before += rows.len();
    out.said_id = ctx.more.last_id();
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn insert_rows_inner(ins: &ast::Insert, rows: &[Vec<Expr>], side: &mut Side, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, batch: &mut Batch) -> Result<Outcome, String> {
    // [database.]table.column = ...: the table is the one inserted into.
    if !ins.named.is_empty() {
        let full = qualify(s, &ins.table);
        let (db, short) = full.split_once('.').unwrap_or(("", &full));
        let own = |p: &&Vec<String>| p[p.len() - 2].eq_ignore_ascii_case(short) && (p.len() < 3 || p[0].eq_ignore_ascii_case(db));
        if let Some(p) = ins.named.iter().find(|p| !own(p)) {
            return Err(format!("Unknown column '{}' in 'field list'", p.join(".")));
        }
    }
    // Through a view: into its table, the rows checked (CHECK OPTION).
    let ins_view_name = ins.table.clone();
    if let Some((ins, checks)) = crate::views::insert_through(ins, side, cat, s)? {
        let view = qualify(s, &ins_view_name);
        // (A column of the table the view has not, with no default: 1423.)
        return crate::checks::with_view_checks(cat, checks, || insert_rows_inner(&ins, rows, side, cat, rd, ctx, s, batch))
            .map_err(|e| if e.starts_with("Field '") && e.ends_with("' doesn't have a default value") { format!("Field of view '{}' underlying table doesn't have a default value", view) } else { e });
    }
    let name = qualify(s, &ins.table);
    if cat.views.contains_key(&name) {
        return Err(format!("The target table {} of the INSERT is not insertable-into", name.rsplit('.').next().unwrap_or(&name)));
    }
    let t = cat.get(&name).ok_or_else(|| cat.missing(&name))?.clone();
    let targets: Vec<usize> = match &ins.columns {
        Some(cols) => {
            if let Some((_, c)) = cols.iter().enumerate().find(|(i, c)| cols[..*i].iter().any(|x| x.eq_ignore_ascii_case(c))) {
                return Err(format!("Column '{}' specified twice", c));
            }
            cols.iter().map(|c| t.column(c).ok_or_else(|| format!("unknown column {} in {}", c, name))).collect::<Result<_, _>>()?
        }
        // VALUES () (every row empty): every column its default, as MySQL.
        None if every_row_empty(ins) => Vec::new(),
        None => (0..t.shown().len()).collect(),
    };
    // The alias checked as MySQL does (review of b00aae3: each was a write).
    if let Some((alias, cols)) = &ins.row_alias {
        let short = name.rsplit('.').next().unwrap_or(&name);
        if alias.eq_ignore_ascii_case(short) {
            return Err(format!("Not unique table/alias: '{}'", alias));
        }
        if let Some(cs) = cols {
            if cs.len() != targets.len() {
                return Err("In definition of view, derived table or common table expression, SELECT list and column names list have different column counts".into());
            }
            if let Some((i, c)) = cs.iter().enumerate().find(|(i, c)| cs[..*i].iter().any(|x| x.eq_ignore_ascii_case(c))) {
                let _ = i;
                return Err(format!("Duplicate column name '{}'", c));
            }
        }
    }
    if ctx.rows_before == 0 {
        // (Of all rows before any goes in; `rows` may be the first of them.)
        refuse_generated(&t, &targets, if ins.rows.is_empty() { rows } else { &ins.rows }, ins.select.is_some())?;
    }
    if ins.subqueries {
        crate::query::upsert::check_values(&ins.rows, &t, cat, s)?;
    }
    let upsert = if ins.on_duplicate.is_empty() {
        None
    } else {
        Some(Upsert::new(ins, &t, &targets, side, cat, ctx, s)?)
    };
    let ai_col = t.auto_inc_column();
    let ai_key = catalog_autoinc_key(t.id);
    // (Of a table that gives out no ids nobody asks for one.)
    let mut counter = match ai_col {
        Some(_) => Layered { base: rd, batch }.get(&ai_key).map_or(0, |v| u64::from_le_bytes(v[..8].try_into().unwrap())),
        None => 0,
    };
    let mut ids = ctx.more.ids();
    // (Of the whole statement, of which these rows may be a part.)
    let known = if ins.select.is_some() { 0 } else { ins.rows.len() as u64 };
    let mut out = Outcome::default();
    let referred = ins.replace && !crate::fk::referrers(cat, &t).is_empty();
    let in_place = ins.replace && replaces_in_place(cat, &t);
    // (Of the row given, and of the one it meets by a key.)
    let gate = Gate::new(&t, Use::Inserted, cat, s)?;
    let met = Gate::new(&t, if ins.replace { Use::Delete } else { Use::Update }, cat, s)?;
    let changed = Gate::new(&t, Use::Updated, cat, s)?;
    let fires = if cat.triggers.is_empty() { None } else { crate::fire::Fires::of_insert(&t, ins, cat, s)? };
    if !ins.subqueries {
        batch.collect_words(&t, cat, ins.ignore);
    }
    let has = |e: Event, before: bool| fires.as_ref().is_some_and(|f| f.has(e, before));
    let (fire_first, fire_last) = (has(Event::Insert, true), has(Event::Insert, false));
    let (in_place, referred) = match has(Event::Delete, true) || has(Event::Delete, false) {
        // (REPLACE then deletes each row, as MySQL.)
        true => (false, true),
        false => (in_place, referred),
    };
    let first = ctx.rows_before;
    // (A row a CHECK refuses under IGNORE is not counted: MySQL's next row
    // has its number.)
    let mut unseen = 0;
    for (rn, row) in rows.iter().enumerate().map(|(i, r)| (first + i, r)) {
        let at = rn + 1 - unseen;
        if row.len() != targets.len() {
            return Err(format!("Column count doesn't match value count at row {}", rn + 1));
        }
        let mut vals = vec![None::<Value>; t.columns.len()];
        for (at_sel, (expr, &ci)) in row.iter().zip(&targets).enumerate() {
            let c = &t.columns[ci];
            if matches!(expr, Expr::Col(None, n) if n.eq_ignore_ascii_case("DEFAULT")) {
                continue;
            }
            if c.generated.is_some() {
                continue; // DEFAULT: worked out below (refuse_generated)
            }
            if matches!(expr, Expr::Func(n, a) if n == crate::eval::ENUM_ZERO && a.is_empty()) && matches!(&c.kind, Kind::Text { members: Some(m), .. } if !m.set) {
                vals[ci] = Some(Value::Text(String::new()));
                continue;
            }
            let single = ins.select.is_none() && ins.rows.len() == 1;
            let into = At { row: at, ignore: ins.ignore, insert: true, single, mend: fire_first };
            // (Of a SELECT: what MySQL makes of it goes by the type it had there.)
            if let Some(from) = side.from.get(at_sel).and_then(|f| f.as_ref()).filter(|f| f.kind != c.kind || f.shown != c.shown) {
                let v = match expr {
                    Expr::Func(n, _) if n == crate::eval::ENUM_ZERO => Value::Text(String::new()),
                    // (Bytes go as 0x...)
                    Expr::Lit(ast::Lit::Num(n)) if matches!(from.kind, Kind::Bytes { .. }) => Value::Bytes(crate::value::hex_bytes(n)),
                    e => eval(e, &|_, _| None, ctx)?,
                };
                let v = crate::recast::given(v, from, &c.kind, crate::recast::Way::of(s), &ctx.now).map_err(|e| crate::value::column_error(&c.name, e, at))?;
                vals[ci] = Some(crate::adjust::written(v, c, into, ctx, s)?);
                continue;
            }
            let expr = &*crate::query::about::of_table(expr, &t, ctx)?;
            let v = match row_columns(expr, &t, &vals, ctx)? {
                Some(own) => {
                    let e = crate::query::for_table(&crate::query::with_session(expr, s), &t)?;
                    eval(&e, &|_, n| t.column(n).and_then(|i| own.iter().find(|o| o.0 == i)).map(|o| o.1.clone()), ctx)?
                }
                None => eval(crate::query::for_values(expr, &c.kind, s)?.as_ref(), &|_, _| None, ctx)?,
            };
            vals[ci] = Some(crate::adjust::written(v, c, into, ctx, s)?);
        }
        // Defaults, auto-increment.
        let mut lacking: Vec<(usize, Option<String>)> = Vec::new();
        for (ci, c) in t.columns.iter().enumerate() {
            if vals[ci].is_some() || c.generated.is_some() {
                continue;
            }
            if c.name == crate::catalog::HIDDEN_ROW {
                vals[ci] = Some(Value::Bytes(ctx.hidden_row_id(rn)));
                continue;
            }
            if let Err(e) = omitted_required(c) {
                // (A BEFORE trigger may give it one.)
                if fire_first {
                    lacking.push((ci, Some(e)));
                    continue;
                }
                // (Without STRICT too: MySQL's 1364 is then a warning.)
                if !ins.ignore && !s.lax {
                    return Err(e);
                }
                if rn == 0 {
                    ctx.more.warn(1364, e);
                }
                vals[ci] = Some(crate::adjust::implicit(c)?);
                continue;
            }
            // (An ENUM's first member comes after the triggers, unless DEFAULT asks for it.)
            if fire_first && c.default.is_none() && !c.nullable && crate::describe::is_enum(&c.kind) && !targets.contains(&ci) {
                lacking.push((ci, None));
                continue;
            }
            vals[ci] = Some(default_value(c, ctx, s).map_err(|e| format!("column {}: {}", c.name, e))?);
        }
        if let Some(f) = fires.as_ref().filter(|_| fire_first) {
            // NEW: an id that is not made yet is 0, a value left out is NULL
            // (and to a generated column what its type has for none).
            let mut new: Vec<Value> = vals.iter().map(|v| v.clone().unwrap_or(Value::Null)).collect();
            if let Some(ai) = ai_col.filter(|&ai| given_id(&new[ai], s).is_none()) {
                new[ai] = Value::Int(0).coerce(&t.columns[ai].kind)?;
            }
            let mut whole = new.clone();
            for (ci, _) in &lacking {
                whole[*ci] = crate::adjust::implicit(&t.columns[*ci])?;
            }
            let was = std::mem::replace(&mut ctx.writes, crate::eval::Writes::inserting(s, ins.ignore, ins.select.is_none() && ins.rows.len() == 1));
            let r = f.generate(&mut whole, at, ctx);
            ctx.writes = was;
            r?;
            t.columns.iter().enumerate().filter(|(_, c)| c.generated.is_some()).for_each(|(ci, _)| new[ci] = whole[ci].clone());
            let mut seen = Rows { old: None, new: Some(&mut new), set: Vec::new() };
            // (The row an upsert will change counts as in hand already: MySQL
            // refuses a cascade to it too.)
            let held = (!ins.on_duplicate.is_empty()).then(|| crate::fire::Held::row_of(&t.name));
            f.run(Event::Insert, true, &mut seen, at, rd, batch, ctx)?;
            drop(held);
            let set = seen.set;
            for &ci in &set {
                vals[ci] = Some(new[ci].clone());
            }
            // What no trigger gave a value is as without triggers, column by
            // column.
            for (ci, c) in t.columns.iter().enumerate().filter(|(ci, c)| !c.nullable && c.generated.is_none() && !set.contains(ci)) {
                if let Some((_, e)) = lacking.iter().find(|(i, _)| *i == ci) {
                    if let Some(e) = e {
                        if !ins.ignore && !s.lax {
                            return Err(e.clone());
                        }
                        if ctx.more.first_null(e) {
                            ctx.more.warn(1364, e.clone());
                        }
                    }
                    vals[ci] = Some(crate::adjust::implicit(c)?);
                } else if !c.auto_increment && vals[ci].as_ref().is_some_and(|v| v.is_null()) {
                    if !ins.ignore && !s.lax {
                        return Err(format!("Column '{}' cannot be null", c.name));
                    }
                    vals[ci] = Some(crate::adjust::written(Value::Null, c, At { row: at, ignore: ins.ignore, insert: true, single: ins.select.is_none() && ins.rows.len() == 1, mend: false }, ctx, s)?);
                }
            }
        }
        let (mut own_id, mut made) = (None, 0);
        let before = (counter, ids);
        if let Some(ai) = ai_col {
            let v = vals[ai].as_ref().unwrap();
            let given = given_id(v, s).map(|i| i.max(0));
            own_id = given.filter(|&i| i > 0).map(|i| i as u64);
            match given {
                Some(i) => ids.given(i as u64),
                None => {
                    // (insert_id: the first one of the statement.)
                    let own = match ctx.more.insert_id() {
                        0 => ids.make(&mut counter, known, &t.columns[ai].kind)?,
                        n => {
                            ids.told(n);
                            n
                        }
                    };
                    vals[ai] = Some(Value::UInt(own).coerce(&t.columns[ai].kind)?);
                    made = own;
                }
            }
        }
        // Generated columns see the other values of the row.
        let mut vals: Vec<Value> = vals.into_iter().map(|v| v.unwrap_or(Value::Null)).collect();
        let id_of = |row: &[Value]| ai_col.and_then(|ai| row[ai].as_i128()).map_or(0, |i| i as u64);
        out.insert_id = id_of(&vals);
        for (ci, c) in t.columns.iter().enumerate() {
            if let Some((e, _)) = &c.generated {
                vals[ci] = crate::query::generate(e, c, &t, &vals, (at, crate::eval::Writes::inserting(s, ins.ignore, ins.select.is_none() && ins.rows.len() == 1)), ctx)?;
            }
        }
        for (ci, c) in t.columns.iter().enumerate() {
            if !c.nullable && vals[ci].is_null() {
                return Err(format!("Column '{}' cannot be null", c.name));
            }
        }
        if let Err(e) = crate::checks::check_row(&t, &vals, ctx) {
            if ins.ignore && crate::checks::is_violation(&e) {
                ctx.more.warn(0, e);
                out.refused += 1;
                unseen += 1;
                // Left out before it takes an AUTO_INCREMENT value, as MySQL.
                (counter, ids) = before;
                if made > 0 {
                    out.insert_id = 0;
                }
                continue;
            }
            return Err(e);
        }
        ids.tried();
        gate.new_row(&vals)?; // (before a duplicate is told of)
        let pk = pk_bytes(&t, &vals);
        let rk = row_key(&t, &pk);
        if let Some(upsert) = &upsert {
            // ON DUPLICATE KEY UPDATE: the row this one collides with (the
            // primary key first, then unique keys in order) gets the
            // assignments; VALUES(col) is this row's proposed value.
            let existing = {
                let l = Layered { base: rd, batch };
                if l.get(&rk).is_some() {
                    Some(pk.clone())
                } else {
                    t.indexes.iter().filter(|ix| ix.unique).find_map(|ix| {
                        let (k, _, u) = index_entry(&t, ix, &vals, &pk);
                        if u { l.get(&k) } else { None }
                    })
                }
            };
            if let Some(old_pk) = existing {
                ids.back(&before.1, made, !ins.on_duplicate.is_empty());
                if ins.select.is_some() {
                    counter = counter.max(own_id.unwrap_or(0));
                }
                // (MySQL works this row's generated values out again when it
                // collides: their warnings come twice.)
                let mut again = vals.clone();
                for (ci, c) in t.columns.iter().enumerate() {
                    if let Some((e, _)) = &c.generated {
                        again[ci] = crate::query::generate(e, c, &t, &again, (at, crate::eval::Writes::inserting(s, ins.ignore, ins.select.is_none() && ins.rows.len() == 1)), ctx)?;
                    }
                }
                let bytes = (Layered { base: rd, batch }).get(&row_key(&t, &old_pk)).ok_or("the row a unique key points at is missing")?;
                let old = row_decode(&bytes, t.columns.len())?;
                met.old_row(&old)?;
                let mut new = old.clone();
                upsert.assign(&mut new, &vals, side.rows.get(rn - first).map_or(&[], |r| r), ctx, s, At { row: at, ignore: ins.ignore, insert: true, single: ins.select.is_none() && ins.rows.len() == 1, mend: has(Event::Update, true) })?;
                let mut set: Vec<usize> = upsert.sets.iter().map(|(c, ..)| *c).collect();
                if let Some(f) = &fires {
                    let was = std::mem::replace(&mut ctx.writes, crate::eval::Writes { row: at, ..crate::eval::Writes::of(s, ins.ignore) });
                    let all = f.before_update(&old, &mut new, &set, (at, ins.ignore, Some(ins.select.is_none() && ins.rows.len() == 1)), rd, batch, ctx, s);
                    ctx.writes = was;
                    set = all?;
                }
                out.insert_id = id_of(&new);
                if made > 0 && ai_col.is_some_and(|ai| set.contains(&ai)) {
                    match id_of(&new) {
                        id if id == made => ids.given(id),
                        id if ids.has(id) => return Err("Auto-increment value in UPDATE conflicts with internally generated values".into()),
                        _ => {}
                    }
                }
                let written = crate::adjust::attempt(ins.ignore, rd, batch, ctx, |rd, batch, ctx| {
                    let was = std::mem::replace(&mut ctx.writes, crate::eval::Writes { row: at, ..crate::eval::Writes::of(s, ins.ignore) });
                    let written = crate::query::rewrite_row(&t, &old_pk, &old, new, &set, &changed, rd, batch, ctx);
                    ctx.writes = was;
                    let written = written?;
                    if let Some(written) = written.as_ref().filter(|_| !s.no_fk_checks) {
                        let parent = crate::fk::check_child(cat, &t, written, Some(&old), rd, batch);
                        crate::fk::parent_changes(cat, &t, &old, Some(written), rd, batch, ctx, 0)?;
                        parent?;
                    }
                    Ok(written)
                })?;
                let Some(written) = written else {
                    out.matched += 1; // (as a row that stays as it was)
                    continue;
                };
                if let Some(f) = &fires {
                    let mut new = written.clone().unwrap_or_else(|| old.clone());
                    f.run(Event::Update, false, &mut Rows { old: Some(&old), new: Some(&mut new), set: Vec::new() }, at, rd, batch, ctx)?;
                }
                match written {
                    Some(written) => {
                        out.affected += 2;
                        out.matched += 2;
                        if let Some(ai) = ai_col {
                            if let Some(i) = written[ai].as_i128().filter(|&i| i > 0) {
                                counter = counter.max(i as u64);
                            }
                        }
                    }
                    None => out.matched += 1,
                }
                continue;
            }
            out.matched += 1;
        }
        let entries: Vec<(Vec<u8>, Vec<u8>, bool, &IdxDef)> = t
            .indexes
            .iter()
            .filter(|ix| !ix.fulltext)
            .map(|ix| {
                let (k, v, u) = index_entry(&t, ix, &vals, &pk);
                (k, v, u, ix)
            })
            .collect();
        let dup = {
            let l = Layered { base: rd, batch };
            if l.get(&rk).is_some() {
                Some(None)
            } else {
                entries.iter().find(|(k, _, u, _)| *u && l.get(k).is_some()).map(|(_, _, _, ix)| Some(*ix))
            }
        };
        // (REPLACE keeps the row whose id it has just made: the ids are used up.)
        let by_id = made > 0 && dup.is_some_and(|ix| ix.map_or(&t.pk, |ix| &ix.parts).first().map(|p| p.col) == ai_col);
        let dup = dup.map(|ix| duplicate(&t, ix, &vals));
        if let Some(d) = dup {
            if ins.ignore {
                ctx.more.warn(0, d);
                ids.back(&before.1, made, !ins.on_duplicate.is_empty());
                if ins.select.is_some() {
                    counter = counter.max(own_id.unwrap_or(0));
                }
                continue;
            }
            if !ins.replace || by_id {
                return Err(d);
            }
            // REPLACE: delete the row with this key, and any row it collides with on a unique key.
            let mut gone: Vec<Vec<u8>> = vec![rk.clone()];
            {
                let l = Layered { base: rd, batch };
                gone.extend(entries.iter().filter(|e| e.2).filter_map(|e| l.get(&e.0)).map(|other| row_key(&t, &other)));
            }
            // (MySQL deletes for one key after the other and tries the row
            // again each time, which uses up one of the ids set aside; for
            // the last unique key it writes over the row, unless a foreign
            // key points here.)
            if ai_col.is_some() {
                let l = Layered { base: rd, batch };
                let keys: Vec<&(Vec<u8>, Vec<u8>, bool, &IdxDef)> = entries.iter().filter(|e| e.3.unique).collect();
                let last = if referred { usize::MAX } else { keys.len() };
                let met = std::iter::once(l.get(&rk).map(|_| rk.clone())).chain(keys.iter().map(|e| l.get(&e.0).filter(|_| e.2).map(|pk| row_key(&t, &pk))));
                let mut deleted: Vec<Vec<u8>> = Vec::new();
                for (n, row) in met.enumerate() {
                    if let Some(row) = row.filter(|r| n != last && !deleted.contains(r)) {
                        deleted.push(row);
                        ids.tried();
                    }
                }
            }
            let same = in_place && (Layered { base: rd, batch }).get(&rk).is_some_and(|b| b == row_encode(&vals));
            // (All of them first: one that goes by another's cascade would go with
            // the children of a key that the new row holds. With triggers a
            // cascade into this table is refused.)
            let mut olds = Vec::new();
            for g in gone {
                let going = match &fires {
                    Some(_) => (Layered { base: rd, batch }).get(&g).map(|b| row_decode(&b, t.columns.len())).transpose()?,
                    None => None,
                };
                if let (Some(f), Some(old)) = (&fires, &going) {
                    f.run(Event::Delete, true, &mut Rows { old: Some(old), new: None, set: Vec::new() }, at, rd, batch, ctx)?;
                }
                if !met.is_open() {
                    if let Some(b) = (Layered { base: rd, batch }).get(&g) {
                        met.old_row(&row_decode(&b, t.columns.len())?)?;
                    }
                }
                // A REPLACE deletes: the deleted row's children see a delete,
                // unless the new row is their parent as well. (The row first: a
                // cascade that leads back to it would take those children too.)
                let old = if s.no_fk_checks { None } else { (Layered { base: rd, batch }).get(&g) };
                out.affected += ((remove_row(&t, &g, rd, batch)? || going.is_some()) && !same) as u64;
                if let Some(b) = old {
                    let old = row_decode(&b, t.columns.len())?;
                    match &fires {
                        Some(_) => crate::fk::replaced(cat, &t, &old, &vals, rd, batch, ctx)?,
                        None => olds.push(old),
                    }
                }
                if let (Some(f), Some(old)) = (&fires, &going) {
                    f.run(Event::Delete, false, &mut Rows { old: Some(old), new: None, set: Vec::new() }, at, rd, batch, ctx)?;
                }
            }
            let taken = crate::fk::among_replaced(cat, &t, &olds, &vals)? as u64;
            out.affected -= if same { 0 } else { taken };
            for old in &olds {
                crate::fk::replaced(cat, &t, old, &vals, rd, batch, ctx)?;
            }
        }
        if !s.no_fk_checks {
            match crate::fk::check_child(cat, &t, &vals, None, rd, batch) {
                Err(e) if ins.ignore && crate::adjust::skippable(&e) => {
                    ctx.more.warn(0, e);
                    ids.back(&before.1, made, !ins.on_duplicate.is_empty());
                    continue;
                }
                r => r?,
            }
        }
        batch.put(rk, row_encode(&vals));
        for (k, v, _, _) in entries {
            batch.put(k, v);
        }
        for ix in t.indexes.iter().filter(|ix| ix.fulltext) {
            for k in crate::fulltext::postings(&t, ix, &vals, &pk) {
                batch.word(k, Some(Vec::new()));
            }
        }
        out.affected += 1;
        counter = counter.max(own_id.unwrap_or(made));
        if out.last_insert_id == 0 {
            out.last_insert_id = made;
        }
        ctx.more.inserted(made);
        if let Some(f) = fires.as_ref().filter(|_| fire_last) {
            f.run(Event::Insert, false, &mut Rows { old: None, new: Some(&mut vals), set: Vec::new() }, at, rd, batch, ctx)?;
        }
    }
    if ai_col.is_some() {
        batch.put(ai_key, counter.to_le_bytes().to_vec());
    }
    batch.finish_words();
    ctx.more.keep_ids(ids);
    if ins.select.is_some() && !ins.on_duplicate.is_empty() {
        // (As MySQL: it has forgotten the last row's by then.)
        out.insert_id = 0;
    }
    Ok(out)
}

/// The id a row brings along; None: it gets the next one (NULL, and 0
/// without NO_AUTO_VALUE_ON_ZERO).
fn given_id(v: &Value, s: &Session) -> Option<i128> {
    v.as_i128().filter(|&i| i != 0 || s.modes & crate::session::KEEP_ZERO_ID != 0)
}

/// Does MySQL take a REPLACE by a row like the old one as no change (1 row,
/// not 2)? Where it updates in place: the primary key is the only unique
/// key and no foreign key points here.
fn replaces_in_place(cat: &Catalog, t: &TableDef) -> bool {
    !t.indexes.iter().any(|ix| ix.unique) && crate::fk::children(cat, t).is_empty()
}

/// One INSERT row made ready off the Peacekeeper's loop: values converted,
/// defaults and generated columns filled, row bytes and every index key built.
pub struct PreparedRow {
    vals: Vec<Value>,
    rk: Vec<u8>,
    row: Vec<u8>,
    /// (key, value, unique, index position in the table definition)
    entries: Vec<(Vec<u8>, Vec<u8>, bool, usize)>,
    /// The auto-increment value the row gives.
    ai: Option<u64>,
}

/// An INSERT's rows prepared in parallel; `commit_prepared` finishes it on
/// the loop, in row order, giving exactly the batch `insert_rows` would.
pub struct Prepared {
    pub table: String,
    rows: Vec<PreparedRow>,
}

/// What MySQL says of an INSERT of several rows, or of a query's.
pub fn insert_note(ins: &ast::Insert, rows: usize, out: &Outcome) -> Option<String> {
    if ins.select.is_none() && rows < 2 {
        return None;
    }
    let n = (rows as u64).saturating_sub(out.refused);
    // (A changed row counts twice in both, one left as it is in `matched` only.)
    let same = out.matched.saturating_sub(out.affected);
    let changed = out.affected.saturating_sub(n.saturating_sub(same));
    let twice = if ins.replace {
        out.affected.saturating_sub(n)
    } else if ins.on_duplicate.is_empty() {
        n.saturating_sub(out.affected)
    } else if ins.ignore {
        n.saturating_sub(out.affected.saturating_sub(changed))
    } else if ins.select.is_some() {
        changed
    } else {
        // Those left as they are count with CLIENT_FOUND_ROWS only (mysql.rs).
        return Some(format!("Records: {}  Duplicates: {}{}  Warnings: 0", n, changed, if same > 0 { format!("+{}", same) } else { String::new() }));
    };
    Some(format!("Records: {}  Duplicates: {}  Warnings: 0", n, twice))
}

impl Prepared {
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// Prepare an INSERT's rows on up to `threads` threads, chunk by chunk.
/// Ok(None) when the statement needs the serial path, which decides things
/// row by row in order: values that are not literals, rows without an
/// auto-increment value, expression defaults, anything that draws random
/// numbers, ON DUPLICATE KEY. Errors are those of the first failing row,
/// worded as `insert_rows` words them.
/// `salt`: the random part of the statement's hidden row ids (a table
/// without a primary key; Ctx::hidden_row_id), drawn by the caller.
pub fn prepare_insert(ins: &ast::Insert, cat: &Catalog, s: &Session, now: &str, threads: usize, salt: u64) -> Result<Option<Prepared>, String> {
    let cat = &*policy::planning(cat, s);
    let name = qualify(s, &ins.table);
    let Some(t) = cat.get(&name) else { return Ok(None) };
    crate::query::refuse_lock_in_write(&Stmt::Insert(ins.clone()))?;
    // (One with triggers: row by row too.)
    if !ins.on_duplicate.is_empty() || cat.triggers.contains_key(&name) || t.columns.iter().any(|c| matches!(c.default, Some(Dflt::Expr(_)))) {
        return Ok(None);
    }
    if s.offset != 0 && (s.offset == crate::tz::NAMED || crate::zone::has_stamp(t)) {
        return Ok(None);
    }
    let now = &crate::zone::shifted(now, s.offset);
    // Foreign keys are checked row by row on the serial path.
    if !s.no_fk_checks && (!t.foreign_keys.is_empty() || ins.replace) {
        return Ok(None);
    }
    // What a REPLACE takes the place of may be another's: row by row too.
    let gate = &Gate::new(t, Use::Inserted, cat, s)?;
    if ins.replace && !gate.is_open() {
        return Ok(None);
    }
    let literal = |e: &Expr| match e {
        Expr::Lit(_) => true,
        Expr::Unary(_, x) => matches!(**x, Expr::Lit(_)),
        Expr::Col(None, n) => n.eq_ignore_ascii_case("DEFAULT"),
        _ => false,
    };
    if !ins.rows.iter().all(|r| r.iter().all(literal)) {
        return Ok(None);
    }
    let targets: Vec<usize> = match &ins.columns {
        Some(cols) => match cols.iter().map(|c| t.column(c)).collect::<Option<Vec<_>>>() {
            Some(v) => v,
            None => return Ok(None),
        },
        None if every_row_empty(ins) => Vec::new(),
        None => (0..t.shown().len()).collect(),
    };
    if refuse_generated(t, &targets, &ins.rows, false).is_err() {
        return Ok(None); // (The serial path says it.)
    }
    let ai_col = t.auto_inc_column();
    let n = ins.rows.len();
    let threads = threads.clamp(1, 64).min(n.div_ceil(256)).max(1);
    let chunk = n.div_ceil(threads);
    // Each chunk: Ok(Some(rows)), Ok(None) = needs the serial path, Err((row number, message)).
    type ChunkOut = Result<Option<Vec<PreparedRow>>, (usize, String)>;
    let results: Vec<ChunkOut> = std::thread::scope(|sc| {
        let handles: Vec<_> = ins
            .rows
            .chunks(chunk.max(1))
            .enumerate()
            .map(|(ci, rows)| {
                let targets = &targets;
                let prepare = move || -> ChunkOut {
                    let _strict = StrictWrite::set(!ins.ignore && crate::session::is_strict(s));
                    let (_zone, _digits) = (crate::zone::Zone::new(s.offset), crate::rare::Digits::of(s));
                    let div0 = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
                    let mut ctx = Ctx { now: now.to_string(), rng: 1, div0: Some(div0.clone()), row_salt: Some(salt), ..Ctx::default() };
                    let mut out = Vec::with_capacity(rows.len());
                    for (i, row) in rows.iter().enumerate() {
                        let rn = ci * chunk + i;
                        let r = prepare_row(t, targets, ai_col, row, rn, &mut ctx, s, ins.ignore, gate).map_err(|e| (rn, e))?;
                        match r {
                            Some(p) => out.push(p),
                            None => return Ok(None),
                        }
                    }
                    // A random number was drawn: its order depends on the rows before.
                    // (A division by zero: an error or not, the serial path decides.)
                    if ctx.rng != 1 || div0.load(std::sync::atomic::Ordering::Relaxed) != 0 {
                        return Ok(None);
                    }
                    Ok(Some(out))
                };
                // Without a thread to spare, it is done on this one.
                std::thread::Builder::new().spawn_scoped(sc, prepare).map_err(|_| prepare)
            })
            .collect();
        handles.into_iter().map(|h| h.map_or_else(|prepare| prepare(), |h| h.join().unwrap_or_else(|_| Err((0, "preparing rows failed".into()))))).collect()
    });
    let mut rows = Vec::with_capacity(n);
    let mut first_err: Option<(usize, String)> = None;
    let mut serial = false;
    for r in results {
        match r {
            Ok(Some(v)) => rows.extend(v),
            Ok(None) => serial = true,
            Err(e) => {
                if first_err.as_ref().is_none_or(|f| e.0 < f.0) {
                    first_err = Some(e);
                }
            }
        }
    }
    // An error after a row that needs the serial path: let that path decide
    // (it reports whichever comes first).
    if serial {
        return Ok(None);
    }
    if let Some((_, e)) = first_err {
        return Err(e);
    }
    Ok(Some(Prepared { table: name, rows }))
}

/// A value given to a generated column is refused, as by MySQL, also with
/// IGNORE: it was taken and thrown away. Only DEFAULT may stand there, and
/// nothing that a SELECT gives.
fn refuse_generated(t: &TableDef, targets: &[usize], rows: &[Vec<Expr>], select: bool) -> Result<(), String> {
    let made: Vec<(usize, usize)> = targets.iter().copied().enumerate().filter(|(_, c)| t.columns[*c].generated.is_some()).collect();
    if let (Some((_, c)), true) = (made.first(), select) {
        return Err(crate::query::not_allowed(t, *c));
    }
    if made.is_empty() {
        return Ok(());
    }
    // (A row with another number of values is told of where it goes in.)
    for row in rows.iter().take_while(|r| r.len() == targets.len()) {
        made.iter().try_for_each(|(i, c)| crate::query::settable(t, *c, &row[*i]))?;
    }
    Ok(())
}

/// INSERT INTO t VALUES (), (): rows that give no value at all.
fn every_row_empty(ins: &ast::Insert) -> bool {
    ins.select.is_none() && !ins.rows.is_empty() && ins.rows.iter().all(|r| r.is_empty())
}

#[allow(clippy::too_many_arguments)]
/// One row as `insert_rows` builds it, for rows whose values are all given.
fn prepare_row(t: &TableDef, targets: &[usize], ai_col: Option<usize>, row: &[Expr], rn: usize, ctx: &mut Ctx, s: &Session, ins_ignore: bool, gate: &Gate) -> Result<Option<PreparedRow>, String> {
    // Without STRICT as with IGNORE: a row with something to say goes to the
    // serial path, which says it in order (and errs where only one row was).
    let loose = ins_ignore || s.lax;
    if row.len() != targets.len() {
        return Err(format!("Column count doesn't match value count at row {}", rn + 1));
    }
    let mut vals = vec![None::<Value>; t.columns.len()];
    for (expr, &ci) in row.iter().zip(targets) {
        let c = &t.columns[ci];
        if matches!(expr, Expr::Col(None, n) if n.eq_ignore_ascii_case("DEFAULT")) || c.generated.is_some() {
            continue;
        }
        let v = eval(crate::query::for_values(expr, &c.kind, s)?.as_ref(), &|_, _| None, ctx)?;
        vals[ci] = Some(crate::adjust::written(v, c, At { row: rn + 1, ignore: ins_ignore, insert: true, single: false, mend: false }, ctx, s)?);
    }
    for (ci, c) in t.columns.iter().enumerate() {
        if vals[ci].is_some() || c.generated.is_some() {
            continue;
        }
        if c.name == crate::catalog::HIDDEN_ROW {
            vals[ci] = Some(Value::Bytes(ctx.hidden_row_id(rn)));
            continue;
        }
        if let Err(e) = omitted_required(c) {
            return if loose { Ok(None) } else { Err(e) };
        }
        vals[ci] = Some(default_value(c, ctx, s).map_err(|e| format!("column {}: {}", c.name, e))?);
    }
    // (What there is to say, the serial path says in the order of the rows.)
    if loose && ctx.more.warned().n > 0 {
        return Ok(None);
    }
    let mut ai = None;
    if let Some(a) = ai_col {
        // (An id of 0 or less is kept, but does not move the counter.)
        match given_id(vals[a].as_ref().unwrap(), s).filter(|&i| i > 0) {
            Some(i) => ai = Some(i as u64),
            None => return Ok(None), // the counter decides: serial path
        }
    }
    let mut vals: Vec<Value> = vals.into_iter().map(|v| v.unwrap_or(Value::Null)).collect();
    for (ci, c) in t.columns.iter().enumerate() {
        if let Some((e, _)) = &c.generated {
            vals[ci] = crate::query::generate(e, c, t, &vals, (rn + 1, crate::eval::Writes::inserting(s, ins_ignore, false)), ctx)?;
        }
    }
    // (A generated value clamped said so too.)
    if loose && ctx.more.warned().n > 0 {
        return Ok(None);
    }
    for (ci, c) in t.columns.iter().enumerate() {
        if !c.nullable && vals[ci].is_null() {
            return Err(format!("Column '{}' cannot be null", c.name));
        }
    }
    if let Err(e) = crate::checks::check_row(t, &vals, ctx) {
        // (INSERT IGNORE leaves the row out: serial path.)
        return if ins_ignore && crate::checks::is_violation(&e) { Ok(None) } else { Err(e) };
    }
    gate.new_row(&vals)?;
    let pk = pk_bytes(t, &vals);
    let rk = row_key(t, &pk);
    let entries = t
        .indexes
        .iter()
        .enumerate()
        .flat_map(|(i, ix)| index_entries(t, ix, &vals, &pk).map(move |(k, v, u)| (k, v, u, i)))
        .collect();
    let row = row_encode(&vals);
    Ok(Some(PreparedRow { vals, rk, row, entries, ai }))
}

/// A prepared INSERT being committed on the loop, a slice at a time.
pub struct Committing {
    p: Prepared,
    next: usize,
    counter: Option<u64>,
    out: Outcome,
    /// What the rows up to `ahead` find under their unique keys, looked up
    /// together (for this slice only: others write between slices).
    known: HashMap<Vec<u8>, Option<Vec<u8>>>,
    ahead: usize,
    /// Their keys lie among too many rows: looked up one by one.
    wide: bool,
}

/// Rows whose keys are looked up together, and the fewest worth it.
const AHEAD: usize = 4096;
const TOGETHER: usize = 16;

impl Committing {
    pub fn new(p: Prepared) -> Committing {
        Committing { p, next: 0, counter: None, out: Outcome::default(), known: HashMap::new(), ahead: 0, wide: false }
    }
    pub fn outcome(&self) -> &Outcome {
        &self.out
    }
}

/// Finish a prepared INSERT on the loop: duplicate checks against the data
/// and the rows before, in row order, then the batch. Works until `budget`
/// runs out (checked every 16 rows) so the loop keeps its heartbeat; true
/// when the statement is complete.
pub fn commit_step(ins: &ast::Insert, c: &mut Committing, cat: &Catalog, rd: &dyn Reader, batch: &mut Batch, budget: std::time::Duration) -> Result<bool, String> {
    let started = std::time::Instant::now();
    let t = cat.get(&c.p.table).ok_or_else(|| cat.missing(&c.p.table))?.clone();
    let ai_key = catalog_autoinc_key(t.id);
    if c.counter.is_none() {
        let l = Layered { base: rd, batch };
        c.counter = Some(l.get(&ai_key).map(|v| u64::from_le_bytes(v[..8].try_into().unwrap())).unwrap_or(0));
    }
    let first = c.next;
    c.known.clear();
    c.ahead = c.next;
    while c.next < c.p.rows.len() {
        // Checked before every row, so skipped duplicates count too; but only
        // after one row, so every slice makes progress whatever the budget.
        if c.next > first && started.elapsed() >= budget {
            return Ok(false);
        }
        if c.next >= c.ahead && !c.wide && c.p.rows.len() - c.next >= TOGETHER {
            look_ahead(c, rd);
        }
        let r = &mut c.p.rows[c.next];
        c.next += 1;
        if let Some(i) = r.ai {
            c.out.insert_id = i;
        }
        let dup = {
            // (The statement's own rows first, as Layered: then what was
            // looked up together, then the reader.)
            let known = &c.known;
            let get = |k: &[u8]| match batch.changes.get(k) {
                Some(v) => v.is_some(),
                None => match known.get(k) {
                    Some(v) => v.is_some(),
                    None => rd.get(k).is_some(),
                },
            };
            if get(&r.rk) {
                Some(duplicate(&t, None, &r.vals))
            } else {
                r.entries.iter().find(|(k, _, u, _)| *u && get(k)).map(|(_, _, _, i)| duplicate(&t, Some(&t.indexes[*i]), &r.vals))
            }
        };
        if let Some(d) = dup {
            if ins.ignore {
                c.out.warned.add(crate::warn::Level::Warning, 0, d);
                continue;
            }
            if !ins.replace {
                return Err(d);
            }
            let same = replaces_in_place(cat, &t) && (Layered { base: rd, batch }).get(&r.rk).is_some_and(|b| b == r.row);
            c.out.affected += (remove_row(&t, &r.rk, rd, batch)? && !same) as u64;
            let others: Vec<Vec<u8>> = {
                let l = Layered { base: rd, batch };
                r.entries.iter().filter(|e| e.2).filter_map(|e| l.get(&e.0)).collect()
            };
            for other_pk in others {
                c.out.affected += remove_row(&t, &row_key(&t, &other_pk), rd, batch)? as u64;
            }
        }
        batch.put(std::mem::take(&mut r.rk), std::mem::take(&mut r.row));
        for (k, v, _, _) in r.entries.drain(..) {
            batch.put(k, v);
        }
        c.out.affected += 1;
        c.counter = c.counter.max(r.ai);
    }
    if t.auto_inc_column().is_some() {
        batch.put(ai_key, c.counter.unwrap_or(0).to_le_bytes().to_vec());
    }
    Ok(true)
}

/// Look up the primary keys of the next rows, and the keys of each unique
/// index, together: AUTO_INCREMENT at the end of a table is one descent
/// over an empty range instead of one for each row. A family whose keys lie
/// among more rows than it has is looked up one by one, and once one is,
/// so is the rest of the statement.
fn look_ahead(c: &mut Committing, rd: &dyn Reader) {
    let rows = &c.p.rows[c.next..(c.next + AHEAD).min(c.p.rows.len())];
    c.ahead = c.next + rows.len();
    let unique: std::collections::BTreeSet<usize> = rows.iter().flat_map(|r| r.entries.iter().filter(|e| e.2).map(|e| e.3)).collect();
    let families = std::iter::once(None).chain(unique.into_iter().map(Some));
    for f in families {
        let keys: Vec<&[u8]> = match f {
            None => rows.iter().map(|r| r.rk.as_slice()).collect(),
            Some(i) => rows.iter().flat_map(|r| r.entries.iter().filter(move |e| e.2 && e.3 == i).map(|e| e.0.as_slice())).collect(),
        };
        match rd.get_many(&keys, keys.len()) {
            Some(found) => c.known.extend(keys.into_iter().map(|k| k.to_vec()).zip(found)),
            None => {
                c.wide = true;
                return;
            }
        }
    }
}

/// `commit_step` to the end in one go (tests).
pub fn commit_prepared(ins: &ast::Insert, p: Prepared, cat: &Catalog, rd: &dyn Reader, batch: &mut Batch) -> Result<Outcome, String> {
    let mut c = Committing::new(p);
    while !commit_step(ins, &mut c, cat, rd, batch, std::time::Duration::MAX)? {}
    Ok(c.out)
}

/// False: there was no such row.
pub(crate) fn remove_row(t: &TableDef, rk: &[u8], rd: &dyn Reader, batch: &mut Batch) -> Result<bool, String> {
    remove(t, rk, rd, batch, None)
}

/// Updates must see earlier changes to this row in the same statement.
pub(crate) fn remove_before_update(t: &TableDef, rk: &[u8], rd: &dyn Reader, batch: &mut Batch, vals: &[Value], pk: &[u8]) -> Result<bool, String> {
    remove(t, rk, rd, batch, Some((vals, pk)))
}

fn remove(t: &TableDef, rk: &[u8], rd: &dyn Reader, batch: &mut Batch, replacing: Option<(&[Value], &[u8])>) -> Result<bool, String> {
    let Some(bytes) = (Layered { base: rd, batch }).get(rk) else { return Ok(false) };
    let vals = row_decode(&bytes, t.columns.len())?;
    batch.del(rk.to_vec());
    for ix in &t.indexes {
        if !ix.fulltext {
            batch.del(index_entry(t, ix, &vals, &rk[6..]).0);
        } else if let Some((new, pk)) = replacing {
            crate::fulltext::update(t, ix, &vals, &rk[6..], new, pk, batch);
        } else {
            for k in crate::fulltext::postings(t, ix, &vals, &rk[6..]) {
                batch.word(k, None);
            }
        }
    }
    Ok(true)
}

/// Number of rows in a table (a scan of its row range).
pub fn count_rows(t: &TableDef, rd: &dyn Reader) -> u64 {
    rd.count(&prefix(t.id, 0), &prefix(t.id, 1)) as u64
}

/// CREATE TABLE ... [AS] SELECT (M3.1). The catalog keeps a table as its
/// CREATE TABLE text, so the table is written out as a plain one: the
/// columns defined, then one for each column of the query not among them,
/// of the type it has (a table column's, else one fitted to the values);
/// then the rows go in, by name, in the same batch (one entry, as MySQL 8:
/// a failed row leaves no table). As MySQL, no keys are copied.
/// CREATE TABLE t LIKE u: u's definition as a CREATE TABLE of t (M5.3).
fn create_like(ct: &ast::CreateTable, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let name = qualify(s, &ct.name);
    let from = qualify(s, ct.like.as_deref().unwrap_or_default());
    if cat.views.contains_key(&from) {
        return Err(format!("'{}' is not BASE TABLE", from));
    }
    let def = cat.get(&from).ok_or_else(|| cat.missing(&from))?;
    let sql = cat.create_sql.get(&from).ok_or_else(|| cat.missing(&from))?;
    let (db, short) = name.split_once('.').unwrap_or(("", &name));
    // LIKE takes the source table's character set, but must still
    // honour the destination database's encryption requirement.
    cat.database(db).table_defaults(ct)?;
    let text = crate::alter::like_sql(sql, def, short)?;
    let q = |n: &str| format!("`{}`", n.replace('`', "``"));
    let text = text.replacen(&format!("CREATE TABLE {}", q(short)), &format!("CREATE TABLE {}{}.{}", if ct.if_not_exists { "IF NOT EXISTS " } else { "" }, q(db), q(short)), 1);
    let mut stmt = crate::parse_script(&text).map_err(|e| format!("CREATE TABLE ... LIKE: {}", e.msg))?.remove(0).stmt;
    if let (true, Stmt::CreateTable(c)) = (ct.temporary, &mut stmt) {
        c.temporary = true;
        return execute_made(&stmt, &text, cat, rd, ctx, s);
    }
    execute(&stmt, &text, cat, rd, ctx, s)
}

fn create_as(ct: &ast::CreateTable, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let name = qualify(s, &ct.name);
    if !ct.temporary && cat.get(&name).is_some() {
        if ct.if_not_exists {
            ctx.more.note(1050, format!("Table '{}' already exists", ct.name.rsplit('.').next().unwrap_or("")));
            return Ok((Batch::default(), Outcome { note: Some(format!("table {} already exists", name)), ..Default::default() }));
        }
        return Err(format!("table {} already exists", name));
    }
    let sel = ct.select.as_ref().unwrap();
    let rs = crate::query::select(sel, cat, rd, ctx, s)?;
    let q = |n: &str| format!("`{}`", n.replace('`', "``"));
    let mut seen: Vec<String> = Vec::new();
    for c in &rs.columns {
        if seen.iter().any(|x| x.eq_ignore_ascii_case(&c.name)) {
            return Err(format!("Duplicate column name '{}'", c.name));
        }
        if c.name.ends_with(' ') {
            return Err(format!("Incorrect column name '{}'", c.name));
        }
        seen.push(c.name.clone());
    }
    let mut parts: Vec<String> = ct
        .elements
        .iter()
        .map(|(e, text)| match e {
            ast::Elem::Column(n) => format!("{} {}", q(n), text),
            _ => text.clone(),
        })
        .collect();
    for (i, c) in rs.columns.iter().enumerate() {
        if ct.columns.iter().any(|d| d.name.eq_ignore_ascii_case(&c.name)) {
            continue;
        }
        let ty = match &c.kind {
            Some(k) => ddl_type(k),
            None => fitted_type(rs.rows.iter().map(|r| &r[i])),
        };
        parts.push(format!("{} {}{}", q(&c.name), ty, if c.kind.is_some() && !c.nullable { " NOT NULL" } else { "" }));
    }
    if parts.is_empty() {
        return Err("A table must have at least 1 column".into());
    }
    let (db, short) = name.split_once('.').unwrap_or(("", &name));
    let inherited = cat.database(db).table_defaults(ct)?.unwrap_or_default();
    let text = format!("CREATE TABLE {}.{} ({}) {}{}", q(db), q(short), parts.join(", "), ct.options_src, inherited).trim().to_string();
    let plain = match crate::parse_script(&text).map_err(|e| format!("CREATE TABLE ... SELECT: {}", e.msg))?.remove(0).stmt {
        Stmt::CreateTable(c) => ast::CreateTable { temporary: ct.temporary, ..c },
        _ => return Err("CREATE TABLE ... SELECT: not a table".into()),
    };
    let plain = Stmt::CreateTable(plain);
    let (mut batch, _) = if ct.temporary { execute_made(&plain, &text, cat, rd, ctx, s)? } else { execute(&plain, &text, cat, rd, ctx, s)? };
    if rs.rows.is_empty() {
        return Ok((batch, crate::alter::altered(0)));
    }
    // The table as the batch made it (its id is in its catalog entry).
    let Stmt::CreateTable(plain) = plain else { unreachable!() };
    let entry = (Layered { base: rd, batch: &batch }).get(&catalog_table_key(&name)).ok_or("CREATE TABLE ... SELECT: the new table is missing")?;
    let id = u32::from_be_bytes(entry[..4].try_into().unwrap());
    let mut cat2 = cat.clone();
    let def = Arc::new(TableDef { temporary: ct.temporary, ..TableDef::new(&plain, id, &name)? });
    if ct.temporary { cat2.temporary.insert(name.clone(), def) } else { Arc::make_mut(&mut cat2.tables).insert(name.clone(), def) };
    let ins = ast::Insert { table: name, columns: Some(rs.columns.iter().map(|c| c.name.clone()).collect()), rows: Vec::new(), replace: ct.duplicate == ast::Duplicate::Replace, ignore: ct.duplicate == ast::Duplicate::Ignore, on_duplicate: Vec::new(), select: None, row_alias: None, named: Vec::new(), subqueries: false };
    let rows: Vec<Vec<Expr>> = rs.rows.iter().map(|r| r.iter().map(crate::query::value_lit).collect()).collect();
    let out = insert_rows(&ins, &rows, &cat2, rd, ctx, s, &mut batch)?;
    let mut result = crate::alter::altered(out.affected);
    if ct.duplicate != ast::Duplicate::Error && rows.len() > 1 {
        result.note = insert_note(&ins, rows.len(), &out);
    }
    Ok((batch, result))
}

/// A column type as CREATE TABLE writes it, collation and SET included
/// (value::type_name is for drivers: it gives neither).
pub(crate) fn ddl_type(k: &Kind) -> String {
    let coll = |m: &crate::value::TextMode| format!(" COLLATE {}", m.collation());
    match k {
        Kind::Text { members: Some(m), mode, .. } => {
            let list = m.iter().map(|x| format!("'{}'", x.replace('\\', "\\\\").replace('\'', "''"))).collect::<Vec<_>>().join(",");
            format!("{}({}){}", if m.set { "set" } else { "enum" }, list, coll(mode))
        }
        Kind::Text { mode, .. } => format!("{}{}", crate::value::type_name(k), coll(mode)),
        k => crate::value::type_name(k),
    }
}

/// The type for a computed column of CREATE TABLE ... SELECT, from what it
/// holds: whole numbers BIGINT, exact ones DECIMAL(65, its places),
/// floating DOUBLE, text TEXT (LONGTEXT past 16383 characters), bytes BLOB
/// or LONGBLOB. Wide on purpose: MySQL sizes a computed column from its
/// expression (CONCAT(varchar(10), '!') is varchar(11)), and a column sized
/// to the rows copied would refuse a longer value later.
fn fitted_type<'a>(vals: impl Iterator<Item = &'a Value>) -> String {
    let (mut int, mut uint, mut dec, mut float, mut text, mut bytes, mut json) = (false, false, false, false, false, false, false);
    let (mut scale, mut chars, mut len) = (0u8, 0usize, 0usize);
    for v in vals {
        match v {
            Value::Null => {}
            Value::Int(_) => int = true,
            Value::UInt(u) => {
                if *u > i64::MAX as u64 {
                    uint = true
                } else {
                    int = true
                }
            }
            Value::Dec(_, s) => {
                dec = true;
                scale = scale.max(*s);
            }
            Value::Big(n) => {
                dec = true;
                scale = scale.max(n.places());
            }
            Value::Float(_) => float = true,
            Value::Text(t) => {
                text = true;
                chars = chars.max(t.chars().count());
            }
            Value::Bytes(b) => {
                bytes = true;
                len = len.max(b.len());
            }
            Value::Json(_) => json = true,
        }
    }
    // Binary with anything else stays binary: text could not take the bytes
    // (review of 04c0a29: X'FF' UNION 'a' refused the whole statement).
    if bytes {
        let n = len.max(chars * 4).max(24); // room for numbers and text written out
        return if n <= 65_535 { "blob".into() } else { "longblob".into() };
    }
    if text || (json && (text || int || uint || dec || float)) {
        return if chars <= 16_383 { "text".into() } else { "longtext".into() };
    }
    if json {
        return "json".into();
    }
    if bytes {
        return if len <= 65_535 { "blob".into() } else { "longblob".into() };
    }
    if float {
        return "double".into();
    }
    if dec {
        return format!("decimal(65,{})", scale.min(30));
    }
    if uint && !int {
        return "bigint unsigned".into();
    }
    if uint {
        return "decimal(20,0)".into();
    }
    if int {
        return "bigint".into();
    }
    // Only NULLs, or no rows: nothing says what it holds (MySQL knows the
    // expression's type: CONCAT(v, '!') is a varchar). TEXT takes text and
    // numbers alike (review of 04c0a29: varbinary(1) refused 'long').
    "text".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn bulk_changes_replay_identically() {
        let mut b = Batch::default();
        let mut reference = Batch::default();
        b.words = Some(Vec::new());
        for i in (0u32..5000).rev().chain(0..5000) {
            let k = (i % 4096).to_be_bytes().to_vec();
            let v = (i % 3 != 0).then(|| i.to_be_bytes().to_vec());
            reference.changes.insert(k.clone(), v.clone());
            b.word(k, v);
        }
        b.finish_words();
        let bytes = reference.encode();
        assert_eq!(b.encode(), bytes);
        assert_eq!(Batch::decode(&bytes).unwrap().encode(), bytes);
        assert!(Batch::decode(&bytes[..bytes.len() - 1]).is_err());
        assert!(Batch::decode(&[Batch::TAG, 255, 255, 255, 255]).is_err());
    }

    #[derive(Default)]
    struct Mem(RefCell<BTreeMap<Vec<u8>, Vec<u8>>>);
    thread_local! {
        /// get_many asked: answered, and given up (too many rows between).
        static MANY: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    }
    impl Reader for Mem {
        fn narrow<'a>(&'a self, _: u32, need: &[bool]) -> Option<Box<dyn Reader + 'a>> {
            crate::testkit::Cut::narrow(self, need)
        }
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            self.0.borrow().get(k).cloned()
        }
        fn get_many(&self, keys: &[&[u8]], most: usize) -> Option<Vec<Option<Vec<u8>>>> {
            let (lo, hi) = (*keys.iter().min()?, *keys.iter().max()?);
            let found = self.scan(lo, &[hi, &[0]].concat(), most + 1);
            let (a, w) = MANY.get();
            if found.len() > most {
                MANY.set((a, w + 1));
                return None;
            }
            MANY.set((a + 1, w));
            let found: BTreeMap<_, _> = found.into_iter().collect();
            Some(keys.iter().map(|k| found.get(*k).cloned()).collect())
        }
        fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.0.borrow().range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
        }
    }
    impl Mem {
        fn apply(&self, b: &Batch) {
            let mut m = self.0.borrow_mut();
            for (k, v) in &b.changes {
                match v {
                    Some(v) => m.insert(k.clone(), v.clone()),
                    None => m.remove(k),
                };
            }
        }
    }

    fn run(db: &Mem, sql: &str) -> Result<Outcome, String> {
        run_as(db, sql, &Session { database: "app".into(), ..Default::default() })
    }

    fn run_as(db: &Mem, sql: &str, s: &Session) -> Result<Outcome, String> {
        // Every ALTER here of more than 3 rows is copied in chunks, each
        // step from a fresh catalog, as after a stop (alter::step).
        crate::alter::TEST_CHUNK_ROWS.with(|c| c.set(3));
        let stmt = crate::parse_script(sql).unwrap().remove(0).stmt;
        let cat = Catalog::load(db)?;
        let cat = crate::temporary::catalog(&cat, db, s)?;
        // (A seed of its own for each statement, as the server gives.)
        thread_local!(static SEED: std::cell::Cell<u64> = const { std::cell::Cell::new(42) });
        let mut ctx = Ctx::new(1_798_329_600_000_000, SEED.with(|x| x.replace(x.get() + 2)));
        let (b, o) = execute(&stmt, sql, &cat, db, &mut ctx, s)?;
        let b = Batch::decode(&b.encode()).unwrap(); // through the log format
        db.apply(&b);
        if o.note.as_deref() == Some(crate::alter::COPYING) {
            return steps(db).map(|_| Outcome::default());
        }
        Ok(o)
    }

    /// Run an ALTER's steps to its end: how many.
    fn steps(db: &Mem) -> Result<usize, String> {
        for n in 1.. {
            let cat = Catalog::load(db)?;
            match crate::alter::step(&cat, db) {
                None => return Ok(n - 1),
                Some(crate::alter::Step::Chunk { batch, .. }) => db.apply(&Batch::decode(&batch.encode()).unwrap()),
                Some(crate::alter::Step::Done { batch, .. }) => {
                    db.apply(&Batch::decode(&batch.encode()).unwrap());
                    return Ok(n);
                }
                Some(crate::alter::Step::Failed { batch, error, .. }) => {
                    db.apply(&Batch::decode(&batch.encode()).unwrap());
                    return Err(error);
                }
            }
        }
        unreachable!()
    }

    /// M3.7: an ALTER of a table bigger than one entry is copied in chunks
    /// into a new id and swapped in; (a) the table takes no write meanwhile,
    /// reads see the old table; (b) bounded chunks; (c) a failure halfway
    /// leaves the old table as it was and the copy to the sweep; (d) the
    /// copy needs nothing but the store; (e) a small table is one entry;
    /// (f) foreign keys to and from it, and views, follow the swap.
    /// What changes no row writes the definition alone, whatever the size.
    #[test]
    fn alter_that_leaves_the_rows() {
        let db = Mem::default();
        let writes = |sql: &str| {
            let stmt = crate::parse_script(sql).unwrap().remove(0).stmt;
            let (b, _) = execute(&stmt, sql, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(1_798_329_600_000_000, 42), &Session { database: "app".into(), ..Default::default() }).unwrap();
            db.apply(&b);
            b.changes.len()
        };
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT NOT NULL, KEY ka (a), KEY kb (b))").unwrap();
        run(&db, "INSERT INTO t VALUES (1, 5, 6), (2, NULL, 7)").unwrap();
        assert_eq!(writes("ALTER TABLE t RENAME COLUMN a TO a_whole, ADD COLUMN a FLOAT NULL, RENAME COLUMN b TO b_whole, ADD COLUMN b FLOAT NULL, ALGORITHM=INSTANT"), 1);
        run(&db, "INSERT INTO t (id, b_whole, a, b) VALUES (3, 1, 2.5, 3.5)").unwrap();
        run(&db, "UPDATE t SET b = 9.5 WHERE id = 2").unwrap();
        assert_eq!(r("SELECT id, COALESCE(a, a_whole), COALESCE(b, b_whole) FROM t ORDER BY id"), ["1,5,6", "2,NULL,9.5", "3,2.5,3.5"]);
        assert_eq!(r("SELECT id FROM t WHERE a_whole = 5"), ["1"]);
        for (sql, all) in [
            ("ALTER TABLE t ADD COLUMN n1 VARCHAR(9)", false),
            ("ALTER TABLE t RENAME COLUMN n1 TO n2, RENAME INDEX ka TO kz", false),
            ("ALTER TABLE t ADD COLUMN n3 INT DEFAULT 4", true),
            ("ALTER TABLE t ADD COLUMN n4 INT NOT NULL", true),
            ("ALTER TABLE t ADD COLUMN n5 INT AFTER id", true),
            ("ALTER TABLE t DROP COLUMN n2", true),
            ("ALTER TABLE t ADD COLUMN n6 INT, ADD KEY (n6)", true),
            ("ALTER TABLE t ADD COLUMN n7 INT, FORCE", true),
            ("ALTER TABLE t ADD COLUMN n8 INT, ALGORITHM=COPY", true),
        ] {
            assert_eq!(writes(sql) > 1, all, "{}", sql);
        }
    }

    #[test]
    fn alter_in_chunks() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        let start = |sql: &str| {
            crate::alter::TEST_CHUNK_ROWS.with(|c| c.set(3));
            let stmt = crate::parse_script(sql).unwrap().remove(0).stmt;
            let (b, o) = execute(&stmt, sql, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(1_798_329_600_000_000, 42), &Session { database: "app".into(), ..Default::default() }).unwrap();
            db.apply(&b);
            o
        };
        run(&db, "CREATE TABLE p (id INT PRIMARY KEY, name VARCHAR(10))").unwrap();
        run(&db, "INSERT INTO p VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd'), (5, 'e'), (6, 'f'), (7, 'g')").unwrap();
        run(&db, "CREATE TABLE c (id INT AUTO_INCREMENT PRIMARY KEY, p INT, up INT, v VARCHAR(10), FOREIGN KEY (p) REFERENCES p (id), FOREIGN KEY (up) REFERENCES c (id))").unwrap();
        run(&db, "INSERT INTO c (p, up, v) VALUES (1, NULL, 'x1'), (2, 1, 'x2'), (3, 2, 'x3'), (4, 3, 'x4'), (5, 4, 'x5'), (6, 5, 'x6'), (7, 6, 'x7'), (7, 7, 'x8')").unwrap();
        run(&db, "UPDATE c SET up = 8 WHERE id = 1").unwrap(); // a parent copied after its child
        run(&db, "CREATE VIEW cv AS SELECT id, v FROM c").unwrap();
        let old_id = Catalog::load(&db).unwrap().get("app.c").unwrap().id;

        // (a) and (d): started, then stopped after each chunk.
        assert_eq!(start("ALTER TABLE c ADD COLUMN at DATETIME DEFAULT CURRENT_TIMESTAMP, ADD UNIQUE KEY (v)").note.as_deref(), Some(crate::alter::COPYING));
        assert_eq!(crate::alter::copying(&db), vec!["app.c"]);
        let cat = Catalog::load(&db).unwrap();
        let Some(crate::alter::Step::Chunk { batch, rows, .. }) = crate::alter::step(&cat, &db) else { panic!() };
        assert_eq!(rows, 3, "(b) a chunk of three");
        db.apply(&batch);
        assert_eq!(r("SELECT COUNT(*) FROM c"), vec!["8"], "reads see the old table");
        assert_eq!(r("SELECT * FROM c WHERE id = 1"), vec!["1,1,8,x1"]);
        for w in ["INSERT INTO c (p, v) VALUES (1, 'y')", "UPDATE c SET v = 'z' WHERE id = 2", "UPDATE c SET up = NULL WHERE id = 1", "ALTER TABLE c ADD COLUMN q INT", "DROP TABLE c", "TRUNCATE c", "RENAME TABLE c TO c2"] {
            assert!(run(&db, w).unwrap_err().starts_with("Lock wait timeout exceeded"), "{}", w);
        }
        // P221: a backup taken now is restored whole, also piece by piece,
        // and only then does the ALTER go on.
        {
            use crate::load::{Load, Step, LAST_KEY};
            let to = Mem::default();
            let load = |step: Step| {
                let (b, _) = execute(&Stmt::Load(Load { id: "one".into(), step }), "", &Catalog::load(&to).unwrap(), &to, &mut Ctx::new(1_798_329_600_000_000, 42), &Session::default()).unwrap();
                to.apply(&b);
            };
            load(Step::Begin);
            for piece in db.scan(&[], &LAST_KEY, usize::MAX).chunks(5) {
                load(Step::Rows(std::sync::Arc::new(piece.to_vec())));
                assert!(crate::alter::step(&Catalog::load(&to).unwrap(), &to).is_none());
            }
            load(Step::End);
            assert_eq!(self::rows(&to, "SELECT COUNT(*) FROM c"), vec![vec!["8"]]);
            assert!(steps(&to).unwrap() > 1);
            assert_eq!(self::rows(&to, "SELECT COUNT(*), COUNT(at) FROM c"), vec![vec!["8", "8"]]);
        }
        // A cascade from another table into it is a write to it too.
        assert!(run(&db, "DELETE FROM p WHERE id = 7").unwrap_err().contains("Lock wait timeout exceeded") || r("SELECT COUNT(*) FROM p") == vec!["7"]);
        // Other tables carry on.
        run(&db, "INSERT INTO p VALUES (8, 'h')").unwrap();
        let n = steps(&db).unwrap();
        assert!(n >= 4, "three more chunks, the checks, the swap: {}", n);
        assert!(crate::alter::copying(&db).is_empty());
        assert_eq!(r("SELECT id, p, up, v, at FROM c ORDER BY id LIMIT 2"), vec!["1,1,8,x1,2026-12-27 00:00:00", "2,2,1,x2,2026-12-27 00:00:00"]);
        assert_eq!(r("SELECT COUNT(DISTINCT at), COUNT(*) FROM c"), vec!["1,8"], "one time for every chunk");
        // (f) the view, the keys to and from it, the counter, the new index.
        assert_eq!(r("SELECT COUNT(*) FROM cv"), vec!["8"]);
        assert!(run(&db, "INSERT INTO c (p, v) VALUES (99, 'n')").unwrap_err().contains("foreign key constraint fails"));
        assert!(run(&db, "DELETE FROM p WHERE id = 1").unwrap_err().contains("foreign key constraint fails"));
        run(&db, "INSERT INTO c (p, up, v) VALUES (8, 1, 'x9')").unwrap();
        assert_eq!(r("SELECT MAX(id) FROM c"), vec!["9"], "the AUTO_INCREMENT counter moved");
        let e = run(&db, "INSERT INTO c (p, v) VALUES (1, 'x9')");
        assert!(e.as_ref().is_err_and(|e| e.contains("Duplicate entry 'x9'")), "{:?}", e);
        // The old id goes to the sweep.
        assert_ne!(Catalog::load(&db).unwrap().get("app.c").unwrap().id, old_id);
        while crate::ddl::sweep(&db).1.affected > 0 {
            let (b, _) = crate::ddl::sweep(&db);
            db.apply(&b);
        }
        let (b, _) = crate::ddl::sweep(&db);
        db.apply(&b);
        assert!(db.0.borrow().keys().all(|k| k[..4] != old_id.to_be_bytes()), "old rows cleared");

        // (c) a failure halfway: a duplicate in the fourth chunk.
        run(&db, "UPDATE c SET v = 'x1' WHERE id = 9").unwrap_err();
        run(&db, "CREATE TABLE d (id INT PRIMARY KEY, k INT)").unwrap();
        run(&db, "INSERT INTO d VALUES (1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (6, 6), (7, 7), (8, 8), (9, 9), (10, 1)").unwrap();
        let did = Catalog::load(&db).unwrap().get("app.d").unwrap().id;
        let e = run(&db, "ALTER TABLE d ADD UNIQUE KEY k (k)").unwrap_err();
        assert_eq!(e, "Duplicate entry '1' for key 'd.k'");
        assert_eq!(Catalog::load(&db).unwrap().get("app.d").unwrap().id, did, "the old table stays");
        assert_eq!(r("SELECT COUNT(*), SUM(k) FROM d"), vec!["10,46"]);
        assert!(crate::alter::copying(&db).is_empty());
        run(&db, "INSERT INTO d VALUES (11, 1)").unwrap();
        loop {
            let (b, o) = crate::ddl::sweep(&db);
            db.apply(&b);
            if o.affected == 0 {
                break;
            }
        }
        assert!(db.0.borrow().keys().all(|k| k[..4] != (did + 1).to_be_bytes() && k[..4] != (did + 2).to_be_bytes()), "the copy is swept");
        // A child that would lose its parent, found after the copy.
        assert!(run(&db, "ALTER TABLE p MODIFY name VARCHAR(10) COLLATE utf8mb4_bin").is_ok());
        run(&db, "CREATE TABLE pk (k VARCHAR(5) PRIMARY KEY)").unwrap();
        run(&db, "INSERT INTO pk VALUES ('a'), ('b'), ('c'), ('d'), ('e'), ('f'), ('g')").unwrap();
        run(&db, "CREATE TABLE ck (id INT PRIMARY KEY, k VARCHAR(5), FOREIGN KEY (k) REFERENCES pk (k))").unwrap();
        run(&db, "INSERT INTO ck VALUES (1, 'b'), (2, 'c'), (3, 'd'), (4, 'e'), (5, 'G')").unwrap();
        // (A key's two sides of another collation: MySQL's 3780, P239.)
        let e = run(&db, "ALTER TABLE pk MODIFY k VARCHAR(5) COLLATE utf8mb4_bin").unwrap_err();
        assert!(e.ends_with("in foreign key constraint 'ck_ibfk_1' are incompatible."), "{}", e);
        assert_eq!(r("SELECT COUNT(*) FROM ck JOIN pk USING (k)"), vec!["5"], "pk as it was");

        // (e) a small table: one entry, no copy.
        run(&db, "CREATE TABLE s (id INT PRIMARY KEY)").unwrap();
        run(&db, "INSERT INTO s VALUES (1), (2), (3)").unwrap();
        assert_eq!(start("ALTER TABLE s ADD COLUMN x INT DEFAULT 7").note, Some(crate::bycopy::records(0)));
        assert_eq!(r("SELECT SUM(x) FROM s"), vec!["21"]);
        // Off (no server running the steps): one entry, whatever the size.
        crate::alter::TEST_CHUNK_ROWS.with(|c| c.set(0));
        let stmt = crate::parse_script("ALTER TABLE d ADD COLUMN z INT").unwrap().remove(0).stmt;
        let (b, o) = execute(&stmt, "", &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &Session { database: "app".into(), ..Default::default() }).unwrap();
        assert_eq!(o.note, Some(crate::bycopy::records(0)));
        db.apply(&b);
        assert_eq!(r("SELECT COUNT(z), COUNT(*) FROM d"), vec!["0,11"]);
    }

    #[test]
    fn alter_state_round_trip() {
        crate::alter::tests_round_trip();
    }

    /// The parallel path (prepare on threads, commit in order) gives the same
    /// batch, outcome and error as the serial path, statement by statement.
    #[test]
    fn a_bit_takes_bits_numbers_and_bytes() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE b (id INT PRIMARY KEY, b BIT(16))");
        // As MySQL 8.0: a text is its bytes, also the digits of one.
        db.ok("INSERT INTO b VALUES (1,'1'),(2,_binary '21'),(3,21),(4,x'15'),(5,b'101'),(6,''),(8,b'1111111100000001')");
        db.ok("UPDATE b SET b = '7' WHERE id = 6");
        assert_eq!(db.q("SELECT id, b + 0 FROM b ORDER BY id"), "1|49, 2|12849, 3|21, 4|21, 5|5, 6|55, 8|65281");
        assert!(db.err("INSERT INTO b VALUES (9, 'abc')").contains("Data too long for column 'b'"));
        assert!(crate::parse_script("SELECT b'12'").is_err());
    }

    #[test]
    fn small_batch_fits_its_encoded_size_and_keeps_catalog_keys_visible() {
        let mut b = Batch::default();
        b.put(prefix(7, 0), vec![1; 384]);
        b.del(prefix(7, 1));
        assert!(!b.touches_catalog() && !b.touches_accounts() && b.moved_tables().is_empty());
        let bytes = b.encode();
        assert_eq!(bytes.len(), b.encoded_len());
        assert_eq!(bytes.capacity(), bytes.len());
        assert_eq!(Batch::decode(&bytes).unwrap().changes, b.changes);

        b.del(catalog_table_key("nadb_system.users"));
        b.del(crate::views::view_key("app.v"));
        assert!(b.touches_catalog() && b.touches_accounts());
        assert_eq!(b.moved_tables(), ["nadb_system.users", "app.v"]);
    }

    #[test]
    fn counters_are_not_catalog_changes() {
        let mut b = Batch::default();
        b.put(catalog_autoinc_key(7), 5u64.to_le_bytes().to_vec());
        b.put(prefix(7, 0), vec![1]);
        assert!(!b.touches_catalog());
        b.put(catalog_table_key("app.t"), vec![1]);
        assert!(b.touches_catalog() && !b.touches_accounts());
        b.put(catalog_table_key("nadb_system.users"), vec![1]);
        assert!(b.touches_accounts());
    }

    /// Skipped duplicates count against the slice budget (review probe), and
    /// a zero budget still finishes, one row per slice, with the same result.
    #[test]
    fn ignored_rows_yield_and_zero_budget_finishes() {
        let m = Mem::default();
        run(&m, "CREATE TABLE app.t(id INT, PRIMARY KEY(id))").unwrap();
        run(&m, "INSERT INTO t VALUES (1)").unwrap();
        let cat = Catalog::load(&m).unwrap();
        let sql = format!("INSERT IGNORE INTO t VALUES {},(2)", vec!["(1)"; 4096].join(","));
        let Stmt::Insert(ins) = crate::parse_script(&sql).unwrap().remove(0).stmt else { panic!() };
        let p = prepare_insert(&ins, &cat, &Session { database: "app".into(), ..Default::default() }, "2026-01-01 00:00:00", 4, 7).unwrap().unwrap();
        let mut c = Committing::new(p);
        let mut b = Batch::default();
        assert!(!commit_step(&ins, &mut c, &cat, &m, &mut b, std::time::Duration::ZERO).unwrap(), "ignored rows must still yield");
        let mut slices = 1;
        while !commit_step(&ins, &mut c, &cat, &m, &mut b, std::time::Duration::ZERO).unwrap() {
            slices += 1;
        }
        // 4097 rows, one per slice: 4096 slices yield, the last one finishes.
        assert_eq!(slices, 4096, "one row per zero-budget slice");
        assert_eq!(c.outcome().affected, 1, "only (2) is new");
    }

    #[test]
    fn parallel_prepare_matches_serial() {
        let ddl = "CREATE TABLE app.m (
  `id` int unsigned NOT NULL AUTO_INCREMENT,
  `sn` varchar(20) NOT NULL,
  `ts` datetime NOT NULL,
  `v` float DEFAULT NULL,
  `d` decimal(8,2) NOT NULL DEFAULT '0.00',
  `tag` enum('a','b') DEFAULT 'a',
  `made` timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP,
  `day` date GENERATED ALWAYS AS (cast(`ts` as date)) STORED,
  PRIMARY KEY (`id`),
  UNIQUE KEY `u_sn_ts` (`sn`,`ts`),
  KEY `k_ts` (`ts`)
)";
        let mut rng = 7u64;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut stmts: Vec<String> = Vec::new();
        for round in 0..40 {
            let n = 1 + (next() % 900) as usize;
            let verb = match round % 7 {
                5 => "INSERT IGNORE",
                6 => "REPLACE",
                _ => "INSERT",
            };
            let rows: Vec<String> = (0..n)
                .map(|_| {
                    let id = 1 + next() % 3000;
                    let sn = format!("S{}", next() % 40);
                    let ts = format!("2026-0{}-1{} 1{}:00:0{}", 1 + next() % 9, next() % 10, next() % 10, next() % 10);
                    let v = if next() % 5 == 0 { "NULL".to_string() } else { format!("{}.{}", next() % 500, next() % 10) };
                    let d = if next() % 4 == 0 { "DEFAULT".to_string() } else { format!("-{}.5", next() % 999) };
                    format!("({},'{}','{}',{},{})", id, sn, ts, v, d)
                })
                .collect();
            stmts.push(format!("{} INTO m (id,sn,ts,v,d) VALUES {}", verb, rows.join(",")));
            // Ids in order past the others (looked up together), some
            // already there.
            if round % 4 == 3 {
                let from = 2990 + round as u64 * 50;
                let rows: Vec<String> = (0..1 + next() % 120).map(|i| format!("({},'Q{}','2026-01-01 00:00:0{}',1,2)", from + i, (round * 1000) as u64 + i, i % 10)).collect();
                stmts.push(format!("{} INTO m (id,sn,ts,v,d) VALUES {}", verb, rows.join(",")));
            }
        }
        // A row without an id needs the serial path (the counter decides it).
        stmts.push("INSERT INTO m (sn,ts,v,d) VALUES ('Z1','2026-01-01 00:00:00',1,2)".into());
        // A table without a primary key: the same hidden ids both ways.
        let many: Vec<String> = (0..600).map(|i| format!("({}, 'k{}')", i % 7, i % 3)).collect();
        stmts.push(format!("INSERT INTO nk VALUES {}", many.join(",")));
        let (a, b) = (Mem::default(), Mem::default());
        run(&a, ddl).unwrap();
        run(&b, ddl).unwrap();
        run(&a, "CREATE TABLE nk (a INT, b VARCHAR(5), KEY (b))").unwrap();
        run(&b, "CREATE TABLE nk (a INT, b VARCHAR(5), KEY (b))").unwrap();
        let s = Session { database: "app".into(), ..Default::default() };
        let (mut same_err, mut parallel) = (0, 0);
        for sql in &stmts {
            let stmt = crate::parse_script(sql).unwrap().remove(0).stmt;
            let Stmt::Insert(ins) = &stmt else { unreachable!() };
            let cat = Catalog::load(&a).unwrap();
            let mut ctx = Ctx::new(1_798_329_600_000_000, 42);
            ctx.row_salt = Some(7);
            let serial = execute(&stmt, sql, &cat, &a, &mut ctx, &s);
            let par = match prepare_insert(ins, &cat, &s, &ctx.now, 4, 7) {
                Ok(Some(p)) => {
                    parallel += 1;
                    let mut batch = Batch::default();
                    commit_prepared(ins, p, &cat, &b, &mut batch).map(|o| (batch, Outcome { note: insert_note(ins, ins.rows.len(), &o), ..o }))
                }
                Ok(None) => {
                    let mut ctx = Ctx::new(1_798_329_600_000_000, 42);
                    ctx.row_salt = Some(7);
                    execute(&stmt, sql, &cat, &b, &mut ctx, &s)
                }
                Err(e) => Err(e),
            };
            match (serial, par) {
                (Ok((sb, so)), Ok((pb, po))) => {
                    assert_eq!(sb.changes, pb.changes, "batch differs for {}", &sql[..60.min(sql.len())]);
                    assert_eq!(so, po);
                    a.apply(&sb);
                    b.apply(&pb);
                }
                (Err(se), Err(pe)) => {
                    assert_eq!(se, pe);
                    same_err += 1;
                }
                (x, y) => panic!("paths disagree: serial {:?} parallel {:?}", x.map(|v| v.1), y.map(|v| v.1)),
            }
        }
        assert_eq!(*a.0.borrow(), *b.0.borrow());
        assert!(parallel >= 30, "only {} statements took the parallel path", parallel);
        let Stmt::Insert(ins) = crate::parse_script(stmts.last().unwrap()).unwrap().remove(0).stmt else { unreachable!() };
        assert!(prepare_insert(&ins, &Catalog::load(&a).unwrap(), &s, "2026-01-01 00:00:00", 4, 7).unwrap().is_some(), "a keyless table's rows take the parallel path");
        assert!(same_err >= 1, "no duplicate-key errors were compared");
        let (answered, wide) = MANY.get();
        assert!(answered >= 3 && wide >= 3, "keys looked up together {} times, given up {} times", answered, wide);
    }

    /// Measured on MySQL 8.0.45: applications read the key out of the text.
    #[test]
    fn duplicate_entries_are_told_as_mysql_does() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE du (id INT PRIMARY KEY, v VARCHAR(200), b VARBINARY(20), f DOUBLE, s FLOAT, i BIT(9), t TEXT, z BINARY(6), n INT, UNIQUE uv (v), UNIQUE ub (b), UNIQUE uf (f), UNIQUE us (s), UNIQUE ui (i), UNIQUE ut (t(4)), UNIQUE uz (z), UNIQUE un (n, b), UNIQUE ux ((n + 1)))");
        d.ok("INSERT INTO du VALUES (1, 'Abc', x'00ff41', 1.5e20, 1.1, 5, 'some text', 'abc', 5), (2, CONCAT('a', REPEAT('é', 50)), NULL, 7.5e-9, NULL, NULL, NULL, NULL, NULL), (3, '😀x', NULL, NULL, NULL, NULL, NULL, NULL, NULL)");
        for (cols, vals, value, key) in [
            ("v", "'abc'", "abc", "uv"),
            ("v", "CONCAT('A', REPEAT('é', 50))", "Aééééééééééééééééééééééééééééééé", "uv"),
            ("v", "'😀x'", "?x", "uv"),
            ("b", "x'00ff41'", "\\x00\\xFFA", "ub"),
            ("f", "1.5e20", "1.5e20", "uf"),
            ("f", "7.5e-9", "7.5e-9", "uf"),
            ("s", "1.1", "1.1", "us"),
            ("i", "5", "\\x00\\x05", "ui"),
            ("t", "'SOMEthing'", "SOME", "ut"),
            ("z", "'abc'", "abc", "uz"),
            ("n", "5", "6", "ux"),
        ] {
            assert_eq!(d.err(&format!("INSERT INTO du (id, {}) VALUES (9, {})", cols, vals)), format!("Duplicate entry '{}' for key 'du.{}'", value, key));
        }
        assert_eq!(d.err("UPDATE du SET id = 1 WHERE id = 3"), "Duplicate entry '1' for key 'du.PRIMARY'");
        d.ok("CREATE TABLE two (a INT, b INT)");
        d.ok("INSERT INTO two VALUES (1, 2), (1, 2)");
        assert_eq!(d.err("ALTER TABLE two ADD UNIQUE k (a, b)"), "Duplicate entry '1-2' for key 'two.k'");
        assert_eq!(d.err("ALTER TABLE two ADD PRIMARY KEY (b)"), "Duplicate entry '2' for key 'two.PRIMARY'");
    }

    /// Unique keys are looked at in MySQL's order, not as written.
    #[test]
    fn the_row_a_key_meets_first() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE o (id INT PRIMARY KEY, a VARCHAR(20), c INT, UNIQUE ka (a(2)), UNIQUE kc (c), b INT NOT NULL UNIQUE, KEY n (c), e INT UNIQUE)");
        assert_eq!(d.cat().get("app.o").unwrap().indexes.iter().map(|i| (i.name.clone(), i.id)).collect::<Vec<_>>(), [("b".into(), 4), ("kc".into(), 2), ("e".into(), 5), ("ka".into(), 1), ("n".into(), 3)]);
        d.ok("INSERT INTO o VALUES (1,'abc',1,1,1),(2,'xyz',2,2,2),(3,'def',3,3,3)");
        d.ok("INSERT INTO o VALUES (4,'abc',3,2,1) ON DUPLICATE KEY UPDATE a = 'hit'");
        assert_eq!(d.q("SELECT id FROM o WHERE a = 'hit'"), "2");
        assert_eq!(d.err("INSERT INTO o VALUES (4,'abc',3,9,1)"), "Duplicate entry '3' for key 'o.kc'");
        assert_eq!(d.err("INSERT INTO o VALUES (4,'abc',9,9,1)"), "Duplicate entry '1' for key 'o.e'");
    }

    #[test]
    fn create_insert_constraints() {
        let db = Mem::default();
        run(&db, "CREATE TABLE `users` (
  `id` int unsigned NOT NULL AUTO_INCREMENT,
  `uid` char(36) NOT NULL DEFAULT (uuid()),
  `email` varchar(100) COLLATE utf8mb4_unicode_ci NOT NULL,
  `sn` varchar(20) DEFAULT NULL,
  `sn_hash` int unsigned GENERATED ALWAYS AS (crc32(`sn`)) VIRTUAL,
  `created_at` timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY (`id`),
  UNIQUE KEY `uq_email` (`email`),
  KEY `idx_sn` (`sn_hash`)
) ENGINE=InnoDB AUTO_INCREMENT=100 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci").unwrap();
        let o = run(&db, "INSERT INTO users (email, sn) VALUES ('Bob@x.com','ABC'),('amy@x.com',NULL)").unwrap();
        assert_eq!(o, Outcome { affected: 2, last_insert_id: 100, insert_id: 101, note: Some("Records: 2  Duplicates: 0  Warnings: 0".into()), ..Default::default() });
        // A column of the SELECT is not the target's column of that name.
        for (sql, want) in [
            ("INSERT INTO users (email, sn) SELECT u.email, u.sn FROM users u ON DUPLICATE KEY UPDATE sn = u.nn", "Unknown column 'u.nn'"),
            ("INSERT INTO users (email) VALUES ('bob@x.com') ON DUPLICATE KEY UPDATE sn = t.sn", "Unknown column 't.sn'"),
        ] {
            assert!(run(&db, sql).unwrap_err().contains(want), "{}", sql);
        }
        let e = run(&db, "INSERT INTO users (email) VALUES ('bob@X.COM')").unwrap_err();
        assert!(e.contains("Duplicate entry") && e.contains("uq_email"), "{}", e);
        run(&db, "INSERT IGNORE INTO users (email) VALUES ('BOB@x.com'),('cat@x.com')").unwrap();
        let e = run(&db, "INSERT INTO users (id, email) VALUES (100, NULL)").unwrap_err();
        assert!(e.contains("cannot be null"), "{}", e);
        let cat = Catalog::load(&db).unwrap();
        let t = cat.get("app.users").unwrap();
        assert_eq!(count_rows(t, &db), 3);
        // Row contents: generated hash, defaults decided once.
        let rows = db.scan(&prefix(t.id, 0), &prefix(t.id, 1), 10);
        let first = row_decode(&rows[0].1, t.columns.len()).unwrap();
        assert_eq!(first[0], Value::UInt(100));
        assert_eq!(first[4], Value::UInt(crate::eval::crc32(b"ABC") as u64));
        assert_eq!(first[5], Value::Text("2026-12-27 00:00:00".into()));
        assert!(matches!(&first[1], Value::Text(u) if u.len() == 36));
        run(&db, "DROP TABLE IF EXISTS `users`").unwrap();
        // (Its rows are cleared after it, by the Peacekeeper: ddl::sweep, in
        // steps of at most 5 ms each, again until it is done. One step alone
        // left 8 keys on a loaded machine: the test, not the sweep.)
        for _ in 0..1_000 {
            let (b, _) = crate::ddl::sweep(&db);
            if b.changes.is_empty() {
                break;
            }
            b.changes.into_iter().for_each(|(k, v)| {
                match v {
                    Some(v) => db.0.borrow_mut().insert(k, v),
                    None => db.0.borrow_mut().remove(&k),
                };
            });
        }
        assert_eq!(db.0.borrow().keys().filter(|k| k[..4] == t.id.to_be_bytes()).count(), 0);
    }

    fn rows(db: &Mem, sql: &str) -> Vec<Vec<String>> {
        let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!("{}", sql) };
        let rs = crate::query::select(&sel, &Catalog::load(db).unwrap(), db, &mut Ctx::new(0, 1), &Session { database: "app".into(), ..Default::default() }).unwrap();
        rs.rows.into_iter().map(|r| r.into_iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect()).collect()
    }

    /// ROADMAP M3.1: INSERT ... SELECT and the VALUES ... AS new row alias.
    #[test]
    fn insert_select_and_row_alias() {
        let db = Mem::default();
        run(&db, "CREATE TABLE a (id INT PRIMARY KEY, v INT, t VARCHAR(10))").unwrap();
        run(&db, "INSERT INTO a VALUES (1,10,'x'),(2,20,'y'),(3,30,NULL)").unwrap();
        run(&db, "CREATE TABLE b (id INT PRIMARY KEY AUTO_INCREMENT, v INT, t VARCHAR(10) DEFAULT 'd', f DOUBLE, bin VARBINARY(4))").unwrap();
        assert_eq!(run(&db, "INSERT INTO b (id, v, t) SELECT id, v * 2, t FROM a").unwrap().affected, 3);
        // Columns left out get their defaults; AUTO_INCREMENT goes on from the copied ids.
        let o = run(&db, "INSERT INTO b (v) SELECT v FROM a WHERE v > 10").unwrap();
        assert_eq!((o.affected, o.last_insert_id), (2, 4));
        // Explicit ids: the packet's id is the last row's, LAST_INSERT_ID() is not set.
        run(&db, "CREATE TABLE ids (id INT PRIMARY KEY AUTO_INCREMENT, v INT)").unwrap();
        let o = run(&db, "INSERT INTO ids (id, v) SELECT 11, 1 UNION ALL SELECT 12, 2").unwrap();
        assert_eq!((o.last_insert_id, o.insert_id), (0, 12));
        assert_eq!(rows(&db, "SELECT id, v, t FROM b ORDER BY id"), [["1", "20", "x"], ["2", "40", "y"], ["3", "60", "NULL"], ["4", "20", "d"], ["5", "30", "d"]].iter().map(|r| r.iter().map(|s| s.to_string()).collect::<Vec<_>>()).collect::<Vec<_>>());
        // Values cross exactly: a double, bytes, a decimal into text.
        run(&db, "INSERT INTO b (id, f, bin, t) SELECT 9, 0.1 + 0.2, UNHEX('00ff'), 1.50").unwrap();
        assert_eq!(rows(&db, "SELECT f = 0.1 + 0.2, HEX(bin), t FROM b WHERE id = 9"), vec![vec!["1".to_string(), "00FF".into(), "1.50".into()]]);
        // Into itself: the query reads what was there before (MySQL too).
        assert_eq!(run(&db, "INSERT INTO a SELECT id + 100, v, t FROM a").unwrap().affected, 3);
        assert_eq!(rows(&db, "SELECT COUNT(*) FROM a"), vec![vec!["6".to_string()]]);
        assert!(run(&db, "INSERT INTO a SELECT * FROM a").unwrap_err().contains("Duplicate entry"));
        assert_eq!(run(&db, "INSERT IGNORE INTO a SELECT * FROM a").unwrap().affected, 0);
        // A parenthesized query, a union, ON DUPLICATE KEY after the query.
        run(&db, "INSERT INTO b (id, v) (SELECT id, 0 FROM a WHERE id < 3) ON DUPLICATE KEY UPDATE v = VALUES(v) + 1").unwrap();
        assert_eq!(rows(&db, "SELECT v FROM b WHERE id IN (1, 2) ORDER BY id"), vec![vec!["1".to_string()], vec!["1".to_string()]]);
        assert_eq!(run(&db, "INSERT INTO b (v) SELECT 7 UNION ALL SELECT 8").unwrap().affected, 2);
        assert!(run(&db, "INSERT INTO b (v) SELECT v, v FROM a").is_err());
        // AS new: by name, by a column list, unqualified list names.
        run(&db, "INSERT INTO a VALUES (1, 99, 'n') AS new ON DUPLICATE KEY UPDATE v = new.v, t = new.t").unwrap();
        run(&db, "INSERT INTO a VALUES (2, 77, 'm') AS n (i, vv, tt) ON DUPLICATE KEY UPDATE v = vv + n.vv").unwrap();
        run(&db, "INSERT INTO a (id, v) VALUES (3, 5) AS n (i, vv) ON DUPLICATE KEY UPDATE v = vv + v").unwrap();
        assert_eq!(rows(&db, "SELECT id, v, t FROM a WHERE id < 4 ORDER BY id"), [["1", "99", "n"], ["2", "154", "y"], ["3", "35", "NULL"]].iter().map(|r| r.iter().map(|s| s.to_string()).collect::<Vec<_>>()).collect::<Vec<_>>());
        assert!(run(&db, "INSERT INTO a VALUES (1, 1, 'q') AS n (i, vv) ON DUPLICATE KEY UPDATE v = n.nope").is_err());
        // Review of b00aae3: a bare name of both the table and the alias is
        // ambiguous (MySQL 1052), and nothing is written.
        let e = run(&db, "INSERT INTO a VALUES (1, 7, 'q') AS new ON DUPLICATE KEY UPDATE v = v + new.v").unwrap_err();
        assert!(e.contains("Column 'v' in field list is ambiguous"), "{}", e);
        let e = run(&db, "INSERT INTO a VALUES (1, 7, 'q') AS n (id, x, y) ON DUPLICATE KEY UPDATE v = id").unwrap_err();
        assert!(e.contains("ambiguous"), "{}", e);
        // Review of b00aae3: a bad alias list, or the table's own name, is refused.
        run(&db, "CREATE TABLE am (id INT PRIMARY KEY, v INT)").unwrap();
        run(&db, "INSERT INTO am VALUES (1, 10)").unwrap();
        for (sql, want) in [
            ("INSERT INTO am (id, v) VALUES (1, 7) AS new (only) ON DUPLICATE KEY UPDATE v = new.only", "different column counts"),
            ("INSERT INTO am (id, v) VALUES (1, 7) AS new (ni, nv, nx) ON DUPLICATE KEY UPDATE v = new.nv", "different column counts"),
            ("INSERT INTO am (id, v) VALUES (1, 7) AS new (ni, ni) ON DUPLICATE KEY UPDATE v = new.ni", "Duplicate column name 'ni'"),
            ("INSERT INTO am (id, v) VALUES (1, 7) AS am ON DUPLICATE KEY UPDATE v = am.v", "Not unique table/alias"),
        ] {
            let e = run(&db, sql).unwrap_err();
            assert!(e.contains(want), "{}: {}", sql, e);
        }
        run(&db, "INSERT INTO am (id, v) VALUES (1, 7) AS new (ni, nv) ON DUPLICATE KEY UPDATE v = ni + nv").unwrap();
        assert_eq!(rows(&db, "SELECT v FROM am"), vec![vec!["8".to_string()]]);
        // A qualified old value is no alias name.
        run(&db, "INSERT INTO a VALUES (1, 7, 'q') AS new ON DUPLICATE KEY UPDATE v = a.v + new.v").unwrap();
        assert_eq!(rows(&db, "SELECT v FROM a WHERE id = 1"), vec![vec!["106".to_string()]]);
    }

    #[test]
    fn create_table_select_duplicates() {
        let db = Mem::default();
        run(&db, "CREATE TABLE src (id INT, v INT)").unwrap();
        run(&db, "INSERT INTO src VALUES (1,10), (1,20), (2,30)").unwrap();
        let ig = run(&db, "CREATE TABLE ig (PRIMARY KEY(id)) IGNORE AS SELECT * FROM src ORDER BY v").unwrap();
        assert_eq!(ig.affected, 2);
        // The MySQL port numbers this warning from its text (1062).
        assert_eq!((ig.warned.n, ig.warned.errors), (1, 0));
        assert_eq!(ig.warned.list, [crate::warn::Warning {
            level: crate::warn::Level::Warning,
            code: 0,
            text: "Duplicate entry '1' for key 'ig.PRIMARY'".into(),
        }]);
        assert_eq!(rows(&db, "SELECT v FROM ig ORDER BY id"), [["10"], ["30"]]);
        let rep = run(&db, "CREATE TABLE rep (PRIMARY KEY(id)) REPLACE SELECT * FROM src ORDER BY v").unwrap();
        assert_eq!(rep.affected, 4);
        assert_eq!(rep.warned.n, 0);
        assert_eq!(rows(&db, "SELECT v FROM rep ORDER BY id"), [["20"], ["30"]]);
        assert!(run(&db, "CREATE TABLE plain (PRIMARY KEY(id)) AS SELECT * FROM src").is_err());
        assert!(Catalog::load(&db).unwrap().get("app.plain").is_none());
    }

    /// ROADMAP M3.1: CREATE TABLE ... [AS] SELECT.
    #[test]
    fn create_table_as_select() {
        let db = Mem::default();
        run(&db, "CREATE TABLE a (id INT PRIMARY KEY AUTO_INCREMENT, v INT NOT NULL, t VARCHAR(10) COLLATE utf8mb4_bin, e ENUM('x','y'), st SET('p','q'), d DECIMAL(8,2))").unwrap();
        run(&db, "INSERT INTO a (v, t, e, st, d) VALUES (10, 'A', 'x', 'p,q', 1.5), (20, 'b', 'y', '', 2.25)").unwrap();
        // Without a primary key, as MySQL (M5.3).
        assert_eq!(run(&db, "CREATE TABLE c0 AS SELECT * FROM a").unwrap().affected, 2);
        assert_eq!(rows(&db, "SELECT * FROM c0 ORDER BY id").len(), 2);
        assert!(Catalog::load(&db).unwrap().get("app.c0").unwrap().hidden_key());
        assert_eq!(run(&db, "CREATE TABLE c (PRIMARY KEY (id)) AS SELECT * FROM a").unwrap().affected, 2);
        let cat = Catalog::load(&db).unwrap();
        let c = cat.get("app.c").unwrap();
        let kinds: Vec<String> = c.columns.iter().map(|c| ddl_type(&c.kind)).collect();
        assert_eq!(kinds, ["int", "int", "varchar(10) COLLATE utf8mb4_bin", "enum('x','y') COLLATE utf8mb4_0900_ai_ci", "set('p','q') COLLATE utf8mb4_0900_ai_ci", "decimal(8,2)"]);
        // The binary collation came across: 'a' is not 'A'.
        assert_eq!(rows(&db, "SELECT COUNT(*) FROM c WHERE t = 'a'"), vec![vec!["0".to_string()]]);
        assert_eq!(rows(&db, "SELECT st, d FROM c WHERE id = 1"), vec![vec!["p,q".to_string(), "1.50".into()]]);
        // Columns defined first, then the query's; the rows go in by name.
        run(&db, "CREATE TABLE e (id INT PRIMARY KEY, extra INT DEFAULT 7) SELECT id, v FROM a").unwrap();
        assert_eq!(rows(&db, "SELECT * FROM e ORDER BY id"), [["1", "7", "10"], ["2", "7", "20"]].iter().map(|r| r.iter().map(|s| s.to_string()).collect::<Vec<_>>()).collect::<Vec<_>>());
        // Computed columns get wide types (no later value is refused).
        run(&db, "CREATE TABLE d (PRIMARY KEY (id)) SELECT id, CONCAT(t, '!') AS s, v * 2 AS dbl, 0.1e0 AS f, UNHEX('ff') AS b FROM a").unwrap();
        run(&db, "INSERT INTO d VALUES (3, REPEAT('z', 500), 1, 1, UNHEX(REPEAT('ab', 300)))").unwrap();
        // Review of 04c0a29: a computed column of no rows still takes text.
        run(&db, "CREATE TABLE empty (PRIMARY KEY (id)) AS SELECT id, CONCAT(t, '!') AS x FROM a WHERE id < 0").unwrap();
        run(&db, "INSERT INTO empty VALUES (2, 'long')").unwrap();
        run(&db, "CREATE TABLE mix (PRIMARY KEY (id)) AS SELECT 1 AS id, X'FF' AS x UNION ALL SELECT 2, 'a'").unwrap();
        assert_eq!(rows(&db, "SELECT HEX(x) FROM mix ORDER BY id"), vec![vec!["FF".to_string()], vec!["61".to_string()]]);
        // An empty result still makes the table; options after the body.
        run(&db, "CREATE TABLE h (PRIMARY KEY (id)) ENGINE=InnoDB AS SELECT * FROM a WHERE 1 = 0").unwrap();
        assert_eq!(Catalog::load(&db).unwrap().get("app.h").unwrap().columns.len(), 6);
        // One batch: a row that fails leaves no table (as MySQL 8).
        assert!(run(&db, "CREATE TABLE g (id INT PRIMARY KEY) AS SELECT 1 AS id UNION ALL SELECT 1").unwrap_err().contains("Duplicate"));
        assert!(Catalog::load(&db).unwrap().get("app.g").is_none());
        assert!(run(&db, "CREATE TABLE f (PRIMARY KEY (id)) AS SELECT id, id FROM a").unwrap_err().contains("Duplicate column name"));
        assert!(run(&db, "CREATE TABLE e AS SELECT 1").unwrap_err().contains("already exists"));
        assert!(run(&db, "CREATE TABLE IF NOT EXISTS e AS SELECT 1").unwrap().note.is_some());
        assert!(crate::parse_script("CREATE TABLE k ENGINE=InnoDB").is_err());
    }

    /// ROADMAP M3.5: TRUNCATE, RENAME TABLE, DROP DATABASE, ALTER ... SET/DROP DEFAULT.
    #[test]
    fn truncate_rename_drop_database_defaults() {
        let db = Mem::default();
        let sql_of = |n: &str| Catalog::load(&db).unwrap().create_sql.get(n).cloned().unwrap_or_default();
        // TRUNCATE: rows and index entries go, the counter starts again.
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY AUTO_INCREMENT, u VARCHAR(5) UNIQUE)").unwrap();
        run(&db, "INSERT INTO t (u) VALUES ('a'), ('b')").unwrap();
        assert_eq!(run(&db, "TRUNCATE TABLE t").unwrap().affected, 0);
        assert!(rows(&db, "SELECT * FROM t").is_empty());
        let o = run(&db, "INSERT INTO t (u) VALUES ('a')").unwrap();
        assert_eq!(o.last_insert_id, 1);
        run(&db, "CREATE TABLE s (id INT PRIMARY KEY AUTO_INCREMENT) AUTO_INCREMENT = 100").unwrap();
        run(&db, "INSERT INTO s (id) VALUES (NULL), (NULL)").unwrap();
        run(&db, "TRUNCATE s").unwrap();
        assert_eq!(run(&db, "INSERT INTO s (id) VALUES (NULL)").unwrap().last_insert_id, 1);
        // A parent of another table's foreign key is not truncated; its child is.
        run(&db, "CREATE TABLE p (id INT PRIMARY KEY)").unwrap();
        run(&db, "CREATE TABLE c (id INT PRIMARY KEY, pid INT, FOREIGN KEY (pid) REFERENCES p (id))").unwrap();
        run(&db, "INSERT INTO p VALUES (1), (2)").unwrap();
        run(&db, "INSERT INTO c VALUES (10, 1)").unwrap();
        assert!(run(&db, "TRUNCATE p").unwrap_err().starts_with("Cannot truncate a table referenced in a foreign key constraint"));
        assert!(run(&db, "TRUNCATE nope").unwrap_err().contains("does not exist"));
        // RENAME: rows and counter stay; the old name is gone.
        run(&db, "RENAME TABLE t TO t2").unwrap();
        assert_eq!(rows(&db, "SELECT u FROM t2"), vec![vec!["a".to_string()]]);
        assert!(Catalog::load(&db).unwrap().get("app.t").is_none());
        assert!(sql_of("app.t2").starts_with("CREATE TABLE `t2`"), "{}", sql_of("app.t2"));
        assert_eq!(run(&db, "INSERT INTO t2 (u) VALUES ('b')").unwrap().last_insert_id, 2);
        assert!(run(&db, "RENAME TABLE t2 TO s").unwrap_err().contains("already exists"));
        assert!(run(&db, "RENAME TABLE nope TO x").unwrap_err().contains("does not exist"));
        // A swap through a third name, in one statement.
        run(&db, "RENAME TABLE t2 TO tmp, s TO t2, tmp TO s").unwrap();
        assert_eq!(rows(&db, "SELECT COUNT(*) FROM s"), vec![vec!["2".to_string()]]);
        assert_eq!(rows(&db, "SELECT COUNT(*) FROM t2"), vec![vec!["1".to_string()]]);
        // All or nothing: the second pair fails, the first is not kept.
        assert!(run(&db, "RENAME TABLE s TO s9, nope TO x").is_err());
        assert!(Catalog::load(&db).unwrap().get("app.s").is_some());
        // Foreign keys follow a renamed parent, and a renamed child keeps its parent.
        run(&db, "RENAME TABLE p TO p2").unwrap();
        assert!(sql_of("app.c").contains("REFERENCES `app`.`p2`"), "{}", sql_of("app.c"));
        assert!(run(&db, "INSERT INTO c VALUES (11, 3)").is_err());
        run(&db, "INSERT INTO c VALUES (11, 2)").unwrap();
        run(&db, "ALTER TABLE c RENAME TO c2").unwrap();
        assert!(run(&db, "DELETE FROM p2 WHERE id = 1").is_err());
        // To another database: unqualified parents become qualified.
        run(&db, "RENAME TABLE c2 TO other.c3").unwrap();
        assert!(sql_of("other.c3").contains("REFERENCES `app`.`p2`"), "{}", sql_of("other.c3"));
        assert!(run(&db, "INSERT INTO other.c3 VALUES (12, 7)").is_err());
        run(&db, "INSERT INTO other.c3 VALUES (12, 1)").unwrap();
        // DROP DATABASE: every table in it; a parent in it with a child elsewhere is kept.
        run(&db, "CREATE TABLE other.x (id INT PRIMARY KEY)").unwrap();
        run(&db, "INSERT INTO other.x VALUES (1)").unwrap();
        assert!(run(&db, "DROP DATABASE app").unwrap_err().contains("referenced by a foreign key"));
        assert_eq!(run(&db, "DROP DATABASE other").unwrap().affected, 2);
        assert!(Catalog::load(&db).unwrap().tables.keys().all(|n| n.starts_with("app.")));
        assert!(rows(&db, "SELECT * FROM app.p2").len() == 2);
        assert_eq!(run(&db, "DROP SCHEMA IF EXISTS none_here").unwrap().affected, 0);
        assert!(run(&db, "DROP DATABASE mysql").unwrap_err().starts_with("Access denied"));
        // Views: not truncated or renamed; dropped with their database.
        run(&db, "CREATE TABLE vdb.b (id INT PRIMARY KEY)").unwrap();
        run(&db, "CREATE VIEW vdb.v AS SELECT id FROM vdb.b").unwrap();
        assert!(run(&db, "TRUNCATE vdb.v").unwrap_err().contains("does not exist"));
        assert!(run(&db, "RENAME TABLE vdb.v TO vdb.w").unwrap_err().contains("view"));
        assert!(run(&db, "RENAME TABLE vdb.b TO vdb.v").unwrap_err().contains("already exists"));
        run(&db, "DROP DATABASE vdb").unwrap();
        assert!(Catalog::load(&db).unwrap().views.is_empty());
        // SET / DROP DEFAULT: only the clause changes; rows are not rewritten.
        run(&db, "CREATE TABLE d (id INT PRIMARY KEY, v INT NOT NULL DEFAULT 5 COMMENT 'v', w VARCHAR(10), z DATETIME DEFAULT CURRENT_TIMESTAMP)").unwrap();
        run(&db, "INSERT INTO d (id) VALUES (1)").unwrap();
        run(&db, "ALTER TABLE d ALTER v SET DEFAULT -7, ALTER COLUMN w SET DEFAULT 'x  y'").unwrap();
        run(&db, "INSERT INTO d (id) VALUES (2)").unwrap();
        assert_eq!(rows(&db, "SELECT v, w FROM d ORDER BY id"), vec![vec!["5".to_string(), "NULL".to_string()], vec!["-7".to_string(), "x  y".to_string()]]);
        assert!(sql_of("app.d").contains("DEFAULT -7 COMMENT 'v'"), "{}", sql_of("app.d"));
        run(&db, "ALTER TABLE d ALTER w SET DEFAULT (CONCAT('a', 'b')), ALTER z DROP DEFAULT").unwrap();
        assert!(run(&db, "INSERT INTO d (id) VALUES (3)").unwrap_err().contains("Field 'z' doesn't have a default value"));
        run(&db, "INSERT INTO d (id, z) VALUES (3, NULL)").unwrap();
        assert_eq!(rows(&db, "SELECT w, z FROM d WHERE id = 3"), vec![vec!["ab".to_string(), "NULL".to_string()]]);
        assert!(!sql_of("app.d").contains("CURRENT_TIMESTAMP"), "{}", sql_of("app.d"));
        run(&db, "ALTER TABLE d ALTER v DROP DEFAULT").unwrap();
        assert!(run(&db, "INSERT INTO d (id) VALUES (4)").is_err(), "NOT NULL without a default");
        // A NULLable column without a default refuses an omitted value too
        // (review of a9872a0: MySQL 1364), and a given value is fine.
        run(&db, "ALTER TABLE d ALTER w DROP DEFAULT").unwrap();
        assert!(sql_of("app.d").contains("/*!99999 NO DEFAULT */"), "{}", sql_of("app.d"));
        assert!(run(&db, "INSERT INTO d (id, v, z) VALUES (5, 1, NULL)").unwrap_err().contains("Field 'w' doesn't have a default value"));
        run(&db, "INSERT INTO d (id, v, w, z) VALUES (5, 1, NULL, NULL)").unwrap();
        run(&db, "ALTER TABLE d ALTER w SET DEFAULT 'back'").unwrap();
        assert!(sql_of("app.d").contains("`w` VARCHAR(10) DEFAULT 'back',"), "{}", sql_of("app.d"));
        run(&db, "INSERT INTO d (id, v, z) VALUES (6, 1, NULL)").unwrap();
        assert_eq!(rows(&db, "SELECT w FROM d WHERE id = 6"), vec![vec!["back".to_string()]]);
        assert!(run(&db, "ALTER TABLE d ALTER v SET DEFAULT 'abc'").is_err());
        assert!(run(&db, "ALTER TABLE d ALTER nope SET DEFAULT 1").unwrap_err().contains("Unknown column"));
    }

    /// ROADMAP M3.3: RIGHT [OUTER] JOIN, run as a LEFT JOIN turned round.
    #[test]
    fn right_join() {
        let db = Mem::default();
        run(&db, "CREATE TABLE a (id INT PRIMARY KEY, x VARCHAR(5))").unwrap();
        run(&db, "CREATE TABLE b (id INT PRIMARY KEY, aid INT)").unwrap();
        run(&db, "CREATE TABLE c (id INT PRIMARY KEY)").unwrap();
        run(&db, "INSERT INTO a VALUES (1, 'a1'), (2, 'a2')").unwrap();
        run(&db, "INSERT INTO b VALUES (10, 1), (11, 3)").unwrap();
        run(&db, "INSERT INTO c VALUES (10), (12)").unwrap();
        let r = |sql: &str| rows(&db, sql).into_iter().map(|r| r.join(",")).collect::<Vec<_>>();
        // `*` keeps the written order: a's columns, then b's.
        assert_eq!(r("SELECT * FROM a RIGHT JOIN b ON a.id = b.aid ORDER BY b.id"), vec!["1,a1,10,1", "NULL,NULL,11,3"]);
        assert_eq!(r("SELECT b.id, c.id FROM b RIGHT OUTER JOIN c ON b.id = c.id ORDER BY c.id"), vec!["10,10", "NULL,12"]);
        // All that stands left of it is its left side.
        assert_eq!(r("SELECT a.id, b.id, c.id FROM a JOIN b ON a.id = b.aid RIGHT JOIN c ON c.id = b.id ORDER BY c.id"), vec!["1,10,10", "NULL,NULL,12"]);
        assert_eq!(r("SELECT * FROM a JOIN b ON a.id = b.aid RIGHT JOIN c ON c.id = b.id ORDER BY c.id"), vec!["1,a1,10,1,10", "NULL,NULL,NULL,NULL,12"]);
        // And joins after it see its result.
        assert_eq!(r("SELECT a.x, b.id, c.id FROM a RIGHT JOIN b ON a.id = b.aid LEFT JOIN c ON c.id = b.id ORDER BY b.id"), vec!["a1,10,10", "NULL,11,NULL"]);
        // After a comma, only the last table is its left side.
        assert_eq!(r("SELECT COUNT(*) FROM c, a RIGHT JOIN b ON a.id = b.aid"), vec!["4"]);
        // USING: the shared column once, as the right side has it.
        assert_eq!(r("SELECT * FROM a RIGHT JOIN b USING (id) ORDER BY id"), vec!["10,1,NULL", "11,3,NULL"]);
        // In brackets too (review of 005f001: b's columns came first).
        assert_eq!(r("SELECT * FROM (a RIGHT JOIN b ON a.id = b.aid) ORDER BY b.id"), vec!["1,a1,10,1", "NULL,NULL,11,3"]);
        assert_eq!(r("SELECT * FROM (a RIGHT JOIN b ON a.id = b.aid) JOIN c ON c.id = b.id ORDER BY b.id"), vec!["1,a1,10,1,10"]);
        assert_eq!(r("SELECT * FROM (a RIGHT JOIN b ON a.id = b.aid) RIGHT JOIN c ON c.id = b.id ORDER BY c.id"), vec!["1,a1,10,1,10", "NULL,NULL,NULL,NULL,12"]);
        assert_eq!(r("SELECT * FROM c JOIN (a RIGHT JOIN b ON a.id = b.aid) ON c.id = b.id"), vec!["10,1,a1,10,1"]);
    }

    /// ROADMAP M3.3: REGEXP / RLIKE / NOT REGEXP and the REGEXP_ functions in SQL.
    #[test]
    fn regexp_in_sql() {
        let db = Mem::default();
        run(&db, "CREATE TABLE r (id INT PRIMARY KEY, t VARCHAR(20), b VARCHAR(20) COLLATE utf8mb4_bin)").unwrap();
        run(&db, "INSERT INTO r VALUES (1, 'Apple', 'Apple'), (2, 'banana', 'banana'), (3, NULL, NULL)").unwrap();
        let r = |sql: &str| rows(&db, sql).into_iter().map(|r| r.join(",")).collect::<Vec<_>>();
        assert_eq!(r("SELECT id FROM r WHERE t REGEXP '^a' ORDER BY id"), vec!["1"]);
        assert_eq!(r("SELECT id FROM r WHERE b REGEXP '^a' ORDER BY id"), Vec::<String>::new());
        assert_eq!(r("SELECT id FROM r WHERE t NOT REGEXP '^a' ORDER BY id"), vec!["2"]);
        assert_eq!(r("SELECT id FROM r WHERE t RLIKE 'an{1}a$' ORDER BY id"), vec!["2"]);
        assert_eq!(r("SELECT 'abc' REGEXP 'B', 'abc' REGEXP 'B' COLLATE utf8mb4_bin, 1 + 1 REGEXP '2'"), vec!["1,0,1"]);
        assert_eq!(r("SELECT REGEXP_REPLACE(t, '[aeiou]', '*') FROM r ORDER BY id"), vec!["*ppl*", "b*n*n*", "NULL"]);
        assert_eq!(r("SELECT REGEXP_SUBSTR('x12y345', '[0-9]+', 1, 2), REGEXP_INSTR('x12y345', '[0-9]+', 1, 2)"), vec!["345,5"]);
    }

    /// ROADMAP M3.3: EXCEPT and INTERSECT [ALL | DISTINCT], INTERSECT first.
    #[test]
    fn except_intersect() {
        let db = Mem::default();
        run(&db, "CREATE TABLE x (id INT PRIMARY KEY, v INT)").unwrap();
        run(&db, "CREATE TABLE y (id INT PRIMARY KEY, v INT)").unwrap();
        run(&db, "INSERT INTO x VALUES (1, 1), (2, 1), (3, 2), (4, 3)").unwrap();
        run(&db, "INSERT INTO y VALUES (1, 1), (2, 3), (3, 4)").unwrap();
        let r = |sql: &str| rows(&db, sql).into_iter().map(|r| r.join(",")).collect::<Vec<_>>();
        assert_eq!(r("SELECT v FROM x EXCEPT SELECT v FROM y ORDER BY v"), vec!["2"]);
        assert_eq!(r("SELECT v FROM x INTERSECT SELECT v FROM y ORDER BY v"), vec!["1", "3"]);
        assert_eq!(r("SELECT v FROM x EXCEPT ALL SELECT v FROM y ORDER BY v"), vec!["1", "2"]);
        assert_eq!(r("SELECT v FROM x INTERSECT ALL SELECT v FROM y ORDER BY v"), vec!["1", "3"]);
        assert_eq!(r("SELECT v FROM x EXCEPT DISTINCT SELECT 9 ORDER BY v"), vec!["1", "2", "3"]);
        // INTERSECT binds tighter: 4 UNION ({1,1,2,3} INTERSECT {1,3,4}).
        assert_eq!(r("SELECT 4 UNION SELECT v FROM x INTERSECT SELECT v FROM y ORDER BY 1"), vec!["1", "3", "4"]);
        // Left to right otherwise: ({1,2,3} EXCEPT {1,3,4}) UNION 4.
        assert_eq!(r("SELECT v FROM x EXCEPT SELECT v FROM y UNION SELECT 4 ORDER BY 1"), vec!["2", "4"]);
        assert_eq!(r("(SELECT v FROM x UNION SELECT 4) INTERSECT SELECT v FROM y ORDER BY 1"), vec!["1", "3", "4"]);
        // A DISTINCT UNION before it is applied first.
        assert_eq!(r("SELECT v FROM x UNION SELECT 1 EXCEPT ALL SELECT 1 ORDER BY 1"), vec!["2", "3"]);
        assert_eq!(r("SELECT COUNT(*) FROM (SELECT v FROM x INTERSECT SELECT v FROM y) t"), vec!["2"]);
        assert!(r("SELECT v FROM x EXCEPT SELECT v FROM y").len() == 1);
        // Review of 668479a: a number and a text compare as text.
        assert!(r("SELECT 1 EXCEPT SELECT '1'").is_empty());
        assert_eq!(r("SELECT 1 INTERSECT SELECT '1'"), vec!["1"]);
        assert!(r("SELECT 1 UNION ALL SELECT '1' EXCEPT SELECT '1'").is_empty());
        assert_eq!(r("SELECT 1 EXCEPT SELECT 1.0"), Vec::<String>::new());
        // The result's types (review of cfa5e0f): text where a member is text.
        let kinds = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            let rs = crate::query::select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &Session { database: "app".into(), ..Default::default() }).unwrap();
            (rs.columns.iter().map(|c| matches!(c.shown_kind(), Kind::Text { .. })).collect::<Vec<_>>(), rs.rows)
        };
        assert_eq!(kinds("SELECT 1.50 EXCEPT SELECT '1.5'"), (vec![true], vec![vec![Value::Text("1.50".into())]]));
        assert_eq!(kinds("SELECT 1 EXCEPT ALL SELECT '01'"), (vec![true], vec![vec![Value::Text("1".into())]]));
        assert_eq!(kinds("SELECT v FROM x EXCEPT SELECT '9'").0, vec![true]);
        assert_eq!(kinds("SELECT 1 EXCEPT SELECT 1"), (vec![false], vec![]));
    }

    /// ROADMAP M3.3: GROUP BY ... WITH ROLLUP.
    #[test]
    fn group_by_with_rollup() {
        let db = Mem::default();
        run(&db, "CREATE TABLE sales (id INT PRIMARY KEY, year INT, country VARCHAR(10), profit INT)").unwrap();
        run(&db, "INSERT INTO sales VALUES (1, 2001, 'US', 10), (2, 2000, 'UK', 5), (3, 2001, 'UK', 7), (4, 2000, 'UK', 3), (5, 2000, 'US', 20)").unwrap();
        let r = |sql: &str| rows(&db, sql).into_iter().map(|r| r.join(",")).collect::<Vec<_>>();
        assert_eq!(r("SELECT year, SUM(profit) FROM sales GROUP BY year WITH ROLLUP"), vec!["2000,28", "2001,17", "NULL,45"]);
        assert_eq!(
            r("SELECT year, country, SUM(profit), COUNT(*) FROM sales GROUP BY year, country WITH ROLLUP"),
            vec!["2000,UK,8,2", "2000,US,20,1", "2000,NULL,28,3", "2001,UK,7,1", "2001,US,10,1", "2001,NULL,17,2", "NULL,NULL,45,5"]
        );
        // HAVING sees the super-aggregate rows too; ORDER BY sorts all of them.
        assert_eq!(r("SELECT year, SUM(profit) s FROM sales GROUP BY year WITH ROLLUP HAVING s > 20"), vec!["2000,28", "NULL,45"]);
        assert_eq!(r("SELECT year, SUM(profit) FROM sales GROUP BY year WITH ROLLUP ORDER BY 2 DESC"), vec!["NULL,45", "2000,28", "2001,17"]);
        // A rolled-up column is NULL wherever it is used; a GROUP BY expression too.
        assert_eq!(r("SELECT CONCAT('y', year), AVG(profit) FROM sales GROUP BY year WITH ROLLUP"), vec!["y2000,9.3333", "y2001,8.5000", "NULL,9.0000"]);
        assert_eq!(r("SELECT year + 1, SUM(profit) FROM sales GROUP BY year + 1 WITH ROLLUP"), vec!["2001,28", "2002,17", "NULL,45"]);
        assert!(r("SELECT year, SUM(profit) FROM sales WHERE year > 3000 GROUP BY year WITH ROLLUP").is_empty());
        // Review of 668479a: aggregates whose parts are merged.
        run(&db, "CREATE TABLE r (id INT PRIMARY KEY, g INT, h INT, v INT, txt VARCHAR(10))").unwrap();
        run(&db, "INSERT INTO r VALUES (1,NULL,NULL,1,'a'),(2,NULL,1,2,'b'),(3,1,NULL,3,'c'),(4,1,1,4,'d'),(5,1,1,4,'e'),(6,2,1,5,'f')").unwrap();
        assert_eq!(
            r("SELECT g, h, GROUP_CONCAT(txt ORDER BY txt), SUM(DISTINCT v), GROUP_CONCAT(DISTINCT v ORDER BY v) FROM r GROUP BY g, h WITH ROLLUP"),
            vec!["NULL,NULL,a,1,1", "NULL,1,b,2,2", "NULL,NULL,a,b,3,1,2", "1,NULL,c,3,3", "1,1,d,e,4,4", "1,NULL,c,d,e,7,3,4", "2,1,f,5,5", "2,NULL,f,5,5", "NULL,NULL,a,b,c,d,e,f,15,1,2,3,4,5"]
        );
    }

    /// ROADMAP M3.2: WITH and WITH RECURSIVE.
    #[test]
    fn with_queries() {
        let db = Mem::default();
        run(&db, "CREATE TABLE emp (id INT PRIMARY KEY, name VARCHAR(10), boss INT)").unwrap();
        run(&db, "INSERT INTO emp VALUES (1, 'ann', NULL), (2, 'bob', 1), (3, 'cat', 2), (4, 'dan', 1), (5, 'eve', 3)").unwrap();
        let r = |sql: &str| rows(&db, sql).into_iter().map(|r| r.join(",")).collect::<Vec<_>>();
        let fails = |sql: &str| -> String {
            match crate::parse_script(sql) {
                Err(e) => e.to_string(),
                Ok(mut st) => match st.remove(0).stmt {
                    Stmt::Select(sel) => crate::query::select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &Session { database: "app".into(), ..Default::default() }).err().expect(sql),
                    _ => panic!("{}", sql),
                },
            }
        };
        assert_eq!(r("WITH t AS (SELECT id, name FROM emp WHERE boss = 1) SELECT name FROM t ORDER BY id"), vec!["bob", "dan"]);
        // Column names, two names, the later reading the earlier, a name read twice.
        assert_eq!(r("WITH a (x) AS (SELECT id FROM emp WHERE id < 3), b AS (SELECT x * 10 AS y FROM a) SELECT a.x, b.y FROM a JOIN b ON b.y = a.x * 10 ORDER BY 1"), vec!["1,10", "2,20"]);
        assert_eq!(r("WITH a AS (SELECT id FROM emp) SELECT COUNT(*) FROM a JOIN a AS a2 ON a2.id = a.id + 1"), vec!["4"]);
        // In a subquery, after INSERT, and shadowing a table.
        assert_eq!(r("SELECT name FROM emp WHERE id IN (WITH t AS (SELECT boss FROM emp) SELECT boss FROM t) ORDER BY id"), vec!["ann", "bob", "cat"]);
        assert_eq!(r("WITH emp AS (SELECT 7 AS id) SELECT id FROM emp"), vec!["7"]);
        run(&db, "CREATE TABLE ids (id INT PRIMARY KEY)").unwrap();
        run(&db, "INSERT INTO ids WITH t AS (SELECT id FROM emp WHERE id > 3) SELECT id FROM t").unwrap();
        assert_eq!(r("SELECT id FROM ids ORDER BY id"), vec!["4", "5"]);
        // RECURSIVE: a sequence, and a tree walk.
        assert_eq!(r("WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5) SELECT SUM(i), COUNT(*) FROM n"), vec!["15,5"]);
        assert_eq!(
            r("WITH RECURSIVE chain AS (SELECT id, name, 0 AS depth FROM emp WHERE boss IS NULL UNION ALL SELECT e.id, e.name, c.depth + 1 FROM emp e JOIN chain c ON e.boss = c.id) SELECT name, depth FROM chain ORDER BY depth, id"),
            vec!["ann,0", "bob,1", "dan,1", "cat,2", "eve,3"]
        );
        // UNION DISTINCT stops on a cycle; UNION ALL runs to the round limit.
        assert_eq!(r("WITH RECURSIVE c (v) AS (SELECT 1 UNION SELECT (v % 3) + 1 FROM c) SELECT v FROM c ORDER BY v"), vec!["1", "2", "3"]);
        let e = fails("WITH RECURSIVE c (v) AS (SELECT 1 UNION ALL SELECT v FROM c) SELECT v FROM c");
        assert!(e.contains("Recursive query aborted after 1001 iterations"), "{}", e);
        fails("WITH RECURSIVE c AS (SELECT 1 FROM c) SELECT 1");
        assert!(fails("WITH a AS (SELECT 1), a AS (SELECT 2) SELECT 1").contains("Not unique table/alias"));
        assert!(fails("WITH a (x, y) AS (SELECT 1) SELECT * FROM a").contains("different column counts"));
        assert_eq!(r("SELECT COUNT(*) > 0 FROM (SELECT TABLE_NAME FROM information_schema.TABLES) x"), vec!["1"]);
        assert_eq!(r("WITH t AS (SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_NAME = 'emp') SELECT * FROM t"), vec!["emp"]);
        assert_eq!(r("SELECT 1 FROM emp WHERE id = 1 AND EXISTS (SELECT 1 FROM information_schema.TABLES WHERE TABLE_NAME = 'emp')"), vec!["1"]);
        // The first members' types hold (review of 843ec6e).
        let e = fails("WITH RECURSIVE c (n) AS (SELECT CAST('a' AS CHAR(1)) UNION ALL SELECT CONCAT(n, 'b') FROM c WHERE LENGTH(n) < 3) SELECT n FROM c");
assert!(e.contains("Data too long for column 'n' at row 1"), "{}", e);
        let e = fails("WITH RECURSIVE c (n) AS (SELECT CAST(1 AS SIGNED) UNION ALL SELECT n + 10000000000000000000 FROM c WHERE n = 1) SELECT n FROM c");
        assert!(e.contains("Out of range value for column 'n'"), "{}", e);
        assert_eq!(r("WITH RECURSIVE c (n) AS (SELECT 'a' UNION ALL SELECT 'long' UNION ALL SELECT CONCAT(n, 'b') FROM c WHERE n = 'a') SELECT n FROM c"), vec!["a", "long", "ab"]);
        assert_eq!(r("WITH RECURSIVE c (n) AS (SELECT CAST('a' AS CHAR(3)) UNION ALL SELECT CONCAT(n, 'b') FROM c WHERE LENGTH(n) < 3) SELECT n FROM c"), vec!["a", "ab", "abb"]);
        let e = fails("WITH RECURSIVE c (n) AS (SELECT NULL UNION ALL SELECT 'a' UNION ALL SELECT CONCAT(n, 'b') FROM c WHERE n = 'a') SELECT n FROM c");
        assert!(e.contains("Data too long"), "{}", e);
        let e = fails("WITH RECURSIVE c(n) AS (SELECT CAST(n AS CHAR(2)) FROM (SELECT 'a' AS n UNION ALL SELECT 'ab') x UNION ALL SELECT CONCAT(n, 'c') FROM c WHERE LENGTH(n) < 3) SELECT n FROM c");
        assert!(e.contains("at row 1"), "{}", e);
        // Review of 843ec6e: into the first member's type; a name read twice runs once.
        assert_eq!(r("WITH RECURSIVE c (n) AS (SELECT 1 UNION ALL SELECT n + 0.5 FROM c WHERE n < 3) SELECT COUNT(*), SUM(n) FROM c"), vec!["3,6"]);
        assert_eq!(r("WITH t AS (SELECT RAND() v) SELECT a.v = b.v FROM t a JOIN t b"), vec!["1"]);
        assert_eq!(r("WITH t AS (SELECT UUID() v) SELECT (SELECT v FROM t) = (SELECT v FROM t)"), vec!["1"]);
        // Review of 62b5950: a WITH query in a subquery reads the outer row.
        assert_eq!(r("SELECT e.id, (WITH c AS (SELECT e.id AS v) SELECT v FROM c) FROM emp e WHERE e.id < 3 ORDER BY e.id"), vec!["1,1", "2,2"]);
        assert_eq!(r("SELECT e.id, (WITH c AS (SELECT e.id AS v) SELECT a.v + b.v FROM c a JOIN c b) FROM emp e WHERE e.id < 3 ORDER BY e.id"), vec!["1,2", "2,4"]);
        assert_eq!(r("SELECT e.id, (SELECT COUNT(*) FROM (SELECT id FROM emp x WHERE x.boss = e.id) d) FROM emp e ORDER BY e.id"), vec!["1,2", "2,1", "3,1", "4,0", "5,0"]);
        // Review of 2be1523: one result per outer row, and recursive ones.
        assert_eq!(r("SELECT e.id, (WITH t AS (SELECT e.id AS n, UUID() AS u) SELECT a.u = b.u FROM t a JOIN t b) FROM (SELECT 1 AS id UNION ALL SELECT 2) e ORDER BY e.id"), vec!["1,1", "2,1"]);
        assert_eq!(r("SELECT e.id, (WITH t AS (SELECT e.id AS n, UUID() AS u) SELECT u FROM t) = (WITH t AS (SELECT 1 AS n, UUID() AS u) SELECT u FROM t) FROM (SELECT 1 AS id) e"), vec!["1,0"]);
        assert_eq!(r("SELECT e.id, (WITH RECURSIVE c (n) AS (SELECT e.id UNION ALL SELECT n + 1 FROM c WHERE n < e.id + 1) SELECT MAX(n) FROM c) FROM (SELECT 1 AS id UNION ALL SELECT 2) e ORDER BY e.id"), vec!["1,2", "2,3"]);
        // Review of e873cbe: rows two levels out; a WITH read again deeper; a union of WITH reads.
        let e3 = "(SELECT 1 AS id UNION ALL SELECT 2 UNION ALL SELECT 3) e";
        assert_eq!(r(&format!("SELECT e.id, (SELECT (SELECT e.id + f.k) FROM (SELECT 2 k) f) FROM {} ORDER BY 1", e3)), vec!["1,3", "2,4", "3,5"]);
        assert_eq!(r(&format!("SELECT e.id, (SELECT (WITH RECURSIVE c(n) AS (SELECT f.k UNION ALL SELECT n + e.id FROM c WHERE n < 10) SELECT COUNT(*) FROM c) FROM (SELECT 2 k) f) FROM {} ORDER BY 1", e3)), vec!["1,9", "2,5", "3,4"]);
        assert_eq!(r(&format!("SELECT e.id, (WITH a AS (SELECT e.id v), b AS (SELECT v + 1 v FROM a UNION ALL SELECT v FROM a) SELECT SUM(b.v) FROM b JOIN a) FROM {} ORDER BY 1", e3)), vec!["1,3", "2,5", "3,7"]);
        assert_eq!(r(&format!("SELECT e.id, (WITH RECURSIVE c(n) AS (SELECT e.id UNION ALL SELECT n + 1 FROM c WHERE n < 5) SELECT CONCAT(COUNT(*), ':', SUM(n), ':', (SELECT MIN(n) FROM c)) FROM c) FROM {} ORDER BY 1", e3)), vec!["1,5:15:1", "2,4:14:2", "3,3:12:3"]);
        // A nearer table's column wins over a farther one of the same name.
        assert_eq!(r(&format!("SELECT e.id, (SELECT (SELECT id FROM (SELECT 9 AS id) g) FROM (SELECT 2 k) f) FROM {} ORDER BY 1", e3)), vec!["1,9", "2,9", "3,9"]);
        assert_eq!(r(&format!("SELECT e.id, (SELECT (SELECT id) FROM (SELECT 7 AS id) f) FROM {} ORDER BY 1", e3)), vec!["1,7", "2,7", "3,7"]);
        // Out of scope after its query.
        fails("SELECT * FROM (WITH q AS (SELECT 1 AS v) SELECT v FROM q) d JOIN q ON 1");
    }

    /// Measured on MySQL 8.0.45 (with CLIENT_FOUND_ROWS off).
    #[test]
    fn rows_counted_as_mysql_counts_them() {
        let mut d = crate::testkit::Db::new();
        for no_fk in [false, true] {
            d.s.no_fk_checks = no_fk; // (true: the prepared path)
            d.ok("CREATE TABLE p (id INT PRIMARY KEY, a VARCHAR(9))");
            d.ok("CREATE TABLE u (id INT PRIMARY KEY, a VARCHAR(9), n INT, UNIQUE (a), UNIQUE (n))");
            for (sql, want) in [
                ("REPLACE INTO p VALUES (1, 'x')", 1),
                ("REPLACE INTO p VALUES (1, 'x')", 1),
                ("REPLACE INTO p VALUES (1, 'y'), (2, 'z')", 3),
                ("REPLACE INTO u VALUES (1, 'x', 1), (2, 'z', 2)", 2),
                ("REPLACE INTO u VALUES (1, 'x', 1)", 2),
                ("REPLACE INTO u VALUES (1, 'z', 2)", 3),
            ] {
                assert_eq!(d.ok(sql).affected, want, "{}", sql);
            }
            assert_eq!(d.ok("DROP TABLE p, u").affected, 0);
        }
    }

    #[test]
    fn negative_ids_stay_and_do_not_move_the_counter() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY AUTO_INCREMENT, a INT)");
        d.ok("INSERT INTO t VALUES (-5, 1), (NULL, 2), (0, 3), (-3, 4)");
        assert_eq!(d.q("SELECT * FROM t ORDER BY id"), "-5|1, -3|4, 1|2, 2|3");
    }

    /// ROADMAP M3.7: INSERT ... VALUES ().
    #[test]
    fn insert_empty_rows() {
        let db = Mem::default();
        run(&db, "CREATE TABLE e (id INT AUTO_INCREMENT PRIMARY KEY, v INT DEFAULT 7, s VARCHAR(5) DEFAULT 'x', n INT)").unwrap();
        run(&db, "INSERT INTO e VALUES ()").unwrap();
        run(&db, "INSERT INTO e VALUES (), ()").unwrap();
        run(&db, "INSERT INTO e () VALUES ()").unwrap();
        assert_eq!(rows(&db, "SELECT id, v, s, n FROM e ORDER BY id").into_iter().map(|r| r.join(",")).collect::<Vec<_>>(), vec!["1,7,x,NULL", "2,7,x,NULL", "3,7,x,NULL", "4,7,x,NULL"]);
        // Every row empty or none: mixed is a count mismatch.
        assert!(run(&db, "INSERT INTO e VALUES (), (9, 9, 'y', 9)").is_err());
        assert!(run(&db, "INSERT INTO e (v) VALUES ()").is_err());
        run(&db, "CREATE TABLE f (id INT PRIMARY KEY, v INT NOT NULL)").unwrap();
        let e = run(&db, "INSERT INTO f VALUES ()").unwrap_err();
        assert!(e.contains("doesn't have a default value"), "{}", e);
    }

    /// ROADMAP M3.7: the BINARY x operator.
    #[test]
    fn binary_prefix() {
        let db = Mem::default();
        run(&db, "CREATE TABLE b (id INT PRIMARY KEY, s VARCHAR(10))").unwrap();
        run(&db, "INSERT INTO b VALUES (1, 'abc'), (2, 'ABC')").unwrap();
        let r = |sql: &str| rows(&db, sql).into_iter().map(|r| r.join(",")).collect::<Vec<_>>();
        assert_eq!(r("SELECT 'a' = 'A', BINARY 'a' = 'A', 'a' = BINARY 'A', BINARY 'a' = 'a'"), vec!["1,0,0,1"]);
        assert_eq!(r("SELECT id FROM b WHERE s = BINARY 'abc'"), vec!["1"]);
        assert_eq!(r("SELECT id FROM b WHERE BINARY s LIKE '%B%'"), vec!["2"]);
        assert_eq!(r("SELECT 'abc' REGEXP BINARY 'B', 'abc' REGEXP 'B'"), vec!["0,1"]);
        assert_eq!(r("SELECT LENGTH(BINARY 'é'), BINARY('x') = 'x'"), vec!["2,1"]);
        // Text functions keep their operands' collation (review of 62b5950).
        run(&db, "CREATE TABLE rx (id INT PRIMARY KEY, v VARCHAR(5) COLLATE utf8mb4_bin, flag INT DEFAULT 0)").unwrap();
        run(&db, "INSERT INTO rx (id, v) VALUES (1, 'A')").unwrap();
        assert_eq!(r("SELECT REGEXP_REPLACE('A' COLLATE utf8mb4_bin, 'A', 'A') = 'a', REGEXP_SUBSTR(v, 'A') = 'a', REGEXP_REPLACE(v, 'A', 'A') = 'a', ELT(1, v) = 'a' FROM rx"), vec!["0,0,0,0"]);
        run(&db, "UPDATE rx SET flag = 1 WHERE REGEXP_REPLACE(v, 'A', 'A') = 'a'").unwrap();
        assert_eq!(r("SELECT flag FROM rx"), vec!["0"]);
        assert_eq!(r("SELECT x = 'a' FROM (SELECT REGEXP_REPLACE(v, 'A', 'A') x FROM rx) d"), vec!["0"]);
    }

    /// Review of 5acb9e9: a column of a row two or more levels out keeps its
    /// collation and type, in SELECT, UPDATE and DELETE and through WITH.
    #[test]
    fn outer_rows_keep_collation_and_type() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        run(&db, "CREATE TABLE rw (id INT PRIMARY KEY, v VARCHAR(10) COLLATE utf8mb4_bin, p VARCHAR(10) COLLATE utf8mb4_bin, e ENUM('z','a'), d DATE, j JSON, u BIGINT UNSIGNED, flag INT)").unwrap();
        run(&db, "INSERT INTO rw VALUES (1, 'A', 'A ', 'z', '2020-01-02', '{\"a\": 1}', 18446744073709551615, 0)").unwrap();
        let exprs = "b.v = 'a', b.p = 'A', b.e + 0, b.e < 'a', b.d = '2020-1-2', b.d + 0, JSON_TYPE(b.j), b.j->'$.a', b.u > 0, b.u + 0";
        let want = vec!["0,1,1,0,1,20200102,OBJECT,1,1,18446744073709551615"];
        assert_eq!(r(&format!("SELECT {} FROM rw b", exprs)), want);
        let one: Vec<String> = exprs.split(", ").map(|e| format!("(SELECT {})", e)).collect();
        assert_eq!(r(&format!("SELECT {} FROM rw b", one.join(", "))), want, "one level");
        let two: Vec<String> = exprs.split(", ").map(|e| format!("(SELECT (SELECT {}) FROM (SELECT 1 j) y)", e)).collect();
        assert_eq!(r(&format!("SELECT {} FROM rw b", two.join(", "))), want, "two levels");
        let three: Vec<String> = exprs.split(", ").map(|e| format!("(SELECT (SELECT (SELECT {}) FROM (SELECT 2 k) z) FROM (SELECT 1 j) y)", e)).collect();
        assert_eq!(r(&format!("SELECT {} FROM rw b", three.join(", "))), want, "three levels");
        let with: Vec<String> = exprs.split(", ").map(|e| format!("(SELECT (WITH c AS (SELECT {} x) SELECT x FROM c) FROM (SELECT 1 j) y)", e)).collect();
        assert_eq!(r(&format!("SELECT {} FROM rw b", with.join(", "))), want, "through WITH");
        for (sql, n) in [
            ("UPDATE rw b SET flag = 1 WHERE (SELECT (SELECT b.v = 'a') FROM (SELECT 1 j) y)", 0),
            ("UPDATE rw b SET flag = 1 WHERE (SELECT (SELECT (SELECT b.v = 'a') FROM (SELECT 2 k) z) FROM (SELECT 1 j) y)", 0),
            ("UPDATE rw b SET flag = 1 WHERE (SELECT (WITH c AS (SELECT b.v x) SELECT x = 'a' FROM c) FROM (SELECT 1 j) y)", 0),
            ("DELETE b FROM rw b WHERE (SELECT (SELECT b.v = 'a') FROM (SELECT 1 j) y)", 0),
            ("DELETE FROM rw WHERE (SELECT (SELECT (SELECT rw.v = 'a') FROM (SELECT 2 k) z) FROM (SELECT 1 j) y)", 0),
            ("UPDATE rw b SET flag = 2 WHERE (SELECT (SELECT b.p = 'A') FROM (SELECT 1 j) y)", 1),
        ] {
            assert_eq!(run(&db, sql).unwrap().affected, n, "{}", sql);
        }
        assert_eq!(r("SELECT flag FROM rw"), vec!["2"]);
    }

    /// Review of 404b922: a lock asked below the top level counts; in a
    /// write's subquery it is refused (1235), not ignored.
    #[test]
    fn locks_in_subqueries() {
        let sel = |sql: &str| match crate::parse_script(sql).unwrap().remove(0).stmt {
            Stmt::Select(s) => crate::query::strongest_lock(&s).map(|l| (l.share, l.nowait)),
            _ => panic!(),
        };
        assert_eq!(sel("SELECT 1 FROM t"), None);
        assert_eq!(sel("SELECT id FROM t WHERE id IN (SELECT id FROM t FOR UPDATE)"), Some((false, false)));
        assert_eq!(sel("SELECT * FROM (SELECT id FROM t FOR SHARE) d"), Some((true, false)));
        assert_eq!(sel("WITH c AS (SELECT id FROM t FOR UPDATE NOWAIT) SELECT * FROM c"), Some((false, true)));
        assert_eq!(sel("SELECT 1 UNION SELECT id FROM t FOR SHARE"), Some((true, false)));
        assert_eq!(sel("SELECT (SELECT 1 FROM t FOR SHARE), EXISTS (SELECT 1 FROM u FOR UPDATE) FROM v FOR SHARE NOWAIT"), Some((false, true)));
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, v INT)").unwrap();
        for sql in [
            "UPDATE t SET v = 0 WHERE id IN (SELECT id FROM (SELECT id FROM t FOR UPDATE) x)",
            "UPDATE t JOIN (SELECT id FROM t FOR SHARE) x USING (id) SET v = 1",
            "DELETE FROM t WHERE EXISTS (SELECT 1 FROM t t2 WHERE t2.id = 5 FOR SHARE)",
            "INSERT INTO t SELECT id + 10, v FROM t FOR UPDATE",
            "CREATE TABLE t2 AS SELECT * FROM t FOR UPDATE",
        ] {
            assert!(run(&db, sql).unwrap_err().contains("FOR UPDATE or FOR SHARE in a subquery"), "{}", sql);
        }
        run(&db, "UPDATE t SET v = 0 WHERE id IN (SELECT id FROM (SELECT id FROM t) x)").unwrap();
    }

    /// Leader's list after d9a81b0: binary strings compare byte by byte, an
    /// outer TIME keeps its type, FIND_IN_SET of a SET, DATETIME(3) + 0.
    #[test]
    fn binary_time_set_fsp() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        run(&db, "CREATE TABLE bx (id INT PRIMARY KEY, vb VARBINARY(10), b BINARY(3), t TIME, s SET('w','x','y'), dt DATETIME(3), flag INT DEFAULT 0, KEY (vb))").unwrap();
        run(&db, "INSERT INTO bx (id, vb, b, t, s, dt) VALUES (1, 'A', 'A', '10:11:12', 'x,y', '2020-01-02 03:04:05.678'), (2, 'a', 'a', '01:00:00', 'w', NULL)").unwrap();
        assert_eq!(r("SELECT id FROM bx WHERE vb = 'a' OR id = 99"), vec!["2"], "no index");
        // P191: BINARY(3) holds three bytes, zero-padded, as MySQL.
        assert_eq!(r("SELECT id FROM bx WHERE b = 'a' OR id = 99"), Vec::<String>::new(), "binary(3), no index");
        assert_eq!(r("SELECT id, HEX(b), LENGTH(b) FROM bx WHERE b = 'a\\0\\0' OR b = 0x410000 ORDER BY id"), vec!["1,410000,3", "2,610000,3"]);
        assert!(run(&db, "UPDATE bx SET b = 'abcd' WHERE id = 1").unwrap_err().contains("Data too long for column 'b' at row 1"));
        run(&db, "ALTER TABLE bx ADD COLUMN b2 BINARY(2) NOT NULL").unwrap();
        assert_eq!(r("SELECT DISTINCT HEX(b2) FROM bx"), vec!["0000"]);
        run(&db, "ALTER TABLE bx DROP COLUMN b2").unwrap();
        assert_eq!(r("SELECT HEX(b) FROM bx WHERE b = CAST('A' AS BINARY(3)) OR b = x'410000'"), vec!["410000"]);
        assert_eq!(r("SELECT id FROM bx WHERE vb = 'a'"), vec!["2"]);
        // P211: numbers of a recursive query stay numbers; P212.
        assert_eq!(r("WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM r WHERE n<12) SELECT n FROM r WHERE n>'8' ORDER BY n"), vec!["9", "10", "11", "12"]);
        assert_eq!(r("SELECT LOCATE(x'ff', x'ff', -9223372036854775808), LOCATE('a', 'a', -9223372036854775808)"), vec!["0,0"]);
        // Bytes that are no UTF-8 were all the same value (0xFF = 0xFE), in
        // comparisons, sorts, joins and writes. As measured on MySQL 8.0.45.
        run(&db, "CREATE TABLE rb (id INT PRIMARY KEY, b VARBINARY(20), i INT)").unwrap();
        run(&db, "INSERT INTO rb VALUES (1, x'ff', 5), (2, x'fe', 6), (3, x'c3a9', 7), (4, x'c3', 8), (5, 'a', 1), (6, 'A', NULL), (7, x'fffe', 0)").unwrap();
        assert_eq!(r("SELECT id FROM rb ORDER BY b"), vec!["6", "5", "4", "3", "2", "1", "7"]);
        assert_eq!(r("SELECT id FROM rb WHERE b > x'c3' AND b <> x'fe' ORDER BY id"), vec!["1", "3", "7"]);
        assert_eq!(r("SELECT x.id, y.id FROM rb x JOIN rb y ON x.b = y.b WHERE x.id < 3 ORDER BY x.id"), vec!["1,1", "2,2"]);
        assert_eq!(r("SELECT HEX(MIN(b)), HEX(MAX(b)), COUNT(DISTINCT b), HEX(GROUP_CONCAT(b ORDER BY id DESC SEPARATOR '')) FROM rb WHERE id < 5"), vec!["C3,FF,4,C3C3A9FEFF"]);
        assert_eq!(r("SELECT HEX(CONCAT(b, 1)), HEX(LEFT(b, 1)), HEX(REVERSE(b)), HEX(REPLACE(b, x'ff', 'q')), HEX(UPPER(b)), LOCATE(x'fe', b) FROM rb WHERE id = 7"), vec!["FFFE31,FF,FEFF,71FE,FFFE,2"]);
        assert_eq!(r("SELECT x'ff' = x'fe', x'41' = 'a', x'05' = 5, x'35' = 5, CAST('5' AS BINARY) = 5, x'4142' + 0, x'ff' IN ('a', x'fe')"), vec!["0,0,1,0,1,16706,0"]);
        assert_eq!(r("SELECT id FROM rb WHERE i = x'05' OR i IN (x'06') OR i BETWEEN x'07' AND x'08' ORDER BY id"), vec!["1", "2", "3", "4"]);
        assert_eq!(run(&db, "UPDATE rb SET i = 9 WHERE b = x'fe'").unwrap().affected, 1);
        // The index serves an equality on the bytes; another collation asked
        // for reads around it.
let plan = |sql: &str| format!("{:?}", crate::query::explain::explain(&crate::parse_script(sql).unwrap().remove(0).stmt, None, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &Session { database: "app".into(), ..Default::default() }).unwrap().rows);
        assert!(plan("SELECT id FROM bx WHERE vb = 'a'").contains("\"ref\""), "{}", plan("SELECT id FROM bx WHERE vb = 'a'"));
        run(&db, "CREATE TABLE kb (id INT PRIMARY KEY, v VARCHAR(10) COLLATE utf8mb4_bin, w VARCHAR(10), KEY (v))").unwrap();
        run(&db, "INSERT INTO kb VALUES (1, 'k5', 'K5'), (2, 'K5', 'k5'), (3, 'k5 ', 'x')").unwrap();
        assert!(plan("SELECT id FROM kb WHERE v = 'k5'").contains("\"ref\""), "{}", plan("SELECT id FROM kb WHERE v = 'k5'"));
        assert_eq!(r("SELECT id FROM kb WHERE v = 'k5' ORDER BY id"), vec!["1", "3"]);
        assert_eq!(r("SELECT id FROM kb WHERE v = 'k5' COLLATE utf8mb4_0900_ai_ci ORDER BY id"), vec!["1", "2"]);
        assert_eq!(r("SELECT id FROM kb WHERE v IN ('K5', 'zz') ORDER BY id"), vec!["2"]);
        // An ENUM's key is its whole value: the next part narrows too.
        run(&db, "CREATE TABLE ke (id INT PRIMARY KEY, e ENUM('p','q'), KEY (e, id))").unwrap();
        run(&db, "INSERT INTO ke VALUES (1,'p'),(2,'q'),(3,'p'),(30,'p')").unwrap();
        assert_eq!(r("SELECT MAX(id) FROM ke WHERE e = 'p' AND id < 20"), vec!["3"]);
        assert_eq!(r("SELECT COUNT(*) FROM ke WHERE e = 'p ' AND id < 20"), vec!["0"]);
        assert_eq!(r("SELECT a.id, (SELECT MAX(id) FROM ke b WHERE b.e = a.e AND b.id < 20) FROM ke a ORDER BY a.id"), vec!["1,3", "2,2", "3,3", "30,3"]);
        assert_eq!(r("SELECT a.id, (SELECT COUNT(*) FROM kb b WHERE b.v = a.w) FROM kb a ORDER BY a.id"), vec!["1,1", "2,2", "3,0"]);
        assert_eq!(r("SELECT id FROM bx WHERE vb IN ('a', 'b')"), vec!["2"]);
        assert_eq!(r("SELECT vb = 'a', (SELECT b.vb = 'a'), (SELECT (SELECT b.vb = 'a') FROM (SELECT 1 j) y) FROM bx b ORDER BY id"), vec!["0,0,0", "1,1,1"]);
        assert_eq!(r("SELECT COUNT(DISTINCT vb), COUNT(*) FROM bx"), vec!["2,2"]);
        // P186 sent back: LIKE on bytes counts bytes; a binary against a _bin
        // text compares bytes without padding; a subquery's binary column
        // decides the collation it is compared under.
        run(&db, "CREATE TABLE b2 (id INT PRIMARY KEY, vb VARBINARY(10), ui VARCHAR(10) COLLATE utf8mb4_bin, ci VARCHAR(10), ub VARCHAR(10) COLLATE utf8mb4_bin, f INT DEFAULT 0)").unwrap();
        run(&db, "INSERT INTO b2 VALUES (1, 'é', 'a ', 'A', 'a', 0), (2, 'e', 'a', 'a', 'A', 0), (3, 'a', 'x', 'a ', 'b', 0)").unwrap();
        assert_eq!(r("SELECT id FROM b2 WHERE vb LIKE '_' ORDER BY id"), vec!["2", "3"]);
        assert_eq!(r("SELECT ui k, COUNT(*) FROM b2 GROUP BY k ORDER BY HEX(k)"), vec!["a ,2", "x,1"]);
        assert_eq!(r("SELECT ui k FROM b2 ORDER BY LENGTH(k) DESC, k"), vec!["a ", "a", "x"]);
        assert_eq!(r("SELECT id, ui AS id2 FROM b2 ORDER BY -id2, id"), vec!["1,a ", "2,a", "3,x"]);
        assert_eq!(r("SELECT id FROM b2 WHERE vb LIKE '__' ORDER BY id"), vec!["1"]);
        assert_eq!(r("SELECT a.id, b.id FROM b2 a JOIN b2 b ON a.ui = b.vb ORDER BY 1, 2"), vec!["2,3"]);
        assert_eq!(r("SELECT a.id, b.id FROM b2 a JOIN b2 b ON b.vb = a.ui ORDER BY 1, 2"), vec!["2,3"]);
        assert_eq!(r("SELECT id FROM b2 WHERE ci = (SELECT MAX(z.vb) FROM b2 z WHERE z.id = 3) ORDER BY id"), vec!["2"]);
        assert_eq!(r("SELECT id FROM b2 WHERE ci = (SELECT MIN(z.ub) FROM b2 z) ORDER BY id"), vec!["1"]);
        assert_eq!(r("SELECT id FROM b2 WHERE (SELECT MIN(z.ub) FROM b2 z) = ci ORDER BY id"), vec!["1"]);
        assert_eq!(run(&db, "UPDATE b2 SET f = 1 WHERE ci = (SELECT MIN(z.vb) FROM bx z)").unwrap().affected, 1);
        assert_eq!(run(&db, "DELETE FROM b2 WHERE ci = (SELECT MAX(z.vb) FROM bx z WHERE z.id = 1)").unwrap().affected, 1);
        // P186: nor do values that differ in trailing spaces only.
        run(&db, "INSERT INTO bx (id, vb) VALUES (3, 'a ')").unwrap();
        assert_eq!(r("SELECT id FROM bx WHERE vb = 'a' ORDER BY id"), vec!["2"]);
        assert_eq!(r("SELECT id FROM bx WHERE vb = 'a ' OR id = 99"), vec!["3"]);
        assert_eq!(run(&db, "UPDATE bx SET flag = 5 WHERE vb = 'A'").unwrap().affected, 1);
        run(&db, "UPDATE bx SET flag = 0").unwrap();
        run(&db, "DELETE FROM bx WHERE id = 3").unwrap();
        run(&db, "UPDATE bx SET flag = 1 WHERE vb = 'a'").unwrap();
        assert_eq!(r("SELECT id FROM bx WHERE flag = 1"), vec!["2"]);
        assert_eq!(r("SELECT t < '5:0:0', (SELECT b.t < '5:0:0'), (SELECT (SELECT b.t < '5:0:0') FROM (SELECT 1 j) y) FROM bx b ORDER BY id"), vec!["0,0,0", "1,1,1"]);
        assert_eq!(r("SELECT FIND_IN_SET('w', s), FIND_IN_SET('y', s), FIND_IN_SET('x', s) FROM bx ORDER BY id"), vec!["0,3,2", "1,0,0"]);
        assert_eq!(r("SELECT dt + 0 FROM bx WHERE id = 1"), vec!["20200102030405.678"]);
    }

    /// ROADMAP M3.7: CREATE TABLE refuses a DEFAULT the column cannot hold.
    #[test]
    fn create_table_bad_default() {
        let db = Mem::default();
        for (sql, col) in [
            ("CREATE TABLE d1 (id INT PRIMARY KEY, a INT DEFAULT 'abc')", "a"),
            ("CREATE TABLE d2 (id INT PRIMARY KEY, s VARCHAR(3) DEFAULT 'toolong')", "s"),
            ("CREATE TABLE d3 (id INT PRIMARY KEY, n INT NOT NULL DEFAULT NULL)", "n"),
            ("CREATE TABLE d4 (id INT PRIMARY KEY, t TINYINT DEFAULT 300)", "t"),
            ("CREATE TABLE d5 (id INT PRIMARY KEY, e ENUM('a','b') DEFAULT 'c')", "e"),
            ("CREATE TABLE d6 (id INT PRIMARY KEY, d DATE DEFAULT '2020-13-01')", "d"),
        ] {
            let e = run(&db, sql).unwrap_err();
            assert_eq!(e, format!("Invalid default value for '{}'", col), "{}", sql);
        }
        for (sql, want) in [("CREATE TABLE t2 (a INT, b INT, A INT)", "Duplicate column name 'A'"), ("CREATE TABLE t2 (a INT, KEY k (a), UNIQUE KEY K (a))", "Duplicate key name 'K'")] {
            assert_eq!(run(&db, sql).unwrap_err(), want);
        }
        run(&db, "CREATE TABLE ok (id INT PRIMARY KEY, a INT DEFAULT '5', b DECIMAL(5,2) DEFAULT '0.00', c VARCHAR(3) DEFAULT 'abc', e ENUM('a','b') DEFAULT 'b', f BOOLEAN DEFAULT FALSE, g DATETIME DEFAULT CURRENT_TIMESTAMP, h INT NULL DEFAULT NULL)").unwrap();
    }

    /// ROADMAP M3.7: the index MySQL makes for a foreign key none serves.
    #[test]
    fn foreign_key_index() {
        let db = Mem::default();
        let keys = |t: &str| -> Vec<String> {
            let cat = Catalog::load(&db).unwrap();
            let def = cat.get(&format!("app.{}", t)).unwrap().clone();
            def.indexes.iter().map(|i| format!("{}({})", i.name, i.parts.iter().map(|p| def.columns[p.col].name.clone()).collect::<Vec<_>>().join(","))).collect()
        };
        let show = |t: &str| crate::describe::create_table(&Catalog::load(&db).unwrap(), &Catalog::load(&db).unwrap().get(&format!("app.{}", t)).unwrap().clone());
        run(&db, "CREATE TABLE p (id INT PRIMARY KEY, a INT, b INT, KEY (a, b))").unwrap();
        // Named after the constraint, else the column; none when an index
        // (or the primary key) starts with the key's columns.
        run(&db, "CREATE TABLE c (id INT PRIMARY KEY, pid INT, qid INT, rid INT, CONSTRAINT fk_q FOREIGN KEY (qid) REFERENCES p (id), FOREIGN KEY (pid) REFERENCES p (id), KEY k_r (rid, pid), FOREIGN KEY (rid) REFERENCES p (id), FOREIGN KEY (id) REFERENCES p (id))").unwrap();
        assert_eq!(keys("c"), vec!["k_r(rid,pid)", "fk_q(qid)", "pid(pid)"]);
        let sc = show("c");
        assert!(sc.contains("KEY `fk_q` (`qid`)") && !sc.contains("nadb:fk"), "{}", sc);
        run(&db, "INSERT INTO p VALUES (1, 1, 1), (2, 2, 2)").unwrap();
        run(&db, "INSERT INTO c VALUES (1, 1, 2, 1), (2, 2, 1, 2)").unwrap();
        assert_eq!(r_ok(&db, "SELECT id FROM c WHERE qid = 2"), vec!["1"]);
        // DROP INDEX refused while a key needs it (1553); with the key, fine.
        assert_eq!(run(&db, "DROP INDEX fk_q ON c").unwrap_err(), "Cannot drop index 'fk_q': needed in a foreign key constraint");
        assert_eq!(run(&db, "ALTER TABLE c DROP INDEX k_r").unwrap_err(), "Cannot drop index 'k_r': needed in a foreign key constraint");
        // A fitting index added later replaces the one made by itself...
        run(&db, "CREATE INDEX q_and_r ON c (qid, rid)").unwrap();
        assert_eq!(keys("c"), vec!["k_r(rid,pid)", "pid(pid)", "q_and_r(qid,rid)"]);
        // ... but not one written by hand, and a dropped key leaves its index.
        run(&db, "ALTER TABLE c DROP FOREIGN KEY fk_q").unwrap();
        // (Only the unnamed are counted, as MySQL: fk_q takes no number.)
        assert_eq!(rows(&db, "SELECT CONSTRAINT_NAME FROM information_schema.TABLE_CONSTRAINTS WHERE TABLE_NAME = 'c' AND CONSTRAINT_TYPE = 'FOREIGN KEY' ORDER BY 1").concat(), vec!["c_ibfk_1", "c_ibfk_2", "c_ibfk_3"]);
        run(&db, "ALTER TABLE c DROP FOREIGN KEY c_ibfk_1, ADD KEY (pid, qid)").unwrap();
        assert_eq!(keys("c"), vec!["k_r(rid,pid)", "pid(pid)", "q_and_r(qid,rid)", "pid_2(pid,qid)"]);
        run(&db, "ALTER TABLE c DROP INDEX q_and_r").unwrap();
        // ALTER ADD FOREIGN KEY builds its index over the rows there.
        run(&db, "ALTER TABLE c ADD COLUMN sid INT, ADD CONSTRAINT fk_s FOREIGN KEY (sid) REFERENCES p (id)").unwrap();
        assert!(keys("c").contains(&"fk_s(sid)".to_string()));
        run(&db, "UPDATE c SET sid = 2 WHERE id = 1").unwrap();
        assert_eq!(r_ok(&db, "SELECT id FROM c WHERE sid = 2"), vec!["1"]);
        // A dropped key and its index together.
        run(&db, "ALTER TABLE c DROP FOREIGN KEY fk_s, DROP INDEX fk_s").unwrap();
        assert!(!keys("c").contains(&"fk_s(sid)".to_string()));
        // The made index stays one after another ALTER (its mark is kept).
        run(&db, "ALTER TABLE c ADD CONSTRAINT fk_t FOREIGN KEY (qid) REFERENCES p (id)").unwrap();
        run(&db, "ALTER TABLE c ADD COLUMN z INT").unwrap();
        assert!(keys("c").iter().any(|k| k == "fk_t(qid)"), "{:?}", keys("c"));
        run(&db, "ALTER TABLE c ADD UNIQUE KEY u_q (qid, id)").unwrap();
        assert!(!keys("c").iter().any(|k| k.starts_with("fk_t(")), "{:?}", keys("c"));
        // The constraint's name taken by an index: 1061.
        assert_eq!(run(&db, "CREATE TABLE d (id INT PRIMARY KEY, x INT, y INT, KEY k (y), CONSTRAINT k FOREIGN KEY (x) REFERENCES p (id))").unwrap_err(), "Duplicate key name 'k'");
    }

    fn r_ok(db: &Mem, sql: &str) -> Vec<String> {
        rows(db, sql).into_iter().map(|r| r.join(",")).collect()
    }

    /// ROADMAP M3.7: a recursive WITH query's computed text column is as
    /// wide as its first member's (CONCAT of constants), as MySQL.
    #[test]
    fn recursive_computed_width() {
        let db = Mem::default();
        let sel = |sql: &str| {
            let Stmt::Select(s) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            crate::query::select(&s, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &Session { database: "app".into(), ..Default::default() }).map(|rs| rs.rows.into_iter().map(|r| r[0].to_text().unwrap_or_default()).collect::<Vec<_>>())
        };
        let e = sel("WITH RECURSIVE c(n) AS (SELECT CONCAT('a', 'b') UNION ALL SELECT CONCAT(n, 'c') FROM c WHERE LENGTH(n) < 5) SELECT n FROM c").unwrap_err();
        assert_eq!(e, "Data too long for column 'n' at row 1");
        assert_eq!(sel("WITH RECURSIVE c(n) AS (SELECT CONCAT('a', REPEAT(' ', 4)) UNION ALL SELECT CONCAT(TRIM(n), 'b') FROM c WHERE LENGTH(TRIM(n)) < 5) SELECT TRIM(n) FROM c").unwrap(), vec!["a", "ab", "abb", "abbb", "abbbb"]);
        assert!(sel("WITH RECURSIVE c(n) AS (SELECT CONCAT_WS('-', 'a', 1) UNION ALL SELECT CONCAT(n, 'x') FROM c WHERE LENGTH(n) < 4) SELECT n FROM c").unwrap_err().contains("at row 1"));
        assert!(sel("WITH RECURSIVE c(n) AS (SELECT LPAD('a', 6, '.') UNION ALL SELECT CONCAT('b', n) FROM c WHERE n LIKE '.%') SELECT n FROM c").unwrap_err().contains("at row 1"));
        assert_eq!(sel("WITH RECURSIVE c(n) AS (SELECT UPPER(CONCAT('a', NULL, 'bcd')) UNION ALL SELECT SUBSTRING(n, 2) FROM c WHERE LENGTH(n) > 1) SELECT COUNT(*) FROM c").unwrap(), vec!["1"]);
    }

    /// P192: a derived table's or WITH query's column of `x COLLATE c`
    /// keeps the explicit collation, which decides over a column's.
    #[test]
    fn derived_explicit_collation() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        run(&db, "CREATE TABLE rw (id INT PRIMARY KEY, v VARCHAR(10) COLLATE utf8mb4_bin, g VARCHAR(10) COLLATE utf8mb4_general_ci, flag INT)").unwrap();
        run(&db, "INSERT INTO rw VALUES (1, 'A', 'a', 0)").unwrap();
        assert_eq!(r("SELECT b.v = x.v FROM rw b JOIN (SELECT 'a' COLLATE utf8mb4_general_ci AS v) x"), vec!["1"]);
        assert_eq!(r("SELECT b.v = 'a' COLLATE utf8mb4_general_ci, b.v = b.g FROM rw b"), vec!["1,0"]);
        assert_eq!(r("SELECT b.v = x.v FROM rw b JOIN (SELECT 'a' AS v) x"), vec!["0"]);
        assert_eq!(r("WITH x AS (SELECT 'a' COLLATE utf8mb4_general_ci AS v) SELECT b.v = x.v FROM rw b, x"), vec!["1"]);
        assert_eq!(r("SELECT (SELECT b.v = x.v FROM (SELECT 'a' COLLATE utf8mb4_general_ci v) x) FROM rw b"), vec!["1"]);
        assert_eq!(run(&db, "UPDATE rw b SET flag = 3 WHERE (SELECT (SELECT b.v = x.v FROM (SELECT 'a' COLLATE utf8mb4_general_ci v) x) FROM (SELECT 1 j) y)").unwrap().affected, 1);
        assert_eq!(r("SELECT flag FROM rw"), vec!["3"]);
        // An outer _bin column is still a column's collation, not a COLLATE.
        assert_eq!(r("SELECT (SELECT (SELECT b.v = 'a') FROM (SELECT 1 j) y) FROM rw b"), vec!["0"]);
        // Two explicit ones that differ: MySQL's 1267.
        assert!(rows_err(&db, "SELECT x.v = y.v FROM (SELECT 'a' COLLATE utf8mb4_general_ci AS v) x, (SELECT 'A' COLLATE utf8mb4_bin AS v) y").contains("Illegal mix"));
    }

    fn rows_err(db: &Mem, sql: &str) -> String {
        let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!("{}", sql) };
        crate::query::select(&sel, &Catalog::load(db).unwrap(), db, &mut Ctx::new(0, 1), &Session { database: "app".into(), ..Default::default() }).map(|_| String::new()).unwrap_or_else(|e| e)
    }

    #[test]
    fn a_text_bound_in_a_check_uses_the_writing_session() {
        let db = Mem::default();
        run(&db, "CREATE TABLE r (id INT PRIMARY KEY, d DATE, s VARCHAR(20), CHECK(d BETWEEN s AND '2024-05-13'))").unwrap();
        let cat = Catalog::load(&db).unwrap();
        let values = (1..=300).map(|id| format!("({},'2024-01-01','x')", id)).collect::<Vec<_>>();
        let sql = format!("INSERT INTO r VALUES {}", values.join(","));
        let stmt = crate::parse_script(&sql).unwrap().remove(0).stmt;
        let Stmt::Insert(ins) = &stmt else { unreachable!() };
        for lax in [false, true, false] {
            let s = Session { database: "app".into(), lax, ..Default::default() };
            let mut ctx = Ctx::new(1_798_329_600_000_000, 42);
            let statement = execute(&stmt, &sql, &cat, &db, &mut ctx, &s);
            let chunks = insert_rows(ins, &ins.rows, &cat, &db, &mut ctx, &s, &mut Batch::default());
            let parallel = prepare_insert(ins, &cat, &s, &ctx.now, 4, 7);
            assert_eq!(statement.is_ok(), lax);
            assert_eq!(chunks.is_ok(), lax);
            if lax {
                // The warning from the invalid bound requires serial reporting.
                assert!(parallel.unwrap().is_none());
            } else {
                let message = statement.err().unwrap();
                assert!(message.contains("Check constraint"), "{message}");
                assert_eq!(chunks.err().as_ref(), Some(&message));
                assert_eq!(parallel.err().as_ref(), Some(&message));
            }
        }
    }

    /// The Peacekeeper runs a long INSERT in pieces: the rows of a table
    /// without a primary key still get ids of their own, and an error says
    /// the row's number in the statement.
    #[test]
    fn a_long_insert_in_pieces() {
        let db = Mem::default();
        run(&db, "CREATE TABLE np (a INT)").unwrap();
        let cat = Catalog::load(&db).unwrap();
        let pieces = |sql: &str, seed: u64| {
            let Stmt::Insert(ins) = crate::parse_script(sql).unwrap().remove(0).stmt else { unreachable!() };
            let (mut ctx, mut b) = (Ctx::new(1_798_329_600_000_000, seed), Batch::default());
            ins.rows.chunks(2).try_for_each(|r| insert_rows(&ins, r, &cat, &db, &mut ctx, &Session { database: "app".into(), ..Default::default() }, &mut b).map(drop)).map(|_| b)
        };
        db.apply(&pieces("INSERT INTO np VALUES (5), (4), (3), (2), (1)", 42).unwrap());
        assert_eq!(rows(&db, "SELECT a FROM np").concat(), vec!["5", "4", "3", "2", "1"]);
        assert_eq!(pieces("INSERT INTO np VALUES (5), (4), (3), (1, 2)", 44).err().as_deref(), Some("Column count doesn't match value count at row 4"));
    }

    /// M5.3: a table without a primary key: its rows keyed by a hidden id
    /// that no statement and no listing shows.
    #[test]
    fn table_without_primary_key() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        run(&db, "CREATE TABLE np (a INT, b VARCHAR(5), KEY (b))").unwrap();
        run(&db, "INSERT INTO np VALUES (1, 'x'), (1, 'x'), (2, NULL)").unwrap();
        run(&db, "INSERT INTO np (b) VALUES ('z')").unwrap();
        assert_eq!(r("SELECT * FROM np"), vec!["1,x", "1,x", "2,NULL", "NULL,z"], "in the order written");
        assert_eq!(r("SELECT np.* FROM np WHERE b = 'x'"), vec!["1,x", "1,x"]);
        assert_eq!(run(&db, "UPDATE np SET b = 'y' WHERE a = 1 LIMIT 1").unwrap().affected, 1);
        assert_eq!(r("SELECT a, b FROM np ORDER BY a, b"), vec!["NULL,z", "1,x", "1,y", "2,NULL"]);
        assert_eq!(run(&db, "DELETE FROM np WHERE a = 1 LIMIT 1").unwrap().affected, 1);
        assert_eq!(r("SELECT COUNT(*) FROM np"), vec!["3"]);
        assert!(run(&db, "INSERT INTO np VALUES (1, 'x', 'q')").is_err(), "no third column to fill");
        // Listings show only its own columns, and no PRIMARY KEY.
        let cat = Catalog::load(&db).unwrap();
        let t = cat.get("app.np").unwrap();
        assert!(t.hidden_key() && t.shown().len() == 2);
        let ddl = crate::describe::create_table(&cat, t);
        assert!(!ddl.contains("PRIMARY") && !ddl.contains('\u{0}'), "{}", ddl);
        assert_eq!(r("SELECT COUNT(*) FROM information_schema.columns WHERE table_name = 'np'"), vec!["2"]);
        assert_eq!(r("SELECT COUNT(*) FROM information_schema.statistics WHERE table_name = 'np' AND index_name = 'PRIMARY'"), vec!["0"]);
        // ALTER keeps the ids, gives new ones when a key goes, drops them
        // when one comes.
        run(&db, "ALTER TABLE np ADD COLUMN c INT DEFAULT 5").unwrap();
        assert_eq!(r("SELECT a, b, c FROM np ORDER BY a, b"), vec!["NULL,z,5", "1,x,5", "2,NULL,5"]);
        run(&db, "UPDATE np SET a = 3 WHERE a IS NULL").unwrap();
        run(&db, "ALTER TABLE np ADD PRIMARY KEY (a)").unwrap();
        assert!(!Catalog::load(&db).unwrap().get("app.np").unwrap().hidden_key());
        assert_eq!(r("SELECT * FROM np ORDER BY a"), vec!["1,x,5", "2,NULL,5", "3,z,5"]);
        run(&db, "ALTER TABLE np DROP PRIMARY KEY").unwrap();
        run(&db, "INSERT INTO np VALUES (1, 'y', 5)").unwrap();
        assert_eq!(r("SELECT COUNT(*), COUNT(DISTINCT a) FROM np"), vec!["4,3"]);
        // A view over *, CREATE ... SELECT, a key to another table.
        run(&db, "CREATE VIEW nv AS SELECT * FROM np").unwrap();
        assert_eq!(r("SELECT COUNT(*) FROM nv WHERE a = 1"), vec!["2"]);
        run(&db, "CREATE TABLE np3 AS SELECT a, b FROM np").unwrap();
        assert_eq!(r("SELECT COUNT(*) FROM np3"), vec!["4"]);
        run(&db, "CREATE TABLE pp (id INT PRIMARY KEY)").unwrap();
        run(&db, "INSERT INTO pp VALUES (1)").unwrap();
        run(&db, "CREATE TABLE kid (p INT, FOREIGN KEY (p) REFERENCES pp (id) ON DELETE CASCADE)").unwrap();
        run(&db, "INSERT INTO kid VALUES (1), (1)").unwrap();
        assert!(run(&db, "INSERT INTO kid VALUES (2)").is_err());
        run(&db, "DELETE FROM pp").unwrap();
        assert_eq!(r("SELECT COUNT(*) FROM kid"), vec!["0"]);
        // Copied in chunks (ten rows, chunks of three): ids kept, then made.
        run(&db, "CREATE TABLE big (n INT)").unwrap();
        run(&db, "INSERT INTO big VALUES (5), (3), (9), (1), (7), (2), (8), (0), (6), (4)").unwrap();
        run(&db, "ALTER TABLE big ADD COLUMN m INT DEFAULT 1").unwrap();
        assert_eq!(r("SELECT GROUP_CONCAT(n ORDER BY n), SUM(m) FROM big"), vec!["0,1,2,3,4,5,6,7,8,9,10"]);
        assert_eq!(r("SELECT n FROM big LIMIT 4"), vec!["5", "3", "9", "1"], "written order");
        run(&db, "ALTER TABLE big ADD PRIMARY KEY (n)").unwrap();
        run(&db, "ALTER TABLE big DROP PRIMARY KEY").unwrap();
        run(&db, "INSERT INTO big VALUES (1, 1)").unwrap();
        assert_eq!(r("SELECT COUNT(*), COUNT(DISTINCT n) FROM big"), vec!["11,10"]);
        assert_eq!(r("SELECT n FROM big LIMIT 3"), vec!["0", "1", "2"], "the order of the key it lost");
        // A UNIQUE NOT NULL key alone: still no primary key, MySQL's too.
        run(&db, "CREATE TABLE u (a INT NOT NULL UNIQUE, b INT)").unwrap();
        run(&db, "INSERT INTO u VALUES (2, 1), (1, 2)").unwrap();
        assert!(run(&db, "INSERT INTO u VALUES (1, 3)").is_err());
        assert_eq!(r("SELECT * FROM u ORDER BY a"), vec!["1,2", "2,1"]);
    }

    /// M5.3: CREATE TABLE t LIKE u, as MySQL 8.0.45: columns, keys and
    /// checks (renamed t_chk_n in the old names' order), no foreign key
    /// (its index stays), no rows, the counter from 1.
    #[test]
    fn create_table_like() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        run(&db, "CREATE TABLE p (id INT PRIMARY KEY)").unwrap();
        run(&db, "CREATE TABLE src (id INT AUTO_INCREMENT PRIMARY KEY, p INT, v VARCHAR(10) NOT NULL DEFAULT 'q', g INT AS (p * 2), UNIQUE KEY uv (v), CONSTRAINT fp FOREIGN KEY (p) REFERENCES p (id), CHECK (p >= 0), CONSTRAINT named CHECK (v <> 'bad')) AUTO_INCREMENT=50").unwrap();
        run(&db, "INSERT INTO p VALUES (1)").unwrap();
        run(&db, "INSERT INTO src (p, v) VALUES (1, 'a')").unwrap();
        run(&db, "CREATE TABLE cp LIKE src").unwrap();
        run(&db, "CREATE TABLE cp2 (LIKE src)").unwrap();
        assert_eq!(r("SELECT COUNT(*) FROM cp"), vec!["0"]);
        run(&db, "INSERT INTO cp (p, v) VALUES (99, 'z')").unwrap();
        assert_eq!(r("SELECT id, p, v, g FROM cp"), vec!["1,99,z,198"]);
        assert!(run(&db, "INSERT INTO cp (v) VALUES ('bad')").unwrap_err().contains("cp_chk_1"));
        assert!(run(&db, "INSERT INTO cp (v) VALUES ('z')").is_err(), "the unique key came too");
        let cat = Catalog::load(&db).unwrap();
        let ddl = crate::describe::create_table(&cat, cat.get("app.cp").unwrap());
        assert!(ddl.contains("CONSTRAINT `cp_chk_2` CHECK (p >= 0)") && !ddl.contains("FOREIGN") && !ddl.contains("AUTO_INCREMENT=") && ddl.contains("KEY `fp` (`p`)"), "{}", ddl);
        assert!(run(&db, "CREATE TABLE cp LIKE src").unwrap_err().contains("already exists"));
        run(&db, "CREATE TABLE IF NOT EXISTS cp LIKE src").unwrap();
        assert!(run(&db, "CREATE TABLE nx LIKE nothere").unwrap_err().contains("does not exist"));
        run(&db, "CREATE VIEW vw AS SELECT * FROM src").unwrap();
        assert!(run(&db, "CREATE TABLE cv LIKE vw").unwrap_err().ends_with("is not BASE TABLE"));
        // A keyless table stays keyless.
        run(&db, "CREATE TABLE nk (a INT)").unwrap();
        run(&db, "CREATE TABLE cnk LIKE nk").unwrap();
        run(&db, "INSERT INTO cnk VALUES (1), (1)").unwrap();
        assert_eq!(r("SELECT * FROM cnk"), vec!["1", "1"]);
    }

    /// M5.3: ALTER TABLE's ALGORITHM= / LOCK= / FORCE, table options and
    /// CONVERT TO CHARACTER SET, as MySQL 8.0.45.
    #[test]
    fn alter_options_and_convert() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        let ddl = |t: &str| {
            let cat = Catalog::load(&db).unwrap();
            crate::describe::create_table(&cat, cat.get(&format!("app.{}", t)).unwrap())
        };
        run(&db, "CREATE TABLE o (id INT PRIMARY KEY, v VARCHAR(5)) COMMENT='hi'").unwrap();
        run(&db, "INSERT INTO o VALUES (1, 'a')").unwrap();
        run(&db, "ALTER TABLE o ADD COLUMN x INT, ALGORITHM=INPLACE, LOCK=NONE").unwrap();
        run(&db, "ALTER TABLE o ALGORITHM=INSTANT, ADD COLUMN y INT").unwrap();
        run(&db, "ALTER TABLE o FORCE").unwrap();
        assert_eq!(run(&db, "ALTER TABLE o ALGORITHM=FAST").unwrap_err(), "Unknown ALGORITHM 'FAST'");
        assert_eq!(run(&db, "ALTER TABLE o LOCK=ALL").unwrap_err(), "Unknown LOCK type 'ALL'");
        run(&db, "ALTER TABLE o ENGINE=InnoDB COMMENT='new' ROW_FORMAT=DYNAMIC").unwrap();
        assert_eq!(r("SELECT * FROM o"), vec!["1,a,NULL,NULL"]);
        assert!(ddl("o").ends_with("COMMENT='new'") && !ddl("o").contains("AUTO_INCREMENT="), "{}", ddl("o"));
        // AUTO_INCREMENT=n: the next id is n, never one already used.
        run(&db, "CREATE TABLE ai (id INT AUTO_INCREMENT PRIMARY KEY, v INT)").unwrap();
        run(&db, "INSERT INTO ai (v) VALUES (1), (2)").unwrap();
        run(&db, "ALTER TABLE ai AUTO_INCREMENT=100").unwrap();
        run(&db, "INSERT INTO ai (v) VALUES (3)").unwrap();
        run(&db, "ALTER TABLE ai AUTO_INCREMENT=5").unwrap();
        run(&db, "INSERT INTO ai (v) VALUES (4)").unwrap();
        assert_eq!(r("SELECT id FROM ai ORDER BY id"), vec!["1", "2", "100", "101"]);
        // A new default: columns there are keep theirs.
        run(&db, "CREATE TABLE cv (id INT PRIMARY KEY, v VARCHAR(5), t TEXT) DEFAULT CHARSET=latin1").unwrap();
        run(&db, "INSERT INTO cv VALUES (1, 'é', 'X')").unwrap();
        run(&db, "ALTER TABLE cv DEFAULT CHARACTER SET utf8mb4").unwrap();
        assert!(ddl("cv").contains("`v` varchar(5) CHARACTER SET latin1 COLLATE latin1_swedish_ci DEFAULT NULL") && ddl("cv").contains("DEFAULT CHARSET=utf8mb4"), "{}", ddl("cv"));
        // CONVERT TO: every text column, TEXT grown where characters widen.
        run(&db, "ALTER TABLE cv CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_bin").unwrap();
        let d = ddl("cv");
        assert!(d.contains("`v` varchar(5) COLLATE utf8mb4_bin DEFAULT NULL") && d.contains("`t` mediumtext COLLATE utf8mb4_bin") && d.contains("COLLATE=utf8mb4_bin"), "{}", d);
        assert_eq!(r("SELECT id FROM cv WHERE v = 'É'"), Vec::<String>::new(), "now binary");
        assert_eq!(r("SELECT id FROM cv WHERE v = 'é' AND t = 'X'"), vec!["1"]);
        run(&db, "ALTER TABLE cv CONVERT TO CHARACTER SET utf8mb4").unwrap();
        assert_eq!(r("SELECT id FROM cv WHERE v = 'É'"), vec!["1"], "folded again");
        assert!(run(&db, "ALTER TABLE cv CONVERT TO CHARACTER SET utf8mb4 COLLATE latin1_bin").unwrap_err().contains("is not valid for CHARACTER SET"));
        // A default with an accent, a generated column's COLLATE stay as they are.
        run(&db, "CREATE TABLE g (id INT PRIMARY KEY, a VARCHAR(5) DEFAULT 'é' CHARACTER SET latin1, b VARCHAR(9) AS (CONCAT(a, 'x') COLLATE utf8mb4_bin))").unwrap();
        run(&db, "ALTER TABLE g CONVERT TO CHARACTER SET utf8mb4").unwrap();
        assert!(ddl("g").contains("DEFAULT 'é'") && ddl("g").contains("COLLATE utf8mb4_bin"), "{}", ddl("g"));
    }

    /// M5.3: keys on expressions (KEY ((LOWER(v)))), as MySQL 8.0.45:
    /// a hidden column of the expression, kept by every write, read by a
    /// query that names the expression.
    #[test]
    fn expression_indexes() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        let ddl = |t: &str| {
            let cat = Catalog::load(&db).unwrap();
            crate::describe::create_table(&cat, cat.get(&format!("app.{}", t)).unwrap())
        };
        run(&db, "CREATE TABLE fx (id INT PRIMARY KEY, v VARCHAR(20), j JSON, n INT, KEY lv ((LOWER(v))), UNIQUE KEY un ((n * 2)), KEY jc ((CAST(j->>'$.a' AS CHAR(10))), id))").unwrap();
        run(&db, "INSERT INTO fx VALUES (1, 'Abc', '{\"a\":\"x\"}', 1), (2, 'abc', '{\"a\":\"y\"}', 2), (3, 'Q', '{\"a\":\"x\"}', 3)").unwrap();
        assert!(run(&db, "INSERT INTO fx VALUES (4, 'z', NULL, 1)").unwrap_err().starts_with("Duplicate entry '2' for key"));
        assert_eq!(r("SELECT * FROM fx WHERE id = 1"), vec!["1,Abc,{\"a\": \"x\"},1"], "no hidden column in *");
        assert_eq!(r("SELECT id FROM fx WHERE LOWER(v) = 'abc' ORDER BY id"), vec!["1", "2"]);
        assert_eq!(r("SELECT id FROM fx WHERE fx.n * 2 = 4"), vec!["2"]);
        assert_eq!(r("SELECT id FROM fx WHERE CAST(j->>'$.a' AS CHAR(10)) = 'x' ORDER BY id"), vec!["1", "3"]);
        let cat = Catalog::load(&db).unwrap();
        let t = cat.get("app.fx").unwrap();
        assert_eq!(t.shown().len(), 4);
        assert!(run(&db, "UPDATE fx SET n = 2 WHERE id = 3").unwrap_err().starts_with("Duplicate entry '4'"));
        run(&db, "UPDATE fx SET n = 10, v = 'QQ' WHERE id = 3").unwrap();
        assert_eq!(r("SELECT id FROM fx WHERE LOWER(v) = 'qq'"), vec!["3"], "the key follows an UPDATE");
        assert_eq!(r("SELECT id FROM fx WHERE n * 2 = 20"), vec!["3"]);
        // MySQL's refusals.
        assert!(run(&db, "CREATE TABLE b1 (id INT PRIMARY KEY, v INT, KEY ((v)))").unwrap_err().starts_with("Functional index on a column"));
        assert!(run(&db, "CREATE TABLE b2 (id INT PRIMARY KEY, v INT, KEY ((v + RAND())))").unwrap_err().contains("contains a disallowed function"));
        assert_eq!(run(&db, "CREATE TABLE b3 (a INT, b INT, PRIMARY KEY ((a + b)))").unwrap_err(), "The primary key cannot be a functional index");
        // ALTER: added keys fill from the rows there are; columns read stay.
        run(&db, "CREATE INDEX ix2 ON fx ((UPPER(v)))").unwrap();
        run(&db, "ALTER TABLE fx ADD INDEX ix3 ((n + 1)), ADD COLUMN w INT").unwrap();
        assert_eq!(r("SELECT id FROM fx WHERE UPPER(v) = 'ABC' ORDER BY id"), vec!["1", "2"]);
        assert_eq!(r("SELECT id FROM fx WHERE n + 1 = 11"), vec!["3"]);
        assert!(run(&db, "ALTER TABLE fx DROP COLUMN n").unwrap_err().contains("has a functional index dependency"));
        assert!(run(&db, "ALTER TABLE fx RENAME COLUMN v TO vv").unwrap_err().contains("has a functional index dependency"));
        run(&db, "ALTER TABLE fx DROP INDEX lv, DROP INDEX ix2").unwrap();
        assert_eq!(r("SELECT id FROM fx WHERE LOWER(v) = 'abc' ORDER BY id"), vec!["1", "2"]);
        let d = ddl("fx");
        assert!(d.contains("UNIQUE KEY `un` ((n * 2))") && d.contains("KEY `ix3` ((n + 1))") && d.contains("`w` int DEFAULT NULL") && !d.contains("lv"), "{}", d);
        // Without a primary key: the row id stays the hidden key.
        run(&db, "CREATE TABLE k (v INT, KEY ((v + 1)))").unwrap();
        run(&db, "INSERT INTO k VALUES (1), (2), (2)").unwrap();
        assert_eq!(r("SELECT * FROM k WHERE v + 1 = 3"), vec!["2", "2"]);
        assert!(ddl("k").contains("KEY `functional_index` ((v + 1))"), "{}", ddl("k"));
    }

    /// P228: a hidden column (a keyless table's row id, a key's expression)
    /// cannot be named: a NUL in a name is a syntax error, as MySQL (1064),
    /// and name look-up passes hidden columns by.
    /// P443: marks of nadb's own in what a user writes: the name of a column
    /// out of a text, a table's COMMENT, a time, a key's COMMENT. (As MySQL
    /// 8.0.45.)
    #[test]
    fn what_looks_like_a_mark_of_nadbs_is_the_users() {
        let db = crate::testkit::Db::new();
        assert_eq!(db.q("SELECT * FROM (SELECT '\\0row', 2) q"), "\0row|2");
        assert_eq!(db.q("SELECT * FROM (SELECT 1 AS '\\0row', 2 b) q"), "1|2");
        assert_eq!(db.q("SELECT q.`fx` FROM (SELECT 1 AS '\\0fx') q"), "1");
        assert_eq!(db.q("SELECT ADDTIME('10:00:00', '\u{1}2024-01-01')"), "NULL");
        db.ok("CREATE TABLE ex (s VARCHAR(20), d DATE) COMMENT '\\0explicit:s'");
        db.ok("INSERT INTO ex VALUES ('a', '2024-01-02'), ('A', NULL)");
        assert_eq!(db.q("SELECT COUNT(*) FROM ex JOIN (SELECT 'A' COLLATE utf8mb4_bin v) x ON ex.s = x.v"), "1");
        assert_eq!(db.q("SELECT ADDTIME('10:00:00', d) FROM ex WHERE d IS NOT NULL"), "58:00:00");
        // (The key goes when another takes its place only if nadb made it.)
        db.ok("CREATE TABLE pa (id INT PRIMARY KEY)");
        db.ok("CREATE TABLE ch (id INT PRIMARY KEY, p INT, q INT, KEY kp (p) COMMENT '/*nadb:fk*/', FOREIGN KEY (p) REFERENCES pa (id))");
        db.ok("ALTER TABLE ch ADD KEY kpq (p, q)");
        assert!(db.q("SHOW CREATE TABLE ch").contains("KEY `kp` "));
        for (t, more) in [("c1", ""), ("c2", ", FOREIGN KEY (q) REFERENCES pa (id)")] {
            db.ok(&format!("CREATE TABLE {} (id INT PRIMARY KEY, p INT, q INT, KEY /*nadb:fk*/ kp (p), FOREIGN KEY (p) REFERENCES pa (id){})", t, more));
            db.ok(&format!("ALTER TABLE {} ADD KEY kpq (p, q)", t));
            assert!(db.q(&format!("SHOW CREATE TABLE {}", t)).contains("KEY `kp` "));
        }
    }

    #[test]
    fn hidden_columns_cannot_be_named() {
        let db = Mem::default();
        run(&db, "CREATE TABLE np (a INT)").unwrap();
        run(&db, "INSERT INTO np VALUES (1), (1)").unwrap();
        for sql in [
            "SELECT HEX(`\u{0}row`) FROM np",
            "SELECT `np`.`\u{0}row` FROM np",
            "SELECT a FROM np ORDER BY `\u{0}row`",
            "SELECT a AS `x\u{0}y` FROM np",
            "INSERT INTO np (a, `\u{0}row`) VALUES (3, X'0102')",
            "REPLACE INTO np (a, `\u{0}row`) VALUES (4, X'0102')",
            "UPDATE np SET `\u{0}row` = X'01'",
            "CREATE TABLE `t\u{0}` (a INT)",
            "CREATE VIEW v AS SELECT `\u{0}row` FROM np",
        ] {
            let e = crate::parse_script(sql).map(|_| ()).unwrap_err();
            assert!(e.to_string().contains("NUL"), "{}: {}", sql.escape_debug(), e);
        }
        // A NUL in a string is a character like any other.
        assert_eq!(rows(&db, "SELECT LENGTH('a\u{0}b')"), vec![vec!["3".to_string()]]);
        // (And the look-up refuses one, whatever the way in.)
        let cat = Catalog::load(&db).unwrap();
        let t = cat.get("app.np").unwrap();
        assert!(t.column(crate::catalog::HIDDEN_ROW).is_none() && t.columns.len() == 2);
    }

    /// P242, P243: a key on an expression refuses what MySQL refuses there
    /// (the list of CHECK and generated columns, also inside a CAST), and
    /// its column has the expression's type, all arguments told.
    #[test]
    fn expression_keys_refuse_and_type_as_mysql() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        for (sql, e) in [
            ("CREATE TABLE v1 (id INT PRIMARY KEY, KEY rb ((CAST(RANDOM_BYTES(4) AS BINARY(4)))))", "Expression of functional index 'rb' contains a disallowed function."),
            ("CREATE TABLE v2 (id INT PRIMARY KEY, KEY cr ((CAST(CURRENT_ROLE() AS CHAR(50)))))", "Expression of functional index 'cr' contains a disallowed function."),
            ("CREATE TABLE v3 (id INT PRIMARY KEY, KEY ((CAST(CURRENT_USER() AS CHAR(40)))))", "Expression of functional index 'functional_index' contains a disallowed function."),
            ("CREATE TABLE v4 (id INT PRIMARY KEY, x VARCHAR(9), KEY ((CAST(SYSDATE() AS CHAR(5)))))", "Expression of functional index 'functional_index' contains a disallowed function."),
            ("CREATE TABLE v5 (id INT PRIMARY KEY, x VARCHAR(9), KEY ((CAST(@a AS CHAR(5)))))", "Default value expression of column 'functional_index' cannot refer user or system variables."),
            ("CREATE TABLE v6 (id INT PRIMARY KEY, g VARBINARY(4) AS (RANDOM_BYTES(4)))", "Expression of generated column 'g' contains a disallowed function: random_bytes."),
        ] {
            assert_eq!(run(&db, sql).unwrap_err(), e, "{}", sql);
        }
        run(&db, "CREATE TABLE d (id INT PRIMARY KEY, d VARBINARY(4) DEFAULT (RANDOM_BYTES(4)))").unwrap();
        // IFNULL(int, text) is text: both rows go in, the key finds them.
        run(&db, "CREATE TABLE m (id INT PRIMARY KEY, a INT, b VARCHAR(8), KEY f ((IFNULL(a, b))), KEY g ((COALESCE(b, a))))").unwrap();
        run(&db, "INSERT INTO m VALUES (1, NULL, 'abc'), (2, 5, NULL), (3, NULL, NULL)").unwrap();
        assert_eq!(r("SELECT id FROM m WHERE IFNULL(a, b) = 'abc'"), vec!["1"]);
        assert_eq!(r("SELECT id FROM m WHERE COALESCE(b, a) = '5'"), vec!["2"]);
        run(&db, "CREATE TABLE n (id INT PRIMARY KEY, a INT, d DOUBLE, KEY f ((COALESCE(a, d))), KEY h ((IF(a > 0, a, d))))").unwrap();
        run(&db, "INSERT INTO n VALUES (1, NULL, 2.5), (2, 3, NULL)").unwrap();
        assert_eq!(r("SELECT id FROM n WHERE COALESCE(a, d) = 2.5"), vec!["1"]);
    }

    /// P236, P238, P239: character sets that mean something, as MySQL
    /// 8.0.45: a column refuses what its set cannot hold (1366), CONVERT TO
    /// binary makes byte columns, a key's two sides must go together (3780).
    #[test]
    fn character_sets_hold_their_characters() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        let ddl = |t: &str| {
            let cat = Catalog::load(&db).unwrap();
            crate::describe::create_table(&cat, cat.get(&format!("app.{}", t)).unwrap())
        };
        run(&db, "CREATE TABLE a (id INT PRIMARY KEY, v VARCHAR(10) CHARACTER SET ascii, l VARCHAR(10) CHARACTER SET latin1, m VARCHAR(10) CHARACTER SET utf8mb3)").unwrap();
        run(&db, "CREATE TABLE gx (id INT PRIMARY KEY, m VARCHAR(10), g VARCHAR(10) CHARACTER SET ascii AS (UPPER(m)))").unwrap();
        for (sql, e) in [
            ("INSERT INTO a (id, v) VALUES (1, 'é')", "Incorrect string value: '\\xC3\\xA9' for column 'v' at row 1"),
            ("INSERT INTO a (id, l) VALUES (1, '中')", "Incorrect string value: '\\xE4\\xB8\\xAD' for column 'l' at row 1"),
            ("INSERT INTO a (id, m) VALUES (1, '😀')", "Incorrect string value: '\\xF0\\x9F\\x98\\x80' for column 'm' at row 1"),
            ("INSERT INTO a (id, v) VALUES (1, 'ab'), (2, 'cé1234567')", "Incorrect string value: '\\xC3\\xA91234...' for column 'v' at row 2"),
            ("INSERT INTO gx (id, m) VALUES (1, 'ñ')", "Incorrect string value: '\\xC3\\x91' for column 'g' at row 1"),
        ] {
            assert_eq!(run(&db, sql).unwrap_err(), e, "{}", sql);
        }
        // latin1 is Windows-1252: é and € fit; utf8mb3 holds 中.
        run(&db, "INSERT INTO a (id, l, m) VALUES (1, 'é€Ÿ', '中')").unwrap();
        assert!(run(&db, "UPDATE a SET v = 'ñ' WHERE id = 1").unwrap_err().ends_with("for column 'v' at row 1"));
        assert_eq!(r("SELECT CONVERT('aé' USING ascii), CAST('é中' AS CHAR CHARACTER SET latin1), CONVERT('😀' USING utf8mb3)"), vec!["a?,é?,?"]);
        // ALTER into a set the rows do not fit: refused, the table as it was.
        run(&db, "CREATE TABLE u (id INT PRIMARY KEY, v VARCHAR(10))").unwrap();
        run(&db, "INSERT INTO u VALUES (1, 'é'), (2, 'abc')").unwrap();
        assert_eq!(run(&db, "ALTER TABLE u CONVERT TO CHARACTER SET ascii").unwrap_err(), "Incorrect string value: '\\xC3\\xA9' for column 'v' at row 1");
        assert!(run(&db, "ALTER TABLE u MODIFY v VARCHAR(10) CHARACTER SET ascii").unwrap_err().starts_with("Incorrect string value"));
        run(&db, "DELETE FROM u WHERE id = 1").unwrap();
        run(&db, "ALTER TABLE u CONVERT TO CHARACTER SET ascii").unwrap();
        assert!(run(&db, "INSERT INTO u VALUES (3, 'é')").unwrap_err().starts_with("Incorrect string value"));
        // To binary: byte types; latin1 text its own bytes.
        run(&db, "CREATE TABLE b (id INT PRIMARY KEY, c CHAR(3), v VARCHAR(10) CHARACTER SET latin1, t TEXT, e ENUM('x','y'))").unwrap();
        run(&db, "INSERT INTO b VALUES (1, 'Ab', 'é', 'Ab', 'x')").unwrap();
        run(&db, "ALTER TABLE b CONVERT TO CHARACTER SET binary").unwrap();
        let d = ddl("b");
        assert!(d.contains("`c` binary(3) DEFAULT NULL") && d.contains("`v` varbinary(10) DEFAULT NULL") && d.contains("`t` blob") && d.contains("`e` enum('x','y')") && d.ends_with("DEFAULT CHARSET=binary"), "{}", d);
        assert_eq!(r("SELECT HEX(c), HEX(v), HEX(t), e FROM b"), vec!["416200,E9,4162,x"]);
        // A key's sides: one size and sign, one set and collation.
        run(&db, "CREATE TABLE fp (i INT PRIMARY KEY, s VARCHAR(10) COLLATE utf8mb4_bin UNIQUE, d DECIMAL(5,2) UNIQUE)").unwrap();
        for sql in [
            "CREATE TABLE f1 (x BIGINT, FOREIGN KEY (x) REFERENCES fp (i))",
            "CREATE TABLE f2 (x INT UNSIGNED, FOREIGN KEY (x) REFERENCES fp (i))",
            "CREATE TABLE f4 (x VARCHAR(10) COLLATE utf8mb4_general_ci, FOREIGN KEY (x) REFERENCES fp (s))",
            "CREATE TABLE f7 (x VARCHAR(10), FOREIGN KEY (x) REFERENCES fp (i))",
        ] {
            assert!(run(&db, sql).unwrap_err().ends_with("_ibfk_1' are incompatible."), "{}", sql);
        }
        for sql in ["CREATE TABLE f3 (x VARCHAR(20) COLLATE utf8mb4_bin, FOREIGN KEY (x) REFERENCES fp (s))", "CREATE TABLE f5 (x CHAR(10) COLLATE utf8mb4_bin, FOREIGN KEY (x) REFERENCES fp (s))", "CREATE TABLE f6 (x DECIMAL(6,2), FOREIGN KEY (x) REFERENCES fp (d))"] {
            run(&db, sql).unwrap();
        }
        assert_eq!(run(&db, "ALTER TABLE fp CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci").unwrap_err(), "Referencing column 'x' and referenced column 's' in foreign key constraint 'f3_ibfk_1' are incompatible.");
        assert!(run(&db, "ALTER TABLE f3 CONVERT TO CHARACTER SET latin1").unwrap_err().ends_with("are incompatible."));
        run(&db, "ALTER TABLE fp CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_bin").unwrap();
        // With checks off it is taken, as MySQL.
        let off = Session { database: "app".into(), no_fk_checks: true, ..std::default::Default::default() };
        run_as(&db, "ALTER TABLE fp CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci", &off).unwrap();
    }

    /// M5.3: a view of one table (or for UPDATE a join) is written through,
    /// WITH CHECK OPTION keeps the rows within its WHERE, as MySQL.
    #[test]
    fn views_are_written_through() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        run(&db, "CREATE TABLE b (id INT PRIMARY KEY, n INT, s VARCHAR(9) DEFAULT 'd', k INT)").unwrap();
        run(&db, "INSERT INTO b VALUES (1, 1, 'a', 1), (2, 2, 'b', 1), (3, 30, 'c', 2)").unwrap();
        run(&db, "CREATE VIEW v1 AS SELECT id, n, s AS label FROM b WHERE k = 1").unwrap();
        run(&db, "UPDATE v1 SET label = 'A', n = n + 10").unwrap();
        assert_eq!(r("SELECT id, n, s FROM b ORDER BY id"), vec!["1,11,A", "2,12,A", "3,30,c"]);
        run(&db, "DELETE FROM v1 WHERE id = 2").unwrap();
        run(&db, "INSERT INTO v1 (id, n, label) VALUES (5, 7, 'x')").unwrap();
        assert_eq!(r("SELECT id, n, s, k FROM b ORDER BY id"), vec!["1,11,A,1", "3,30,c,2", "5,7,x,NULL"]);
        // Expressions and aggregates.
        run(&db, "CREATE VIEW v2 AS SELECT id, n * 2 AS dbl FROM b").unwrap();
        assert_eq!(run(&db, "UPDATE v2 SET dbl = 1").unwrap_err(), "Column 'dbl' is not updatable");
        assert_eq!(run(&db, "INSERT INTO v2 (id) VALUES (9)").unwrap_err(), "The target table v2 of the INSERT is not insertable-into");
        run(&db, "CREATE VIEW v3 AS SELECT k, COUNT(*) c FROM b GROUP BY k").unwrap();
        assert_eq!(run(&db, "DELETE FROM v3").unwrap_err(), "The target table v3 of the DELETE is not updatable");
        assert_eq!(run(&db, "CREATE VIEW v4 AS SELECT k, COUNT(*) c FROM b GROUP BY k WITH CHECK OPTION").unwrap_err(), "CHECK OPTION on non-updatable view 'app.v4'");
        // CHECK OPTION: LOCAL checks the view's own WHERE, CASCADED all.
        run(&db, "CREATE VIEW w1 AS SELECT id, n FROM b WHERE n < 100").unwrap();
        run(&db, "CREATE VIEW w2 AS SELECT id, n FROM w1 WHERE n > 0 WITH LOCAL CHECK OPTION").unwrap();
        run(&db, "CREATE VIEW w3 AS SELECT id, n FROM w1 WHERE n > 0 WITH CASCADED CHECK OPTION").unwrap();
        run(&db, "INSERT INTO w2 VALUES (10, 500)").unwrap();
        assert_eq!(run(&db, "INSERT INTO w2 VALUES (11, -1)").unwrap_err(), "CHECK OPTION failed 'app.w2'");
        assert_eq!(run(&db, "INSERT INTO w3 VALUES (12, 500)").unwrap_err(), "CHECK OPTION failed 'app.w3'");
        assert_eq!(run(&db, "UPDATE w3 SET n = 0 WHERE id = 1").unwrap_err(), "CHECK OPTION failed 'app.w3'");
        assert_eq!(r("SELECT TABLE_NAME, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_NAME IN ('v3', 'w2', 'w3') ORDER BY 1"), vec!["v3,NONE,NO", "w2,LOCAL,YES", "w3,CASCADED,YES"]);
        // Joins: one table per UPDATE; never DELETE.
        run(&db, "CREATE TABLE c (id INT PRIMARY KEY, bid INT, t VARCHAR(5))").unwrap();
        run(&db, "INSERT INTO c VALUES (1, 1, 'one')").unwrap();
        run(&db, "CREATE VIEW vj AS SELECT b.id, b.n, c.t FROM b JOIN c ON c.bid = b.id").unwrap();
        run(&db, "UPDATE vj SET t = 'ONE' WHERE id = 1").unwrap();
        assert_eq!(r("SELECT t FROM c"), vec!["ONE"]);
        assert_eq!(run(&db, "UPDATE vj SET t = 'x', n = 0").unwrap_err(), "Can not modify more than one base table through a join view 'app.vj'");
        assert_eq!(run(&db, "DELETE FROM vj").unwrap_err(), "Can not delete from join view 'app.vj'");
        // A view next to a table of its table's name.
        run(&db, "CREATE TABLE o (id INT PRIMARY KEY, x INT)").unwrap();
        run(&db, "INSERT INTO o VALUES (1, 99)").unwrap();
        run(&db, "UPDATE o AS b JOIN w1 ON w1.id = b.id SET w1.n = b.x").unwrap();
        assert_eq!(r("SELECT n FROM b WHERE id = 1"), vec!["99"]);
        // A write through a view takes its right on what is under it, for
        // the definer: w2 (over w1 over b) is UPDATE on w1 and on b.
        let cat = Catalog::load(&db).unwrap();
        let st = crate::parse_script("UPDATE w2 SET n = 1").unwrap().remove(0).stmt;
        let needs: Vec<String> = crate::views::write_needs(&st, &cat, &Session { database: "app".into(), ..Default::default() }).into_iter().map(|n| format!("{} {} {}", n.view, n.table, n.privilege)).collect();
        assert_eq!(needs, ["app.w2 app.w1 UPDATE", "app.w1 app.b UPDATE"]);
    }

    /// A write through a view reads, asks for and writes only what the view
    /// shows, as MySQL: with rights on the view alone, `SET shown = hidden`
    /// gave away a column of the table under it.
    #[test]
    fn a_write_through_a_view_names_only_what_it_shows() {
        let db = Mem::default();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        for sql in [
            "CREATE TABLE b (id INT PRIMARY KEY, k INT, secret INT, `default` INT)",
            "INSERT INTO b VALUES (1, 10, 777, 7), (2, 20, 888, 8)",
            "CREATE TABLE o (id INT PRIMARY KEY, x INT)",
            "INSERT INTO o VALUES (1, 5), (2, 6)",
            "CREATE VIEW v AS SELECT id, k AS kk FROM b WHERE secret > 0",
            "CREATE VIEW vv AS SELECT id, kk AS kkk FROM v",
            "CREATE VIEW turned AS SELECT id, k AS secret FROM b",
            "CREATE VIEW j AS SELECT b.id, b.k, o.x FROM b JOIN o ON o.id = b.id",
        ] {
            run(&db, sql).unwrap();
        }
        let unknown = [
            ("UPDATE v SET kk = secret", "secret", "field list"),
            ("UPDATE v SET kk = v.secret", "v.secret", "field list"),
            ("UPDATE v SET kk = b.secret", "b.secret", "field list"),
            ("UPDATE v SET kk = app.b.secret", "app.b.secret", "field list"),
            ("UPDATE v SET kk = k", "k", "field list"),
            ("UPDATE v SET kk = 1 + IF(secret > 5, 1, 0)", "secret", "field list"),
            ("UPDATE v SET secret = 1", "secret", "field list"),
            ("UPDATE v SET b.secret = 1", "b.secret", "field list"),
            ("UPDATE v SET kk = 5 WHERE secret = 888", "secret", "where clause"),
            ("UPDATE v SET kk = 5 WHERE `default` = 8", "default", "where clause"),
            ("UPDATE v SET kk = 5 ORDER BY secret LIMIT 1", "secret", "order clause"),
            ("UPDATE v SET kk = (SELECT MAX(secret) FROM (SELECT 1 a) d)", "secret", "field list"),
            ("UPDATE v SET kk = (SELECT secret)", "secret", "field list"),
            ("UPDATE v SET kk = 5 WHERE EXISTS (SELECT 1 FROM o WHERE o.x = secret)", "secret", "where clause"),
            ("UPDATE v SET kk = 5 WHERE id IN (SELECT id FROM o WHERE x < (SELECT b.secret))", "b.secret", "where clause"),
            ("UPDATE v JOIN (SELECT 1 a) d SET kk = secret", "secret", "field list"),
            ("UPDATE v JOIN (SELECT * FROM o) d ON d.id = v.id SET kk = secret", "secret", "field list"),
            ("UPDATE v JOIN o ON o.x < secret SET kk = 1", "secret", "on clause"),
            ("UPDATE o JOIN v ON v.id = o.id SET o.x = secret", "secret", "field list"),
            ("UPDATE vv SET kkk = secret", "secret", "field list"),
            ("UPDATE vv SET kkk = kk", "kk", "field list"),
            ("UPDATE j SET k = secret", "secret", "field list"),
            ("UPDATE j SET x = 1 WHERE secret = 777", "secret", "where clause"),
            ("DELETE FROM v WHERE secret = 888", "secret", "where clause"),
            ("DELETE FROM v ORDER BY secret LIMIT 1", "secret", "order clause"),
            ("DELETE v FROM v JOIN o ON o.id = v.id WHERE secret = 888", "secret", "where clause"),
        ];
        for (sql, n, place) in unknown {
            assert_eq!(run(&db, sql).err(), Some(format!("Unknown column '{}' in '{}'", n, place)), "{}", sql);
        }
        run(&db, "CREATE FUNCTION same(x INT) RETURNS INT DETERMINISTIC RETURN x").unwrap();
        // By the body of a derived table, by what a join compares, and by a
        // name that another table has as well.
        run(&db, "CREATE TABLE mine (id INT PRIMARY KEY, secret INT)").unwrap();
        run(&db, "INSERT INTO mine VALUES (1, 1), (2, 888)").unwrap();
        for sql in [
            "UPDATE v JOIN LATERAL (SELECT secret AS a) q SET kk = a",
            "UPDATE v JOIN LATERAL (SELECT b.secret AS a) q SET kk = a",
            "UPDATE v JOIN LATERAL (SELECT 1 AS a WHERE secret = 777) q SET kk = a",
            "UPDATE v JOIN LATERAL (SELECT k AS a) q SET kk = a",
            "UPDATE v JOIN LATERAL (SELECT * FROM (SELECT 1 x) y JOIN LATERAL (SELECT secret) z) q SET kk = 1",
            "DELETE v FROM v JOIN LATERAL (SELECT secret AS a) q WHERE a = 777",
            "UPDATE v LEFT JOIN (SELECT 888 AS secret) d USING (secret) SET secret = v.id + 5",
            "UPDATE v LEFT JOIN mine USING (secret) SET kk = secret",
            "UPDATE v JOIN (SELECT 888 AS secret) d USING (secret) SET kk = 1",
            "DELETE v FROM v JOIN (SELECT 888 AS secret) d USING (secret)",
            "UPDATE v NATURAL JOIN mine SET secret = 999",
            "UPDATE v NATURAL JOIN (SELECT 888 AS secret) d SET kk = 1",
            "DELETE v FROM v NATURAL JOIN (SELECT 888 AS secret) d",
            "UPDATE v JOIN (SELECT 1 AS secret) d SET kk = (SELECT secret)",
            "DELETE v FROM v JOIN mine ON mine.id = v.id WHERE (SELECT secret) = 777",
            "UPDATE v SET kk = (SELECT MAX(x) FROM o GROUP BY secret LIMIT 1)",
            "UPDATE v SET kk = (SELECT x FROM o ORDER BY secret + x LIMIT 1)",
            "UPDATE v SET kk = (SELECT 1 AS secret FROM o ORDER BY secret + 1 LIMIT 1)",
            "UPDATE v SET kk = (SELECT MAX(x) AS secret FROM o HAVING MAX(secret) > 5)",
            "UPDATE v SET kk = (SELECT COUNT(*) FROM o JOIN o o2 ON secret = 777 JOIN (SELECT 1 AS secret) z)",
            "UPDATE v SET kk = (SELECT COUNT(*) FROM o JOIN LATERAL (SELECT secret AS a) y JOIN (SELECT 1 AS secret) z)",
            "UPDATE v SET kk = (SELECT 1 UNION SELECT secret LIMIT 1)",
            "UPDATE v SET kk = (WITH c AS (SELECT secret) SELECT * FROM c)",
            "UPDATE v SET kk = (SELECT secret FROM information_schema.schemata LIMIT 1)",
            "INSERT INTO v (id, kk) VALUES (9, secret)",
            "INSERT INTO v (id, kk) VALUES (9, DEFAULT(secret))",
            "INSERT INTO v (id, kk) VALUES (9, (SELECT secret))",
            "UPDATE turned SET secret = (SELECT secret)",
            "UPDATE v JOIN JSON_TABLE(CONCAT('[', secret, ']'), '$[*]' COLUMNS (a INT PATH '$')) q SET kk = a",
            "UPDATE v JOIN JSON_TABLE(CONCAT('[', b.secret, ']'), '$[*]' COLUMNS (a INT PATH '$')) q SET kk = a",
            "UPDATE v SET kk = (SELECT a FROM JSON_TABLE(CONCAT('[', secret, ']'), '$[*]' COLUMNS (a INT PATH '$')) q)",
            "UPDATE v SET kk = same(secret)",
            // (Two others of the name of the view's table.)
            "UPDATE v AS b JOIN two.b SET b.secret = 5",
            "UPDATE v AS b SET kk = b.secret",
        ] {
            let e = run(&db, sql).err().unwrap_or_else(|| panic!("{} was done", sql));
            assert!(e.starts_with("Unknown column '") || e.ends_with("is not supported yet") || e.contains("is not supported yet: the view's table has another one"), "{}: {}", sql, e);
        }
        assert_eq!(r("SELECT * FROM b"), ["1,10,777,7", "2,20,888,8"]);
        assert_eq!(r("SELECT * FROM o"), ["1,5", "2,6"]);
        // Two other tables of the name of the view's table: b.secret is
        // two.b's, and was written in the one under the view.
        for sql in ["CREATE TABLE two.b (secret INT)", "INSERT INTO two.b VALUES (3)", "CREATE TABLE three.b (z INT)", "INSERT INTO three.b VALUES (1)"] {
            run(&db, sql).unwrap();
        }
        for sql in [
            "UPDATE v JOIN two.b JOIN (SELECT 4 AS z) b SET b.secret = v.id + 5",
            "UPDATE v JOIN two.b JOIN (SELECT 4 AS z) b SET v.kk = b.secret",
            "UPDATE v JOIN two.b JOIN (SELECT 4 AS z) b SET v.kk = (SELECT b.secret)",
            "UPDATE v JOIN two.b JOIN three.b ON b.secret = 777 SET v.kk = 1",
            "UPDATE vv JOIN two.b JOIN three.b SET vv.kkk = b.secret",
            "DELETE v FROM v JOIN two.b JOIN three.b WHERE b.secret = 777",
            "UPDATE v AS b JOIN two.b SET b.kk = two.b.secret",
        ] {
            let _ = run(&db, sql);
            assert_eq!(r("SELECT id, secret FROM b"), ["1,777", "2,888"], "{}", sql);
            assert!(r("SELECT k FROM b").iter().all(|k| !["777", "888", "1"].contains(&k.as_str())), "{}", sql);
        }
        run(&db, "UPDATE b SET k = id * 10").unwrap();
        // What the view shows works as before.
        for sql in [
            "UPDATE v SET kk = kk + id WHERE v.id = 1 ORDER BY kk LIMIT 1",
            "UPDATE turned SET secret = secret + 1 WHERE secret = 20",
            "UPDATE v JOIN (SELECT * FROM o) d ON d.id = v.id SET kk = kk + d.x WHERE x = 5",
            "UPDATE v SET kk = kk + (SELECT SUM(x) FROM o WHERE o.id = v2.id) WHERE id = 9".replace("v2.id", "1").as_str(),
            "UPDATE v SET kk = kk + 1 WHERE EXISTS (SELECT x AS secret FROM o WHERE o.id = 2 HAVING secret = 6) AND id = 2",
            "UPDATE o JOIN v ON v.id = o.id SET x = kk WHERE v.id = 2",
            "UPDATE j SET x = x + k WHERE id = 1",
            "UPDATE vv SET kkk = DEFAULT WHERE id = 2",
            // (Names that are another table's, also if the view's has one.)
            "UPDATE v JOIN mine ON mine.id = v.id SET kk = kk + secret, mine.secret = 3 WHERE v.id = 1",
            "UPDATE v JOIN mine ON mine.id = v.id SET secret = secret + 1 WHERE v.id = 1",
            "UPDATE v SET kk = kk + (SELECT COUNT(secret) FROM mine WHERE secret < 5) WHERE id = 1",
            "UPDATE v JOIN o USING (id) SET kk = kk + 1 WHERE id = 1",
            "UPDATE v SET kk = kk - 1 WHERE id IN (WITH RECURSIVE c AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM c WHERE n < 1) SELECT n FROM c)",
            "UPDATE v SET kk = kk + (SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = 'nosuch') WHERE id = 1",
            "INSERT INTO v (id, kk) VALUES (7, id)",
            "UPDATE v JOIN JSON_TABLE('[0]', '$[*]' COLUMNS (secret INT PATH '$')) q SET kk = kk + q.secret + same(kk) * 0 WHERE id = 1",
            "DELETE FROM b WHERE id = 7", // (The view does not show it.)
        ] {
            run(&db, sql).unwrap_or_else(|e| panic!("{}: {}", sql, e));
        }
        assert_eq!(r("SELECT id, k, secret FROM b"), ["1,18,777", "2,NULL,888"]);
        assert_eq!(r("SELECT * FROM mine"), ["1,4", "2,888"]);
        assert_eq!(r("SELECT * FROM o"), ["1,21", "2,22"]);
    }

    /// P244: CONVERT TO binary writes a utf16 / ucs2 / utf32 text in its own
    /// bytes, as MySQL (é: 00E9, 000000E9), not UTF-8's.
    #[test]
    fn wide_sets_convert_to_their_bytes() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(8) CHARACTER SET utf16, u VARCHAR(8) CHARACTER SET ucs2, w VARCHAR(8) CHARACTER SET utf32, le VARCHAR(8) CHARACTER SET utf16le, l VARCHAR(8) CHARACTER SET latin1)").unwrap();
        run(&db, "INSERT INTO t VALUES (1, 'é😀', 'é', 'é', 'é', 'é')").unwrap();
        assert!(run(&db, "INSERT INTO t (id, u) VALUES (2, '😀')").unwrap_err().starts_with("Incorrect string value"));
        run(&db, "ALTER TABLE t CONVERT TO CHARACTER SET binary").unwrap();
        let got: Vec<String> = rows(&db, "SELECT HEX(v), HEX(u), HEX(w), HEX(le), HEX(l) FROM t").into_iter().map(|r| r.join(",")).collect();
        assert_eq!(got, ["00E9D83DDE00,00E9,000000E9,E900,E9"]);
    }

    /// M5.3: a temporary table is of its connection: it hides a table of its
    /// name there, others never see it, and it goes with the connection.
    #[test]
    fn temporary_tables_are_of_their_connection() {
        let db = Mem::default();
        let one = Session { database: "app".into(), temp: Some(1), ..Default::default() };
        let two = Session { database: "app".into(), temp: Some(2), ..Default::default() };
        let q = |sql: &str, s: &Session| -> Vec<String> {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            let cat = Catalog::load(&db).unwrap();
            let cat = crate::temporary::catalog(&cat, &db, s).unwrap();
            let rs = crate::query::select(&sel, &cat, &db, &mut Ctx::new(0, 1), s).unwrap();
            rs.rows.into_iter().map(|r| r.into_iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect::<Vec<_>>().join(",")).collect()
        };
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, v INT)").unwrap();
        run(&db, "INSERT INTO t VALUES (1, 10)").unwrap();
        run_as(&db, "CREATE TEMPORARY TABLE t (id INT PRIMARY KEY, w VARCHAR(5))", &one).unwrap();
        run_as(&db, "INSERT INTO t VALUES (5, 'x')", &one).unwrap();
        assert_eq!(q("SELECT * FROM t", &one), ["5,x"]);
        assert_eq!(q("SELECT * FROM t", &two), ["1,10"]);
        let base = Catalog::load(&db).unwrap();
        let cat = crate::temporary::catalog(&base, &db, &one).unwrap();
        assert_eq!(cat.tables.len(), 1, "SHOW TABLES and information_schema read the tables only");
        let made = crate::describe::create_table(&cat, cat.get("app.t").unwrap());
        assert!(made.starts_with("CREATE TEMPORARY TABLE `t` (\n  `id` int NOT NULL,\n  `w` varchar(5)"), "{}", made);
        assert_eq!(run_as(&db, "CREATE TEMPORARY TABLE t (id INT PRIMARY KEY)", &one).unwrap_err(), "table app.t already exists");
        assert!(run_as(&db, "CREATE TEMPORARY TABLE IF NOT EXISTS t (id INT PRIMARY KEY)", &one).unwrap().note.is_some());
        // Another connection has one of its own of that name.
        run_as(&db, "CREATE TEMPORARY TABLE t (id INT PRIMARY KEY)", &two).unwrap();
        assert!(q("SELECT * FROM t", &two).is_empty());
        run_as(&db, "DROP TEMPORARY TABLE t", &one).unwrap();
        assert_eq!(q("SELECT * FROM t", &one), ["1,10"]);
        assert_eq!(run_as(&db, "DROP TEMPORARY TABLE t", &one).unwrap_err(), "Unknown table 'app.t'");
        // Writes, keys, AUTO_INCREMENT, joins with tables, TRUNCATE.
        run_as(&db, "CREATE TEMPORARY TABLE tt (id INT PRIMARY KEY AUTO_INCREMENT, v INT, KEY (v))", &one).unwrap();
        run_as(&db, "INSERT INTO tt (v) VALUES (1), (2), (3)", &one).unwrap();
        run_as(&db, "UPDATE tt SET v = v * 10 WHERE id > 1", &one).unwrap();
        run_as(&db, "DELETE FROM tt WHERE id = 1", &one).unwrap();
        assert_eq!(q("SELECT tt.id, tt.v, t.v FROM tt JOIN t ON t.id = 1 WHERE tt.v = 30", &one), ["3,30,10"]);
        run_as(&db, "TRUNCATE tt", &one).unwrap();
        assert_eq!(q("SELECT COUNT(*) FROM tt", &one), ["0"]);
        run_as(&db, "INSERT INTO tt (v) VALUES (7)", &one).unwrap();
        assert_eq!(q("SELECT id FROM tt", &one), ["1"]);
        // ALTER: as a table's, in one step however many rows (chunks are
        // of 3 here); the table of its name untouched; RENAME TO.
        run_as(&db, "INSERT INTO tt (v) VALUES (8), (9), (10), (11)", &one).unwrap();
        run_as(&db, "ALTER TABLE tt ADD COLUMN z INT DEFAULT 4, ADD KEY (z)", &one).unwrap();
        assert_eq!(q("SELECT COUNT(*), SUM(z) FROM tt WHERE z = 4", &one), ["5,20"]);
        run_as(&db, "ALTER TABLE t ADD COLUMN extra INT", &two).unwrap();
        assert!(Catalog::load(&db).unwrap().get("app.t").unwrap().column("extra").is_none());
        assert!(q("SELECT extra FROM t", &two).is_empty());
        assert_eq!(run_as(&db, "ALTER TABLE tt ADD FOREIGN KEY (v) REFERENCES t (id)", &one).unwrap_err(), "Cannot add foreign key constraint");
        run_as(&db, "ALTER TABLE tt RENAME TO tt3", &one).unwrap();
        assert_eq!(q("SELECT COUNT(*) FROM tt3", &one), ["5"]);
        run_as(&db, "ALTER TABLE tt3 RENAME TO tt", &one).unwrap();
        run_as(&db, "DELETE FROM tt WHERE id > 1", &one).unwrap();
        // No foreign keys, no views of one; AS SELECT and LIKE.
        assert_eq!(run_as(&db, "CREATE TEMPORARY TABLE tf (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES t (id))", &one).unwrap_err(), "Cannot add foreign key constraint");
        assert_eq!(run_as(&db, "CREATE TABLE fx (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES tt (id))", &one).unwrap_err(), "Failed to open the referenced table 'tt'");
        run_as(&db, "CREATE TEMPORARY TABLE ts AS SELECT id, v FROM t", &one).unwrap();
        assert_eq!(q("SELECT * FROM ts", &one), ["1,10"]);
        run_as(&db, "CREATE TEMPORARY TABLE tl LIKE t", &one).unwrap();
        assert_eq!(run_as(&db, "CREATE VIEW vt AS SELECT * FROM ts", &one).unwrap_err(), "View's SELECT refers to a temporary table 'ts'");
        // DROP TABLE takes temporary ones first; a table's name in the list too.
        run(&db, "CREATE TABLE u (id INT PRIMARY KEY)").unwrap();
        run_as(&db, "DROP TABLE ts, u", &one).unwrap();
        assert!(Catalog::load(&db).unwrap().get("app.u").is_none());
        // Nobody else sees them; the connection ends: they go, rows too.
        assert!(Catalog::load(&db).unwrap().get("app.tt").is_none());
        let ids = crate::temporary::tokens(&db);
        assert_eq!(ids.iter().map(|(t, l)| (*t, l.len())).collect::<Vec<_>>(), [(1, 2), (2, 1)]);
        db.apply(&crate::temporary::drop_all(&db, 1));
        loop {
            let (b, o) = crate::ddl::sweep(&db);
            db.apply(&b);
            if o.affected == 0 && b.changes.is_empty() {
                break;
            }
        }
        assert_eq!(crate::temporary::tokens(&db).len(), 1);
        let rows_of = |id: u32| db.0.borrow().keys().filter(|k| k[..4] == id.to_be_bytes()).count();
        assert!(ids[0].1.iter().all(|id| rows_of(*id) == 0));
        assert!(!crate::ast::Stmt::is_ddl(&crate::parse_script("CREATE TEMPORARY TABLE x (id INT)").unwrap().remove(0).stmt));
    }

    /// Asked by many rows, a subquery's table is read once: aggregates by
    /// key, a row also where nothing is found (EXISTS of one is true).
    #[test]
    fn aggregates_of_a_correlated_subquery() {
        let db = Mem::default();
        run(&db, "CREATE TABLE p (id INT PRIMARY KEY, k INT)").unwrap();
        run(&db, "CREATE TABLE d (id INT PRIMARY KEY, k INT, i INT, v INT, KEY (i))").unwrap();
        for n in 0..200 {
            run(&db, &format!("INSERT INTO p VALUES ({}, {})", n, if n % 20 == 0 { "NULL".into() } else { n.to_string() })).unwrap();
            run(&db, &format!("INSERT INTO d VALUES ({}, {}, {}, {})", n, n / 2 * 4, n / 2 * 4, n)).unwrap();
        }
        // Keys 4, 8, 12, 16, 24 ... below 200 have two rows: 50 less those
        // without a key (0, 20, 40 ...).
        for k in ["k", "i"] {
            let one = |what: &str| rows(&db, &format!("SELECT {} FROM p", what.replace("$", k))).remove(0).join(",");
            assert_eq!(one("SUM(EXISTS (SELECT COUNT(*) FROM d WHERE d.$ = p.k)), SUM(EXISTS (SELECT 1 FROM d WHERE d.$ = p.k))"), "200,40");
            assert_eq!(one("SUM((SELECT COUNT(*) FROM d WHERE d.$ = p.k)), COUNT((SELECT COUNT(*) FROM d WHERE d.$ = p.k))"), "80,200");
            assert_eq!(one("COUNT((SELECT MAX(v) - MIN(v) FROM d WHERE d.$ = p.k)), SUM((SELECT IFNULL(SUM(v), -1) FROM d WHERE d.$ = p.k AND v > 5))"), "40,3864");
        }
    }

    /// AVG divides with the digits of its argument's type and 4 more, as
    /// MySQL, also where the values have fewer (1.5 of a DECIMAL(12,4)).
    #[test]
    fn avg_divides_with_its_types_digits() {
        let db = Mem::default();
        run(&db, "CREATE TABLE nf (id INT PRIMARY KEY, k DECIMAL(12,4), g INT)").unwrap();
        run(&db, "INSERT INTO nf VALUES (1, 1.5, 2), (2, 0, 2), (3, 2, 2), (4, NULL, 1)").unwrap();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        // 3.5 * 2.33 / 3 = 2.718333..., scale 6 + 4.
        assert_eq!(r("SELECT AVG(k * 2.33) FROM nf WHERE g = 2"), ["2.7183333333"]);
        assert_eq!(r("SELECT AVG(CASE WHEN g = 1 THEN k ELSE id END) FROM nf WHERE g = 2"), ["2.00000000"]);
        assert_eq!(r("SELECT AVG(id) FROM nf WHERE g = 2"), ["2.0000"]);
        assert_eq!(r("SELECT AVG(k) FROM nf WHERE id < 3"), ["0.75000000"]);
        // And as a window, over every frame.
        assert_eq!(r("SELECT AVG(k * 2.33) OVER () FROM nf WHERE g = 2 LIMIT 1"), ["2.7183333333"]);
        assert_eq!(r("SELECT AVG(k * 2.33) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM nf WHERE g = 2 ORDER BY id"), ["3.4950000000", "1.7475000000", "2.3300000000"]);
    }

    /// Division as MySQL's: a COALESCE has the digits of the value it takes
    /// (none for an INT: cut at 9 digits), and a GROUP BY MySQL runs
    /// through a temporary table holds the running sum at the argument's
    /// digits (no index starts with g; one does with id).
    #[test]
    fn division_digits_as_mysql() {
        let db = Mem::default();
        run(&db, "CREATE TABLE nf (id INT PRIMARY KEY, i INT, k DECIMAL(12,4), g INT)").unwrap();
        run(&db, "INSERT INTO nf VALUES (1, 15, 1, 0), (2, NULL, 15, 0), (3, 7, 2.5, 1), (4, NULL, 3, 1), (5, NULL, 1, 1)").unwrap();
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        assert_eq!(r("SELECT CAST(100 AS DECIMAL(12,5)) / COALESCE(i, k) FROM nf WHERE id < 4 ORDER BY id"), ["6.666666666", "6.666666667", "14.285714285"]);
        assert_eq!(r("SELECT g, SUM(-k / 3.94), AVG(-k / 3.94) FROM nf GROUP BY g ORDER BY g"), ["0,-4.06091371,-2.030456855000", "1,-1.64974620,-0.549915400000"]);
        assert_eq!(r("SELECT SUM(-k / 3.94), AVG(-k / 3.94) FROM nf"), ["-5.71065990,-1.142131979695"]);
        assert_eq!(r("SELECT id, SUM(-k / 3.94) FROM nf GROUP BY id ORDER BY id LIMIT 1"), ["1,-0.25380711"]);
    }

    /// P250: a result's columns carry MySQL's flags (measured on 8.0.45).
    #[test]
    fn result_columns_have_mysqls_flags() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY AUTO_INCREMENT, v INT NOT NULL, u INT UNSIGNED, d DECIMAL(6,2) NOT NULL DEFAULT 1, s VARCHAR(5) UNIQUE, k INT, tx TEXT NOT NULL, e ENUM('a','b') NOT NULL, c CHAR(2) COLLATE utf8mb4_bin, ts TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP, y YEAR, KEY (k), UNIQUE KEY (v, u))").unwrap();
        run(&db, "CREATE TABLE p (a INT, b INT, PRIMARY KEY (a, b))").unwrap();
        run(&db, "CREATE TABLE h (a INT, b INT)").unwrap();
        let flags = |sql: &str| -> Vec<u16> {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            crate::query::select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &Session { database: "app".into(), modes: crate::session::LOOSE_GROUP_BY, ..Default::default() }).unwrap().flags
        };
        assert_eq!(flags("SELECT * FROM t"), [16899, 20489, 16416, 1, 16388, 16392, 4113, 4353, 128, 9345, 96]);
        assert_eq!(flags("SELECT * FROM p"), [20483, 20483]);
        assert_eq!(flags("SELECT * FROM h"), [0, 0]);
        assert_eq!(flags("SELECT v AS vv FROM (SELECT id, v FROM t) x"), [20489]);
        assert_eq!(flags("SELECT h.a, t.id FROM h LEFT JOIN t ON h.a = t.id"), [0, 16898]);
        assert_eq!(flags("SELECT id + 1, k + 0, 1, 'x', NULL, NOW(), COUNT(*), SUM(v), UPPER(tx), CAST(1 AS DECIMAL(4,1)) FROM t"), [129, 128, 129, 1, 128, 129, 129, 128, 0, 129]);
        assert_eq!(flags("SELECT id FROM t UNION SELECT 1"), [1]);
    }

    #[test]
    fn nullif_returns_the_clock_at_column_precision() {
        let db = Mem::default();
        run(&db, "CREATE TABLE clocks (id INT PRIMARY KEY, h TIME(6))").unwrap();
        run(&db, "INSERT INTO clocks VALUES (1,'00:00:00'),(2,'10:11:12'),(3,'10:11:12.012345'),(4,NULL)").unwrap();
        let got = rows(&db, "SELECT NULLIF(TIMESTAMP'2024-05-06 10:11:12.012345',h), NULLIF(DATE'2024-05-06',h) FROM clocks ORDER BY id");
        assert_eq!(got, [
            ["10:11:12.012345", "NULL"],
            ["10:11:12.012345", "00:00:00.000000"],
            ["NULL", "00:00:00.000000"],
            ["10:11:12.012345", "00:00:00.000000"],
        ]);
    }

    #[test]
    fn table_date_errors_keep_their_write_context() {
        let db = Mem::default();
        for lax in [false, true] {
            let session = Session { database: "app".into(), lax, ..Default::default() };
            let error = run_as(&db, "CREATE TABLE bad(id INT PRIMARY KEY, d DATE, CHECK (d < 'x'))", &session).unwrap_err();
            assert!(error.starts_with("Incorrect date value: 'x'"), "{error}");
        }
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, d DATE, g VARCHAR(60) AS (d BETWEEN CAST('x' AS DATE) AND '2024-05-00') STORED)").unwrap();
        let error = run(&db, "INSERT INTO t(id,d) VALUES (1,'2024-01-01')").unwrap_err();
        assert!(error.contains("at row 1"), "{error}");
        run(&db, "CREATE TABLE c(id INT PRIMARY KEY, d DATE, s VARCHAR(20), CHECK (d BETWEEN s AND 20240101))").unwrap();
        let error = run(&db, "INSERT INTO c VALUES (1,'2024-01-02','2024-01-02')").unwrap_err();
        assert!(crate::checks::is_violation(&error), "{error}");
        let error = run(&db, "INSERT INTO c VALUES (2,'2024-05-00','2024-01-02')").unwrap_err();
        assert!(!crate::checks::is_violation(&error), "{error}");
        assert!(rows(&db, "SELECT id FROM c").is_empty());
    }

    #[test]
    fn null_left_column_skips_unneeded_calendar_conversions() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, a DATE, b DATE)").unwrap();
        run(&db, "INSERT INTO t VALUES(1,NULL,NULL),(2,NULL,'2024-05-06')").unwrap();
        for expr in ["a = COALESCE(b,LOWER('NOPE'))", "a <=> COALESCE(b,LOWER('NOPE'))", "a = LEAST(b,LOWER('NOPE'))"] {
            run(&db, &format!("DELETE FROM t WHERE {expr}")).unwrap();
        }
        assert!(run(&db, "DELETE FROM t WHERE COALESCE(b,LOWER('NOPE')) = a").is_err());
        assert!(run(&db, "DELETE FROM t WHERE a <=> LEAST(b,LOWER('NOPE'))").is_err());
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["1"], ["2"]]);
    }

    #[test]
    fn strict_temporal_constants_use_the_result_of_the_expression() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY,a TIME,b TIME(3),d DATE,e DATE,dt DATETIME)").unwrap();
        run(&db, "INSERT INTO t VALUES(1,'09:30','09:30','2024-05-06','2024-05-06','2024-05-06'),(2,'10:00','09:30','2024-05-07',NULL,NULL)").unwrap();
        for x in ["LOWER('NOPE')", "CONCAT('no',CAST('pe' AS CHAR))", "REVERSE('epon')", "SUBSTRING('!nope',2)"] {
            for condition in ["a = NULLIF(b,@)", "d = COALESCE(dt,@)", "d IN (e,@)", "d < GREATEST(e,@)"] {
                let sql = format!("DELETE FROM t WHERE {}", condition.replace('@', x));
                assert!(run(&db, &sql).is_err(), "{sql}");
                assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["1"], ["2"]]);
            }
        }
        run(&db, "DELETE FROM t WHERE id=1 AND d <> COALESCE(dt,LOWER('NOPE'))").unwrap();
        run(&db, "DELETE FROM t WHERE id=1 AND d NOT IN (e,LOWER('NOPE'))").unwrap();
        run(&db, "DELETE FROM t WHERE a = NULLIF(b,TRIM(' 09:30 '))").unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["1"], ["2"]]);
    }

    #[test]
    fn nullif_checks_a_computed_time_during_a_strict_write() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, a TIME, b TIME(3))").unwrap();
        let sql = "DELETE FROM t WHERE NULLIF(b,CONCAT('no','pe')) = a";
        assert!(run(&db, sql).unwrap_err().contains("time value"));
        run(&db, "INSERT INTO t VALUES (1,'09:30:00','09:30:00')").unwrap();
        for stmt in [sql, "UPDATE t SET id=2 WHERE a <=> NULLIF(b,CONCAT('no','pe'))"] {
            assert!(run(&db, stmt).unwrap_err().contains("time value"), "{stmt}");
            assert_eq!(rows(&db, "SELECT id FROM t"), [["1"]]);
        }
    }

    #[test]
    fn datetime_extrema_check_members_in_order_then_convert_the_winner() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, d DATE, dt DATETIME, n INT)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,'2024-05-06',NULL,0)").unwrap();
        run(&db, "DELETE FROM t WHERE d < GREATEST(dt,'')").unwrap();
        assert!(run(&db, "DELETE FROM t WHERE d < GREATEST('',dt)").is_err());
        run(&db, "UPDATE t SET dt='2024-05-07'").unwrap();
        run(&db, "DELETE FROM t WHERE d > GREATEST(dt,0.0)").unwrap();
        assert!(run(&db, "DELETE FROM t WHERE d > LEAST(dt,n)").is_err());
        assert_eq!(rows(&db, "SELECT id FROM t"), [["1"]]);
    }

    #[test]
    fn a_strict_write_checks_even_the_losing_datetime_member() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, d DATE, dt DATETIME, n INT)").unwrap();
        let sql = "DELETE FROM t WHERE d < GREATEST(dt,'')";
        run(&db, sql).unwrap();
        run(&db, "INSERT INTO t VALUES (1,NULL,'2024-05-07 00:00:00',7)").unwrap();
        run(&db, sql).unwrap();
        assert!(run(&db, "DELETE FROM t WHERE d <=> GREATEST(dt,'')").is_err());
        run(&db, "UPDATE t SET d='2024-05-06'").unwrap();
        for v in ["''", "'0'", "'10:00'", "1.5", "0x05", "n"] {
            for stmt in [format!("DELETE FROM t WHERE d < GREATEST(dt,{v})"), format!("UPDATE t SET id=2 WHERE LEAST(dt,{v}) <=> d")] {
                assert!(run(&db, &stmt).unwrap_err().to_lowercase().contains("date"), "{stmt}");
                assert_eq!(rows(&db, "SELECT id FROM t"), [["1"]]);
            }
        }
    }

    #[test]
    fn nullif_invalid_clock_stops_strict_writes() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, tm TIME)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,'00:05:00'),(2,NULL),(3,'00:00:05'),(4,'00:00:00')").unwrap();
        for x in ["'x'", "6000", "1e30", "8400000", "IF(1,'x','10:00')", "'25:61:00'", "0x05"] {
            let sql = format!("DELETE FROM t WHERE NULLIF(tm,{x})");
            assert!(run(&db, &sql).unwrap_err().contains("time value"), "{sql}");
        }
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["1"], ["2"], ["3"], ["4"]]);
        assert_eq!(rows(&db, "SELECT id FROM t WHERE NULLIF(tm,0x35) IS NULL ORDER BY id"), [["2"], ["3"]]);
        run_as(&db, "DELETE FROM t WHERE NULLIF(tm,0x05)", &Session { database: "app".into(), lax: true, ..Default::default() }).unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["2"], ["4"]]);
    }

    #[test]
    fn least_time_and_hex_has_a_numeric_truth_value() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, tm TIME)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,'00:05:00'),(2,NULL),(3,'-01:00:00'),(4,'00:00:00')").unwrap();
        assert_eq!(rows(&db, "SELECT HEX(LEAST(tm,0x05)) FROM t ORDER BY id"), [["05"], ["NULL"], ["05"], ["05"]]);
        run(&db, "DELETE FROM t WHERE LEAST(tm,0x05)").unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["2"], ["4"]]);
    }

    #[test]
    fn mixed_text_range_can_exclude_a_row_with_a_null_endpoint() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, j JSON, y YEAR, e ENUM('0','abc'), hi VARCHAR(10))").unwrap();
        run(&db, "INSERT INTO t VALUES (1,'0',2024,'0','x'),(2,'7',2020,'0','0'),(3,'[1]',NULL,'abc',NULL),(4,'0',NULL,'0',NULL)").unwrap();
        let test = "IFNULL(7.00,j) NOT BETWEEN COALESCE(y,e,e) AND hi";
        assert_eq!(rows(&db, &format!("SELECT {test} FROM t ORDER BY id")), [["0"], ["1"], ["1"], ["NULL"]]);
        run(&db, &format!("DELETE FROM t WHERE {test}")).unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["1"], ["4"]]);
    }

    #[test]
    fn document_endpoint_does_not_make_a_text_range() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, g INT, o INT, j JSON, s SET('x','0','abc'), a CHAR(20))").unwrap();
        run(&db, r#"INSERT INTO t VALUES (1,1,0,'0','0','x'),(2,2,0,'"x"','x','0'),(3,1,0,'[1]','abc',NULL)"#).unwrap();
        let test = "IF(g=1,j,s) NOT BETWEEN j AND a";
        assert_eq!(rows(&db, &format!("SELECT {test} FROM t ORDER BY id")), [["0"], ["1"], ["NULL"]]);
        run(&db, &format!("UPDATE t SET o=o+1 WHERE {test}")).unwrap();
        assert_eq!(rows(&db, "SELECT o FROM t ORDER BY id"), [["0"], ["1"], ["0"]]);
    }

    #[test]
    fn nullif_time_column_sorts_as_time() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, h TIME, j JSON)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,'10:11:12','0'),(2,'100:00:00',NULL),(3,'-01:00:00','[1]'),(4,NULL,'7')").unwrap();
        for key in ["NULLIF(h,j)", "v", "2"] {
            let got = rows(&db, &format!("SELECT id, NULLIF(h,j) v FROM t ORDER BY {key}, id"));
            assert_eq!(got.iter().map(|r| r[0].as_str()).collect::<Vec<_>>(), ["4", "3", "1", "2"], "{key}");
        }
    }

    #[test]
    fn temporal_list_comparisons_keep_the_same_rows_in_a_write() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY,h TIME,i INT,d DATE,s VARCHAR(8),j JSON)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,'00:00:00',7,'2024-05-06','x','0'),(2,'00:00:07',0,'2024-05-07','10','7'),(3,NULL,1,NULL,'0','0')").unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t WHERE '7.0' IN (d,NULLIF(h,i)) ORDER BY id"), [["2"]]);
        assert_eq!(rows(&db, "SELECT id FROM t WHERE '7.0' IN (h,d) ORDER BY id").len(), 0);
        let sql = "DELETE FROM t WHERE NULLIF(h,i) NOT IN (s,j)";
        assert!(run(&db, sql).unwrap_err().contains("time value"));
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["1"], ["2"], ["3"]]);
        let lax = Session { database: "app".into(), lax: true, modes: crate::session::mode_bits(""), ..Default::default() };
        run_as(&db, sql, &lax).unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["1"], ["2"], ["3"]]);
    }

    #[test]
    fn calendar_extrema_keep_their_type_in_outer_references_and_conditions() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY,d DATE,s VARCHAR(8),h TIME)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,'2024-05-06','0','00:00:00'),(2,'2024-05-07',NULL,'10:11:12')").unwrap();
        let sql = "SELECT id,(SELECT COUNT(*) FROM t p WHERE p.d=LEAST(DATE'2024-05-06',t.s)) FROM t ORDER BY id";
        assert_eq!(rows(&db, sql), [["1", "1"], ["2", "0"]]);
        let low = "LEAST(5e-1,TIMESTAMP'2024-05-06 00:00:00')";
        assert_eq!(rows(&db, &format!("SELECT {low} FROM t WHERE {low} LIMIT 1")), [["0000-00-00 00:00:00.500000"]]);
        assert_eq!(rows(&db, &format!("SELECT id FROM t WHERE IF(id=1,d,h) > {low} ORDER BY id")), [["1"], ["2"]]);
    }

    #[test]
    fn a_mixed_clock_in_a_datetime_list_retains_its_seconds() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY,g INT,h TIME)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,1,'00:00:00'),(2,2,'10:11:12'),(3,1,'-01:00:00'),(4,2,NULL),(5,1,'100:00:00'),(6,2,'00:00:07')").unwrap();
        // Loose writes and partial dates are independent mode settings.
        let lax = Session { database: "app".into(), lax: true, modes: crate::session::mode_bits(""), ..Default::default() };
        let no_zeros = Session { database: "app".into(), lax: true, ..Default::default() };
        let day = "TIMESTAMP'2024-05-06 00:00:00'";
        for probe in ["IF(g=1,7.00,h)", "CASE WHEN g=1 THEN 7.00 ELSE h END"] {
            let write = format!("DELETE FROM t WHERE {probe} IN ({day},'7.0')");
            assert!(run(&db, &write).unwrap_err().contains("datetime value"));
            assert_eq!(rows(&db, "SELECT COUNT(*) FROM t"), [["6"]]);
            for (list, ids) in [(format!("{day},'7.0'"), "135"), (format!("'7.0',{day}"), "135"), (format!("{day},'00:00:07'"), "6")] {
                let sql = format!("SELECT id FROM t WHERE {probe} IN ({list}) ORDER BY id");
                let Stmt::Select(sel) = crate::parse_script(&sql).unwrap().remove(0).stmt else { unreachable!() };
                let found = crate::query::select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &lax).unwrap();
                assert_eq!(found.rows.iter().filter_map(|row| row[0].to_text()).collect::<String>(), ids, "{sql}");
                let found = crate::query::select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &no_zeros).unwrap();
                assert_eq!(found.rows.iter().filter_map(|row| row[0].to_text()).collect::<String>(), "1356", "{sql} without zero dates");
            }
        }
    }

    #[test]
    fn json_in_a_case_compared_to_a_number_checks_the_selected_document() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY,g INT,j JSON,mark INT)").unwrap();
        run(&db, r#"INSERT INTO t VALUES (1,1,'0',0),(2,2,'"x"',0),(3,1,'[1]',0),(4,2,'7',0),(5,1,NULL,0),(6,2,'"7"',0)"#).unwrap();
        let value = "CASE g WHEN 1 THEN '0' WHEN 2 THEN j END";
        for condition in [format!("{value}=7e0"), format!("7e0={value}")] {
            let sql = format!("UPDATE t SET mark=mark+1 WHERE {condition}");
            let err = run(&db, &sql).unwrap_err();
            assert!(err.contains("Invalid JSON value for CAST to DOUBLE"), "{sql}: {err}");
        }
        assert!(rows(&db, "SELECT id FROM t WHERE mark<>0").is_empty());
        // Neither the invalid document in row 2 nor the unused branch
        // in row 3 is read when the predicate rules it out.
        run(&db, &format!("UPDATE t SET mark=1 WHERE id>=3 AND {value}=7e0")).unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t WHERE mark=1 ORDER BY id"), [["4"],["6"]]);
        run(&db, &format!("UPDATE t SET mark=2 WHERE {value}='7'")).unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t WHERE mark=2"), [["4"]]);
    }

    #[test]
    fn a_case_condition_reads_only_the_selected_column_as_a_number() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY,g INT,x VARCHAR(20),e ENUM('x','0','abc'),mark INT)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,1,'x','0',0),(2,2,'0','x',0),(3,1,NULL,'abc',0),(4,2,'7',NULL,0),(5,1,'abc','0',0),(6,2,'10','x',0)").unwrap();
        for condition in ["CASE WHEN g=1 THEN x WHEN id>4 THEN x ELSE e END", "CASE g WHEN 1 THEN x WHEN 2 THEN e END"] {
            assert_eq!(rows(&db, &format!("SELECT id FROM t WHERE {condition} ORDER BY id")), [["2"], ["6"]]);
            for write in ["UPDATE t SET mark=1 WHERE", "DELETE FROM t WHERE NOT"] {
                let sql = format!("{write} {condition}");
                let err = run(&db, &sql).unwrap_err();
                assert!(err.contains("DOUBLE"), "{sql}: {err}");
            }
        }
        run(&db, "UPDATE t SET mark=1 WHERE id=2 AND CASE WHEN g=1 THEN x ELSE e END").unwrap();
        assert_eq!(rows(&db, "SELECT id,mark FROM t ORDER BY id"), [["1","0"],["2","1"],["3","0"],["4","0"],["5","0"],["6","0"]]);
    }

    #[test]
    fn a_typed_branch_is_not_a_second_read_of_its_display_text() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, g INT, y YEAR, e ENUM('x','0','abc'), i INT, mark INT)").unwrap();
        run(&db, "INSERT INTO t VALUES(2,2,2020,'x',0,0),(5,1,0,'0',-3,0)").unwrap();
        // Reading the selected ENUM label as a DOUBLE would fail
        // on 'x' before the YEAR branch could update the second row.
        run(&db, "UPDATE t SET mark=1 WHERE IF(g=1,y,e) BETWEEN i AND ''").unwrap();
        assert_eq!(rows(&db, "SELECT id,mark FROM t ORDER BY id"), [["2","0"],["5","1"]]);
        run(&db, "DELETE FROM t WHERE CASE WHEN g=1 THEN y ELSE e END BETWEEN i AND ''").unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t"), [["2"]]);
    }

    #[test]
    fn strict_conditions_report_only_reached_numeric_conversions() {
        let db = Mem::default();
        run(&db, "CREATE TABLE src(id INT PRIMARY KEY, s VARCHAR(20), d DATE, k DATE, n INT, y YEAR, mark INT)").unwrap();
        run(&db, "CREATE TABLE dst(id INT PRIMARY KEY)").unwrap();
        run(&db, "INSERT INTO src VALUES (1,'1','2024-01-01','2024-01-01',1,2024,0),(2,'x','2024-01-01','2024-05-13',5,2001,0)").unwrap();
        for predicate in ["CONCAT(s)", "NOT CONCAT(s)", "CONCAT(s)=0", "d BETWEEN CONCAT(s) AND n",
            "CONCAT(d) IN (k,20240101)", "y=IF(1,'x','2024-01-01')"] {
            for write in ["DELETE FROM src", "UPDATE src SET mark=1", "INSERT INTO dst SELECT id FROM src"] {
                let sql = format!("{write} WHERE {predicate}");
                let err = run(&db, &sql).unwrap_err();
                assert!(err.contains("Truncated incorrect DOUBLE"), "{sql}: {err}");
            }
        }
        assert_eq!(rows(&db, "SELECT id,mark FROM src ORDER BY id"), [["1","0"],["2","0"]]);
        assert!(rows(&db, "SELECT id FROM dst").is_empty());
        run(&db, "UPDATE src SET mark=1 WHERE id=99 AND CONCAT(s)=0").unwrap();
        run(&db, "UPDATE src SET mark=2 WHERE IF(id=1,CONCAT(s),0)").unwrap();
        assert_eq!(rows(&db, "SELECT id,mark FROM src ORDER BY id"), [["1","2"],["2","0"]]);
        // The first list member matches. The next member never asks
        // for a numeric conversion of the day text.
        run(&db, "INSERT INTO dst SELECT id FROM src WHERE CONCAT(d) IN (d,20240101)").unwrap();
        assert_eq!(rows(&db, "SELECT id FROM dst ORDER BY id"), [["1"],["2"]]);
        run_as(&db, "UPDATE src SET mark=3 WHERE CONCAT(s)=0", &Session { database: "app".into(), lax: true, ..Default::default() }).unwrap();
        assert_eq!(rows(&db, "SELECT id FROM src WHERE mark=3"), [["2"]]);
    }

    #[test]
    fn mixed_probe_keeps_a_strict_day_conversion_on_both_sides() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY,g INT,m DATETIME,d DATE,mark INT)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,1,'2024-05-06 00:00:00','2024-05-06',0),(2,2,'2024-05-06 10:11:12','2024-05-06',0),(3,2,'2024-05-05 10:11:12','2024-05-06',0),(4,2,NULL,NULL,0)").unwrap();
        for test in ["IF(g=1,5e-1,m) <= DATE'2024-05-06'", "DATE'2024-05-06' >= IF(g=1,5e-1,m)", "IF(g=1,5e-1,m) <= d"] {
            for write in ["DELETE FROM t", "UPDATE t SET mark=1"] {
                let sql = format!("{write} WHERE {test}");
                let err = run(&db, &sql).unwrap_err();
                assert!(err.contains("date value"), "{sql}: {err}");
            }
        }
        assert_eq!(rows(&db, "SELECT id,mark FROM t ORDER BY id"), [["1","0"],["2","0"],["3","0"],["4","0"]]);
        assert_eq!(rows(&db, "SELECT IF(g=1,5e-1,m) <= DATE'2024-05-06', IF(g=1,5e-1,m) <= d FROM t ORDER BY id"),
            [["1","NULL"],["0","1"],["1","1"],["NULL","NULL"]]);
        run_as(&db, "DELETE FROM t WHERE IF(g=1,5e-1,m) <= DATE'2024-05-06'", &Session { database: "app".into(), lax: true, ..Default::default() }).unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["2"],["4"]]);
    }

    #[test]
    fn mixed_probe_returns_a_numeric_clock_in_an_enum_list() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, n DECIMAL(8,2), y YEAR, e ENUM('x','0','abc'))").unwrap();
        run(&db, "INSERT INTO t VALUES (1,10,2007,'x'),(2,1,2024,'x'),(3,0,2020,'x'),(4,7,2007,NULL)").unwrap();
        let test = "NULLIF(n,y) IN (e,TIME'10:11:12')";
        assert_eq!(rows(&db, &format!("SELECT {test} FROM t ORDER BY id")), [["0"], ["1"], ["0"], ["NULL"]]);
        run(&db, &format!("DELETE FROM t WHERE {test}")).unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["1"], ["3"], ["4"]]);
    }

    #[test]
    fn extrema_keep_the_time_type_of_nullif() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, h TIME)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,'10:00:00')").unwrap();
        let sql = "SELECT MIN(NULLIF(DATE'2024-05-06', h)), MAX(NULLIF(DATE'2024-05-06', h)) FROM t";
        let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
        let rs = crate::query::select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &Session { database: "app".into(), ..Default::default() }).unwrap();
        assert_eq!(rows(&db, sql), [["00:00:00", "00:00:00"]]);
        assert!(rs.columns.iter().all(|c| matches!(c.kind, Some(crate::value::Kind::Time { fsp: 0 }))));
        assert!(rs.rows[0].iter().all(|v| matches!(v, Value::Text(_) | Value::Bytes(_))));
    }

    #[test]
    fn mixed_probe_compares_a_datetime_to_a_number_widened_by_a_date() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, g INT, h TIME, d DATE)").unwrap();
        run(&db, "INSERT INTO t VALUES (4,2,NULL,'2024-05-06'),(6,2,'00:00:07','2024-05-07')").unwrap();
        let test = "CASE WHEN g=1 THEN h WHEN id>4 THEN h ELSE d END >= IF(g=1,DATE'2024-05-06',18446744073709551615)";
        assert_eq!(rows(&db, &format!("SELECT {test} FROM t ORDER BY id")), [["1"], ["1"]]);
    }

    #[test]
    fn unstable_sorts_of_temporal_constants_do_not_assign_ranks() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, g INT, b BIT(8), i INT, y YEAR, d DATE)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,1,0,7,2024,'2024-05-06'),(2,2,55,0,2020,NULL),(3,1,7,10,NULL,'2020-01-01')").unwrap();
        for sql in [
            "SELECT id FROM t ORDER BY IF(g=1,DATE'2024-05-06',b),id",
            "SELECT id, DENSE_RANK() OVER (ORDER BY IF(g=1,b,TIMESTAMP'2024-05-06 00:00:00')) FROM t",
            "SELECT id, CASE WHEN g=1 THEN DATE'2024-05-06' WHEN id>4 THEN d ELSE b END k FROM t ORDER BY 2,id",
        ] {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            let result = crate::query::select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &Session { database: "app".into(), ..Default::default() });
            assert!(result.is_err_and(|e| e.contains("not supported yet")), "{sql}");
        }
        for (key, expected) in [
            ("CASE g WHEN 1 THEN i WHEN 2 THEN TIMESTAMP'2024-05-06 00:00:00' END", "321"),
            ("CASE g WHEN 1 THEN y WHEN 2 THEN TIMESTAMP'2024-05-06 00:00:00' END DESC", "213"),
            ("CASE g WHEN 1 THEN TIME'10:11:12' WHEN 2 THEN b END", "132"),
            ("CASE g WHEN 1 THEN b WHEN 2 THEN DATE'2024-05-06' END DESC", "231"),
        ] {
            assert_eq!(rows(&db, &format!("SELECT id FROM t ORDER BY {key}, id")).concat().join(""), expected);
        }
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY IF(g=1,d,b),id").len(), 3);
        assert_eq!(rows(&db, "SELECT IF(g=1,DATE'2024-05-06',b) FROM t ORDER BY id").len(), 3);
    }

    #[test]
    fn bit_and_date_case_compares_the_same_bytes_on_every_row() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, g INT, b BIT(8), o INT)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,1,0,0),(2,2,55,0),(3,1,7,0),(4,2,120,0),(5,1,10,0),(6,2,NULL,0)").unwrap();
        let value = "CASE WHEN g=1 THEN DATE'2024-05-06' WHEN id>4 THEN b ELSE b END";
        for e in [value.to_owned(), value.replace("DATE'2024-05-06'", "CAST('2024-05-06' AS DATE)")] {
            assert_eq!(rows(&db, &format!("SELECT id FROM t WHERE {e} <= '7.0' ORDER BY id")), [["1"], ["2"], ["3"], ["5"]]);
            assert_eq!(rows(&db, &format!("SELECT id FROM t WHERE '7.0' >= {e} ORDER BY id DESC")), [["5"], ["3"], ["2"], ["1"]]);
        }
        run(&db, &format!("UPDATE t SET o=o+1 WHERE {value} <= '7.0'")).unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t WHERE o=1 ORDER BY id"), [["1"], ["2"], ["3"], ["5"]]);
        run(&db, "DELETE FROM t WHERE id > 0 AND CASE WHEN g=1 THEN DATE'2024-05-06' ELSE b END <= '7.0'").unwrap();
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id"), [["4"], ["6"]]);
    }

    #[test]
    fn bit_and_timestamp_case_keeps_the_same_bytes_in_each_sort() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, g INT, b BIT(8))").unwrap();
        run(&db, "INSERT INTO t VALUES(1,1,0),(2,2,55),(3,1,7),(4,2,120),(5,1,10),(6,2,NULL)").unwrap();
        let stamp = "TIMESTAMP'2024-05-06 00:00:00'";
        let hex = "323032342D30352D30362030303A30303A3030";
        for (first, second, order, ranks, groups, min, max) in [
            ("b", stamp, "135246", "142434", "1311", "00", hex),
            (stamp, "b", "613524", "232421", "3111", hex, "78"),
        ] {
            let key = format!("CASE g WHEN 1 THEN {first} WHEN 2 THEN {second} END");
            let ask = |sql: &str| rows(&db, &sql.replace('@', &key)).concat().join("");
            assert_eq!(ask("SELECT id FROM t ORDER BY @, id"), order, "{key}");
            assert_eq!(ask("SELECT DENSE_RANK() OVER (ORDER BY @) FROM t ORDER BY id"), ranks, "{key}");
            assert_eq!(ask("SELECT COUNT(*) FROM t GROUP BY @ ORDER BY MIN(id)"), groups, "{key}");
            assert_eq!(ask("SELECT HEX(MIN(@)) FROM t"), min, "{key}");
            assert_eq!(ask("SELECT HEX(MAX(@)) FROM t"), max, "{key}");
        }
    }

    #[test]
    fn unstable_temporal_case_cannot_choose_rows() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t(id INT PRIMARY KEY, g INT, b BIT(8))").unwrap();
        run(&db, "INSERT INTO t VALUES (1,1,0),(2,2,55),(3,1,7)").unwrap();
        for sql in [
            "DELETE FROM t WHERE id > 0 AND CASE WHEN g=1 THEN TIME'10:11:12' ELSE b END <= '7.0'",
            "SELECT id FROM t ORDER BY CASE g WHEN 1 THEN TIME'10:11:12' WHEN 2 THEN 7.00 END, id",
            "SELECT id, CASE g WHEN 1 THEN TIME'10:11:12' ELSE 7.00 END AS v FROM t ORDER BY v, id",
            "SELECT id, DENSE_RANK() OVER (ORDER BY CASE WHEN g=1 THEN TIMESTAMP'2024-05-06 00:00:00' ELSE b END) FROM t",
        ] {
            let error = match crate::parse_script(sql).unwrap().remove(0).stmt {
                Stmt::Select(sel) => crate::query::select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &Session { database: "app".into(), ..Default::default() }).err().unwrap(),
                _ => run(&db, sql).unwrap_err(),
            };
            assert!(error.contains("not supported yet"), "{sql}: {error}");
        }
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY CASE g WHEN 1 THEN b WHEN 2 THEN TIME'10:11:12' END DESC, id"), [["2"], ["3"], ["1"]]);
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY id").into_iter().flatten().collect::<Vec<_>>(), ["1", "2", "3"]);
    }

    /// A scalar subquery as a column is of its column's type, as MySQL
    /// (it was a text or a BIGINT); and a COALESCE that is added or
    /// multiplied is the value it takes, all its digits.
    #[test]
    fn scalar_subquery_types_and_coalesce_digits() {
        use crate::value::Kind;
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, v INT, d DECIMAL(6,2), dt DATETIME, k DECIMAL(12,4))").unwrap();
        run(&db, "INSERT INTO t VALUES (6, 1, 1.5, '2026-01-01 10:00:00', 1), (7, 2, 2.25, NULL, 1), (8, 2, 2.25, NULL, 1), (9, 2, 2.25, NULL, 1)").unwrap();
        let Stmt::Select(sel) = crate::parse_script("SELECT (SELECT MIN(id) FROM t), (SELECT SUM(d) FROM t), (SELECT NOW()), (SELECT MAX(dt) FROM t), (SELECT v FROM t LIMIT 1), (SELECT (SELECT d FROM t LIMIT 1))").unwrap().remove(0).stmt else { panic!() };
        let rs = crate::query::select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &Session { database: "app".into(), ..Default::default() }).unwrap();
        let kinds: Vec<_> = rs.columns.iter().map(|c| c.kind.clone()).collect();
        assert!(matches!(kinds[0], Some(Kind::Int { .. })), "{:?}", kinds[0]);
        assert!(matches!(kinds[1], Some(Kind::Dec { scale: 2, .. })), "{:?}", kinds[1]);
        assert!(matches!(kinds[2], Some(Kind::DateTime { .. })), "{:?}", kinds[2]);
        assert!(matches!(kinds[3], Some(Kind::DateTime { .. })), "{:?}", kinds[3]);
        assert!(matches!(kinds[4], Some(Kind::Int { .. })), "{:?}", kinds[4]);
        assert!(matches!(kinds[5], Some(Kind::Dec { scale: 2, .. })), "{:?}", kinds[5]);
        assert!(rs.columns.iter().all(|c| c.nullable));
        let r = |sql: &str| -> Vec<String> { rows(&db, sql).into_iter().map(|r| r.join(",")).collect() };
        assert_eq!(r("SELECT SUM(COALESCE(k / 3, 1)), SUM(IFNULL(k / 3, 1)), SUM(GREATEST(k / 3, 0)) FROM t"), ["1.33333333,1.33333333,1.33333333"]);
        assert_eq!(r("SELECT COALESCE(k / 3, 1) * 3, COALESCE(k / 3, 1) + 0 FROM t WHERE id = 6"), ["1.00000000,0.33333333"]);
    }

    /// ONLY_FULL_GROUP_BY as MySQL 8.0 (measured): 1140 without GROUP BY,
    /// 1055 with it, 1054 in HAVING, 3065 for DISTINCT; what keys, WHERE
    /// and joins fix passes; an aggregate of this query in a subquery.
    #[test]
    fn only_full_group_by_as_mysql() {
        let db = Mem::default();
        run(&db, "CREATE TABLE c (id INT PRIMARY KEY, name VARCHAR(9), g INT, u INT, w INT NOT NULL, UNIQUE KEY (u), UNIQUE KEY (w))").unwrap();
        run(&db, "CREATE TABLE d (id INT PRIMARY KEY, cid INT, v INT)").unwrap();
        run(&db, "INSERT INTO c VALUES (1,'a',1,10,1),(2,'b',1,20,2),(3,'c',2,NULL,3)").unwrap();
        run(&db, "INSERT INTO d VALUES (1,1,5),(2,1,6),(3,2,7)").unwrap();
        let ask = |sql: &str, loose: bool| -> Result<Vec<String>, String> {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            let s = Session { database: "app".into(), modes: if loose { crate::session::LOOSE_GROUP_BY } else { 0 }, ..Default::default() };
            crate::query::select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(0, 1), &s).map(|r| r.rows.iter().map(|r| r.iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect::<Vec<_>>().join(",")).collect())
        };
        let refused = |sql: &str, start: &str| {
            let e = ask(sql, false).unwrap_err();
            assert!(e.starts_with(start), "{}: {}", sql, e);
        };
        refused("SELECT name, COUNT(*) FROM c", "In aggregated query without GROUP BY, expression #1 of SELECT list contains nonaggregated column 'app.c.name'");
        refused("SELECT name, (SELECT SUM(c.g) FROM d LIMIT 1) FROM c", "In aggregated query without GROUP BY, expression #1");
        refused("SELECT (SELECT COUNT(*) FROM d WHERE d.cid = c.id), COUNT(*) FROM c", "In aggregated query without GROUP BY, expression #1 of SELECT list contains nonaggregated column 'app.c.id'");
        refused("SELECT name, g FROM c GROUP BY g", "Expression #1 of SELECT list is not in GROUP BY clause and contains nonaggregated column 'app.c.name'");
        refused("SELECT d.v, c.name FROM c JOIN d ON d.cid = c.id GROUP BY c.id", "Expression #1 of SELECT list");
        refused("SELECT name, u FROM c GROUP BY u", "Expression #1 of SELECT list");
        refused("SELECT c.name FROM c LEFT JOIN d ON d.id = c.id GROUP BY d.id", "Expression #1 of SELECT list");
        refused("SELECT g FROM c GROUP BY g ORDER BY COUNT(*), name", "Expression #2 of ORDER BY clause");
        refused("SELECT g, ROW_NUMBER() OVER (ORDER BY name) FROM c GROUP BY g", "Expression #1 of PARTITION BY or ORDER BY clause of window '<unnamed window>'");
        refused("SELECT g, SUM(id) OVER () FROM c GROUP BY g", "Expression #2 of SELECT list");
        refused("SELECT g FROM c GROUP BY g HAVING u > 1", "Unknown column 'u' in 'having clause'");
        refused("SELECT DISTINCT g FROM c ORDER BY name", "Expression #1 of ORDER BY clause is not in SELECT list, references column 'app.c.name'");
        for ok in ["SELECT COUNT(*), name FROM c WHERE id = 1", "SELECT name, COUNT(*) FROM c WHERE name = 'a'", "SELECT 1, COUNT(*) FROM c", "SELECT name, id FROM c GROUP BY id",
            "SELECT d.v, c.name FROM c JOIN d ON d.id = c.id GROUP BY c.id", "SELECT d.v, c.name FROM c LEFT JOIN d ON d.id = c.id GROUP BY c.id", "SELECT name FROM c GROUP BY w",
            "SELECT name FROM c WHERE u = 10 GROUP BY g", "SELECT g + 1 FROM c GROUP BY g", "SELECT COUNT(*) FROM c ORDER BY name", "SELECT g, COUNT(*) FROM c GROUP BY g HAVING g > 1",
            "SELECT UPPER(name) FROM c GROUP BY name", "SELECT name, COUNT(*) OVER () FROM c", "SELECT g, SUM(g) OVER () FROM c GROUP BY g", "SELECT v.name FROM (SELECT id, name FROM c) v GROUP BY v.id",
            "SELECT g, (SELECT MAX(d.v) FROM d WHERE d.cid = c.g) FROM c GROUP BY g", "SELECT DISTINCT g FROM c ORDER BY g + 1"] {
            assert!(ask(ok, false).is_ok(), "{}: {:?}", ok, ask(ok, false));
        }
        // An aggregate of this query in a subquery: one row; without the mode, as MySQL.
        assert_eq!(ask("SELECT (SELECT SUM(c.g) FROM d LIMIT 1) FROM c", false).unwrap(), ["4"]);
        assert_eq!(ask("SELECT name, (SELECT SUM(c.g) FROM d LIMIT 1) FROM c", true).unwrap(), ["a,4"]);
        assert_eq!(ask("SELECT name, COUNT(*) FROM c", true).unwrap(), ["a,3"]);
        // DISTINCT ordered by what is not selected, as WordPress reads its terms
        // (benchmark B): refused with the mode; without it the first row of the
        // doubles decides. What MySQL 9.7.4 gave for
        // this table; with other keys it may take another of the doubles.
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, n VARCHAR(9))").unwrap();
        run(&db, "INSERT INTO t VALUES (1,1,9,'z'),(2,2,5,'m'),(3,1,1,'a'),(4,3,4,'k'),(5,2,7,'y'),(6,NULL,3,'c'),(7,NULL,8,'x')").unwrap();
        for (sql, rows) in [
            ("SELECT DISTINCT a FROM t ORDER BY b", &["NULL", "3", "2", "1"][..]),
            ("SELECT DISTINCT a FROM t ORDER BY b DESC", &["1", "2", "3", "NULL"]),
            ("SELECT DISTINCT a FROM t ORDER BY n LIMIT 2", &["NULL", "3"]),
            ("SELECT DISTINCT a, b > 4 FROM t ORDER BY b + id DESC", &["NULL,1", "1,1", "NULL,0", "3,0", "2,1", "1,0"]),
            ("SELECT DISTINCT a FROM t GROUP BY a, b ORDER BY b", &["NULL", "3", "2", "1"]),
            ("SELECT DISTINCT t.a FROM t JOIN t u ON u.id = t.id ORDER BY u.b", &["NULL", "3", "2", "1"]),
            ("SELECT DISTINCT t.a, u.a FROM t JOIN t u ON u.id = t.id WHERE u.id IN (1, 2, 3) ORDER BY t.n", &["2,2", "1,1"]),
            ("SELECT * FROM (SELECT DISTINCT a FROM t ORDER BY b LIMIT 3) q", &["NULL", "3", "2"]),
        ] {
            assert_eq!(ask(sql, true).unwrap(), rows, "{sql}");
            assert!(ask(sql, false).unwrap_err().ends_with("this is incompatible with DISTINCT"), "{sql}");
        }
        assert!(ask("SELECT DISTINCT a FROM t ORDER BY nope", true).unwrap_err().starts_with("Unknown column 'nope'"));
        assert_eq!(ask("SELECT (SELECT SUM(c.id) OVER () FROM d LIMIT 1) FROM c ORDER BY 1", false).unwrap().len(), 3);
    }

    /// Measured on MySQL 8.0.45: a date is written into a number as the
    /// number it is, compared as a date, and X'41' is 65.
    #[test]
    fn dates_and_hex_in_writes() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE n (id INT PRIMARY KEY, d DATE, h TIME, n BIGINT, g BIGINT AS (d + 0), v VARBINARY(5), CHECK (d > '2019-1-1'))");
        d.ok("INSERT INTO n (id, d, n) VALUES (1, '2020-01-02', DATE'2020-01-01' + 0), (2, NULL, X'41'), (3, NULL, DATE'2020-01-02' = '2020-1-2')");
        assert_eq!(d.q("SELECT id, n, g FROM n"), "1|20200101|20200102, 2|65|NULL, 3|1|NULL");
        for (set, want) in [
            ("n = d + 0", "20200102|20200102"),
            ("n = (d = '2020-1-2')", "1|20200102"),
            ("n = IF(d = '2020-1-2', 7, 8)", "7|20200102"),
            ("n = X'42'", "66|20200102"),
            ("n = ABS(X'43')", "67|20200102"),
            ("v = X'41'", "67|20200102"),
        ] {
            d.ok(&format!("UPDATE n SET {} WHERE id = 1", set));
            assert_eq!(d.q("SELECT n, g FROM n WHERE id = 1"), want, "{}", set);
        }
        d.ok("UPDATE n a JOIN n b ON a.id = b.id SET a.n = b.d + 1 WHERE a.id = 1");
        assert_eq!(d.q("SELECT n, v FROM n WHERE id = 1"), "20200103|A");
        d.ok("INSERT INTO n (id, d) VALUES (1, '2020-01-05') ON DUPLICATE KEY UPDATE n = VALUES(d) + 0");
        assert_eq!(d.q("SELECT n, g FROM n WHERE id = 1"), "20200105|20200102");
        assert!(d.err("INSERT INTO n (id, d) VALUES (4, '2018-05-05')").contains("violated"));
        assert_eq!(d.err("UPDATE n SET n = 2 WHERE d = 'x'"), "Incorrect date value: 'x' for column 'd' at row 1");
        assert_eq!(d.q("SELECT id FROM n WHERE d = 'x'"), "ERR Incorrect DATE value: 'x'");
    }

    // Answers measured on MySQL 8.0.45: a generated value out of range is
    // 1264, and with IGNORE the nearest one (a CRC32 in a signed INT).
    #[test]
    fn a_generated_value_out_of_range() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE g (id INT PRIMARY KEY, s VARCHAR(20), h INT GENERATED ALWAYS AS (CRC32(s)) STORED, t TINYINT GENERATED ALWAYS AS (id * 100) STORED)");
        assert_eq!(d.err("INSERT INTO g (id, s) VALUES (1, 'whole')"), "Out of range value for column 'h' at row 1");
        assert_eq!(d.err("INSERT INTO g (id, s) VALUES (1, NULL), (2, 'whole')"), "Out of range value for column 'h' at row 2");
        let o = d.run("INSERT IGNORE INTO g (id, s) VALUES (1, 'whole'), (5, 'b')").unwrap();
        let said: Vec<String> = o.warned.list.iter().map(|w| format!("{} {}", w.code, w.text)).collect();
        assert_eq!(said, ["1264 Out of range value for column 'h' at row 1", "1264 Out of range value for column 't' at row 2"]);
        let o = d.run("UPDATE IGNORE g SET s = 'a' WHERE id = 5").unwrap();
        assert_eq!(o.warned.list.len(), 2);
        assert_eq!(d.q("SELECT * FROM g ORDER BY id"), "1|whole|2147483647|100, 5|a|2147483647|127");
        assert_eq!(d.err("UPDATE g SET s = 'whole' WHERE id = 5"), "Out of range value for column 'h' at row 1");
    }

    /// P362: a BIT too big says 1264 without STRICT and 1406 under IGNORE
    /// with STRICT; a negative DECIMAL is 0 and 1264 in each; a DOUBLE is
    /// cut to its integer, a DECIMAL rounded (MySQL 8.0's answers; P389).
    #[test]
    fn a_bit_out_of_range() {
        let mut d = crate::testkit::Db::new();
        d.ok("CREATE TABLE b (id INT PRIMARY KEY, x BIT(3))");
        let said = |o: &Outcome| o.warned.list.iter().map(|w| w.code).collect::<Vec<_>>();
        assert_eq!(said(&d.ok("INSERT IGNORE INTO b VALUES (1, -1), (2, -2.5), (3, 8), (4, -0.5e0)")), [1406, 1264, 1406]);
        assert_eq!(d.err("INSERT INTO b VALUES (9, -0.4)"), "Out of range value for column 'x' at row 1");
        assert_eq!(d.err("INSERT INTO b VALUES (9, 9)"), "Data too long for column 'x' at row 1");
        d.s.lax = true;
        assert_eq!(said(&d.ok("INSERT INTO b VALUES (5, -1), (6, 'xy'), (7, 2.5e0)")), [1264, 1264]);
        assert_eq!(d.q("SELECT id, x+0 FROM b ORDER BY id"), "1|7, 2|0, 3|7, 4|0, 5|7, 6|7, 7|2");
        // P389: a DOUBLE given or generated is cut, a DECIMAL rounds.
        d.s.lax = false;
        d.ok("CREATE TABLE g (id INT PRIMARY KEY, n DOUBLE, m DECIMAL(5,2), s BIT(3) AS (n) STORED, v BIT(3) AS (n) VIRTUAL, r BIT(3) AS (m) STORED, CHECK (v < 7))");
        assert!(said(&d.ok("INSERT INTO b VALUES (8, 6.9e0), (10, 7.9e0)")).is_empty());
        d.ok("INSERT INTO g (id, n, m) VALUES (1, 6.9, 6.4)");
        d.ok("INSERT INTO g (id, n, m) VALUES (2, 6.9, 6.9)");
        assert_eq!(d.q("SELECT id, s+0, v+0, r+0 FROM g ORDER BY id"), "1|6|6|6, 2|6|6|7");
        assert_eq!(d.q("SELECT x+0 FROM b WHERE id IN (8, 10) ORDER BY id"), "6, 7");
    }

    /// P366: a generated value goes as a value given to its column (MySQL
    /// 8.0's answers): too long it is cut with 1265 under IGNORE and without
    /// STRICT, and strictly 1406, or 1265 for a VARCHAR column copied into a
    /// VARCHAR; a date, a member, a YEAR the same; NULL into NOT NULL is
    /// 1048 for one row of VALUES even without STRICT.
    #[test]
    fn a_generated_value_of_every_kind() {
        let mut d = crate::testkit::Db::new();
        d.ok("CREATE TABLE g (id INT PRIMARY KEY, s VARCHAR(30), n DOUBLE, gw VARCHAR(3) AS (s) STORED, gv VARCHAR(3) AS (CONCAT(s, s)) STORED, gd DATE AS (s) STORED, ge ENUM('a','b') AS (s) STORED, gy YEAR AS (n) STORED, gb BIT(3) AS (n) STORED, gn INT AS (IF(n > 100, NULL, 1)) STORED NOT NULL)");
        assert_eq!(d.err("INSERT INTO g (id, s) VALUES (1, 'ab')"), "Data too long for column 'gv' at row 1");
        assert_eq!(d.err("INSERT INTO g (id, s) VALUES (1, 'abcd')"), "Data truncated for column 'gw' at row 1");
        assert_eq!(d.err("INSERT INTO g (id, s, n) VALUES (1, 'a', 9)"), "Incorrect date value: 'a' for column 'gd' at row 1");
        let said = |o: &Outcome| o.warned.list.iter().map(|w| w.code).collect::<Vec<_>>();
        assert_eq!(said(&d.ok("INSERT IGNORE INTO g (id, s, n) VALUES (1, 'abcd', -0.4)")), [1265, 1265, 1265, 1265, 1264]);
        d.s.lax = true;
        assert_eq!(d.err("INSERT INTO g (id, s, n) VALUES (2, 'a', 1000)"), "Column 'gn' cannot be null");
        assert_eq!(said(&d.ok("INSERT INTO g (id, s, n) VALUES (2, 'z', 9), (3, 'a', 1000)")), [1265, 1265, 1264, 1265, 1264, 1264, 1048]);
        assert_eq!(d.q("SELECT id, gw, gv, gd, ge, gy, gb+0, gn FROM g ORDER BY id"), "1|abc|abc|0000-00-00||0|0|1, 2|z|zz|0000-00-00||2009|7|1, 3|a|aa|0000-00-00|a|0|7|0");
    }

    /// P361: a generated DECIMAL or FLOAT out of range is its nearest value
    /// with IGNORE or without STRICT, as MySQL 8.0 (999.99, 3.40282e38).
    #[test]
    fn a_generated_decimal_or_float_out_of_range() {
        let mut d = crate::testkit::Db::new();
        d.ok("CREATE TABLE g (id INT PRIMARY KEY, x DECIMAL(5,2) GENERATED ALWAYS AS (id * 1000) STORED, f FLOAT GENERATED ALWAYS AS (id * 1e40) STORED)");
        assert_eq!(d.err("INSERT INTO g (id) VALUES (1)"), "Out of range value for column 'x' at row 1");
        let o = d.ok("INSERT IGNORE INTO g (id) VALUES (1)");
        let said: Vec<String> = o.warned.list.iter().map(|w| format!("{} {}", w.code, w.text)).collect();
        assert_eq!(said, ["1264 Out of range value for column 'x' at row 1", "1264 Out of range value for column 'f' at row 1"]);
        d.s.lax = true;
        d.ok("INSERT INTO g (id) VALUES (-2)");
        assert_eq!(d.q("SELECT id, x, f > 3.4e38, f < -3.4e38 FROM g ORDER BY id"), "-2|-999.99|0|1, 1|999.99|1|0");
    }

    /// Without STRICT (a dump sets SQL_MODE='NO_AUTO_VALUE_ON_ZERO'): as
    /// IGNORE, but a duplicate stays an error, and so does a NULL into NOT NULL
    /// in a one-row INSERT. An ENUM's '' is kept, through copies too.
    /// (Every answer here is what MySQL 8.0 gives.)
    #[test]
    fn writes_without_strict() {
        let mut d = crate::testkit::Db::new();
        d.s.lax = true;
        d.s.modes = crate::session::mode_bits("NO_AUTO_VALUE_ON_ZERO");
        d.ok("CREATE TABLE e (id INT PRIMARY KEY, s ENUM('a','b') NOT NULL, i TINYINT NOT NULL, d DATE NOT NULL, KEY (s))");
        let said = |o: &Outcome| o.warned.list.iter().map(|w| format!("{} {}", w.code, w.text)).collect::<Vec<_>>();
        let o = d.ok("INSERT INTO e VALUES (1, 'a', 300, '2020-02-31'), (2, 'zz', 'x', 0), (3, 0, -1, '0000-00-00')");
        assert_eq!(said(&o), [
            "1264 Out of range value for column 'i' at row 1", "1264 Out of range value for column 'd' at row 1",
            "1265 Data truncated for column 's' at row 2", "1366 Incorrect integer value: 'x' for column 'i' at row 2",
            "1265 Data truncated for column 's' at row 3",
        ]);
        assert_eq!(d.q("SELECT id, s, s+0, i, d FROM e ORDER BY id"), "1|a|1|127|0000-00-00, 2||0|0|0000-00-00, 3||0|-1|0000-00-00");
        assert_eq!(d.err("INSERT INTO e VALUES (1, 'a', 1, '2020-01-01')"), "Duplicate entry '1' for key 'e.PRIMARY'");
        assert_eq!(d.err("INSERT INTO e VALUES (4, NULL, 1, '2020-01-01')"), "Column 's' cannot be null");
        assert_eq!(said(&d.ok("INSERT INTO e VALUES (4, NULL, 1, '2020-01-01'), (5, 'b', NULL, NULL)")), [
            "1048 Column 's' cannot be null", "1048 Column 'i' cannot be null", "1048 Column 'd' cannot be null",
        ]);
        // Left out: the implicit value, the first member of an ENUM.
        assert_eq!(said(&d.ok("INSERT INTO e (id) VALUES (6)")), ["1364 Field 'i' doesn't have a default value", "1364 Field 'd' doesn't have a default value"]);
        assert_eq!(said(&d.ok("UPDATE e SET s = NULL WHERE id = 6")), ["1048 Column 's' cannot be null"]);
        // '' sorts first, equals '' and 0, and groups.
        assert_eq!(d.q("SELECT id FROM e ORDER BY s, id"), "2, 3, 4, 6, 1, 5");
        assert_eq!(d.q("SELECT COUNT(*) FROM e WHERE s = '' AND s = 0"), "4");
        assert_eq!(d.q("SELECT s+0, COUNT(*) FROM e GROUP BY s ORDER BY s"), "0|4, 1|1, 2|1");
        d.ok("CREATE TABLE f (id INT PRIMARY KEY, s ENUM('a','b') NOT NULL)");
        d.ok("INSERT INTO f SELECT id, s FROM e");
        assert_eq!(d.q("SELECT id, s+0 FROM f ORDER BY id"), "1|1, 2|0, 3|0, 4|0, 5|2, 6|0");
        d.ok("ALTER TABLE f MODIFY s ENUM('a','b','c') NOT NULL");
        assert_eq!(d.q("SELECT COUNT(*) FROM f WHERE s = ''"), "4");
    }

    /// A session is the same only if all of it is.
    #[test]
    fn a_session_is_the_same_only_with_every_field() {
        let changes: [fn(&mut Session); 40] = [
            |s| s.databases_kept = Some(true),
            |s| s.database = "x".into(),
            |s| s.database_collation = Some("x".into()),
            |s| s.no_database = true,
            |s| s.explain_format = Some("TREE"),
            |s| s.last_insert_id = 7,
            |s| s.row_count = 7,
            |s| s.found_rows = 7,
            |s| s.connection_id = 7,
            |s| s.user = "x".into(),
            |s| s.host = "x".into(),
            |s| s.from = "x".into(),
            |s| s.caller = Some("x".into()),
            |s| s.untold = true,
            |s| s.calls = true,
            |s| s.no_fk_checks = true,
            |s| s.anew = (false, true),
            |s| s.manual_commit = true,
            |s| s.modes = 7,
            |s| s.sql_mode = Some("x".into()),
            |s| s.time_zone = "x".into(),
            |s| s.offset = 7,
            |s| s.read_only = true,
            |s| s.isolation = crate::session::Isolation::ReadCommitted,
            |s| s.temp = Some(7),
            |s| s.access = Some(Default::default()),
            |s| s.roles = Some("x".into()),
            |s| {
                let mapping = policy::Mapping { name: "m".into(), issuer: String::new(), audience: String::new(), algorithm: "HS256".into(), key: String::new(), values: Vec::new(), role: None, role_claim: None, leeway: 0 };
                s.claims = Some(Arc::new(policy::Claims { values: Default::default(), until: 7, mapping: Arc::new(mapping) }));
            },
            |s| s.stamp = 7,
            |s| s.concat_max = 7,
            |s| s.rare = crate::rare::Rare { week: 7, ..Default::default() },
            |s| s.select_limit = Some(7),
            |s| s.safe_updates = true,
            |s| s.lax = true,
            |s| s.exec_max = 7,
            |s| s.warnings = (0, 7),
            |s| s.no_notes = true,
            |s| s.errors_kept = Some(7),
            |s| s.tls = Some(Default::default()),
            |s| s.served.applied = Some(7),
        ];
        for (i, change) in changes.iter().enumerate() {
            let (was, mut now) = (Session::default(), Session::default());
            change(&mut now);
            assert!(!was.same(&now) && !now.same(&was), "change {i}");
            assert!(now.same(&now.clone()), "change {i}");
        }
        assert!(Session::default().same(&Session::default()));
    }
}
