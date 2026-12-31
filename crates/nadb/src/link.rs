//! Connections between nodes and from nadb's own tools, and the proof that
//! starts each of them (doc 06 §6).
//!
//! Both ends hold the cluster key (`--key-file`). Neither sends it: each
//! proves it with an HMAC-SHA-256 over what both have just made up, so a
//! recorded proof is worth nothing. Every message has one fixed length:
//!
//!   caller  hello      DB 'nad' version role from(4) nonce(32) '\n'
//!   node    challenge  DB 'nad' version id(4) nonce(32)
//!   caller  proof      HMAC("nadb link 1", 'c', role, from, id, both nonces, channel)
//!   node    result     1, HMAC(the same, with 'n' for 'c'), or 0 and zeros
//!
//! The direction ('c' or 'n') stops a proof being sent back to who made it,
//! the ids stop one node's being used at another. TLS comes first (tls.rs),
//! with a certificate that proves nothing; `channel` is a value only the two
//! ends of that TLS session know. Somebody in between has a session with
//! each of them, so the proof one end makes is wrong at the other. With
//! `--tls off` it is empty, and who is on the path can take over a
//! connection after its handshake.
//!
//! Nothing here runs on the event loop.

use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use nadb_core::NodeId;
use ring::rand::SecureRandom;
use ring::{hkdf, hmac};

use crate::cluster::Member;
use crate::tls;
pub use crate::tls::Stream;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role {
    /// Replication, on the peer port.
    Peer = 1,
    /// The line protocol, on the client port.
    Client = 2,
}

/// One secret, and from it a key for each use.
pub struct Key {
    link: hmac::Key,
    /// Signs the console's tokens (login.rs).
    pub token: hmac::Key,
    pub factor: ring::aead::LessSafeKey,
}

impl Key {
    pub fn new(secret: &[u8]) -> Key {
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, b"nadb cluster key 1").extract(secret);
        let sub = |what: &[u8]| hmac::Key::from(prk.expand(&[what], hmac::HMAC_SHA256).expect("32 bytes of HKDF"));
        let key = prk.expand(&[b"console factor 1"], &ring::aead::AES_256_GCM).expect("32 bytes of HKDF");
        Key { link: sub(b"link"), token: sub(b"token"), factor: ring::aead::LessSafeKey::new(key.into()) }
    }
}

static KEYS: OnceLock<Vec<Key>> = OnceLock::new();
/// The members' addresses (both ports), to know which node an address should be.
static IDS: OnceLock<HashMap<String, NodeId>> = OnceLock::new();
/// `from` of a caller that is no node.
const TOOL: NodeId = NodeId::MAX;
static ME: AtomicU32 = AtomicU32::new(TOOL);
static OPEN_LAN: AtomicBool = AtomicBool::new(false);

/// The cluster's keys: the first is used to call, all are accepted.
pub fn keys() -> &'static [Key] {
    KEYS.get().map_or(&[], |k| k)
}

pub fn set_keys(files: &[String]) -> Result<(), String> {
    let keys = files.iter().map(|f| read_key(f).map(|s| Key::new(&s))).collect::<Result<Vec<_>, _>>()?;
    let _ = KEYS.set(keys);
    Ok(())
}

pub fn set_members(m: &[Member]) {
    let _ = IDS.set(m.iter().flat_map(|m| [(m.client_addr(), m.id), (m.peer_addr(), m.id)]).collect());
}

pub fn set_node(me: NodeId, open_lan: bool) {
    ME.store(me, Ordering::Relaxed);
    OPEN_LAN.store(open_lan, Ordering::Relaxed);
}

/// `--insecure-lan`: what takes no login may be used from other machines.
pub fn open_lan() -> bool {
    OPEN_LAN.load(Ordering::Relaxed)
}

/// Is this process a command, not a node?
pub fn is_tool() -> bool {
    ME.load(Ordering::Relaxed) == TOOL
}

// ---------- the key file ----------

/// At least 32 bytes, in hex or base64. Errors never show what it holds.
fn read_key(path: &str) -> Result<Vec<u8>, String> {
    key_text(path).map(|t| decode_key(&t).expect("looked at"))
}

/// The same as it is written, for a copy of the file.
pub fn key_text(path: &str) -> Result<String, String> {
    let err = |e: &str| format!("--key-file {}: {}", path, e);
    let f = std::fs::File::open(path).map_err(|e| err(&e.to_string()))?;
    // Of the file that was opened, not of whatever has the name by now.
    let meta = f.metadata().map_err(|e| err(&e.to_string()))?;
    if !meta.is_file() {
        return Err(err("not a file"));
    }
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o077 != 0 {
        return Err(err("others than its owner may use this file: chmod 600 it (and make a new key if it was ever readable to others)"));
    }
    key_from(f).map_err(|e| err(&e))
}

/// The same from what is open already (`--key-stdin`).
pub fn key_from(f: impl Read) -> Result<String, String> {
    let mut text = String::new();
    f.take(4096).read_to_string(&mut text).map_err(|_| "not text (a key is written in hex or base64)")?;
    decode_key(text.trim())?;
    Ok(text.trim().into())
}

/// A new key as it is written, for a cluster that is being made.
pub fn fresh_key() -> io::Result<String> {
    random::<32>().map(|b| crate::server::hex(&b))
}

fn decode_key(t: &str) -> Result<Vec<u8>, &'static str> {
    // (64 hex digits could be read as base64 too: hex comes first.)
    let hex = t.len() % 2 == 0 && t.bytes().all(|b| b.is_ascii_hexdigit());
    let key = if hex { crate::server::unhex(t) } else { nadb_sql::hashfn::from_base64(t) };
    match key {
        None => Err("neither hex nor base64"),
        Some(k) if k.len() < 32 => Err("a key has at least 32 random bytes (make one: nadb key new FILE)"),
        Some(k) => Ok(k),
    }
}

/// `nadb key new FILE`
pub fn new_key(path: &str) -> io::Result<()> {
    let mut how = std::fs::OpenOptions::new();
    how.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
    let mut f = how.open(path)?;
    writeln!(f, "{}", fresh_key()?)?;
    f.sync_all()
}

pub fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut b = [0u8; N];
    ring::rand::SystemRandom::new().fill(&mut b).map_err(|_| io::Error::other("the system gives no random bytes"))?;
    Ok(b)
}

// ---------- the handshake ----------

/// (The last byte: 1, and one more for each order of texts, so that nodes with
/// keys in different orders never copy from each other.)
const MAGIC: [u8; 5] = [0xDB, b'n', b'a', b'd', 1 + crate::order::OURS as u8];
const HELLO: usize = 5 + 1 + 4 + 32 + 1;
const CHALLENGE: usize = 5 + 4 + 32;
/// How long either side gives the other for all of it.
const PATIENCE: Duration = Duration::from_secs(5);
/// For a caller without a key; the line protocol's way to say it.
const NEEDS_KEY: &str = "{\"ok\":false,\"error\":\"key\",\"detail\":\"this node talks only to holders of the cluster key (--key-file FILE or $NADB_KEY_FILE)\"}\n";

const NEEDS_TLS: &str = "{\"ok\":false,\"error\":\"key\",\"detail\":\"this node speaks only TLS; whoever calls it runs with --tls off\"}\n";

fn refused(why: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::PermissionDenied, why.into())
}

struct Said<'a> {
    role: Role,
    from: NodeId,
    to: NodeId,
    nonces: [&'a [u8]; 2],
    channel: &'a [u8],
}

impl Said<'_> {
    fn bytes(&self, by: u8) -> Vec<u8> {
        let mut b = b"nadb link 1".to_vec();
        b.extend_from_slice(&[by, self.role as u8]);
        b.extend_from_slice(&self.from.to_le_bytes());
        b.extend_from_slice(&self.to.to_le_bytes());
        b.extend_from_slice(self.nonces[0]);
        b.extend_from_slice(self.nonces[1]);
        b.extend_from_slice(self.channel);
        b
    }
}

/// The caller's side. `want`: the node it means to reach, if it knows.
fn call(s: &mut (impl Read + Write), key: &Key, role: Role, from: NodeId, want: Option<NodeId>, channel: &[u8]) -> io::Result<()> {
    let mine = random::<32>()?;
    let mut hello = MAGIC.to_vec();
    hello.push(role as u8);
    hello.extend_from_slice(&from.to_le_bytes());
    hello.extend_from_slice(&mine);
    // (A node without a key reads lines: this one ends, and is no text.)
    hello.push(b'\n');
    s.write_all(&hello)?;
    let mut c = [0u8; CHALLENGE];
    s.read_exact(&mut c[..1]).map_err(|e| if e.kind() == ErrorKind::UnexpectedEof { io::Error::new(e.kind(), "it closed the connection at the start of the handshake (does it run without --key-file, or is it an older version of nadb?)") } else { e })?;
    if c[0] == b'{' {
        // Too busy to start, said in a line.
        let mut line = vec![b'{'];
        let _ = Read::by_ref(s).take(500).read_to_end(&mut line);
        let line = String::from_utf8_lossy(&line).into_owned();
        let why = crate::field(&line, "detail").unwrap_or("refused").to_string();
        return Err(if crate::field(&line, "error") == Some("key") { refused(why) } else { io::Error::other(why) });
    }
    s.read_exact(&mut c[1..])?;
    if c[..4] == MAGIC[..4] && c[4] != MAGIC[4] {
        return Err(refused(crate::order::ANOTHER));
    }
    if c[..5] != MAGIC {
        return Err(refused("it does not speak this handshake (another version of nadb?)"));
    }
    let to = NodeId::from_le_bytes(c[5..9].try_into().unwrap());
    if want.is_some_and(|w| w != to) {
        return Err(refused(format!("node {} answers there, not node {}", to, want.unwrap_or(0))));
    }
    let said = Said { role, from, to, nonces: [&mine, &c[9..]], channel };
    s.write_all(hmac::sign(&key.link, &said.bytes(b'c')).as_ref())?;
    let mut r = [0u8; 33];
    s.read_exact(&mut r)?;
    if r[0] != 1 {
        return Err(refused("it does not accept this cluster key"));
    }
    hmac::verify(&key.link, &said.bytes(b'n'), &r[1..]).map_err(|_| refused("it did not prove that it holds the cluster key"))
}

/// The node's side: who calls. Nothing it is sent decides how much it reads.
fn answer(s: &mut (impl Read + Write), keys: &[Key], role: Role, me: NodeId, channel: &[u8]) -> io::Result<NodeId> {
    let mut h = [0u8; HELLO];
    s.read_exact(&mut h[..1])?;
    if h[0] != MAGIC[0] {
        if role == Role::Client {
            // What it sent is read first: closing with it unread would reset
            // the connection and lose the answer.
            let _ = s.read(&mut [0u8; 4096]);
            let _ = s.write_all(NEEDS_KEY.as_bytes());
        }
        return Err(refused("no cluster key"));
    }
    s.read_exact(&mut h[1..])?;
    if h[..4] == MAGIC[..4] && h[4] != MAGIC[4] {
        // Told by the version of ours, which it reads before anything else.
        let mut c = MAGIC.to_vec();
        c.resize(CHALLENGE, 0);
        let _ = s.write_all(&c);
        return Err(refused(crate::order::ANOTHER));
    }
    if h[..5] != MAGIC || h[5] != role as u8 || h[HELLO - 1] != b'\n' {
        return Err(refused("not this port's handshake"));
    }
    let from = NodeId::from_le_bytes(h[6..10].try_into().unwrap());
    if role == Role::Peer && from == me {
        return Err(refused("a node does not replicate to itself"));
    }
    let mine = random::<32>()?;
    let mut c = MAGIC.to_vec();
    c.extend_from_slice(&me.to_le_bytes());
    c.extend_from_slice(&mine);
    s.write_all(&c)?;
    let mut proof = [0u8; 32];
    s.read_exact(&mut proof)?;
    let said = Said { role, from, to: me, nonces: [&h[10..42], &mine], channel };
    let bytes = said.bytes(b'c');
    let Some(key) = keys.iter().find(|k| hmac::verify(&k.link, &bytes, &proof).is_ok()) else {
        let _ = s.write_all(&[0u8; 33]);
        return Err(refused("wrong cluster key"));
    };
    let mut r = vec![1u8];
    r.extend_from_slice(hmac::sign(&key.link, &said.bytes(b'n')).as_ref());
    s.write_all(&r)?;
    Ok(from)
}

/// A stream whose reads and writes must all be done by `until`, however few
/// bytes the other end sends at a time.
pub struct Timed<'a> {
    pub s: &'a Stream,
    pub until: Instant,
}

impl Timed<'_> {
    /// The first byte that comes, left where it is.
    pub fn first(&self) -> io::Result<u8> {
        let (s, mut b) = (self.s.sock(), [0u8]);
        s.set_read_timeout(Some(tls::left(self.until)?))?;
        match s.peek(&mut b).map_err(late)? {
            0 => Err(ErrorKind::UnexpectedEof.into()),
            _ => Ok(b[0]),
        }
    }
}

impl Read for Timed<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.s.read_by(b, Some(self.until)).map_err(late)
    }
}

impl Write for Timed<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.s.sock().set_write_timeout(Some(tls::left(self.until)?))?;
        (&mut &*self.s).write(b).map_err(late)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn late(e: io::Error) -> io::Error {
    if e.kind() == ErrorKind::WouldBlock { io::Error::new(ErrorKind::TimedOut, "no answer in time") } else { e }
}

/// Connect to a node's peer or client port and, with a key, over TLS, prove
/// it both ways. `wait` is for the TCP connection.
pub fn connect(addr: &str, role: Role, wait: Duration) -> io::Result<Stream> {
    let mut last = io::Error::other("cannot resolve");
    for sa in addr.to_socket_addrs()? {
        let s = match TcpStream::connect_timeout(&sa, wait) {
            Ok(s) => s,
            Err(e) => {
                last = e;
                continue;
            }
        };
        s.set_nodelay(true)?;
        let mut s = Stream::Plain(Arc::new(s));
        if let Some(key) = keys().first() {
            let want = IDS.get().and_then(|m| m.get(addr)).copied();
            let until = Instant::now() + PATIENCE;
            if tls::mode() != tls::Mode::Off {
                let Stream::Plain(sock) = s else { unreachable!() };
                s = tls::call(sock, addr, until).map_err(no_tls)?;
            }
            let channel = s.channel()?;
            call(&mut Timed { s: &s, until }, key, role, ME.load(Ordering::Relaxed), want, &channel)?;
            s.sock().set_read_timeout(None)?;
            s.sock().set_write_timeout(None)?;
        }
        return Ok(s);
    }
    Err(last)
}

/// TLS did not come about: with whom not, in words that help.
fn no_tls(e: io::Error) -> io::Error {
    const MAYBE: &str = "(does it run with --tls off, or without --key-file?)";
    match e.kind() {
        ErrorKind::InvalidData => refused(format!("no TLS with it: {} {}", e, MAYBE)),
        ErrorKind::UnexpectedEof => io::Error::new(e.kind(), format!("it closed the connection at the start of TLS {}", MAYBE)),
        _ => e,
    }
}

/// On a port without a key: does this caller start a handshake? (Then it is
/// let go at once, not kept waiting for a line or a frame.)
pub fn wants_handshake(s: &Stream) -> bool {
    let mut b = [0u8];
    keys().is_empty() && s.sock().peek(&mut b).is_ok() && (b[0] == tls::HELLO || b[0] == MAGIC[0])
}

// ---------- who has not proven anything yet ----------

/// Connections that have not proven themselves. There is room for `most`;
/// one more ends the oldest of the address that has most of them, so whoever
/// fills it up pushes out their own, and an honest caller, done within
/// milliseconds, gets through.
pub struct Gate {
    most: usize,
    next: AtomicU64,
    waiting: Mutex<Vec<(u64, IpAddr, Arc<TcpStream>)>>,
}

pub struct Pass(Arc<Gate>, u64);

impl Drop for Pass {
    fn drop(&mut self) {
        self.0.waiting.lock().unwrap_or_else(|p| p.into_inner()).retain(|w| w.0 != self.1);
    }
}

impl Gate {
    pub fn new(most: usize) -> Arc<Gate> {
        Arc::new(Gate { most, next: AtomicU64::new(0), waiting: Mutex::new(Vec::new()) })
    }

    pub fn enter(self: &Arc<Self>, s: &Arc<TcpStream>) -> Pass {
        let ip = ip_of(s);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut w = self.waiting.lock().unwrap_or_else(|p| p.into_inner());
        if w.len() >= self.most {
            let mut per: HashMap<IpAddr, usize> = HashMap::new();
            w.iter().for_each(|x| *per.entry(x.1).or_default() += 1);
            let full = per.values().max().copied().unwrap_or(0);
            if let Some(i) = w.iter().position(|x| per[&x.1] == full) {
                let _ = w.remove(i).2.shutdown(std::net::Shutdown::Both);
            }
        }
        w.push((id, ip, s.clone()));
        Pass(self.clone(), id)
    }
}

pub fn ip_of(s: &TcpStream) -> IpAddr {
    s.peer_addr().map_or(IpAddr::from([0, 0, 0, 0]), |a: SocketAddr| a.ip().to_canonical())
}

/// Let a caller in: `go` gets the connection, and who proved to be there
/// (None without a key). The handshake runs on a small thread of its own;
/// the threads and slots of real connections are only for those who passed.
pub fn admit(gate: &Arc<Gate>, s: TcpStream, role: Role, go: impl FnOnce(Stream, Option<NodeId>) + Send + 'static) {
    let s = Arc::new(s);
    if keys().is_empty() {
        return go(Stream::Plain(s), None);
    }
    let _ = s.set_nodelay(true);
    let ip = ip_of(&s); // (not to be had any more once the caller is gone)
    let pass = gate.enter(&s);
    let started = crate::limits::thread("handshake", 512 << 10, move || {
        let r = let_in(&s, role);
        drop(pass);
        match r {
            Ok((stream, from)) => {
                if s.set_read_timeout(None).and(s.set_write_timeout(None)).is_ok() {
                    go(stream, Some(from));
                }
            }
            Err(e) => {
                let port = if role == Role::Peer { "peer" } else { "client" };
                let why = if e.kind() == ErrorKind::PermissionDenied { e.to_string() } else { "it did not finish the handshake".into() };
                say(&format!("{} {}", ip, port), &format!("refused a connection from {} to the {} port: {}", ip, port, why));
            }
        }
    });
    if let Err(e) = started {
        crate::server::no_thread("handshake", &e);
    }
}

/// TLS and the proof, all of it within PATIENCE.
fn let_in(sock: &Arc<TcpStream>, role: Role) -> io::Result<(Stream, NodeId)> {
    let until = Instant::now() + PATIENCE;
    let mut s = Stream::Plain(sock.clone());
    if let Some(t) = tls::server() {
        let mut plain = Timed { s: &s, until };
        let first = plain.first()?;
        if first != tls::HELLO {
            // (Read first, as in `answer`.)
            let _ = plain.read(&mut [0u8; 4096]);
            let say = if first == MAGIC[0] { NEEDS_TLS } else if role == Role::Client { NEEDS_KEY } else { "" };
            let _ = plain.write_all(say.as_bytes());
            return Err(refused(if first == MAGIC[0] { "it calls without TLS (--tls off there?)" } else { "no cluster key" }));
        }
        s = tls::accept(&t.nodes, sock.clone(), until)?;
    }
    let channel = s.channel()?;
    let from = answer(&mut Timed { s: &s, until }, keys(), role, ME.load(Ordering::Relaxed), &channel)?;
    Ok((s, from))
}

/// Log `what`, at most every 10 s for one `whom`; what was left out is
/// counted. (Bounded: anybody can make a node say this.)
pub fn say(whom: &str, what: &str) {
    static LAST: Mutex<Option<HashMap<String, (Instant, u64)>>> = Mutex::new(None);
    const EVERY: Duration = Duration::from_secs(10);
    let mut l = LAST.lock().unwrap_or_else(|p| p.into_inner());
    let m = l.get_or_insert_default();
    if m.len() >= 256 && !m.contains_key(whom) {
        m.retain(|_, v| v.0.elapsed() < EVERY);
        if m.len() >= 256 {
            return;
        }
    }
    let more = match m.get_mut(whom) {
        Some((at, n)) if at.elapsed() < EVERY => {
            *n += 1;
            return;
        }
        Some((_, n)) => *n,
        None => 0,
    };
    m.insert(whom.to_string(), (Instant::now(), 0));
    eprintln!("nadb: {}{}", what, if more > 0 { format!(" ({} more like it since the last line)", more) } else { String::new() });
}

// ---------- where a node listens ----------

/// Is every address this name stands for on this machine only?
pub fn is_loopback(addr: &str) -> bool {
    addr.to_socket_addrs().is_ok_and(|a| {
        let a: Vec<_> = a.collect();
        !a.is_empty() && a.iter().all(|a| a.ip().is_loopback())
    })
}

/// The address a node's own ports are bound to: with a key (or when told
/// that the network is trusted) every address, else this machine's own. A
/// node that --cluster says is at 127.x or ::1 is there only, key or not. (A
/// name is not taken for that: many machines have their own at 127.0.1.1.)
pub fn bind_ip(host: &str, port: u16) -> Result<IpAddr, String> {
    let here = host.parse::<IpAddr>().is_ok_and(|a| a.is_loopback());
    if open_lan() || !keys().is_empty() && !here {
        return Ok(IpAddr::from([0, 0, 0, 0]));
    }
    let addr = format!("{}:{}", host, port);
    match addr.to_socket_addrs().ok().and_then(|mut a| a.next()) {
        Some(a) if is_loopback(&addr) => Ok(a.ip()),
        _ => Err(format!("{} can be reached from other machines, and without a cluster key anybody there could read and change everything. Give every node --key-file FILE (nadb key new FILE makes one), or --insecure-lan if you trust everybody on that network", host)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (TcpStream, TcpStream) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (a, l.accept().unwrap().0)
    }

    fn key(b: u8) -> Key {
        Key::new(&[b; 32])
    }

    /// Both sides against each other, over a real connection.
    fn meet(ours: Key, theirs: Vec<Key>, called: Role, port: Role, from: NodeId, want: Option<NodeId>) -> (io::Result<()>, io::Result<NodeId>) {
        let (mut a, mut b) = pair();
        let t = std::thread::spawn(move || answer(&mut b, &theirs, port, 1, &[]));
        let r = call(&mut a, &ours, called, from, want, &[]);
        drop(a);
        (r, t.join().unwrap())
    }

    #[test]
    fn the_right_key_and_no_other() {
        use Role::*;
        let (a, b) = meet(key(1), vec![key(1)], Peer, Peer, 0, Some(1));
        assert!(a.is_ok());
        assert_eq!(b.unwrap(), 0);
        // Rotation: any of the node's keys will do.
        let (a, b) = meet(key(1), vec![key(2), key(1)], Client, Client, TOOL, None);
        assert!(a.is_ok() && b.is_ok());
        let (a, b) = meet(key(1), vec![key(2), key(3)], Peer, Peer, 0, None);
        assert_eq!((a.unwrap_err().kind(), b.unwrap_err().kind()), (ErrorKind::PermissionDenied, ErrorKind::PermissionDenied));
        // The other port's handshake, and another node than meant.
        assert!(meet(key(1), vec![key(1)], Client, Peer, 0, None).1.is_err());
        let (a, b) = meet(key(1), vec![key(1)], Peer, Peer, 0, Some(2));
        assert!(a.unwrap_err().to_string().contains("node 1 answers there") && b.is_err());
    }

    #[test]
    fn a_node_that_cannot_prove_the_key_is_not_believed() {
        // It says yes, without the key.
        let (mut a, mut b) = pair();
        std::thread::spawn(move || {
            let mut h = [0u8; HELLO];
            b.read_exact(&mut h).unwrap();
            let mut c = MAGIC.to_vec();
            c.extend_from_slice(&1u32.to_le_bytes());
            c.extend_from_slice(&[7; 32]);
            b.write_all(&c).unwrap();
            let mut proof = [0u8; 32];
            b.read_exact(&mut proof).unwrap();
            // The best it has: the caller's own proof.
            b.write_all(&[1]).unwrap();
            b.write_all(&proof).unwrap();
        });
        let e = call(&mut a, &key(1), Role::Client, 0, None, &[]).unwrap_err();
        assert!(e.to_string().contains("did not prove"), "{}", e);
    }

    #[test]
    fn a_recorded_proof_is_worth_nothing() {
        /// Remembers what the caller sent.
        struct Tap(TcpStream, Vec<u8>);
        impl Read for Tap {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                self.0.read(b)
            }
        }
        impl Write for Tap {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.1.extend_from_slice(b);
                self.0.write(b)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (a, mut b) = pair();
        let t = std::thread::spawn(move || answer(&mut b, &[key(1)], Role::Peer, 1, &[]).is_ok());
        let mut tap = Tap(a, Vec::new());
        call(&mut tap, &key(1), Role::Peer, 0, None, &[]).unwrap();
        assert!(t.join().unwrap());
        let (mut a, mut b) = pair();
        let t = std::thread::spawn(move || answer(&mut b, &[key(1)], Role::Peer, 1, &[]));
        a.write_all(&tap.1).unwrap();
        assert!(t.join().unwrap().unwrap_err().to_string().contains("wrong cluster key"));
    }

    /// Somebody on the path, with a TLS session to each end, hands every
    /// message on. The ends hold the right key and see through it.
    #[test]
    fn nobody_in_between() {
        let ((caller, near), (far, node)) = (tls::tests::meet(), tls::tests::meet());
        let t = std::thread::spawn(move || {
            let c = node.channel().unwrap();
            answer(&mut &node, &[key(1)], Role::Client, 1, &c)
        });
        let between = std::thread::spawn(move || {
            let hand = |mut from: &Stream, mut to: &Stream, n: usize| {
                let mut b = vec![0; n];
                from.read_exact(&mut b).unwrap();
                to.write_all(&b).unwrap();
            };
            hand(&near, &far, HELLO);
            hand(&far, &near, CHALLENGE);
            hand(&near, &far, 32);
            hand(&far, &near, 33);
        });
        let c = caller.channel().unwrap();
        assert!(call(&mut &caller, &key(1), Role::Client, 0, None, &c).unwrap_err().to_string().contains("does not accept"));
        assert!(t.join().unwrap().unwrap_err().to_string().contains("wrong cluster key"));
        between.join().unwrap();
        // Without him it works.
        let (caller, node) = tls::tests::meet();
        let t = std::thread::spawn(move || answer(&mut &node, &[key(1)], Role::Client, 1, &node.channel().unwrap()).unwrap());
        let c = caller.channel().unwrap();
        call(&mut &caller, &key(1), Role::Client, 7, None, &c).unwrap();
        assert_eq!(t.join().unwrap(), 7);
    }

    #[test]
    fn every_part_of_a_proof_counts() {
        let (n1, n2) = ([1u8; 32], [2u8; 32]);
        let said = |role, from, to, a, b, channel| Said { role, from, to, nonces: [a, b], channel }.bytes(b'c');
        let all = [
            said(Role::Peer, 0, 1, &n1, &n2, &[]),
            said(Role::Client, 0, 1, &n1, &n2, &[]),
            said(Role::Peer, 1, 0, &n1, &n2, &[]),
            said(Role::Peer, 0, 2, &n1, &n2, &[]),
            said(Role::Peer, 0, 1, &n2, &n1, &[]),
            said(Role::Peer, 0, 1, &n1, &n2, b"tls"),
            Said { role: Role::Peer, from: 0, to: 1, nonces: [&n1, &n2], channel: &[] }.bytes(b'n'),
        ];
        let k = key(1);
        let proof = hmac::sign(&k.link, &all[0]);
        assert_eq!(all.iter().filter(|b| hmac::verify(&k.link, b, proof.as_ref()).is_ok()).count(), 1);
    }

    #[test]
    fn slow_or_short_callers_run_out_of_time() {
        let (mut a, b) = pair();
        let t = std::thread::spawn(move || {
            let began = Instant::now();
            let r = answer(&mut Timed { s: &Stream::Plain(Arc::new(b)), until: began + Duration::from_millis(300) }, &[key(1)], Role::Peer, 1, &[]);
            (r.unwrap_err().kind(), began.elapsed())
        });
        // A byte now and then does not buy more time.
        for x in MAGIC.iter().cycle().take(12) {
            let _ = a.write_all(&[*x]);
            std::thread::sleep(Duration::from_millis(50));
        }
        let (kind, took) = t.join().unwrap();
        assert_eq!(kind, ErrorKind::TimedOut);
        assert!(took < Duration::from_millis(1500), "{:?}", took);
    }

    #[test]
    fn a_full_gate_pushes_out_the_oldest() {
        let g = Gate::new(3);
        let (mut far, mut passes) = (Vec::new(), Vec::new());
        for _ in 0..4 {
            let (a, b) = pair();
            let b = Arc::new(b);
            passes.push(g.enter(&b));
            a.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            far.push((a, b));
        }
        let mut gone = far.iter().map(|(a, _)| matches!((&mut &*a).read(&mut [0u8; 1]), Ok(0)));
        assert_eq!((gone.next(), gone.next(), gone.next(), gone.next()), (Some(true), Some(false), Some(false), Some(false)));
        assert_eq!(g.waiting.lock().unwrap().len(), 3);
        passes.clear();
        assert!(g.waiting.lock().unwrap().is_empty());
        // Nothing but the caller holds the connection then.
        assert!(far.into_iter().all(|(_, b)| Arc::try_unwrap(b).is_ok()));
    }

    #[test]
    fn key_files() {
        let d = std::env::temp_dir().join(format!("nadb-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = |n: &str| d.join(n).to_str().unwrap().to_string();
        new_key(&p("a")).unwrap();
        assert_eq!(read_key(&p("a")).unwrap().len(), 32);
        assert!(new_key(&p("a")).is_err(), "an existing key is not written over");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for mode in [0o640, 0o604, 0o602] {
                std::fs::set_permissions(p("a"), std::fs::Permissions::from_mode(mode)).unwrap();
                assert!(read_key(&p("a")).unwrap_err().contains("chmod 600"));
            }
        }
        assert!(read_key(&p("none")).is_err() && read_key(d.to_str().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(&d);
        let hex = "00ff".repeat(16);
        assert_eq!(decode_key(&hex).unwrap(), [0u8, 255].repeat(16));
        assert_eq!(decode_key(&nadb_sql::hashfn::to_base64(&[0xfb; 32])).unwrap(), [0xfb; 32]);
        for bad in ["", "secret", &hex[2..], &format!("{}!", hex)] {
            let e = decode_key(bad).unwrap_err();
            assert!(bad.is_empty() || !e.contains(bad));
        }
    }

    #[test]
    fn without_a_key_only_this_machine() {
        assert!(is_loopback("127.0.0.1:1") && is_loopback("[::1]:1") && !is_loopback("0.0.0.0:1") && !is_loopback("192.0.2.1:1"));
        // (No key is set in tests.)
        assert_eq!(bind_ip("127.0.0.1", 1), Ok(IpAddr::from([127, 0, 0, 1])));
        assert!(bind_ip("192.0.2.1", 1).unwrap_err().contains("--key-file"));
    }
}
