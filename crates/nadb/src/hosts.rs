//! Which account a login is for (doc 06 section 2): of those with the name,
//! the one whose host fits where the client is, and says it most closely, in
//! MySQL 8.0's order as measured. It is chosen before the password is looked
//! at, and no other is tried after it.

use std::cmp::Ordering;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// What a host of an account says.
enum Host {
    Address(Ipv4Addr),
    /// `address/bits`, or `address/mask` (then `masked`).
    Net { at: u32, mask: u32, masked: bool },
    /// Compared as text, with `%` and `_`.
    Text,
}

fn number(t: &str) -> Option<u32> {
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) { None } else { t.parse().ok() }
}

/// Four numbers with dots between (`010` is 10, not 8).
fn v4(t: &str) -> Option<Ipv4Addr> {
    let p: Vec<u8> = t.split('.').map(|n| number(n)?.try_into().ok()).collect::<Option<_>>()?;
    <[u8; 4]>::try_from(p).ok().map(Ipv4Addr::from)
}

/// None: like a network, but none: no address is in it.
fn read(host: &str) -> Option<Host> {
    if let Some(a) = v4(host) {
        return Some(Host::Address(a));
    }
    let Some((at, net)) = host.split_once('/') else { return Some(Host::Text) };
    let at = u32::from(v4(at)?);
    let (mask, masked) = match number(net) {
        Some(bits) if bits <= 32 => (u32::MAX.checked_shl(32 - bits).unwrap_or(0), false),
        Some(_) => return None,
        None => (u32::from(v4(net)?), true),
    };
    // (The ones first, and none of the address outside of them.)
    (mask.leading_ones() == mask.count_ones() && (!masked || mask != 0) && at & !mask == 0).then_some(Host::Net { at, mask, masked })
}

/// `text` like `pattern`: % is any text, _ one character, \ takes the next
/// as it is.
fn like(text: &[u8], pattern: &[u8]) -> bool {
    let (mut t, mut p, mut back) = (0, 0, None);
    loop {
        let fits = match pattern.get(p) {
            Some(b'%') => {
                back = Some((t, p));
                p += 1;
                continue;
            }
            Some(b'_') if t < text.len() => Some(1),
            Some(b'\\') if t < text.len() && pattern.get(p + 1).is_some_and(|c| c.eq_ignore_ascii_case(&text[t])) => Some(2),
            Some(c) if text.get(t).is_some_and(|x| x.eq_ignore_ascii_case(c)) => Some(1),
            None if t == text.len() => return true,
            _ => None,
        };
        match (fits, back) {
            (Some(n), _) => (t, p) = (t + 1, p + n),
            (None, Some((at, star))) if at < text.len() => {
                back = Some((at + 1, star));
                (t, p) = (at + 1, star + 1);
            }
            _ => return false,
        }
    }
}

/// The names of a client's address. This machine's own is localhost too; no
/// other name is looked up (whoever answers for its address chose that).
fn names(ip: IpAddr) -> (String, Option<&'static str>) {
    let ip = ip.to_canonical();
    let own = ip == IpAddr::V4(Ipv4Addr::LOCALHOST) || ip == IpAddr::V6(Ipv6Addr::LOCALHOST);
    (ip.to_string(), own.then_some("localhost"))
}

/// As USER() and "Access denied" say where a client is.
pub fn name(ip: IpAddr) -> String {
    let (text, own) = names(ip);
    own.map_or(text, String::from)
}

/// May a client at `ip` log in to an account with this host?
pub fn fits(host: &str, ip: IpAddr) -> bool {
    let (text, own) = names(ip);
    match read(host) {
        None => false,
        Some(Host::Address(a)) => ip.to_canonical() == IpAddr::V4(a),
        Some(Host::Net { at, mask, .. }) => matches!(ip.to_canonical(), IpAddr::V4(a) if u32::from(a) & mask == at),
        Some(Host::Text) => host.is_empty() || [Some(text.as_str()), own].into_iter().flatten().any(|n| like(n.as_bytes(), host.as_bytes())),
    }
}

/// An address that an account with this host may log in from, for what it
/// runs here without a client (events). None: none was found.
pub fn address_of(host: &str) -> Option<IpAddr> {
    let here = IpAddr::from([127, 0, 0, 1]);
    let some = match read(host)? {
        _ if fits(host, here) => vec![here],
        Host::Address(a) => vec![IpAddr::V4(a)],
        Host::Net { at, .. } => [at, at + 1].map(|a| IpAddr::V4(a.into())).to_vec(),
        Host::Text => ["1", "1.1", "1.1.1", "1:1", ":1"].iter().filter_map(|t| host.replace('%', t).replace('_', "1").parse().ok()).collect(),
    };
    some.into_iter().find(|ip| fits(host, *ip))
}

/// Is there no address at all that it fits? (A name: nadb looks none up.)
pub fn never(host: &str) -> bool {
    match read(host) {
        None => true,
        Some(Host::Text) if host.contains(['%', '_']) => {
            let plain = host.bytes().all(|b| b.is_ascii_hexdigit() || b".:%_\\".contains(&b));
            !plain && !like(b"localhost", host.as_bytes())
        }
        // (An IPv6 address as it is written in full or short: one way counts.)
        Some(Host::Text) => !(host.is_empty() || host.eq_ignore_ascii_case("localhost") || host.parse::<Ipv6Addr>().is_ok_and(|a| a.to_string() == host && a.to_ipv4_mapped().is_none())),
        _ => false,
    }
}

/// MySQL's order: addresses; networks as address/bits, the widest first (so
/// it is, /8 before /24); as address/mask, the narrowest first; then by how
/// far the first % or _ is; `%`; no host. Those it leaves open: by the text.
fn order(a: &str, b: &str) -> Ordering {
    let key = |h: &str| -> (u8, i64) {
        // (Four numbers and more after them stand with the addresses.)
        let digits = h.len() - h.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.').len();
        match read(h) {
            Some(Host::Address(_)) => (0, 0),
            Some(Host::Net { at, mask, masked }) if at != 0 => if masked { (3, -(mask as i64)) } else { (2, mask as i64) },
            Some(Host::Text) if v4(&h[..digits]).is_some() => (1, 0),
            _ => (4, match h.find(['%', '_']) {
                _ if h.is_empty() => 2,
                _ if h == "%" => 1,
                Some(at) => -(at.min(126) as i64 + 1),
                None => -128,
            }),
        }
    };
    key(a).cmp(&key(b)).then_with(|| a.cmp(b))
}

/// The account that a login with this name from `ip` is for. Nobody without
/// a name: there are no anonymous users.
pub fn choose<'a, T>(accounts: &'a [T], who: impl Fn(&T) -> (&str, &str), user: &str, ip: IpAddr) -> Option<&'a T> {
    if user.is_empty() {
        return None;
    }
    accounts.iter().filter(|a| who(a).0 == user && fits(who(a).1, ip)).min_by(|a, b| order(who(a).1, who(b).1))
}

pub fn ended(me: &nadb_sql::acl::Who, ip: IpAddr) -> String {
    format!("Access denied for user '{}'@'{}': '{}'@'{}', the account of this connection, is no longer the one for this address, or was made anew: connect again", me.0, name(ip), me.0, me.1)
}

/// Is `me` still the account of `acl` that a login from `ip` would get? One
/// made since may say the host more closely: then what was opened with `me`
/// goes on no more, or the narrower account could be walked around. `born`
/// (acl.rs): and not another one that was made under the same name.
pub fn still(acl: &nadb_sql::acl::Acl, me: &nadb_sql::acl::Who, born: Option<&str>, ip: IpAddr) -> Result<(), String> {
    let all: Vec<_> = acl.accounts.iter().filter(|a| a.1.exists).map(|a| a.0).collect();
    match choose(&all, |w| (&w.0, &w.1), &me.0, ip) {
        Some(w) if *w == me && born.is_none_or(|b| acl.accounts[me].born == b) => Ok(()),
        _ => Err(ended(me, ip)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hosts that win one after the other, and those that never do.
    fn wins(ip: &str, hosts: &[&str]) -> (Vec<String>, Vec<String>) {
        let ip: IpAddr = ip.parse().unwrap();
        let mut left: Vec<(String, String)> = hosts.iter().map(|h| ("u".into(), h.to_string())).collect();
        let mut out = Vec::new();
        while let Some(h) = choose(&left, |a| (&a.0, &a.1), "u", ip).map(|a| a.1.clone()) {
            left.retain(|a| a.1 != h);
            out.push(h);
        }
        (out, left.into_iter().map(|a| a.1).collect())
    }

    /// All as MySQL 8.0.45 answered, but for the order among equals.
    #[test]
    fn the_host_that_says_it_most_closely_wins() {
        let order = ["127.0.5.007", "127.0.5.7", "127.0.0.0/8", "127.0.0.0/16", "127.0.4.0/22", "127.0.5.0/24", "127.0.5.6/31", "127.0.5.7/32", "127.0.5.7/255.255.255.255", "127.0.5.0/255.255.255.0", "127.0.0.0/255.255.0.0", "0.0.0.0/0", "127.0.5.%", "127.0.5._", "127.0.%.7", "127.%", "%%", "%.7", "%27.0.5.7", "_%", "_27.0.5.7", "%", ""];
        let not = ["0.0.0.0/0.0.0.0", "127.0.5.0/255.0.255.0", "127.0.5.7/16", "127.0.5.7/255.255.0.0", "127.0.5.8", "localhost", "local%", "127.0.5.0/33", "0.0.0.0/8", "127.0.0.0/1", "127.0.5.0/24x", "127.0.5.7/", "127.0.5.7/0", "127.0.5.7/-1", "127.0.5", "127.0.5.7.", "383.0.5.7", "127.0.5.0/255.255.255", "some.example.org", "%.example.org"];
        for turn in 0..2 {
            let mut all: Vec<&str> = order.iter().chain(&not).copied().collect();
            if turn == 1 { all.reverse() }
            let (won, mut lost) = wins("127.0.5.7", &all);
            assert_eq!(won, order);
            lost.sort();
            let mut not = not.to_vec();
            not.sort();
            assert_eq!(lost, not);
        }
        assert_eq!(wins("127.0.5.71", &["%", "127.0.5.64/26", "127.0.5.7%", "127.0.5.7", "127.0.5.71"]).0, ["127.0.5.71", "127.0.5.7%", "127.0.5.64/26", "%"]);
    }

    #[test]
    fn this_machine_is_localhost() {
        assert_eq!(wins("127.0.0.1", &["%", "localhost", "127.0.0.1", "local%", "127.0.0.%", "127.0.0.1/32", "loc_lhost", "%host", "127.0.0.0/8", "::1"]), (["127.0.0.1", "127.0.0.0/8", "127.0.0.1/32", "localhost", "127.0.0.%", "local%", "loc_lhost", "%host", "%"].map(String::from).to_vec(), vec!["::1".into()]));
        assert_eq!(wins("::1", &["%", "localhost", "::1", "::%", "%:1", "local%", "127.0.0.1", "::/0", "::1/128", "0:0:0:0:0:0:0:1"]).0, ["::1", "localhost", "local%", "::%", "%:1", "%"]);
        assert_eq!(wins("127.0.0.2", &["localhost", "local%", "127.%"]).0, ["127.%"]);
        assert_eq!((name("::1".parse().unwrap()), name("::ffff:127.0.0.1".parse().unwrap()), name("::ffff:192.0.2.9".parse().unwrap())), ("localhost".into(), "localhost".into(), "192.0.2.9".into()));
        // An IPv4 address in an IPv6 one is that IPv4 address.
        assert_eq!(wins("::ffff:192.0.2.9", &["192.0.2.%", "::ffff:%", "::ffff:192.0.2.9", "192.0.2.9", "%"]).0, ["192.0.2.9", "192.0.2.%", "%"]);
        assert_eq!(wins("2001:db8::7", &["2001:db8::%", "2001:DB8::7", "%", "2001:db8::/32", "2001:db8:0::7"]).0, ["2001:DB8::7", "2001:db8::%", "%"]);
    }

    #[test]
    fn one_made_again_is_another_account() {
        use nadb_sql::acl::{born, Acl, USERS};
        let acl = |created: &str, id: &str| Acl::build(&mut |t, _| Ok((t == USERS).then(|| vec![["a", "%", "x", created, id].map(String::from).to_vec()]))).unwrap();
        let (me, ip, id, day) = (("a".to_string(), "%".to_string()), "192.0.2.1".parse().unwrap(), "1".repeat(16), "2026-01-01 00:00:00");
        let mine = born(day, &(id.clone() + &"2".repeat(16)));
        for (created, now, same) in [(day, id.clone() + &"2".repeat(16), true), (day, id.clone() + &"3".repeat(16), true), (day, "3".repeat(32), false), (day, String::new(), false), ("2026-01-01 00:00:01", id + &"2".repeat(16), false)] {
            assert_eq!(still(&acl(created, &now), &me, Some(&mine), ip).is_ok(), same, "{} {}", created, now);
            assert!(still(&acl(created, &now), &me, None, ip).is_ok());
        }
        // From before there were ids: also with its first new password since.
        assert_eq!((born(day, ""), born(day, "")), (born(day, &"3".repeat(16)), format!("/{}", day)));
    }

    #[test]
    fn hosts_that_fit_no_address() {
        for h in ["app.example.org", "%.example.org", "192.0.2.7/8", "192.0.2.0/33", "192.0.2.0/255.0.255.0", "192.0.2", "2001:db8::/32", "0:0:0:0:0:0:0:1", "::ffff:192.0.2.1"] {
            assert!(never(h), "{}", h);
        }
        for h in ["%", "", "localhost", "LOCAL%", "192.0.2.7", "192.0.0.0/8", "192.0.0.0/255.0.0.0", "0.0.0.0/0", "192.0.2.%", "192.0.2.1_", "::1", "2001:db8::%", "%.7"] {
            assert!(!never(h), "{}", h);
        }
    }

    #[test]
    fn nobody_without_a_name_and_no_long_search() {
        assert!(choose(&[("", "%")], |a| *a, "", "192.0.2.1".parse().unwrap()).is_none());
        assert!(choose(&[("a", "%")], |a| *a, "A", "192.0.2.1".parse().unwrap()).is_none());
        assert!(!like(b"2001:db8:1111:2222:3333:4444:5555:6666", &[b"%1".repeat(120), b"x".to_vec()].concat()));
        for (t, p, yes) in [("", "", true), ("", "%", true), ("a", "", false), ("abc", "a%c", true), ("abcb", "a%c", false), ("a%", "a\\%", true), ("ab", "a\\%", false), ("ab", "a_", true), ("a", "a_", false), ("aXbXc", "%X_", true)] {
            assert_eq!(like(t.as_bytes(), p.as_bytes()), yes, "{} {}", t, p);
        }
    }
}
