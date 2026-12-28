//! MySQL accounts for the MySQL port (doc 06, first step: who may connect).
//!
//! Accounts live in the table `nadb_system.users`, replicated like any
//! other. Passwords are kept as MySQL keeps them for mysql_native_password,
//! `*` + hex(SHA1(SHA1(password))), computed on the protocol thread: the
//! password itself never reaches the log. With no account defined the port
//! is open, as before (the bootstrap: create the first account, then every
//! connection must log in).

pub const SYSTEM_DB: &str = "nadb_system";
pub const CREATE_USERS: &str = "CREATE TABLE IF NOT EXISTS users (user VARCHAR(80) COLLATE utf8mb4_bin NOT NULL, host VARCHAR(255) COLLATE utf8mb4_bin NOT NULL DEFAULT '%', plugin VARCHAR(64) NOT NULL DEFAULT 'mysql_native_password', auth_string VARCHAR(64) NOT NULL DEFAULT '', created DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY (user, host))";

/// Grants (doc 06 step 2): one row per account and level; db and tbl are
/// '*' for "every". Privileges are kept as a comma list of PRIVS names.
pub const CREATE_GRANTS: &str = "CREATE TABLE IF NOT EXISTS grants (user VARCHAR(80) COLLATE utf8mb4_bin NOT NULL, host VARCHAR(255) COLLATE utf8mb4_bin NOT NULL, db VARCHAR(64) COLLATE utf8mb4_bin NOT NULL, tbl VARCHAR(64) COLLATE utf8mb4_bin NOT NULL, privs VARCHAR(512) NOT NULL, PRIMARY KEY (user, host, db, tbl))";

/// The privileges nadb checks. ALL [PRIVILEGES] = every one but GRANT OPTION.
pub const PRIVS: &[&str] = &["SELECT", "INSERT", "UPDATE", "DELETE", "CREATE", "DROP", "ALTER", "INDEX", "REFERENCES", "CREATE USER", "GRANT OPTION"];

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

/// mysql_native_password: the client sends SHA1(pw) XOR SHA1(scramble +
/// SHA1(SHA1(pw))). Knowing SHA1(SHA1(pw)), recover SHA1(pw) and hash it.
pub fn verify(scramble: &[u8], response: &[u8], stored: &str) -> bool {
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

/// The client's side, for tests.
#[cfg(test)]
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
    Create { user: String, host: String, password: String, if_not_exists: bool },
    Alter { user: String, host: String, password: String, if_exists: bool },
    Drop { users: Vec<(String, String)>, if_exists: bool },
    /// SET PASSWORD [FOR user] = 'pw'; None = the connected user.
    SetPassword { user: Option<(String, String)>, password: String },
    /// GRANT privs ON level TO accounts [WITH GRANT OPTION]. `db`/`tbl`
    /// None = the session's database / '*'.
    Grant { privs: Vec<String>, db: Option<String>, tbl: String, users: Vec<(String, String)> },
    Revoke { privs: Vec<String>, db: Option<String>, tbl: String, users: Vec<(String, String)> },
    /// SHOW GRANTS [FOR account]; None = the connected user.
    ShowGrants(Option<(String, String)>),
}

struct Scan<'a> {
    s: &'a [u8],
    i: usize,
}

impl Scan<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn kw(&mut self, w: &str) -> bool {
        self.ws();
        let end = self.i + w.len();
        if end <= self.s.len() && self.s[self.i..end].eq_ignore_ascii_case(w.as_bytes()) && self.s.get(end).is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_')) {
            self.i = end;
            true
        } else {
            false
        }
    }
    fn sym(&mut self, c: u8) -> bool {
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
    fn text(&mut self) -> Option<String> {
        self.ws();
        matches!(self.s.get(self.i), Some(b'\'' | b'"')).then(|| self.name()).flatten()
    }
    /// A database or table name: quoted, or a bare word that stops at '.'.
    fn ident(&mut self) -> Option<String> {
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
    fn account(&mut self) -> Option<(String, String)> {
        let u = self.name()?;
        let h = if self.sym(b'@') { self.name()? } else { "%".into() };
        Some((u, h))
    }
    fn end(&mut self) -> bool {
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

/// None when `sql` is not an account statement; Some(Err) when it is one
/// nadb does not run (or cannot read).
pub fn parse(sql: &str) -> Option<Result<UserStmt, String>> {
    let mut p = Scan { s: sql.as_bytes(), i: 0 };
    let unsupported = |what: &str| Some(Err(format!("nadb does not run {} yet", what)));
    if p.kw("CREATE") {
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
        if !p.end() {
            return unsupported("CREATE USER options (several accounts, REQUIRE, WITH, PASSWORD EXPIRE...)");
        }
        return Some(Ok(UserStmt::Create { user, host, password, if_not_exists }));
    }
    if p.kw("ALTER") {
        if !p.kw("USER") {
            return None;
        }
        let if_exists = p.kw("IF") && p.kw("EXISTS");
        let Some((user, host)) = p.account() else { return Some(Err("ALTER USER: expected an account name".into())) };
        if !p.kw("IDENTIFIED") {
            return unsupported("ALTER USER other than IDENTIFIED BY");
        }
        // Review of 431126e: the plugin name was read and ignored here.
        if let Err(e) = plugin_ok(&mut p) {
            return Some(Err(e));
        }
        if !p.kw("BY") {
            return unsupported("ALTER USER other than IDENTIFIED BY");
        }
        let Some(password) = p.text() else { return Some(Err("You have an error in your SQL syntax: ALTER USER takes the password in quotes".into())) };
        if !p.end() {
            return unsupported("ALTER USER options");
        }
        return Some(Ok(UserStmt::Alter { user, host, password, if_exists }));
    }
    if p.kw("DROP") {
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
    if p.kw("SET") && p.kw("PASSWORD") {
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

/// `SELECT, INSERT, ALL PRIVILEGES, GRANT OPTION ...` up to ON / FROM.
/// Also says whether CREATE USER was named itself (rather than through
/// ALL, which below the global level leaves it out, as MySQL).
fn priv_list(p: &mut Scan) -> Result<(Vec<String>, bool), String> {
    let mut out = Vec::new();
    let mut named_cu = false;
    loop {
        let mut found = None;
        if p.kw("ALL") {
            p.kw("PRIVILEGES");
            found = Some(PRIVS.iter().filter(|x| **x != "GRANT OPTION").map(|x| x.to_string()).collect::<Vec<_>>());
        } else {
            for name in PRIVS {
                let at = p.i;
                if name.split(' ').all(|w| p.kw(w)) {
                    named_cu |= *name == "CREATE USER";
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
        if p.sym(b'(') {
            return Err("column privileges are not supported yet".into());
        }
        for x in f {
            if !out.contains(&x) {
                out.push(x);
            }
        }
        if !p.sym(b',') {
            return Ok((out, named_cu));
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

fn accounts(p: &mut Scan) -> Option<Vec<(String, String)>> {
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
        if !p.end() {
            return Some(Err("SHOW GRANTS: unexpected text".into()));
        }
        return Some(Ok(UserStmt::ShowGrants(who)));
    }
    let grant = if p.kw("GRANT") {
        true
    } else if p.kw("REVOKE") {
        false
    } else {
        return None;
    };
    let (mut privs, named_cu) = match priv_list(&mut p) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    // REVOKE ALL PRIVILEGES, GRANT OPTION FROM u: every level.
    if !grant && !p.kw("ON") {
        if !p.kw("FROM") {
            return Some(Err("REVOKE: expected ON or FROM".into()));
        }
        let Some(users) = accounts(&mut p) else { return Some(Err("REVOKE: expected an account".into())) };
        if !p.end() {
            return Some(Err("REVOKE: unexpected text".into()));
        }
        return Some(Ok(UserStmt::Revoke { privs, db: Some("\u{0}all".into()), tbl: "*".into(), users }));
    }
    if grant && !p.kw("ON") {
        return Some(Err("nadb does not run GRANT of roles or PROXY yet".into()));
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
    if !(db.as_deref() == Some("*") && tbl == "*") && !named_cu {
        privs.retain(|x| x != "CREATE USER");
    }
    if privs.iter().any(|x| x == "CREATE USER") && !(db.as_deref() == Some("*") && tbl == "*") {
        return Some(Err("Illegal GRANT/REVOKE command: CREATE USER is a global privilege (ON *.*)".into()));
    }
    if db.as_deref() == Some("*") && tbl != "*" {
        return Some(Err("expected *.* (a table needs its database)".into()));
    }
    Some(Ok(if grant { UserStmt::Grant { privs, db, tbl, users } } else { UserStmt::Revoke { privs, db, tbl, users } }))
}

/// A grant row: (db, tbl, privileges).
pub type GrantRow = (String, String, Vec<String>);

/// Whether `rows` give `privilege` on db.tbl (tbl None = the database
/// itself, as CREATE checks it).
pub fn allows(rows: &[GrantRow], privilege: &str, db: &str, tbl: Option<&str>) -> bool {
    rows.iter().any(|(d, t, p)| (d == "*" || d == db) && (t == "*" || Some(t.as_str()) == tbl) && p.iter().any(|x| x == privilege))
}

/// The GRANT statements SHOW GRANTS answers for an account's rows.
pub fn show(user: &str, host: &str, rows: &[GrantRow]) -> Vec<String> {
    let q = |s: &str| if s == "*" { "*".to_string() } else { format!("`{}`", s.replace('`', "``")) };
    let mut out = Vec::new();
    if !rows.iter().any(|(d, t, _)| d == "*" && t == "*") {
        out.push(format!("GRANT USAGE ON *.* TO `{}`@`{}`", user, host));
    }
    for (d, t, p) in rows {
        let grant_opt = p.iter().any(|x| x == "GRANT OPTION");
        let rest: Vec<&str> = p.iter().map(|x| x.as_str()).filter(|x| *x != "GRANT OPTION").collect();
        let all = PRIVS.iter().filter(|x| **x != "GRANT OPTION" && (**x != "CREATE USER" || d == "*")).all(|x| rest.contains(x));
        let list = if all { "ALL PRIVILEGES".to_string() } else if rest.is_empty() { "USAGE".to_string() } else { rest.join(", ") };
        out.push(format!("GRANT {} ON {}.{} TO `{}`@`{}`{}", list, q(d), q(t), user, host, if grant_opt { " WITH GRANT OPTION" } else { "" }));
    }
    out
}

/// The rows of information_schema's USER_, SCHEMA_, TABLE_ and
/// COLUMN_PRIVILEGES for these accounts (None: may do everything).
pub fn privileges(of: &[(String, String, Option<Vec<GrantRow>>)]) -> Vec<(&'static str, Vec<Vec<nadb_sql::value::Value>>)> {
    use nadb_sql::value::Value;
    let (mut user, mut db, mut table) = (Vec::new(), Vec::new(), Vec::new());
    let every = vec![("*".to_string(), "*".to_string(), PRIVS.iter().map(|p| p.to_string()).collect())];
    for (u, h, rows) in of {
        let rows = rows.as_ref().unwrap_or(&every);
        let who = format!("'{}'@'{}'", u, h);
        let none = ("*".to_string(), "*".to_string(), Vec::new());
        let usage = (!rows.iter().any(|(d, t, _)| d == "*" && t == "*")).then_some(&none);
        for (d, t, p) in rows.iter().chain(usage) {
            let grantable = if p.iter().any(|x| x == "GRANT OPTION") { "YES" } else { "NO" };
            let mut list: Vec<&str> = PRIVS.iter().copied().filter(|x| *x != "GRANT OPTION" && p.iter().any(|y| y == x)).collect();
            if list.is_empty() {
                list.push("USAGE");
            }
            for x in list {
                let (to, mut row): (&mut Vec<Vec<Value>>, _) = match (d.as_str(), t.as_str()) {
                    ("*", _) => (&mut user, vec![who.as_str(), "def"]),
                    (d, "*") => (&mut db, vec![who.as_str(), "def", d]),
                    (d, t) => (&mut table, vec![who.as_str(), "def", d, t]),
                };
                row.extend([x, grantable]);
                to.push(row.into_iter().map(|v| Value::Text(v.into())).collect());
            }
        }
    }
    vec![("user_privileges", user), ("schema_privileges", db), ("table_privileges", table), ("column_privileges", Vec::new())]
}

/// A string literal for SQL sent to the cluster.
pub fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(parse("CREATE USER 'app'@'%' IDENTIFIED BY 'it''s'"), Some(Ok(UserStmt::Create { user: "app".into(), host: "%".into(), password: "it's".into(), if_not_exists: false })));
        assert_eq!(parse("create user if not exists app identified with mysql_native_password by \"p\\\"w\";"), Some(Ok(UserStmt::Create { user: "app".into(), host: "%".into(), password: "p\"w".into(), if_not_exists: true })));
        assert_eq!(parse("ALTER USER `app`@`10.%` IDENTIFIED BY 'n'"), Some(Ok(UserStmt::Alter { user: "app".into(), host: "10.%".into(), password: "n".into(), if_exists: false })));
        assert_eq!(parse("DROP USER IF EXISTS a, 'b'@'h'"), Some(Ok(UserStmt::Drop { users: vec![("a".into(), "%".into()), ("b".into(), "h".into())], if_exists: true })));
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
            Some(Ok(UserStmt::Grant { privs: vec!["SELECT".into(), "INSERT".into(), "GRANT OPTION".into()], db: Some("app".into()), tbl: "*".into(), users: vec![("bob".into(), "%".into()), ("carol".into(), "%".into())] }))
        );
        assert!(matches!(parse_grant("GRANT ALL PRIVILEGES ON *.* TO a"), Some(Ok(UserStmt::Grant { ref privs, .. })) if privs.len() == PRIVS.len() - 1));
        assert!(matches!(parse_grant("GRANT CREATE USER ON app.* TO a"), Some(Err(_))));
        for sql in ["GRANT ALL PRIVILEGES ON d.* TO x", "GRANT ALL ON d.t TO x", "REVOKE ALL ON d.* FROM x"] {
            let Some(Ok(UserStmt::Grant { privs, .. } | UserStmt::Revoke { privs, .. })) = parse_grant(sql) else { panic!("{}", sql) };
            assert!(!privs.iter().any(|x| x == "CREATE USER") && privs.len() == PRIVS.len() - 2, "{}", sql);
        }
        assert!(matches!(parse_grant("GRANT SELECT (c) ON t TO a"), Some(Err(_))));
        assert!(matches!(parse_grant("GRANT EXECUTE ON *.* TO a"), Some(Err(_))));
        assert!(matches!(parse_grant("REVOKE ALL PRIVILEGES, GRANT OPTION FROM a"), Some(Ok(UserStmt::Revoke { .. }))));
        assert_eq!(parse_grant("SHOW GRANTS FOR 'a'@'%'"), Some(Ok(UserStmt::ShowGrants(Some(("a".into(), "%".into()))))));
        assert_eq!(parse_grant("SHOW TABLES"), None);
        assert!(matches!(parse_grant("GRANT SELECT ON app.t TO bob"), Some(Ok(UserStmt::Grant { db: Some(ref d), ref tbl, .. })) if d == "app" && tbl == "t"));
        assert!(matches!(parse_grant("GRANT SELECT ON `my.db`.`t` TO bob"), Some(Ok(UserStmt::Grant { db: Some(ref d), .. })) if d == "my.db"));
        assert!(matches!(parse_grant("GRANT SELECT ON t TO bob"), Some(Ok(UserStmt::Grant { db: None, ref tbl, .. })) if tbl == "t"));
        let told = |of: &[(String, String, Option<Vec<GrantRow>>)]| privileges(of).into_iter().map(|(_, r)| r.into_iter().map(|r| r.into_iter().filter_map(|v| v.to_text()).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(", ")).collect::<Vec<_>>();
        assert_eq!(told(&[("a".into(), "%".into(), Some(vec![("app".into(), "*".into(), vec!["SELECT".into()]), ("x".into(), "t".into(), vec!["INSERT".into(), "GRANT OPTION".into()])]))]), ["'a'@'%' def USAGE NO", "'a'@'%' def app SELECT NO", "'a'@'%' def x t INSERT YES", ""]);
        assert_eq!(privileges(&[("r".into(), "%".into(), None)])[0].1.len(), PRIVS.len() - 1);
        let rows: Vec<GrantRow> = vec![("app".into(), "*".into(), vec!["SELECT".into()]), ("x".into(), "t".into(), vec!["INSERT".into()])];
        assert!(allows(&rows, "SELECT", "app", Some("any")) && !allows(&rows, "INSERT", "app", Some("any")));
        assert!(allows(&rows, "INSERT", "x", Some("t")) && !allows(&rows, "INSERT", "x", Some("u")) && !allows(&rows, "SELECT", "nadb_system", Some("users")));
        assert_eq!(parse("SET autocommit = 0"), None);
    }
}
