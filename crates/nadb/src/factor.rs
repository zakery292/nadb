//! The authenticator record is never a SQL value. Only sealed bytes cross
//! the client link. A check succeeds only after a conditional log write.
use std::time::{Duration, Instant};

use data_encoding::{BASE32_NOPAD, BASE64URL_NOPAD};
use ring::{aead, digest, hmac};

use crate::cluster::Member;
use crate::link::{keys, random, Key};
use crate::login::No;
use crate::server::{hex, unhex};

pub const PREFIX: &[u8] = b"\0\0\0\0\xfftotp";
pub const UNAVAILABLE: No = (503, "factor", "Cannot finish authentication now. Check the Peacekeeper with nadb status on a cluster machine and verify the cluster key, then try again.");
pub const MIXED: No = (409, "versions", "All nodes must be up and support authenticator codes before setup.");
pub const WRONG: No = (401, "code", "The code is wrong or already used. Check the clocks on your phone and the node, then try a new code.");
pub const BLOCKED: No = (403, "no_web", "This account cannot use the web console.");
pub const HTTPS: No = (403, "https", "Use HTTPS to set up or enter a code.");
pub const REQUIRED: No = (401, "code", "Enter a code from your authenticator or one unused recovery code.");

fn seal(key: &Key, purpose: &[u8], mut clear: Vec<u8>) -> Result<Vec<u8>, No> {
    let nonce = random::<12>().map_err(|_| UNAVAILABLE)?;
    key.factor.seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::from(purpose), &mut clear).map_err(|_| UNAVAILABLE)?;
    Ok([nonce.as_slice(), &clear].concat())
}

fn open(keys: &[Key], purpose: &[u8], record: &[u8]) -> Result<Vec<u8>, No> {
    let (nonce, data) = record.split_first_chunk::<12>().ok_or(UNAVAILABLE)?;
    for key in keys {
        let mut bytes = data.to_vec();
        if let Ok(v) = key.factor.open_in_place(aead::Nonce::assume_unique_for_key(*nonce), aead::Aad::from(purpose), &mut bytes) {
            return Ok(v.to_vec());
        }
    }
    Err(UNAVAILABLE)
}

fn digits(seed: &[u8], step: u64) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, seed);
    let mac = hmac::sign(&key, &step.to_be_bytes());
    let b = mac.as_ref();
    let i = usize::from(b[19] & 15);
    let n = u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) & 0x7fff_ffff;
    format!("{:06}", n % 1_000_000)
}

fn matches(key: &hmac::Key, a: &[u8], b: &[u8]) -> bool {
    hmac::verify(key, a, hmac::sign(key, b).as_ref()).is_ok()
}

fn step(key: &hmac::Key, seed: &[u8], code: &str, now: u64, used: u64) -> Result<u64, No> {
    let mut found = None;
    for n in (now / 30).saturating_sub(1)..=now / 30 + 1 {
        if matches(key, code.as_bytes(), digits(seed, n).as_bytes()) && n > used {
            found = Some(n);
        }
    }
    found.ok_or(WRONG)
}

// 20 bytes of seed, 8 of last accepted step, up to ten SHA-256 hashes.
// Recovery codes have 128 independent random bits apiece.
fn consume(key: &hmac::Key, state: &mut Vec<u8>, code: &str, now: u64) -> Result<(), No> {
    if !(28..=348).contains(&state.len()) || (state.len() - 28) % 32 != 0 {
        return Err(UNAVAILABLE);
    }
    if code.len() == 6 {
        let used = u64::from_be_bytes(state[20..28].try_into().unwrap());
        let n = step(key, &state[..20], code, now, used)?;
        state[20..28].copy_from_slice(&n.to_be_bytes());
    } else {
        let hash = digest::digest(&digest::SHA256, code.as_bytes());
        let mut used = None;
        for (i, h) in state[28..].chunks_exact(32).enumerate() {
            if matches(key, hash.as_ref(), h) {
                used = Some(28 + 32 * i);
            }
        }
        let i = used.ok_or(WRONG)?;
        state.drain(i..i + 32);
    }
    Ok(())
}

/// The encrypted ticket lets the browser finish on another node. The
/// account stamp and bearer are authenticated but never put in the ticket.
pub fn start(user: &str, session: &str, now: u64) -> Result<String, No> {
    let seed = random::<20>().map_err(|_| UNAVAILABLE)?;
    let ticket = seal(keys().first().ok_or(UNAVAILABLE)?, session.as_bytes(), [&seed[..], &(now + 300).to_be_bytes()].concat())?;
    let secret = BASE32_NOPAD.encode(&seed);
    let label: String = user.bytes().map(|b| format!("%{b:02X}")).collect();
    let uri = format!("otpauth://totp/nadb:{label}?secret={secret}&issuer=nadb&algorithm=SHA1&digits=6&period=30");
    let qr = qrcode::QrCode::new(uri).map_err(|_| UNAVAILABLE)?;
    let bits: String = qr.to_colors().iter().map(|c| if *c == qrcode::Color::Dark { '1' } else { '0' }).collect();
    Ok(format!(r#"{{"ok":true,"ticket":"{}","secret":"{secret}","qr":"{bits}"}}"#, hex(&ticket)))
}

fn binding(account: &str, id: &str) -> String {
    format!("nadb factor 1.{account}.{id}")
}

pub fn finish(members: &[Member], account: &str, session: &str, ticket: &str, code: &str, now: u64) -> Result<(String, String), No> {
    let key = keys().first().ok_or(UNAVAILABLE)?;
    let mut state = open(keys(), session.as_bytes(), &unhex(ticket).ok_or(WRONG)?).map_err(|_| WRONG)?;
    if state.len() != 28 || u64::from_be_bytes(state[20..].try_into().unwrap()) <= now {
        return Err((401, "setup", "Setup expired. Start again."));
    }
    let n = step(&key.token, &state[..20], code, now, 0)?;
    state[20..].copy_from_slice(&n.to_be_bytes());
    let mut codes = Vec::new();
    for _ in 0..10 {
        let text = BASE32_NOPAD.encode(&random::<16>().map_err(|_| UNAVAILABLE)?);
        state.extend_from_slice(digest::digest(&digest::SHA256, text.as_bytes()).as_ref());
        codes.push(format!(r#""{text}""#));
    }
    let id = BASE64URL_NOPAD.encode(&random::<16>().map_err(|_| UNAVAILABLE)?);
    let record = seal(key, binding(account, &id).as_bytes(), state)?;
    ask(members, &format!("new {id} {}", hex(&record)))?;
    Ok((format!("~{id}"), format!(r#"{{"ok":true,"recovery":[{}]}}"#, codes.join(","))))
}

const APPROVAL: No = (409, "approval", "This approval changed, expired or was used. Review the action again.");

/// Bind an approval to the node, authenticated session, route and every
/// byte of the proposed action. Do not retain the action (possibly a
/// password) or a list of pending approvals. The factor's committed
/// version makes every outstanding ticket obsolete on its next use.
pub struct Approval<'a> {
    pub session: &'a str,
    pub route: &'a str,
    pub action: &'a str,
    pub node: u64,
}

impl Approval<'_> {
    fn purpose(&self) -> String {
        let sum = digest::digest(&digest::SHA256, self.action.as_bytes());
        format!("approve.{}.{}.{}.{}", self.node, self.route, hex(sum.as_ref()), self.session)
    }

    fn ticket(&self, key: &Key, version: u64, now: u64) -> Result<String, No> {
        let bytes = [version.to_be_bytes(), now.to_be_bytes()].concat();
        Ok(hex(&seal(key, self.purpose().as_bytes(), bytes)?))
    }

    fn check(&self, keys: &[Key], ticket: &str, version: u64, now: u64) -> Result<(), No> {
        let bytes = open(keys, self.purpose().as_bytes(), &unhex(ticket).ok_or(APPROVAL)?).map_err(|_| APPROVAL)?;
        if bytes.len() != 16 || bytes[..8] != version.to_be_bytes() {
            return Err(APPROVAL);
        }
        let start = u64::from_be_bytes(bytes[8..].try_into().unwrap());
        if now < start || now - start >= 60 { return Err(APPROVAL); }
        Ok(())
    }

    pub fn issue(&self, members: &[Member], mark: &str, now: u64) -> Result<String, No> {
        let read = ask(members, &format!("read {}", &mark[1..]))?;
        let version = crate::field(&read, "version").and_then(|v| v.parse().ok()).ok_or(UNAVAILABLE)?;
        self.ticket(keys().first().ok_or(UNAVAILABLE)?, version, now)
    }
}

// A distinct length modulo 32 keeps records written before counters readable.
// The password stamp changes even when the same password is set again.
const TRAILER: usize = 32 + 12;
const RETRY: No = (503, "busy", "Another code is being checked. Please try again.");
const MISSING: No = (503, "missing", "The authenticator record is missing. After a restore, ask root to reset this login.");

fn wait(seconds: u64) -> No {
    static MESSAGES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let messages = MESSAGES.get_or_init(|| (1..=60).map(|n| {
        let unit = if n == 1 { "minute" } else { "minutes" };
        format!("Too many wrong codes. Wait up to {n} {unit} before trying another, or use a recovery code.")
    }).collect());
    (429, "wait_code", &messages[seconds.div_ceil(60).clamp(1,60) as usize - 1])
}

#[derive(Default, Clone, Copy)]
struct Failures {
    count: u32,
    until: u64,
}

impl Failures {
    fn wrong(&mut self, now: u64) {
        self.count = self.count.saturating_add(1);
        if self.count >= 10 {
            self.until = now.saturating_add(60 * (1u64 << (self.count - 10).min(6)).min(60));
        }
    }
}

/// One of the ten: 128 random bits in base32 (`finish`).
pub(crate) fn is_recovery(cleaned: &str) -> bool {
    cleaned.len() == 26 && cleaned.bytes().all(|b| matches!(b, b'A'..=b'Z' | b'2'..=b'7'))
}

/// Only this can be a code at all. Anything else is refused before the
/// Peacekeeper is asked.
pub(crate) fn is_code(cleaned: &str) -> bool {
    is_recovery(cleaned) || cleaned.len() == 6 && cleaned.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn clean(code: &str) -> String {
    code.chars().filter(|c| !c.is_ascii_whitespace()).map(|c| c.to_ascii_uppercase()).collect()
}

// Outer error = no write. Both acceptance and refusal in the inner result
// must wait for the same conditional, instant write to commit.
// A wrong recovery code is an outer error: nobody guesses 128 bits, and a
// wait would let somebody who has the password shut the owner out.
fn check(key: &hmac::Key, state: &mut Vec<u8>, stamp: &str, code: &str, now: u64) -> Result<Result<u32, No>, No> {
    let stamp = digest::digest(&digest::SHA256, stamp.as_bytes());
    let mut tries = Failures::default();
    if state.len() >= 28 + TRAILER && (state.len() - 28 - TRAILER) % 32 == 0 {
        let suffix = state.split_off(state.len() - TRAILER);
        if matches(key, stamp.as_ref(), &suffix[..32]) {
            tries.count = u32::from_be_bytes(suffix[32..36].try_into().unwrap());
            tries.until = u64::from_be_bytes(suffix[36..].try_into().unwrap());
        }
    }
    let code = clean(code);
    let recovery = is_recovery(&code);
    if !recovery && now < tries.until {
        return Err(wait(tries.until - now));
    }
    let result = match consume(key, state, &code, now) {
        Ok(()) => {
            let previous = tries.count;
            tries = Failures::default();
            Ok(previous)
        }
        Err(WRONG) if !recovery => {
            tries.wrong(now);
            Err(if now < tries.until { wait(tries.until - now) } else { WRONG })
        }
        Err(e) => return Err(e),
    };
    state.extend_from_slice(stamp.as_ref());
    state.extend_from_slice(&tries.count.to_be_bytes());
    state.extend_from_slice(&tries.until.to_be_bytes());
    Ok(result)
}

fn retry<T>(mut attempt: impl FnMut() -> Result<T, No>) -> Result<T, No> {
    match attempt() {
        Err(RETRY) => {
            std::thread::sleep(Duration::from_millis(30));
            attempt()
        }
        other => other,
    }
}

pub fn verify(members: &[Member], account: &str, mark: &str, stamp: &str, code: &str, now: u64, pending: Option<(&Approval, &str)>) -> Result<u32, No> {
    let id = &mark[1..];
    let key = keys().first().ok_or(UNAVAILABLE)?;
    let aad = binding(account, id);
    retry(|| {
        let read = ask(members, &format!("read {id}"))?;
        let version = crate::field(&read, "version").ok_or(UNAVAILABLE)?;
        if let Some((approval, ticket)) = pending {
            approval.check(keys(), ticket, version.parse().map_err(|_| UNAVAILABLE)?, now)?;
            // Recovery codes restore access to the console only.
            if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) { return Err(WRONG); }
        }
        let data = crate::field(&read, "sealed").and_then(unhex).ok_or(UNAVAILABLE)?;
        let mut state = open(keys(), aad.as_bytes(), &data)?;
        let outcome = check(&key.token, &mut state, stamp, code, now)?;
        let record = seal(key, aad.as_bytes(), state)?;
        ask(members, &format!("use {id} {version} {}", hex(&record)))?;
        outcome
    })
}

pub fn ask(members: &[Member], op: &str) -> Result<String, No> {
    let addr = crate::links::leader(members).or_else(|| crate::find_leader(members).map(|m| m.client_addr())).ok_or(UNAVAILABLE)?;
    let line = format!("WEBLOGIN {op}");
    let r = crate::request_wait(&addr, &line, Duration::from_secs(4)).map_err(|_| UNAVAILABLE)?;
    match crate::field(&r, "error") {
        Some("mixed") => Err(MIXED),
        Some("often") => Err(crate::login::OFTEN),
        Some("used" | "busy") => Err(RETRY),
        Some("missing") => Err(MISSING),
        // A previous Peacekeeper has no shared password counters. Retain
        // the local limit for every name until it is upgraded.
        Some(e) if op.starts_with("try ") && e.starts_with("unknown command ") => Ok(r),
        None if crate::field(&r, "ok") == Some("true") => Ok(r),
        _ => Err(UNAVAILABLE),
    }
}

fn record_key(mark: &str) -> Option<Vec<u8>> {
    let raw = BASE64URL_NOPAD.decode(mark.strip_prefix('~')?.as_bytes()).ok()?;
    (raw.len() == 16).then(|| [PREFIX, &raw].concat())
}

// Compare the old and new users rows before proposing a SQL write.
// A reset, replacement or direct administrator edit retires the old
// record in the same entry. Never look up a secret through SQL.
fn protect_row(old: Option<&str>, new: Option<&str>, retire: &mut Vec<Vec<u8>>) -> bool {
    let mark = new.and_then(crate::auth::web_mark).map(|m| m.0);
    if old != mark {
        if let Some(k) = old.and_then(record_key) {
            retire.push(k);
        }
    }
    old.is_some() || mark.is_some()
}

pub fn protect(batch: &mut nadb_sql::exec::Batch, cat: &nadb_sql::catalog::Catalog) -> bool {
    use nadb_sql::catalog::{catalog_table_key, prefix, prefix_end};
    if !batch.touches_accounts() {
        return false;
    }
    let Some(def) = cat.tables.get("nadb_system.users") else { return false };
    let Some(col) = def.column("auth_string") else { return false };
    let mut instant = false;
    let mut retire = Vec::new();
    let start = prefix(def.id, 0);
    let end = prefix_end(&start);
    for (key, change) in batch.changes.range(start..end) {
        let old = cat.acl.web.get(key).map(|(_, m)| m.as_str());
        let new = change.as_ref().and_then(|v| nadb_sql::value::row_decode(v, def.columns.len()).ok())
            .and_then(|row| row[col].to_text());
        instant |= protect_row(old, new.as_deref(), &mut retire);
    }
    if matches!(batch.changes.get(&catalog_table_key("nadb_system.users")), Some(None)) {
        for (_, mark) in cat.acl.web.values() {
            instant |= protect_row(Some(mark), None, &mut retire);
        }
    }
    for k in retire {
        batch.del(k);
    }
    instant
}

pub fn audit_changes(batch: &nadb_sql::exec::Batch, cat: Option<&nadb_sql::catalog::Catalog>) {
    let mut removed = batch.changes.range(PREFIX.to_vec()..nadb_sql::catalog::prefix_end(PREFIX))
        .filter(|(_, v)| v.is_none()).count();
    if removed == 0 {
        return;
    }
    if let Some(c) = cat {
        for ((user, host), mark) in c.acl.web.values() {
            if record_key(mark).is_some_and(|k| matches!(batch.changes.get(&k), Some(None))) {
                eprintln!("nadb: console factor removed from {user:?}@{host:?} by an account change");
                removed = removed.saturating_sub(1);
            }
        }
    }
    if removed > 0 {
        eprintln!("nadb: {removed} console factor records removed by an account change");
    }
}

fn limits(source: &str, user: &str) -> [String; 2] {
    let kind = user.split_once('.').map_or("password", |(kind, _)| kind);
    // (Recovery codes by the source alone: tries from elsewhere must not keep
    // the owner from using one.)
    let who = if kind == "recovery" { format!("{user} {source}") } else { format!("user {user}") };
    [format!("{kind} {source}"), who]
}

/// Only on the Peacekeeper's event loop. One uncommitted factor write
/// at a time, independent of SQL writes. On a new term the caller waits
/// until the store includes the leader's first committed entry.
#[derive(Default)]
pub struct Gate {
    tries: crate::login::Tries,
    writing: Option<(u64, u64)>,
}

impl Gate {
    pub fn proposed(&mut self, node: &nadb_core::Node) {
        self.writing = Some((node.term(), node.last_index()));
    }

    pub fn request(&mut self, op: &str, node: &nadb_core::Node, store: &nadb_store::Store) -> Result<Vec<u8>, String> {
        let error = |s: &str| format!(r#"{{"ok":false,"error":"{s}"}}"#);
        let ok = || Err(r#"{"ok":true}"#.into());
        if keys().is_empty() || !node.is_leader() || op.len() > 1400 {
            return Err(error("unavailable"));
        }
        let args: Vec<_> = op.split_ascii_whitespace().collect();
        if let ["backup", rest @ ..] = args.as_slice() {
            if self.writing.is_some_and(|(term, index)| term == node.term() && index > store.applied()) {
                return Err(error("busy"));
            }
            return crate::web_backup::proposal(rest, store);
        }
        let (id, expected, bytes) = match args.as_slice() {
            ["try" | "setup" | "allow", ip, user] => {
                if args[0] == "setup" && !node.all_web_logins() {
                    return Err(error("mixed"));
                }
                let source = crate::login::near(ip.parse().map_err(|_| error("address"))?);
                let names = limits(&source, user);
                if args[0] == "allow" {
                    self.tries.forgive(&names);
                } else if !self.tries.start(&names, Instant::now()) {
                    return Err(error("often"));
                }
                return ok();
            }
            ["ready"] => return if node.all_web_logins() { ok() } else { Err(error("mixed")) },
            ["read", id] => (*id, None, ""),
            ["new", _, _] if !node.all_web_logins() => return Err(error("mixed")),
            ["new", id, sealed] => (*id, Some(0), *sealed),
            ["use", id, v, sealed] => (*id, Some(v.parse::<u64>().map_err(|_| error("version"))?), *sealed),
            _ => return Err(error("request")),
        };
        let raw = BASE64URL_NOPAD.decode(id.as_bytes()).map_err(|_| error("id"))?;
        if raw.len() != 16 || self.writing.is_some_and(|(term, index)| term == node.term() && index > store.applied()) {
            return Err(error("busy"));
        }
        let k = [PREFIX, &raw].concat();
        let got = store.get(&k, store.applied()).map_err(|_| error("store"))?;
        let Some(v) = expected else {
            let (version, sealed) = got.ok_or_else(|| error("missing"))?;
            return Err(format!(r#"{{"ok":true,"version":{version},"sealed":"{}"}}"#, hex(&sealed)));
        };
        if got.map_or(0, |r| r.0) != v {
            return Err(error("used"));
        }
        let sealed = unhex(bytes).filter(|b| (56..=376 + TRAILER).contains(&b.len())).ok_or_else(|| error("record"))?;
        if crate::room::low() {
            return Err(error("disk"));
        }
        let mut b = nadb_sql::exec::Batch::default();
        b.put(k, sealed);
        Ok(b.encode())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_survive_reopening_and_allow_recovery() {
        let key = Key::new(&[3; 32]);
        let mut state = vec![0; 28];
        let code = BASE32_NOPAD.encode(&random::<16>().unwrap());
        state.extend_from_slice(digest::digest(&digest::SHA256, code.as_bytes()).as_ref());
        let mut now = 90;
        for n in 1..=17 {
            let outcome = check(&key.token, &mut state, "a", "absent", now).unwrap();
            if n < 10 {
                assert_eq!(outcome, Err(WRONG));
                continue;
            }
            let minutes = (1u64 << (n - 10)).min(60);
            assert_eq!(outcome, Err(wait(60 * minutes)));
            let sealed = seal(&key, b"id", state).unwrap();
            assert_eq!(sealed.len(), 56 + 32 + TRAILER);
            state = open(std::slice::from_ref(&key), b"id", &sealed).unwrap();
            now += minutes * 60;
            assert_eq!(check(&key.token, &mut state.clone(), "a", "absent", now - 1), Err(wait(1)));
        }
        // Wrong recovery codes meet no wait, write nothing and leave the count.
        let before = state.clone();
        for _ in 0..100 {
            let wrong = BASE32_NOPAD.encode(&random::<16>().unwrap());
            assert_eq!(check(&key.token, &mut state.clone(), "a", &wrong, now - 1), Err(WRONG));
        }
        assert_eq!(state, before);
        let mut changed = state.clone();
        let next = digits(&changed[..20], now / 30);
        assert_eq!(check(&key.token, &mut changed, "b", &next, now), Ok(Ok(0)));
        assert_eq!(check(&key.token, &mut state, "a", &code, now - 1), Ok(Ok(17)));
        assert_eq!(check(&key.token, &mut state, "a", &next, now), Ok(Ok(0)));
        assert_eq!(check(&key.token, &mut state, "b", &next, now), Ok(Err(WRONG)));
    }

    #[test]
    fn only_what_can_be_a_code_is_asked_about() {
        let code = BASE32_NOPAD.encode(&random::<16>().unwrap());
        for good in ["123456", " 123 456", &code, &code.to_lowercase()] {
            assert!(is_code(&clean(good)), "{good}");
        }
        for bad in ["", "12345", "1234567", "absent", &code[1..], &format!("{code}A"), &code.replace(&code[..1], "1"), &"é".repeat(13)] {
            assert!(!is_code(&clean(bad)), "{bad}");
        }
    }

    #[test]
    fn bounded_writes_per_uninterrupted_run() {
        let mut f = Failures::default();
        for (minutes, count) in [(1440, 38), (365 * 1440, 8774)] {
            while f.until < minutes * 60 {
                f.wrong(f.until);
            }
            assert_eq!(f.count, count);
        }
    }

    #[test]
    fn retry_only_on_contention() {
        let mut n = 0;
        let mut run = |err| retry(|| {
            n += 1;
            if n == 2 { Ok(()) } else { Err(err) }
        });
        assert_eq!(run(RETRY), Ok(()));
        assert_eq!(run(MISSING), Err(MISSING));
        assert_eq!(run(RETRY), Err(RETRY));
        assert_eq!(n, 5);
    }

    #[test]
    fn account_changes_protect_setup_and_retire_old_records() {
        let raw = random::<16>().unwrap();
        let mark = format!("~{}", BASE64URL_NOPAD.encode(&raw));
        let mut retire = Vec::new();
        assert!(!protect_row(None, Some(""), &mut retire));
        assert!(protect_row(None, Some(&mark), &mut retire));
        assert!(protect_row(Some(&mark), Some(&format!("{mark}changed")), &mut retire));
        assert!(retire.is_empty());
        let expected = [PREFIX, &raw].concat();
        for replacement in [None, Some(""), Some("#AAAAAAAAAAAAAAAAAAAAAA")] {
            assert!(protect_row(Some(&mark), replacement, &mut retire));
            assert_eq!(retire.pop(), Some(expected.clone()));
        }
    }

    #[test]
    fn authenticator_windows_and_once_only() {
        // RFC 6238, Appendix B, SHA-1 vectors reduced to six digits.
        let seed = b"12345678901234567890";
        let k = Key::new(&[1; 32]);
        for (time, code) in [(59, "287082"), (1111111109, "081804"), (20000000000, "353130")] {
            let n = time / 30;
            assert_eq!(digits(seed, n), code);
            for now in [time - 30, time, time + 30] {
                assert_eq!(step(&k.token, seed, code, now, 0), Ok(n));
                assert_eq!(step(&k.token, seed, code, now, n), Err(WRONG));
            }
            assert_eq!(step(&k.token, seed, code, time + 60, 0), Err(WRONG));
        }
    }

    #[test]
    fn password_limits_do_not_block_approvals() {
        let mut tries = crate::login::Tries::default();
        let now = Instant::now();
        for source in ["one", "two", "three"] {
            let login = limits(source, "u");
            for _ in 0..10 { assert!(tries.start(&login, now)); }
            assert!(!tries.start(&login, now));
        }
        assert!(!tries.start(&limits("four", "u"), now));
        for source in ["one", "four"] {
            assert!(tries.start(&limits(source, "app.u"), now));
            assert!(tries.start(&limits(source, "setup.u"), now));
        }
        for n in 0..100 {
            assert!(tries.start(&limits(&format!("far {n}"), "recovery.u"), now));
        }
        assert!(tries.start(&limits("one", "recovery.u"), now));
    }

    #[test]
    fn approval_is_for_one_session_node_route_payload_and_version_for_one_minute() {
        let keys = [Key::new(&[2; 32])];
        let a = Approval { node: 1, route: "/api/access", session: "current", action: "one" };
        let ticket = a.ticket(&keys[0], 7, 100).unwrap();
        assert_eq!(a.check(&keys, &ticket, 7, 159), Ok(()));
        for other in [
            Approval { node: 2, ..a }, Approval { route: "/api/factor", ..a },
            Approval { session: "other", ..a }, Approval { action: "two", ..a },
        ] {
            assert_eq!(other.check(&keys, &ticket, 7, 100), Err(APPROVAL));
        }
        assert_eq!(a.check(&keys, &ticket, 8, 100), Err(APPROVAL));
        assert_eq!(a.check(&keys, &ticket, 7, 160), Err(APPROVAL));
        assert_eq!(a.check(&keys, &ticket, 7, 99), Err(APPROVAL));
    }

    #[test]
    fn sealed_codes_belong_only_to_this_enrolment() {
        let key = Key::new(&[4; 32]);
        let mut state = random::<20>().unwrap().to_vec();
        state.extend_from_slice(&0u64.to_be_bytes());
        let codes: Vec<_> = (0..10).map(|_| BASE32_NOPAD.encode(&random::<16>().unwrap())).collect();
        for code in &codes {
            state.extend_from_slice(digest::digest(&digest::SHA256, code.as_bytes()).as_ref());
        }
        let record = seal(&key, b"one", state.clone()).unwrap();
        assert_ne!(record, seal(&key, b"one", state.clone()).unwrap());
        assert!(!record.windows(20).any(|b| b == &state[..20]));
        assert!(open(&[Key::new(&[5; 32])], b"one", &record).is_err());
        assert!(open(std::slice::from_ref(&key), b"two", &record).is_err());
        let mut decoded = open(std::slice::from_ref(&key), b"one", &record).unwrap();
        assert_eq!(decoded, state);
        for code in &codes {
            assert!(!state.windows(code.len()).any(|b| b == code.as_bytes()));
            let pasted = format!("{} {}", &code[..4], &code[4..]).to_ascii_lowercase();
            consume(&key.token, &mut decoded, &clean(&pasted), 100).unwrap();
            assert_eq!(consume(&key.token, &mut decoded, code, 100), Err(WRONG));
        }
        assert_eq!(decoded, state[..28]);
    }
}
