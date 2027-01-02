//! Accounts, roles and grants (doc 06 section 2), read from the tables of
//! `nadb_system` with the catalog. An account's rights are its own and those
//! of its active roles: one `Access`, which the check of a statement
//! (access.rs) and what SHOW and information_schema show are asked of.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use crate::catalog::{prefix, Catalog, Reader};
use crate::policy::{Cmd, Mapping, Policy, Rule, Security};
use crate::value::row_decode;

pub const SYSTEM_DB: &str = "nadb_system";
/// In place of the hash of its password: nobody can log in as it.
pub const LOCKED: &str = "!";
pub const USERS: &str = "users";
pub const GRANTS: &str = "grants";
pub const COLUMN_GRANTS: &str = "column_grants";
pub const ROLE_GRANTS: &str = "role_grants";
pub const DEFAULT_ROLES: &str = "default_roles";
/// (user, host, name, value); user and host empty: of all accounts.
pub const OPTIONS: &str = "account_options";
pub const ROW_SECURITY: &str = "row_security";
pub const ROW_POLICIES: &str = "row_policies";
pub const TOKEN_MAPPINGS: &str = "token_mappings";
const TABLES: [&str; 9] = [USERS, GRANTS, COLUMN_GRANTS, ROLE_GRANTS, DEFAULT_ROLES, OPTIONS, ROW_SECURITY, ROW_POLICIES, TOKEN_MAPPINGS];

/// Options of an account (OPTIONS), and of all.
pub const IS_ROLE: &str = "role";
/// ACCOUNT LOCK: no login.
pub const LOCK: &str = "locked";
/// When it was made, or what it is and may do was changed last.
pub const CHANGED: &str = "changed";
pub const ACTIVATE_ALL: &str = "activate_all_roles_on_login";
pub const MANDATORY: &str = "mandatory_roles";
/// It is not held to row policies.
pub const BYPASS: &str = "bypass_row_security";
/// It must send a token to read a table with row policies.
pub const NEEDS_TOKEN: &str = "require_token";

/// The privileges nadb checks. ALL [PRIVILEGES] = every one but GRANT OPTION.
pub const PRIVS: &[&str] = &["SELECT", "INSERT", "UPDATE", "DELETE", "CREATE", "DROP", "ALTER", "INDEX", "REFERENCES", CREATE_TEMPORARY, "CREATE USER", TRIGGER, "EXECUTE", "CREATE ROUTINE", "ALTER ROUTINE", FILE, "GRANT OPTION"];
/// Of procedures (docs/20-procedures.md): of a database or of all, never of a
/// table. They came with 0.1.6, as TRIGGER with 0.1.4; beside all the others
/// each that is not given is written with NO before it.
pub const ROUTINE: [&str; 3] = ["EXECUTE", "CREATE ROUTINE", "ALTER ROUTINE"];
const NO_ROUTINE: [&str; 3] = ["NO EXECUTE", "NO CREATE ROUTINE", "NO ALTER ROUTINE"];
/// To read a file of the node's machine (LOAD DATA INFILE): only ON *.*. It
/// came with 0.1.9, in the way of ROUTINE.
pub const FILE: &str = "FILE";
const NO_FILE: &str = "NO FILE";
/// To make, drop and see triggers. It came with 0.1.4: `with_trigger`.
pub const TRIGGER: &str = "TRIGGER";
/// Written beside all the others where TRIGGER is not given.
const NO_TRIGGER: &str = "NO TRIGGER";
/// It is of a database or of all, never of a table.
pub const CREATE_TEMPORARY: &str = "CREATE TEMPORARY TABLES";
/// Those that can be given on columns.
pub const COLUMN_PRIVS: [&str; 4] = ["SELECT", "INSERT", "UPDATE", "REFERENCES"];

/// What tells an account from one made later under the same name: of its row
/// in `users`. (`id`: 16 digits of its CREATE USER, 16 of its password; an
/// account from before there were ids has none of the first.)
pub fn born(created: &str, id: &str) -> String {
    format!("{}/{}", if id.len() == 32 { id.get(..16).unwrap_or("") } else { "" }, created)
}

/// (user, host).
pub type Who = (String, String);

/// A grant row: (db, tbl, privileges), `*` for every.
pub type GrantRow = (String, String, Vec<String>);

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnGrant {
    pub db: String,
    pub tbl: String,
    pub col: String,
    pub privs: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Account {
    /// It is in `users` (rights may be kept of one that is not).
    pub exists: bool,
    /// Which one of this name it is (`born`).
    pub born: String,
    pub grants: Vec<GrantRow>,
    pub columns: Vec<ColumnGrant>,
    /// Roles granted to it, and whether it may grant them on.
    pub roles: Vec<(Who, bool)>,
    pub defaults: Vec<Who>,
    pub options: BTreeMap<String, String>,
}

impl Account {
    pub fn locked(&self) -> bool {
        self.options.get(LOCK).is_some_and(|v| v == "1")
    }
}

#[derive(Default)]
pub struct Acl {
    pub accounts: BTreeMap<Who, Account>,
    /// Restricted console accounts by primary row key. Only the marker,
    /// never the password hash, is needed when an account changes.
    pub web: BTreeMap<Vec<u8>, (Who, String)>,
    /// There is a grants table. (Without: every account may do everything.)
    pub limited: bool,
    /// There is an account that can log in: without one the port is open.
    pub closed: bool,
    /// There were accounts, and the table they were in is gone. DROP USER of
    /// the last one leaves the table: so this is damage, and closes the port.
    pub lost: bool,
    /// Its tables are those of a version that knows no column grants yet.
    pub earlier: bool,
    /// Of all accounts.
    pub options: BTreeMap<String, String>,
    /// Row security by table (`db.name`; policy.rs), and what makes a token good.
    pub security: Arc<BTreeMap<String, Arc<Security>>>,
    pub mappings: Vec<Arc<Mapping>>,
    /// The ids of the tables this was read from.
    ids: Vec<u32>,
    // Stores from before explicit databases kept the names of some
    // otherwise empty databases only in their grants.
    pub(crate) legacy_names: Option<BTreeSet<String>>,
    /// The mark is at 2: grants name no database any more.
    pub(crate) names_fixed: bool,
    made: Mutex<HashMap<(Who, Option<String>), Arc<Access>>>,
}

/// What an account may do with the roles it has active.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Access {
    pub who: Who,
    /// Everything.
    pub all: bool,
    pub grants: Vec<GrantRow>,
    pub columns: Vec<ColumnGrant>,
    /// The active roles, sorted.
    pub active: Vec<Who>,
    /// Itself, and every role that counts for it now.
    pub names: Vec<Who>,
    /// It may do what CREATE USER takes, on everything.
    pub admin: bool,
    pub bypass: bool,
    pub needs_token: bool,
    pub security: Arc<BTreeMap<String, Arc<Security>>>,
    pub made: crate::policy::Made,
}

/// `` `r`@`%` ``.
pub fn quoted(w: &Who) -> String {
    let q = |s: &str| s.replace('`', "``");
    format!("`{}`@`{}`", q(&w.0), q(&w.1))
}

/// As CURRENT_ROLE() says it.
pub fn role_list(roles: &[Who]) -> String {
    if roles.is_empty() { "NONE".into() } else { roles.iter().map(quoted).collect::<Vec<_>>().join(",") }
}

/// Accounts in a list: `` `r`@`%` ``, 'r'@'%', r@h or r, with commas between.
pub fn read_list(text: &str) -> Option<Vec<Who>> {
    let mut out = Vec::new();
    let mut it = text.trim().chars().peekable();
    let name = |it: &mut std::iter::Peekable<std::str::Chars>| -> Option<String> {
        let mut s = String::new();
        match it.peek().copied()? {
            q @ ('`' | '\'' | '"') => {
                it.next();
                loop {
                    let c = it.next()?;
                    if c != q {
                        s.push(c);
                    } else if it.peek() == Some(&q) {
                        s.push(q);
                        it.next();
                    } else {
                        return Some(s);
                    }
                }
            }
            _ => {
                while let Some(c) = it.next_if(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.' | '-' | '%')) {
                    s.push(c);
                }
                (!s.is_empty()).then_some(s)
            }
        }
    };
    if it.peek().is_none() {
        return Some(out);
    }
    loop {
        while it.next_if(|c| c.is_whitespace()).is_some() {}
        let user = name(&mut it)?;
        let host = if it.next_if(|c| *c == '@').is_some() { name(&mut it)? } else { "%".into() };
        out.push((user, host));
        while it.next_if(|c| c.is_whitespace()).is_some() {}
        match it.next() {
            None => return Some(out),
            Some(',') => {}
            Some(_) => return None,
        }
    }
}

/// Does `on` give it (a row's privileges)?
/// Are these all that can be given on d.t (`*`: any), TRIGGER and those of
/// procedures aside?
fn all_but_trigger(d: &str, t: &str, p: &[String]) -> bool {
    PRIVS.iter().filter(|x| !["GRANT OPTION", TRIGGER, FILE].contains(x) && !ROUTINE.contains(x) && (**x != "CREATE USER" || d == "*") && (**x != CREATE_TEMPORARY || t == "*")).all(|x| has(p, x))
}

/// Who had ALL at a level before there was TRIGGER has it too, and nobody
/// else: a row with all the others has it unless it says NO TRIGGER, which
/// `kept` writes. (So also what a node of an earlier version writes.)
fn with_trigger(d: &str, t: &str, p: &mut Vec<String>) {
    let not = has(p, NO_TRIGGER);
    p.retain(|x| x != NO_TRIGGER);
    if !not && !has(p, TRIGGER) && all_but_trigger(d, t, p) {
        p.push(TRIGGER.into());
    }
    let all = t == "*" && all_but_trigger(d, t, p);
    for (x, no) in ROUTINE.into_iter().zip(NO_ROUTINE).chain([(FILE, NO_FILE)]) {
        let not = has(p, no);
        p.retain(|x| x != no);
        if all && (x != FILE || d == "*") && !not && !has(p, x) {
            p.push(x.into());
        }
    }
}

/// The privileges of a row of `grants`, as they are written.
pub fn kept(d: &str, t: &str, privs: &[String]) -> String {
    let all = all_but_trigger(d, t, privs);
    let not = all && !has(privs, TRIGGER);
    let routine = ROUTINE.into_iter().zip(NO_ROUTINE).filter(|(x, _)| all && t == "*" && !has(privs, x)).map(|(_, no)| no);
    let file = (all && d == "*" && t == "*" && !has(privs, FILE)).then_some(NO_FILE);
    PRIVS.iter().copied().filter(|p| has(privs, p)).chain(not.then_some(NO_TRIGGER)).chain(routine).chain(file).collect::<Vec<_>>().join(",")
}

/// Does `st` write FILE for an account that has not all the others too? A
/// node before 0.1.9 takes a right it does not know for one on every table,
/// and shows their names.
pub fn gives_file(st: &crate::ast::Stmt) -> bool {
    use crate::ast::{Expr, Lit, Stmt};
    let Stmt::Insert(i) = st else { return false };
    let name = i.table.rsplit('.').next().unwrap_or("");
    name.eq_ignore_ascii_case(GRANTS) && i.rows.iter().flatten().any(|e| {
        let Expr::Lit(Lit::Str(s)) = e else { return false };
        let p: Vec<String> = s.split(',').map(String::from).collect();
        has(&p, FILE) && !all_but_trigger("*", "*", &p)
    })
}

fn has(on: &[String], privilege: &str) -> bool {
    on.iter().any(|p| p == privilege)
}

impl Acl {
    /// From the tables: `rows(table, columns)` is None if there is no such table.
    pub fn build(rows: &mut dyn FnMut(&str, &[&str]) -> Result<Option<Vec<Vec<String>>>, String>) -> Result<Acl, String> {
        let mut acl = Acl::default();
        let privs = |s: &str| s.split(',').filter(|p| !p.is_empty()).map(String::from).collect::<Vec<_>>();
        let who = |r: &[String], i: usize| (r[i].clone(), r[i + 1].clone());
        for r in rows(USERS, &["user", "host", "auth_string", "created", "id"])?.unwrap_or_default() {
            acl.closed |= r.get(2).is_some_and(|h| h != LOCKED);
            let a = acl.accounts.entry(who(&r, 0)).or_default();
            let of = |i: usize| r.get(i).map_or("", |v| v);
            (a.exists, a.born) = (true, born(of(3), of(4)));
        }
        let grants = rows(GRANTS, &["user", "host", "db", "tbl", "privs"])?;
        acl.limited = grants.is_some();
        for r in grants.unwrap_or_default() {
            acl.accounts.entry(who(&r, 0)).or_default().grants.push((r[2].clone(), r[3].clone(), privs(&r[4])));
        }
        let columns = rows(COLUMN_GRANTS, &["user", "host", "db", "tbl", "col", "privs"])?;
        // (Accounts of a version without them: CREATE stood for it.)
        acl.earlier = acl.limited && columns.is_none();
        for (_, t, p) in acl.accounts.values_mut().flat_map(|a| &mut a.grants).filter(|_| acl.earlier) {
            if t == "*" && has(p, "CREATE") && !has(p, CREATE_TEMPORARY) {
                p.push(CREATE_TEMPORARY.into());
            }
        }
        for (d, t, p) in acl.accounts.values_mut().flat_map(|a| &mut a.grants) {
            with_trigger(d, t, p);
        }
        for r in columns.unwrap_or_default() {
            acl.accounts.entry(who(&r, 0)).or_default().columns.push(ColumnGrant { db: r[2].clone(), tbl: r[3].clone(), col: r[4].clone(), privs: privs(&r[5]) });
        }
        for r in rows(ROLE_GRANTS, &["user", "host", "role_user", "role_host", "admin"])?.unwrap_or_default() {
            acl.accounts.entry(who(&r, 0)).or_default().roles.push((who(&r, 2), r[4] == "1"));
        }
        for r in rows(DEFAULT_ROLES, &["user", "host", "role_user", "role_host"])?.unwrap_or_default() {
            acl.accounts.entry(who(&r, 0)).or_default().defaults.push(who(&r, 2));
        }
        for r in rows(OPTIONS, &["user", "host", "name", "value"])?.unwrap_or_default() {
            if r[0].is_empty() && r[1].is_empty() {
                acl.options.insert(r[2].clone(), r[3].clone());
            } else {
                acl.accounts.entry(who(&r, 0)).or_default().options.insert(r[2].clone(), r[3].clone());
            }
        }
        let mut security: BTreeMap<String, Security> = BTreeMap::new();
        for r in rows(ROW_SECURITY, &["db", "tbl", "enabled", "forced"])?.unwrap_or_default() {
            let x = security.entry(format!("{}.{}", r[0], r[1])).or_default();
            (x.enabled, x.forced) = (r[2] == "1", r[3] == "1");
        }
        for r in rows(ROW_POLICIES, &["db", "tbl", "name", "cmd", "restrictive", "roles", "using_sql", "check_sql"])?.unwrap_or_default() {
            let rule = |t: &str| (!t.is_empty()).then(|| Rule::new(t));
            let p = match (Cmd::of(&r[3]), read_list(&r[5])) {
                (Some(cmd), Some(to)) => Policy { name: r[2].clone(), cmd, restrictive: r[4] == "1", to, using: rule(&r[6]), check: rule(&r[7]) },
                // (Written by hand, and wrong: nobody gets past it.)
                _ => Policy { name: r[2].clone(), cmd: Cmd::All, restrictive: true, to: Vec::new(), using: rule("FALSE"), check: None },
            };
            security.entry(format!("{}.{}", r[0], r[1])).or_default().policies.push(p);
        }
        acl.security = Arc::new(security.into_iter().map(|(n, s)| (n, Arc::new(s))).collect());
        for r in rows(TOKEN_MAPPINGS, &["name", "issuer", "audience", "algorithm", "key_text", "claims", "role", "role_claim", "leeway"])?.unwrap_or_default() {
            let some = |t: &str| (!t.is_empty()).then(|| t.to_string());
            let values = r[5].lines().filter_map(|l| l.split_once('\t')).map(|(a, b)| (a.to_string(), b.to_string())).collect();
            acl.mappings.push(Arc::new(Mapping { name: r[0].clone(), issuer: r[1].clone(), audience: r[2].clone(), algorithm: r[3].clone(), key: r[4].clone(), values, role: some(&r[6]), role_claim: some(&r[7]), leeway: r[8].parse().unwrap_or(0) }));
        }
        for a in acl.accounts.values_mut() {
            a.roles.sort();
            a.defaults.sort();
        }
        Ok(acl)
    }

    pub fn load(rd: &dyn Reader, cat: &Catalog) -> Result<Acl, String> {
        let mut web = BTreeMap::new();
        let mut acl = Acl::build(&mut |table, cols| {
            let Some(def) = cat.get(&format!("{}.{}", SYSTEM_DB, table)) else { return Ok(None) };
            // (`users.id` came later; what else tells an account from another
            // may be missing in a table made by hand.)
            let at: Vec<Option<usize>> = cols.iter().map(|c| def.column(c).map(Some).or(["auth_string", "created", "id"].contains(c).then_some(None)).ok_or_else(|| format!("{} has no column {}", def.name, c))).collect::<Result<_, _>>()?;
            let (mut from, mut out) = (prefix(def.id, 0), Vec::new());
            let end = crate::catalog::prefix_end(&from);
            loop {
                let page = rd.scan(&from, &end, 1000);
                for (key, v) in &page {
                    let row = row_decode(v, def.columns.len())?;
                    let fields: Vec<_> = at.iter().map(|i| i.and_then(|i| row[i].to_text()).unwrap_or_default()).collect();
                    if table == USERS {
                        if let Some(mark) = fields[2].get(..23).filter(|m| m.starts_with(['~', '#'])) {
                            web.insert(key.clone(), ((fields[0].clone(), fields[1].clone()), mark.to_owned()));
                        }
                    }
                    out.push(fields);
                }
                match page.last() {
                    Some((k, _)) if page.len() == 1000 => {
                        from = k.clone();
                        from.push(0);
                    }
                    _ => return Ok(Some(out)),
                }
            }
        })?;
        acl.web = web;
        acl.names_fixed = rd.get(&mark_key()).as_deref() == Some(&[2]);
        if rd.get(&mark_key()).as_deref() == Some(&[1]) {
            let names = acl.accounts.values().flat_map(|a| {
                a.grants.iter().map(|g| &g.0).chain(a.columns.iter().map(|c| &c.db))
            }).filter(|n| !n.is_empty() && *n != "*" && !n.contains('.') && !crate::ddl::system_db(n)
                && !cat.databases.contains_key(*n)).cloned().collect();
            acl.legacy_names = Some(names);
        }
        acl.lost = cat.get(&format!("{}.{}", SYSTEM_DB, USERS)).is_none() && rd.get(&mark_key()).is_some();
        acl.closed |= acl.lost;
        acl.ids = TABLES.iter().filter_map(|t| cat.get(&format!("{}.{}", SYSTEM_DB, t)).map(|d| d.id)).collect();
        Ok(acl)
    }

    /// The first change to accounts or DROP after upgrade fixes those
    /// names in the same batch. From mark 2 onward grants can neither
    /// create a database nor bring one back after DROP.
    pub(crate) fn keep_legacy_names(&self, batch: &mut crate::exec::Batch) {
        if let Some(names) = &self.legacy_names {
            for db in names {
                batch.changes.entry(crate::catalog::database_key(db))
                    .or_insert_with(|| Some(crate::catalog::Database::default().encode()));
            }
            batch.put(mark_key(), vec![2]);
        }
    }

    /// The ids of the tables it was read from.
    pub fn tables(&self) -> &[u32] {
        &self.ids
    }

    pub fn account(&self, w: &Who) -> Option<&Account> {
        self.accounts.get(w).filter(|a| a.exists)
    }

    /// An account made by CREATE ROLE (or that stands for one): no login.
    pub fn is_role(&self, w: &Who) -> bool {
        self.accounts.get(w).is_some_and(|a| a.options.contains_key(IS_ROLE))
    }

    pub fn mandatory(&self) -> Vec<Who> {
        self.options.get(MANDATORY).and_then(|t| read_list(t)).unwrap_or_default()
    }

    /// The roles it may activate: granted to it itself, and the mandatory ones.
    pub fn granted(&self, w: &Who) -> Vec<Who> {
        let own = self.accounts.get(w).into_iter().flat_map(|a| a.roles.iter().map(|r| r.0.clone()));
        let all: BTreeSet<Who> = own.chain(self.mandatory()).filter(|r| r != w && self.account(r).is_some()).collect();
        all.into_iter().collect()
    }

    /// The roles a login starts with.
    pub fn at_login(&self, w: &Who) -> Vec<Who> {
        let granted = self.granted(w);
        if self.options.get(ACTIVATE_ALL).is_some_and(|v| v == "1") {
            return granted;
        }
        self.accounts.get(w).map(|a| a.defaults.iter().filter(|d| granted.contains(d)).cloned().collect()).unwrap_or_default()
    }

    /// `roles`, and every role those have been given.
    fn with_theirs(&self, roles: &[Who]) -> Vec<Who> {
        let (mut out, mut next) = (Vec::new(), roles.to_vec());
        while let Some(r) = next.pop() {
            if !out.contains(&r) {
                next.extend(self.accounts.get(&r).into_iter().flat_map(|a| a.roles.iter().map(|x| x.0.clone())));
                out.push(r);
            }
        }
        out
    }

    /// Is `role` granted to `w`, itself or through others?
    pub fn reaches(&self, w: &Who, role: &Who) -> bool {
        w == role || self.with_theirs(std::slice::from_ref(w)).contains(role)
    }

    /// What `w` may do with `roles` active (as CURRENT_ROLE() says them;
    /// None: those of a login). One that was taken away does not count.
    pub fn access(&self, w: &Who, roles: Option<&str>) -> Arc<Access> {
        let key = (w.clone(), roles.map(String::from));
        let mut made = self.made.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(a) = made.get(&key) {
            return a.clone();
        }
        let active = match roles {
            None => self.at_login(w),
            Some("NONE" | "") => Vec::new(),
            Some(t) => {
                let granted = self.granted(w);
                read_list(t).unwrap_or_default().into_iter().filter(|r| granted.contains(r)).collect()
            }
        };
        let a = Arc::new(self.with(w, active));
        if made.len() >= 256 {
            made.clear();
        }
        made.insert(key, a.clone());
        a
    }

    /// What `w` may do with these roles.
    pub fn with(&self, w: &Who, active: Vec<Who>) -> Access {
        let mut out = Access { who: w.clone(), all: !self.limited, ..Access::default() };
        out.names = std::iter::once(w.clone()).chain(self.with_theirs(&active)).collect();
        for r in out.names.clone() {
            let Some(a) = self.accounts.get(&r) else { continue };
            out.bypass |= a.options.get(BYPASS).is_some_and(|v| v == "1");
            out.needs_token |= a.options.get(NEEDS_TOKEN).is_some_and(|v| v == "1");
            for (d, t, p) in &a.grants {
                match out.grants.iter_mut().find(|g| g.0 == *d && g.1 == *t) {
                    None => out.grants.push((d.clone(), t.clone(), p.clone())),
                    Some(g) => p.iter().for_each(|p| if !g.2.contains(p) { g.2.push(p.clone()) }),
                }
            }
            for c in &a.columns {
                match out.columns.iter_mut().find(|x| x.db == c.db && x.tbl == c.tbl && x.col.eq_ignore_ascii_case(&c.col)) {
                    None => out.columns.push(c.clone()),
                    Some(x) => c.privs.iter().for_each(|p| if !x.privs.contains(p) { x.privs.push(p.clone()) }),
                }
            }
        }
        out.grants.sort();
        out.columns.sort_by(|a, b| (&a.db, &a.tbl, &a.col).cmp(&(&b.db, &b.tbl, &b.col)));
        out.active = active;
        out.active.sort();
        out.admin = out.allows("CREATE USER", "*", None);
        out.security = self.security.clone();
        out
    }
}

impl Acl {
    /// The rows of information_schema's tables of rights and roles: of the
    /// asker, or of every account if it may read those (None: may).
    pub fn tables_of_rights(&self, a: Option<&Access>) -> Vec<(&'static str, Vec<String>)> {
        let mut out = Vec::new();
        let yes = |b: bool| if b { "YES" } else { "NO" }.to_string();
        let may = a.is_none_or(|a| a.allows("SELECT", SYSTEM_DB, None));
        for (w, x) in self.accounts.iter().filter(|(w, x)| x.exists && (may || a.is_some_and(|a| a.who == **w))) {
            let grantee = format!("'{}'@'{}'", w.0, w.1);
            let mut row = |table, at: &[&str], p: &str, on: bool| out.push((table, [&grantee, "def"].into_iter().chain(at.iter().copied()).chain([p, &yes(on)]).map(String::from).collect::<Vec<_>>()));
            if !x.grants.iter().any(|g| g.0 == "*" && g.1 == "*") {
                row("user_privileges", &[], "USAGE", false);
            }
            for (d, t, p) in &x.grants {
                let (table, at) = match (d.as_str(), t.as_str()) {
                    ("*", _) => ("user_privileges", vec![]),
                    (d, "*") => ("schema_privileges", vec![d]),
                    (d, t) => ("table_privileges", vec![d, t]),
                };
                let on = has(p, "GRANT OPTION");
                p.iter().filter(|p| *p != "GRANT OPTION").for_each(|p| row(table, &at, p, on));
            }
            for c in &x.columns {
                c.privs.iter().for_each(|p| row("column_privileges", &[&c.db, &c.tbl, &c.col], p, false));
            }
        }
        let Some((a, x)) = a.and_then(|a| Some((a, self.accounts.get(&a.who)?))) else { return out };
        let mandatory = self.mandatory();
        for r in &a.active {
            out.push(("enabled_roles", vec![r.0.clone(), r.1.clone(), yes(x.defaults.contains(r)), yes(mandatory.contains(r))]));
        }
        for r in self.granted(&a.who) {
            let admin = x.roles.iter().any(|(g, admin)| *g == r && *admin);
            let me = [&a.who.0, &a.who.1, &a.who.0, &a.who.1, &r.0, &r.1].map(String::clone);
            out.push(("applicable_roles", me.into_iter().chain([yes(admin), yes(x.defaults.contains(&r)), yes(mandatory.contains(&r))]).collect()));
        }
        out
    }
}

/// GRANT OPTION, CREATE USER and FILE say nothing about a table.
fn of_data(p: &str) -> bool {
    p != "GRANT OPTION" && p != "CREATE USER" && p != FILE
}

impl Access {
    /// `privilege` on all of db.tbl (tbl None: on the database; db "*": on all).
    pub fn allows(&self, privilege: &str, db: &str, tbl: Option<&str>) -> bool {
        self.all || !self.kept_from(db, tbl) && !db.starts_with(crate::temporary::HIDDEN) && self.grants.iter().any(|(d, t, p)| (d == "*" || d == db) && (t == "*" || Some(t.as_str()) == tbl) && has(p, privilege))
    }

    /// The token mappings (HS256's secret signs tokens): only for those who
    /// may make them, whatever else was granted, also on *.*.
    fn kept_from(&self, db: &str, tbl: Option<&str>) -> bool {
        !self.admin && db == SYSTEM_DB && tbl == Some(TOKEN_MAPPINGS)
    }

    fn cols<'a>(&'a self, db: &'a str, tbl: &'a str) -> impl Iterator<Item = &'a ColumnGrant> {
        self.columns.iter().filter(move |c| c.db == db && c.tbl == tbl && !self.kept_from(db, Some(tbl)))
    }

    /// `privilege` on a column: on its table, or on itself.
    pub fn column(&self, privilege: &str, db: &str, tbl: &str, col: &str) -> bool {
        self.allows(privilege, db, Some(tbl)) || self.cols(db, tbl).any(|c| c.col.eq_ignore_ascii_case(col) && has(&c.privs, privilege))
    }

    /// ... but not on its table: on the database or everywhere, or on itself.
    pub fn column_beside(&self, privilege: &str, db: &str, tbl: &str, col: &str) -> bool {
        self.allows(privilege, db, None) || self.cols(db, tbl).any(|c| c.col.eq_ignore_ascii_case(col) && has(&c.privs, privilege))
    }

    /// `privilege` on some column.
    pub fn some_column(&self, privilege: &str, db: &str, tbl: &str) -> bool {
        self.allows(privilege, db, Some(tbl)) || self.cols(db, tbl).any(|c| has(&c.privs, privilege))
    }

    /// Any right on the whole table.
    pub fn on_table(&self, db: &str, tbl: &str) -> bool {
        self.all || !self.kept_from(db, Some(tbl)) && self.grants.iter().any(|(d, t, p)| (d == "*" || d == db) && (t == "*" || t == tbl) && p.iter().any(|p| of_data(p) && p != CREATE_TEMPORARY && !ROUTINE.contains(&p.as_str())))
    }

    /// May it know of the table? Any right on it or a column of it.
    pub fn sees(&self, db: &str, tbl: &str) -> bool {
        crate::infoschema::is_info_schema(db) || self.on_table(db, tbl) || self.cols(db, tbl).next().is_some()
    }

    /// May it list the columns and keys of the table (SHOW, DESCRIBE)? Any
    /// right on the table or a column of it; of one on the database, SELECT.
    pub fn describes(&self, db: &str, tbl: &str) -> bool {
        self.sees(db, tbl) && (crate::infoschema::is_info_schema(db) || self.allows("SELECT", db, None) || self.cols(db, tbl).next().is_some()
            || self.grants.iter().any(|(d, t, p)| d == db && t == tbl && p.iter().any(|p| of_data(p) && p != CREATE_TEMPORARY)))
    }

    pub fn sees_db(&self, db: &str) -> bool {
        self.all || crate::infoschema::is_info_schema(db) || self.grants.iter().any(|(d, _, p)| (d == "*" || d == db) && p.iter().any(|p| of_data(p))) || self.columns.iter().any(|c| c.db == db)
    }

    /// As information_schema.COLUMNS.PRIVILEGES says it ("": not to be shown).
    pub fn on_column(&self, db: &str, tbl: &str, col: &str) -> String {
        COLUMN_PRIVS.iter().filter(|p| self.column(p, db, tbl, col)).map(|p| p.to_ascii_lowercase()).collect::<Vec<_>>().join(",")
    }

    /// The row security of `db.name` that it is held to.
    pub fn held(&self, full: &str) -> Option<&Security> {
        if self.bypass {
            return None;
        }
        self.security.get(full).filter(|s| s.enabled && (s.forced || !self.admin)).map(|s| &**s)
    }

    /// Has it every right to change db.tbl that `was` had, under the same
    /// row policies (asked again at COMMIT)?
    pub fn still(&self, was: &Access, db: &str, tbl: &str) -> bool {
        let full = format!("{}.{}", db, tbl);
        // (The names decide which policies are for it.)
        let same = self.held(&full) == was.held(&full) && (self.held(&full).is_none() || self.names == was.names && self.needs_token == was.needs_token);
        same && ["SELECT", "INSERT", "UPDATE", "DELETE"].iter().all(|p| {
            self.allows(p, db, Some(tbl)) || !was.allows(p, db, Some(tbl)) && was.cols(db, tbl).filter(|c| has(&c.privs, p)).all(|c| self.column(p, db, tbl, &c.col))
        })
    }

    /// The catalog with only the tables and views it may know of.
    pub fn catalog(&self, cat: &Catalog) -> Catalog {
        let sees = |full: &String| full.split_once('.').is_some_and(|(d, t)| self.sees(d, t));
        Catalog {
            databases: Arc::new(cat.databases.iter().filter(|(d, _)| self.sees_db(d)).map(|(d, n)| (d.clone(), n.clone())).collect()),
            temporary: cat.temporary.clone(),
            tables: Arc::new(cat.tables.iter().filter(|(n, _)| sees(n)).map(|(n, t)| (n.clone(), t.clone())).collect()),
            create_sql: Arc::new(cat.create_sql.iter().filter(|(n, _)| sees(n)).map(|(n, t)| (n.clone(), t.clone())).collect()),
            views: Arc::new(cat.views.iter().filter(|(n, _)| sees(n)).map(|(n, t)| (n.clone(), t.clone())).collect()),
            // (What is shown of them is asked there: triggers::seen.)
            triggers: cat.triggers.clone(),
            procedures: cat.procedures.clone(),
            functions: cat.functions.clone(),
            events: cat.events.clone(),
            unfinished: cat.unfinished.clone(),
            acl: cat.acl.clone(),
            rows: cat.rows.clone(),
            judged: cat.judged.clone(),
        }
    }

    /// The GRANT statements SHOW GRANTS answers.
    pub fn show(&self) -> Vec<String> {
        let q = |s: &str| if s == "*" { "*".to_string() } else { format!("`{}`", s.replace('`', "``")) };
        let to = quoted(&self.who);
        let mut out = Vec::new();
        if !self.grants.iter().any(|(d, t, _)| d == "*" && t == "*") {
            out.push(format!("GRANT USAGE ON *.* TO {}", to));
        }
        // A table's own rights and those on its columns are one statement.
        let mut at: BTreeSet<(&str, &str)> = self.grants.iter().map(|g| (g.0.as_str(), g.1.as_str())).collect();
        at.extend(self.columns.iter().map(|c| (c.db.as_str(), c.tbl.as_str())));
        let none = Vec::new();
        let level = |(d, t): &(&str, &str)| (*d != "*", *t != "*", d.to_string(), t.to_string());
        let mut at: Vec<_> = at.into_iter().collect();
        at.sort_by_key(level);
        for (d, t) in at {
            let p = self.grants.iter().find(|g| g.0 == d && g.1 == t).map_or(&none, |g| &g.2);
            let all = has(p, TRIGGER) && all_but_trigger(d, t, p) && (t != "*" || ROUTINE.iter().all(|x| has(p, x))) && (d != "*" || has(p, FILE));
            let list: Vec<String> = PRIVS
                .iter()
                .filter(|x| **x != "GRANT OPTION")
                .filter_map(|x| {
                    let cols: Vec<String> = self.cols(d, t).filter(|c| has(&c.privs, x)).map(|c| q(&c.col)).collect();
                    match (has(p, x), cols.is_empty()) {
                        (true, true) => Some(x.to_string()),
                        (true, false) => Some(format!("{}, {} ({})", x, x, cols.join(", "))),
                        (false, false) => Some(format!("{} ({})", x, cols.join(", "))),
                        _ => None,
                    }
                })
                .collect();
            let list = if all { "ALL PRIVILEGES".to_string() } else if list.is_empty() { "USAGE".to_string() } else { list.join(", ") };
            out.push(format!("GRANT {} ON {}.{} TO {}{}", list, q(d), q(t), to, if has(p, "GRANT OPTION") { " WITH GRANT OPTION" } else { "" }));
        }
        out
    }
}

/// The key that says accounts or grants changed: a catalog key, so every
/// node reads them again.
pub fn mark_key() -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'C');
    k
}

/// Put the mark into a write that touches the tables of accounts.
pub fn mark(batch: &mut crate::exec::Batch, acl: &Acl) {
    let touched = acl.ids.iter().any(|id| {
        let start = id.to_be_bytes().to_vec();
        let end = crate::catalog::prefix_end(&start);
        batch.changes.range(start..end).next().is_some()
    });
    if touched {
        let kept = crate::ddl::databases_kept();
        if kept {
            acl.keep_legacy_names(batch);
        }
        batch.put(mark_key(), vec![if acl.names_fixed || kept { 2 } else { 1 }]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(u: &str) -> Who {
        (u.into(), "%".into())
    }

    fn acl(rows: &[(&str, &[&[&str]])]) -> Acl {
        Acl::build(&mut |t, _| Ok(rows.iter().find(|r| r.0 == t).map(|r| r.1.iter().map(|r| r.iter().map(|s| s.to_string()).collect()).collect()))).unwrap()
    }

    #[test]
    fn roles_give_their_rights_while_active() {
        let a = acl(&[
            (USERS, &[&["ann", "%"], &["r1", "%"], &["r2", "%"], &["r3", "%"], &["gone", "%"]]),
            (GRANTS, &[&["r1", "%", "app", "t", "SELECT"], &["r2", "%", "app", "*", "INSERT"], &["r3", "%", "app", "t", "DELETE"], &["dropped", "%", "*", "*", "SELECT"]]),
            (COLUMN_GRANTS, &[&["r1", "%", "app", "u", "x", "SELECT"]]),
            (ROLE_GRANTS, &[&["ann", "%", "r1", "%", "1"], &["ann", "%", "r2", "%", "0"], &["r2", "%", "r3", "%", "0"], &["ann", "%", "dropped", "%", "0"]]),
            (DEFAULT_ROLES, &[&["ann", "%", "r2", "%"], &["ann", "%", "dropped", "%"]]),
        ]);
        assert_eq!(a.granted(&w("ann")), [w("r1"), w("r2")]);
        // At login: the default ones, with what those have.
        let x = a.access(&w("ann"), None);
        assert_eq!(x.active, [w("r2")]);
        assert!(x.allows("INSERT", "app", Some("z")) && x.allows("DELETE", "app", Some("t")) && !x.allows("SELECT", "app", Some("t")));
        let x = a.access(&w("ann"), Some("`r1`@`%`"));
        assert!(x.allows("SELECT", "app", Some("t")) && x.column("SELECT", "app", "u", "X") && !x.column("SELECT", "app", "u", "y") && !x.allows("INSERT", "app", Some("t")));
        // None, one it was not given itself, one that is gone.
        for r in ["NONE", "", "`r3`@`%`", "`dropped`@`%`", "nonsense("] {
            assert_eq!(a.access(&w("ann"), Some(r)).grants, [], "{}", r);
        }
        assert!(a.reaches(&w("ann"), &w("r3")) && !a.reaches(&w("r3"), &w("ann")));
        assert!(!a.access(&w("nobody"), None).all);
        // With no table of grants everybody may do everything.
        assert!(acl(&[(USERS, &[&["ann", "%"]])]).access(&w("ann"), None).all);
    }

    #[test]
    fn a_loop_of_roles_ends() {
        let a = acl(&[
            (USERS, &[&["a", "%"], &["b", "%"]]),
            (GRANTS, &[&["b", "%", "*", "*", "SELECT"]]),
            (ROLE_GRANTS, &[&["a", "%", "b", "%", "0"], &["b", "%", "a", "%", "0"]]),
        ]);
        assert!(a.access(&w("a"), Some("`b`@`%`")).allows("SELECT", "x", None));
    }

    #[test]
    fn rights_lost_before_commit() {
        let g = |p: &str| Access { grants: vec![("app".into(), "*".into(), p.split(',').map(String::from).collect())], ..Default::default() };
        let c = |col: &str| Access { columns: vec![ColumnGrant { db: "app".into(), tbl: "t".into(), col: col.into(), privs: vec!["UPDATE".into()] }], ..Default::default() };
        assert!(g("SELECT,INSERT").still(&g("INSERT"), "app", "t"));
        assert!(!g("SELECT").still(&g("SELECT,INSERT"), "app", "t"));
        assert!(g("SELECT").still(&g("SELECT,CREATE"), "app", "t"));
        assert!(g("UPDATE").still(&c("a"), "app", "t") && !c("a").still(&g("UPDATE"), "app", "t"));
        assert!(!c("a").still(&c("b"), "app", "t") && c("b").still(&c("b"), "app", "t"));
    }

    /// Before there were column grants, CREATE stood for CREATE TEMPORARY TABLES.
    /// ALL of before 0.1.4 has TRIGGER, nobody else, and SHOW GRANTS says
    /// what it said.
    #[test]
    fn trigger_is_for_who_had_all() {
        const ALL: &str = "SELECT,INSERT,UPDATE,DELETE,CREATE,DROP,ALTER,INDEX,REFERENCES,CREATE TEMPORARY TABLES";
        let of = |db: &str, t: &str, p: &str| {
            let a = acl(&[(USERS, &[&["a", "%"]]), (GRANTS, &[&["a", "%", db, t, p]]), (COLUMN_GRANTS, &[])]);
            let x = a.access(&w("a"), None);
            (x.allows(TRIGGER, "app", Some("t")), x.show().last().unwrap().split(" ON ").next().unwrap().to_string(), kept(db, t, &x.grants[0].2))
        };
        let all = "GRANT ALL PRIVILEGES".to_string();
        let every = format!("{},CREATE USER", ALL);
        for (db, t, p) in [("app", "*", ALL), ("*", "*", &every), ("app", "t", ALL.strip_suffix(",CREATE TEMPORARY TABLES").unwrap())] {
            // (Those of procedures came after it: they go the same way, but not to a table.)
            let routine = match (db, t) { ("*", _) => ",EXECUTE,CREATE ROUTINE,ALTER ROUTINE,FILE", (_, "*") => ",EXECUTE,CREATE ROUTINE,ALTER ROUTINE", _ => "" };
            assert_eq!(of(db, t, p), (true, all.clone(), format!("{},TRIGGER{}", p, routine)));
            if t == "*" {
                let row = format!("{},TRIGGER,CREATE ROUTINE,NO EXECUTE,NO ALTER ROUTINE{}", p, if db == "*" { ",NO FILE" } else { "" });
                let some = of(db, t, &row);
                assert!(some.1.ends_with("TRIGGER, CREATE ROUTINE") && some.2 == row, "{:?}", some);
            }
            // Taken away, it stays away: also when that row is read again.
            let less = of(db, t, &format!("{},NO TRIGGER", p));
            assert!(!less.0 && less.1 != all && !less.1.contains("TRIGGER") && less.2 == format!("{}{},NO TRIGGER", p, routine), "{:?}", less);
        }
        // Not all of its level.
        assert_eq!(of("*", "*", ALL), (false, format!("GRANT {}", ALL.replace(',', ", ")), ALL.into()));
        assert_eq!(of("app", "*", "SELECT,CREATE"), (false, "GRANT SELECT, CREATE".into(), "SELECT,CREATE".into()));
        assert_eq!(of("app", "*", "SELECT,TRIGGER"), (true, "GRANT SELECT, TRIGGER".into(), "SELECT,TRIGGER".into()));
    }

    /// FILE is of all or of nobody, and says nothing about a table.
    #[test]
    fn file_is_a_right_by_itself() {
        let a = acl(&[(USERS, &[&["a", "%"], &["b", "%"]]), (GRANTS, &[&["a", "%", "*", "*", "FILE"], &["b", "%", "app", "*", "SELECT,INSERT"]]), (COLUMN_GRANTS, &[])]);
        let (x, y) = (a.access(&w("a"), None), a.access(&w("b"), None));
        assert!(x.allows(FILE, "*", None) && !x.sees("app", "t") && !x.sees_db("app") && !x.on_table("app", "t"));
        assert_eq!(x.show(), ["GRANT FILE ON *.* TO `a`@`%`"]);
        assert!(!y.allows(FILE, "*", None));
        let gives = |sql: &str| gives_file(&crate::parse_in(sql, SYSTEM_DB).unwrap().remove(0).stmt);
        let every = PRIVS.join(",");
        for (privs, want) in [("FILE", true), ("SELECT,FILE", true), (every.as_str(), false), ("SELECT", false)] {
            assert_eq!(gives(&format!("INSERT INTO grants (user, host, db, tbl, privs) VALUES ('x', '%', '*', '*', '{}') ON DUPLICATE KEY UPDATE privs = VALUES(privs)", privs)), want, "{}", privs);
        }
        assert!(!gives("INSERT INTO t VALUES ('FILE')"));
    }

    #[test]
    fn rows_of_an_earlier_version() {
        let old: &[&[&str]] = &[&["a", "%", "*", "*", "SELECT,CREATE"], &["b", "%", "app", "t", "CREATE"]];
        let a = acl(&[(USERS, &[&["a", "%"], &["b", "%"]]), (GRANTS, old)]);
        assert!(a.earlier && a.access(&w("a"), None).allows(CREATE_TEMPORARY, "app", None) && !a.access(&w("b"), None).allows(CREATE_TEMPORARY, "app", None));
        let a = acl(&[(USERS, &[&["a", "%"]]), (GRANTS, old), (COLUMN_GRANTS, &[])]);
        assert!(!a.earlier && !a.access(&w("a"), None).allows(CREATE_TEMPORARY, "app", None));
    }

    #[test]
    fn lists_of_roles() {
        assert_eq!(read_list("`a``b`@`%`,'c'@'h', d ").unwrap(), [("a`b".to_string(), "%".to_string()), ("c".into(), "h".into()), w("d")]);
        assert_eq!(read_list("").unwrap(), []);
        for t in ["a,", "a b", "`a", "a@"] {
            assert_eq!(read_list(t), None, "{}", t);
        }
        let l = [("x`,`y".to_string(), "%".to_string()), w("z")];
        assert_eq!(read_list(&role_list(&l)).unwrap(), l);
    }

    #[test]
    fn show_grants_lines() {
        let a = acl(&[
            (USERS, &[&["a", "%"]]),
            (GRANTS, &[&["a", "%", "app", "t", "INSERT,GRANT OPTION"], &["a", "%", "app", "*", "SELECT,INSERT,UPDATE,DELETE,CREATE,DROP,ALTER,INDEX,REFERENCES,CREATE TEMPORARY TABLES"]]),
            (COLUMN_GRANTS, &[&["a", "%", "app", "t", "x", "SELECT"], &["a", "%", "app", "t", "id", "UPDATE,SELECT"], &["a", "%", "app", "u", "id", "UPDATE"]]),
        ]);
        assert_eq!(a.access(&w("a"), None).show(), [
            "GRANT USAGE ON *.* TO `a`@`%`",
            "GRANT ALL PRIVILEGES ON `app`.* TO `a`@`%`",
            "GRANT SELECT (`id`, `x`), INSERT, UPDATE (`id`) ON `app`.`t` TO `a`@`%` WITH GRANT OPTION",
            "GRANT UPDATE (`id`) ON `app`.`u` TO `a`@`%`",
        ]);
    }
}
