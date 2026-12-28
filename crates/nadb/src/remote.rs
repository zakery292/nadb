//! The machines of a setup, over the system's own `ssh`: with the person's
//! keys, agent, settings and known_hosts. Nothing here turns the check of host
//! keys off or asks for a password; where ssh would ask, it fails and says so.

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::json::J;
use crate::trial::quoted;

/// `local`: this machine, without ssh.
#[derive(Clone, Debug, PartialEq)]
pub struct Host(pub String);

pub struct Out {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Host {
    /// (It goes on ssh's command line: nothing that ssh takes for an option.)
    pub fn new(to: &str) -> Result<Host, String> {
        let ok = !to.is_empty() && !to.starts_with('-') && to.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-@:/[]%".contains(&b));
        if ok { Ok(Host(to.into())) } else { Err(format!("'{}' is no machine as ssh takes it (user@host, a name from ~/.ssh/config, or local for this one)", to)) }
    }

    pub fn is_local(&self) -> bool {
        self.0 == "local"
    }

    fn command(&self, script: &str) -> Command {
        if self.is_local() {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            return c;
        }
        let mut c = Command::new("ssh");
        c.args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=4", "--", &self.0]);
        // (Whatever the login shell is.)
        c.arg(format!("sh -c {}", quoted_always(script)));
        c
    }

    /// Run a script there, with `input` on its stdin.
    pub fn run(&self, script: &str, input: Vec<u8>, wait: Duration) -> Result<Out, String> {
        let mut t = Talk::start(self.command(script), input, false)?;
        let until = Instant::now() + wait;
        let code = loop {
            if let Some(s) = t.child.try_wait().map_err(|e| e.to_string())? {
                break s.code().unwrap_or(-1);
            }
            if crate::check::on_stop().load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            if Instant::now() > until {
                return Err(format!("no end after {} s", wait.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        // (Ctrl-C ends ssh too.)
        if code != 0 && crate::check::on_stop().load(Ordering::Relaxed) {
            return Err("stopped".into());
        }
        let (out, err) = t.all();
        if code == 255 && !self.is_local() {
            return Err(self.no_ssh(&err));
        }
        Ok(Out { code, out, err })
    }

    /// A command of nadb there, which answers with one line of JSON.
    pub fn nadb(&self, script: &str, input: Vec<u8>, wait: Duration) -> Result<J, String> {
        let o = self.run(script, input, wait)?;
        let j = answer(&o.out).ok_or_else(|| why(&o))?;
        if j.yes("ok") { Ok(j) } else { Err(j.text("error").to_string()) }
    }

    /// One that goes on until it is dropped, and its first line of JSON.
    pub fn keep(&self, script: &str, wait: Duration) -> Result<(Talk, J), String> {
        let mut t = Talk::start(self.command(script), Vec::new(), true)?;
        let until = Instant::now() + wait;
        loop {
            let said = answer(&t.said[0].0.lock().unwrap());
            if let Some(j) = said {
                return Ok((t, j));
            }
            if t.child.try_wait().is_ok_and(|s| s.is_some()) || Instant::now() > until {
                return Err(t.all().1.trim().to_string());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// What ssh said, and what to do about it.
    fn no_ssh(&self, err: &str) -> String {
        let last = err.trim().lines().last().unwrap_or("ssh failed").to_string();
        if err.contains("IDENTIFICATION HAS CHANGED") {
            return format!("{} shows another host key than the one ssh knows. Find out why before you go on: it may be another machine", self.0);
        }
        if err.contains("Host key verification failed") {
            return format!("ssh does not know this machine yet: run  ssh {}  yourself once, compare the fingerprint and accept it", self.0);
        }
        if err.contains("Permission denied") {
            return format!("ssh was not let in. It takes a key (ssh-copy-id {}) and, if that has a passphrase, an agent (ssh-add); nadb takes no passwords", self.0);
        }
        last
    }
}

/// The last line that is JSON: a login may print things of its own before.
fn answer(out: &str) -> Option<J> {
    let whole = &out[..out.rfind('\n')?];
    whole.lines().rev().find(|l| l.starts_with('{')).and_then(J::parse)
}

pub fn why(o: &Out) -> String {
    let last = |t: &str| t.trim().lines().last().map(String::from);
    last(&o.err).or(last(&o.out)).unwrap_or_else(|| format!("it ended with {} and said nothing", o.code))
}

fn quoted_always(t: &str) -> String {
    format!("'{}'", t.replace('\'', "'\\''"))
}

pub fn q(t: &str) -> String {
    quoted(t)
}

type Said = (Arc<Mutex<String>>, Arc<()>);

/// A command that runs, and what it has said so far.
pub struct Talk {
    child: Child,
    said: [Said; 2],
    _stdin: Option<ChildStdin>,
}

impl Talk {
    fn start(mut c: Command, input: Vec<u8>, open: bool) -> Result<Talk, String> {
        let what = c.get_program().to_string_lossy().into_owned();
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("cannot run {}: {}", what, e))?;
        let mut stdin = child.stdin.take();
        if !open {
            let mut to = stdin.take().expect("piped");
            thread(move || drop(to.write_all(&input)));
        }
        let out = listen(child.stdout.take().expect("piped"));
        let err = listen(child.stderr.take().expect("piped"));
        Ok(Talk { child, said: [out, err], _stdin: stdin })
    }

    /// All it said, once it has ended. (Not for ever: what ssh leaves behind
    /// for the next connection, ControlPersist, may keep the pipes open.)
    fn all(&self) -> (String, String) {
        let until = Instant::now() + Duration::from_secs(1);
        while self.said.iter().any(|s| Arc::strong_count(&s.1) > 1) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        let take = |i: usize| self.said[i].0.lock().unwrap().clone();
        (take(0), take(1))
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        // Its stdin ends, and so does it; by force if not.
        self._stdin = None;
        for _ in 0..100 {
            if self.child.try_wait().map_or(true, |s| s.is_some()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn thread(work: impl FnOnce() + Send + 'static) {
    let _ = nadb_store::threads::detached(std::thread::Builder::new().stack_size(256 << 10), work);
}

fn listen(mut from: impl Read + Send + 'static) -> Said {
    let said: Said = Default::default();
    let (text, open) = said.clone();
    thread(move || {
        let _open = open;
        let mut b = [0; 4096];
        while let Ok(n @ 1..) = from.read(&mut b) {
            text.lock().unwrap().push_str(&String::from_utf8_lossy(&b[..n]));
        }
    });
    said
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(5);

    #[test]
    fn talks_to_this_machine() {
        let h = Host::new("local").unwrap();
        let o = h.run("cat; echo oops >&2; exit 3", vec![b'x'; 1 << 20], S).unwrap();
        assert_eq!((o.code, o.out.len(), o.err.trim()), (3, 1 << 20, "oops"));
        assert_eq!(h.nadb("echo hello; echo '{\"ok\":true,\"n\":1}'", vec![], S).unwrap().num("n"), Some(1.0));
        assert_eq!(h.nadb("echo '{\"ok\":false,\"error\":\"no\"}'; exit 1", vec![], S).unwrap_err(), "no");
        assert_eq!(h.nadb("echo not found >&2; exit 127", vec![], S).unwrap_err(), "not found");
        assert!(h.run("sleep 9", vec![], Duration::from_millis(50)).err().unwrap().contains("no end"));
        let (t, j) = h.keep("echo '{\"ok\":true}'; cat", S).unwrap();
        assert!(j.yes("ok"));
        let since = Instant::now();
        drop(t);
        assert!(since.elapsed() < Duration::from_millis(900));
    }

    #[test]
    fn what_ssh_would_take_for_an_option() {
        for bad in ["", "-oProxyCommand=x", "a b", "a;b", "$(x)", "a'b"] {
            assert!(Host::new(bad).is_err(), "{}", bad);
        }
        let c = Host::new("ssh://root@db1:2222").unwrap().command("echo 'a b'");
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[args.len() - 3..], ["--", "ssh://root@db1:2222", "sh -c 'echo '\\''a b'\\'''"]);
        assert!(!args.iter().any(|a| a.contains("StrictHostKeyChecking") || a.contains("KnownHosts")));
        let h = Host("db1".into());
        assert!(h.no_ssh("x\nHost key verification failed.\n").contains("fingerprint"));
        assert!(h.no_ssh("@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\nHost key verification failed.").contains("another host key"));
    }
}
