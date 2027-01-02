//! MySQL accounts for the MySQL port (doc 06, first step: who may connect).
//!
//! Accounts live in the table `nadb_system.users`, replicated like any
//! other. Passwords are kept as MySQL keeps them for mysql_native_password,
//! `*` + hex(SHA1(SHA1(password))), computed on the protocol thread: the
//! password itself never reaches the log. With no account defined the port
//! is open, as before (the bootstrap: create the first account, then every
//! connection must log in).

pub const CREATE_USERS: &str = "CREATE TABLE IF NOT EXISTS users (user VARCHAR(80) COLLATE utf8mb4_bin NOT NULL, host VARCHAR(255) COLLATE utf8mb4_bin NOT NULL DEFAULT '%', plugin VARCHAR(64) NOT NULL DEFAULT 'mysql_native_password', auth_string VARCHAR(64) NOT NULL DEFAULT '', created DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP, id VARCHAR(32) COLLATE utf8mb4_bin NOT NULL DEFAULT '', PRIMARY KEY (user, host))";
/// `id`: random, one half new with each CREATE USER, the other also with each
/// new password (acl::born), so that an account made again, or a password set
/// back, is not what it was: login.rs for tokens, mysql.rs for connections.
/// Tables from before it get it with the next of these; the other accounts
/// keep ''.
pub const ADD_ID: &str = "ALTER TABLE users ADD COLUMN id VARCHAR(32) COLLATE utf8mb4_bin NOT NULL DEFAULT ''";
/// Is this the error of a users table from before `id`?
pub fn no_id(e: &str) -> bool {
    // (Without quotes: so say older versions, one of which may answer.)
    let e = e.to_lowercase().replace('\'', "");
    e.split_once("unknown column id").is_some_and(|(_, on)| !on.starts_with(|c: char| c.is_alphanumeric() || "_.$".contains(c)))
}

/// Grants: one row per account and level; db and tbl are '*' for "every".
/// Privileges are kept as a comma list of PRIVS names.
pub const CREATE_GRANTS: &str = "CREATE TABLE IF NOT EXISTS grants (user VARCHAR(80) COLLATE utf8mb4_bin NOT NULL, host VARCHAR(255) COLLATE utf8mb4_bin NOT NULL, db VARCHAR(64) COLLATE utf8mb4_bin NOT NULL, tbl VARCHAR(64) COLLATE utf8mb4_bin NOT NULL, privs VARCHAR(512) NOT NULL, PRIMARY KEY (user, host, db, tbl))";
pub const CREATE_COLUMN_GRANTS: &str = "CREATE TABLE IF NOT EXISTS column_grants (user VARCHAR(80) COLLATE utf8mb4_bin NOT NULL, host VARCHAR(255) COLLATE utf8mb4_bin NOT NULL, db VARCHAR(64) COLLATE utf8mb4_bin NOT NULL, tbl VARCHAR(64) COLLATE utf8mb4_bin NOT NULL, col VARCHAR(64) NOT NULL, privs VARCHAR(512) NOT NULL, PRIMARY KEY (user, host, db, tbl, col))";
/// The roles an account was given, and whether it may give them on.
pub const CREATE_ROLE_GRANTS: &str = "CREATE TABLE IF NOT EXISTS role_grants (user VARCHAR(80) COLLATE utf8mb4_bin NOT NULL, host VARCHAR(255) COLLATE utf8mb4_bin NOT NULL, role_user VARCHAR(80) COLLATE utf8mb4_bin NOT NULL, role_host VARCHAR(255) COLLATE utf8mb4_bin NOT NULL, admin TINYINT NOT NULL DEFAULT 0, PRIMARY KEY (user, host, role_user, role_host))";
/// Those active from its login on.
pub const CREATE_DEFAULT_ROLES: &str = "CREATE TABLE IF NOT EXISTS default_roles (user VARCHAR(80) COLLATE utf8mb4_bin NOT NULL, host VARCHAR(255) COLLATE utf8mb4_bin NOT NULL, role_user VARCHAR(80) COLLATE utf8mb4_bin NOT NULL, role_host VARCHAR(255) COLLATE utf8mb4_bin NOT NULL, PRIMARY KEY (user, host, role_user, role_host))";
/// Options of an account, by name; user and host empty: of all.
pub const CREATE_OPTIONS: &str = "CREATE TABLE IF NOT EXISTS account_options (user VARCHAR(80) COLLATE utf8mb4_bin NOT NULL, host VARCHAR(255) COLLATE utf8mb4_bin NOT NULL, name VARCHAR(64) NOT NULL, value TEXT NOT NULL, PRIMARY KEY (user, host, name))";

/// In place of a password's hash: nobody can log in (a role).
pub use nadb_sql::acl::LOCKED;
/// The accounts are damaged, not "none yet": nobody is let in without one.
pub const LOST: &str = "Access denied: this cluster had accounts, and their table is gone; restore a backup (docs/06-access-control.md)";
/// There is no table of accounts: none yet, or gone? The Peacekeeper knows
/// (acl.rs, `lost`), and then refuses what comes without an account. (One of
/// an older version does not.)
pub fn lost(sql: &mut crate::SqlConn) -> Result<(), (u16, String)> {
    let was = std::mem::replace(&mut sql.access, crate::mysql::UNNAMED.into());
    let ans = sql.read("main", "SELECT 1");
    sql.access = was;
    let j = crate::mysql::parse_json(&ans).ok_or((1105, "unreadable answer".to_string()))?;
    if j.get("ok") == Some(&crate::mysql::J::Bool(true)) {
        return Ok(());
    }
    if j.get("code").map(|c| c.u64()) == Some(1045) {
        return Err((1045, LOST.into()));
    }
    Err((1105, j.get("detail").or_else(|| j.get("error")).and_then(|d| d.str()).unwrap_or("").into()))
}

pub const NOW_CLOSED: &str = "Access denied: accounts were created after this connection logged in without one; log in again";

pub use nadb_sql::acl::{COLUMN_PRIVS, CREATE_TEMPORARY, PRIVS, ROUTINE, SYSTEM_DB};

/// SHA-1 (FIPS 180-4). MySQL's native password scheme is built on it.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// The stored form of a password: `*` and 40 upper-case hex digits; empty
/// for an empty password (as MySQL).
pub fn native_hash(password: &str) -> String {
    if password.is_empty() {
        return String::new();
    }
    let h = sha1(&sha1(password.as_bytes()));
    format!("*{}", h.iter().map(|b| format!("{:02X}", b)).collect::<String>())
}

fn unhex40(s: &str) -> Option<[u8; 20]> {
    let s = s.strip_prefix('*')?;
    if s.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// A web restriction is part of the stored value. With an older binary
/// neither its exact HTTP comparison nor its MySQL decoder accepts it.
/// The next 22 characters hold a random 128-bit enrolment id, base64url.
pub fn web_mark(stored: &str) -> Option<(&str, &str)> {
    let (mark, hash) = stored.split_at_checked(23)?;
    (mark.starts_with(['~', '#']) && data_encoding::BASE64URL_NOPAD.decode(mark[1..].as_bytes()).is_ok()).then_some((mark, hash))
}

/// mysql_native_password: the client sends SHA1(pw) XOR SHA1(scramble +
/// SHA1(SHA1(pw))). Knowing SHA1(SHA1(pw)), recover SHA1(pw) and hash it.
pub fn verify(scramble: &[u8], response: &[u8], stored: &str) -> bool {
    let stored = web_mark(stored).map_or(stored, |m| m.1);
    if stored.is_empty() {
        return response.is_empty();
    }
    let Some(h2) = unhex40(stored) else { return false };
    if response.len() != 20 {
        return false;
    }
    let mut buf = scramble.to_vec();
    buf.extend_from_slice(&h2);
    let mask = sha1(&buf);
    let h1: Vec<u8> = response.iter().zip(mask.iter()).map(|(a, b)| a ^ b).collect();
    // Constant time: no early exit on the first differing byte.
    sha1(&h1).iter().zip(h2.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// The client's side (`nadb check`, and tests).
pub fn scramble_response(scramble: &[u8], password: &str) -> Vec<u8> {
    let h1 = sha1(password.as_bytes());
    let h2 = sha1(&h1);
    let mut buf = scramble.to_vec();
    buf.extend_from_slice(&h2);
    let mask = sha1(&buf);
    h1.iter().zip(mask.iter()).map(|(a, b)| a ^ b).collect()
}

/// 20 random printable bytes for the handshake scramble, from the kernel.
pub fn salt() -> [u8; 20] {
    let mut raw = [0u8; 20];
    use std::io::Read;
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut raw)).is_err() {
        // No urandom: never fall back to something guessable silently.
        panic!("cannot read /dev/urandom for the login scramble");
    }
    for b in raw.iter_mut() {
        *b = *b % 94 + 33; // printable, never NUL
    }
    raw
}

/// An account statement, parsed by hand (they are outside nadb's SQL).
#[derive(Debug, PartialEq)]
pub enum UserStmt {
    Create { user: String, host: String, password: String, lock: bool, if_not_exists: bool },
    /// IDENTIFIED BY and ACCOUNT LOCK | UNLOCK, one or both.
    Alter { user: String, host: String, password: Option<String>, lock: Option<bool>, if_exists: bool },
    Drop { users: Vec<(String, String)>, if_exists: bool },
    /// SET PASSWORD [FOR user] = 'pw'; None = the connected user.
    SetPassword { user: Option<(String, String)>, password: String },
    /// GRANT privs ON level TO accounts [WITH GRANT OPTION]. `db`/`tbl`
    /// None = the session's database / '*'. `cols`: privileges on columns.
    /// `all`: TRIGGER is among them through ALL, not by its name.
    Grant { all: bool, privs: Vec<String>, cols: Vec<(String, Vec<String>)>, db: Option<String>, tbl: String, users: Vec<Who> },
    Revoke { all: bool, privs: Vec<String>, cols: Vec<(String, Vec<String>)>, db: Option<String>, tbl: String, users: Vec<Who> },
    /// SHOW GRANTS [FOR account [USING roles]]; None = the connected user.
    ShowGrants(Option<Who>, Vec<Who>),
    ShowCreateUser(Who),
    CreateRole { roles: Vec<Who>, if_not_exists: bool },
    DropRole { roles: Vec<Who>, if_exists: bool },
    GrantRoles { roles: Vec<Who>, users: Vec<Who>, admin: bool },
    RevokeRoles { roles: Vec<Who>, users: Vec<Who> },
    /// SET ROLE: of this connection.
    SetRole(Roles),
    /// SET DEFAULT ROLE ... TO accounts; ALTER USER a DEFAULT ROLE ...
    SetDefaultRole { roles: Roles, users: Vec<Who> },
    /// SET GLOBAL (or PERSIST) of a setting about roles (acl.rs).
    SetGlobal { name: &'static str, value: String },
    /// Row security and tokens (rowsec.rs).
    Row(Box<crate::rowsec::RowStmt>),
}

pub use nadb_sql::acl::Who;

/// In place of a name: CURRENT_USER.
pub(crate) const ME: &str = "\0me";

impl UserStmt {
    /// With `me` where it says CURRENT_USER.
    pub fn for_me(mut self, me: &Who) -> UserStmt {
        let one = |w: &mut Who| if w.0 == ME { *w = me.clone() };
        let of_roles = |r: &mut Roles| if let Roles::AllBut(l) | Roles::These(l) = r { l.iter_mut().for_each(one) };
        match &mut self {
            UserStmt::Create { user, host, .. } | UserStmt::Alter { user, host, .. } => if user == ME { (*user, *host) = me.clone() },
            UserStmt::Drop { users, .. } | UserStmt::Grant { users, .. } | UserStmt::Revoke { users, .. } => users.iter_mut().for_each(one),
            UserStmt::SetPassword { user, .. } => user.iter_mut().for_each(one),
            UserStmt::ShowCreateUser(w) => one(w),
            UserStmt::ShowGrants(who, using) => who.iter_mut().chain(using).for_each(one),
            UserStmt::CreateRole { roles, .. } | UserStmt::DropRole { roles, .. } => roles.iter_mut().for_each(one),
            UserStmt::GrantRoles { roles, users, .. } | UserStmt::RevokeRoles { roles, users } => roles.iter_mut().chain(users).for_each(one),
            UserStmt::SetRole(r) => of_roles(r),
            UserStmt::SetDefaultRole { roles, users } => {
                of_roles(roles);
                users.iter_mut().for_each(one);
            }
            UserStmt::Row(r) => r.each_account(&mut |w| one(w)),
            UserStmt::SetGlobal { .. } => {}
        }
        self
    }
}

/// Which roles, in SET ROLE and SET DEFAULT ROLE.
#[derive(Clone, Debug, PartialEq)]
pub enum Roles {
    Default,
    None,
    All,
    AllBut(Vec<Who>),
    These(Vec<Who>),
}

pub(crate) struct Scan<'a> {
    pub(crate) s: &'a [u8],
    pub(crate) i: usize,
}

impl Scan<'_> {
    pub(crate) fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    pub(crate) fn kw(&mut self, w: &str) -> bool {
        self.ws();
        let end = self.i + w.len();
        if end <= self.s.len() && self.s[self.i..end].eq_ignore_ascii_case(w.as_bytes()) && self.s.get(end).is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_')) {
            self.i = end;
            true
        } else {
            false
        }
    }
    pub(crate) fn sym(&mut self, c: u8) -> bool {
        self.ws();
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    /// 'quoted', "quoted", `quoted` or a bare word.
    fn name(&mut self) -> Option<String> {
        self.ws();
        let q = *self.s.get(self.i)?;
        if q == b'\'' || q == b'"' || q == b'`' {
            self.i += 1;
            let mut out = Vec::new();
            while self.i < self.s.len() {
                let c = self.s[self.i];
                self.i += 1;
                if c == b'\\' && q != b'`' && self.i < self.s.len() {
                    let e = self.s[self.i];
                    self.i += 1;
                    out.push(match e {
                        b'n' => b'\n',
                        b't' => b'\t',
                        b'r' => b'\r',
                        b'0' => 0,
                        other => other,
                    });
                } else if c == q {
                    if self.s.get(self.i) == Some(&q) {
                        out.push(q);
                        self.i += 1;
                    } else {
                        return String::from_utf8(out).ok();
                    }
                } else {
                    out.push(c);
                }
            }
            None
        } else {
            let st = self.i;
            while self.i < self.s.len() && (self.s[self.i].is_ascii_alphanumeric() || matches!(self.s[self.i], b'_' | b'$' | b'.' | b'-')) {
                self.i += 1;
            }
            (self.i > st).then(|| String::from_utf8_lossy(&self.s[st..self.i]).into_owned())
        }
    }
    /// A password: 'quoted' or "quoted", nothing else (as MySQL).
    pub(crate) fn text(&mut self) -> Option<String> {
        self.ws();
        matches!(self.s.get(self.i), Some(b'\'' | b'"')).then(|| self.name()).flatten()
    }
    /// A database or table name: quoted, or a bare word that stops at '.'.
    pub(crate) fn ident(&mut self) -> Option<String> {
        self.ws();
        match self.s.get(self.i) {
            Some(b'`') | Some(b'\'') | Some(b'"') => self.name(),
            _ => {
                let st = self.i;
                while self.i < self.s.len() && (self.s[self.i].is_ascii_alphanumeric() || matches!(self.s[self.i], b'_' | b'$')) {
                    self.i += 1;
                }
                (self.i > st).then(|| String::from_utf8_lossy(&self.s[st..self.i]).into_owned())
            }
        }
    }
    pub(crate) fn account(&mut self) -> Option<(String, String)> {
        // CURRENT_USER [()], and USER(): who asks.
        let at = self.i;
        if self.kw("CURRENT_USER") {
            if self.sym(b'(') && !self.sym(b')') {
                return None;
            }
            return Some((ME.into(), String::new()));
        }
        if self.kw("USER") && self.sym(b'(') && self.sym(b')') {
            return Some((ME.into(), String::new()));
        }
        self.i = at;
        let u = self.name()?;
        // (Hosts have no case and no spaces around them.)
        let h = if self.sym(b'@') { self.name()?.trim().to_ascii_lowercase() } else { "%".into() };
        Some((u, h))
    }
    pub(crate) fn end(&mut self) -> bool {
        self.ws();
        while self.sym(b';') {}
        self.ws();
        self.i >= self.s.len()
    }
}

/// `IDENTIFIED [WITH plugin]`: only the plugins nadb answers as (native;
/// caching_sha2 clients are switched to native at login).
fn plugin_ok(p: &mut Scan) -> Result<(), String> {
    if p.kw("WITH") {
        let plugin = p.name().unwrap_or_default();
        if !plugin.eq_ignore_ascii_case("mysql_native_password") && !plugin.eq_ignore_ascii_case("caching_sha2_password") {
            return Err(format!("nadb does not run the {} authentication plugin yet", plugin));
        }
    }
    Ok(())
}

/// ACCOUNT LOCK | UNLOCK; of several the last (as MySQL).
fn locks(p: &mut Scan) -> Option<bool> {
    let mut on = None;
    loop {
        let at = p.i;
        let said = p.kw("ACCOUNT").then(|| if p.kw("LOCK") { Some(true) } else { p.kw("UNLOCK").then_some(false) }).flatten();
        if said.is_none() {
            p.i = at;
            return on;
        }
        on = said;
    }
}

/// None when `sql` is not an account statement; Some(Err) when it is one
/// nadb does not run (or cannot read).
pub fn parse(sql: &str) -> Option<Result<UserStmt, String>> {
    if let Some(st) = crate::rowsec::parse(sql) {
        return Some(st);
    }
    let mut p = Scan { s: sql.as_bytes(), i: 0 };
    let unsupported = |what: &str| Some(Err(format!("nadb does not run {} yet", what)));
    let bad = |what: &str| Some(Err(format!("You have an error in your SQL syntax: {}", what)));
    if p.kw("CREATE") {
        if p.kw("ROLE") {
            let if_not_exists = p.kw("IF") && p.kw("NOT") && p.kw("EXISTS");
            return match accounts(&mut p).filter(|_| p.end()) {
                Some(roles) => Some(Ok(UserStmt::CreateRole { roles, if_not_exists })),
                None => bad("CREATE ROLE takes names, with commas between"),
            };
        }
        if !p.kw("USER") {
            return None;
        }
        let if_not_exists = p.kw("IF") && p.kw("NOT") && p.kw("EXISTS");
        let Some((user, host)) = p.account() else { return Some(Err("CREATE USER: expected an account name".into())) };
        let password = if p.kw("IDENTIFIED") {
            if let Err(e) = plugin_ok(&mut p) {
                return Some(Err(e));
            }
            if !p.kw("BY") {
                return unsupported("IDENTIFIED ... AS (a stored hash)");
            }
            match p.text() {
                Some(pw) => pw,
                None => return Some(Err("You have an error in your SQL syntax: CREATE USER takes the password in quotes".into())),
            }
        } else {
            String::new()
        };
        let lock = locks(&mut p) == Some(true);
        if !p.end() {
            return unsupported("CREATE USER options (several accounts, REQUIRE, WITH, PASSWORD EXPIRE...)");
        }
        return Some(Ok(UserStmt::Create { user, host, password, lock, if_not_exists }));
    }
    if p.kw("ALTER") {
        if !p.kw("USER") {
            return None;
        }
        let if_exists = p.kw("IF") && p.kw("EXISTS");
        let Some((user, host)) = p.account() else { return Some(Err("ALTER USER: expected an account name".into())) };
        if p.kw("DEFAULT") {
            return match p.kw("ROLE").then(|| roles(&mut p)).flatten().filter(|_| p.end()) {
                Some(r) => Some(Ok(UserStmt::SetDefaultRole { roles: r, users: vec![(user, host)] })),
                None => bad("DEFAULT ROLE takes NONE, ALL or names"),
            };
        }
        if let Some(on) = locks(&mut p) {
            return if p.end() { Some(Ok(UserStmt::Alter { user, host, password: None, lock: Some(on), if_exists })) } else { unsupported("ALTER USER options") };
        }
        if !p.kw("IDENTIFIED") {
            return unsupported("ALTER USER other than IDENTIFIED BY and ACCOUNT LOCK");
        }
        // Review of 431126e: the plugin name was read and ignored here.
        if let Err(e) = plugin_ok(&mut p) {
            return Some(Err(e));
        }
        if !p.kw("BY") {
            return unsupported("ALTER USER other than IDENTIFIED BY");
        }
        let Some(password) = p.text() else { return Some(Err("You have an error in your SQL syntax: ALTER USER takes the password in quotes".into())) };
        let lock = locks(&mut p);
        if !p.end() {
            return unsupported("ALTER USER options");
        }
        return Some(Ok(UserStmt::Alter { user, host, password: Some(password), lock, if_exists }));
    }
    if p.kw("DROP") {
        if p.kw("ROLE") {
            let if_exists = p.kw("IF") && p.kw("EXISTS");
            return match accounts(&mut p).filter(|_| p.end()) {
                Some(roles) => Some(Ok(UserStmt::DropRole { roles, if_exists })),
                None => bad("DROP ROLE takes names, with commas between"),
            };
        }
        if !p.kw("USER") {
            return None;
        }
        let if_exists = p.kw("IF") && p.kw("EXISTS");
        let mut users = Vec::new();
        loop {
            let Some(a) = p.account() else { return Some(Err("DROP USER: expected an account name".into())) };
            users.push(a);
            if !p.sym(b',') {
                break;
            }
        }
        if !p.end() {
            return Some(Err("DROP USER: unexpected text".into()));
        }
        return Some(Ok(UserStmt::Drop { users, if_exists }));
    }
    if !p.kw("SET") {
        return None;
    }
    if p.kw("ROLE") {
        let which = if p.kw("DEFAULT") {
            Some(Roles::Default)
        } else {
            match roles(&mut p) {
                Some(Roles::All) if p.kw("EXCEPT") => accounts(&mut p).map(Roles::AllBut),
                r => r,
            }
        };
        return match which.filter(|_| p.end()) {
            Some(r) => Some(Ok(UserStmt::SetRole(r))),
            None => bad("SET ROLE takes DEFAULT, NONE, ALL [EXCEPT names] or names"),
        };
    }
    if p.kw("DEFAULT") {
        if !p.kw("ROLE") {
            return None;
        }
        let which = roles(&mut p);
        let users = p.kw("TO").then(|| accounts(&mut p)).flatten().filter(|_| p.end());
        return match (which, users) {
            (Some(roles), Some(users)) => Some(Ok(UserStmt::SetDefaultRole { roles, users })),
            _ => bad("SET DEFAULT ROLE takes NONE, ALL or names, then TO and accounts"),
        };
    }
    if let Some(st) = global(sql) {
        return Some(st);
    }
    if p.kw("PASSWORD") {
        let user = if p.kw("FOR") { p.account() } else { None };
        if !p.sym(b'=') {
            return Some(Err("SET PASSWORD: expected =".into()));
        }
        let Some(password) = p.text() else { return Some(Err("You have an error in your SQL syntax: SET PASSWORD takes the password in quotes".into())) };
        if !p.end() {
            return Some(Err("SET PASSWORD: unexpected text".into()));
        }
        return Some(Ok(UserStmt::SetPassword { user, password }));
    }
    None
}

/// NONE, ALL or names.
fn roles(p: &mut Scan) -> Option<Roles> {
    if p.kw("NONE") {
        return Some(Roles::None);
    }
    if p.kw("ALL") {
        return Some(Roles::All);
    }
    accounts(p).map(Roles::These)
}

/// SET GLOBAL | PERSIST | @@GLOBAL. of a setting about roles, alone in its
/// statement.
fn global(sql: &str) -> Option<Result<UserStmt, String>> {
    use nadb_sql::lexer::{tokenize, Tok};
    let t = tokenize(sql).ok()?;
    let word = |i: usize| match t.get(i).map(|t| &t.tok) {
        Some(Tok::Word(w)) => w.to_ascii_lowercase(),
        _ => String::new(),
    };
    let (name, at) = match word(1).as_str() {
        "global" | "persist" => (word(2), 3),
        w => (w.strip_prefix("@@global.").or(w.strip_prefix("@@persist."))?.to_string(), 2),
    };
    let name = *[nadb_sql::acl::ACTIVATE_ALL, nadb_sql::acl::MANDATORY].iter().find(|n| **n == name)?;
    let wrong = |v: &str| Some(Err(format!("Variable '{}' can't be set to the value of '{}'", name, v)));
    if !matches!(t.get(at).map(|t| &t.tok), Some(Tok::Sym("=" | ":="))) || !matches!(t.get(at + 2).map(|t| &t.tok), Some(Tok::End | Tok::Sym(";"))) {
        return Some(Err(format!("nadb does not run SET GLOBAL {} together with others yet", name)));
    }
    let value = match &t[at + 1].tok {
        Tok::Word(v) | Tok::Str(v) | Tok::Num(v) | Tok::Quoted(v) => v.clone(),
        _ => return wrong(""),
    };
    if name == nadb_sql::acl::MANDATORY {
        return match nadb_sql::acl::read_list(&value) {
            Some(_) => Some(Ok(UserStmt::SetGlobal { name, value })),
            None => wrong(&value),
        };
    }
    match value.to_ascii_lowercase().as_str() {
        "1" | "on" | "true" => Some(Ok(UserStmt::SetGlobal { name, value: "1".into() })),
        "0" | "off" | "false" | "default" => Some(Ok(UserStmt::SetGlobal { name, value: "0".into() })),
        _ => wrong(&value),
    }
}

/// What GRANT and REVOKE name before ON.
struct Privs {
    on_all: Vec<String>,
    /// On columns of a table.
    cols: Vec<(String, Vec<String>)>,
    /// Named themselves (rather than through ALL, which leaves out those that
    /// are not of its level, as MySQL).
    named: Vec<&'static str>,
}

/// `SELECT, UPDATE (a, b), ALL PRIVILEGES, GRANT OPTION ...` up to ON / FROM.
fn priv_list(p: &mut Scan) -> Result<Privs, String> {
    let mut out = Privs { on_all: Vec::new(), cols: Vec::new(), named: Vec::new() };
    loop {
        let mut found = None;
        if p.kw("ALL") {
            p.kw("PRIVILEGES");
            found = Some(PRIVS.iter().filter(|x| **x != "GRANT OPTION").map(|x| x.to_string()).collect::<Vec<_>>());
        } else if p.kw("USAGE") {
            // No right at all: what SHOW GRANTS says of every account.
            found = Some(Vec::new());
        } else {
            // (The long names first: CREATE USER is not CREATE.)
            for name in PRIVS.iter().rev() {
                let at = p.i;
                if name.split(' ').all(|w| p.kw(w)) {
                    out.named.push(name);
                    found = Some(vec![name.to_string()]);
                    break;
                }
                p.i = at;
            }
        }
        let Some(f) = found else {
            p.ws();
            let word: String = p.s[p.i..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'_').map(|c| *c as char).collect();
            return Err(format!("nadb does not check the {} privilege yet", word.to_ascii_uppercase()));
        };
        p.ws();
        let at = p.i;
        if p.sym(b'(') {
            let mut names: Vec<String> = Vec::new();
            loop {
                names.extend(p.ident());
                if !p.sym(b',') {
                    break;
                }
            }
            if !matches!(&f[..], [x] if COLUMN_PRIVS.contains(&x.as_str())) || names.is_empty() || !p.sym(b')') {
                return Err(format!("You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '{}' at line 1", String::from_utf8_lossy(&p.s[at..]).chars().take(80).collect::<String>()));
            }
            match out.cols.iter_mut().find(|c| c.0 == f[0]) {
                Some(c) => c.1.extend(names),
                None => out.cols.push((f[0].clone(), names)),
            }
        } else {
            for x in f {
                if !out.on_all.contains(&x) {
                    out.on_all.push(x);
                }
            }
        }
        if !p.sym(b',') {
            return Ok(out);
        }
    }
}

/// `*.*`, `db.*`, `db.tbl`, `*` or `tbl`.
fn level(p: &mut Scan) -> Option<(Option<String>, String)> {
    p.kw("TABLE");
    let star = |p: &mut Scan| if p.sym(b'*') { Some("*".to_string()) } else { p.ident() };
    let a = star(p)?;
    if p.sym(b'.') {
        let b = star(p)?;
        return Some((Some(a), b));
    }
    Some((None, a))
}

pub(crate) fn accounts(p: &mut Scan) -> Option<Vec<(String, String)>> {
    let mut v = vec![p.account()?];
    while p.sym(b',') {
        v.push(p.account()?);
    }
    Some(v)
}

/// GRANT / REVOKE / SHOW GRANTS; None when `sql` is none of them.
pub fn parse_grant(sql: &str) -> Option<Result<UserStmt, String>> {
    let mut p = Scan { s: sql.as_bytes(), i: 0 };
    if p.kw("SHOW") {
        if p.kw("CREATE") {
            if !p.kw("USER") {
                return None;
            }
            return Some(p.account().filter(|_| p.end()).map(UserStmt::ShowCreateUser).ok_or_else(|| "SHOW CREATE USER: expected an account".into()));
        }
        if !p.kw("GRANTS") {
            return None;
        }
        let who = if p.kw("FOR") {
            if p.kw("CURRENT_USER") {
                let _ = p.sym(b'(') && p.sym(b')');
                None
            } else {
                match p.account() {
                    Some(a) => Some(a),
                    None => return Some(Err("SHOW GRANTS FOR: expected an account".into())),
                }
            }
        } else {
            None
        };
        let using = if p.kw("USING") { accounts(&mut p) } else { Some(Vec::new()) };
        let Some(using) = using.filter(|_| p.end()) else { return Some(Err("SHOW GRANTS: unexpected text".into())) };
        return Some(Ok(UserStmt::ShowGrants(who, using)));
    }
    let grant = if p.kw("GRANT") {
        true
    } else if p.kw("REVOKE") {
        false
    } else {
        return None;
    };
    // Roles: names up to TO or FROM, not privileges up to ON.
    let at = p.i;
    if !p.kw("ALL") {
        if let Some(roles) = accounts(&mut p).filter(|_| p.kw(if grant { "TO" } else { "FROM" })) {
            let users = accounts(&mut p);
            let admin = grant && p.kw("WITH") && p.kw("ADMIN") && p.kw("OPTION");
            return Some(match users.filter(|_| p.end()) {
                Some(users) if grant => Ok(UserStmt::GrantRoles { roles, users, admin }),
                Some(users) => Ok(UserStmt::RevokeRoles { roles, users }),
                None => Err("You have an error in your SQL syntax: expected accounts after the roles".into()),
            });
        }
    }
    p.i = at;
    let Privs { on_all: mut privs, cols, named } = match priv_list(&mut p) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    // REVOKE ALL PRIVILEGES, GRANT OPTION FROM u: every level.
    if !grant && !p.kw("ON") {
        // (Anything less takes ON, as in MySQL: it took everything here.)
        if PRIVS.iter().any(|x| !privs.iter().any(|p| p == x)) {
            return Some(Err("You have an error in your SQL syntax: REVOKE without ON takes only ALL PRIVILEGES, GRANT OPTION".into()));
        }
        if !p.kw("FROM") {
            return Some(Err("REVOKE: expected ON or FROM".into()));
        }
        let Some(users) = accounts(&mut p) else { return Some(Err("REVOKE: expected an account".into())) };
        if !p.end() {
            return Some(Err("REVOKE: unexpected text".into()));
        }
        return Some(Ok(UserStmt::Revoke { all: true, privs, cols, db: Some("\u{0}all".into()), tbl: "*".into(), users }));
    }
    if grant && !p.kw("ON") {
        return Some(Err("nadb does not run GRANT PROXY yet".into()));
    }
    let Some((db, tbl)) = level(&mut p) else { return Some(Err("expected a level: *.*, db.*, db.table".into())) };
    if !(if grant { p.kw("TO") } else { p.kw("FROM") }) {
        return Some(Err(format!("{}: expected {}", if grant { "GRANT" } else { "REVOKE" }, if grant { "TO" } else { "FROM" })));
    }
    let Some(users) = accounts(&mut p) else { return Some(Err("expected an account".into())) };
    if grant && p.kw("WITH") {
        if !(p.kw("GRANT") && p.kw("OPTION")) {
            return Some(Err("nadb does not run GRANT ... WITH options other than GRANT OPTION yet".into()));
        }
        if !privs.iter().any(|x| x == "GRANT OPTION") {
            privs.push("GRANT OPTION".into());
        }
    }
    if !p.end() {
        return Some(Err("unexpected text after the accounts (IDENTIFIED BY in GRANT is not supported: use CREATE USER)".into()));
    }
    if !(db.as_deref() == Some("*") && tbl == "*") {
        if named.contains(&nadb_sql::acl::FILE) {
            return Some(Err("Illegal GRANT/REVOKE command: FILE is a global privilege (ON *.*)".into()));
        }
        privs.retain(|x| x != nadb_sql::acl::FILE && (x != "CREATE USER" || named.contains(&"CREATE USER")));
    }
    if tbl != "*" {
        if named.contains(&CREATE_TEMPORARY) || ROUTINE.iter().any(|x| named.contains(x)) {
            return Some(Err("Illegal GRANT/REVOKE command; please consult the manual to see which privileges can be used".into()));
        }
        privs.retain(|x| x != CREATE_TEMPORARY && !ROUTINE.contains(&x.as_str()));
    }
    if privs.iter().any(|x| x == "CREATE USER") && !(db.as_deref() == Some("*") && tbl == "*") {
        return Some(Err("Illegal GRANT/REVOKE command: CREATE USER is a global privilege (ON *.*)".into()));
    }
    if !cols.is_empty() && tbl == "*" {
        return Some(Err("Illegal GRANT/REVOKE command; please consult the manual to see which privileges can be used".into()));
    }
    if db.as_deref() == Some("*") && tbl != "*" {
        return Some(Err("expected *.* (a table needs its database)".into()));
    }
    let all = !named.contains(&nadb_sql::acl::TRIGGER) && privs.iter().any(|x| x == nadb_sql::acl::TRIGGER);
    Some(Ok(if grant { UserStmt::Grant { all, privs, cols, db, tbl, users } } else { UserStmt::Revoke { all, privs, cols, db, tbl, users } }))
}

/// A string literal for SQL sent to the cluster.
pub fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_from_before_ids_is_known_by_its_error() {
        for e in ["Unknown column 'id' in 'field list'", "unknown column id", "unknown column id in nadb_system.users"] {
            assert!(no_id(e), "{}", e);
        }
        for e in ["Unknown column 'idle' in 'field list'", "unknown column id_2", "Unknown column 'x' in 'field list'", ""] {
            assert!(!no_id(e), "{}", e);
        }
    }

    #[test]
    fn sha1_vectors() {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{:02x}", x)).collect::<String>();
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(&sha1(&[b'a'; 1_000])), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
        // MySQL: SELECT PASSWORD('secret') in 5.7 = *14E65567ABDB5135D0CFD9A70B3032C179A49EE7
        assert_eq!(native_hash("secret"), "*14E65567ABDB5135D0CFD9A70B3032C179A49EE7");
    }

    #[test]
    fn marked_accounts_keep_their_mysql_password() {
        let scramble = [3; 20];
        let response = scramble_response(&scramble, "sample");
        for prefix in ["~", "#"] {
            let marked = format!("{}{}{}", prefix, "A".repeat(22), native_hash("sample"));
            assert_eq!(marked.len(), 64);
            assert_ne!(marked, native_hash("sample"));
            assert!(verify(&scramble, &response, &marked));
            assert!(!verify(&scramble, &[], &marked));
        }
    }

    #[test]
    fn native_password_round_trip() {
        let salt = salt();
        let stored = native_hash("pa ss'word");
        assert!(verify(&salt, &scramble_response(&salt, "pa ss'word"), &stored));
        assert!(!verify(&salt, &scramble_response(&salt, "pa ss'wordx"), &stored));
        assert!(!verify(&salt, &[], &stored));
        assert!(!verify(&salt, &[0; 19], &stored));
        assert!(verify(&salt, &[], ""));
        assert!(!verify(&salt, &scramble_response(&salt, "x"), ""));
        let other = salt.map(|b| if b == b'!' { b'"' } else { b'!' });
        assert!(!verify(&other, &scramble_response(&salt, "pa ss'word"), &stored), "a replayed answer to another scramble fails");
    }

    #[test]
    fn account_statements() {
        assert_eq!(parse("CREATE USER 'app'@'%' IDENTIFIED BY 'it''s'"), Some(Ok(UserStmt::Create { user: "app".into(), host: "%".into(), password: "it's".into(), lock: false, if_not_exists: false })));
        assert_eq!(parse("create user if not exists app identified with mysql_native_password by \"p\\\"w\";"), Some(Ok(UserStmt::Create { user: "app".into(), host: "%".into(), password: "p\"w".into(), lock: false, if_not_exists: true })));
        assert_eq!(parse("ALTER USER `app`@`10.%` IDENTIFIED BY 'n'"), Some(Ok(UserStmt::Alter { user: "app".into(), host: "10.%".into(), password: Some("n".into()), lock: None, if_exists: false })));
        // (A host has no case; CURRENT_USER is who asks, also in a policy.)
        assert_eq!(parse("CREATE USER a@' LocalHost '").unwrap().unwrap(), UserStmt::Create { user: "a".into(), host: "localhost".into(), password: String::new(), lock: false, if_not_exists: false });
        let me = ("ann".to_string(), "192.0.2.%".to_string());
        for sql in ["ALTER USER CURRENT_USER() IDENTIFIED BY 'x'", "ALTER USER current_user IDENTIFIED BY 'x'", "ALTER USER USER() IDENTIFIED BY 'x'"] {
            assert_eq!(parse(sql).unwrap().unwrap().for_me(&me), UserStmt::Alter { user: me.0.clone(), host: me.1.clone(), password: Some("x".into()), lock: None, if_exists: false }, "{}", sql);
        }
        assert_eq!(parse("SET PASSWORD FOR CURRENT_USER() = 'x'").unwrap().unwrap().for_me(&me), UserStmt::SetPassword { user: Some(me.clone()), password: "x".into() });
        assert_eq!(parse("DROP USER `current_user`, user").unwrap().unwrap().for_me(&me), UserStmt::Drop { users: vec![("current_user".into(), "%".into()), ("user".into(), "%".into())], if_exists: false });
        assert!(format!("{:?}", parse("CREATE POLICY p ON t TO CURRENT_USER USING (a = 1)").unwrap().unwrap().for_me(&me)).contains("192.0.2.%"));
        assert_eq!(parse("DROP USER IF EXISTS a, 'b'@'h'"), Some(Ok(UserStmt::Drop { users: vec![("a".into(), "%".into()), ("b".into(), "h".into())], if_exists: true })));
        let lock = |sql: &str| match parse(sql) { Some(Ok(UserStmt::Alter { password, lock, .. })) => (password, lock), x => panic!("{}: {:?}", sql, x) };
        assert_eq!(lock("ALTER USER a ACCOUNT LOCK"), (None, Some(true)));
        assert_eq!(lock("alter user if exists a account lock account unlock;"), (None, Some(false)));
        assert_eq!(lock("ALTER USER a IDENTIFIED BY 'x' ACCOUNT UNLOCK"), (Some("x".into()), Some(false)));
        assert!(matches!(parse("CREATE USER a IDENTIFIED BY 'x' ACCOUNT LOCK"), Some(Ok(UserStmt::Create { lock: true, .. }))));
        assert!(matches!(parse("ALTER USER a ACCOUNT LOCKED"), Some(Err(_))) && matches!(parse("ALTER USER a ACCOUNT LOCK x"), Some(Err(_))));
        assert_eq!(parse("SET PASSWORD = 'z'"), Some(Ok(UserStmt::SetPassword { user: None, password: "z".into() })));
        assert!(matches!(parse("CREATE USER a IDENTIFIED BY 'x' PASSWORD EXPIRE"), Some(Err(_))));
        // A password stands in quotes, and an error does not repeat it.
        for sql in ["CREATE USER a IDENTIFIED BY pw1", "CREATE USER a IDENTIFIED BY `pw1`", "ALTER USER a IDENTIFIED WITH mysql_native_password BY pw1", "SET PASSWORD = pw1", "SET PASSWORD FOR a = `pw1`"] {
            assert!(matches!(parse(sql), Some(Err(e)) if e.contains("takes the password in quotes") && !e.contains("pw1")), "{}", sql);
        }
        assert!(matches!(parse("SET PASSWORD = \"pw1\""), Some(Ok(UserStmt::SetPassword { user: None, password })) if password == "pw1"));
        assert!(matches!(parse("CREATE USER a IDENTIFIED WITH auth_socket"), Some(Err(_))));
        assert!(matches!(parse("ALTER USER a IDENTIFIED WITH auth_socket BY 'x'"), Some(Err(_))));
        assert!(matches!(parse("ALTER USER a IDENTIFIED WITH mysql_native_password BY 'x'"), Some(Ok(UserStmt::Alter { .. }))));
        assert_eq!(parse("CREATE TABLE t (a INT)"), None);
        assert_eq!(
            parse_grant("GRANT SELECT, insert ON app.* TO 'bob'@'%', carol WITH GRANT OPTION"),
            Some(Ok(UserStmt::Grant { all: false, privs: vec!["SELECT".into(), "INSERT".into(), "GRANT OPTION".into()], cols: vec![], db: Some("app".into()), tbl: "*".into(), users: vec![("bob".into(), "%".into()), ("carol".into(), "%".into())] }))
        );
        assert!(matches!(parse_grant("GRANT ALL PRIVILEGES ON *.* TO a"), Some(Ok(UserStmt::Grant { ref privs, .. })) if privs.len() == PRIVS.len() - 1));
        assert!(matches!(parse_grant("GRANT CREATE USER ON app.* TO a"), Some(Err(_))));
        for (sql, want) in [("GRANT CREATE USER ON *.* TO a", &["CREATE USER"][..]), ("GRANT CREATE TEMPORARY TABLES, CREATE ON app.* TO a", &["CREATE TEMPORARY TABLES", "CREATE"])] {
            assert!(matches!(parse_grant(sql), Some(Ok(UserStmt::Grant { ref privs, .. })) if privs == want), "{}", sql);
        }
        assert!(matches!(parse_grant("GRANT CREATE TEMPORARY TABLES ON app.t TO a"), Some(Err(e)) if e.starts_with("Illegal GRANT/REVOKE")));
        assert!(matches!(parse_grant("GRANT ALL ON app.t TO a"), Some(Ok(UserStmt::Grant { ref privs, .. })) if privs.len() == PRIVS.len() - 7 && !privs.iter().any(|p| nadb_sql::acl::ROUTINE.contains(&p.as_str()))));
        for sql in ["GRANT ALL PRIVILEGES ON d.* TO x", "REVOKE ALL ON d.* FROM x"] {
            let Some(Ok(UserStmt::Grant { privs, .. } | UserStmt::Revoke { privs, .. })) = parse_grant(sql) else { panic!("{}", sql) };
            assert!(!privs.iter().any(|x| x == "CREATE USER") && privs.len() == PRIVS.len() - 3, "{}", sql);
        }
        assert!(matches!(parse_grant("GRANT SELECT (c), INSERT, SELECT (`d e`, f) ON t TO a"), Some(Ok(UserStmt::Grant { privs, cols, .. })) if privs == ["INSERT"] && cols == [("SELECT".to_string(), vec!["c".to_string(), "d e".into(), "f".into()])]));
        for sql in ["GRANT DELETE (c) ON t TO a", "GRANT ALL (c) ON t TO a", "GRANT SELECT () ON t TO a", "GRANT SELECT (c ON t TO a", "GRANT SELECT (c) ON d.* TO a", "GRANT SELECT (c) ON *.* TO a"] {
            assert!(matches!(parse_grant(sql), Some(Err(_))), "{}", sql);
        }
        // (EVENT is not there yet; those of procedures are never of a table.)
        for sql in ["GRANT EVENT ON *.* TO a", "GRANT EXECUTE ON d.t TO a", "GRANT CREATE ROUTINE ON d.t TO a", "GRANT EXECUTE ON PROCEDURE d.p TO a", "GRANT FILE ON d.* TO a", "GRANT FILE ON d.t TO a"] {
            assert!(matches!(parse_grant(sql), Some(Err(_))), "{}", sql);
        }
        for (sql, what) in [("GRANT EXECUTE ON *.* TO a", "EXECUTE"), ("GRANT FILE ON *.* TO a", "FILE"), ("REVOKE FILE ON *.* FROM a", "FILE"), ("GRANT CREATE ROUTINE ON d.* TO a", "CREATE ROUTINE"), ("REVOKE ALTER ROUTINE ON d.* FROM a", "ALTER ROUTINE")] {
            assert!(matches!(parse_grant(sql), Some(Ok(UserStmt::Grant { privs, .. } | UserStmt::Revoke { privs, .. })) if privs == [what]), "{}", sql);
        }
        assert!(matches!(parse_grant("REVOKE ALL PRIVILEGES, GRANT OPTION FROM a"), Some(Ok(UserStmt::Revoke { .. }))));
        for sql in ["REVOKE SELECT, GRANT OPTION FROM a", "REVOKE USAGE, GRANT OPTION FROM a", "REVOKE GRANT OPTION FROM a", "REVOKE ALL FROM a", "REVOKE ALL PRIVILEGES FROM a", "GRANT USAGE (c) ON t TO a"] {
            assert!(matches!(parse_grant(sql), Some(Err(_))), "{}", sql);
        }
        // No right: nothing is added, nothing is taken.
        for (sql, want) in [("GRANT USAGE ON *.* TO a", &[][..]), ("REVOKE USAGE ON d.* FROM a", &[]), ("GRANT USAGE, INSERT ON d.* TO a", &["INSERT"]), ("GRANT USAGE ON *.* TO a WITH GRANT OPTION", &["GRANT OPTION"])] {
            assert!(matches!(parse_grant(sql), Some(Ok(UserStmt::Grant { ref privs, .. } | UserStmt::Revoke { ref privs, .. })) if privs == want), "{}", sql);
        }
        assert_eq!(parse_grant("SHOW GRANTS FOR 'a'@'%'"), Some(Ok(UserStmt::ShowGrants(Some(("a".into(), "%".into())), vec![]))));
        assert_eq!(parse_grant("SHOW TABLES"), None);
        assert!(matches!(parse_grant("GRANT SELECT ON app.t TO bob"), Some(Ok(UserStmt::Grant { db: Some(ref d), ref tbl, .. })) if d == "app" && tbl == "t"));
        assert!(matches!(parse_grant("GRANT SELECT ON `archive.users` TO bob"), Some(Ok(UserStmt::Grant { db: None, ref tbl, .. })) if tbl == "archive.users"));
        assert!(matches!(parse_grant("GRANT SELECT ON `archive`.`users` TO bob"), Some(Ok(UserStmt::Grant { db: Some(ref d), ref tbl, .. })) if d == "archive" && tbl == "users"));
        assert!(matches!(parse_grant("GRANT SELECT ON `my.db`.`t` TO bob"), Some(Ok(UserStmt::Grant { db: Some(ref d), .. })) if d == "my.db"));
        assert!(matches!(parse_grant("GRANT SELECT ON t TO bob"), Some(Ok(UserStmt::Grant { db: None, ref tbl, .. })) if tbl == "t"));
        assert_eq!(parse("SET autocommit = 0"), None);
    }

    #[test]
    fn role_statements() {
        let w = |u: &str| (u.to_string(), "%".to_string());
        let ok = |sql: &str| parse(sql).or_else(|| parse_grant(sql)).unwrap_or_else(|| panic!("not read: {}", sql)).unwrap_or_else(|e| panic!("{}: {}", sql, e));
        assert_eq!(ok("CREATE ROLE a, 'b'@'%'"), UserStmt::CreateRole { roles: vec![w("a"), w("b")], if_not_exists: false });
        assert_eq!(ok("DROP ROLE IF EXISTS a;"), UserStmt::DropRole { roles: vec![w("a")], if_exists: true });
        assert_eq!(ok("GRANT a, 'b' TO c, d WITH ADMIN OPTION"), UserStmt::GrantRoles { roles: vec![w("a"), w("b")], users: vec![w("c"), w("d")], admin: true });
        assert_eq!(ok("REVOKE a FROM c"), UserStmt::RevokeRoles { roles: vec![w("a")], users: vec![w("c")] });
        // (A role may be called as a privilege is, in quotes.)
        assert_eq!(ok("GRANT 'select' TO c"), UserStmt::GrantRoles { roles: vec![w("select")], users: vec![w("c")], admin: false });
        for (sql, r) in [("DEFAULT", Roles::Default), ("NONE", Roles::None), ("ALL", Roles::All), ("ALL EXCEPT a", Roles::AllBut(vec![w("a")])), ("a, b", Roles::These(vec![w("a"), w("b")]))] {
            assert_eq!(ok(&format!("SET ROLE {}", sql)), UserStmt::SetRole(r));
        }
        assert_eq!(ok("SET DEFAULT ROLE a TO b"), UserStmt::SetDefaultRole { roles: Roles::These(vec![w("a")]), users: vec![w("b")] });
        assert_eq!(ok("ALTER USER b DEFAULT ROLE ALL"), UserStmt::SetDefaultRole { roles: Roles::All, users: vec![w("b")] });
        assert_eq!(ok("SHOW GRANTS FOR b USING a"), UserStmt::ShowGrants(Some(w("b")), vec![w("a")]));
        assert_eq!(ok("SET GLOBAL activate_all_roles_on_login = ON"), UserStmt::SetGlobal { name: nadb_sql::acl::ACTIVATE_ALL, value: "1".into() });
        assert_eq!(ok("SET @@GLOBAL.mandatory_roles = 'a,`b`@`%`'"), UserStmt::SetGlobal { name: nadb_sql::acl::MANDATORY, value: "a,`b`@`%`".into() });
        for sql in ["CREATE ROLE", "SET ROLE", "SET ROLE a b", "SET DEFAULT ROLE a", "GRANT a TO", "GRANT a TO b WITH GRANT OPTION", "SET GLOBAL activate_all_roles_on_login = 7", "SET GLOBAL mandatory_roles = 'a b'"] {
            assert!(matches!(parse(sql).or_else(|| parse_grant(sql)), Some(Err(_))), "{}", sql);
        }
        for sql in ["SET GLOBAL max_connections = 5", "SET NAMES utf8mb4", "SET @role = 1"] {
            assert_eq!(parse(sql), None);
        }
    }
}
