//! The triggers there are (docs/14-triggers.md): kept in the catalog, made,
//! dropped, renamed with their table and shown. How one is read: trigger.rs.
//!
//! catalog key = 'V' + database + '.' + 0x01 + table + 0x01 + name. It stands
//! among the views, under a name that no view can have and with a first byte
//! that is no version of a view, on purpose: a node of 0.1.3 or before, which
//! would write rows without running their triggers, cannot read its catalog
//! then, and runs no statement at all.
//!
//! What only a statement with triggers calls is `#[cold]` and not inlined: in
//! line it made each small INSERT and DELETE without any about 6 % slower.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::acl::Access;
use crate::catalog::{prefix_end, Catalog, Reader};
use crate::eval::Ctx;
use crate::exec::{qualify, Batch, Outcome, Session};
use crate::ast::Stmt;
use crate::parser::trigger::{read, CreateTrigger, Event};
use crate::value::Value;
use crate::views::view_key;

/// What no name of a table can hold (parser.rs), in the keys.
const SEP: char = '\u{1}';
/// The first byte of an entry (a view's is its version: 2, 3), and what
/// follows is of this form.
/// (1: what 0.1.4 reads, which runs none.)
const TAG: [u8; 2] = [b'T', 2];
/// Where the order stands in an entry.
const ORDER_AT: usize = TAG.len() + 2;

#[derive(Debug)]
pub struct Trigger {
    pub name: String,
    /// `db.table`.
    pub table: String,
    /// `user@host`: the body has this account's rights.
    pub definer: String,
    /// The sql_mode it was made in, and runs in.
    pub mode: String,
    /// UTC, "YYYY-MM-DD HH:MM:SS.ffffff".
    pub created: String,
    /// Of two for the same time and event the lower runs first.
    pub order: u32,
    pub made: CreateTrigger,
    /// Its entry.
    raw: Vec<u8>,
}

impl PartialEq for Trigger {
    fn eq(&self, o: &Trigger) -> bool {
        (&self.name, &self.table, &self.raw) == (&o.name, &o.table, &o.raw)
    }
}

/// Those of each table (`db.table`), as they are listed and run.
pub type Triggers = BTreeMap<String, Vec<Arc<Trigger>>>;

fn cut(full: &str) -> (&str, &str) {
    full.split_once('.').unwrap_or(("", full))
}

fn q(n: &str) -> String {
    format!("`{}`", n.replace('`', "``"))
}

fn event(e: Event) -> &'static str {
    match e {
        Event::Insert => "INSERT",
        Event::Update => "UPDATE",
        Event::Delete => "DELETE",
    }
}

fn key(table: &str, name: &str) -> Vec<u8> {
    let (db, t) = cut(table);
    view_key(&format!("{}.{}{}{}{}", db, SEP, t, SEP, name))
}

/// (`db.table`, trigger) of the name of a view's entry, if it is a trigger's.
fn of_key(name: &str) -> Option<(String, &str)> {
    let (db, rest) = name.split_once('.')?;
    let (table, name) = rest.strip_prefix(SEP)?.split_once(SEP)?;
    Some((format!("{}.{}", db, table), name))
}

/// Is the entry under this name of the views one of a trigger?
pub(crate) fn is_one(name: &str) -> bool {
    of_key(name).is_some()
}

/// The table of an entry that `Batch::moved_tables` found among the views.
pub(crate) fn table_of(name: String) -> String {
    of_key(&name).map(|x| x.0).unwrap_or(name)
}

/// Does it put a trigger's entry?
pub fn makes(batch: &Batch) -> bool {
    let k = view_key("");
    batch.changes.range(k.clone()..prefix_end(&k)).any(|(x, v)| v.is_some() && of_key(&String::from_utf8_lossy(&x[k.len()..])).is_some_and(|(t, _)| !t.ends_with(crate::procs::PLACE)))
}

impl Trigger {
    fn when(&self) -> (Event, bool) {
        (self.made.event, self.made.before)
    }

    /// As MySQL lists them: INSERT, UPDATE, DELETE, BEFORE first, then the
    /// order in which they run.
    fn place(&self) -> (u8, bool, u32) {
        (match self.made.event {
            Event::Insert => 0,
            Event::Update => 1,
            Event::Delete => 2,
        }, !self.made.before, self.order)
    }

    fn timing(&self) -> &'static str {
        if self.made.before { "BEFORE" } else { "AFTER" }
    }

    fn head(name: &str, before: bool, on: Event, table: &str) -> String {
        format!("TRIGGER {} {} {} ON {} FOR EACH ROW ", q(name), if before { "BEFORE" } else { "AFTER" }, event(on), q(table))
    }

    /// SHOW CREATE TRIGGER.
    pub fn create_sql(&self) -> String {
        let (user, host) = self.definer.rsplit_once('@').unwrap_or((&self.definer, "%"));
        format!("CREATE DEFINER={}@{} {}{}", q(user), q(host), Trigger::head(&self.name, self.made.before, self.made.event, cut(&self.table).1), self.made.text)
    }

    /// The tag, when it runs (2 bytes), its order (ORDER_AT), then texts by length:
    /// definer, sql_mode, time, body.
    fn encode(made: &CreateTrigger, definer: &str, mode: &str, created: &str, order: u32) -> Vec<u8> {
        let mut o = TAG.to_vec();
        o.push(u8::from(made.before));
        o.push(match made.event {
            Event::Insert => 0,
            Event::Update => 1,
            Event::Delete => 2,
        });
        o.extend_from_slice(&order.to_be_bytes());
        for s in [definer, mode, created, &made.text] {
            o.extend_from_slice(&(s.len() as u32).to_be_bytes());
            o.extend_from_slice(s.as_bytes());
        }
        o
    }

    fn decode(table: &str, name: &str, raw: &[u8]) -> Result<Trigger, String> {
        let bad = |e: &str| format!("catalog entry for trigger {} of {}: {}", name, table, e);
        let rest = raw.strip_prefix(&TAG).ok_or_else(|| bad("of another version"))?;
        let ([before, on, a, b, c, d], mut rest) = rest.split_first_chunk::<6>().ok_or_else(|| bad("cut short"))?;
        let on = [Event::Insert, Event::Update, Event::Delete].get(usize::from(*on)).copied().ok_or_else(|| bad("of another version"))?;
        let mut texts = [const { String::new() }; 4];
        for t in &mut texts {
            let (n, r) = rest.split_first_chunk::<4>().ok_or_else(|| bad("cut short"))?;
            let (own, after) = r.split_at_checked(u32::from_be_bytes(*n) as usize).ok_or_else(|| bad("cut short"))?;
            *t = String::from_utf8(own.to_vec()).map_err(|_| bad("not a text"))?;
            rest = after;
        }
        if !rest.is_empty() {
            return Err(bad("too long"));
        }
        let [definer, mode, created, text] = texts;
        let (db, short) = cut(table);
        let sql = format!("CREATE {}{}", Trigger::head(name, *before == 1, on, short), text);
        // (One kept before its text was the client's own is as nadb reads it already.)
        let made = read(&crate::ansi::read(&sql, Some(&mode)).unwrap_or(sql.as_str().into()), db).map_err(|e| bad(&e.to_string()))?;
        Ok(Trigger { name: name.into(), table: table.into(), definer, mode, created, order: u32::from_be_bytes([*a, *b, *c, *d]), made, raw: raw.into() })
    }
}

/// Read a trigger body from a backup catalog entry.
pub(crate) fn stored_body(key: &str, raw: &[u8]) -> Option<String> {
    let (table, name) = of_key(key)?;
    Trigger::decode(&table, name, raw).ok().map(|t| t.made.text)
}

/// Every trigger of the catalog.
pub fn load(rd: &dyn Reader) -> Result<Triggers, String> {
    let start = view_key("");
    let (mut out, mut from) = (Triggers::new(), start.clone());
    loop {
        let page = rd.scan(&from, &prefix_end(&start), 1000);
        for (k, v) in &page {
            let at = String::from_utf8_lossy(&k[start.len()..]);
            // (A procedure's: procs.rs.)
            if let Some((table, name)) = of_key(&at).filter(|(t, _)| !t.ends_with(crate::procs::PLACE)) {
                let t = Trigger::decode(&table, name, v)?;
                out.entry(table).or_default().push(Arc::new(t));
            }
        }
        match page.last() {
            Some((k, _)) if page.len() == 1000 => from = [k, &[0u8][..]].concat(),
            _ => break,
        }
    }
    out.values_mut().for_each(|l| l.sort_by_key(|t| t.place()));
    Ok(out)
}

/// `[db.]name`, if there is one. (A name is of its database, whatever the
/// table; `g` and `G` are two, as in MySQL.)
pub fn find<'c>(name: &str, cat: &'c Catalog, s: &Session) -> Option<&'c Arc<Trigger>> {
    find_in(&qualify(s, name), cat)
}

pub(crate) fn find_in<'c>(full: &str, cat: &'c Catalog) -> Option<&'c Arc<Trigger>> {
    let (db, name) = cut(full);
    cat.triggers.iter().filter(|(t, _)| cut(t).0 == db).flat_map(|(_, l)| l).find(|t| t.name == name)
}

/// CREATE TRIGGER.
#[cold]
#[inline(never)]
pub fn create(ct: &CreateTrigger, cat: &Catalog, ctx: &Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let table = ct.table_of(s);
    ct.fits(cat, s)?;
    let full = qualify(s, &ct.name);
    let (db, name) = cut(&full);
    if let Some(was) = find_in(&full, cat) {
        if !ct.if_not_exists {
            return Err("Trigger already exists".into());
        }
        if was.table != table {
            return Err(format!("Trigger '{}'.'{}' already exists on a different table. The 'IF NOT EXISTS' clause is only supported for triggers associated with the same table.", db, name));
        }
        ctx.more.note(4099, format!("Trigger '{}' already exists on the table '{}'.'{}'.", name, db, cut(&table).1));
        return Ok(Default::default());
    }
    let or = |t: &str, other: &str| if t.is_empty() { other.to_string() } else { t.to_string() };
    let definer = ct.definer.clone().flatten().unwrap_or_else(|| format!("{}@{}", or(&s.user, "root"), or(&s.host, "%")));
    let who = definer.rsplit_once('@').map_or((definer.clone(), "%".to_string()), |(u, h)| (u.into(), h.into()));
    if cat.acl.limited && cat.acl.account(&who).is_none() {
        ctx.more.note(1449, format!("The user specified as a definer ('{}'@'{}') does not exist", who.0, who.1));
    }
    let all: &[Arc<Trigger>] = cat.triggers.get(&table).map_or(&[], |l| l);
    let order = match &ct.order {
        None => all.iter().map(|t| t.order).max().unwrap_or(0) + 1,
        Some((follows, other)) => {
            let o = all.iter().find(|t| t.when() == (ct.event, ct.before) && t.name.eq_ignore_ascii_case(other)).ok_or_else(|| format!("Referenced trigger '{}' for the given action time and event type does not exist.", other))?;
            o.order + u32::from(*follows)
        }
    };
    let raw = Trigger::encode(ct, &definer, s.sql_mode.as_deref().unwrap_or(crate::session::DEFAULT_SQL_MODE), ctx.wall.as_ref().unwrap_or(&ctx.now), order);
    // Read back as it will load, before anything is written.
    let t = Trigger::decode(&table, name, &raw)?;
    if (&t.made.body, &t.made.text) != (&ct.body, &ct.text) {
        return Err("the trigger did not read back as it was written".into());
    }
    let mut batch = Batch::default();
    batch.put(key(&table, name), raw);
    // (Those that come after it make room.)
    for t in all.iter().filter(|t| ct.order.is_some() && t.order >= order) {
        let mut raw = t.raw.to_vec();
        raw[ORDER_AT..ORDER_AT + 4].copy_from_slice(&(t.order + 1).to_be_bytes());
        batch.put(key(&table, &t.name), raw);
    }
    Ok((batch, Outcome::default()))
}

/// What a statement fails with, before it writes anything, if a trigger asks
/// of its connection and nothing was said of that: it is to be sent again.
pub const UNTOLD: &str = "a trigger asks who writes, and that was not said";

/// What SIGNAL stops a statement with, until it is told to the client: its text
/// is the user's, and may look like any of nadb's own that something asks for
/// ("Duplicate entry"). So it goes as hex.
const SIGNAL: &str = "\u{1}signal ";

pub(crate) fn signal(state: &str, errno: u16, text: &str) -> String {
    let hex: String = text.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{SIGNAL}{state} {errno} {hex}")
}

/// SQLSTATE, number and text, if `e` is one.
pub fn signalled(e: &str) -> Option<(&str, u16, String)> {
    let mut w = e.strip_prefix(SIGNAL)?.split(' ');
    let (state, errno, hex) = (w.next()?, w.next()?.parse().ok()?, w.next()?);
    let text = (0..hex.len() / 2).map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()).collect::<Option<Vec<u8>>>()?;
    Some((state, errno, String::from_utf8(text).ok()?))
}

/// Does this INSERT, UPDATE or DELETE write to a table that has triggers?
#[inline]
pub fn sets_off(st: &Stmt, cat: &Catalog, s: &Session) -> bool {
    !cat.triggers.is_empty() && crate::fire::sets_off(st, cat, s)
}

/// DROP TRIGGER.
#[cold]
#[inline(never)]
pub fn drop(name: &str, if_exists: bool, cat: &Catalog, ctx: &Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let mut batch = Batch::default();
    match find(name, cat, s) {
        Some(t) => batch.del(key(&t.table, &t.name)),
        None if if_exists => ctx.more.note(1360, "Trigger does not exist"),
        None => return Err("Trigger does not exist".into()),
    }
    Ok((batch, Outcome::default()))
}

/// They go with their table.
#[cold]
#[inline(never)]
pub(crate) fn drop_of(table: &str, cat: &Catalog, batch: &mut Batch) {
    cat.triggers.get(table).into_iter().flatten().for_each(|t| batch.del(key(table, &t.name)));
}

/// RENAME TABLE: they stay with their table, `pairs` (`db.table`) in turn.
#[cold]
#[inline(never)]
pub(crate) fn follow(pairs: &[(String, String)], cat: &Catalog, batch: &mut Batch) -> Result<(), String> {
    if cat.triggers.is_empty() {
        return Ok(());
    }
    let mut at: BTreeMap<&String, &Vec<Arc<Trigger>>> = cat.triggers.iter().collect();
    for (from, to) in pairs {
        let Some(l) = at.remove(from) else { continue };
        if cut(from).0 != cut(to).0 {
            return Err("Trigger in wrong schema".into());
        }
        at.insert(to, l);
    }
    let moved = || at.iter().flat_map(|(n, l)| l.iter().map(move |t| (*n, t))).filter(|(n, t)| **n != t.table);
    moved().for_each(|(_, t)| batch.del(key(&t.table, &t.name)));
    moved().for_each(|(n, t)| batch.put(key(n, &t.name), t.raw.clone()));
    Ok(())
}

// ---------- shown ----------

pub(crate) const COLUMNS: &[&str] = &["Trigger", "Event", "Table", "Statement", "Timing", "Created", "sql_mode", "Definer", "character_set_client", "collation_connection", "Database Collation"];
const CHARSET: [&str; 3] = ["utf8mb4", "utf8mb4_0900_ai_ci", "utf8mb4_0900_ai_ci"];

/// Those that `a` may know of: with TRIGGER on their table.
fn seen<'c>(cat: &'c Catalog, a: Option<&'c Access>) -> impl Iterator<Item = &'c Arc<Trigger>> {
    cat.triggers.iter().filter(move |(t, _)| a.is_none_or(|a| a.allows("TRIGGER", cut(t).0, Some(cut(t).1)))).flat_map(|(_, l)| l)
}

/// When it was made, in the zone of who asks, to a hundredth of a second.
fn at(t: &Trigger, offset: i32) -> String {
    crate::zone::shifted(&t.created, offset).chars().take(22).collect()
}

/// SHOW TRIGGERS: `like` is of the table.
#[cold]
#[inline(never)]
pub(crate) fn show(db: &str, like: &Option<String>, cat: &Catalog, s: &Session) -> Vec<Vec<Value>> {
    let text = |t: &str| Value::Text(t.into());
    seen(cat, s.access.as_deref())
        .filter(|t| cut(&t.table).0 == db && crate::query::like_match(like, cut(&t.table).1))
        .map(|t| [&t.name, event(t.made.event), cut(&t.table).1, &t.made.text, t.timing(), &at(t, s.offset), &t.mode, &t.definer].into_iter().chain(CHARSET).map(text).collect())
        .collect()
}

/// SHOW CREATE TRIGGER.
pub(crate) const CREATE_COLUMNS: &[&str] = &["Trigger", "sql_mode", "SQL Original Statement", "character_set_client", "collation_connection", "Database Collation", "Created"];

#[cold]
#[inline(never)]
pub(crate) fn show_create(name: &str, cat: &Catalog, s: &Session) -> Result<Vec<Value>, String> {
    let t = find(name, cat, s).ok_or("Trigger does not exist")?;
    Ok([&t.name, &t.mode, &t.create_sql()].into_iter().map(|t| t.as_str()).chain(CHARSET).chain([at(t, s.offset).as_str()]).map(|t| Value::Text(t.into())).collect())
}

/// information_schema.TRIGGERS.
pub(crate) fn rows(cat: &Catalog, a: Option<&Access>) -> Vec<Vec<Value>> {
    let text = |t: &str| Value::Text(t.into());
    let place = |t: &Trigger| cat.triggers[&t.table].iter().filter(|o| o.when() == t.when() && o.order <= t.order).count() as u64;
    seen(cat, a)
        .map(|t| {
            let (db, table) = cut(&t.table);
            let mut r: Vec<Value> = ["def", db, &t.name, event(t.made.event), "def", db, table].into_iter().map(text).collect();
            r.extend([Value::UInt(place(t)), Value::Null, text(&t.made.text), text("ROW"), text(t.timing()), Value::Null, Value::Null, text("OLD"), text("NEW")]);
            r.extend([at(t, crate::zone::offset()).as_str(), &t.mode, &t.definer].into_iter().chain(CHARSET).map(text));
            r
        })
        .collect()
}

#[cfg(test)]
#[path = "triggers_tests.rs"]
mod tests;
