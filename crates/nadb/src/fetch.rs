//! HTTPS for `nadb upgrade` and the optional console release check.
//! The server's certificate is checked against the certificates that
//! this machine trusts; there is no way to leave that out.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};

/// Where systems keep them (Debian and Ubuntu; Fedora and its kin; SUSE).
const TRUSTED: [&str; 3] = ["/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/ca-bundle.pem"];
const HOPS: usize = 5;
/// For one connection, all of its file included.
const PATIENCE: Duration = Duration::from_secs(600);

pub struct Web {
    config: Arc<ClientConfig>,
    deadline: Option<Instant>,
}

struct Url {
    host: String,
    port: u16,
    path: String,
}

/// `https://HOST[:PORT]/PATH`, and nothing that could end up in another line
/// of the request.
fn url(u: &str) -> Result<Url, String> {
    let bad = || format!("{}: an address that begins with https:// is needed", u);
    let rest = u.strip_prefix("https://").ok_or_else(bad)?;
    if !rest.bytes().all(|b| b.is_ascii_graphic()) || rest.contains(['@', '#']) {
        return Err(bad());
    }
    let (at, path) = rest.find('/').map_or((rest, "/"), |i| rest.split_at(i));
    let (host, port) = match at.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| bad())?),
        None => (at, 443),
    };
    if host.is_empty() {
        return Err(bad());
    }
    Ok(Url { host: host.into(), port, path: path.into() })
}

/// The head of an answer: its status, and what a line of it says.
struct Head {
    status: u16,
    lines: Vec<(String, String)>,
}

impl Head {
    fn read(from: &mut impl Read) -> io::Result<Head> {
        let mut b = Vec::new();
        let mut one = [0];
        // (Byte by byte out of a decrypted buffer: what follows is the file.)
        while !b.ends_with(b"\r\n\r\n") {
            if b.len() > 64 << 10 || from.read(&mut one)? == 0 {
                return Err(io::Error::other("that is no answer of a web server"));
            }
            b.push(one[0]);
        }
        let text = String::from_utf8_lossy(&b);
        let mut l = text.lines();
        let status = l.next().filter(|l| l.starts_with("HTTP/1.")).and_then(|l| l.split(' ').nth(1)?.parse().ok());
        let lines = l.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.to_ascii_lowercase(), v.trim().to_string())).collect();
        Ok(Head { status: status.ok_or_else(|| io::Error::other("that is no answer of a web server"))?, lines })
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.lines.iter().find(|l| l.0 == name).map(|l| l.1.as_str())
    }
}

impl Web {
    /// With the certificates that this machine trusts ($SSL_CERT_FILE, or the system's).
    pub fn new() -> Result<Web, String> {
        let own = std::env::var("SSL_CERT_FILE").ok().filter(|f| !f.is_empty());
        let file = own.as_deref().or_else(|| TRUSTED.into_iter().find(|f| std::path::Path::new(f).exists()));
        let file = file.ok_or("this machine has no list of certificates it trusts (package ca-certificates). Install that, or fetch the file elsewhere and give it with --file")?;
        Web::trusting(file)
    }

    fn trusting(file: &str) -> Result<Web, String> {
        let mut roots = RootCertStore::empty();
        let certs = CertificateDer::pem_file_iter(file).map_err(|e| format!("{}: {}", file, e))?;
        roots.add_parsable_certificates(certs.flatten());
        if roots.is_empty() {
            return Err(format!("{}: no certificate in it", file));
        }
        let c = ClientConfig::builder_with_provider(crate::tls::crypto(false))
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Web { config: Arc::new(c), deadline: None })
    }

    /// A short deadline for the console, shared across all addresses.
    pub fn until(mut self, until: Instant) -> Self {
        self.deadline = Some(until);
        self
    }

    // The system resolver has its own timeout. A late answer must never
    // start a connection after the console check has given up.
    fn addresses(&self, host: &str, port: u16) -> io::Result<impl Iterator<Item = std::net::SocketAddr>> {
        let host = host.trim_matches(['[', ']']);
        let Some(until) = self.deadline else { return (host, port).to_socket_addrs() };
        let host = host.to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::limits::thread("release-dns", crate::server::SMALL_STACK, move || {
            let _ = tx.send((host.as_str(), port).to_socket_addrs());
        })?;
        rx.recv_timeout(crate::tls::left(until)?).map_err(|_| io::ErrorKind::TimedOut)?
    }

    /// Ask for `u`; the head of the answer, and the rest of it to be read.
    fn ask(&self, u: &str) -> Result<(Head, impl Read), String> {
        let Url { host, port, path } = url(u)?;
        let err = |e: io::Error| format!("{}: {}", host, e);
        let until = self.deadline.unwrap_or_else(|| Instant::now() + Duration::from_secs(30));
        let mut last = io::Error::other("no address");
        let mut sock = None;
        for a in self.addresses(&host, port).map_err(err)? {
            let mut wait = Duration::from_secs(10);
            if self.deadline.is_some() {
                wait = wait.min(crate::tls::left(until).map_err(err)?);
            }
            match TcpStream::connect_timeout(&a, wait) {
                Ok(s) => {
                    sock = Some(s);
                    break;
                }
                Err(e) => last = e,
            }
        }
        let sock = sock.ok_or_else(|| err(last))?;
        let io = |r: io::Result<()>| r.map_err(err);
        io(sock.set_read_timeout(Some(Duration::from_secs(30))))?;
        io(sock.set_write_timeout(Some(Duration::from_secs(30))))?;
        let name = ServerName::try_from(host.trim_matches(['[', ']']).to_string()).map_err(|e| format!("{}: {}", host, e))?;
        let s = crate::tls::dial(self.config.clone(), name, Arc::new(sock), until).map_err(err)?;
        // (Nothing about who asks: neither the version that runs nor the machine.)
        let at = if port == 443 { host.clone() } else { format!("{}:{}", host, port) };
        let request = format!("GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: nadb-upgrade\r\nAccept: */*\r\nConnection: close\r\n\r\n", path, at);
        let head = if let Some(until) = self.deadline {
            let mut timed = crate::link::Timed { s: &s, until };
            io(timed.write_all(request.as_bytes()))?;
            Head::read(&mut timed)
        } else {
            io((&s).write_all(request.as_bytes()))?;
            Head::read(&mut &s)
        }.map_err(err)?;
        Ok((head, s))
    }

    /// Where `u` leads to, without going there.
    pub fn leads_to(&self, u: &str) -> Result<String, String> {
        let (head, _) = self.ask(u)?;
        match (head.status, head.get("location")) {
            (300..=399, Some(to)) => Ok(to.into()),
            (s, _) => Err(format!("{}: the server answered {}, and not where the newest release is", u, s)),
        }
    }

    /// The file at `u` into `to`: all of it, or an error. At most `most` bytes.
    pub fn get(&self, u: &str, most: u64, to: &mut impl Write) -> Result<u64, String> {
        let mut at = u.to_string();
        for _ in 0..HOPS {
            let (head, mut body) = self.ask(&at)?;
            match head.status {
                200 => {
                    let size: u64 = head.get("content-length").and_then(|n| n.parse().ok()).ok_or_else(|| format!("{}: the server does not say how long the file is", u))?;
                    if size > most {
                        return Err(format!("{}: {} bytes is more than such a file has", u, size));
                    }
                    let (mut had, mut buf, until) = (0, vec![0; 64 << 10], Instant::now() + PATIENCE);
                    while had < size {
                        let n = body.read(&mut buf).map_err(|e| format!("{}: after {} of {} bytes: {}", u, had, size, e))?;
                        if n == 0 {
                            return Err(format!("{}: it ended after {} of {} bytes", u, had, size));
                        }
                        if Instant::now() > until {
                            return Err(format!("{}: only {} of {} bytes in {} s", u, had, size, PATIENCE.as_secs()));
                        }
                        let n = n.min((size - had) as usize);
                        to.write_all(&buf[..n]).map_err(|e| format!("writing the file: {}", e))?;
                        had += n as u64;
                    }
                    return Ok(had);
                }
                300..=399 => at = head.get("location").ok_or_else(|| format!("{}: it leads nowhere", at))?.to_string(),
                404 => return Err(format!("{}: there is no such file", u)),
                s => return Err(format!("{}: the server answered {}", u, s)),
            }
        }
        Err(format!("{}: it leads from one address to the next", u))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn only_https_and_nothing_hidden() {
        let u = url("https://example.com/a/b?c=d").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("example.com", 443, "/a/b?c=d"));
        let u = url("https://[::1]:8443").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("[::1]", 8443, "/"));
        for bad in ["http://example.com/", "https://", "https://a b/", "https://a/\r\nX: y", "https://me@a/", "https://a:x/", "ftp://a/"] {
            assert!(url(bad).is_err(), "{:?}", bad);
        }
    }

    /// A web server for some answers, each to one connection; the file with
    /// its certificate, and its address.
    fn server(name: &str, answers: Vec<String>) -> (String, u16) {
        let k = rcgen::KeyPair::generate().unwrap();
        let c = rcgen::CertificateParams::new(vec!["localhost".to_string()]).unwrap().self_signed(&k).unwrap();
        let file = std::env::temp_dir().join(format!("nadb-fetch-{}-{}.pem", name, std::process::id()));
        std::fs::write(&file, c.pem()).unwrap();
        let key = rustls::pki_types::PrivateKeyDer::from_pem_slice(k.serialize_pem().as_bytes()).unwrap();
        let cfg = rustls::ServerConfig::builder_with_provider(crate::tls::crypto(false))
            .with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![c.der().clone()], key).unwrap();
        let cfg = Arc::new(cfg);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for a in answers {
                let s = Arc::new(l.accept().unwrap().0);
                let Ok(mut s) = crate::tls::accept(&cfg, s, Instant::now() + Duration::from_secs(10)) else { continue };
                let _ = Head::read(&mut s);
                let _ = s.write_all(a.replace("PORT", &port.to_string()).as_bytes());
            }
        });
        (file.to_str().unwrap().into(), port)
    }

    fn get(w: &Web, port: u16) -> Result<String, String> {
        let mut out = Vec::new();
        w.get(&format!("https://localhost:{}/f", port), 100, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn console_check_reads_only_the_redirect_and_has_one_deadline() {
        let (cert, port) = server("latest", vec!["HTTP/1.1 302 Found\r\nLocation: /tag/v2.3.4\r\n\r\n".into()]);
        let web = Web::trusting(&cert).unwrap().until(Instant::now() + Duration::from_secs(5));
        let base = format!("https://localhost:{port}");
        assert_eq!(crate::upgrade::newest(&web, &base).unwrap().to_string(), "2.3.4");
        // A listening socket with nobody answering the TLS handshake.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let start = Instant::now();
        let stalled = web.until(start + Duration::from_millis(150));
        assert!(stalled.leads_to(&format!("https://{}/latest", listener.local_addr().unwrap())).is_err());
        assert!(start.elapsed() < Duration::from_secs(3));
        std::fs::remove_file(cert).unwrap();
    }

    #[test]
    fn a_file_comes_whole_or_not_at_all() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        let to = |u: &str| format!("HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\n\r\n", u);
        let (cert, port) = server("whole", vec![
            ok.into(),
            to("https://localhost:PORT/g"), ok.into(),
            to("http://localhost:PORT/g"),
            ok.replace('5', "50"),
            ok.replace('5', "5000"),
            "HTTP/1.1 200 OK\r\n\r\nhello".into(),
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into(),
            to("https://localhost:PORT/tag/v1.2.3"),
        ]);
        let w = Web::trusting(&cert).unwrap();
        assert_eq!(get(&w, port).unwrap(), "hello");
        assert_eq!(get(&w, port).unwrap(), "hello", "after it was sent on");
        assert!(get(&w, port).unwrap_err().contains("https://"), "never on to one without TLS");
        assert!(get(&w, port).unwrap_err().contains("after 5 of 50 bytes"));
        assert!(get(&w, port).unwrap_err().contains("more than such a file has"));
        assert!(get(&w, port).unwrap_err().contains("how long"));
        assert!(get(&w, port).unwrap_err().contains("no such file"));
        assert!(w.leads_to(&format!("https://localhost:{}/latest", port)).unwrap().ends_with("/tag/v1.2.3"));
        let _ = std::fs::remove_file(cert);
    }

    #[test]
    fn a_certificate_that_nobody_vouches_for_is_refused() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        let (theirs, port) = server("theirs", vec![ok.into(), ok.into()]);
        let (ours, _) = server("ours", vec![]);
        assert!(get(&Web::trusting(&ours).unwrap(), port).unwrap_err().contains("certificate"));
        // The right certificate for another name.
        let e = Web::trusting(&theirs).unwrap().get(&format!("https://127.0.0.1:{}/f", port), 100, &mut Vec::new()).unwrap_err();
        assert!(e.contains("certificate"), "{}", e);
        for f in [ours, theirs] {
            let _ = std::fs::remove_file(f);
        }
    }
}
