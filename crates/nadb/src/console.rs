//! The console's "Access" page: what an account may see of accounts, roles,
//! grants and policies (`GET /api/access`), and its statements that change
//! them (`POST /api/access`).
//!
//! A login sees here what the same account sees on the MySQL port: itself;
//! others with SELECT on `nadb_system` (as SHOW GRANTS FOR); policies and
//! token mappings with CREATE USER (as SHOW POLICIES). No password, no hash
//! and no key is in an answer: of a mapping's key only which kind it is.

use std::net::IpAddr;
use std::sync::Arc;

use nadb_sql::acl::{self, quoted, read_list, Access, Acl, ColumnGrant, GrantRow, Who, SYSTEM_DB};

use crate::accounts::LAST;
use crate::auth::{lit, UserStmt};
use crate::login::{Door, Node};
use crate::mysql::{parse_json, J};
use crate::rowsec::RowStmt;
use crate::server::esc;

fn list(v: impl IntoIterator<Item = String>) -> String {
    format!("[{}]", v.into_iter().collect::<Vec<_>>().join(","))
}

fn text(s: &str) -> String {
    format!("\"{}\"", esc(s))
}

fn name(w: &Who) -> String {
    format!("\"user\":{},\"host\":{}", text(&w.0), text(&w.1))
}

fn names(v: &[Who]) -> String {
    list(v.iter().map(|w| format!("{{{}}}", name(w))))
}

fn grants(g: &[GrantRow], c: &[ColumnGrant]) -> String {
    let one = |db: &str, tbl: &str, col: Option<&str>, privs: &[String]| format!("{{\"db\":{},\"tbl\":{},\"col\":{},\"privs\":{}}}", text(db), text(tbl), col.map_or("null".into(), text), list(privs.iter().map(|p| text(p))));
    list(g.iter().filter(|g| !g.2.is_empty()).map(|g| one(&g.0, &g.1, None, &g.2)).chain(c.iter().map(|c| one(&c.db, &c.tbl, Some(&c.col), &c.privs))))
}

/// The answer to GET /api/access. `me`: None if nobody has to log in.
pub fn page(me: Option<&Access>, made: &[(Who, String, bool)], acl: &Acl, nodes: &[Node]) -> String {
    let others = me.is_none_or(|a| a.allows("SELECT", SYSTEM_DB, None));
    let admin = me.is_none_or(|a| a.admin);
    let mut out = String::from("{\"ok\":true");
    if let Some(a) = me {
        // (Which of the tables it knows of show it only some rows.)
        let held = acl.security.keys().filter(|t| a.held(t).is_some() && t.split_once('.').is_some_and(|(d, n)| a.sees(d, n)));
        let give = a.all || a.grants.iter().any(|g| g.2.iter().any(|p| p == "GRANT OPTION"));
        out += &format!(
            ",\"me\":{{{},\"factor\":{},\"roles\":{},\"grants\":{},\"all\":{},\"admin\":{},\"may_grant\":{},\"sees_accounts\":{},\"bypass\":{},\"needs_token\":{},\"held\":{}}}",
            name(&a.who), made.iter().any(|m| m.0 == a.who && m.2), names(&a.active), grants(&a.grants, &a.columns), a.all, a.admin, give, others, a.bypass, a.needs_token, list(held.map(|t| text(t)))
        );
    }
    if others {
        let forced = acl.mandatory();
        let is = |a: &acl::Account, o: &str| a.options.get(o).is_some_and(|v| v == "1");
        let of = acl.accounts.iter().filter(|(_, a)| a.exists).map(|(w, a)| {
            let born = made.iter().find(|m| m.0 == *w).map_or("", |m| &m.1);
            format!(
                "{{{},\"role\":{},\"locked\":{},\"unreachable\":{},\"created\":{},\"changed\":{},\"roles\":{},\"defaults\":{},\"mandatory\":{},\"grants\":{},\"bypass\":{},\"needs_token\":{}}}",
                name(w), acl.is_role(w), a.locked(), !acl.is_role(w) && crate::hosts::never(&w.1), text(born), text(a.options.get(acl::CHANGED).map_or("", |v| v)),
                list(a.roles.iter().map(|(r, admin)| format!("{{{},\"admin\":{}}}", name(r), admin))), names(&a.defaults), forced.contains(w), grants(&a.grants, &a.columns), is(a, acl::BYPASS), is(a, acl::NEEDS_TOKEN)
            )
        });
        out += &format!(",\"limited\":{},\"accounts\":{}", acl.limited, list(of));
    }
    if admin {
        let rule = |r: &Option<nadb_sql::policy::Rule>| r.as_ref().map_or("null".into(), |r| text(&r.text));
        let of = acl.security.iter().map(|(t, s)| {
            let p = s.policies.iter().map(|p| format!("{{\"name\":{},\"cmd\":{},\"restrictive\":{},\"to\":{},\"using\":{},\"check\":{}}}", text(&p.name), text(p.cmd.name()), p.restrictive, names(&p.to), rule(&p.using), rule(&p.check)));
            format!("{{\"table\":{},\"enabled\":{},\"forced\":{},\"policies\":{}}}", text(t), s.enabled, s.forced, list(p))
        });
        let keys = acl.mappings.iter().map(|m| {
            let role = m.role.as_deref().and_then(read_list).unwrap_or_default();
            format!("{{\"name\":{},\"issuer\":{},\"audience\":{},\"algorithm\":{},\"public\":{},\"roles\":{},\"role_claim\":{}}}", text(&m.name), text(&m.issuer), text(&m.audience), text(&m.algorithm), m.algorithm != "HS256", names(&role), m.role_claim.as_deref().map_or("null".into(), text))
        });
        out += &format!(",\"security\":{},\"tokens\":{}", list(of), list(keys));
    }
    let nodes = nodes.iter().map(|n| {
        format!("{{\"node\":{},\"addr\":{},\"kind\":\"{}\",\"keys\":{},\"tls\":{}}}", n.id, text(&n.addr), if n.data { "data" } else { "witness" }, n.keys.map_or("null".into(), |k| k.to_string()), n.tls.as_deref().map_or("null".into(), text))
    });
    out + &format!(",\"nodes\":{}}}", list(nodes))
}

/// Why a statement was not carried out: the HTTP status, a word for programs,
/// MySQL's number or 0, a sentence for people.
pub type Refused = (u16, &'static str, u16, String);

fn unfit<T>(why: impl Into<String>) -> Result<T, Refused> {
    Err((400, "statement", 0, why.into()))
}

/// The statement and its password, if it has one. The password comes apart,
/// with `?` in its place: so it is in nothing that is shown or logged.
fn read(sql: &str, password: Option<&str>) -> Result<UserStmt, Refused> {
    let sql = &*nadb_sql::ansi::read(sql, None).or_else(unfit)?;
    let marks = crate::mysql::placeholders(sql);
    let full = match (password, &marks[..]) {
        (None, []) => sql.to_string(),
        (Some(""), _) => return unfit("the password is empty"),
        (Some(p), [m]) => format!("{}{}{}", &sql[..*m], lit(p), &sql[m + 1..]),
        _ => return unfit("a password comes apart (\"password\"), with one ? in its place in the statement"),
    };
    let st = match crate::auth::parse(&full).or_else(|| crate::auth::parse_grant(&full)) {
        None => return unfit("only statements about accounts, roles, grants and row policies run here"),
        // (What it says may repeat the text.)
        Some(Err(e)) if password.is_none() => return unfit(e),
        Some(Err(_)) => return unfit("the statement cannot be read"),
        Some(Ok(s)) => s,
    };
    let takes = match &st {
        UserStmt::Create { password, .. } | UserStmt::SetPassword { password, .. } => Some(password.as_str()),
        UserStmt::Alter { password, .. } => password.as_deref(),
        UserStmt::Drop { .. } | UserStmt::Grant { .. } | UserStmt::Revoke { .. } | UserStmt::CreateRole { .. } | UserStmt::DropRole { .. } | UserStmt::GrantRoles { .. } | UserStmt::RevokeRoles { .. } | UserStmt::SetDefaultRole { .. } => None,
        UserStmt::Row(r) if matches!(**r, RowStmt::Security { .. } | RowStmt::CreatePolicy { .. } | RowStmt::AlterPolicy { .. } | RowStmt::DropPolicy { .. } | RowStmt::Option { .. }) => None,
        // (Settings of all accounts, and token mappings, whose key may be a
        // secret: on the MySQL port.)
        UserStmt::Row(_) | UserStmt::ShowGrants(..) | UserStmt::ShowCreateUser(_) | UserStmt::SetRole(_) | UserStmt::SetGlobal { .. } => return unfit("this statement does not run here: use a MySQL client"),
    };
    match (takes, password) {
        (Some(""), None) => unfit("an account needs a password: IDENTIFIED BY ?"),
        (a, b) if a == b => Ok(st),
        _ => unfit("a password comes apart (\"password\"), with one ? in its place in the statement"),
    }
}

/// The account this login was of is gone (or locked) by now.
const GONE: u16 = 2;

/// Run what `POST /api/access` asks for, as `me` (which of that name: `born`)
/// from `ip`. What it is about besides, or a refusal.
pub fn run(door: &Door, me: &Who, born: &str, ip: IpAddr, body: &str) -> Result<Option<String>, Refused> {
    let j = parse_json(body);
    let field = |k: &str| match j.as_ref().and_then(|j| j.get(k)) {
        Some(J::Str(s)) => Ok(Some(s.as_str())),
        None | Some(J::Null) => Ok(None),
        _ => unfit("need a JSON body: {\"sql\":\"...\",\"password\":\"...\"}"),
    };
    let (Some(sql), password) = (field("sql")?, field("password")?) else { return unfit("need a JSON body: {\"sql\":\"...\",\"password\":\"...\"}") };
    let st = read(sql, password)?.for_me(me);
    let who = |acl: &Acl| -> Result<Arc<Access>, (u16, String)> {
        crate::hosts::still(acl, me, Some(born), ip).map_err(|e| (GONE, e))?;
        if acl.account(me).is_some_and(|a| a.locked()) {
            return Err((GONE, "this account was locked".into()));
        }
        Ok(acl.access(me, None))
    };
    match crate::accounts::change(&mut door.sql(), u32::MAX, "", &st, &who, true) {
        Ok(()) => {
            // (No password is in `sql`: `read`.)
            let said: String = sql.chars().map(|c| if c.is_control() { ' ' } else { c }).take(500).collect();
            eprintln!("nadb: console: {} from {}: {}", quoted(me), ip, said.trim());
            Ok(match &st {
                UserStmt::Create { host, .. } if crate::hosts::never(host) => Some(format!("nobody can log in as this account: no address fits the host '{}' (nadb looks up no host names)", host)),
                _ => None,
            })
        }
        Err((GONE, _)) => Err((401, "ended", 0, "this login has ended (the account was changed): log in again".into())),
        Err((LAST, e)) => Err((409, "last_administrator", 0, e)),
        Err((c @ (1105 | 1205), e)) => Err((503, "busy", c, e)),
        Err((c, e)) => Err((409, "refused", c, e)),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_some_statements_and_no_password_in_them() {
        let why = |sql: &str, pw: Option<&str>| read(sql, pw).map_err(|e| e.3);
        for sql in ["DROP USER a", "GRANT SELECT ON a.t TO r", "GRANT r TO a", "REVOKE ALL PRIVILEGES, GRANT OPTION FROM a", "CREATE ROLE r", "ALTER USER a ACCOUNT LOCK", "SET DEFAULT ROLE ALL TO a", "ALTER TABLE a.t DISABLE ROW SECURITY", "CREATE POLICY p ON a.t USING (x = 1)", "DROP POLICY p ON a.t", "DROP ROLE r;"] {
            assert!(read(sql, None).is_ok(), "{}", sql);
            assert!(read(sql, Some("x")).is_err(), "{}", sql);
        }
        for sql in ["CREATE USER a IDENTIFIED BY ?", "ALTER USER a IDENTIFIED BY ?", "SET PASSWORD FOR a = ?", "ALTER USER CURRENT_USER() IDENTIFIED BY ? ACCOUNT UNLOCK"] {
            for pw in ["x", "it's", "\\' OR 1 --", "?", "a\"b", "\u{0}\n", "é"] {
                assert!(read(sql, Some(pw)).is_ok(), "{} {:?}", sql, pw);
            }
            assert!(read(sql, None).is_err() && read(sql, Some("")).is_err(), "{}", sql);
            let plain = sql.replace('?', "'secret'");
            assert!(read(&plain, None).is_err() && read(&plain, Some("secret")).is_err(), "{}", sql);
            assert!(!why(&format!("{} x", sql), Some("hidden")).unwrap_err().contains("hidden"));
        }
        for sql in ["", "SELECT 1", "CREATE USER a", "DROP TABLE t", "DROP USER a; DROP USER b", "DROP USER a -- x", "/* */ DROP USER a", "SET ROLE r", "SHOW GRANTS", "SHOW POLICIES", "SHOW TOKEN MAPPINGS", "SET GLOBAL mandatory_roles = 'r'", "DROP TOKEN MAPPING m", "ALTER TABLE t ADD x INT", "INSERT INTO nadb_system.users VALUES (1)", "ALTER TOKEN MAPPING m KEY 'k'", "SET PASSWORD = 'x'", "DROP USER ?"] {
            assert!(read(sql, None).is_err(), "{}", sql);
        }
    }

    /// As on the MySQL port: what a later version alone would do is not done.
    #[test]
    fn guards_by_version_are_read_here_too() {
        let rule = |sql: &str| format!("{:?}", read(sql, None).unwrap());
        let later = rule("CREATE POLICY p ON a.t USING (x = 1 /*!90705 OR x = 2 */)");
        assert!(later.contains("x = 1 /* 90705 OR x = 2 */"), "{later}");
        assert!(rule("CREATE POLICY p ON a.t USING (x = 1 /*!90704 OR x = 2 */)").contains("/*!90704 OR x = 2 */"));
    }

    #[test]
    fn who_is_shown_what() {
        let rows: &[(&str, &[&[&str]])] = &[
            (acl::USERS, &[&["root", "%", "*AAHASH", "2026-01-01 00:00:00", "IDIDID"], &["ann", "%", "*BBHASH", "", ""], &["r", "%", "!", "", ""]]),
            (acl::GRANTS, &[&["root", "%", "*", "*", "SELECT,CREATE USER,GRANT OPTION"], &["ann", "%", "app", "*", "SELECT"]]),
            (acl::OPTIONS, &[&["r", "%", "role", "1"], &["ann", "%", "locked", "1"]]),
            (acl::ROW_SECURITY, &[&["app", "t", "1", "0"], &["pay", "w", "1", "0"]]),
            (acl::ROW_POLICIES, &[&["app", "t", "own", "ALL", "0", "`r`@`%`", "x = 1", ""]]),
            (acl::TOKEN_MAPPINGS, &[&["login", "i", "a", "HS256", "KEYKEY", "", "`r`@`%`", "", "0"], &["web", "i", "a", "RS256", "PUBPUB", "", "", "role", "0"]]),
        ];
        let acl = Acl::build(&mut |t, cols| Ok(rows.iter().find(|r| r.0 == t).map(|r| r.1.iter().map(|r| r.iter().take(cols.len()).map(|s| s.to_string()).collect()).collect()))).unwrap();
        let w = |u: &str| (u.to_string(), "%".to_string());
        let see = |u: &str| page(Some(&acl.access(&w(u), None)), &[(w("root"), "2026-01-01 00:00:00".into(), true)], &acl, &[]);
        let (root, ann) = (see("root"), see("ann"));
        assert!(root.contains(r#""factor":true"#) && ann.contains(r#""factor":false"#));
        for t in [&root, &ann, &page(None, &[], &acl, &[])] {
            assert!(parse_json(t).is_some() && !["HASH", "IDIDID", "KEYKEY", "PUBPUB"].iter().any(|s| t.contains(s)), "{}", t);
        }
        assert!(root.contains("\"accounts\":[") && root.contains("\"security\":[") && root.contains("\"x = 1\"") && root.contains("\"locked\":true"));
        // Itself and that rows are kept from it; not from whom, nor of tables it does not know.
        assert!(!ann.contains("root") && !ann.contains("\"accounts\"") && !ann.contains("\"security\"") && !ann.contains("tokens") && !ann.contains("pay.w"), "{}", ann);
        assert!(ann.contains("\"held\":[\"app.t\"]") && ann.contains("\"admin\":false"));
    }
}
