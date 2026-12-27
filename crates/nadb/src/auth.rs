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
            match p.name() {
                Some(pw) => pw,
                None => return Some(Err("CREATE USER: expected a password".into())),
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
        let Some(password) = p.name() else { return Some(Err("ALTER USER: expected a password".into())) };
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
        let Some(password) = p.name() else { return Some(Err("SET PASSWORD: expected a password".into())) };
        if !p.end() {
            return Some(Err("SET PASSWORD: unexpected text".into()));
        }
        return Some(Ok(UserStmt::SetPassword { user, password }));
    }
    None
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
        assert!(matches!(parse("CREATE USER a IDENTIFIED WITH auth_socket"), Some(Err(_))));
        assert!(matches!(parse("ALTER USER a IDENTIFIED WITH auth_socket BY 'x'"), Some(Err(_))));
        assert!(matches!(parse("ALTER USER a IDENTIFIED WITH mysql_native_password BY 'x'"), Some(Ok(UserStmt::Alter { .. }))));
        assert_eq!(parse("CREATE TABLE t (a INT)"), None);
        assert_eq!(parse("SET autocommit = 0"), None);
    }
}
