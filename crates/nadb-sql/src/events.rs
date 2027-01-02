//! Scheduled events (docs/22-events.md): kept in the catalog, like the
//! procedures (procs.rs), under a place of their own. This file keeps them,
//! shows them, and says when one is due. The Peacekeeper looks at that
//! (nadb/src/events.rs) and writes a claim of the moment into the log before
//! anything of the event runs: `claim`. Whoever leads next finds it there, so
//! no moment of an event runs twice.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::acl::Access;
use crate::ast::Expr;
use crate::catalog::{prefix, prefix_end, Catalog, Reader};
use crate::dates::{civil, days_of, month_len};
use crate::eval::{eval, Ctx};
use crate::exec::{qualify, Batch, Outcome, Session};
use crate::parser::event::{EventStmt, Status, When};
use crate::parser::procedure::CreateProcedure;
use crate::procs::{cut, low, q, Procedure, CHARSET, EVENT_PLACE};
use crate::value::Value;
use crate::views::view_key;

const TAG: [u8; 2] = [b'E', 1];

/// A moment that was missed for longer than this (no Peacekeeper, every node
/// down) is not made up for: the next one runs. One that is to run once runs
/// whenever it can.
pub const LATE: i64 = 300;

/// Seconds since 1970, UTC.
#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    At(i64),
    Every {
        /// As shown, and its unit.
        n: String,
        unit: String,
        /// Months, or seconds: one of them is 0.
        step: (i64, i64),
        starts: i64,
        ends: Option<i64>,
    },
}

#[derive(Debug)]
pub struct Event {
    /// As it was made: `db.name`.
    pub name: String,
    pub plan: Plan,
    pub preserve: bool,
    pub status: Status,
    pub comment: String,
    /// Since when it is as it is (seconds): what came before is not its.
    pub since: i64,
    /// UTC, "YYYY-MM-DD HH:MM:SS.ffffff"; the second changes with each ALTER.
    pub created: String,
    pub altered: String,
    /// Its time_zone, and minutes east of UTC.
    pub zone: String,
    pub offset: i32,
    /// The body, its definer and mode: run as a procedure without parameters.
    pub runs: Arc<Procedure>,
}

/// By `db.name in lower case`.
pub type Events = BTreeMap<String, Arc<Event>>;

/// What the Peacekeeper's own statement says: this moment of the event runs
/// now (None: none does), and it has no more after it.
#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub name: String,
    /// `altered` of the event that was looked at.
    pub of: String,
    pub slot: Option<i64>,
    pub over: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    /// Nothing before this second; None: never again.
    Wait(Option<i64>),
    /// This moment; was it the last one?
    Now(i64, bool),
    /// Nothing more to run: it ends.
    Over,
}

fn seconds(t: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    Some(days_of(n(0..4)?, n(5..7)?, n(8..10)?) * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

fn written(s: i64) -> String {
    let (y, m, d) = civil(s.div_euclid(86_400));
    let s = s.rem_euclid(86_400);
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, m, d, s / 3600, s / 60 % 60, s % 60)
}

impl Plan {
    /// The moment number `k` of a recurring one. (Months go by the calendar
    /// of its zone, and from its start: 31 January, 28 February, 31 March.)
    fn slot(starts: i64, step: (i64, i64), k: i64, east: i64) -> i64 {
        if step.0 == 0 {
            return starts.saturating_add(step.1.saturating_mul(k));
        }
        let local = starts + east;
        let (y, m, d) = civil(local.div_euclid(86_400));
        let months = y * 12 + m - 1 + step.0.saturating_mul(k).min(12 * 20_000);
        let (y, m) = (months.div_euclid(12), months.rem_euclid(12) + 1);
        days_of(y, m, d.min(month_len(y, m))) * 86_400 + local.rem_euclid(86_400) - east
    }

    /// The number of the last moment not after `now` (-1: none yet).
    fn last(starts: i64, step: (i64, i64), now: i64, east: i64) -> i64 {
        if now < starts {
            return -1;
        }
        let mut k = match step.0 {
            0 => (now - starts) / step.1.max(1),
            m => (now - starts) / (28 * 86_400) / m + 1,
        };
        while Plan::slot(starts, step, k, east) > now {
            k -= 1;
        }
        k
    }
}

impl Event {
    /// What is to be done at `now`, if the moment `ran` is known to have run.
    pub fn due(&self, now: i64, ran: Option<i64>) -> Due {
        if self.status != Status::Enabled {
            return Due::Wait(None);
        }
        let east = i64::from(self.offset) * 60;
        match &self.plan {
            Plan::At(t) if ran.is_some_and(|r| r >= *t) => Due::Over,
            Plan::At(t) if now < *t => Due::Wait(Some(*t)),
            Plan::At(t) => Due::Now(*t, true),
            Plan::Every { step, starts, ends, .. } => {
                let within = |t: i64| ends.is_none_or(|e| t <= e);
                let k = Plan::last(*starts, *step, now.min(ends.unwrap_or(now)), east);
                let next = Plan::slot(*starts, *step, k + 1, east);
                if k >= 0 {
                    let t = Plan::slot(*starts, *step, k, east);
                    if t >= self.since && ran.is_none_or(|r| r < t) && now - t <= LATE {
                        return Due::Now(t, !within(next));
                    }
                }
                if within(next) { Due::Wait(Some(next)) } else { Due::Over }
            }
        }
    }

    fn encode(&self) -> Vec<u8> {
        let (at, n, unit, step, starts, ends) = match &self.plan {
            Plan::At(t) => (t.to_string(), "", "", String::new(), String::new(), String::new()),
            Plan::Every { n, unit, step, starts, ends } => (String::new(), n.as_str(), unit.as_str(), format!("{} {}", step.0, step.1), starts.to_string(), ends.map_or(String::new(), |e| e.to_string())),
        };
        let status = match self.status {
            Status::Enabled => "1",
            Status::Disabled => "0",
            Status::OnReplica => "2",
        };
        let (since, offset) = (self.since.to_string(), self.offset.to_string());
        let mut o = TAG.to_vec();
        for s in [cut(&self.name).1, &self.runs.definer, &self.runs.mode, &self.created, &self.altered, &since, &self.zone, &offset, &at, n, unit, &step, &starts, &ends, if self.preserve { "1" } else { "0" }, status, &self.comment, &self.runs.made.text] {
            o.extend_from_slice(&(s.len() as u32).to_be_bytes());
            o.extend_from_slice(s.as_bytes());
        }
        o
    }

    fn decode(db: &str, raw: &[u8]) -> Result<Event, String> {
        let bad = |e: &str| format!("catalog entry for an event of {}: {}", db, e);
        let mut rest = raw.strip_prefix(&TAG).ok_or_else(|| bad("of another version"))?;
        let mut texts = [const { String::new() }; 18];
        for t in &mut texts {
            let (n, r) = rest.split_first_chunk::<4>().ok_or_else(|| bad("cut short"))?;
            let (own, after) = r.split_at_checked(u32::from_be_bytes(*n) as usize).ok_or_else(|| bad("cut short"))?;
            *t = String::from_utf8(own.to_vec()).map_err(|_| bad("not a text"))?;
            rest = after;
        }
        if !rest.is_empty() {
            return Err(bad("too long"));
        }
        let [name, definer, mode, created, altered, since, zone, offset, at, n, unit, step, starts, ends, preserve, status, comment, text] = texts;
        let num = |t: &str| t.parse::<i64>().map_err(|_| bad("not a number"));
        let plan = if unit.is_empty() {
            Plan::At(num(&at)?)
        } else {
            let (m, s) = step.split_once(' ').ok_or_else(|| bad("no step"))?;
            let step = (num(m)?, num(s)?);
            if step.0 < 0 || step.1 < 0 || (step.0 == 0) == (step.1 == 0) {
                return Err(bad("no step"));
            }
            Plan::Every { n, unit, step, starts: num(&starts)?, ends: if ends.is_empty() { None } else { Some(num(&ends)?) } }
        };
        let full = format!("{}.{}", db, name);
        let runs = Arc::new(Procedure::of_event(db, &name, definer, mode, created.clone(), &text).map_err(|e| bad(&e))?);
        let status = match status.as_str() {
            "1" => Status::Enabled,
            "0" => Status::Disabled,
            "2" => Status::OnReplica,
            _ => return Err(bad("of no status")),
        };
        Ok(Event { name: full, plan, preserve: preserve == "1", status, comment, since: num(&since)?, created, altered, zone, offset: num(&offset)? as i32, runs })
    }

    fn time(&self, t: i64) -> String {
        written(t + i64::from(self.offset) * 60)
    }

    fn status(&self) -> &'static str {
        match self.status {
            Status::Enabled => "ENABLED",
            Status::Disabled => "DISABLED",
            Status::OnReplica => "REPLICA_SIDE_DISABLED",
        }
    }

    /// SHOW CREATE EVENT.
    pub fn create_sql(&self) -> String {
        let (user, host) = self.runs.definer.rsplit_once('@').unwrap_or((&self.runs.definer, "%"));
        let mut o = format!("CREATE DEFINER={}@{} EVENT {} ON SCHEDULE ", q(user), q(host), q(cut(&self.name).1));
        match &self.plan {
            Plan::At(t) => o += &format!("AT '{}'", self.time(*t)),
            Plan::Every { n, unit, starts, ends, .. } => {
                o += &format!("EVERY {} {} STARTS '{}'", n, unit, self.time(*starts));
                if let Some(e) = ends {
                    o += &format!(" ENDS '{}'", self.time(*e));
                }
            }
        }
        o += if self.preserve { " ON COMPLETION PRESERVE" } else { " ON COMPLETION NOT PRESERVE" };
        o += match self.status {
            Status::Enabled => " ENABLE",
            Status::Disabled => " DISABLE",
            Status::OnReplica => " DISABLE ON REPLICA",
        };
        if !self.comment.is_empty() {
            o += &format!(" COMMENT '{}'", self.comment.replace('\\', "\\\\").replace('\'', "''"));
        }
        o + " DO " + &self.runs.made.text
    }
}

// ---------- kept ----------

fn key(full: &str) -> Vec<u8> {
    let full = low(full);
    let (db, name) = cut(&full);
    view_key(&format!("{}.\u{1}{}\u{1}{}", db, EVENT_PLACE, name))
}

/// Which moment of it was claimed last. (No part of the catalog that the
/// nodes keep in memory: Batch::touches_catalog. A letter that nothing else
/// has: under 'E', of the marks of rules.rs, each new Peacekeeper cleared
/// them, and with them what had run.)
fn ran_key(full: &str) -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'W');
    k.extend_from_slice(low(full).as_bytes());
    k
}

fn ran(full: &str, rd: &dyn Reader) -> Option<i64> {
    String::from_utf8(rd.get(&ran_key(full))?).ok()?.parse().ok()
}

/// Does it put an event's entry?
pub fn makes(batch: &Batch) -> bool {
    crate::procs::puts(batch, EVENT_PLACE)
}

pub fn load(rd: &dyn Reader) -> Result<Events, String> {
    let (start, mark) = (view_key(""), format!(".\u{1}{}\u{1}", EVENT_PLACE));
    let (mut out, mut from) = (Events::new(), start.clone());
    loop {
        let page = rd.scan(&from, &prefix_end(&start), 1000);
        for (k, v) in &page {
            if let Some((db, _)) = String::from_utf8_lossy(&k[start.len()..]).split_once(&mark) {
                let e = Event::decode(db, v)?;
                out.insert(low(&e.name), Arc::new(e));
            }
        }
        match page.last() {
            Some((k, _)) if page.len() == 1000 => from = [k, &[0u8][..]].concat(),
            _ => return Ok(out),
        }
    }
}

/// A time of the schedule, in seconds of UTC.
fn moment(what: &str, e: &Expr, ctx: &mut Ctx, east: i64) -> Result<i64, String> {
    let v = eval(&Expr::Cast { e: Box::new(e.clone()), ty: "datetime".into() }, &|_, _| None, ctx)?;
    if let Some(t) = v.to_text().filter(|_| !v.is_null()).and_then(|t| seconds(&t)) {
        return Ok(t - east);
    }
    let v = eval(e, &|_, _| None, ctx)?;
    Err(format!("Incorrect {} value: '{}'", what, v.to_text().unwrap_or_else(|| "NULL".into())))
}

fn plan(w: &When, ctx: &mut Ctx, now: i64, east: i64) -> Result<Plan, String> {
    const POSITIVE: &str = "INTERVAL is either not positive or too big";
    match w {
        When::At(e) => Ok(Plan::At(moment("AT", e, ctx, east)?)),
        When::Every { n, unit, starts, ends } => {
            let v = eval(n, &|_, _| None, ctx)?;
            let (months, us, _) = crate::dates::interval(&v, &unit.to_ascii_lowercase())?.ok_or("Incorrect INTERVAL value: 'NULL'")?;
            let step = (months, us / 1_000_000);
            // (As far as MySQL's own counter goes.)
            if step.0 < 0 || step.1 < 0 || step == (0, 0) || step.0 > 12 * 9999 || step.1 > i64::from(i32::MAX) * 60 {
                return Err(POSITIVE.into());
            }
            let n = if unit.contains('_') {
                format!("'{}'", v.to_text().unwrap_or_default().replace('\\', "\\\\").replace('\'', "''"))
            } else {
                let size = match unit.as_str() {
                    "MINUTE" => 60,
                    "HOUR" => 3600,
                    "DAY" => 86_400,
                    "WEEK" => 7 * 86_400,
                    "QUARTER" => 3,
                    "YEAR" => 12,
                    _ => 1,
                };
                (step.0.max(step.1) / size).to_string()
            };
            let starts = starts.as_ref().map(|e| moment("STARTS", e, ctx, east)).transpose()?.unwrap_or(now);
            let ends = ends.as_ref().map(|e| moment("ENDS", e, ctx, east)).transpose()?;
            if ends.is_some_and(|e| e < starts) {
                return Err("ENDS is either invalid or before STARTS".into());
            }
            Ok(Plan::Every { n, unit: unit.clone(), step, starts, ends })
        }
    }
}

/// (Of an offset the Peacekeeper may know the minutes alone.)
fn zone_name(name: &str, east: i32) -> String {
    match (name, east) {
        ("", 0) => "SYSTEM".into(),
        ("", e) => format!("{}{:02}:{:02}", if e < 0 { '-' } else { '+' }, e.abs() / 60, e.abs() % 60),
        (n, _) => n.into(),
    }
}

fn unknown(name: &str) -> String {
    format!("Unknown event '{}'", name)
}

/// CREATE EVENT, ALTER EVENT: at the moment `utc`, in the session's zone.
pub fn make(e: &EventStmt, utc: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let full = qualify(s, &e.name);
    let (db, name) = cut(&full);
    if db == crate::acl::SYSTEM_DB || crate::infoschema::is_info_schema(db) {
        return Err(format!("nadb does not keep events in {} yet", db));
    }
    let old = cat.events.get(&low(&full));
    if e.alter && old.is_none() {
        return Err(unknown(name));
    }
    let to = e.rename.as_ref().map(|n| qualify(s, n)).unwrap_or_else(|| full.clone());
    let (to_db, to_name) = cut(&to);
    if e.alter && e.rename.is_some() && low(&full) == low(&to) {
        return Err("Same old and new event name".into());
    }
    if to_db != s.database && !cat.databases.contains_key(to_db) || to_db == crate::acl::SYSTEM_DB || crate::infoschema::is_info_schema(to_db) {
        return Err(format!("Unknown database '{}'", to_db));
    }
    if (!e.alter || e.rename.is_some()) && cat.events.contains_key(&low(&to)) {
        if e.if_not_exists {
            ctx.more.note(1537, format!("Event '{}' already exists", to_name));
            return Ok(Default::default());
        }
        return Err(format!("Event '{}' already exists", to_name));
    }
    let now = seconds(utc).ok_or("the clock cannot be read")?;
    if e.when.is_some() && crate::tz::is_named(crate::zone::offset()) {
        return Err(format!("nadb does not run events in the time zone {} yet: SET time_zone = SYSTEM, or to an offset such as '+00:00'", s.time_zone));
    }
    // (A body that only changes names keeps the zone it was made in.)
    let (zone, offset) = match old.filter(|_| e.when.is_none()) {
        Some(o) => (o.zone.clone(), o.offset),
        None => (zone_name(&s.time_zone, crate::zone::offset()), crate::zone::offset()),
    };
    let plan = match (&e.when, old) {
        (Some(w), _) => plan(w, ctx, now, i64::from(offset) * 60)?,
        (None, Some(o)) => o.plan.clone(),
        (None, None) => return Err("an event without a schedule".into()),
    };
    let or = |t: &str, other: &str| if t.is_empty() { other.to_string() } else { t.to_string() };
    let definer = e.definer.clone().flatten().unwrap_or_else(|| format!("{}@{}", or(&s.user, "root"), or(&s.host, "%")));
    let who = definer.rsplit_once('@').map_or((definer.clone(), "%".to_string()), |(u, h)| (u.into(), h.into()));
    if cat.acl.limited && cat.acl.account(&who).is_none() {
        ctx.more.note(1449, format!("The user specified as a definer ('{}'@'{}') does not exist", who.0, who.1));
    }
    let text = e.body.as_ref().map(|b| b.text.clone()).or_else(|| old.map(|o| o.runs.made.text.clone())).ok_or("an event without a body")?;
    let mode = s.sql_mode.as_deref().unwrap_or(crate::session::DEFAULT_SQL_MODE).to_string();
    let created = old.map_or_else(|| utc.to_string(), |o| o.created.clone());
    let runs = Procedure::of_event(to_db, to_name, definer, mode, created.clone(), &text)?;
    if e.body.as_ref().is_some_and(|b: &Box<CreateProcedure>| !b.same(&runs.made)) {
        return Err("the event did not read back as it was written".into());
    }
    let status = e.status.or(old.map(|o| o.status)).unwrap_or(Status::Enabled);
    // (A moment that is due and not claimed yet is not lost by a new comment.)
    let since = old.filter(|o| e.when.is_none() && o.status == Status::Enabled && status == Status::Enabled).map_or(now, |o| o.since);
    let mut made = Event {
        name: to.clone(),
        plan,
        preserve: e.preserve.or(old.map(|o| o.preserve)).unwrap_or(false),
        status,
        comment: e.comment.clone().or_else(|| old.map(|o| o.comment.clone())).unwrap_or_default(),
        since,
        created,
        // (Two changes of one microsecond would be taken for one.)
        altered: if old.is_some_and(|o| o.altered == utc) { format!("{}+", utc) } else { utc.to_string() },
        zone,
        offset,
        runs: Arc::new(runs),
    };
    let past = match &made.plan {
        Plan::At(t) => *t < now,
        Plan::Every { ends, .. } => ends.is_some_and(|e| e < now),
    };
    if past && (e.when.is_some() || made.status == Status::Enabled && e.status.is_some()) {
        if made.preserve {
            made.status = Status::Disabled;
            ctx.more.note(1544, "Event execution time is in the past. Event has been disabled");
        } else if e.alter {
            return Err("Event execution time is in the past and ON COMPLETION NOT PRESERVE is set. The event was not changed. Specify a time in the future.".into());
        } else {
            ctx.more.note(1588, "Event execution time is in the past and ON COMPLETION NOT PRESERVE is set. The event was dropped immediately after creation.");
            return Ok(Default::default());
        }
    }
    let raw = made.encode();
    Event::decode(to_db, &raw)?;
    let mut batch = Batch::default();
    // (What ran stays known, whatever is changed: or a moment of this second
    // would run again. A new event of this name knows nothing of it.)
    if old.is_some() && low(&full) != low(&to) {
        let ran = rd.get(&ran_key(&full));
        gone(&full, &mut batch);
        if let Some(t) = ran {
            batch.put(ran_key(&to), t);
        }
    }
    batch.put(key(&to), raw);
    Ok((batch, Outcome::default()))
}

pub fn drop(name: &str, if_exists: bool, cat: &Catalog, ctx: &Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let (mut batch, full) = (Batch::default(), qualify(s, name));
    match cat.events.contains_key(&low(&full)) {
        true => gone(&full, &mut batch),
        false if if_exists => ctx.more.note(1305, format!("Event {} does not exist", cut(&full).1)),
        false => return Err(unknown(cut(&full).1)),
    }
    Ok((batch, Outcome::default()))
}

fn gone(full: &str, batch: &mut Batch) {
    batch.del(key(full));
    batch.del(ran_key(full));
}

/// They go with their database.
pub(crate) fn drop_of(db: &str, cat: &Catalog, batch: &mut Batch) {
    cat.events.values().filter(|e| cut(&e.name).0 == db).for_each(|e| gone(&e.name, batch));
}

/// The Peacekeeper's own statement: `affected` is 1 if this moment is now
/// its to run, once the entry is confirmed. 0: it ran before, or the event is
/// no longer what was looked at.
pub fn claim(c: &Claim, cat: &Catalog, rd: &dyn Reader) -> Result<(Batch, Outcome), String> {
    let mut batch = Batch::default();
    let Some(e) = cat.events.get(&c.name).filter(|e| e.altered == c.of && e.status == Status::Enabled) else { return Ok(Default::default()) };
    let runs = c.slot.is_some_and(|t| ran(&e.name, rd).is_none_or(|r| r < t));
    if let Some(t) = c.slot.filter(|_| runs) {
        batch.put(ran_key(&e.name), t.to_string().into_bytes());
    }
    if c.over && e.preserve {
        let done = Event { status: Status::Disabled, name: e.name.clone(), plan: e.plan.clone(), comment: e.comment.clone(), created: e.created.clone(), altered: e.altered.clone(), zone: e.zone.clone(), runs: e.runs.clone(), ..**e };
        batch.put(key(&e.name), done.encode());
    } else if c.over {
        gone(&e.name, &mut batch);
    }
    Ok((batch, Outcome { affected: u64::from(runs), ..Outcome::default() }))
}

// ---------- shown ----------

pub(crate) const CREATE_COLUMNS: &[&str] = &["Event", "sql_mode", "time_zone", "Create Event", "character_set_client", "collation_connection", "Database Collation"];

/// What an account needs to make, change, drop and see them. nadb has no
/// EVENT right yet: both rights to routines of the database stand for it.
pub fn may(a: &Access, db: &str) -> bool {
    a.allows("CREATE ROUTINE", db, None) && a.allows("ALTER ROUTINE", db, None)
}

fn text(t: &str) -> Value {
    Value::Text(t.into())
}

/// Type, execute at, interval value and field, starts, ends.
fn about(e: &Event) -> [Value; 6] {
    match &e.plan {
        Plan::At(t) => [text("ONE TIME"), text(&e.time(*t)), Value::Null, Value::Null, Value::Null, Value::Null],
        Plan::Every { n, unit, starts, ends, .. } => [text("RECURRING"), Value::Null, text(n), text(unit), text(&e.time(*starts)), ends.map_or(Value::Null, |t| text(&e.time(t)))],
    }
}

/// SHOW EVENTS.
pub(crate) fn show(db: &Option<String>, like: &Option<String>, cat: &Catalog, s: &Session) -> Result<Vec<Vec<Value>>, String> {
    let of = db.as_deref().unwrap_or(&s.database);
    let a = s.access.as_deref();
    Ok(cat
        .events
        .values()
        .filter(|e| cut(&e.name).0 == of && a.is_none_or(|a| may(a, of)) && crate::query::like_match(like, cut(&e.name).1))
        .map(|e| {
            let mut r: Vec<Value> = [of, cut(&e.name).1, &e.runs.definer, &e.zone].map(text).to_vec();
            r.extend(about(e));
            r.extend([text(e.status()), Value::Int(1)]);
            r.extend(CHARSET.map(text));
            r
        })
        .collect())
}

pub(crate) fn show_create(name: &str, cat: &Catalog, s: &Session) -> Result<Vec<Value>, String> {
    let full = qualify(s, name);
    let e = cat.events.get(&low(&full)).filter(|_| s.access.as_deref().is_none_or(|a| may(a, cut(&full).0))).ok_or_else(|| unknown(cut(&full).1))?;
    Ok([cut(&e.name).1, &e.runs.mode, &e.zone, &e.create_sql()].into_iter().chain(CHARSET).map(text).collect())
}

/// information_schema.EVENTS.
pub(crate) fn rows(cat: &Catalog, a: Option<&Access>, rd: &dyn Reader) -> Vec<Vec<Value>> {
    cat.events
        .values()
        .filter(|e| a.is_none_or(|a| may(a, cut(&e.name).0)))
        .map(|e| {
            let (db, name) = cut(&e.name);
            let [kind, at, n, unit, starts, ends] = about(e);
            let here = |t: &str| text(&crate::zone::shifted(t.get(..19).unwrap_or(t), crate::zone::offset()).chars().take(19).collect::<String>());
            let mut r = vec![text("def"), text(db), text(name), text(&e.runs.definer), text(&e.zone), text("SQL"), text(&e.runs.made.text), kind, at, n, unit, text(&e.runs.mode), starts, ends];
            r.extend([text(e.status()), text(if e.preserve { "PRESERVE" } else { "NOT PRESERVE" }), here(&e.created), here(&e.altered), ran(&e.name, rd).map_or(Value::Null, |t| here(&written(t))), text(&e.comment), Value::Int(1)]);
            r.extend(CHARSET.map(text));
            r
        })
        .collect()
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
