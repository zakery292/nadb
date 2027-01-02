//! What an account statement does: from the accounts as they are, the writes
//! to the tables of `nadb_system` that carry it out, or MySQL's error. The
//! MySQL port runs those in one transaction with the reads they rest on, so
//! a statement counts whole or not at all, and never on rights that were
//! just taken away.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use nadb_sql::access::{global, Denied};
use nadb_sql::acl::{self, quoted, role_list, Access, Acl, ColumnGrant, Who, PRIVS, SYSTEM_DB};

use crate::auth::{lit, native_hash, Roles, UserStmt, LOCKED};
use crate::mysql::{parse_json, J};

type R<T> = Result<T, Denied>;

/// Raised whenever accounts, roles, grants, policies or token mappings may
/// have changed, as far as this node knows: what was read of them is good
/// while this is what it was when the reading began.
static CHANGES: AtomicU64 = AtomicU64::new(1);
/// Does this node learn of changes as they come: it leads, or takes the
/// entries of one that does?
static IN_STEP: AtomicBool = AtomicBool::new(false);

pub fn changes() -> u64 {
    CHANGES.load(Ordering::SeqCst)
}

/// They changed. Said before the change is answered, so that nobody who has
/// the answer meets what was read before it; and when it is applied.
pub fn changed() {
    CHANGES.fetch_add(1, Ordering::SeqCst);
}

pub fn in_step() -> bool {
    IN_STEP.load(Ordering::SeqCst)
}

pub fn set_in_step(on: bool) {
    IN_STEP.store(on, Ordering::SeqCst);
}

fn no<T>(code: u16, text: impl Into<String>) -> R<T> {
    Err(Denied { code, text: text.into() })
}

fn at(w: &Who) -> String {
    format!("'{}'@'{}'", w.0, w.1)
}

fn failed(what: &str, of: &[&Who]) -> Denied {
    Denied { code: 1396, text: format!("Operation {} failed for {}", what, of.iter().map(|w| at(w)).collect::<Vec<_>>().join(",")) }
}

/// Every table accounts are kept in, with its CREATE TABLE.
pub const TABLES: [(&str, &str); 6] = [
    (acl::USERS, crate::auth::CREATE_USERS),
    (acl::COLUMN_GRANTS, crate::auth::CREATE_COLUMN_GRANTS),
    (acl::ROLE_GRANTS, crate::auth::CREATE_ROLE_GRANTS),
    (acl::DEFAULT_ROLES, crate::auth::CREATE_DEFAULT_ROLES),
    (acl::OPTIONS, crate::auth::CREATE_OPTIONS),
    // (Last: from here on an account without grants may do nothing.)
    (acl::GRANTS, crate::auth::CREATE_GRANTS),
];

/// Accounts, roles and grants as they are, read over `conn` (in its
/// transaction, if it has one). `missing`: the tables that are not there yet.
pub fn read(conn: &mut crate::SqlConn, missing: &mut Vec<&'static str>) -> Result<Acl, String> {
    Acl::build(&mut |table, cols| {
        let mut ans = conn.run(SYSTEM_DB, &format!("SELECT {} FROM {}", cols.join(", "), table));
        if table == acl::USERS && parse_json(&ans).and_then(|j| j.get("detail").and_then(|d| d.str()).map(crate::auth::no_id)) == Some(true) {
            ans = conn.run(SYSTEM_DB, &format!("SELECT {}, '' FROM {}", cols[..cols.len() - 1].join(", "), table));
        }
        let j = parse_json(&ans).ok_or("unreadable answer")?;
        if j.get("ok") != Some(&J::Bool(true)) {
            let detail = j.get("detail").and_then(|d| d.str()).or_else(|| j.get("error").and_then(|d| d.str())).unwrap_or("failed");
            if detail.contains("does not exist") {
                missing.extend(TABLES.iter().chain(&crate::rowsec::TABLES).map(|t| t.0).filter(|t| *t == table));
                return Ok(None);
            }
            return Err(detail.to_string());
        }
        let text = |v: &J| match v {
            J::Num(n) => n.to_string(),
            J::Bool(b) => u8::from(*b).to_string(),
            v => v.str().unwrap_or("").to_string(),
        };
        let Some(J::Arr(rows)) = j.get("rows") else { return Ok(Some(Vec::new())) };
        Ok(Some(rows.iter().filter_map(|r| if let J::Arr(c) = r { Some(c.iter().map(text).collect()) } else { None }).collect()))
    })
}

pub struct Plan<'a> {
    pub acl: &'a Acl,
    /// Who asks, and what they may do.
    pub me: &'a Access,
    /// The session's database.
    pub db: &'a str,
    /// There were no grants until now: accounts made before could do
    /// everything, and keep that, written out.
    pub before_grants: bool,
    /// The columns of the table a GRANT names; None: there is no such table.
    pub columns: Option<Vec<String>>,
    /// The table a statement about row security names, as it is.
    pub table: Option<Arc<nadb_sql::catalog::TableDef>>,
}

impl Plan<'_> {
    fn exists(&self, w: &Who) -> bool {
        self.acl.account(w).is_some()
    }

    pub fn admin(&self, says: &str) -> R<()> {
        if self.me.allows("CREATE USER", "*", None) { Ok(()) } else { Err(global(says)) }
    }

    /// The rights to give (or take) these.
    fn may_give(&self, privs: &[String], cols: &[(String, Vec<String>)], db: &str, tbl: Option<&str>) -> R<()> {
        let me = self.me;
        let denied = |what: &str| match tbl {
            Some(t) => Denied { code: 1142, text: format!("{} command denied to user {} for table '{}'", what, at(&me.who), t) },
            None if db != "*" => Denied { code: 1044, text: format!("Access denied for user {} to database '{}'", at(&me.who), db) },
            // (As MySQL, which says it of a login.)
            None => Denied { code: 1045, text: format!("Access denied for user {} (using password: YES)", at(&me.who)) },
        };
        if !me.allows("GRANT OPTION", db, tbl) {
            return Err(denied(if tbl.is_some() { "GRANT" } else { "GRANT OPTION" }));
        }
        if let Some(p) = privs.iter().find(|p| !me.allows(p, db, tbl)) {
            return Err(denied(p));
        }
        for (p, c) in cols {
            if c.iter().any(|c| !me.column(p, db, tbl.unwrap_or(""), c)) {
                return Err(denied(p));
            }
        }
        Ok(())
    }

    /// Those of `privs` to answer for. Who could give ALL before there was
    /// TRIGGER, and EXECUTE and the like, still can: without what of them
    /// they do not have.
    fn own(&self, all: bool, privs: &[String], db: &str, tbl: Option<&str>) -> Vec<String> {
        let later = |p: &str| p == acl::TRIGGER || p == acl::FILE || acl::ROUTINE.contains(&p);
        privs.iter().filter(|p| !(all && later(p) && !self.me.allows(p, db, tbl))).cloned().collect()
    }

    fn put_grant(w: &Who, db: &str, tbl: &str, privs: &[String]) -> String {
        if privs.is_empty() {
            return format!("DELETE FROM grants WHERE {} AND db = {} AND tbl = {}", of(w), lit(db), lit(tbl));
        }
        format!("INSERT INTO grants (user, host, db, tbl, privs) VALUES ({}, {}, {}, {}, {}) ON DUPLICATE KEY UPDATE privs = VALUES(privs)", lit(&w.0), lit(&w.1), lit(db), lit(tbl), lit(&acl::kept(db, tbl, privs)))
    }

    fn put_column(w: &Who, c: &ColumnGrant) -> String {
        if c.privs.is_empty() {
            return format!("DELETE FROM column_grants WHERE {} AND db = {} AND tbl = {} AND col = {}", of(w), lit(&c.db), lit(&c.tbl), lit(&c.col));
        }
        format!("INSERT INTO column_grants (user, host, db, tbl, col, privs) VALUES ({}, {}, {}, {}, {}, {}) ON DUPLICATE KEY UPDATE privs = VALUES(privs)", lit(&w.0), lit(&w.1), lit(&c.db), lit(&c.tbl), lit(&c.col), lit(&in_order(&c.privs).join(",")))
    }

    /// The writes of `st`, in order.
    pub fn writes(&self, st: &UserStmt) -> R<Vec<String>> {
        let mut out = Vec::new();
        if self.before_grants {
            let all: Vec<String> = PRIVS.iter().map(|p| p.to_string()).collect();
            out.extend(self.acl.accounts.iter().filter(|(_, a)| a.exists).map(|(w, _)| Plan::put_grant(w, "*", "*", &all)));
        }
        match st {
            UserStmt::Create { user, host, password, lock, if_not_exists } => {
                self.admin("CREATE USER")?;
                let w = (user.clone(), host.clone());
                if self.exists(&w) {
                    return if *if_not_exists { Ok(out) } else { Err(failed("CREATE USER", &[&w])) };
                }
                named(&w)?;
                self.out_of_policies(std::slice::from_ref(&w), &mut out);
                // The first account administers the rest: everything, with
                // the right to grant it.
                let first = !self.acl.accounts.iter().any(|(w, a)| a.exists && !self.acl.is_role(w));
                out.push(new_user(&w, &native_hash(password))?);
                if *lock {
                    out.push(option(&w, acl::LOCK, "1"));
                }
                if first {
                    out.push(Plan::put_grant(&w, "*", "*", &PRIVS.iter().map(|p| p.to_string()).collect::<Vec<_>>()));
                }
            }
            UserStmt::Alter { user, host, password, lock, if_exists } => {
                let w = (user.clone(), host.clone());
                if w != self.me.who || lock.is_some() {
                    self.admin("CREATE USER")?;
                }
                if !self.exists(&w) {
                    return if *if_exists { Ok(out) } else { Err(failed("ALTER USER", &[&w])) };
                }
                if let Some(password) = password {
                    out.push(self.set_password(&w, password)?);
                }
                match lock {
                    Some(_) if self.acl.is_role(&w) => return no(1235, format!("nadb does not lock or unlock {} yet: it is a role, which cannot log in", at(&w))),
                    Some(true) => out.push(option(&w, acl::LOCK, "1")),
                    Some(false) => out.push(format!("DELETE FROM {} WHERE {} AND name = {}", acl::OPTIONS, of(&w), lit(acl::LOCK))),
                    None => {}
                }
            }
            UserStmt::SetPassword { user, password } => {
                let w = user.clone().unwrap_or_else(|| self.me.who.clone());
                if w != self.me.who {
                    self.admin("CREATE USER")?;
                }
                if !self.exists(&w) {
                    return no(1133, "Can't find any matching row in the user table");
                }
                out.push(self.set_password(&w, password)?);
            }
            UserStmt::CreateRole { roles, if_not_exists } => {
                self.admin("CREATE USER, CREATE ROLE")?;
                let there: Vec<&Who> = roles.iter().filter(|r| self.exists(r)).collect();
                if !there.is_empty() && !if_not_exists {
                    return Err(failed("CREATE ROLE", &there));
                }
                roles.iter().try_for_each(named)?;
                self.out_of_policies(&roles.iter().filter(|r| !self.exists(r)).cloned().collect::<Vec<_>>(), &mut out);
                for r in roles.iter().filter(|r| !self.exists(r)) {
                    out.push(new_user(r, LOCKED)?);
                    out.push(option(r, acl::IS_ROLE, "1"));
                }
            }
            UserStmt::Drop { users, if_exists } => {
                self.admin("CREATE USER")?;
                self.drop_all("DROP USER", users, *if_exists, &mut out)?;
            }
            UserStmt::DropRole { roles, if_exists } => {
                self.admin("CREATE USER, DROP ROLE")?;
                self.drop_all("DROP ROLE", roles, *if_exists, &mut out)?;
            }
            UserStmt::Grant { all, privs, cols, db, tbl, users } => {
                let db = self.level(db)?;
                let t = (tbl != "*").then_some(tbl.as_str());
                let privs = &self.own(*all, privs, &db, t);
                self.may_give(privs, cols, &db, t)?;
                if users.iter().any(|w| !self.exists(w)) {
                    return no(1410, "You are not allowed to create a user with GRANT");
                }
                if let Some(t) = t {
                    match &self.columns {
                        // (With CREATE a table may be granted before it is there.)
                        None if !cols.is_empty() || !privs.iter().any(|p| p == "CREATE") => return no(1146, format!("Table '{}.{}' doesn't exist", db, t)),
                        Some(have) => {
                            if let Some(c) = cols.iter().flat_map(|c| &c.1).find(|c| !have.iter().any(|h| h.eq_ignore_ascii_case(c))) {
                                return no(1054, format!("Unknown column '{}' in '{}'", c, t));
                            }
                        }
                        None => {}
                    }
                }
                for w in users {
                    if !privs.is_empty() {
                        let mut have = self.has_at(w, &db, tbl).unwrap_or_default();
                        privs.iter().for_each(|p| if !have.contains(p) { have.push(p.clone()) });
                        out.push(Plan::put_grant(w, &db, tbl, &have));
                    }
                    for c in self.column_rows(w, &db, tbl, cols) {
                        out.push(Plan::put_column(w, &c));
                    }
                }
            }
            UserStmt::Revoke { all, privs, cols, db, tbl, users } => {
                if db.as_deref() == Some("\u{0}all") {
                    self.admin("CREATE USER")?;
                    if users.iter().any(|w| !self.exists(w)) {
                        return no(1269, "Can't revoke all privileges for one or more of the requested users");
                    }
                    for w in users {
                        out.push(format!("DELETE FROM grants WHERE {}", of(w)));
                        out.push(format!("DELETE FROM column_grants WHERE {}", of(w)));
                    }
                    return Ok(out);
                }
                let db = self.level(db)?;
                let t = (tbl != "*").then_some(tbl.as_str());
                // (What is taken is all of it: nobody gets anything by that.)
                self.may_give(&self.own(*all, privs, &db, t), cols, &db, t)?;
                for w in users {
                    self.revoke(w, privs, cols, &db, tbl, &mut out)?;
                }
            }
            UserStmt::GrantRoles { roles, users, admin } => {
                self.may_give_roles(roles)?;
                if let Some(w) = roles.iter().chain(users).find(|w| !self.exists(w)) {
                    return no(3523, format!("Unknown authorization ID {}", quoted(w)));
                }
                for u in users {
                    for r in roles {
                        if self.acl.reaches(r, u) {
                            return no(4027, format!("User account {} is directly or indirectly granted to the role {}. The GRANT would create a loop", quoted(u), quoted(r)));
                        }
                        let keep = if *admin { "1" } else { "admin" };
                        out.push(format!("INSERT INTO role_grants (user, host, role_user, role_host, admin) VALUES ({}, {}, {}, {}, {}) ON DUPLICATE KEY UPDATE admin = {}", lit(&u.0), lit(&u.1), lit(&r.0), lit(&r.1), u8::from(*admin), keep));
                    }
                }
            }
            UserStmt::RevokeRoles { roles, users } => {
                self.may_give_roles(roles)?;
                if let Some(w) = roles.iter().chain(users).find(|w| !self.exists(w)) {
                    return no(3523, format!("Unknown authorization ID {}", quoted(w)));
                }
                self.not_mandatory(roles)?;
                for (u, r) in users.iter().flat_map(|u| roles.iter().map(move |r| (u, r))) {
                    for t in [acl::ROLE_GRANTS, acl::DEFAULT_ROLES] {
                        out.push(format!("DELETE FROM {} WHERE {} AND role_user = {} AND role_host = {}", t, of(u), lit(&r.0), lit(&r.1)));
                    }
                }
            }
            UserStmt::SetDefaultRole { roles, users } => {
                if users.iter().any(|u| *u != self.me.who) {
                    self.admin("CREATE USER")?;
                }
                for u in users {
                    let set = self.pick(u, roles)?;
                    if !self.exists(u) {
                        return no(3523, format!("Unknown authorization ID {}", quoted(u)));
                    }
                    out.push(format!("DELETE FROM default_roles WHERE {}", of(u)));
                    out.extend(set.iter().map(|r| format!("INSERT INTO default_roles (user, host, role_user, role_host) VALUES ({}, {}, {}, {})", lit(&u.0), lit(&u.1), lit(&r.0), lit(&r.1))));
                }
            }
            UserStmt::SetGlobal { name, value } => {
                self.admin("SUPER or SYSTEM_VARIABLES_ADMIN")?;
                out.push(option(&Who::default(), name, value));
            }
            UserStmt::Row(st) => {
                self.admin("CREATE USER")?;
                out.extend(crate::rowsec::writes(st, self.acl, self.db, self.table.as_ref())?);
            }
            UserStmt::SetRole(_) | UserStmt::ShowGrants(..) | UserStmt::ShowCreateUser(_) => {}
        }
        Ok(out)
    }

    /// When the accounts `st` changes were changed last: now.
    fn marks(&self, st: &UserStmt) -> Vec<String> {
        let me = &self.me.who;
        let one = |u: &str, h: &str| vec![(u.to_string(), h.to_string())];
        let of: Vec<Who> = match st {
            UserStmt::Create { user, host, .. } | UserStmt::Alter { user, host, .. } => one(user, host),
            UserStmt::SetPassword { user, .. } => vec![user.clone().unwrap_or_else(|| me.clone())],
            UserStmt::CreateRole { roles, .. } => roles.clone(),
            UserStmt::Grant { users, .. } | UserStmt::Revoke { users, .. } | UserStmt::GrantRoles { users, .. } | UserStmt::RevokeRoles { users, .. } | UserStmt::SetDefaultRole { users, .. } => users.clone(),
            UserStmt::Row(r) => match &**r {
                crate::rowsec::RowStmt::Option { who, .. } => vec![who.clone()],
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        of.iter().map(|w| format!("INSERT INTO account_options (user, host, name, value) VALUES ({}, {}, {}, CURRENT_TIMESTAMP) ON DUPLICATE KEY UPDATE value = VALUES(value)", lit(&w.0), lit(&w.1), lit(acl::CHANGED))).collect()
    }

    fn level(&self, db: &Option<String>) -> R<String> {
        match db {
            Some(d) => Ok(d.clone()),
            None if self.db.is_empty() => no(1046, "No database selected"),
            // (`ON *` is the session's database.)
            None => Ok(self.db.to_string()),
        }
    }

    fn set_password(&self, w: &Who, password: &str) -> R<String> {
        if self.acl.is_role(w) {
            return no(1235, format!("nadb does not run a password for {} yet: it is a role, which cannot log in", at(w)));
        }
        // (It stays the same account: acl::born.)
        let id = format!("CONCAT(IF(LENGTH(id) = 32, LEFT(id, 16), ''), {})", lit(&new_id()?[..16]));
        // The web policy belongs to the account across password changes.
        let hash = lit(&native_hash(password));
        Ok(format!("UPDATE users SET auth_string = IF(plugin = 'nadb_web', CONCAT(LEFT(auth_string, 23), {hash}), {hash}), id = {id} WHERE {}", of(w)))
    }

    /// All or nothing, as MySQL. What they were given goes with them, and
    /// they are taken from those they were given to.
    fn drop_all(&self, what: &str, users: &[Who], if_exists: bool, out: &mut Vec<String>) -> R<()> {
        let missing: Vec<&Who> = users.iter().filter(|w| !self.exists(w)).collect();
        if !missing.is_empty() && !if_exists {
            return Err(failed(what, &missing));
        }
        self.not_mandatory(users)?;
        // (Tokens would go on giving the role, to a new one of its name too.)
        for m in &self.acl.mappings {
            let gives = m.role.as_deref().and_then(acl::read_list).unwrap_or_default();
            if let Some(w) = users.iter().find(|w| gives.contains(w)) {
                return no(3628, format!("{} is the role of token mapping '{}': drop the mapping first", quoted(w), m.name));
            }
        }
        self.out_of_policies(users, out);
        for w in users.iter().filter(|w| self.exists(w)) {
            for (t, _) in TABLES {
                out.push(format!("DELETE FROM {} WHERE {}", t, of(w)));
            }
            for t in [acl::ROLE_GRANTS, acl::DEFAULT_ROLES] {
                out.push(format!("DELETE FROM {} WHERE role_user = {} AND role_host = {}", t, lit(&w.0), lit(&w.1)));
            }
        }
        Ok(())
    }

    /// The policies made for these accounts forget them, before one is
    /// dropped or made: a new account does not take over what an old one of
    /// its name was allowed. A policy that is then for nobody goes: left
    /// without names it would be for everybody.
    fn out_of_policies(&self, gone: &[Who], out: &mut Vec<String>) {
        for (full, s) in self.acl.security.iter() {
            let (d, t) = full.split_once('.').map(|(d, t)| (lit(d), lit(t))).unwrap_or_default();
            for p in s.policies.iter().filter(|p| p.to.iter().any(|w| gone.contains(w))) {
                let at = format!("WHERE db = {} AND tbl = {} AND name = {}", d, t, lit(&p.name));
                let left: Vec<Who> = p.to.iter().filter(|w| !gone.contains(w)).cloned().collect();
                out.push(if left.is_empty() { format!("DELETE FROM {} {}", acl::ROW_POLICIES, at) } else { format!("UPDATE {} SET roles = {} {}", acl::ROW_POLICIES, lit(&role_list(&left)), at) });
            }
        }
    }

    fn not_mandatory(&self, roles: &[Who]) -> R<()> {
        let all = self.acl.mandatory();
        match roles.iter().find(|r| all.contains(r)) {
            Some(r) => no(3628, format!("The role {} is a mandatory role and can't be revoked or dropped. The restriction can be lifted by excluding the role identifier from the global variable mandatory_roles.", quoted(r))),
            None => Ok(()),
        }
    }

    /// WITH ADMIN OPTION on each, its own or an active role's.
    fn may_give_roles(&self, roles: &[Who]) -> R<()> {
        let admin = |r: &Who| std::iter::once(&self.me.who).chain(&self.me.active).any(|w| self.acl.accounts.get(w).is_some_and(|a| a.roles.iter().any(|(x, admin)| x == r && *admin)));
        if self.me.allows("CREATE USER", "*", None) || roles.iter().all(admin) { Ok(()) } else { Err(global("WITH ADMIN, ROLE_ADMIN, SUPER")) }
    }

    fn has_at(&self, w: &Who, db: &str, tbl: &str) -> Option<Vec<String>> {
        // (The first GRANT there is: what was written out above counts.)
        if self.before_grants && db == "*" && self.exists(w) {
            return Some(PRIVS.iter().map(|p| p.to_string()).collect());
        }
        self.acl.accounts.get(w)?.grants.iter().find(|g| g.0 == db && g.1 == tbl).map(|g| g.2.clone())
    }

    /// The rows of `w` for these columns, with these privileges added.
    fn column_rows(&self, w: &Who, db: &str, tbl: &str, cols: &[(String, Vec<String>)]) -> Vec<ColumnGrant> {
        let real = |c: &String| self.columns.iter().flatten().find(|h| h.eq_ignore_ascii_case(c)).unwrap_or(c).clone();
        let mut out: Vec<ColumnGrant> = Vec::new();
        for (p, names) in cols {
            for c in names.iter().map(real) {
                let i = out.iter().position(|x| x.col == c).unwrap_or_else(|| {
                    let old = self.acl.accounts.get(w).and_then(|a| a.columns.iter().find(|x| x.db == db && x.tbl == tbl && x.col.eq_ignore_ascii_case(&c)));
                    out.push(ColumnGrant { db: db.into(), tbl: tbl.into(), col: c.clone(), privs: old.map(|o| o.privs.clone()).unwrap_or_default() });
                    out.len() - 1
                });
                if !out[i].privs.contains(p) {
                    out[i].privs.push(p.clone());
                }
            }
        }
        out
    }

    fn revoke(&self, w: &Who, privs: &[String], cols: &[(String, Vec<String>)], db: &str, tbl: &str, out: &mut Vec<String>) -> R<()> {
        let none = || {
            let on = if tbl == "*" { String::new() } else { format!(" on table '{}'", tbl) };
            no(if tbl == "*" { 1141 } else { 1147 }, format!("There is no such grant defined for user '{}' on host '{}'{}", w.0, w.1, on))
        };
        let mut had: Vec<ColumnGrant> = self.acl.accounts.get(w).map(|a| a.columns.iter().filter(|c| c.db == db && c.tbl == tbl).cloned().collect()).unwrap_or_default();
        let have = self.has_at(w, db, tbl);
        if have.is_none() && had.is_empty() {
            // (USAGE, which is no right, can be taken where there is none. Not of a table: as MySQL.)
            if privs.is_empty() && cols.is_empty() && tbl == "*" && self.exists(w) {
                return Ok(());
            }
            return none();
        }
        let was = had.clone();
        // Taken from the table is taken from its columns too.
        had.iter_mut().for_each(|c| c.privs.retain(|p| !privs.contains(p)));
        for (p, names) in cols {
            for n in names {
                let Some(c) = had.iter_mut().find(|c| c.col.eq_ignore_ascii_case(n)) else { return none() };
                c.privs.retain(|x| x != p);
            }
        }
        out.extend(had.iter().zip(&was).filter(|(a, b)| a != b).map(|(c, _)| Plan::put_column(w, c)));
        if let Some(mut have) = have {
            have.retain(|p| !privs.contains(p));
            out.push(Plan::put_grant(w, db, tbl, &have));
        }
        Ok(())
    }

    /// The roles `which` stands for, of those `w` was given.
    fn pick(&self, w: &Who, which: &Roles) -> R<Vec<Who>> {
        let granted = self.acl.granted(w);
        let these = |l: &[Who]| -> R<Vec<Who>> {
            match l.iter().find(|r| !granted.contains(r)) {
                Some(r) => no(3530, format!("{} is not granted to {}", quoted(r), quoted(w))),
                None => {
                    let mut l = l.to_vec();
                    l.sort();
                    l.dedup();
                    Ok(l)
                }
            }
        };
        match which {
            Roles::Default => Ok(self.acl.at_login(w)),
            Roles::None => Ok(Vec::new()),
            Roles::All => Ok(granted.clone()),
            Roles::AllBut(not) => Ok(granted.iter().filter(|r| !not.contains(r)).cloned().collect()),
            Roles::These(l) => these(l),
        }
    }

    /// SET ROLE: what CURRENT_ROLE() is from now on.
    pub fn set_role(&self, which: &Roles) -> R<String> {
        self.pick(&self.me.who, which).map(|r| role_list(&r))
    }

    /// Check permission before existence. The ACL holds no password material.
    pub fn show_create_user(&self, w: &Who) -> R<String> {
        if w != &self.me.who && !self.me.allows("SELECT", SYSTEM_DB, None) {
            return no(1142, format!("SELECT command denied to user {} for table 'user'", at(&self.me.who)));
        }
        let Some(account) = self.acl.account(w) else { return Err(failed("SHOW CREATE USER", &[w])) };
        let lock = if account.locked() || self.acl.is_role(w) { "LOCK" } else { "UNLOCK" };
        Ok(format!("CREATE USER {} IDENTIFIED WITH 'mysql_native_password' AS '<secret>' ACCOUNT {}", quoted(w), lock))
    }

    /// SHOW GRANTS: whose, and the lines.
    pub fn show_grants(&self, who: &Option<Who>, using: &[Who]) -> R<(Who, Vec<String>)> {
        let w = who.clone().unwrap_or_else(|| self.me.who.clone());
        if w != self.me.who && !self.me.allows("SELECT", SYSTEM_DB, None) {
            return no(1142, format!("SELECT command denied to user {} for table 'user'", at(&self.me.who)));
        }
        if who.is_some() && !self.exists(&w) {
            return no(1141, format!("There is no such grant defined for user '{}' on host '{}'", w.0, w.1));
        }
        let active = match (who, using) {
            (None, []) => self.me.active.clone(),
            _ => self.pick(&w, &Roles::These(using.to_vec()))?,
        };
        let mut a = self.acl.with(&w, active);
        if a.all || self.me.all && w == self.me.who {
            a.grants = vec![("*".into(), "*".into(), PRIVS.iter().map(|p| p.to_string()).collect())];
        }
        let mut lines = a.show();
        let own = self.acl.accounts.get(&w).map(|a| a.roles.clone()).unwrap_or_default();
        for admin in [false, true] {
            let roles: Vec<Who> = self.acl.granted(&w).into_iter().filter(|r| own.iter().any(|(x, a)| x == r && *a) == admin).collect();
            if !roles.is_empty() {
                lines.push(format!("GRANT {} TO {}{}", role_list(&roles), quoted(&w), if admin { " WITH ADMIN OPTION" } else { "" }));
            }
        }
        Ok((w, lines))
    }
}

/// The statements that change accounts: the reads they rest on and
/// their writes are one transaction, made again if another change came
/// between them. `who`: what the one who asks may do by these accounts, or
/// that he is none of them any more. `db`: his database. `careful`: not if
/// nobody could then administer as much as somebody can now.
pub fn change(sql: &mut crate::SqlConn, conn: u32, db: &str, st: &UserStmt, who: &dyn Fn(&Acl) -> Result<Arc<Access>, (u16, String)>, careful: bool) -> Result<(), (u16, String)> {
    let run = |c: &mut crate::SqlConn, sql: &str| -> Result<J, (String, String)> {
        let ans = c.run(SYSTEM_DB, sql);
        let j = parse_json(&ans).ok_or_else(|| ("unreadable".to_string(), "unreadable answer".to_string()))?;
        if j.get("ok") == Some(&J::Bool(true)) {
            return Ok(j);
        }
        let t = |k: &str| j.get(k).and_then(|d| d.str()).unwrap_or("").to_string();
        Err((t("error"), if t("detail").is_empty() { t("error") } else { t("detail") }))
    };
    // The tables first. (Until there is one for grants, every account
    // may do everything; that is written out below.)
    let mut missing = Vec::new();
    let before = read(sql, &mut missing).map_err(|e| (1105, e))?;
    let was = who(&before)?;
    let row = if let UserStmt::Row(r) = st { Some(&**r) } else { None };
    // (Making accounts and changing row security are apart: neither
    // makes the tables of the other.)
    missing.retain(|t| crate::rowsec::TABLES.iter().any(|x| x.0 == *t) == row.is_some());
    let before_grants = !before.limited && row.is_none();
    let new = matches!(st, UserStmt::Create { .. } | UserStmt::Alter { lock: Some(_), .. } | UserStmt::CreateRole { .. } | UserStmt::Grant { .. } | UserStmt::Revoke { .. } | UserStmt::GrantRoles { .. } | UserStmt::SetDefaultRole { .. } | UserStmt::SetGlobal { .. } | UserStmt::Row(_));
    let marks = !missing.contains(&acl::OPTIONS) || new;
    if new && !missing.is_empty() {
        if row.is_some() {
            if !was.allows("CREATE USER", "*", None) {
                return Err((1227, nadb_sql::access::global("CREATE USER").text));
            }
            if !before.limited {
                return crate::rowsec::writes(row.unwrap(), &before, db, None).map(drop).map_err(|d| (d.code, d.text));
            }
        } else if !before_grants && !was.allows("CREATE USER", "*", None) && !was.allows("GRANT OPTION", "*", None) {
            // (Refused below as far as it is: nothing is made for it.)
            let plan = Plan { acl: &before, me: &was, db: db, before_grants, columns: None, table: None };
            plan.writes(st).map_err(|d| (d.code, d.text))?;
        }
        // (Before there is a table that says those rows are of now.)
        if missing.contains(&acl::COLUMN_GRANTS) {
            for stmt in brought_up(&before) {
                run(sql, &stmt).map_err(|e| (1105, e.1))?;
            }
        }
        for (_, create) in TABLES.iter().chain(&crate::rowsec::TABLES).filter(|t| missing.contains(&t.0)) {
            run(sql, create).map_err(|e| (1105, e.1))?;
        }
    }
    let session_db = db;
    let columns = match st {
        UserStmt::Grant { db, tbl, .. } if tbl != "*" => {
            let q = |s: &str| format!("`{}`", s.replace('`', "``"));
            let db = db.clone().unwrap_or_else(|| session_db.to_string());
            match run(sql, &format!("SHOW COLUMNS FROM {}.{}", q(&db), q(tbl))) {
                Ok(j) => match j.get("rows") {
                    Some(J::Arr(rows)) => Some(rows.iter().filter_map(|r| if let J::Arr(c) = r { c.first()?.str().map(String::from) } else { None }).collect()),
                    _ => Some(Vec::new()),
                },
                Err((_, d)) if not_there(&d) => None,
                Err((_, d)) => return Err((1105, d)),
            }
        }
        _ => None,
    };
    let table = match row.and_then(|r| r.table()) {
        Some((d, t)) if d.is_some() || !db.is_empty() => table_def(sql, d.as_deref().unwrap_or(db), t)?,
        _ => None,
    };
    let mut last = String::new();
    // SERIALIZABLE: whether this may be done depends on rows that another change
    // may be writing (two administrators that lock each other would leave none).
    // One at a time on this node, so that only the other node's are in the way.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    for i in 0..20 {
        (sql.tx, sql.begin, sql.begun) = (Some(crate::mysql::new_tx_id(conn)), Some(nadb_sql::session::Isolation::Serializable.name()), false);
        let res = (|| {
            let acl = read(sql, &mut Vec::new()).map_err(|e| ("retry".to_string(), e))?;
            let me = match who(&acl) {
                Err(no) => return Ok(Err(no)),
                Ok(_) if before_grants => was.clone(),
                Ok(a) => a,
            };
            let plan = Plan { acl: &acl, me: &me, db: db, before_grants, columns: columns.clone(), table: table.clone() };
            let mut writes = match plan.writes(st) {
                Ok(w) => w,
                Err(d) => return Ok(Err((d.code, d.text))),
            };
            if marks && !writes.is_empty() {
                writes.extend(plan.marks(st));
            }
            for w in &writes {
                match run(sql, w) {
                    // (DROP USER clears all, there or not.)
                    Err((_, d)) if d.contains("does not exist") && w.starts_with("DELETE") => {}
                    r => drop(r?),
                }
            }
            if careful {
                let then = read(sql, &mut Vec::new()).map_err(|e| ("retry".to_string(), e))?;
                if administered(&then) < administered(&acl) {
                    return Ok(Err((LAST, "nobody could administer the accounts of this cluster after this: give another account that can log in all rights (GRANT ALL ON *.* ... WITH GRANT OPTION) first".into())));
                }
            }
            run(sql, "COMMIT").map(|_| Ok(()))
        })();
        let sent = matches!(res, Ok(Ok(())));
        if !sent {
            let _ = run(sql, "ROLLBACK");
        }
        (sql.tx, sql.begin) = (None, None);
        match res {
            Ok(r) => {
                // (Another node may be the Peacekeeper: this one learns
                // of it here, before its client does.)
                changed();
                return r;
            }
            Err((kind, d)) if matches!(kind.as_str(), "conflict" | "transaction_lost" | "retry" | "busy") => last = d,
            Err((_, d)) if crate::auth::no_id(&d) && last != d => {
                // A users table from before `id`: it gets it first. (The
                // answer does not matter: another node may have been first.)
                let _ = run(sql, crate::auth::ADD_ID);
                last = d;
            }
            // (A right that a node of an older version does not know.)
            Err((_, d)) => return Err((if d.contains("cannot be kept now: every data node") { 1235 } else { 1105 }, d)),
        }
        // (Not in step with the other node.)
        std::thread::sleep(std::time::Duration::from_millis(5 + crate::mysql::new_tx_id(conn) % (10 * (i + 1))));
    }
    Err((1205, last))
}

/// `change` was told to be careful (no number of MySQL's).
pub const LAST: u16 = 1;

/// How much somebody who can log in can do to accounts: 2 everything, 1 make
/// them and give what he has himself, 0 less.
fn administered(acl: &Acl) -> u8 {
    let who = acl.accounts.iter().filter(|(w, a)| a.exists && !a.locked() && !acl.is_role(w) && !crate::hosts::never(&w.1));
    who.map(|(w, _)| {
        let may = acl.with(w, acl.granted(w));
        let has = |p: &str| may.allows(p, "*", None);
        if PRIVS.iter().all(|p| has(p)) { 2 } else { u8::from(has("CREATE USER") && has("GRANT OPTION")) }
    }).max().unwrap_or(0)
}

/// Does this error say that a table is not there, or its database?
fn not_there(d: &str) -> bool {
    d.contains("does not exist") || d.starts_with("Unknown database '")
}

/// A table as it is now; None: there is none of that name.
fn table_def(sql: &mut crate::SqlConn, db: &str, name: &str) -> Result<Option<Arc<nadb_sql::catalog::TableDef>>, (u16, String)> {
    let q = |s: &str| format!("`{}`", s.replace('`', "``"));
    let ans = sql.run(SYSTEM_DB, &format!("SHOW CREATE TABLE {}.{}", q(db), q(name)));
    let j = parse_json(&ans).ok_or((1105, "unreadable answer".to_string()))?;
    if j.get("ok") != Some(&J::Bool(true)) {
        let d = j.get("detail").and_then(|d| d.str()).unwrap_or("failed").to_string();
        return if not_there(&d) { Ok(None) } else { Err((1105, d)) };
    }
    let text = match j.get("rows") {
        Some(J::Arr(r)) => match r.first() {
            Some(J::Arr(c)) => c.get(1).and_then(|t| t.str()).unwrap_or("").to_string(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    let read = nadb_sql::parse_script(&text).ok().and_then(|mut l| l.pop()).map(|p| p.stmt);
    match read {
        Some(nadb_sql::ast::Stmt::CreateTable(ct)) => nadb_sql::catalog::TableDef::new(&ct, 0, &format!("{}.{}", db, name)).map(|t| Some(Arc::new(t))).map_err(|e| (1105, e)),
        _ => Err((1347, format!("'{}.{}' is not BASE TABLE", db, name))),
    }
}

fn of(w: &Who) -> String {
    format!("user = {} AND host = {}", lit(&w.0), lit(&w.1))
}

/// The grants of an earlier version, with what CREATE stood for in it
/// (Acl::build) written out.
pub fn brought_up(acl: &Acl) -> Vec<String> {
    let new = |g: &&acl::GrantRow| g.1 == "*" && g.2.iter().any(|p| p == acl::CREATE_TEMPORARY);
    if !acl.earlier { Vec::new() } else { acl.accounts.iter().flat_map(|(w, a)| a.grants.iter().filter(new).map(move |g| Plan::put_grant(w, &g.0, &g.1, &g.2))).collect() }
}

fn in_order(privs: &[String]) -> Vec<&str> {
    PRIVS.iter().copied().filter(|p| privs.iter().any(|x| x == p)).collect()
}

/// `users.id` (auth.rs, acl::born) of an account made now.
fn new_id() -> R<String> {
    crate::link::random::<16>().map(|b| crate::server::hex(&b)).or_else(|e| no(1105, e.to_string()))
}

/// (MySQL's account without a name is for whoever has none of his own.)
fn named(w: &Who) -> R<()> {
    if w.0.is_empty() { no(1235, "nadb does not run accounts without a name: every login has its own") } else { Ok(()) }
}

fn new_user(w: &Who, auth: &str) -> R<String> {
    Ok(format!("INSERT INTO users (user, host, plugin, auth_string, id) VALUES ({}, {}, 'mysql_native_password', {}, {})", lit(&w.0), lit(&w.1), lit(auth), lit(&new_id()?)))
}

pub fn option(w: &Who, name: &str, value: &str) -> String {
    format!("INSERT INTO account_options (user, host, name, value) VALUES ({}, {}, {}, {}) ON DUPLICATE KEY UPDATE value = VALUES(value)", lit(&w.0), lit(&w.1), lit(name), lit(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{parse, parse_grant};

    fn w(u: &str) -> Who {
        (u.into(), "%".into())
    }

    fn acl() -> Acl {
        let rows: &[(&str, &[&[&str]])] = &[
            (acl::USERS, &[&["root", "%"], &["ann", "%"], &["bob", "%"], &["r1", "%"], &["r2", "%"], &["r3", "%"]]),
            (acl::GRANTS, &[&["root", "%", "*", "*", "SELECT,INSERT,UPDATE,DELETE,CREATE,DROP,ALTER,INDEX,REFERENCES,CREATE USER,GRANT OPTION"], &["ann", "%", "app", "*", "SELECT,GRANT OPTION"]]),
            (acl::COLUMN_GRANTS, &[&["bob", "%", "app", "t", "a", "SELECT,UPDATE"]]),
            (acl::ROLE_GRANTS, &[&["ann", "%", "r1", "%", "1"], &["r1", "%", "r2", "%", "0"]]),
            (acl::ROW_POLICIES, &[
                &["app", "t", "both", "ALL", "0", "`bob`@`%`,`r1`@`%`", "TRUE", ""],
                &["app", "t", "all", "ALL", "0", "", "TRUE", ""],
                &["app", "it's", "his", "ALL", "1", "`bob`@`%`", "FALSE", ""],
                &["app", "t", "gone", "ALL", "0", "`old`@`%`", "TRUE", ""],
            ]),
            (acl::TOKEN_MAPPINGS, &[&["app", "i", "a", "HS256", "k", "", "`r3`@`%`", "", "0"]]),
            (acl::OPTIONS, &[&["r1", "%", acl::IS_ROLE, "1"], &["r2", "%", acl::IS_ROLE, "1"], &["", "", acl::MANDATORY, "r2"]]),
        ];
        Acl::build(&mut |t, _| Ok(rows.iter().find(|r| r.0 == t).map(|r| r.1.iter().map(|r| r.iter().map(|s| s.to_string()).collect()).collect()))).unwrap()
    }

    fn plan(who: &str, sql: &str) -> Result<Vec<String>, u16> {
        let acl = acl();
        let me = acl.access(&w(who), None);
        let st = parse(sql).or_else(|| parse_grant(sql)).unwrap_or_else(|| panic!("not read: {}", sql)).unwrap_or_else(|e| panic!("{}: {}", sql, e));
        Plan { acl: &acl, me: &me, db: "app", before_grants: false, columns: Some(vec!["a".into(), "b".into()]), table: None }.writes(&st).map_err(|d| d.code)
    }

    #[test]
    fn who_may_do_what() {
        for (who, sql, want) in [
            ("ann", "CREATE USER x IDENTIFIED BY 'p'", 1227),
            ("ann", "CREATE ROLE x", 1227),
            ("ann", "DROP ROLE r1", 1227),
            ("ann", "ALTER USER root IDENTIFIED BY 'p'", 1227),
            ("ann", "ALTER USER ann IDENTIFIED BY 'p'", 0),
            ("ann", "SET PASSWORD FOR bob = 'p'", 1227),
            ("ann", "ALTER USER ann ACCOUNT UNLOCK", 1227),
            ("ann", "ALTER USER ann IDENTIFIED BY 'p' ACCOUNT UNLOCK", 1227),
            ("root", "ALTER USER ann ACCOUNT LOCK", 0),
            ("root", "ALTER USER nobody ACCOUNT LOCK", 1396),
            ("ann", "GRANT SELECT ON app.* TO bob", 0),
            ("ann", "GRANT SELECT (a) ON t TO bob", 0),
            ("ann", "GRANT INSERT ON app.* TO bob", 1044),
            ("ann", "GRANT INSERT ON app.t TO bob", 1142),
            ("ann", "GRANT INSERT (a) ON app.t TO bob", 1142),
            ("ann", "GRANT SELECT ON *.* TO ann", 1045),
            ("ann", "GRANT SELECT ON nadb_system.* TO ann", 1044),
            ("bob", "GRANT SELECT ON app.t TO bob", 1142),
            ("ann", "REVOKE ALL PRIVILEGES, GRANT OPTION FROM root", 1227),
            // Its own role, with the admin option; one without.
            ("ann", "GRANT r1 TO bob", 0),
            ("ann", "GRANT r2 TO bob", 1227),
            ("bob", "GRANT r1 TO bob", 1227),
            ("ann", "SET DEFAULT ROLE r1 TO ann", 0),
            ("bob", "SET DEFAULT ROLE r1 TO ann", 1227),
            ("ann", "SET GLOBAL mandatory_roles = ''", 1227),
            ("root", "CREATE USER ann IDENTIFIED BY 'p'", 1396),
            ("root", "CREATE ROLE x, r1", 1396),
            ("root", "CREATE USER ''@'localhost' IDENTIFIED BY 'p'", 1235),
            ("root", "CREATE ROLE ''", 1235),
            ("root", "DROP USER x, ann", 1396),
            ("root", "GRANT SELECT ON app.t TO nobody", 1410),
            ("root", "GRANT SELECT (z) ON app.t TO bob", 1054),
            ("root", "GRANT nobody TO bob", 3523),
            ("root", "GRANT ann TO r2", 4027),
            ("root", "GRANT r1 TO r1", 4027),
            ("root", "REVOKE r2 FROM r1", 3628),
            ("root", "DROP ROLE r2", 3628),
            ("root", "SET DEFAULT ROLE r1 TO bob", 3530),
            ("root", "REVOKE INSERT (a) ON app.t FROM bob", 0),
            ("root", "REVOKE SELECT (b) ON app.t FROM bob", 1147),
            ("root", "REVOKE SELECT ON app.* FROM bob", 1141),
        ] {
            assert_eq!(plan(who, sql).err().unwrap_or(0), want, "{}: {}", who, sql);
        }
    }

    /// Who could give ALL before there was TRIGGER still can, and nobody has
    /// TRIGGER by it.
    #[test]
    fn all_is_given_without_trigger() {
        const DATA: &str = "SELECT,INSERT,UPDATE,DELETE,CREATE,DROP,ALTER,INDEX,REFERENCES,GRANT OPTION";
        let global = format!("{},CREATE TEMPORARY TABLES", DATA);
        let rows: Vec<[&str; 5]> = vec![
            ["op", "%", "*", "*", &global],
            ["low", "%", "app", "*", DATA],
            ["old", "%", "app", "*", &global],
            ["x", "%", "app", "*", "SELECT"],
            ["full", "%", "app", "*", &global],
        ];
        let build = |rows: &[[&str; 5]]| Acl::build(&mut |t, _| {
            Ok(match t {
                acl::GRANTS => Some(rows.iter().map(|r| r.iter().map(|s| s.to_string()).collect()).collect()),
                "users" => Some(rows.iter().map(|r| vec![r[0].to_string(), r[1].to_string(), "p".into()]).collect()),
                acl::COLUMN_GRANTS => Some(Vec::new()),
                _ => None,
            })
        }).unwrap();
        let acl = build(&rows);
        let run = |who: &str, sql: &str| {
            let me = acl.access(&w(who), None);
            Plan { acl: &acl, me: &me, db: "app", before_grants: false, columns: Some(vec!["a".into()]), table: None }.writes(&parse_grant(sql).unwrap().unwrap()).map_err(|d| d.code)
        };
        // What x has after it, read back as the cluster reads it.
        let has = |to: &str, sql: &str, db: &str, tbl: &str| {
            let put = sql.split(", '").last().unwrap().split('\'').next().unwrap();
            build(&[[to, "%", db, tbl, put]]).access(&w(to), None).allows(acl::TRIGGER, "app", Some("t"))
        };
        for (who, sql, db, tbl) in [("op", "GRANT ALL ON app.* TO x", "app", "*"), ("op", "GRANT ALL ON app.t TO x WITH GRANT OPTION", "app", "t"), ("low", "GRANT ALL ON app.t TO x", "app", "t")] {
            let w = run(who, sql).unwrap();
            assert!(w[0].contains("REFERENCES") && !has("x", &w[0], db, tbl), "{}: {}", who, w[0]);
        }
        // Who holds it gives it, as before.
        let w = run("old", "GRANT ALL ON app.* TO x").unwrap();
        assert!(has("x", &w[0], "app", "*"), "{}", w[0]);
        // By its name it is refused, also beside ALL.
        for (sql, want) in [("GRANT TRIGGER ON app.* TO x", 1044), ("GRANT ALL, TRIGGER ON app.* TO x", 1044), ("GRANT TRIGGER ON app.t TO x", 1142), ("REVOKE TRIGGER ON app.* FROM full", 1044), ("GRANT ALL ON *.* TO x", 1045)] {
            assert_eq!(run("op", sql).unwrap_err(), want, "{}", sql);
        }
        assert_eq!(run("x", "GRANT ALL ON app.* TO x").unwrap_err(), 1044);
        // REVOKE ALL takes it too, whoever says it.
        assert!(run("op", "REVOKE ALL ON app.* FROM full").unwrap()[0].contains("'GRANT OPTION'"));
    }

    #[test]
    fn what_is_written() {
        let one = |sql: &str| plan("root", sql).unwrap();
        assert_eq!(one("REVOKE SELECT, UPDATE ON app.t FROM bob"), ["DELETE FROM column_grants WHERE user = 'bob' AND host = '%' AND db = 'app' AND tbl = 't' AND col = 'a'"]);
        assert!(one("GRANT INSERT (A), SELECT ON app.t TO bob")[1].contains("'a', 'SELECT,INSERT,UPDATE'"));
        assert_eq!(one("CREATE USER IF NOT EXISTS ann IDENTIFIED BY 'p'"), Vec::<String>::new());
        // What an account was given, and what it gave as a role, goes with it.
        assert_eq!(one("DROP ROLE r1").len(), TABLES.len() + 3);
        // Nothing of a name gets out of its quotes.
        assert!(one("CREATE ROLE 'a''; DROP TABLE users'")[0].contains("'a''; DROP TABLE users'") || one("CREATE ROLE 'a''; DROP TABLE users'")[0].contains("\\'; DROP"));
    }

    /// A policy forgets who is dropped, and goes when it is for nobody else:
    /// without a name it would be for everybody, and a new account of the
    /// old name would find itself in it.
    #[test]
    fn dropped_accounts_leave_the_policies() {
        let of_policies = |sql: &str| -> Vec<String> { plan("root", sql).unwrap().into_iter().filter(|w| w.contains("row_policies")).collect() };
        let both = |left: &str| format!("UPDATE row_policies SET roles = '{}' WHERE db = 'app' AND tbl = 't' AND name = 'both'", left);
        let his = format!("DELETE FROM row_policies WHERE db = 'app' AND tbl = {} AND name = 'his'", lit("it's"));
        assert_eq!(of_policies("DROP USER bob"), [his.clone(), both("`r1`@`%`")]);
        assert_eq!(of_policies("DROP ROLE r1"), [both("`bob`@`%`")]);
        assert_eq!(of_policies("DROP USER r1, bob"), [his, "DELETE FROM row_policies WHERE db = 'app' AND tbl = 't' AND name = 'both'".to_string()]);
        assert!(of_policies("DROP USER ann").is_empty());
        // A name that was left there all the same.
        for sql in ["CREATE USER old IDENTIFIED BY 'p'", "CREATE ROLE old"] {
            assert_eq!(of_policies(sql), ["DELETE FROM row_policies WHERE db = 'app' AND tbl = 't' AND name = 'gone'"]);
        }
        assert_eq!(plan("root", "DROP ROLE r3"), Err(3628), "the role of a token mapping");
    }

    #[test]
    fn locks_and_who_still_administers() {
        assert_eq!(plan("root", "ALTER USER ann ACCOUNT UNLOCK").unwrap(), ["DELETE FROM account_options WHERE user = 'ann' AND host = '%' AND name = 'locked'"]);
        assert_eq!(plan("root", "CREATE USER x IDENTIFIED BY 'p' ACCOUNT LOCK").unwrap().len(), 2);
        let all = PRIVS.join(",");
        // The accounts, each with its rights on everything, an option and a role.
        let of = |rows: &[(&str, &str, &str, &str, &str)]| {
            let acl = Acl::build(&mut |t, _| {
                let r = |v: Vec<Vec<&str>>| Ok(Some(v.into_iter().map(|r| r.into_iter().map(String::from).collect()).collect()));
                match t {
                    acl::USERS => r(rows.iter().map(|x| vec![x.0, x.1, "", "", ""]).collect()),
                    acl::GRANTS => r(rows.iter().map(|x| vec![x.0, x.1, "*", "*", x.2]).collect()),
                    acl::OPTIONS => r(rows.iter().filter(|x| !x.3.is_empty()).map(|x| vec![x.0, x.1, x.3, "1"]).collect()),
                    acl::ROLE_GRANTS => r(rows.iter().filter(|x| !x.4.is_empty()).map(|x| vec![x.0, x.1, x.4, "%", "0"]).collect()),
                    _ => Ok(None),
                }
            });
            administered(&acl.unwrap())
        };
        assert_eq!(of(&[("a", "%", &all, "", "")]), 2);
        assert_eq!(of(&[("a", "%", &all, acl::LOCK, ""), ("b", "%", "SELECT", "", "")]), 0);
        assert_eq!(of(&[("a", "%", &all, acl::IS_ROLE, "")]), 0, "a role logs in nowhere");
        assert_eq!(of(&[("a", "%", &all, acl::IS_ROLE, ""), ("b", "%", "", "", "a")]), 2, "but gives it");
        assert_eq!(of(&[("a", "app.example.org", &all, "", "")]), 0, "no address fits");
        assert_eq!(of(&[("a", "localhost", "CREATE USER,GRANT OPTION", "", "")]), 1);
    }

    #[test]
    fn shown_account_is_redacted() {
        let acl = acl();
        let me = acl.access(&w("ann"), None);
        let p = Plan { acl: &acl, me: &me, db: "", before_grants: false, columns: None, table: None };
        let st = parse_grant("SHOW CREATE USER CURRENT_USER()").unwrap().unwrap().for_me(&me.who);
        assert_eq!(st, UserStmt::ShowCreateUser(w("ann")));
        assert_eq!(p.show_create_user(&me.who).unwrap(), "CREATE USER `ann`@`%` IDENTIFIED WITH 'mysql_native_password' AS '<secret>' ACCOUNT UNLOCK");
        for user in ["bob", "absent"] {
            assert_eq!(p.show_create_user(&w(user)).unwrap_err().code, 1142);
        }
        let root = acl.access(&w("root"), None);
        let admin = Plan { me: &root, ..p };
        assert!(admin.show_create_user(&w("r1")).unwrap().ends_with("ACCOUNT LOCK"));
        assert_eq!(admin.show_create_user(&w("absent")).unwrap_err().code, 1396);
    }

    #[test]
    fn shown_grants() {
        let acl = acl();
        let me = acl.access(&w("ann"), Some("`r1`@`%`"));
        let p = Plan { acl: &acl, me: &me, db: "", before_grants: false, columns: None, table: None };
        let lines = p.show_grants(&None, &[]).unwrap().1;
        assert_eq!(lines.last().unwrap(), "GRANT `r1`@`%` TO `ann`@`%` WITH ADMIN OPTION");
        assert_eq!(p.show_grants(&Some(w("bob")), &[]).err().unwrap().code, 1142);
        assert_eq!(p.show_grants(&None, &[w("r9")]).err().unwrap().code, 3530);
        assert_eq!(p.set_role(&Roles::All).unwrap(), "`r1`@`%`,`r2`@`%`");
        assert_eq!(p.set_role(&Roles::AllBut(vec![w("r1")])).unwrap(), "`r2`@`%`");
        assert_eq!(p.set_role(&Roles::These(vec![w("root")])).err().unwrap().code, 3530);
    }
}
