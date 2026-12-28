//! Signed tokens (JWT; doc 06 section 3.3): a token is good if a mapping an
//! administrator made (CREATE TOKEN MAPPING) says so. The mapping decides the
//! algorithm and the key; the token only says who issued it, and is refused
//! if it names another algorithm. Signatures are checked by `ring`, on the
//! thread of the connection the statement came on.
//!
//! No error here repeats anything of the token.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use nadb_sql::policy::{Claims, Mapping};
use ring::{digest, hmac, signature};

use crate::mysql::J;

/// A longer one is not looked at.
pub const MAX_TOKEN: usize = 8 * 1024;
/// Checked tokens that are remembered.
const KEPT: usize = 4096;
const MAX_KEYS: usize = 16;
const DEEPEST: usize = 16;
pub const MAX_LEEWAY: u32 = 300;
pub const ALGORITHMS: [&str; 4] = ["RS256", "ES256", "EdDSA", "HS256"];

/// A raw token. (Never printed.)
#[derive(Clone, PartialEq)]
pub struct Token(String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(...)")
    }
}

impl Token {
    /// None: it cannot be a token (so nothing else gets into a frame).
    pub fn new(t: &str) -> Option<Token> {
        let ok = t.len() <= MAX_TOKEN && t.bytes().filter(|b| *b == b'.').count() == 2 && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        ok.then(|| Token(t.to_string()))
    }
    pub fn text(&self) -> &str {
        &self.0
    }
}

#[derive(Clone)]
pub struct Checked {
    pub claims: Arc<Claims>,
    /// The role it makes active.
    pub role: Option<String>,
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

static CACHE: Mutex<Option<HashMap<[u8; 32], Checked>>> = Mutex::new(None);

/// Is it good at `now`, by one of these mappings? Else why not.
pub fn check(t: &Token, mappings: &[Arc<Mapping>], now: u64) -> Result<Checked, String> {
    let hash: [u8; 32] = digest::digest(&digest::SHA256, t.0.as_bytes()).as_ref().try_into().unwrap();
    {
        let mut c = CACHE.lock().unwrap_or_else(|p| p.into_inner());
        let c = c.get_or_insert_default();
        if let Some(x) = c.get(&hash) {
            if now < x.claims.until && mappings.iter().any(|m| Arc::ptr_eq(m, &x.claims.mapping) || **m == *x.claims.mapping) {
                return Ok(x.clone());
            }
            c.remove(&hash);
        }
    }
    let good = verify(&t.0, mappings, now).map_err(|why| format!("the token was refused: {}", why))?;
    let mut c = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let c = c.get_or_insert_default();
    if c.len() >= KEPT {
        c.retain(|_, x| now < x.claims.until);
        if c.len() >= KEPT {
            c.clear();
        }
    }
    c.insert(hash, good.clone());
    Ok(good)
}

fn verify(t: &str, mappings: &[Arc<Mapping>], now: u64) -> Result<Checked, &'static str> {
    const UNREADABLE: &str = "it cannot be read";
    if t.len() > MAX_TOKEN {
        return Err("it is too long");
    }
    let (signed, sig) = t.rsplit_once('.').ok_or(UNREADABLE)?;
    let (head, body) = signed.split_once('.').ok_or(UNREADABLE)?;
    let sig = base64(sig).ok_or(UNREADABLE)?;
    let head = object(&base64(head).ok_or(UNREADABLE)?).ok_or(UNREADABLE)?;
    let body = object(&base64(body).ok_or(UNREADABLE)?).ok_or(UNREADABLE)?;
    let text = |j: &J, k: &str| match j.get(k) {
        Some(J::Str(s)) => Some(s.clone()),
        _ => None,
    };
    let alg = text(&head, "alg").ok_or("it names no algorithm")?;
    if head.get("crit").is_some() {
        return Err("it has extensions (crit) nadb does not know");
    }
    // What it says of itself only picks the mapping; the mapping decides.
    let iss = text(&body, "iss").ok_or("it names no issuer")?;
    let aud: Vec<&str> = match body.get("aud") {
        Some(J::Str(s)) => vec![s],
        Some(J::Arr(a)) => a.iter().filter_map(|x| if let J::Str(s) = x { Some(s.as_str()) } else { None }).collect(),
        _ => Vec::new(),
    };
    let of: Vec<&Arc<Mapping>> = mappings.iter().filter(|m| m.issuer == iss && aud.contains(&m.audience.as_str())).collect();
    if of.is_empty() {
        return Err("no token mapping is for its issuer and audience");
    }
    let of: Vec<&Arc<Mapping>> = of.into_iter().filter(|m| m.algorithm == alg).collect();
    if of.is_empty() {
        return Err("its algorithm is not the one of the token mapping");
    }
    let kid = text(&head, "kid");
    let m = of.into_iter().find(|m| keys(m).is_ok_and(|k| k.iter().any(|k| k.may_be(kid.as_deref()) && k.verify(signed.as_bytes(), &sig)))).ok_or("its signature is wrong")?;

    let leeway = u64::from(m.leeway.min(MAX_LEEWAY));
    let exp = seconds(body.get("exp").ok_or("it has no time it expires (exp)")?).ok_or(UNREADABLE)?;
    let until = exp.saturating_add(leeway);
    if now >= until {
        return Err("it has expired");
    }
    if let Some(nbf) = body.get("nbf") {
        if now.saturating_add(leeway) < seconds(nbf).ok_or(UNREADABLE)? {
            return Err("it is not valid yet (nbf)");
        }
    }
    let values: BTreeMap<String, String> = m.values.iter().filter_map(|(name, claim)| Some((name.clone(), value(claim_of(&body, claim)?)?))).collect();
    let role = match (&m.role, &m.role_claim) {
        (Some(r), _) => Some(r.clone()),
        (None, Some(c)) => match claim_of(&body, c) {
            None | Some(J::Null) => None,
            Some(J::Str(r)) if !r.is_empty() => Some(r.clone()),
            Some(_) => return Err("its role is no name"),
        },
        _ => None,
    };
    Ok(Checked { claims: Arc::new(Claims { values, until, mapping: m.clone() }), role })
}

/// Seconds since 1970: a number, not before then.
fn seconds(j: &J) -> Option<u64> {
    let J::Num(n) = j else { return None };
    n.parse::<u64>().ok().or_else(|| n.parse::<f64>().ok().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f as u64))
}

/// `a.b`: the claim of that name, else b in a.
fn claim_of<'a>(body: &'a J, path: &str) -> Option<&'a J> {
    body.get(path).or_else(|| path.split('.').try_fold(body, |j, k| j.get(k)))
}

/// A text, a whole number or a boolean; the rest is no value.
fn value(j: &J) -> Option<String> {
    match j {
        J::Str(s) => Some(s.clone()),
        J::Bool(b) => Some(b.to_string()),
        J::Num(n) if n.strip_prefix('-').unwrap_or(n).bytes().all(|b| b.is_ascii_digit()) => Some(n.clone()),
        _ => None,
    }
}

/// A JSON object, with no name twice (readers differ in which one counts).
fn object(b: &[u8]) -> Option<J> {
    let s = std::str::from_utf8(b).ok()?;
    let (mut depth, mut quoted, mut skip) = (0usize, false, false);
    for (i, c) in s.bytes().enumerate() {
        match c {
            _ if skip => skip = false,
            b'\\' if quoted => skip = true,
            b'"' => quoted = !quoted,
            b'{' | b'[' if !quoted => {
                depth += 1;
                if depth > DEEPEST {
                    return None;
                }
            }
            b'}' | b']' if !quoted => {
                depth = depth.checked_sub(1)?;
                if depth == 0 && !s[i + 1..].trim().is_empty() {
                    return None;
                }
            }
            _ => {}
        }
    }
    fn once(j: &J) -> bool {
        match j {
            J::Obj(m) => m.iter().enumerate().all(|(i, (k, v))| !m[..i].iter().any(|x| x.0 == *k) && once(v)),
            J::Arr(a) => a.iter().all(once),
            _ => true,
        }
    }
    crate::mysql::parse_json(s).filter(|j| matches!(j, J::Obj(_)) && once(j))
}

/// base64url without padding, one text per value (`std`: base64 as in PEM).
fn base64(s: &str) -> Option<Vec<u8>> {
    decode(s.as_bytes(), |c| match c {
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    })
}

fn decode(s: &[u8], other: fn(u8) -> Option<u32>) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for &c in s {
        let v = match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            _ => other(c)?,
        };
        acc = (acc << 6 | v) & 0xFFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    (bits < 6 && acc & ((1 << bits) - 1) == 0).then_some(out)
}

// ---------- keys ----------

enum KeyIs {
    /// Modulus and exponent.
    Rsa(Vec<u8>, Vec<u8>),
    /// An uncompressed point of P-256.
    P256(Vec<u8>),
    Ed25519(Vec<u8>),
    Secret(Vec<u8>),
}

pub struct Key {
    kid: Option<String>,
    is: KeyIs,
}

impl Key {
    fn may_be(&self, kid: Option<&str>) -> bool {
        match (&self.kid, kid) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }

    fn verify(&self, signed: &[u8], sig: &[u8]) -> bool {
        match &self.is {
            KeyIs::Rsa(n, e) => signature::RsaPublicKeyComponents { n, e }.verify(&signature::RSA_PKCS1_2048_8192_SHA256, signed, sig).is_ok(),
            KeyIs::P256(p) => signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, p).verify(signed, sig).is_ok(),
            KeyIs::Ed25519(x) => signature::UnparsedPublicKey::new(&signature::ED25519, x).verify(signed, sig).is_ok(),
            KeyIs::Secret(s) => hmac::verify(&hmac::Key::new(hmac::HMAC_SHA256, s), signed, sig).is_ok(),
        }
    }

    fn is_for(&self, algorithm: &str) -> bool {
        matches!((&self.is, algorithm), (KeyIs::Rsa(..), "RS256") | (KeyIs::P256(_), "ES256") | (KeyIs::Ed25519(_), "EdDSA") | (KeyIs::Secret(_), "HS256"))
    }
}

/// The keys of a mapping, all of them for its algorithm; else what is wrong.
pub fn keys(m: &Mapping) -> Result<Vec<Key>, String> {
    let text = m.key.trim();
    let of_a_pair = text.starts_with("-----") || text.starts_with('{');
    if m.algorithm == "HS256" {
        // (A public key as the secret would let everybody sign.)
        if of_a_pair {
            return Err("HS256 takes a secret, not a public key".into());
        }
        if m.key.len() < 32 {
            return Err("the secret of HS256 must have 32 bytes or more".into());
        }
        return Ok(vec![Key { kid: None, is: KeyIs::Secret(m.key.clone().into_bytes()) }]);
    }
    let all = if text.starts_with('{') {
        jwks(text)?
    } else if of_a_pair {
        pem(text)?
    } else {
        return Err(format!("{} takes a public key, in PEM or as a JWKS", m.algorithm));
    };
    if all.len() > MAX_KEYS {
        return Err(format!("more than {} keys", MAX_KEYS));
    }
    let out: Vec<Key> = all.into_iter().filter(|k| k.is_for(&m.algorithm)).collect();
    if out.is_empty() { Err(format!("none of the keys is for {}", m.algorithm)) } else { Ok(out) }
}

fn rsa(n: Vec<u8>, e: Vec<u8>) -> Result<KeyIs, String> {
    let cut = |v: Vec<u8>| v[v.iter().take_while(|b| **b == 0).count()..].to_vec();
    let (n, e) = (cut(n), cut(e));
    let small = e.len() > 4 || e.iter().fold(0u32, |a, b| a << 8 | u32::from(*b)) < 3 || e.last().is_none_or(|b| b % 2 == 0);
    if n.len() < 256 || n.len() > 1024 || small {
        return Err("an RSA key needs 2048 to 8192 bits, and an exponent that is odd and 3 or more".into());
    }
    Ok(KeyIs::Rsa(n, e))
}

fn jwks(text: &str) -> Result<Vec<Key>, String> {
    let bad = || "the JWKS cannot be read".to_string();
    let j = object(text.as_bytes()).ok_or_else(bad)?;
    let one;
    let list = match j.get("keys") {
        Some(J::Arr(l)) => l,
        None if j.get("kty").is_some() => {
            one = vec![j.clone()];
            &one
        }
        _ => return Err(bad()),
    };
    let mut out = Vec::new();
    for k in list {
        let s = |n: &str| match k.get(n) {
            Some(J::Str(s)) => Some(s.as_str()),
            _ => None,
        };
        if k.get("d").is_some() || k.get("k").is_some() {
            return Err("the JWKS holds a private key or a secret: give only the public ones".into());
        }
        if s("use").is_some_and(|u| u != "sig") {
            continue;
        }
        let b = |n: &str, len: Option<usize>| s(n).and_then(base64).filter(|b| len.is_none_or(|l| b.len() == l)).ok_or_else(bad);
        let is = match (s("kty"), s("crv")) {
            (Some("RSA"), _) => rsa(b("n", None)?, b("e", None)?)?,
            (Some("EC"), Some("P-256")) => KeyIs::P256([vec![4], b("x", Some(32))?, b("y", Some(32))?].concat()),
            (Some("OKP"), Some("Ed25519")) => KeyIs::Ed25519(b("x", Some(32))?),
            _ => continue, // (a kind nadb does not run)
        };
        let key = Key { kid: s("kid").map(String::from), is };
        if s("alg").is_none_or(|a| key.is_for(a)) {
            out.push(key);
        }
    }
    Ok(out)
}

fn pem(text: &str) -> Result<Vec<Key>, String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(from) = rest.find("-----BEGIN ") {
        let body = &rest[from + 11..];
        let bad = || "the PEM text cannot be read".to_string();
        let (label, body) = body.split_once("-----").ok_or_else(bad)?;
        let (b64, after) = body.split_once(&format!("-----END {}-----", label)).ok_or_else(bad)?;
        if label != "PUBLIC KEY" && label != "RSA PUBLIC KEY" {
            return Err("give public keys only (BEGIN PUBLIC KEY), no private key and no certificate".into());
        }
        let b64: Vec<u8> = b64.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'=').collect();
        let der = decode(&b64, |c| match c {
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        })
        .ok_or_else(bad)?;
        let is = if label == "RSA PUBLIC KEY" { pkcs1(&der).ok_or_else(bad)?? } else { spki(&der).ok_or_else(bad)?? };
        out.push(Key { kid: None, is });
        rest = after;
    }
    Ok(out)
}

/// One DER element with this tag: its content, and what follows.
fn der(b: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (&t, b) = b.split_first()?;
    let (&l, mut b) = b.split_first()?;
    let mut len = usize::from(l);
    if l >= 0x80 {
        let n = usize::from(l & 0x7F);
        if n == 0 || n > 2 || b.len() < n {
            return None;
        }
        len = b[..n].iter().fold(0, |a, x| a << 8 | usize::from(*x));
        b = &b[n..];
    }
    (t == tag && b.len() >= len).then(|| b.split_at(len))
}

/// RSAPublicKey: SEQUENCE { n, e }.
fn pkcs1(b: &[u8]) -> Option<Result<KeyIs, String>> {
    let (seq, _) = der(b, 0x30)?;
    let (n, rest) = der(seq, 0x02)?;
    let (e, _) = der(rest, 0x02)?;
    Some(rsa(n.to_vec(), e.to_vec()))
}

/// SubjectPublicKeyInfo: SEQUENCE { SEQUENCE { kind, curve }, key }.
fn spki(b: &[u8]) -> Option<Result<KeyIs, String>> {
    let (seq, _) = der(b, 0x30)?;
    let (alg, rest) = der(seq, 0x30)?;
    let (oid, params) = der(alg, 0x06)?;
    let (bits, _) = der(rest, 0x03)?;
    let key = bits.strip_prefix(&[0])?; // (no unused bits)
    match oid {
        // rsaEncryption
        [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01] => pkcs1(key),
        // id-ecPublicKey on prime256v1
        [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01] => {
            let curve = der(params, 0x06)?.0;
            Some(if curve == [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07] && key.len() == 65 && key[0] == 4 {
                Ok(KeyIs::P256(key.to_vec()))
            } else {
                Err("of the elliptic curves only P-256 (ES256), uncompressed".into())
            })
        }
        // id-Ed25519
        [0x2B, 0x65, 0x70] if key.len() == 32 => Some(Ok(KeyIs::Ed25519(key.to_vec()))),
        _ => Some(Err("a kind of key nadb does not run (RSA, P-256 and Ed25519)".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::KeyPair;

    fn b64(b: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut o = String::new();
        for c in b.chunks(3) {
            let n = c.iter().fold(0u32, |a, x| a << 8 | u32::from(*x)) << (8 * (3 - c.len()));
            (0..=c.len()).for_each(|i| o.push(A[(n >> (18 - 6 * i)) as usize & 63] as char));
        }
        o
    }

    const NOW: u64 = 1_800_000_000;
    const SECRET: &str = "a-secret-made-for-these-tests-only-0123";

    fn mapping(algorithm: &str, key: &str) -> Arc<Mapping> {
        let v = [("user_id", "sub"), ("path", "org.path"), ("n", "num"), ("yes", "flag"), ("list", "list"), ("dotted", "https://x.example/id")];
        Arc::new(Mapping { name: algorithm.into(), issuer: "iss".into(), audience: "app".into(), algorithm: algorithm.into(), key: key.into(), values: v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), role: None, role_claim: Some("role".into()), leeway: 30 })
    }

    fn body(extra: &str) -> String {
        format!("{{\"iss\":\"iss\",\"aud\":[\"other\",\"app\"],\"sub\":\"u1\",\"exp\":{}{}}}", NOW + 60, extra)
    }

    fn hs(head: &str, body: &str, secret: &[u8]) -> Token {
        let signed = format!("{}.{}", b64(head.as_bytes()), b64(body.as_bytes()));
        let sig = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, secret), signed.as_bytes());
        Token(format!("{}.{}", signed, b64(sig.as_ref())))
    }

    fn h(body: &str) -> Token {
        hs("{\"alg\":\"HS256\",\"typ\":\"JWT\"}", body, SECRET.as_bytes())
    }

    #[test]
    fn claims_become_values() {
        let m = [mapping("HS256", SECRET)];
        let c = check(&h(&body(",\"org\":{\"path\":\"O/A/\"},\"num\":42,\"flag\":true,\"list\":[1],\"role\":\"clerk\",\"https://x.example/id\":\"d\"")), &m, NOW).unwrap();
        let v: Vec<(&str, &str)> = c.claims.values.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        assert_eq!(v, [("dotted", "d"), ("n", "42"), ("path", "O/A/"), ("user_id", "u1"), ("yes", "true")]);
        assert_eq!((c.role.as_deref(), c.claims.until), (Some("clerk"), NOW + 90));
        let c = check(&h(&body(",\"num\":1.5,\"org\":\"x\"")), &m, NOW).unwrap();
        assert_eq!((c.claims.values.len(), c.role), (1, None));
    }

    fn why(t: &Token, m: &[Arc<Mapping>]) -> String {
        check(t, m, NOW).err().map_or("good".into(), |e| e.replace("the token was refused: ", ""))
    }

    #[test]
    fn what_is_refused() {
        let m = [mapping("HS256", SECRET)];
        let plain = body("");
        assert_eq!(why(&h(&plain), &m), "good");
        // Another key, no signature, a changed body, a changed header.
        assert_eq!(why(&hs("{\"alg\":\"HS256\"}", &plain, b"another secret of thirty-two bytes!!"), &m), "its signature is wrong");
        let good = h(&plain);
        let mut p: Vec<&str> = good.0.split('.').collect();
        assert_eq!(why(&Token(format!("{}.{}.", p[0], p[1])), &m), "its signature is wrong");
        let other = b64(plain.replace("u1", "u2").as_bytes());
        p[1] = &other;
        assert_eq!(why(&Token(p.join(".")), &m), "its signature is wrong");
        let half = &good.0[..good.0.len() - 4];
        assert_eq!(why(&Token(half.into()), &m), "its signature is wrong");
        // alg none, in any writing, signed or not.
        for alg in ["none", "None", "NONE", "nOnE", "", "hs256", "HS384", "RS256"] {
            let t = hs(&format!("{{\"alg\":\"{}\"}}", alg), &plain, SECRET.as_bytes());
            assert_eq!(why(&t, &m), "its algorithm is not the one of the token mapping", "{}", alg);
            let empty = Token(format!("{}.", t.0.rsplit_once('.').unwrap().0));
            assert_ne!(why(&empty, &m), "good");
        }
        assert_eq!(why(&hs("{}", &plain, SECRET.as_bytes()), &m), "it names no algorithm");
        assert_eq!(why(&hs("{\"alg\":\"HS256\",\"crit\":[\"x\"]}", &plain, SECRET.as_bytes()), &m), "it has extensions (crit) nadb does not know");
        // Names twice, too deep, no JSON, something behind it.
        for b in ["{\"iss\":\"iss\",\"iss\":\"iss\",\"aud\":\"app\",\"exp\":9999999999}".to_string(), format!("{{\"iss\":\"iss\",\"aud\":\"app\",\"exp\":9999999999,\"x\":{}{}}}", "[".repeat(40), "]".repeat(40)), "[]".into(), "x".into(), String::new(), format!("{}{{}}", plain), "{\"iss\":\"iss\"".into(), "{\"a\":\"\\ud800\\u0000\"".into()] {
            assert_eq!(why(&h(&b), &m), "it cannot be read", "{}", b);
        }
        // Claims.
        let no_map = "no token mapping is for its issuer and audience";
        assert_eq!(why(&h(&plain.replace("\"iss\"", "\"is\"")), &m), "it names no issuer");
        assert_eq!(why(&h(&plain.replace("\"iss\":\"iss\"", "\"iss\":\"evil\"")), &m), no_map);
        assert_eq!(why(&h(&plain.replace("\"app\"", "\"apps\"")), &m), no_map);
        assert_eq!(why(&h(&plain.replace("[\"other\",\"app\"]", "{\"app\":1}")), &m), no_map);
        let exp = |e: &str| h(&plain.replace(&(NOW + 60).to_string(), e));
        assert_eq!(why(&exp(&(NOW - 29).to_string()), &m), "good"); // (the leeway)
        assert_eq!(why(&exp(&(NOW - 30).to_string()), &m), "it has expired");
        assert_eq!(why(&exp("1.7e9"), &m), "it has expired");
        for e in ["-5", "\"9999999999\"", "null", "1e999"] {
            assert_eq!(why(&exp(e), &m), "it cannot be read", "{}", e);
        }
        assert_eq!(why(&h(&plain.replace("\"exp\"", "\"exq\"")), &m), "it has no time it expires (exp)");
        assert_eq!(why(&h(&body(&format!(",\"nbf\":{}", NOW + 30))), &m), "good");
        assert_eq!(why(&h(&body(&format!(",\"nbf\":{}", NOW + 31))), &m), "it is not valid yet (nbf)");
        assert_eq!(why(&h(&body(",\"role\":5")), &m), "its role is no name");
        // Not even a token.
        assert_eq!(why(&good, &[]), no_map);
        let huge = format!("{}.b.c", "a".repeat(MAX_TOKEN));
        for t in ["", "a", "a.b", "a.b.c.d", "a.b.c d", "a.b.c\n", "a.b.c=", "a.b.'", huge.as_str()] {
            assert!(Token::new(t).is_none(), "{:?}", t.get(..20));
        }
        assert_eq!(format!("{:?}", good), "Token(...)");
    }

    #[test]
    fn remembered_until_it_expires_or_the_mapping_changes() {
        let m = [mapping("HS256", SECRET)];
        let t = h(&body(",\"jti\":\"cache\""));
        assert!(check(&t, &m, NOW).is_ok());
        // (The same one, read again from the tables.)
        assert!(check(&t, &[mapping("HS256", SECRET)], NOW).is_ok());
        assert!(check(&t, &m, NOW + 90).is_err());
        assert!(check(&t, &m, NOW).is_ok());
        assert!(check(&t, &[mapping("HS256", "another secret of thirty-two bytes!!")], NOW).is_err());
        assert!(check(&t, &m, NOW).is_ok());
        assert!(check(&t, &[], NOW).is_err());
    }

    /// The public half of a key that was made for this test and thrown away
    /// (ring makes no RSA keys), and what it signed: body("") under
    /// `{"alg":"RS256"}`.
    const RSA_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA419FTBzwm6xLLwUw/qI5\nVuHrrO3eCeKmqWQ4GUCebwh3+nH0Z9SkHhtt2RjhUGcucKl5m8/lXU0JrGou9nPb\nGhCsyuMKVu4I5cTlB1fXSkJQKrPQ/uuMaVb3TwyQqnVFXVFIgMteIZT0CcVLhJVN\nHbLouJgf0XtDOUi2/bLAcyVJCcTC7zmDGTSTAN93a+hhowXhvAvapoBbaMJ5HHTF\n7Wc3I7m4EaC426wyX1ZK3m8vBQvkVvTUoFReut51bjSDkOw9TGxdYjc1lDjAlgXQ\nh2VpPF/pHXytrL5WMMyT4zMCxuFiD3wudEJgWhg4uBKNqGoDl0+lGanEvLavTkxu\n/wIDAQAB\n-----END PUBLIC KEY-----\n";
    const RSA_SIGNED: &str = "q44K7yXUVgW3q2yFzX-Bn2gyxtU39L-132IkKfm5IVJ6vNAP3B1e55G5TQI0q9nBcoYCcqmpS0xOpkwSX_cyE7zB7FG8HMMW4hU5p7Z0JvIq8tZLk41pjY5KOrTbfsHQMh3wVxnjo0lM0Tcd5xyRY_grnrWNaprXG0GPwGeb0zov0BymneNlxarPyp0XLiAyG170PxO9MbrVrbM0g3kiiSWxYOpU0bXgOXOnL_oBYVQLdONdHAAp92VH9sMww3EqKlB2kdWQgiQxXFH4rBi1gLhC7glrZm6VZiFEEKlPhLe6LJ8jD2gAOGly5QJcJomvmU9DhcuWkIia0CShRjbS1A";

    fn pem_of(der: &[u8]) -> String {
        let b = b64(der).replace('-', "+").replace('_', "/");
        let pad = "=".repeat((4 - b.len() % 4) % 4);
        let text = b + &pad;
        let lines: Vec<&str> = (0..text.len().div_ceil(64)).map(|i| &text[i * 64..text.len().min(i * 64 + 64)]).collect();
        format!("-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n", lines.join("\n"))
    }

    fn seq(tag: u8, inner: &[u8]) -> Vec<u8> {
        let n = inner.len();
        let len = if n < 128 { vec![n as u8] } else if n < 256 { vec![0x81, n as u8] } else { vec![0x82, (n >> 8) as u8, n as u8] };
        [vec![tag], len, inner.to_vec()].concat()
    }

    /// SubjectPublicKeyInfo.
    fn info(alg: &[u8], key: &[u8]) -> Vec<u8> {
        seq(0x30, &[seq(0x30, alg), seq(3, &[&[0], key].concat())].concat())
    }

    #[test]
    fn public_keys() {
        let rng = SystemRandom::new();
        let signed = |alg: &str, kid: &str| format!("{}.{}", b64(format!("{{\"alg\":\"{}\"{}}}", alg, kid).as_bytes()), b64(body("").as_bytes()));
        let rsa_token = Token(format!("{}.{}", signed("RS256", ""), RSA_SIGNED));
        let rsa_pem = RSA_PEM.to_string();
        let rsa_der = decode(RSA_PEM.lines().filter(|l| !l.starts_with('-')).collect::<String>().trim_end_matches('=').as_bytes(), |c| match c { b'+' => Some(62), b'/' => Some(63), _ => None }).unwrap();
        let ec = signature::EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, signature::EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap().as_ref(), &rng).unwrap();
        let with_ec = |s: String| Token(format!("{}.{}", s, b64(ec.sign(&rng, s.as_bytes()).unwrap().as_ref())));
        let ec_pem = pem_of(&info(&[&[6, 7, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 2, 1][..], &[6, 8, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 3, 1, 7]].concat(), ec.public_key().as_ref()));
        let ed = signature::Ed25519KeyPair::from_pkcs8(signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap().as_ref()).unwrap();
        let with_ed = |s: String| Token(format!("{}.{}", s, b64(ed.sign(s.as_bytes()).as_ref())));
        let ed_pem = pem_of(&info(&[6, 3, 0x2B, 0x65, 0x70], ed.public_key().as_ref()));
        let KeyIs::Rsa(n, e) = pkcs1(&rsa_der[24..]).unwrap().unwrap() else { panic!() };
        let point = ec.public_key().as_ref();
        let jwks = format!(
            "{{\"keys\":[{{\"kty\":\"RSA\",\"kid\":\"r\",\"use\":\"sig\",\"n\":\"{}\",\"e\":\"{}\"}},{{\"kty\":\"EC\",\"crv\":\"P-256\",\"kid\":\"e\",\"x\":\"{}\",\"y\":\"{}\"}},{{\"kty\":\"OKP\",\"crv\":\"Ed25519\",\"x\":\"{}\"}},{{\"kty\":\"EC\",\"crv\":\"P-521\"}}]}}",
            b64(&n), b64(&e), b64(&point[1..33]), b64(&point[33..]), b64(ed.public_key().as_ref())
        );
        for key in [&rsa_pem, &jwks, &format!("{}{}", ec_pem, rsa_pem)] {
            assert_eq!(why(&rsa_token, &[mapping("RS256", key)]), "good");
        }
        for key in [&ec_pem, &jwks] {
            assert_eq!(why(&with_ec(signed("ES256", "")), &[mapping("ES256", key)]), "good");
        }
        for key in [&ed_pem, &jwks] {
            assert_eq!(why(&with_ed(signed("EdDSA", "")), &[mapping("EdDSA", key)]), "good");
        }
        assert_eq!(why(&with_ec(signed("ES256", ",\"kid\":\"e\"")), &[mapping("ES256", &jwks)]), "good");
        assert_eq!(why(&with_ec(signed("ES256", ",\"kid\":\"r\"")), &[mapping("ES256", &jwks)]), "its signature is wrong");
        // The public key as the secret of HS256: the mapping says RS256.
        let swapped = hs("{\"alg\":\"HS256\"}", &body(""), rsa_pem.as_bytes());
        assert_eq!(why(&swapped, &[mapping("RS256", &rsa_pem)]), "its algorithm is not the one of the token mapping");
        // Also with the header of RS256, and a key put into the token.
        assert_eq!(why(&hs("{\"alg\":\"RS256\"}", &body(""), rsa_pem.as_bytes()), &[mapping("RS256", &rsa_pem)]), "its signature is wrong");
        let own = format!(",\"jwk\":{{\"kty\":\"EC\",\"crv\":\"P-256\",\"x\":\"{}\",\"y\":\"{}\"}}", b64(&point[1..33]), b64(&point[33..]));
        let foreign = signature::EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, signature::EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap().as_ref(), &rng).unwrap();
        let foreign = foreign.public_key().as_ref().to_vec();
        let foreign_pem = pem_of(&info(&[&[6, 7, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 2, 1][..], &[6, 8, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 3, 1, 7]].concat(), &foreign));
        assert_eq!(why(&with_ec(signed("ES256", &own)), &[mapping("ES256", &foreign_pem)]), "its signature is wrong");
        // An all-zero signature of ES256.
        assert_eq!(why(&Token(format!("{}.{}", signed("ES256", ""), b64(&[0; 64]))), &[mapping("ES256", &ec_pem)]), "its signature is wrong");
        // Keys a mapping does not take.
        let private = RSA_PEM.replace("PUBLIC", "PRIVATE");
        for (alg, key, says) in [
            ("HS256", rsa_pem.as_str(), "takes a secret"),
            ("HS256", jwks.as_str(), "takes a secret"),
            ("HS256", "short", "32 bytes"),
            ("RS256", SECRET, "takes a public key"),
            ("RS256", ec_pem.as_str(), "none of the keys"),
            ("ES256", rsa_pem.as_str(), "none of the keys"),
            ("RS256", private.as_str(), "public keys only"),
            ("RS256", "-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----", "cannot be read"),
            ("RS256", "-----BEGIN PUBLIC KEY-----", "cannot be read"),
            ("RS256", "{\"keys\":[{\"kty\":\"RSA\",\"n\":\"AQAB\",\"e\":\"AQAB\"}]}", "2048"),
            ("EdDSA", "{\"kty\":\"OKP\",\"crv\":\"Ed25519\",\"x\":\"AA\",\"d\":\"AA\"}", "private"),
            ("RS256", "{\"keys\":[]}", "none of the keys"),
        ] {
            let e = keys(&mapping(alg, key)).err().unwrap_or_default();
            assert!(e.contains(says), "{} {}: {}", alg, says, e);
        }
        let weak = format!("{{\"kty\":\"RSA\",\"n\":\"{}\",\"e\":\"AQ\"}}", b64(&n));
        assert!(keys(&mapping("RS256", &weak)).is_err());
    }
}
