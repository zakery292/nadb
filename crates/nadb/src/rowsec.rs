//! Statements about row security and tokens (doc 06 section 3): read by hand
//! like those about accounts (auth.rs), carried out with them (accounts.rs).
//! And how a token comes with a statement: its hint, and SET.

use std::sync::Arc;

use nadb_sql::access::Denied;
use nadb_sql::acl::{self, read_list, role_list, Acl, Who};
use nadb_sql::catalog::TableDef;
use nadb_sql::lexer::{tokenize, Tok};
use nadb_sql::policy::{self, Cmd, Mapping, Policy, Rule, Security};

use crate::auth::{accounts, lit, Scan, UserStmt};
use crate::tokens::{keys, Token, ALGORITHMS, MAX_LEEWAY};

/// The tables they are kept in, with their CREATE TABLEs.
pub const TABLES: [(&str, &str); 3] = [
    (acl::ROW_SECURITY, policy::CREATE_ROW_SECURITY),
    (acl::ROW_POLICIES, policy::CREATE_ROW_POLICIES),
    (acl::TOKEN_MAPPINGS, policy::CREATE_TOKEN_MAPPINGS),
];

/// A table as written: its database, if named.
pub type Table = (Option<String>, String);

#[derive(Debug, PartialEq)]
pub enum RowStmt {
    /// ALTER TABLE t ENABLE | DISABLE | [NO] FORCE ROW SECURITY.
    Security { table: Table, enabled: Option<bool>, forced: Option<bool> },
    CreatePolicy { table: Table, policy: Policy },
    /// What is None stays as it is.
    AlterPolicy { table: Table, name: String, rename: Option<String>, to: Option<Vec<Who>>, using: Option<String>, check: Option<String> },
    DropPolicy { table: Table, name: String, if_exists: bool },
    ShowPolicies(Option<Table>),
    CreateMapping(Box<Mapping>),
    AlterMapping { name: String, key: String },
    DropMapping { name: String, if_exists: bool },
    ShowMappings,
    /// ALTER USER | ROLE ... (an option of acl.rs)
    Option { who: Who, name: &'static str, on: bool },
}

impl RowStmt {
    /// The accounts and roles it names.
    pub fn each_account(&mut self, f: &mut dyn FnMut(&mut Who)) {
        match self {
            RowStmt::CreatePolicy { policy, .. } => policy.to.iter_mut().for_each(f),
            RowStmt::AlterPolicy { to: Some(to), .. } => to.iter_mut().for_each(f),
            RowStmt::Option { who, .. } => f(who),
            _ => {}
        }
    }
    /// Only told, nothing changed.
    pub fn asks(&self) -> bool {
        matches!(self, RowStmt::ShowPolicies(_) | RowStmt::ShowMappings)
    }
    /// The table it is about.
    pub fn table(&self) -> Option<&Table> {
        match self {
            RowStmt::Security { table, .. } | RowStmt::CreatePolicy { table, .. } | RowStmt::AlterPolicy { table, .. } | RowStmt::DropPolicy { table, .. } => Some(table),
            RowStmt::ShowPolicies(t) => t.as_ref(),
            _ => None,
        }
    }
}

type P<T> = Result<T, String>;

fn bad<T>(what: &str) -> P<T> {
    Err(format!("You have an error in your SQL syntax: {}", what))
}

fn table(p: &mut Scan) -> P<Table> {
    let Some(a) = p.ident() else { return bad("a table's name was expected") };
    if p.sym(b'.') {
        return match p.ident() {
            Some(t) => Ok((Some(a), t)),
            None => bad("a table's name was expected"),
        };
    }
    Ok((None, a))
}

/// `( expression )`: what is between, as written.
fn brackets(p: &mut Scan) -> P<String> {
    p.ws();
    let rest = std::str::from_utf8(&p.s[p.i..]).unwrap_or("");
    let toks = tokenize(rest).map_err(|e| format!("You have an error in your SQL syntax: {}", e.msg))?;
    if !matches!(toks.first().map(|t| &t.tok), Some(Tok::Sym("("))) {
        return bad("a policy's expression stands in brackets");
    }
    let mut depth = 0;
    for t in &toks {
        match &t.tok {
            Tok::Sym("(") => depth += 1,
            Tok::Sym(")") => {
                depth -= 1;
                if depth == 0 {
                    p.i += t.end;
                    return Ok(rest[toks[0].end..t.start].trim().to_string());
                }
            }
            _ => {}
        }
    }
    bad("a bracket is not closed")
}

fn roles_to(p: &mut Scan) -> P<Vec<Who>> {
    if p.kw("PUBLIC") {
        return Ok(Vec::new());
    }
    accounts(p).map_or_else(|| bad("TO takes roles, accounts or PUBLIC"), Ok)
}

fn text(p: &mut Scan, what: &str) -> P<String> {
    match p.text().filter(|t| !t.is_empty()) {
        Some(t) => Ok(t),
        None => bad(&format!("{} takes a text in quotes", what)),
    }
}

/// None when `sql` is none of these.
pub fn parse(sql: &str) -> Option<Result<UserStmt, String>> {
    let mut p = Scan { s: sql.as_bytes(), i: 0 };
    let st = if p.kw("CREATE") {
        if p.kw("POLICY") {
            create_policy(&mut p)
        } else if p.kw("TOKEN") && p.kw("MAPPING") {
            create_mapping(&mut p)
        } else {
            return None;
        }
    } else if p.kw("ALTER") {
        if p.kw("POLICY") {
            alter_policy(&mut p)
        } else if p.kw("TOKEN") && p.kw("MAPPING") {
            (|| {
                let Some(name) = p.ident() else { return bad("ALTER TOKEN MAPPING takes a name") };
                if !p.kw("KEY") {
                    return bad("ALTER TOKEN MAPPING takes KEY and a text; for the rest, drop it and create it again");
                }
                Ok(RowStmt::AlterMapping { name, key: text(&mut p, "KEY")? })
            })()
        } else if p.kw("TABLE") {
            security(&mut p)?
        } else {
            let role = p.kw("ROLE");
            if !role && !p.kw("USER") {
                return None;
            }
            option(&mut p, role)?
        }
    } else if p.kw("DROP") {
        let policy = p.kw("POLICY");
        if !policy && !(p.kw("TOKEN") && p.kw("MAPPING")) {
            return None;
        }
        let if_exists = p.kw("IF") && p.kw("EXISTS");
        match p.ident() {
            None => bad("a name was expected"),
            Some(name) if !policy => Ok(RowStmt::DropMapping { name, if_exists }),
            Some(_) if !p.kw("ON") => bad("DROP POLICY takes a name, ON and a table"),
            Some(name) => table(&mut p).map(|table| RowStmt::DropPolicy { table, name, if_exists }),
        }
    } else if p.kw("SHOW") {
        if p.kw("POLICIES") {
            if p.kw("ON") { table(&mut p).map(|t| RowStmt::ShowPolicies(Some(t))) } else { Ok(RowStmt::ShowPolicies(None)) }
        } else if p.kw("TOKEN") && p.kw("MAPPINGS") {
            Ok(RowStmt::ShowMappings)
        } else {
            return None;
        }
    } else {
        return None;
    };
    let st = st.and_then(|s| if p.end() { Ok(s) } else { bad(&format!("near '{}'", String::from_utf8_lossy(&p.s[p.i..]).chars().take(20).collect::<String>())) });
    Some(st.map(|s| UserStmt::Row(Box::new(s))))
}

/// After ALTER TABLE; None: another ALTER TABLE.
fn security(p: &mut Scan) -> Option<P<RowStmt>> {
    let table = table(p).ok()?;
    let (enabled, forced) = if p.kw("ENABLE") {
        (Some(true), None)
    } else if p.kw("DISABLE") {
        (Some(false), None)
    } else if p.kw("FORCE") {
        (None, Some(true))
    } else if p.kw("NO") && p.kw("FORCE") {
        (None, Some(false))
    } else {
        return None;
    };
    if !p.kw("ROW") {
        return None; // (ENABLE KEYS)
    }
    p.kw("LEVEL"); // (as PostgreSQL)
    Some(if p.kw("SECURITY") { Ok(RowStmt::Security { table, enabled, forced }) } else { bad("ROW SECURITY was expected") })
}

/// After ALTER USER | ROLE; None: another option of it (auth.rs).
fn option(p: &mut Scan, role: bool) -> Option<P<RowStmt>> {
    let who = p.account()?;
    let (name, on) = if p.kw("BYPASS") {
        (acl::BYPASS, true)
    } else if p.kw("NO") && p.kw("BYPASS") {
        (acl::BYPASS, false)
    } else if p.kw("REQUIRE") {
        if p.kw("NONE") {
            (acl::NEEDS_TOKEN, false)
        } else if p.kw("NADB") && p.kw("TOKEN") {
            (acl::NEEDS_TOKEN, true)
        } else {
            return None;
        }
    } else {
        return if role { Some(bad("ALTER ROLE takes [NO] BYPASS ROW SECURITY")) } else { None };
    };
    if name == acl::BYPASS && !(p.kw("ROW") && p.kw("SECURITY")) {
        return Some(bad("BYPASS ROW SECURITY was expected"));
    }
    Some(Ok(RowStmt::Option { who, name, on }))
}

fn create_policy(p: &mut Scan) -> P<RowStmt> {
    let Some(name) = p.ident() else { return bad("CREATE POLICY takes a name") };
    if !p.kw("ON") {
        return bad("CREATE POLICY takes a name, ON and a table");
    }
    let table = table(p)?;
    let mut o = Policy { name, cmd: Cmd::All, restrictive: false, to: Vec::new(), using: None, check: None };
    if p.kw("AS") {
        o.restrictive = p.kw("RESTRICTIVE");
        if !o.restrictive && !p.kw("PERMISSIVE") {
            return bad("AS takes PERMISSIVE or RESTRICTIVE");
        }
    }
    if p.kw("FOR") {
        match Cmd::NAMES.iter().find(|c| p.kw(c.0)) {
            Some(c) => o.cmd = c.1,
            None => return bad("FOR takes ALL, SELECT, INSERT, UPDATE or DELETE"),
        }
    }
    if p.kw("TO") {
        o.to = roles_to(p)?;
    }
    if p.kw("USING") {
        o.using = Some(Rule::new(&brackets(p)?));
    }
    if p.kw("WITH") {
        if !p.kw("CHECK") {
            return bad("WITH CHECK was expected");
        }
        o.check = Some(Rule::new(&brackets(p)?));
    }
    match (o.cmd, o.using.is_some(), o.check.is_some()) {
        (Cmd::Insert, true, _) => bad("a policy for INSERT has WITH CHECK only: there is no row before it"),
        (Cmd::Select | Cmd::Delete, _, true) => bad("a policy for SELECT or DELETE has USING only: nothing new is written"),
        (Cmd::Insert, _, false) => bad("a policy for INSERT needs WITH CHECK"),
        (_, false, _) if o.cmd != Cmd::Insert => bad("a policy needs USING"),
        _ => Ok(RowStmt::CreatePolicy { table, policy: o }),
    }
}

fn alter_policy(p: &mut Scan) -> P<RowStmt> {
    let Some(name) = p.ident() else { return bad("ALTER POLICY takes a name") };
    if !p.kw("ON") {
        return bad("ALTER POLICY takes a name, ON and a table");
    }
    let table = table(p)?;
    let (mut rename, mut to, mut using, mut check) = (None, None, None, None);
    if p.kw("RENAME") {
        rename = p.kw("TO").then(|| p.ident()).flatten();
        if rename.is_none() {
            return bad("RENAME TO takes a name");
        }
    } else {
        if p.kw("TO") {
            to = Some(roles_to(p)?);
        }
        if p.kw("USING") {
            using = Some(brackets(p)?);
        }
        if p.kw("WITH") {
            if !p.kw("CHECK") {
                return bad("WITH CHECK was expected");
            }
            check = Some(brackets(p)?);
        }
        if to.is_none() && using.is_none() && check.is_none() {
            return bad("ALTER POLICY takes RENAME TO, TO, USING or WITH CHECK");
        }
    }
    Ok(RowStmt::AlterPolicy { table, name, rename, to, using, check })
}

fn create_mapping(p: &mut Scan) -> P<RowStmt> {
    let Some(name) = p.ident() else { return bad("CREATE TOKEN MAPPING takes a name") };
    let mut m = Mapping { name, issuer: String::new(), audience: String::new(), algorithm: String::new(), key: String::new(), values: Vec::new(), role: None, role_claim: None, leeway: 30 };
    loop {
        if p.kw("ISSUER") {
            m.issuer = text(p, "ISSUER")?;
        } else if p.kw("AUDIENCE") {
            m.audience = text(p, "AUDIENCE")?;
        } else if p.kw("ALGORITHM") {
            let a = p.ident().unwrap_or_default();
            match ALGORITHMS.iter().find(|x| x.eq_ignore_ascii_case(&a)) {
                Some(a) => m.algorithm = a.to_string(),
                None => return bad(&format!("ALGORITHM takes one of {}", ALGORITHMS.join(", "))),
            }
        } else if p.kw("KEY") {
            m.key = text(p, "KEY")?;
        } else if p.kw("VALUES") {
            if !p.sym(b'(') {
                return bad("VALUES takes (name FROM 'claim', ...)");
            }
            loop {
                let Some(v) = p.ident() else { return bad("VALUES takes (name FROM 'claim', ...)") };
                if !p.kw("FROM") {
                    return bad("VALUES takes (name FROM 'claim', ...)");
                }
                let c = text(p, "FROM")?;
                if v.contains(['\t', '\n', '\r']) || c.contains(['\t', '\n', '\r']) || m.values.iter().any(|x| x.0 == v) {
                    return bad("a value has one name, given once, without a tab or a new line");
                }
                m.values.push((v, c));
                if !p.sym(b',') {
                    break;
                }
            }
            if !p.sym(b')') {
                return bad("a bracket is not closed");
            }
        } else if p.kw("ROLE") {
            if p.kw("FROM") {
                m.role_claim = Some(text(p, "ROLE FROM")?);
            } else {
                m.role = match p.account() {
                    Some(r) if r.0 != crate::auth::ME => Some(role_list(&[r])),
                    _ => return bad("ROLE takes a role, or FROM and a claim"),
                };
            }
        } else if p.kw("LEEWAY") {
            match p.ident().and_then(|n| n.parse().ok()).filter(|n| *n <= MAX_LEEWAY) {
                Some(n) => m.leeway = n,
                None => return bad(&format!("LEEWAY takes 0 to {} seconds", MAX_LEEWAY)),
            }
        } else {
            break;
        }
    }
    let missing = [("ISSUER", m.issuer.is_empty()), ("AUDIENCE", m.audience.is_empty()), ("ALGORITHM", m.algorithm.is_empty()), ("KEY", m.key.is_empty())];
    if let Some(x) = missing.iter().find(|x| x.1) {
        return bad(&format!("CREATE TOKEN MAPPING needs {}", x.0));
    }
    if m.role.is_some() && m.role_claim.is_some() {
        return bad("one ROLE only");
    }
    Ok(RowStmt::CreateMapping(Box::new(m)))
}

// ---------- what they do ----------

type R<T> = Result<T, Denied>;

fn no<T>(code: u16, text: impl Into<String>) -> R<T> {
    Err(Denied { code, text: text.into() })
}

fn exists(acl: &Acl, whos: &[Who]) -> R<()> {
    match whos.iter().find(|w| acl.account(w).is_none()) {
        Some(w) => no(3523, format!("Unknown authorization ID {}", acl::quoted(w))),
        None => Ok(()),
    }
}

fn good(name: &str, rules: [&Option<Rule>; 2], t: &Arc<TableDef>) -> R<()> {
    for r in rules.into_iter().flatten() {
        policy::validate(&r.text, t).or_else(|e| no(if e.starts_with("Unknown column") { 1054 } else { 3819 }, format!("policy '{}': {}", name, e)))?;
    }
    Ok(())
}

/// The writes of `st`, by an administrator; `t`: the table it names, as it is.
pub fn writes(st: &RowStmt, acl: &Acl, db: &str, t: Option<&Arc<TableDef>>) -> R<Vec<String>> {
    if !acl.limited {
        return no(1235, "nadb does not run row security without accounts: make an administrator first (CREATE USER)");
    }
    let mut out = Vec::new();
    let full = match st.table() {
        None => String::new(),
        Some((d, _)) if d.is_none() && db.is_empty() => return no(1046, "No database selected"),
        Some((d, t)) => format!("{}.{}", d.as_deref().unwrap_or(db), t),
    };
    if full.starts_with("nadb_system.") || nadb_sql::infoschema::is_info_schema(full.split('.').next().unwrap_or("")) {
        return no(1044, format!("Access denied: '{}' cannot have row security", full));
    }
    let need = |t: Option<&Arc<TableDef>>| t.cloned().ok_or_else(|| Denied { code: 1146, text: format!("Table '{}' doesn't exist", full) });
    let (d, n) = full.split_once('.').map(|(d, n)| (lit(d), lit(n))).unwrap_or_default();
    let none = Security::default();
    let has = acl.security.get(&full).map_or(&none, |s| &**s);
    let find = |name: &str| has.policies.iter().find(|p| p.name.eq_ignore_ascii_case(name));
    let there_is_none = |name: &str| no(1305, format!("POLICY {} on table {} does not exist", name, full));
    let of_policy = |name: &str| format!("DELETE FROM row_policies WHERE db = {} AND tbl = {} AND name = {}", d, n, lit(name));
    match st {
        RowStmt::Security { enabled, forced, .. } => {
            need(t)?;
            let (e, f) = (enabled.unwrap_or(has.enabled), forced.unwrap_or(has.forced));
            out.push(format!("INSERT INTO row_security (db, tbl, enabled, forced) VALUES ({}, {}, {}, {}) ON DUPLICATE KEY UPDATE enabled = VALUES(enabled), forced = VALUES(forced)", d, n, u8::from(e), u8::from(f)));
        }
        RowStmt::CreatePolicy { policy: p, .. } => {
            let t = need(t)?;
            if find(&p.name).is_some() {
                return no(1304, format!("POLICY {} already exists", p.name));
            }
            exists(acl, &p.to)?;
            good(&p.name, [&p.using, &p.check], &t)?;
            out.push(p.row(&d, &n));
        }
        RowStmt::AlterPolicy { name, rename, to, using, check, .. } => {
            let t = need(t)?;
            let Some(was) = find(name) else { return there_is_none(name) };
            let mut p = was.clone();
            if let Some(new) = rename {
                if !new.eq_ignore_ascii_case(name) && find(new).is_some() {
                    return no(1304, format!("POLICY {} already exists", new));
                }
                p.name = new.clone();
            }
            if let Some(to) = to {
                exists(acl, to)?;
                p.to = to.clone();
            }
            if using.is_some() && p.cmd == Cmd::Insert || check.is_some() && matches!(p.cmd, Cmd::Select | Cmd::Delete) {
                return no(1064, format!("a policy for {} has no {}", p.cmd.name(), if check.is_some() { "WITH CHECK" } else { "USING" }));
            }
            p.using = using.as_ref().map(|t| Rule::new(t)).or(p.using);
            p.check = check.as_ref().map(|t| Rule::new(t)).or(p.check);
            good(&p.name, [&p.using, &p.check], &t)?;
            out.push(of_policy(&was.name));
            out.push(p.row(&d, &n));
        }
        RowStmt::DropPolicy { name, if_exists, .. } => match find(name) {
            Some(p) => out.push(of_policy(&p.name)),
            None if *if_exists => {}
            None => return there_is_none(name),
        },
        RowStmt::CreateMapping(m) => {
            if acl.mappings.iter().any(|x| x.name.eq_ignore_ascii_case(&m.name)) {
                return no(1304, format!("TOKEN MAPPING {} already exists", m.name));
            }
            keys(m).or_else(|e| no(1210, format!("KEY: {}", e)))?;
            if let Some(r) = &m.role {
                exists(acl, &read_list(r).unwrap_or_default())?;
            }
            let values = m.values.iter().map(|(a, b)| format!("{}\t{}", a, b)).collect::<Vec<_>>().join("\n");
            let texts = [&m.name, &m.issuer, &m.audience, &m.algorithm, &m.key, &values, m.role.as_deref().unwrap_or(""), m.role_claim.as_deref().unwrap_or("")].map(lit);
            out.push(format!("INSERT INTO token_mappings (name, issuer, audience, algorithm, key_text, claims, role, role_claim, leeway) VALUES ({}, {})", texts.join(", "), m.leeway));
        }
        RowStmt::AlterMapping { name, key } => {
            let Some(was) = acl.mappings.iter().find(|x| x.name.eq_ignore_ascii_case(name)) else { return no(1305, format!("TOKEN MAPPING {} does not exist", name)) };
            keys(&Mapping { key: key.clone(), ..(**was).clone() }).or_else(|e| no(1210, format!("KEY: {}", e)))?;
            out.push(format!("UPDATE token_mappings SET key_text = {} WHERE name = {}", lit(key), lit(&was.name)));
        }
        RowStmt::DropMapping { name, if_exists } => match acl.mappings.iter().find(|x| x.name.eq_ignore_ascii_case(name)) {
            Some(m) => out.push(format!("DELETE FROM token_mappings WHERE name = {}", lit(&m.name))),
            None if *if_exists => {}
            None => return no(1305, format!("TOKEN MAPPING {} does not exist", name)),
        },
        RowStmt::Option { who, name, on } => {
            exists(acl, std::slice::from_ref(who))?;
            out.push(if *on { crate::accounts::option(who, name, "1") } else { format!("DELETE FROM account_options WHERE user = {} AND host = {} AND name = {}", lit(&who.0), lit(&who.1), lit(name)) });
        }
        RowStmt::ShowPolicies(_) | RowStmt::ShowMappings => {}
    }
    Ok(out)
}

/// SHOW POLICIES, SHOW TOKEN MAPPINGS: the columns' names and the rows.
pub fn show(st: &RowStmt, acl: &Acl, db: &str) -> (Vec<&'static str>, Vec<Vec<String>>) {
    if matches!(st, RowStmt::ShowMappings) {
        let rows = acl.mappings.iter().map(|m| {
            let values = m.values.iter().map(|(a, b)| format!("{} FROM '{}'", a, b)).collect::<Vec<_>>().join(", ");
            let role = m.role.clone().or_else(|| m.role_claim.as_ref().map(|c| format!("FROM '{}'", c))).unwrap_or_default();
            // (HS256's key signs.)
            let key = if m.algorithm == "HS256" { "<secret>".into() } else { m.key.clone() };
            vec![m.name.clone(), m.issuer.clone(), m.audience.clone(), m.algorithm.clone(), values, role, m.leeway.to_string(), key]
        });
        return (vec!["Name", "Issuer", "Audience", "Algorithm", "Values", "Role", "Leeway", "Key"], rows.collect());
    }
    let only = st.table().map(|(d, t)| format!("{}.{}", d.as_deref().unwrap_or(db), t));
    let mut rows = Vec::new();
    for (n, s) in acl.security.iter().filter(|(n, _)| only.as_ref().is_none_or(|o| o == *n)) {
        let on = match (s.enabled, s.forced) {
            (false, _) => "DISABLED",
            (_, true) => "FORCED",
            _ => "ENABLED",
        };
        let text = |r: &Option<Rule>| r.as_ref().map_or(String::new(), |r| r.text.clone());
        let mut row = |p: Option<&Policy>| {
            rows.push(vec![
                n.clone(),
                on.into(),
                p.map_or(String::new(), |p| p.name.clone()),
                p.map_or(String::new(), |p| p.cmd.name().into()),
                p.map_or("", |p| if p.restrictive { "RESTRICTIVE" } else { "PERMISSIVE" }).into(),
                p.map_or(String::new(), |p| if p.to.is_empty() { "PUBLIC".into() } else { role_list(&p.to) }),
                p.map_or(String::new(), |p| text(&p.using)),
                p.map_or(String::new(), |p| text(&p.check)),
            ])
        };
        if s.policies.is_empty() {
            row(None);
        }
        s.policies.iter().for_each(|p| row(Some(p)));
    }
    (vec!["Table", "Row_security", "Policy", "Command", "Kind", "To", "Using", "With_check"], rows)
}

// ---------- a token with a statement ----------

const NAME: &str = "NADB_TOKEN";
const WHERE: &str = "the NADB_TOKEN hint stands alone in a comment before the statement or right after its first word: /*+ NADB_TOKEN('...') */";
const NO_TOKEN: &str = "that is no token (a signed JWT of at most 8 KiB)";
/// A longer statement (a bulk INSERT) is not searched for a hint in a wrong
/// place, which is a comment like others there.
const SEARCHED: usize = 1 << 20;

/// The statement without its token hint, and the token.
pub fn take_hint(sql: &str) -> Result<(std::borrow::Cow<'_, str>, Option<Token>), String> {
    let b = sql.as_bytes();
    let (mut i, mut words) = (0, 0);
    let mut found: Option<(usize, usize, Token)> = None;
    // The comments before the statement, and those after its first word.
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b[i..].starts_with(b"/*") {
            let Some(end) = sql[i + 2..].find("*/").map(|e| i + 2 + e) else { break };
            let inner = &sql[i + 2..end];
            if let Some(hint) = inner.strip_prefix('+').map(str::trim).filter(|h| h.get(..NAME.len()).is_some_and(|n| n.eq_ignore_ascii_case(NAME))) {
                let arg = hint[NAME.len()..].trim().strip_prefix('(').and_then(|a| a.strip_suffix(')')).map(str::trim);
                let arg = arg.and_then(|a| ['\'', '"'].iter().find_map(|q| a.strip_prefix(*q)?.strip_suffix(*q))).ok_or(WHERE)?;
                if found.is_some() {
                    return Err("one NADB_TOKEN hint only".into());
                }
                found = Some((i, end + 2, Token::new(arg).ok_or(NO_TOKEN)?));
            }
            i = end + 2;
        } else if words == 0 && b.get(i).is_some_and(u8::is_ascii_alphabetic) {
            words = 1;
            while b.get(i).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
                i += 1;
            }
        } else {
            break;
        }
    }
    let out = match &found {
        Some((from, to, _)) => std::borrow::Cow::Owned(format!("{} {}", &sql[..*from], &sql[*to..])),
        None => std::borrow::Cow::Borrowed(sql),
    };
    // One somewhere else would be a comment, and its token not used.
    if out.len() <= SEARCHED && count(&out) > 0 {
        let seen: usize = tokenize(&out).map_or(0, |t| t.iter().map(|t| match &t.tok {
            Tok::Str(_) | Tok::Word(_) | Tok::Quoted(_) => count(&out[t.start..t.end]),
            _ => 0,
        }).sum());
        if seen != count(&out) {
            return Err(WHERE.into());
        }
    }
    Ok((out, found.map(|f| f.2)))
}

fn count(s: &str) -> usize {
    let n = NAME.as_bytes();
    s.as_bytes().windows(n.len()).filter(|w| w[0].eq_ignore_ascii_case(&n[0]) && w.eq_ignore_ascii_case(n)).count()
}

#[derive(Debug, PartialEq)]
pub enum SetToken {
    /// SET LOCAL nadb.token (None: taken away).
    Local(Option<Token>),
    Session(Option<Token>),
}

/// SET of anything called `nadb.`: the token, or refused. None: another SET.
pub fn set_token(sql: &str) -> Option<Result<SetToken, String>> {
    let mut p = Scan { s: sql.as_bytes(), i: 0 };
    let hay = sql.as_bytes();
    if !p.kw("SET") || !hay.windows(4).any(|w| w.eq_ignore_ascii_case(b"nadb")) {
        return None;
    }
    let toks = tokenize(sql).ok()?;
    let named = toks.iter().any(|t| match &t.tok {
        Tok::Word(w) | Tok::Quoted(w) => (w.starts_with("@@") || !w.starts_with('@')) && w.to_ascii_lowercase().split(['.', '@']).any(|x| x == "nadb"),
        _ => false,
    });
    if !named {
        return None;
    }
    let one = (|| {
        let local = p.kw("LOCAL");
        if !local && !p.kw("SESSION") || !p.ident()?.eq_ignore_ascii_case("nadb") || !p.sym(b'.') || !p.ident()?.eq_ignore_ascii_case("token") || !p.sym(b'=') {
            return None;
        }
        let t = if p.kw("NULL") { String::new() } else { p.text()? };
        p.end().then_some((local, t))
    })();
    let Some((local, t)) = one else {
        return Some(Err("of nadb's own values a client sets only its token, alone in the statement: SET LOCAL | SESSION nadb.token = '...' | NULL".into()));
    };
    let t = if t.is_empty() { None } else { Some(Token::new(&t)) };
    Some(match t {
        Some(None) => Err(NO_TOKEN.into()),
        t => Ok(if local { SetToken::Local(t.flatten()) } else { SetToken::Session(t.flatten()) }),
    })
}

/// A text from which the secrets are to be cut, and where: a token, the key
/// of a mapping (processes.rs).
pub fn secret_from(upper: &str) -> Option<usize> {
    let after = |first: &str, then: &str| upper.find(first).filter(|at| upper[*at..].contains(then));
    [after("NADB", "TOKEN"), after("TOKEN", "MAPPING")].into_iter().flatten().min()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(sql: &str) -> RowStmt {
        match parse(sql) {
            Some(Ok(UserStmt::Row(s))) => *s,
            x => panic!("{}: {:?}", sql, x),
        }
    }

    #[test]
    fn statements_are_read() {
        assert_eq!(read("ALTER TABLE a.t ENABLE ROW SECURITY;"), RowStmt::Security { table: (Some("a".into()), "t".into()), enabled: Some(true), forced: None });
        assert_eq!(read("alter table `t` no force row level security"), RowStmt::Security { table: (None, "t".into()), enabled: None, forced: Some(false) });
        let RowStmt::CreatePolicy { table, policy } = read("CREATE POLICY p ON t AS RESTRICTIVE FOR UPDATE TO r1, 'u'@'h' USING ((a = ')') AND b IN (1, 2)) WITH CHECK ( a = session('x') )") else { panic!() };
        assert_eq!((table, policy.cmd, policy.restrictive), ((None, "t".into()), Cmd::Update, true));
        assert_eq!(policy.to, [("r1".into(), "%".into()), ("u".into(), "h".into())]);
        assert_eq!((policy.using.unwrap().text.as_str(), policy.check.unwrap().text.as_str()), ("(a = ')') AND b IN (1, 2)", "a = session('x')"));
        assert_eq!(read("ALTER POLICY p ON t RENAME TO q"), RowStmt::AlterPolicy { table: (None, "t".into()), name: "p".into(), rename: Some("q".into()), to: None, using: None, check: None });
        assert_eq!(read("ALTER USER a BYPASS ROW SECURITY"), RowStmt::Option { who: ("a".into(), "%".into()), name: acl::BYPASS, on: true });
        assert_eq!(read("ALTER ROLE 'a'@'%' NO BYPASS ROW SECURITY"), RowStmt::Option { who: ("a".into(), "%".into()), name: acl::BYPASS, on: false });
        assert_eq!(read("ALTER USER a REQUIRE NADB TOKEN"), RowStmt::Option { who: ("a".into(), "%".into()), name: acl::NEEDS_TOKEN, on: true });
        let RowStmt::CreateMapping(m) = read("CREATE TOKEN MAPPING m ISSUER 'i' AUDIENCE 'a' ALGORITHM es256 KEY 'k' VALUES (user_id FROM 'sub', path FROM 'org.path') ROLE FROM 'role' LEEWAY 5") else { panic!() };
        assert_eq!((m.algorithm.as_str(), m.leeway, m.role_claim.as_deref(), m.values.len()), ("ES256", 5, Some("role"), 2));
        for sql in ["ALTER TABLE t ENABLE KEYS", "ALTER TABLE t DISABLE KEYS", "ALTER TABLE t ADD x INT", "ALTER USER a IDENTIFIED BY 'x'", "ALTER USER a REQUIRE SSL", "CREATE TABLE policy (a INT)", "SHOW TABLES", "DROP TABLE t", "SELECT 1", "CREATE USER a"] {
            assert!(parse(sql).is_none(), "{}", sql);
        }
        for sql in ["CREATE POLICY p ON t", "CREATE POLICY p ON t FOR INSERT USING (1 = 1)", "CREATE POLICY p ON t FOR SELECT USING (a = 1) WITH CHECK (a = 1)", "CREATE POLICY p ON t USING a = 1", "CREATE POLICY p ON t USING (a = 1", "CREATE POLICY p ON t USING (a = 1) x", "CREATE TOKEN MAPPING m ISSUER 'i' AUDIENCE 'a' ALGORITHM none KEY 'k'", "CREATE TOKEN MAPPING m ISSUER 'i' AUDIENCE 'a' KEY 'k'", "CREATE TOKEN MAPPING m ISSUER 'i' AUDIENCE 'a' ALGORITHM RS256 KEY 'k' LEEWAY 3600", "ALTER POLICY p ON t", "ALTER TABLE t FORCE ROW x"] {
            assert!(matches!(parse(sql), Some(Err(_))), "{}", sql);
        }
    }

    #[test]
    fn a_token_comes_with_its_statement() {
        let ok = |sql: &str| take_hint(sql).map(|(s, t)| (s.split_whitespace().collect::<Vec<_>>().join(" "), t.map(|t| t.text().to_string())));
        let with = |s: &str| Ok((s.to_string(), Some("a.b-_.c".to_string())));
        assert_eq!(ok("/*+ NADB_TOKEN('a.b-_.c') */ SELECT 1"), with("SELECT 1"));
        assert_eq!(ok(" /* x */ /*+nadb_token( \"a.b-_.c\" )*/SELECT 1"), with("/* x */ SELECT 1"));
        assert_eq!(ok("SELECT /*+ NADB_TOKEN('a.b-_.c') */ * FROM t"), with("SELECT * FROM t"));
        assert_eq!(ok("SELECT/*+ NADB_TOKEN('a.b-_.c') */'NADB_TOKEN'"), with("SELECT 'NADB_TOKEN'"));
        assert_eq!(ok("SELECT 'NADB_TOKEN', nadb_token FROM t"), Ok(("SELECT 'NADB_TOKEN', nadb_token FROM t".into(), None)));
        assert_eq!(ok("SELECT /*+ MAX_EXECUTION_TIME(5) */ 1"), Ok(("SELECT /*+ MAX_EXECUTION_TIME(5) */ 1".into(), None)));
        for sql in [
            "SELECT * /*+ NADB_TOKEN('a.b.c') */ FROM t",
            "SELECT 1 -- NADB_TOKEN('a.b.c')",
            "/* NADB_TOKEN('a.b.c') */ SELECT 1",
            "/*+ NADB_TOKEN(a.b.c) */ SELECT 1",
            "/*+ NADB_TOKEN('a.b.c') MAX(1) */ SELECT 1",
            "/*+ NADB_TOKEN('a.b.c') */ SELECT /*+ NADB_TOKEN('a.b.c') */ 1",
            "/*+ NADB_TOKEN('a.b c.d') */ SELECT 1",
            "/*+ NADB_TOKEN('a.b.c\nSQL 1 x') */ SELECT 1",
            "/*+ NADB_TOKEN('') */ SELECT 1",
            "/*+ NADB_TOKEN('a.b.c') SELECT 1",
        ] {
            assert!(take_hint(sql).is_err(), "{}", sql);
        }
        assert!(take_hint(&format!("/*+ NADB_TOKEN('{}.b.c') */ SELECT 1", "a".repeat(9000))).is_err());
    }

    #[test]
    fn only_the_token_is_set() {
        let t = || Token::new("a.b.c");
        assert_eq!(set_token("SET LOCAL nadb.token = 'a.b.c'"), Some(Ok(SetToken::Local(t()))));
        assert_eq!(set_token("set session `nadb`.token='a.b.c';"), Some(Ok(SetToken::Session(t()))));
        assert_eq!(set_token("SET SESSION nadb.token = NULL"), Some(Ok(SetToken::Session(None))));
        for sql in ["SET nadb.token = 'a.b.c'", "SET GLOBAL nadb.token = 'a.b.c'", "SET @@session.nadb.token = 'a.b.c'", "SET SESSION nadb.user_id = '5'", "SET nadb.user_id = 5", "SET SESSION nadb.token = 'a.b.c', autocommit = 0", "SET autocommit = 0, nadb.token = 'a.b.c'", "SET SESSION nadb.token = 'rubbish'", "SET SESSION nadb.token = @t"] {
            assert!(matches!(set_token(sql), Some(Err(_))), "{}: {:?}", sql, set_token(sql));
        }
        for sql in ["SET autocommit = 0", "SET @nadb = 1", "SET @a = 'nadb.token'", "SELECT nadb.token", "SET @nadb.x = 1"] {
            assert_eq!(set_token(sql), None, "{}", sql);
        }
    }
}
