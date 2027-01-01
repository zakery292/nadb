//! Who may use the HTTP API and the console (doc 06 §6).
//!
//! `POST /api/login` takes a MySQL account's name and password and gives a
//! token, which every node of the cluster accepts for an hour:
//!
//!   nadb1.<expires, unix seconds>.<user>.<host>.<stamp>.<mac>
//!
//! User, host, stamp and mac are in hex; the mac is an HMAC-SHA-256 over all
//! before it, with a key made from the cluster key. The stamp is one over
//! the account, its password hash, when it was created and the random id it
//! was given then or with its last new password, as the cluster has them
//! now: a new password (also the same again, or an earlier one) or DROP USER
//! ends every token given before. Nodes keep no list of tokens.
//!
//! Accounts and grants are read from the Peacekeeper at most once a second
//! and only while somebody asks. While there is none to ask, what was last
//! read counts: a console must show an election, not go dark in it.

use std::collections::HashMap;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nadb_core::NodeId;
use ring::hmac;

use nadb_sql::acl::{Access, Acl};

use crate::auth::{native_hash, LOCKED, SYSTEM_DB};
use crate::cluster::Member;
use crate::link::Key;
use crate::factor;
use crate::mysql::{parse_json, J};
use crate::server::{hex, unhex};
use crate::SqlConn;

/// How long a token is good for.
pub const TOKEN_SECS: u64 = 3600;
/// Accounts are read again when they changed (accounts::changes). A node
/// that is not told (it holds no data, or has lost the Peacekeeper) reads
/// them again after this long.
const FRESH: Duration = Duration::from_secs(1);

#[derive(Clone)]
struct Account {
    user: String,
    host: String,
    hash: String,
    created: String,
    /// Random, of its CREATE USER or last new password; empty if that was
    /// before there were ids.
    id: String,
    /// ACCOUNT LOCK.
    locked: bool,
    /// What it may do, with the roles of a login.
    access: Arc<Access>,
}

/// The accounts as last read; none = the cluster is open.
type Known = Arc<Vec<Account>>;

#[derive(Default)]
struct Look {
    known: Option<Known>,
    /// All about accounts, read with it.
    acl: Arc<Acl>,
    /// When the reading that gave `known` began, and accounts::changes then.
    at: Option<Instant>,
    changes: u64,
    /// Somebody waits for a newer one.
    asked: bool,
}

/// What a request may do.
pub enum Who {
    /// Everything: there is no login to ask for. Why.
    Open(&'static str),
    Account(Arc<Access>),
    /// A token of ours, but its account cannot be looked up now.
    StatusOnly,
}

impl Who {
    /// May it read every table?
    pub fn may_read_all(&self) -> bool {
        match self {
            Who::Open(_) => true,
            Who::Account(a) => a.allows("SELECT", "*", None),
            Who::StatusOnly => false,
        }
    }

    /// Whose rights count where rows are read; None: everything.
    pub fn account(&self) -> Option<nadb_sql::acl::Who> {
        if let Who::Account(a) = self { Some(a.who.clone()) } else { None }
    }

    /// SELECT on "database.table", or on some of its columns. (Which
    /// columns and rows is looked at again where they are read: `read_as`.)
    pub fn may_read(&self, table: &str) -> bool {
        match self {
            Who::Open(_) => true,
            Who::Account(a) => match table.split_once('.') {
                // With another dot it could be read in two ways.
                Some((db, t)) if !t.contains('.') => a.some_column("SELECT", db, t),
                _ => a.allows("SELECT", "*", None),
            },
            Who::StatusOnly => false,
        }
    }
}

/// Why not: the HTTP status, a word for programs, a sentence for people.
pub enum Action {
    Review(String),
    Approved(String),
}

pub type No = (u16, &'static str, &'static str);

const LOGIN: No = (401, "login", "log in first (POST /api/login)");
const EXPIRED: No = (401, "expired", "this login has expired: log in again");
const ENDED: No = (401, "ended", "this login has ended (the account or its password was changed): log in again");
const ELSEWHERE: No = (401, "elsewhere", "this login is of an account that may not log in from here: log in again");
const LOCKED_NOW: No = (401, "ended", "this login has ended (the account was locked)");
const IS_LOCKED: No = (403, "locked", "this account is locked: somebody who administers the accounts has to unlock it");
const BAD: No = (401, "login", "this node does not know this login: log in again");
const NOBODY: No = (403, "no_accounts", "there are no accounts yet, and until then only this node's own machine may look: create the first account there (CREATE USER on the MySQL port)");
pub const UNKNOWN: No = (503, "accounts", "No Peacekeeper answered. Run nadb status on a cluster machine to see what is happening, then try again.");
const DENIED: No = (401, "denied", "the user name or the password is wrong");
pub(crate) const OFTEN: No = (429, "too_often", "too many failed logins: wait a minute");
const OPEN: No = (400, "open", "this cluster takes no login: it has no accounts, or this node no cluster key");

#[derive(Clone, Default)]
struct Said {
    /// It answered (once).
    up: bool,
    /// Its console port, if it has one.
    port: Option<u16>,
    keys: Option<usize>,
    tls: Option<String>,
}

/// How a member keeps others out: how many cluster keys it takes, `--tls`.
/// None: not known (it does not answer, or is of an older version).
pub struct Node {
    pub id: NodeId,
    pub addr: String,
    pub data: bool,
    pub keys: Option<usize>,
    pub tls: Option<String>,
}

pub struct Door {
    pub backups: Arc<crate::web_backup::Backups>,
    me: NodeId,
    members: Vec<Member>,
    origins: Vec<String>,
    look: Mutex<Look>,
    turn: Condvar,
    tries: Mutex<Tries>,
    refused_codes: Mutex<Refusals>,
    /// `--http` of this node.
    http: String,
    /// What each other member said of itself, over a connection that proved
    /// the cluster key, and when it was asked.
    said: Mutex<HashMap<NodeId, (Instant, Said)>>,
    asking: Mutex<()>,
    /// The tokens of `basic`, by the blinded name and password.
    basics: Mutex<HashMap<Vec<u8>, String>>,
    /// Compares password hashes (and is in the place of one that is not there).
    blind: hmac::Key,
}

impl Door {
    pub fn new(members: Vec<Member>, me: NodeId, origins: Vec<String>, http: String, backups: Arc<crate::web_backup::Backups>) -> Door {
        let secret = crate::link::random::<32>().unwrap_or_else(|e| crate::die(&e.to_string()));
        Door { backups, me, members, origins, look: Mutex::default(), turn: Condvar::new(), tries: Mutex::default(), refused_codes: Mutex::default(), http, said: Mutex::default(), asking: Mutex::default(), basics: Mutex::default(), blind: hmac::Key::new(hmac::HMAC_SHA256, &secret) }
    }

    fn look(&self) -> MutexGuard<'_, Look> {
        self.look.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Reads the accounts whenever somebody asks. A thread of its own: with
    /// no Peacekeeper it waits, and requests must not.
    pub fn keep_reading(&self) {
        let mut sql = SqlConn::of_node(self.members.clone(), self.me);
        let mut flush = Instant::now() + Duration::from_secs(10);
        loop {
            if Instant::now() >= flush {
                let refusals = std::mem::take(&mut *self.refused_codes.lock().unwrap_or_else(|p| p.into_inner()));
                for (who, n) in refusals.0 {
                    if n > 1 {
                        eprintln!("nadb: {} more console codes refused for {who}", n - 1);
                    }
                }
                flush = Instant::now() + Duration::from_secs(10);
            }
            let mut l = self.look();
            if !l.asked {
                drop(self.turn.wait_timeout(l, flush.saturating_duration_since(Instant::now())).unwrap_or_else(|p| p.into_inner()));
                continue;
            }
            l.asked = false;
            drop(l);
            let (began, changes) = (Instant::now(), crate::accounts::changes());
            let got = read_accounts(&mut sql);
            let mut l = self.look();
            match got {
                Ok((k, acl)) => (l.known, l.acl, l.at, l.changes) = (Some(Arc::new(k)), acl, Some(began), changes),
                Err(e) => {
                    drop(l);
                    crate::link::say("accounts", &format!("the console's logins cannot be checked now: {}", e));
                    std::thread::sleep(Duration::from_millis(200));
                    // (Who asked still waits. The first try after a failover
                    // fails: its connection was to the Peacekeeper before.)
                    self.look().asked = true;
                    continue;
                }
            }
            drop(l);
            self.turn.notify_all();
        }
    }

    /// The accounts, read since `since` if that is given: and whether they
    /// are that new, and as they are now. Else the last known if to read them
    /// takes longer than `wait`; none if those are known to have changed.
    fn accounts(&self, since: Option<Instant>, wait: Duration) -> (Option<Known>, bool) {
        let until = Instant::now() + wait;
        let mut l = self.look();
        loop {
            let now = l.changes == crate::accounts::changes();
            let new = match since {
                Some(t) => l.at.is_some_and(|at| at >= t),
                None => crate::accounts::in_step() || l.at.is_some_and(|at| at.elapsed() < FRESH),
            };
            if l.known.is_some() && now && new {
                return (l.known.clone(), true);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return (l.known.clone().filter(|_| now), false);
            }
            if !l.asked {
                l.asked = true;
                self.turn.notify_all();
            }
            l = self.turn.wait_timeout(l, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// Who asks, from this address, with this `Authorization: Bearer`?
    pub fn who(&self, ip: IpAddr, bearer: Option<&str>) -> Result<Who, No> {
        let keys = crate::link::keys();
        if keys.is_empty() {
            return Ok(Who::Open("no_key"));
        }
        let changed = {
            let l = self.look();
            l.known.is_none() || l.changes != crate::accounts::changes()
        };
        let (known, _) = self.accounts(None, Duration::from_millis(if changed { 2000 } else { 300 }));
        judge(keys, known.as_ref(), crate::link::open_lan() || ip.is_loopback(), bearer, ip, unix_now())
    }

    /// A token for this name and password.
    pub fn login(&self, ip: IpAddr, user: &str, password: &str, code: &str, tls: bool) -> Result<(String, u32), No> {
        let Some(key) = crate::link::keys().first() else { return Err(OPEN) };
        // Counted before it is looked at, so that many at once get no more
        // tries than one after the other.
        let names = [near(ip), format!("user {}", name_key(user))];
        if !self.tries().start(&names, Instant::now()) {
            return Err(OFTEN);
        }
        let (Some(known), true) = self.accounts(Some(Instant::now()), Duration::from_secs(3)) else {
            self.tries().forgive(&names);
            return Err(UNKNOWN);
        };
        if known.is_empty() {
            self.tries().forgive(&names);
            return Err(OPEN);
        }
        // The same work and the same words for a name that does not exist.
        let attempt = source(ip, user);
        factor::ask(&self.members, &format!("try {attempt}"))?;
        let found = crate::hosts::choose(&known, |a| (&a.user, &a.host), user, ip);
        let Some(a) = authenticate(&self.blind, found, password) else {
            crate::link::say(&format!("login {ip}"), &format!("a login on the console from {ip} was refused"));
            return Err(DENIED);
        };
        // Only incorrect passwords count here. An owner must be able to
        // switch to recovery even when the authenticator has to wait.
        self.tries().forgive(&names);
        let _ = factor::ask(&self.members, &format!("allow {attempt}"));
        if a.locked {
            return Err(IS_LOCKED);
        }
        let mut previous = 0;
        if let Some((prefix, _)) = crate::auth::web_mark(&a.hash) {
            if prefix.starts_with('#') {
                return Err(factor::BLOCKED);
            }
            if !tls {
                return Err(factor::HTTPS);
            }
            if code.is_empty() {
                return Err(factor::REQUIRED);
            }
            if !factor::is_code(&factor::clean(code)) {
                self.audit_code(a, ip, &Err(factor::WRONG), code);
                return Err(factor::WRONG);
            }
            let reserve = code_source(ip, &a.user, code);
            factor::ask(&self.members, &format!("try {reserve}"))?;
            let checked = factor::verify(&self.members, &identity(a), prefix, &account_bytes(a), code, unix_now(), None);
            self.audit_code(a, ip, &checked, code);
            previous = checked?;
            let _ = factor::ask(&self.members, &format!("allow {reserve}"));
        }
        Ok((token(key, a, unix_now() + TOKEN_SECS), previous))
    }

    fn audit_code(&self, a: &Account, ip: IpAddr, result: &Result<u32, No>, code: &str) {
        let who = format!("{:?}@{:?} from {ip} on node {}", a.user, a.host, self.me);
        match result {
            Ok(_) if factor::clean(code).len() != 6 => eprintln!("nadb: recovery code used for {who}"),
            Err((_, "code" | "wait_code", _)) => {
                if self.refused_codes.lock().unwrap_or_else(|p| p.into_inner()).first(&who) {
                    eprintln!("nadb: console code refused for {who}");
                }
            }
            _ => {}
        }
    }

    /// Who asks with a name and a password on every request (/metrics). One
    /// login serves until its token ends: then it goes on, with the status
    /// alone, while there is no Peacekeeper to read the accounts from.
    pub fn basic(&self, ip: IpAddr, given: &str) -> Result<Who, No> {
        if crate::link::keys().is_empty() {
            return self.who(ip, None);
        }
        let basics = || self.basics.lock().unwrap_or_else(|p| p.into_inner());
        let id = hmac::sign(&self.blind, given.as_bytes()).as_ref().to_vec();
        let had = basics().get(&id).cloned();
        if let Some(t) = had {
            if let Ok(w) = self.who(ip, Some(&t)) {
                return Ok(w);
            }
            basics().remove(&id);
        }
        let text = nadb_sql::hashfn::from_base64(given).and_then(|b| String::from_utf8(b).ok());
        let Some((user, password)) = text.as_deref().and_then(|t| t.split_once(':')) else { return Err(DENIED) };
        let (t, _) = self.login(ip, user, password, "", false)?;
        let who = self.who(ip, Some(&t))?;
        let mut b = basics();
        if b.len() >= 16 {
            b.clear();
        }
        b.insert(id, t);
        Ok(who)
    }

    fn tries(&self) -> MutexGuard<'_, Tries> {
        self.tries.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// May a page from `origin` read this node's answers? Its own pages, the
    /// other nodes' (one page shows them all), and those named with
    /// --http-origin. Host and port both count: what else runs on a node's
    /// machine is not a node.
    pub fn origin_ok(&self, origin: &str, host: &str) -> bool {
        if self.origins.iter().any(|o| o == origin) {
            return true;
        }
        let Some((scheme, at)) = origin.split_once("://") else { return false };
        let port = match scheme {
            "https" => 443,
            "http" if crate::tls::mode() != crate::tls::Mode::Require => 80,
            _ => return false,
        };
        let Some(from) = place(at, port) else { return false };
        if place(host, port).as_ref() == Some(&from) {
            return true;
        }
        let known = || self.consoles().iter().any(|(h, p)| *p == from.1 && one_name(h) == from.0);
        known() || (self.is_us(&from.0) && {
            self.ask_consoles(false);
            known()
        })
    }

    /// Where the members' consoles are: what a page may send a login to.
    pub fn consoles(&self) -> Vec<(String, u16)> {
        let c = self.said.lock().unwrap_or_else(|p| p.into_inner());
        self.members.iter().filter_map(|m| Some((m.host.clone(), if m.id == self.me { console_port(&self.http, &m.host)? } else { c.get(&m.id)?.1.port? }))).collect()
    }

    /// Ask the members that were not asked lately. `wait`: also if somebody
    /// else is doing that.
    pub fn ask_consoles(&self, wait: bool) {
        let _one = match self.asking.try_lock() {
            Ok(g) => g,
            Err(_) if !wait => return,
            Err(_) => self.asking.lock().unwrap_or_else(|p| p.into_inner()),
        };
        let had = |id: &NodeId| self.said.lock().unwrap_or_else(|p| p.into_inner()).get(id).cloned();
        for m in self.members.iter().filter(|m| m.id != self.me) {
            let last = had(&m.id);
            if last.as_ref().is_some_and(|(at, said)| at.elapsed() < Duration::from_secs(if said.up { 60 } else { 5 })) {
                continue;
            }
            let said = match crate::request_wait(&m.client_addr(), "STATUS", Duration::from_secs(1)) {
                Ok(s) => Said { up: true, port: crate::field(&s, "http").and_then(|h| console_port(h, &m.host)), keys: crate::field(&s, "keys").and_then(|k| k.parse().ok()), tls: crate::field(&s, "tls").map(String::from) },
                // (Down: it comes back where it was.)
                Err(_) => Said { up: false, ..last.map(|l| l.1).unwrap_or_default() },
            };
            self.said.lock().unwrap_or_else(|p| p.into_inner()).insert(m.id, (Instant::now(), said));
        }
    }

    /// Use only the node’s configured membership for cluster checks.
    pub fn members(&self) -> &[Member] {
        &self.members
    }

    /// Each node and the protection it reported.
    pub fn nodes(&self) -> Vec<Node> {
        self.ask_consoles(true);
        let c = self.said.lock().unwrap_or_else(|p| p.into_inner());
        let of = |m: &Member| match c.get(&m.id) {
            _ if m.id == self.me => (Some(crate::link::keys().len()), Some(crate::tls::mode().name().to_string())),
            Some((_, s)) => (s.keys, s.tls.clone()),
            None => (None, None),
        };
        self.members.iter().map(|m| {
            let (keys, tls) = of(m);
            Node { id: m.id, addr: m.client_addr(), data: m.kind == nadb_core::NodeKind::Data, keys, tls }
        }).collect()
    }

    /// Accounts as they are now, when each was made and whether it has a factor.
    pub fn all(&self) -> Option<(Arc<Acl>, Vec<(nadb_sql::acl::Who, String, bool)>)> {
        let known = self.accounts(None, Duration::from_secs(2)).0?;
        Some((self.look().acl.clone(), known.iter().map(|a| ((a.user.clone(), a.host.clone()), a.created.clone(), a.hash.starts_with('~'))).collect()))
    }

    /// For a request that changes something: who asks, by the accounts as
    /// read since it came, and which account of that name (acl::born).
    pub fn who_now(&self, ip: IpAddr, bearer: Option<&str>) -> Result<(Arc<Access>, String), No> {
        let keys = crate::link::keys();
        if keys.is_empty() {
            return Err(OPEN);
        }
        // (A bad token costs no reading.)
        self.who(ip, bearer)?;
        let (Some(known), true) = self.accounts(Some(Instant::now()), Duration::from_secs(3)) else { return Err(UNKNOWN) };
        match judge(keys, Some(&known), false, bearer, ip, unix_now())? {
            Who::Account(a) => {
                let of = known.iter().find(|k| (&k.user, &k.host) == (&a.who.0, &a.who.1)).ok_or(ENDED)?;
                let born = nadb_sql::acl::born(&of.created, &of.id);
                Ok((a, born))
            }
            _ => Err(OPEN),
        }
    }

    /// Issue or spend a one-action approval. Use only the returned bytes
    /// for the change, never other fields from the envelope.
    pub fn approve(&self, ip: IpAddr, bearer: &str, route: &str, body: &str) -> Result<Action, No> {
        let a = self.current(ip, bearer)?;
        let Some((mark, _)) = crate::auth::web_mark(&a.hash).filter(|m| m.0.starts_with('~')) else {
            return Err((403, "factor_required", "Set up an authenticator under Access before making changes."));
        };
        let invalid = (400, "action", "Review the action before approving it.");
        let request = parse_json(body).ok_or(invalid)?;
        let text = |k| request.get(k).and_then(J::str);
        let action = text("action").ok_or(invalid)?;
        let approval = factor::Approval { node: self.me.into(), session: bearer, route, action };
        if request.get("ticket").is_none() && request.get("code").is_none() {
            let ticket = approval.issue(&self.members, mark, unix_now())?;
            return Ok(Action::Review(format!(r#"{{"ok":true,"ticket":"{ticket}","seconds":60}}"#)));
        }
        let ticket = text("ticket").ok_or(invalid)?;
        let code = text("code").ok_or(invalid)?;
        let source = code_source(ip, &a.user, code);
        factor::ask(&self.members, &format!("try {source}"))?;
        let checked = factor::verify(&self.members, &identity(&a), mark, &account_bytes(&a), code, unix_now(), Some((&approval, ticket)));
        self.audit_code(&a, ip, &checked, code);
        checked?;
        let _ = factor::ask(&self.members, &format!("allow {source}"));
        self.who_now(ip, Some(bearer))?;
        Ok(Action::Approved(action.to_string()))
    }

    pub fn backup_access(&self, ip: IpAddr, bearer: &str) -> Result<Arc<Access>, No> {
        let a = self.current(ip, bearer)?;
        self.backups.allowed(&a.access)?;
        if !a.hash.starts_with('~') {
            return Err((403, "factor_required", "Set up an authenticator under Access before making backups."));
        }
        Ok(a.access)
    }

    fn current(&self, ip: IpAddr, bearer: &str) -> Result<Account, No> {
        let (Some(known), true) = self.accounts(Some(Instant::now()), Duration::from_secs(3)) else { return Err(UNKNOWN) };
        let Who::Account(access) = judge(crate::link::keys(), Some(&known), false, Some(bearer), ip, unix_now())? else { return Err(OPEN) };
        known.iter().find(|a| (&a.user, &a.host) == (&access.who.0, &access.who.1)).cloned().ok_or(ENDED)
    }

    /// The session is rechecked on both requests. The first requires the
    /// password, the second a ticket tied to this exact session.
    pub fn enrol(&self, ip: IpAddr, bearer: &str, body: &str) -> Result<String, No> {
        let a = &self.current(ip, bearer)?;
        let mark = crate::auth::web_mark(&a.hash);
        let mut request = parse_json(body).ok_or(DENIED)?;
        if mark.is_some() && request.get("password").is_none() {
            match self.approve(ip, bearer, "/api/factor", body)? {
                Action::Review(r) => return Ok(r),
                Action::Approved(inner) => request = parse_json(&inner).ok_or(DENIED)?,
            }
        } else if mark.is_some() && request.get("ticket").is_some() {
            return Err(DENIED);
        }
        let text = |k| request.get(k).and_then(J::str);
        let source = setup_source(ip, &a.user);
        factor::ask(&self.members, &format!("setup {source}"))?;
        let session = format!("setup.{}.{bearer}", account_bytes(a));
        let answer = if let Some(ticket) = text("ticket") {
            let (mark, answer) = factor::finish(&self.members, &identity(a), &session, ticket, text("code").ok_or(factor::WRONG)?, unix_now())?;
            let event = if crate::auth::web_mark(&a.hash).is_some() { "replaced" } else { "set up" };
            change_mark(&mut self.sql(), a, &mark)?;
            eprintln!("nadb: console factor {event} for {:?}@{:?} from {ip} on node {}", a.user, a.host, self.me);
            answer
        } else {
            let want = hmac::sign(&self.blind, mark.map_or(a.hash.as_str(), |m| m.1).as_bytes());
            hmac::verify(&self.blind, native_hash(text("password").ok_or(DENIED)?).as_bytes(), want.as_ref()).map_err(|_| DENIED)?;
            factor::start(&a.user, &session, unix_now())?
        };
        let _ = factor::ask(&self.members, &format!("allow {source}"));
        Ok(answer)
    }

    /// A connection for what an account asks to be changed.
    pub fn sql(&self) -> SqlConn {
        SqlConn::of_node(self.members.clone(), self.me)
    }

    /// Without logins a node answers only to its address: a page elsewhere
    /// could give its own name this machine's address and read everything.
    pub fn host_ok(&self, host: &str) -> bool {
        let name = name_of(host);
        crate::link::open_lan() || name.is_empty() || name.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() || self.is_us(name) || self.origins.iter().any(|o| o.split_once("://").is_some_and(|(_, h)| name_of(h) == name))
    }

    fn is_us(&self, name: &str) -> bool {
        matches!(name, "localhost" | "127.0.0.1" | "[::1]") || self.members.iter().any(|m| m.host.eq_ignore_ascii_case(name))
    }
}

/// The port of `--http`, if the console is there at the member's address too.
fn console_port(http: &str, host: &str) -> Option<u16> {
    let (at, port) = http.rsplit_once(':')?;
    let port = port.parse().ok()?;
    let ips = |h: &str| (h.trim_matches(['[', ']']), 0).to_socket_addrs().map(|a| a.map(|a| a.ip()).collect::<Vec<_>>()).unwrap_or_default();
    let at = ips(at);
    (at.iter().any(|i| i.is_unspecified()) || ips(host).iter().any(|i| at.contains(i))).then_some(port)
}

/// "host:port" as a name (one for this machine) and a port.
fn place(host: &str, port: u16) -> Option<(String, u16)> {
    let name = name_of(host);
    let port = match &host[name.len()..] {
        "" => port,
        p => p.strip_prefix(':')?.parse().ok()?,
    };
    Some((one_name(name), port))
}

fn one_name(name: &str) -> String {
    if matches!(name, "localhost" | "[::1]") { "127.0.0.1".into() } else { name.to_ascii_lowercase() }
}

/// "host:port" without the port.
fn name_of(host: &str) -> &str {
    let end = if host.starts_with('[') { host.find(']').map(|i| i + 1) } else { host.find(':') };
    &host[..end.unwrap_or(host.len())]
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `may_open`: this caller may look around a cluster without accounts.
fn judge(keys: &[Key], known: Option<&Known>, may_open: bool, bearer: Option<&str>, ip: IpAddr, now: u64) -> Result<Who, No> {
    if known.is_some_and(|k| k.is_empty()) {
        return if may_open { Ok(Who::Open("no_accounts")) } else { Err(NOBODY) };
    }
    let Some(t) = bearer else { return Err(if known.is_some() { LOGIN } else { UNKNOWN }) };
    let (key, t) = read_token(keys, t).ok_or(BAD)?;
    if t.expires <= now {
        return Err(EXPIRED);
    }
    // (A login does not go with its token to where it could not be made ...)
    if !crate::hosts::fits(&t.host, ip) {
        return Err(ELSEWHERE);
    }
    let Some(known) = known else { return Ok(Who::StatusOnly) };
    let a = known.iter().find(|a| a.user == t.user && a.host == t.host && a.hash != LOCKED).ok_or(ENDED)?;
    hmac::verify(&key.token, account_bytes(a).as_bytes(), &t.stamp).map_err(|_| ENDED)?;
    if a.locked {
        return Err(LOCKED_NOW);
    }
    // (... nor to where another account of that name is the one: a role too,
    // which lets nobody in.)
    if !crate::hosts::choose(known, |a| (&a.user, &a.host), &t.user, ip).is_some_and(|c| std::ptr::eq(c, a)) {
        return Err(ELSEWHERE);
    }
    Ok(Who::Account(a.access.clone()))
}

/// What a token is bound to. (Hex, so that no name can look like two.)
fn account_bytes(a: &Account) -> String {
    // The id is what tells an account from one made again with the same
    // password: the hash has no salt, and `created` counts whole seconds.
    let id = if a.id.is_empty() { String::new() } else { format!(".{}", hex(a.id.as_bytes())) };
    format!("account.{}.{}.{}.{}{}", hex(a.user.as_bytes()), hex(a.host.as_bytes()), hex(a.hash.as_bytes()), hex(a.created.as_bytes()), id)
}

fn token(key: &Key, a: &Account, expires: u64) -> String {
    let stamp = hmac::sign(&key.token, account_bytes(a).as_bytes());
    let t = format!("nadb1.{}.{}.{}.{}", expires, hex(a.user.as_bytes()), hex(a.host.as_bytes()), hex(stamp.as_ref()));
    let mac = hmac::sign(&key.token, t.as_bytes());
    format!("{}.{}", t, hex(mac.as_ref()))
}

struct Token {
    expires: u64,
    user: String,
    host: String,
    stamp: Vec<u8>,
}

/// A token one of our keys has signed, and that key. Nothing in it is
/// looked at before its mac was checked.
fn read_token<'a>(keys: &'a [Key], t: &str) -> Option<(&'a Key, Token)> {
    if t.len() > 2048 {
        return None;
    }
    let (body, mac) = t.rsplit_once('.')?;
    let mac = unhex(mac)?;
    let key = keys.iter().find(|k| hmac::verify(&k.token, body.as_bytes(), &mac).is_ok())?;
    let p: Vec<&str> = body.split('.').collect();
    let ["nadb1", expires, user, host, stamp] = p[..] else { return None };
    let text = |h: &str| String::from_utf8(unhex(h)?).ok();
    Some((key, Token { expires: expires.parse().ok()?, user: text(user)?, host: text(host)?, stamp: unhex(stamp)? }))
}

fn read_accounts(sql: &mut SqlConn) -> Result<(Vec<Account>, Arc<Acl>), String> {
    // None: there is no such table.
    let mut ask = |q: &str| -> Result<Option<Vec<Vec<String>>>, String> {
        let ans = sql.run(SYSTEM_DB, q);
        let j = parse_json(&ans).ok_or("unreadable answer")?;
        if j.get("ok") != Some(&J::Bool(true)) {
            let detail = j.get("detail").or_else(|| j.get("error")).and_then(|d| d.str()).unwrap_or("").to_string();
            return if detail.contains("does not exist") || detail.contains("no_table") { Ok(None) } else { Err(detail) };
        }
        let Some(J::Arr(rows)) = j.get("rows") else { return Err("an answer without rows".into()) };
        Ok(Some(rows.iter().map(|r| if let J::Arr(c) = r { c.iter().map(|v| v.str().unwrap_or("").to_string()).collect() } else { Vec::new() }).collect()))
    };
    let at = |r: &[String], i: usize| r.get(i).cloned().unwrap_or_default();
    let users = match ask("SELECT user, host, auth_string, created, id FROM users") {
        Err(e) if crate::auth::no_id(&e) => ask("SELECT user, host, auth_string, created FROM users"),
        r => r,
    };
    let users = match users? {
        Some(u) => u,
        None => {
            crate::auth::lost(sql).map_err(|e| e.1)?;
            Vec::new()
        }
    };
    // (Roles alone close nothing: as the MySQL port. They do not log in, but
    // may be the account that a name stands for.)
    if users.iter().all(|u| at(u, 2) == LOCKED) {
        return Ok(Default::default());
    }
    let acl = Arc::new(crate::accounts::read(sql, &mut Vec::new())?);
    let all = users
        .iter()
        .map(|u| Account {
            user: at(u, 0),
            host: at(u, 1),
            hash: at(u, 2),
            created: at(u, 3),
            id: at(u, 4),
            locked: acl.account(&(at(u, 0), at(u, 1))).is_some_and(|a| a.locked()),
            access: acl.access(&(at(u, 0), at(u, 1)), None),
        })
        .collect();
    Ok((all, acl))
}

fn name_key(user: &str) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, user.as_bytes()).as_ref())
}

fn source(ip: IpAddr, user: &str) -> String {
    format!("{ip} u{}", name_key(user))
}

fn setup_source(ip: IpAddr, user: &str) -> String {
    format!("{ip} setup.{}", name_key(user))
}

fn code_source(ip: IpAddr, user: &str, code: &str) -> String {
    let kind = if factor::clean(code).len() == 6 { "app" } else { "recovery" };
    format!("{ip} {kind}.{}", name_key(user))
}

fn authenticate<'a>(blind: &hmac::Key, found: Option<&'a Account>, password: &str) -> Option<&'a Account> {
    // Compare against one native hash before interpreting any marker.
    const DUMMY: &str = "*0000000000000000000000000000000000000000";
    let raw = found.map_or(DUMMY, |a| a.hash.as_str());
    let marked = raw.starts_with(['~', '#']);
    let stored = if marked { raw.get(23..).unwrap_or(DUMMY) } else { raw };
    let want = hmac::sign(blind, stored.as_bytes());
    hmac::verify(blind, native_hash(password).as_bytes(), want.as_ref()).ok()?;
    found.filter(|_| !marked || crate::auth::web_mark(raw).is_some())
}

fn identity(a: &Account) -> String {
    format!("{}.{}.{}", hex(a.user.as_bytes()), hex(a.host.as_bytes()), nadb_sql::acl::born(&a.created, &a.id))
}

/// A previous version rewrites auth_string on SET PASSWORD. An enforced
/// CHECK makes that operation fail instead of quietly removing the marker.
fn change_mark(sql: &mut SqlConn, a: &Account, mark: &str) -> Result<(), No> {
    use crate::auth::lit;
    let old = crate::auth::web_mark(&a.hash);
    if old.is_none() && !mark.is_empty() {
        let check = "ALTER TABLE users ADD CONSTRAINT nadb_console_mark CHECK (plugin <> 'nadb_web' OR LEFT(auth_string, 1) IN ('~', '#'))";
        let there = |sql: &mut SqlConn| sql.run(SYSTEM_DB, "SHOW CREATE TABLE users").contains("nadb_console_mark");
        if !there(sql) && crate::field(&sql.run(SYSTEM_DB, check), "ok") != Some("true") && !there(sql) {
            return Err((409, "guard", "Cannot protect this account against older versions. Setup stopped."));
        }
    }
    let plugin = if mark.is_empty() { "mysql_native_password" } else { "nadb_web" };
    let hash = format!("{mark}{}", old.map_or(a.hash.as_str(), |m| m.1));
    let fresh = hex(&crate::link::random::<16>().map_err(|_| UNKNOWN)?);
    // An account predating ids must keep its empty birth prefix too.
    let id = rotate_id(&a.id, &fresh);
    let q = format!("UPDATE users SET auth_string = {}, plugin = '{}', id = {} WHERE user = {} AND host = {} AND id = {} AND auth_string = {} AND created = {}",
        lit(&hash), plugin, lit(&id), lit(&a.user), lit(&a.host), lit(&a.id), lit(&a.hash), lit(&a.created));
    let r = sql.run(SYSTEM_DB, &q);
    if crate::field(&r, "affected") != Some("1") {
        return Err((409, "changed", "Cannot confirm the account change. Log in again and check the account."));
    }
    Ok(())
}

fn rotate_id(old: &str, fresh: &str) -> String {
    let born = if old.len() == 32 { old.get(..16).unwrap_or("") } else { "" };
    format!("{born}{}", &fresh[16..])
}

fn named<'a>(accounts: &'a [Account], name: &str) -> Result<&'a Account, &'static str> {
    let mut found = accounts.iter().filter(|a| a.hash != LOCKED && (a.user == name ||
        name.rsplit_once('@') == Some((a.user.as_str(), a.host.as_str()))));
    let a = found.next().ok_or("no such account")?;
    if found.next().is_some() {
        return Err("more than one account matches, give NAME@HOST");
    }
    Ok(a)
}

fn operator(status: &str) -> Option<u32> {
    let mut uid = status.lines().find_map(|s| s.strip_prefix("Uid:"))?.split_whitespace();
    let real = uid.next()?.parse().ok()?;
    (uid.next()? == "0").then_some(real)
}

/// Who runs this command as root: the account it was started from.
pub fn local_root() -> Option<u32> {
    operator(&std::fs::read_to_string("/proc/self/status").unwrap_or_default())
}

/// Local operator only. No HTTP path accepts an account name to reset.
pub fn manage(members: Vec<Member>, action: &str, name: &str) -> Result<(), &'static str> {
    let uid = local_root().ok_or("run nadb login as root on a node")?;
    if crate::link::keys().is_empty() {
        return Err("a cluster key is required");
    }
    let mut sql = SqlConn::new(members.clone());
    let (accounts, _) = read_accounts(&mut sql).map_err(|_| UNKNOWN.2)?;
    let a = named(&accounts, name)?;
    let old = crate::auth::web_mark(&a.hash).map(|m| m.0);
    let mark = match (action, old) {
        ("reset", Some(m)) if m.starts_with('~') => String::new(),
        ("allow", Some(m)) if m.starts_with('#') => String::new(),
        ("block", None) => {
            factor::ask(&members, "ready").map_err(|e| e.2)?;
            format!("#{}", data_encoding::BASE64URL_NOPAD.encode(&crate::link::random::<16>().map_err(|_| UNKNOWN.2)?))
        }
        _ => return Err("reset needs an authenticator, allow needs a web block, block needs an account without an authenticator"),
    };
    change_mark(&mut sql, a, &mark).map_err(|e| e.2)?;
    let audit = format!("nadb login {action} by uid {uid}, holder of the cluster key, for {:?} at {:?} at {}", a.user, a.host, unix_now());
    eprintln!("{audit}");
    let _ = std::process::Command::new("/usr/bin/logger").args(["-t", "nadb", "--", &audit]).status();
    Ok(())
}

// Report the first refusal immediately. The accounts thread prints
// the remaining count even if the burst ends before the next login.
#[derive(Default)]
struct Refusals(HashMap<String, u64>);

impl Refusals {
    fn first(&mut self, who: &str) -> bool {
        let key = if self.0.len() >= 256 && !self.0.contains_key(who) { "other accounts and sources" } else { who };
        let count = self.0.entry(key.into()).or_default();
        *count += 1;
        *count == 1
    }
}

/// Failed logins, by address and by user name, in windows of a minute.
#[derive(Default)]
pub(crate) struct Tries(HashMap<String, (Instant, u32)>);

impl Tries {
    const WINDOW: Duration = Duration::from_secs(60);
    /// By address, by user name (from anywhere).
    const MOST: [u32; 2] = [10, 30];

    /// Count a try; false: not now. Refused ones do not make it last longer.
    pub(crate) fn start(&mut self, names: &[String; 2], now: Instant) -> bool {
        if self.0.len() + names.len() > 10_000 {
            self.0.retain(|_, t| now.duration_since(t.0) < Self::WINDOW);
            if self.0.len() + names.len() > 10_000 {
                return false;
            }
        }
        let n = |k: &String| self.0.get(k).filter(|t| now.duration_since(t.0) < Self::WINDOW).map_or(0, |t| t.1);
        if names.iter().zip(Self::MOST).any(|(k, most)| n(k) >= most) {
            return false;
        }
        for k in names {
            let t = self.0.entry(k.clone()).or_insert((now, 0));
            if now.duration_since(t.0) >= Self::WINDOW {
                *t = (now, 0);
            }
            t.1 += 1;
        }
        true
    }

    /// It was no failure.
    pub(crate) fn forgive(&mut self, names: &[String; 2]) {
        for k in names {
            if let Some(t) = self.0.get_mut(k) {
                t.1 = t.1.saturating_sub(1);
            }
        }
    }
}

/// One machine: an IPv6 one has a whole /64 of addresses.
pub(crate) fn near(ip: IpAddr) -> String {
    match ip {
        IpAddr::V6(v) => format!("net {:x?}", &v.segments()[..4]),
        v4 => format!("ip {}", v4),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    fn key(b: u8) -> Key {
        Key::new(&[b; 32])
    }

    fn may(user: &str, grants: &[(&str, &str, &str)]) -> Arc<Access> {
        let grants = grants.iter().map(|(d, t, p)| (d.to_string(), t.to_string(), vec![p.to_string()])).collect();
        Arc::new(Access { who: (user.into(), "%".into()), grants, ..Access::default() })
    }

    fn account(user: &str, password: &str) -> Account {
        Account { user: user.into(), host: "%".into(), hash: native_hash(password), created: "2026-01-01 00:00:00".into(), id: String::new(), locked: false, access: may(user, &[]) }
    }

    #[test]
    fn operator_and_qualified_name() {
        let mut a = account("user", "");
        let any = a.clone();
        a.host = "localhost".into();
        let users = [a, any];
        assert!(named(&users, "user").is_err());
        assert_eq!(named(&users, "user@%").unwrap().host, "%");
        assert!(named(&users, "user@other").is_err());
        assert_eq!(operator("Uid:\t42 0 0 0"), Some(42));
        assert_eq!(operator("Uid:\t0 42 0 0"), None);
    }

    #[test]
    fn password_check_has_one_denial_for_every_kind_of_name() {
        let k = key(4);
        let a = account("user", "");
        let mut restricted = a.clone();
        restricted.hash = format!("~{}", data_encoding::BASE64URL_NOPAD.encode(&[3; 16]));
        for found in [None, Some(&a), Some(&restricted)] {
            assert!(authenticate(&k.token, found, "wrong").is_none());
            assert_eq!(authenticate(&k.token, found, "").is_some(), found.is_some());
        }
        let app = code_source(HERE, "user", "123 456");
        assert_ne!(app, code_source(HERE, "user", "recovery"));
        assert_ne!(app, source(HERE, "user"));
        assert_ne!(setup_source(HERE, "user"), source(HERE, "user"));
        assert_ne!(setup_source(HERE, "user"), app);
        assert_eq!(source(HERE, "user").len(), source(HERE, &"u".repeat(10000)).len());
    }

    #[test]
    fn log_bursts_have_a_count_per_account_and_source() {
        let mut log = Refusals::default();
        assert!(log.first("a"));
        assert!(!log.first("a"));
        assert!(log.first("b"));
        assert_eq!(log.0["a"], 2);
        assert_eq!(log.0["b"], 1);
    }

    #[test]
    fn tries_stay_bounded() {
        let mut tries = Tries::default();
        let now = Instant::now();
        for n in 0..5000 {
            assert!(tries.start(&[format!("source {n}"), format!("user {n}")], now));
        }
        assert!(!tries.start(&["source".into(),"other".into()], now));
        assert!(tries.start(&["source".into(),"other".into()], now + Tries::WINDOW));
    }

    #[test]
    fn rotating_the_session_keeps_the_factor_binding_even_on_legacy_accounts() {
        for old in ["", "0123456789abcdef", "0123456789abcdef1234567890abcdef"] {
            let mut a = account("user", "");
            a.id = old.into();
            let bound = identity(&a);
            a.id = rotate_id(old, &"f".repeat(32));
            assert_eq!(bound, identity(&a));
            assert_ne!(old, a.id);
        }
    }

    fn word(r: Result<Who, No>) -> &'static str {
        match r {
            Ok(Who::Open(w)) => w,
            Ok(Who::Account(_)) => "in",
            Ok(Who::StatusOnly) => "status",
            Err(no) => no.1,
        }
    }

    #[test]
    fn a_token_holds_until_its_account_changes() {
        let keys = [key(1)];
        let app = |pw| account("app", pw);
        let t = token(&keys[0], &app("a"), 1000);
        let see = |keys: &[Key], known: Vec<Account>, t: &str, now| word(judge(keys, Some(&Arc::new(known)), false, Some(t), HERE, now));
        assert_eq!(see(&keys, vec![account("root", "a"), app("a")], &t, 999), "in");
        assert_eq!(see(&keys, vec![app("a")], &t, 1000), "expired");
        assert_eq!(see(&keys, vec![app("b")], &t, 999), "ended", "another password");
        assert_eq!(see(&keys, vec![account("root", "a")], &t, 999), "ended", "dropped");
        assert_eq!(see(&keys, vec![Account { locked: true, ..app("a") }], &t, 999), "ended");
        let again = Account { created: "2026-01-02 00:00:00".into(), ..app("a") };
        assert_eq!(see(&keys, vec![again], &t, 999), "ended", "dropped and made again with the same password");
        let made = |id: &str| Account { id: id.into(), ..app("a") };
        let t1 = token(&keys[0], &made("01"), 1000);
        assert_eq!(see(&keys, vec![made("01")], &t1, 999), "in");
        assert_eq!(see(&keys, vec![made("02")], &t1, 999), "ended", "the same, within a second");
        assert_eq!(see(&keys, vec![made("01")], &t, 999), "ended", "one from before there were ids, made again");
        // Another cluster's; and while keys are changed, both.
        assert_eq!(see(&[key(2)], vec![app("a")], &t, 999), "login");
        assert_eq!(see(&[key(2), key(1)], vec![app("a")], &t, 999), "in");
        // Any character of it changed.
        for i in 0..t.len() {
            let mut b = t.clone().into_bytes();
            b[i] = if b[i] == b'1' { b'2' } else { b'1' };
            let b = String::from_utf8(b).unwrap();
            assert_eq!(see(&keys, vec![app("a")], &b, 999), "login", "{}", b);
        }
        for bad in ["", ".", "nadb1", "nadb1.....", &t[..t.len() - 1], &format!("{}00", t), &"é.".repeat(99), &"a".repeat(5000)] {
            assert_eq!(see(&keys, vec![app("a")], bad, 999), "login");
        }
    }

    #[test]
    fn a_token_goes_nowhere_its_account_may_not() {
        let keys = [key(1)];
        let a = |host: &str| Account { host: host.into(), ..account("app", "a") };
        for (host, ip, want) in [("%", "192.0.2.9", "in"), ("localhost", "127.0.0.1", "in"), ("localhost", "192.0.2.9", "elsewhere"), ("192.0.2.%", "::ffff:192.0.2.9", "in"), ("192.0.2.%", "192.0.3.9", "elsewhere"), ("app.example.org", "192.0.2.9", "elsewhere")] {
            let t = token(&keys[0], &a(host), 1000);
            let known = Arc::new(vec![account("app", "a"), a(host)]);
            assert_eq!(word(judge(&keys, Some(&known), false, Some(&t), ip.parse().unwrap(), 1)), want, "{} {}", host, ip);
            assert_eq!(word(judge(&keys, None, false, Some(&t), ip.parse().unwrap(), 1)), if want == "in" { "status" } else { want });
        }
        // Nor to where another of that name is the one, a role too.
        let t = token(&keys[0], &a("%"), 1000);
        let see = |known: &[Account], ip: &str| word(judge(&keys, Some(&Arc::new(known.to_vec())), false, Some(&t), ip.parse().unwrap(), 1));
        for narrow in [a("192.0.2.9"), a("192.0.2.%"), Account { hash: LOCKED.into(), ..a("192.0.2.9") }] {
            assert_eq!((see(&[a("%"), narrow.clone()], "192.0.2.9"), see(&[a("%"), narrow], "192.0.3.9")), ("elsewhere", "in"));
        }
        assert_eq!(see(&[a("%"), a("app.example.org"), Account { user: "other".into(), ..a("192.0.2.9") }], "192.0.2.9"), "in");
    }

    #[test]
    fn who_gets_in_without_one() {
        let keys = [key(1)];
        let (none, some): (Known, Known) = (Arc::new(vec![]), Arc::new(vec![account("app", "a")]));
        let t = token(&keys[0], &some[0], 1000);
        assert_eq!(word(judge(&keys, Some(&none), true, None, HERE, 1)), "no_accounts");
        assert!(matches!(judge(&keys, Some(&none), false, None, HERE, 1), Err((403, _, _))));
        assert_eq!(word(judge(&keys, Some(&some), true, None, HERE, 1)), "login");
        // The accounts cannot be read: nothing but the status, and that
        // only with a token of ours.
        assert_eq!(word(judge(&keys, None, true, None, HERE, 1)), "accounts");
        assert_eq!(word(judge(&keys, None, true, Some(&t), HERE, 1)), "status");
        assert_eq!(word(judge(&keys, None, true, Some(&t), HERE, 1000)), "expired");
        assert!(!Who::StatusOnly.may_read("a.b"));
    }

    #[test]
    fn grants_hold_for_rows() {
        let who = Who::Account(may("app", &[("shop", "*", "SELECT"), ("crm", "notes", "SELECT"), ("log", "*", "INSERT")]));
        let see = |t: &str| who.may_read(t);
        assert!(see("shop.orders") && see("crm.notes"));
        assert!(!see("crm.people") && !see("log.lines") && !see("nadb_system.users") && !see("orders") && !see("shop.x.y") && !see(""));
        assert!(!Who::Account(may("app", &[])).may_read("shop.orders"));
        assert!(Who::Account(Arc::new(Access { all: true, ..Access::default() })).may_read("shop.orders"));
    }

    #[test]
    fn failed_logins_run_out() {
        let t0 = Instant::now();
        let mut t = Tries::default();
        let n = |ip: u8, user: &str| [near(IpAddr::from([192, 0, 2, ip])), format!("user {}", name_key(user))];
        assert!((0..10).all(|i| t.start(&n(1, &format!("u{}", i)), t0)));
        assert!(!t.start(&n(1, "u99"), t0) && t.start(&n(2, "u99"), t0), "by address");
        assert!(t.start(&n(1, "u99"), t0 + Duration::from_secs(61)));
        let mut t = Tries::default();
        assert_eq!((0..50u8).filter(|i| t.start(&n(*i, "root"), t0)).count(), 30, "by name");
        // Those that were right do not count.
        let mut t = Tries::default();
        for _ in 0..50 {
            assert!(t.start(&n(1, "app"), t0));
            t.forgive(&n(1, "app"));
        }
        assert_eq!(near("2001:db8::1".parse().unwrap()), near("2001:db8::ffff".parse().unwrap()));
    }

    #[test]
    fn pages_that_may_read_answers() {
        let members = crate::cluster::parse("0=D@192.0.2.1:1:2,1=D@db2.example:1:2").unwrap();
        let d = Door::new(members, 0, vec!["https://ops.example".into()], "0.0.0.0:7300".into(), crate::web_backup::Backups::new(0, None, None, vec![]));
        // What node 1 said; and just now, so it is not asked again.
        d.said.lock().unwrap().insert(1, (Instant::now(), Said { up: true, port: Some(7301), ..Said::default() }));
        assert_eq!(d.consoles(), [("192.0.2.1".to_string(), 7300), ("db2.example".to_string(), 7301)]);
        let ok = |o: &str| d.origin_ok(o, "192.0.2.7:7300");
        assert!(ok("http://192.0.2.1:7300") && ok("http://DB2.example:7301") && ok("http://192.0.2.7:7300") && ok("https://ops.example"));
        // Another port of a node's machine is not the node.
        for no in ["http://192.0.2.1:7301", "http://192.0.2.1", "http://db2.example:7300", "http://db2.example", "http://192.0.2.7:1", "http://localhost:8790", "http://192.0.2.1:7300:7300", "http://192.0.2.1:7300x"] {
            assert!(!ok(no), "{}", no);
        }
        assert!(d.origin_ok("http://localhost:7300", "127.0.0.1:7300") && d.origin_ok("https://a.example", "a.example"));
        assert_eq!((console_port("127.0.0.1:7300", "192.0.2.1"), console_port("127.0.0.1:7300", "127.0.0.1"), console_port("[::]:80", "192.0.2.1"), console_port("null", "192.0.2.1")), (None, Some(7300), Some(80), None));
        assert!(!ok("http://evil.example") && !ok("null") && !ok("http://ops.example") && !ok("http://192.0.2.1.evil.example") && !ok("http://192.0.2.1@evil.example"));
        assert!(d.host_ok("192.0.2.9:7300") && d.host_ok("localhost:1") && d.host_ok("[::1]:1") && d.host_ok("db2.example:1") && d.host_ok("ops.example"));
        assert!(!d.host_ok("evil.example:7300"));
    }
}
