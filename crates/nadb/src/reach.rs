//! What a setup asks of the nodes together: can they reach each other before
//! anything is installed (`nadb reach`), do all answer and does one lead
//! (`nadb wait`), and the first account (`nadb account new`).

use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use nadb_core::NodeKind;

use crate::cluster::Member;
use crate::install::Said;
use crate::json::{obj, J};

/// What a port says that is only open to be found.
fn hello(run: &str, id: u32) -> String {
    format!("nadb reach {} {}\n", run, id)
}

fn both(m: &Member) -> [(&'static str, u16); 2] {
    [("peer", m.peer_port), ("client", m.client_port)]
}

/// Open the two ports of node `me` until stdin ends (or a minute is over:
/// whoever asked for it may be gone). Prints a line once they are open.
pub fn listen(me: &Member, run: &str) -> Result<Said, String> {
    let ip = if crate::link::is_loopback(&me.client_addr()) { me.host.as_str() } else { "0.0.0.0" };
    let mut busy = Vec::new();
    for (what, port) in both(me) {
        match TcpListener::bind((ip, port)) {
            Ok(l) => {
                let say = hello(run, me.id);
                let serve = move || {
                    for mut s in l.incoming().flatten() {
                        let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
                        let _ = s.write_all(say.as_bytes());
                    }
                };
                std::thread::Builder::new().stack_size(256 << 10).spawn(serve).map_err(|e| e.to_string())?;
            }
            // (Of a node that is running already: it answers itself.)
            Err(e) => busy.push(J::from(format!("{} port {}: {}", what, port, e))),
        }
    }
    println!("{}", obj([("ok", true.into()), ("busy", busy.into())]));
    let _ = std::io::stdout().flush();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let _tx = tx;
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
    });
    let _ = rx.recv_timeout(Duration::from_secs(60));
    Ok((String::new(), obj([("ok", true.into())])))
}

/// Try the ports of all others.
pub fn look(members: &[Member], me: u32, run: &str) -> Said {
    let tried: Vec<(u32, &str, u16, Result<bool, String>)> = std::thread::scope(|s| {
        let all: Vec<_> = members.iter().filter(|m| m.id != me).flat_map(|m| both(m).map(|(what, port)| (m, what, port))).map(|(m, what, port)| (m.id, what, port, s.spawn(move || knock(&m.host, port, &hello(run, m.id))))).collect();
        all.into_iter().map(|(id, what, port, t)| (id, what, port, t.join().unwrap_or_else(|_| Err("no answer".into())))).collect()
    });
    let mut text = String::new();
    let ports = tried.iter().map(|(id, what, port, r)| {
        let said = match r {
            Ok(true) => "open".to_string(),
            Ok(false) => "something else answers there".to_string(),
            Err(e) => e.clone(),
        };
        text += &format!("node {} {} port {}: {}\n", id, what, port, said);
        // `ours`: it was the one that was opened for this.
        obj([("node", (*id as u64).into()), ("what", (*what).into()), ("port", (*port as u64).into()), ("open", r.is_ok().into()), ("ours", (*r == Ok(true)).into()), ("said", said.into())])
    });
    let ports = ports.collect::<Vec<_>>();
    (text, obj([("ok", true.into()), ("ports", ports.into())]))
}

fn knock(host: &str, port: u16, want: &str) -> Result<bool, String> {
    let at = format!("{}:{}", host, port).to_socket_addrs().ok().and_then(|mut a| a.next()).ok_or_else(|| format!("the name {} is not known there", host))?;
    let s = TcpStream::connect_timeout(&at, Duration::from_secs(3)).map_err(|e| match e.kind() {
        std::io::ErrorKind::TimedOut => "no answer (3 s): a firewall between them?".to_string(),
        std::io::ErrorKind::ConnectionRefused => "refused: a firewall there, or the address is another machine's".to_string(),
        _ => e.to_string(),
    })?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let mut said = String::new();
    let _ = std::io::BufReader::new(s.take(200)).read_line(&mut said);
    Ok(said == want)
}

/// Until all nodes answer and agree on one that leads. `write`: then also
/// write something and read it back from every node with data.
pub fn wait(members: &[Member], secs: u64, write: bool) -> Result<Said, String> {
    let until = Instant::now() + Duration::from_secs(secs);
    let (leader, roles) = loop {
        let said: Vec<(u32, Result<String, String>)> = std::thread::scope(|s| {
            let all: Vec<_> = members.iter().map(|m| (m.id, s.spawn(|| crate::request_wait(&m.client_addr(), "STATUS", Duration::from_secs(3)).map_err(|e| e.to_string())))).collect();
            all.into_iter().map(|(id, t)| (id, t.join().unwrap_or_else(|_| Err("no answer".into())))).collect()
        });
        match agreed(&said) {
            Ok(l) => break l,
            Err(e) if Instant::now() > until => return Err(format!("{} ({} s)", e, secs)),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    if write {
        round(members, until)?;
    }
    let text = roles.iter().map(|(id, r)| format!("node {}: {}\n", id, r)).collect();
    let nodes: Vec<J> = roles.into_iter().map(|(id, r)| obj([("id", (id as u64).into()), ("role", r.into())])).collect();
    Ok((text, obj([("ok", true.into()), ("leader", (leader as u64).into()), ("nodes", nodes.into())])))
}

type Roles = Vec<(u32, String)>;

/// Who leads, if every node answered and says the same.
fn agreed(said: &[(u32, Result<String, String>)]) -> Result<(u32, Roles), String> {
    let mut roles = Vec::new();
    for (id, r) in said {
        let r = r.as_ref().map_err(|e| format!("node {} does not answer: {}", id, e))?;
        roles.push((*id, crate::field(r, "role").unwrap_or("?").to_string()));
    }
    let leads: Vec<u32> = roles.iter().filter(|r| r.1 == "peacekeeper").map(|r| r.0).collect();
    let [one] = leads[..] else { return Err("all nodes answer, and they have not agreed on one that leads".into()) };
    let terms: Vec<_> = said.iter().map(|(_, r)| r.as_ref().ok().and_then(|r| crate::field(r, "term"))).collect();
    if terms.iter().any(|t| *t != terms[0]) {
        return Err("all nodes answer, and they have not agreed on one that leads".into());
    }
    Ok((one, roles))
}

/// A key of our own: written, read from each node with data, deleted.
fn round(members: &[Member], until: Instant) -> Result<(), String> {
    let key = format!("nadb-setup-{:x}", crate::server::random_seed());
    let r = crate::simple_request(members, &format!("PUT instant {} there", key)).unwrap_or_default();
    if crate::field(&r, "ok") != Some("true") {
        return Err(format!("a first write failed: {}", crate::field(&r, "detail").or(crate::field(&r, "error")).unwrap_or("no answer")));
    }
    for m in members.iter().filter(|m| m.kind == NodeKind::Data) {
        while !crate::request(&m.client_addr(), &format!("GET {}", key)).is_ok_and(|r| crate::field(&r, "found") == Some("true")) {
            if Instant::now() > until {
                return Err(format!("what was written does not reach node {}", m.id));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    crate::simple_request(members, &format!("DEL default {}", key));
    Ok(())
}

/// The first account of a cluster, over the MySQL port of this machine's node.
pub fn account(mysql: Option<&str>, user: &str, password: &str) -> Result<Said, String> {
    good_user(user)?;
    if password.is_empty() || password.chars().any(char::is_control) {
        return Err("a password is needed, on one line".into());
    }
    let port = mysql.and_then(|a| a.rsplit(':').next()?.parse().ok()).ok_or("this node has no MySQL port (mysql = ... in its settings)")?;
    let until = Instant::now() + Duration::from_secs(10);
    let made = loop {
        match crate::check::named_account(port, user, password, "SELECT 1") {
            Ok((made, _)) => break made,
            Err(e) if Instant::now() > until => return Err(format!("the account was not made: {}. (If there are accounts already, only one of those can make more.)", e)),
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    };
    let text = if made { format!("The account {} is made; from now on the cluster asks for a login.\n", user) } else { format!("The account {} was there, with this password.\n", user) };
    Ok((text, obj([("ok", true.into()), ("made", made.into())])))
}

pub fn good_user(user: &str) -> Result<(), String> {
    let ok = !user.is_empty() && user.len() <= 32 && user.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
    if ok { Ok(()) } else { Err(format!("'{}': a name of up to 32 letters, digits and _ . -", user)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_leads_and_all_know() {
        let s = |role: &str, term: u64| Ok(format!("{{\"role\":\"{}\",\"term\":{}}}", role, term));
        assert_eq!(agreed(&[(0, s("follower", 2)), (1, s("peacekeeper", 2)), (2, s("witness", 2))]).unwrap().0, 1);
        assert!(agreed(&[(0, s("follower", 2)), (1, s("candidate", 2))]).unwrap_err().contains("not agreed"));
        assert!(agreed(&[(0, s("peacekeeper", 1)), (1, s("peacekeeper", 2))]).unwrap_err().contains("not agreed"));
        assert!(agreed(&[(0, s("follower", 1)), (1, s("peacekeeper", 2))]).unwrap_err().contains("not agreed"));
        assert!(agreed(&[(0, s("peacekeeper", 1)), (1, Err("refused".into()))]).unwrap_err().contains("node 1 does not answer"));
    }

    #[test]
    fn a_port_is_known_by_what_it_says() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            for say in [hello("r", 1), "something\n".into()] {
                l.accept().unwrap().0.write_all(say.as_bytes()).unwrap();
            }
        });
        assert_eq!(knock("127.0.0.1", port, &hello("r", 1)), Ok(true));
        assert_eq!(knock("127.0.0.1", port, &hello("r", 1)), Ok(false));
        t.join().unwrap();
        assert!(knock("127.0.0.1", port, "").unwrap_err().contains("refused"));
        assert!(good_user("a'b").is_err() && good_user("").is_err() && good_user("app_1").is_ok());
    }
}
