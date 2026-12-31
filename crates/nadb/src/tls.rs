//! TLS under every connection (doc 06 §6.5): between nodes and from nadb's
//! commands, on the MySQL port and on the console. The library is rustls;
//! nothing here knows what is sent.
//!
//! Between nodes the certificate proves nothing: whoever answers is known by
//! the cluster key, whose proof is tied to the TLS session (`channel`, see
//! link.rs). MySQL clients and browsers do not have that key; for them a node
//! has a certificate of its own making, or the operator's.
//!
//! A TLS session is one state machine for both directions, and connections
//! here are read and written by different threads. So a `Stream` is a handle
//! that can be cloned: the session is behind a lock that is held only while
//! bytes are encrypted or decrypted, never while the network is waited for.

use std::io::{self, BufRead, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring as provider, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, Connection, DigitallySignedStruct, ServerConfig, ServerConnection, SignatureScheme};

use crate::link::Timed;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

// ---------- a connection ----------

/// What carries a connection. Clones are the same connection.
#[derive(Clone)]
pub enum Stream {
    Plain(Arc<TcpStream>),
    Tls(Arc<Tls>),
}

pub struct Tls {
    sock: Arc<TcpStream>,
    session: Mutex<Connection>,
    /// Held by the one who reads, also while it waits.
    from: Mutex<Raw>,
    /// Held by the one who writes until all is sent: records must arrive in
    /// the order they were encrypted in.
    to: Mutex<Out>,
}

/// Bytes from the network the session has not taken yet.
struct Raw {
    b: Vec<u8>,
    at: usize,
}

struct Out {
    b: Vec<u8>,
    /// A record was cut off (a write timed out): nothing can follow it.
    dead: bool,
}

/// As much as one read takes from the network (a full record and a bit).
const PIECE: usize = 18 << 10;
/// As much as is encrypted before it is sent.
const MOST: usize = 64 << 10;

impl Stream {
    /// Retain the same sealed records across a short socket timeout.
    /// Once sealed, a failure closes this session even if only part of
    /// one record reached the client.
    pub fn write_checked(&self, b: &[u8], mut check: impl FnMut() -> io::Result<()>) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => (&**s).write(b),
            Stream::Tls(t) => t.send_with(b, |mut sock, mut rest| {
                while !rest.is_empty() {
                    check()?;
                    match sock.write(rest) {
                        Ok(0) => return Err(ErrorKind::WriteZero.into()),
                        Ok(n) => rest = &rest[n..],
                        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                        Err(e) => return Err(e),
                    }
                }
                Ok(())
            }),
        }
    }

    /// For timeouts, addresses and closing; never to read or write.
    pub fn sock(&self) -> &TcpStream {
        self.tcp()
    }

    pub fn tcp(&self) -> &Arc<TcpStream> {
        match self {
            Stream::Plain(s) => s,
            Stream::Tls(t) => &t.sock,
        }
    }

    pub fn is_tls(&self) -> bool {
        matches!(self, Stream::Tls(_))
    }

    /// Version and cipher, as OpenSSL (and so MySQL) names them.
    pub fn speaks(&self) -> Option<(&'static str, String)> {
        let Stream::Tls(t) = self else { return None };
        let s = lock(&t.session);
        let version = if s.protocol_version()? == rustls::ProtocolVersion::TLSv1_3 { "TLSv1.3" } else { "TLSv1.2" };
        Some((version, cipher_name(s.negotiated_cipher_suite()?.suite().as_str()?)))
    }

    /// A value only the two ends of this TLS session know: with somebody in
    /// between there are two sessions, and two values. Empty without TLS.
    pub fn channel(&self) -> io::Result<Vec<u8>> {
        match self {
            Stream::Plain(_) => Ok(Vec::new()),
            Stream::Tls(t) => lock(&t.session).export_keying_material(vec![0u8; 32], b"EXPORTER-nadb-link", None).map_err(io::Error::other),
        }
    }

    /// Has the other end gone? Does not wait. (No, while bytes it sent
    /// before are still to be read.)
    pub fn gone(&self) -> bool {
        let sock = self.sock();
        let _ = sock.set_nonblocking(true);
        let gone = match self {
            Stream::Plain(s) => match s.peek(&mut [0u8]) {
                Ok(n) => n == 0,
                Err(e) => !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
            },
            Stream::Tls(t) => t.gone(),
        };
        let _ = sock.set_nonblocking(false);
        gone
    }
}

impl Tls {
    /// Decrypt until there is something to read. None: the network must be
    /// read first.
    fn take(&self, raw: &mut Raw, buf: &mut [u8]) -> io::Result<Option<usize>> {
        let mut s = lock(&self.session);
        loop {
            match s.reader().read(buf) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                r => return r.map(Some),
            }
            if !feed(&mut s, raw)? {
                return Ok(None);
            }
        }
    }

    fn gone(&self) -> bool {
        let mut raw = lock(&self.from);
        loop {
            {
                let mut s = lock(&self.session);
                loop {
                    let r = match s.reader().fill_buf() {
                        Ok(b) => Some(b.is_empty()),
                        Err(e) if e.kind() == ErrorKind::WouldBlock => None,
                        Err(_) => Some(true),
                    };
                    match r {
                        Some(gone) => return gone,
                        None => match feed(&mut s, &mut raw) {
                            Ok(true) => {}
                            Ok(false) => break,
                            Err(_) => return true,
                        },
                    }
                }
            }
            match raw.fill(&*self.sock) {
                Ok(0) => return true,
                Ok(_) => {}
                Err(e) => return e.kind() != ErrorKind::WouldBlock,
            }
        }
    }

    fn send_with(&self, b: &[u8], send: impl FnOnce(&TcpStream, &[u8]) -> io::Result<()>) -> io::Result<usize> {
        let mut out = lock(&self.to);
        if out.dead {
            return Err(ErrorKind::BrokenPipe.into());
        }
        let n = b.len().min(MOST);
        {
            let mut s = lock(&self.session);
            s.writer().write_all(&b[..n])?;
            seal(&mut s, &mut out.b)?;
        }
        let r = send(&self.sock, &out.b);
        out.dead = r.is_err();
        out.b.clear();
        // (A thousand connections do not each keep a large one.)
        out.b.shrink_to(PIECE);
        r.map(|_| n)
    }
}

/// Hand the session what came from the network; false: there is nothing.
/// Only called when there is nothing left to read from it: it holds a
/// bounded amount of plain text.
fn feed(s: &mut Connection, raw: &mut Raw) -> io::Result<bool> {
    let mut rest = &raw.b[raw.at..];
    if rest.is_empty() {
        return Ok(false);
    }
    let n = s.read_tls(&mut rest)?;
    if n == 0 {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    raw.at += n;
    s.process_new_packets().map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    Ok(true)
}

/// Everything the session has to send, encrypted, onto the end of `to`.
fn seal(s: &mut Connection, to: &mut Vec<u8>) -> io::Result<()> {
    while s.wants_write() {
        s.write_tls(to)?;
    }
    Ok(())
}

impl Raw {
    fn fill(&mut self, mut from: impl Read) -> io::Result<usize> {
        self.b.resize(PIECE, 0);
        let r = from.read(&mut self.b);
        self.b.truncate(*r.as_ref().unwrap_or(&0));
        self.at = 0;
        r
    }
}

impl Stream {
    /// Read, by `until` if there is one: one read here may be many of the
    /// network, and somebody who sends a byte now and then must not get the
    /// time anew with each.
    pub fn read_by(&self, buf: &mut [u8], until: Option<Instant>) -> io::Result<usize> {
        let t = match self {
            Stream::Plain(s) => {
                in_time(s, until)?;
                return (&**s).read(buf);
            }
            Stream::Tls(t) => t,
        };
        if buf.is_empty() {
            return Ok(0);
        }
        let mut raw = lock(&t.from);
        loop {
            if let Some(n) = t.take(&mut raw, buf)? {
                return Ok(n);
            }
            in_time(&t.sock, until)?;
            if raw.fill(&*t.sock)? == 0 {
                // An end the other side did not announce could be somebody
                // cutting the answer short.
                return Err(io::Error::new(ErrorKind::UnexpectedEof, "the connection was cut off"));
            }
        }
    }
}

fn in_time(s: &TcpStream, until: Option<Instant>) -> io::Result<()> {
    until.map_or(Ok(()), |u| s.set_read_timeout(Some(left(u)?)))
}

/// What is left until then; an error if nothing is.
pub fn left(until: Instant) -> io::Result<Duration> {
    until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).ok_or_else(|| io::Error::new(ErrorKind::TimedOut, "no answer in time"))
}

impl Read for &Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_by(buf, None)
    }
}

impl Write for &Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => (&**s).write(b),
            Stream::Tls(t) => t.send_with(b, |mut s, bytes| s.write_all(bytes)),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self).read(buf)
    }
}

impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        (&*self).write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Tls {
    /// Say that this is the end, if that can be sent without waiting.
    fn drop(&mut self) {
        let mut out = lock(&self.to);
        if !out.dead && self.sock.set_nonblocking(true).is_ok() {
            let mut s = lock(&self.session);
            s.send_close_notify();
            if seal(&mut s, &mut out.b).is_ok() {
                let _ = (&*self.sock).write(&out.b);
            }
        }
    }
}

/// The handshake, all of it by `until`.
fn shake(mut s: Connection, sock: Arc<TcpStream>, until: Instant) -> io::Result<Stream> {
    s.set_buffer_limit(None); // (`send` never hands it more than MOST)
    let plain = Stream::Plain(sock.clone());
    let mut t = Timed { s: &plain, until };
    let mut raw = Raw { b: Vec::new(), at: 0 };
    let mut out = Vec::new();
    loop {
        seal(&mut s, &mut out)?;
        t.write_all(&out)?;
        out.clear();
        if !s.is_handshaking() {
            break;
        }
        match feed(&mut s, &mut raw) {
            Ok(true) => {}
            Ok(false) => {
                if raw.fill(&mut t)? == 0 {
                    return Err(ErrorKind::UnexpectedEof.into());
                }
            }
            Err(e) => {
                // (The reason, for the other end.)
                let _ = seal(&mut s, &mut out).and_then(|_| t.write_all(&out));
                return Err(e);
            }
        }
    }
    Ok(Stream::Tls(Arc::new(Tls { sock, session: Mutex::new(s), from: Mutex::new(raw), to: Mutex::new(Out { b: Vec::new(), dead: false }) })))
}

/// First byte of a TLS connection (a handshake record).
pub const HELLO: u8 = 0x16;

pub fn accept(cfg: &Arc<ServerConfig>, sock: Arc<TcpStream>, until: Instant) -> io::Result<Stream> {
    shake(ServerConnection::new(cfg.clone()).map_err(io::Error::other)?.into(), sock, until)
}

/// Call a node. `addr` only finds the session of the last call to it, which
/// saves work; it proves nothing.
pub fn call(sock: Arc<TcpStream>, addr: &str, until: Instant) -> io::Result<Stream> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    let cfg = CFG.get_or_init(|| Arc::new(node_client()));
    let name: String = addr.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).take(50).collect();
    let name = ServerName::try_from(format!("n{}n", name)).map_err(io::Error::other)?;
    shake(ClientConnection::new(cfg.clone(), name).map_err(io::Error::other)?.into(), sock, until)
}

/// Call a server whose certificate `cfg` checks (fetch.rs).
pub fn dial(cfg: Arc<ClientConfig>, name: ServerName<'static>, sock: Arc<TcpStream>, until: Instant) -> io::Result<Stream> {
    shake(ClientConnection::new(cfg, name).map_err(io::Error::other)?.into(), sock, until)
}

// ---------- settings ----------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    /// Nowhere.
    Off = 0,
    /// Between nodes; for others if they ask for it.
    On = 1,
    /// Nothing without it.
    Require = 2,
}

impl Mode {
    /// As `--tls` takes it.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::On => "on",
            Mode::Require => "require",
        }
    }
}

static MODE: AtomicU8 = AtomicU8::new(Mode::On as u8);

pub fn set_mode(given: Option<&str>) -> Result<(), String> {
    let m = match given {
        None | Some("" | "on") => Mode::On,
        Some("off") => Mode::Off,
        Some("require") => Mode::Require,
        Some(_) => return Err("--tls takes on (between nodes, and for MySQL clients and browsers that ask for it), require (for those too), or off".into()),
    };
    MODE.store(m as u8, Ordering::Relaxed);
    Ok(())
}

pub fn mode() -> Mode {
    match MODE.load(Ordering::Relaxed) {
        0 => Mode::Off,
        1 => Mode::On,
        _ => Mode::Require,
    }
}

/// TLS13_AES_128_GCM_SHA256 is TLS_AES_128_GCM_SHA256, and
/// TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256 is ECDHE-ECDSA-AES128-GCM-SHA256.
fn cipher_name(n: &str) -> String {
    if let Some(n) = n.strip_prefix("TLS13_") {
        return format!("TLS_{}", n);
    }
    let n = n.strip_prefix("TLS_").unwrap_or(n).replace("_WITH_", "_").replace("AES_", "AES").replace('_', "-");
    n.strip_suffix("POLY1305-SHA256").map(|c| format!("{}POLY1305", c)).unwrap_or(n)
}

pub struct Server {
    /// For holders of the cluster key.
    pub nodes: Arc<ServerConfig>,
    /// For MySQL clients and browsers.
    pub others: Arc<ServerConfig>,
    /// The files `others` was made from.
    pub files: (String, String),
}

static SERVER: OnceLock<Server> = OnceLock::new();

/// None: this node has no TLS (`--tls off`).
pub fn server() -> Option<&'static Server> {
    SERVER.get()
}

/// (Deprecated for having no post-quantum key exchange, not for a fault: the
/// alternative builds a large C library.)
/// The library would start with P-384, which takes twenty times as long here:
/// 2.5 ms of a handshake. So nodes only use X25519, and others P-384 last.
#[allow(deprecated)]
pub fn crypto(nodes: bool) -> Arc<CryptoProvider> {
    use provider::kx_group::{SECP256R1, SECP384R1, X25519};
    let kx_groups = if nodes { vec![X25519] } else { vec![X25519, SECP256R1, SECP384R1] };
    Arc::new(CryptoProvider { kx_groups, ..provider::default_provider() })
}

/// Between nodes: TLS 1.3 only (nothing else was ever spoken here, and the
/// value `channel` gives is sound there).
fn node_client() -> ClientConfig {
    let provider = crypto(true);
    let mut c = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("ring has TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(KeyDecides(provider)))
        .with_no_client_auth();
    c.enable_sni = false;
    c
}

/// Any certificate will do: who is there is proven with the cluster key over
/// this very session, before anything else is said (link.rs). The handshake
/// must still be signed by the certificate's key.
#[derive(Debug)]
struct KeyDecides(Arc<CryptoProvider>);

impl ServerCertVerifier for KeyDecides {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 only".into()))
    }
    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

// ---------- certificates ----------

const CERT: &str = "tls-cert.pem";
const KEY: &str = "tls-key.pem";

/// Made at start. `own`: the operator's certificate and key files; without
/// them the one in `dir` is used, and made if it is not there. `names`: what
/// it is made out to. Says which it is.
pub fn serve(dir: &Path, id: u32, names: Vec<String>, own: Option<(String, String)>) -> Result<String, String> {
    let (cert, key, what) = match &own {
        Some((c, k)) => (c.clone(), k.clone(), format!("certificate {}", c)),
        None => {
            let (c, k) = (dir.join(CERT), dir.join(KEY));
            if !c.exists() || !k.exists() {
                make(&c, &k, id, names).map_err(|e| format!("cannot make a certificate in {}: {}", dir.display(), e))?;
            }
            (c.display().to_string(), k.display().to_string(), format!("this node's own certificate {} (clients that check it need this file: docs/06 §6.5)", c.display()))
        }
    };
    let files = (cert.clone(), key.clone());
    let (chain, key) = load(&cert, &key)?;
    let print = ring::digest::digest(&ring::digest::SHA256, &chain[0]);
    let print = print.as_ref().iter().map(|b| format!("{:02X}", b)).collect::<Vec<_>>().join(":");
    let others = ServerConfig::builder_with_provider(crypto(false))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .and_then(|c| c.with_no_client_auth().with_single_cert(chain, key))
        .map_err(|e| format!("{}: {}{}", cert, e, if own.is_none() { "; remove it and its key, and the node makes new ones" } else { "" }))?;
    let _ = SERVER.set(Server { nodes: nodes_server()?, others: Arc::new(others), files });
    Ok(format!("{}, SHA-256 {}", what, print))
}

/// For the nodes' own ports: a certificate for as long as the process runs
/// (nobody looks at it, and the operator's cannot stand in the way).
fn nodes_server() -> Result<Arc<ServerConfig>, String> {
    let (cert, key) = new_cert(0, vec!["nadb".into()]).map_err(|e| e.to_string())?;
    let key = PrivateKeyDer::try_from(key.serialize_der()).map_err(|e| e.to_string())?;
    let c = ServerConfig::builder_with_provider(crypto(true)).with_protocol_versions(&[&rustls::version::TLS13]).and_then(|c| c.with_no_client_auth().with_single_cert(vec![cert.der().clone()], key));
    c.map(Arc::new).map_err(|e| e.to_string())
}

fn new_cert(id: u32, names: Vec<String>) -> Result<(rcgen::Certificate, rcgen::KeyPair), rcgen::Error> {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?; // every client and browser knows it
    let mut p = rcgen::CertificateParams::new(names)?;
    p.distinguished_name = rcgen::DistinguishedName::new();
    p.distinguished_name.push(rcgen::DnType::CommonName, format!("nadb node {}", id));
    let year = 1970 + (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) / 31_556_952) as i32;
    p.not_before = rcgen::date_time_ymd(year - 1, 1, 1);
    p.not_after = rcgen::date_time_ymd(year + 10, 1, 1);
    p.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    Ok((p.self_signed(&key)?, key))
}

/// The key first: a certificate without one is made again.
fn make(cert: &Path, key: &Path, id: u32, mut names: Vec<String>) -> io::Result<()> {
    names.extend(["localhost", "127.0.0.1", "::1"].map(String::from));
    names.retain(|n| !n.is_empty() && n.is_ascii());
    names.sort();
    names.dedup();
    let (c, k) = new_cert(id, names).map_err(io::Error::other)?;
    for old in [cert, key] {
        match std::fs::remove_file(old) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    for (path, text, mode) in [(key, k.serialize_pem(), 0o600), (cert, c.pem(), 0o644)] {
        let tmp = path.with_extension("new");
        let _ = std::fs::remove_file(&tmp);
        let mut how = std::fs::OpenOptions::new();
        how.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut how, mode);
        let _ = mode;
        let mut f = how.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
    }
    Ok(())
}

fn load(cert: &str, key: &str) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    let chain = CertificateDer::pem_file_iter(cert).and_then(|c| c.collect::<Result<Vec<_>, _>>()).map_err(|e| format!("{}: {}", cert, e))?;
    if chain.is_empty() {
        return Err(format!("{}: no certificate in it (PEM is read)", cert));
    }
    #[cfg(unix)]
    if std::fs::metadata(key).is_ok_and(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o007 != 0) {
        return Err(format!("{}: everybody on this machine may use this key: chmod 600 it", key));
    }
    let k = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {}", key, e))?;
    Ok((chain, k))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn ciphers_have_openssls_names() {
        for (a, b) in [("TLS13_CHACHA20_POLY1305_SHA256", "TLS_CHACHA20_POLY1305_SHA256"), ("TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384", "ECDHE-ECDSA-AES256-GCM-SHA384"), ("TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256", "ECDHE-RSA-CHACHA20-POLY1305")] {
            assert_eq!(cipher_name(a), b);
        }
    }

    fn pair() -> (Arc<TcpStream>, Arc<TcpStream>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (Arc::new(a), Arc::new(l.accept().unwrap().0))
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    /// (caller, node)
    pub fn meet() -> (Stream, Stream) {
        let (a, b) = pair();
        let t = std::thread::spawn(move || accept(&nodes_server().unwrap(), b, soon()).unwrap());
        let a = call(a, "192.0.2.1:7200", soon()).unwrap();
        let b = t.join().unwrap();
        for s in [&a, &b] {
            s.sock().set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            s.sock().set_write_timeout(Some(Duration::from_secs(20))).unwrap();
        }
        (a, b)
    }

    #[test]
    fn both_ends_and_nobody_else_know_the_channel() {
        let ((a, b), (c, d)) = (meet(), meet());
        assert_eq!(a.channel().unwrap(), b.channel().unwrap());
        assert_eq!(c.channel().unwrap(), d.channel().unwrap());
        assert_ne!(a.channel().unwrap(), c.channel().unwrap());
        assert_eq!(a.channel().unwrap().len(), 32);
    }

    /// Both sides write more than the network holds before either has read
    /// it all: a reader that waited for the writer would stand still.
    #[test]
    fn reads_while_it_writes() {
        let (a, b) = meet();
        const N: usize = 24 << 20;
        let ends: Vec<_> = [a, b]
            .into_iter()
            .map(|s| {
                let mut w = s.clone();
                let t = std::thread::spawn(move || {
                    let block: Vec<u8> = (0..300_007u32).map(|i| (i % 251) as u8).collect();
                    let mut left = N;
                    while left > 0 {
                        let n = left.min(block.len());
                        w.write_all(&block[..n]).unwrap();
                        left -= n;
                    }
                });
                std::thread::spawn(move || {
                    let (mut s, mut got, mut buf) = (s, 0, vec![0u8; 70_001]);
                    while got < N {
                        let n = s.read(&mut buf).unwrap();
                        assert!(n > 0);
                        for (i, x) in buf[..n].iter().enumerate() {
                            assert_eq!(*x, (((got + i) % 300_007) % 251) as u8);
                        }
                        got += n;
                    }
                    t.join().unwrap();
                    s
                })
            })
            .collect();
        for e in ends {
            e.join().unwrap();
        }
    }

    #[test]
    fn new_keys_on_the_way() {
        let (mut a, mut b) = meet();
        for i in 0..4u8 {
            if let Stream::Tls(t) = &a {
                lock(&t.session).refresh_traffic_keys().unwrap();
            }
            // b only reads (as the peer port does), then answers.
            a.write_all(&[i; 100]).unwrap();
            let mut x = [0u8; 100];
            b.read_exact(&mut x).unwrap();
            assert_eq!(x, [i; 100]);
            if i > 1 {
                b.write_all(&x).unwrap();
                a.read_exact(&mut x).unwrap();
            }
        }
    }

    #[test]
    fn an_end_is_told_from_a_cut() {
        let (a, mut b) = meet();
        let a2 = a.clone();
        assert!(!b.gone());
        (&a).write_all(b"x").unwrap();
        drop(a);
        std::thread::sleep(Duration::from_millis(50));
        assert!(!b.gone(), "there is a byte to read, and the other handle is still there");
        assert_eq!(b.read(&mut [0u8; 9]).unwrap(), 1);
        drop(a2);
        std::thread::sleep(Duration::from_millis(50));
        assert!(b.gone());
        assert_eq!(b.read(&mut [0u8; 9]).unwrap(), 0);
        let (a, mut b) = meet();
        a.sock().shutdown(std::net::Shutdown::Both).unwrap();
        assert_eq!(b.read(&mut [0u8; 9]).unwrap_err().kind(), ErrorKind::UnexpectedEof);
        assert!(b.gone());
    }

    #[test]
    fn a_write_that_timed_out_is_the_last() {
        let (a, b) = meet();
        a.sock().set_write_timeout(Some(Duration::from_millis(100))).unwrap();
        assert!((&a).write_all(&vec![0; 64 << 20]).is_err());
        a.sock().set_write_timeout(None).unwrap();
        assert_eq!((&a).write_all(b"x").unwrap_err().kind(), ErrorKind::BrokenPipe);
        drop(b);
    }

    #[test]
    fn a_byte_now_and_then_buys_no_time() {
        let (a, b) = meet();
        let began = Instant::now();
        let t = std::thread::spawn(move || b.read_by(&mut [0u8; 9], Some(began + Duration::from_millis(300))).unwrap_err().kind());
        // The start of a record that never becomes whole.
        for x in [23, 3, 3, 1, 0].into_iter().chain([0; 25]) {
            let _ = (&*a.sock()).write_all(&[x]);
            std::thread::sleep(Duration::from_millis(40));
        }
        assert!(matches!(t.join().unwrap(), ErrorKind::TimedOut | ErrorKind::WouldBlock));
        drop(a);
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_read_that_timed_out_loses_nothing() {
        let (mut a, b) = meet();
        a.sock().set_read_timeout(Some(Duration::from_millis(5))).unwrap();
        let t = std::thread::spawn(move || {
            for i in 0..50u8 {
                (&b).write_all(&[i; 3000]).unwrap();
                std::thread::sleep(Duration::from_millis(u64::from(i % 13)));
            }
            b
        });
        let (mut got, mut buf, mut late) = (Vec::new(), [0u8; 700], 0);
        while got.len() < 150_000 {
            match a.read(&mut buf) {
                Ok(n) => got.extend_from_slice(&buf[..n]),
                Err(e) => {
                    assert_eq!(e.kind(), ErrorKind::WouldBlock);
                    late += 1;
                }
            }
        }
        assert!(late > 0);
        assert!(got.iter().enumerate().all(|(i, x)| *x as usize == i / 3000));
        t.join().unwrap();
    }

    #[test]
    fn certificates() {
        let d = std::env::temp_dir().join(format!("nadb-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (c, k) = (d.join(CERT), d.join(KEY));
        let (cs, ks) = (c.to_str().unwrap(), k.to_str().unwrap());
        make(&c, &k, 1, vec!["db1.example".into(), "192.0.2.1".into(), "".into()]).unwrap();
        let first = load(cs, ks).unwrap().0;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&k).unwrap().permissions().mode() & 0o777, 0o600);
            std::fs::set_permissions(&k, std::fs::Permissions::from_mode(0o604)).unwrap();
            assert!(load(cs, ks).unwrap_err().contains("chmod 600"));
        }
        make(&c, &k, 1, vec![]).unwrap();
        assert_ne!(load(cs, ks).unwrap().0, first);
        assert!(load(ks, ks).unwrap_err().contains("no certificate"));
        assert!(load(cs, cs).is_err() && load("none", ks).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn modes() {
        assert!(set_mode(Some("of")).is_err());
        assert_eq!(mode(), Mode::On);
    }
}
