//! `nadb status` while a node hangs: that is when somebody looks at it.

mod common;

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Cluster {
    nodes: Vec<Child>,
    dir: PathBuf,
    spec: String,
    key: Option<PathBuf>,
}

impl Drop for Cluster {
    fn drop(&mut self) {
        for n in &mut self.nodes {
            let _ = n.kill(); // (Ends a stopped one too.)
            let _ = n.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Cluster {
    fn start(name: &str, key: bool) -> Cluster {
        let dir = std::env::temp_dir().join(format!("nadb-status-{}-{}", name, std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = common::ports(6);
        let spec = format!("0=D@127.0.0.1:{}:{},1=D@127.0.0.1:{}:{},2=W@127.0.0.1:{}:{}", p[0], p[3], p[1], p[4], p[2], p[5]);
        let mut c = Cluster { nodes: Vec::new(), key: key.then(|| dir.join("key")), dir, spec };
        if let Some(k) = &c.key {
            assert!(c.nadb(&[]).args(["key", "new"]).arg(k).stdout(Stdio::null()).status().unwrap().success());
        }
        for i in 0..3 {
            let log = std::fs::File::create(c.dir.join(format!("{}.log", i))).unwrap();
            let node = c.nadb(&["serve", "--new-cluster", "--id", &i.to_string(), "--dir"]).arg(c.dir.join(i.to_string())).stdout(Stdio::null()).stderr(log).spawn().unwrap();
            c.nodes.push(node);
        }
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            for (i, n) in c.nodes.iter_mut().enumerate() {
                assert!(n.try_wait().unwrap().is_none(), "node {} is not running: {}", i, std::fs::read_to_string(c.dir.join(format!("{}.log", i))).unwrap());
            }
            let (said, _) = c.status();
            if said.contains("peacekeeper") && !said.contains("DOWN") {
                return c;
            }
            assert!(Instant::now() < until, "{}", said);
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn nadb(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nadb"));
        c.args(args).env("NADB_CLUSTER", &self.spec).env_remove("NADB_TLS").env_remove("NADB_KEY_FILE");
        if let Some(k) = self.key.as_ref().filter(|k| k.exists()) {
            c.env("NADB_KEY_FILE", k);
        }
        c
    }

    fn status(&self) -> (String, Duration) {
        let t = Instant::now();
        let out = self.nadb(&["status"]).output().unwrap();
        (String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr), t.elapsed())
    }

    fn signal(&self, i: usize, what: &str) {
        assert!(Command::new("kill").args([what, &self.nodes[i].id().to_string()]).status().unwrap().success());
    }
}

/// Each node in turn, so the one that leads too.
fn a_frozen_node_is_named(name: &str, key: bool) {
    let mut c = Cluster::start(name, key);
    for i in 0..3 {
        c.signal(i, "-STOP");
        let (said, took) = c.status();
        c.signal(i, "-CONT");
        assert!(took < Duration::from_secs(3), "{:?}\n{}", took, said);
        for (n, l) in said.lines().skip(1).enumerate() {
            assert_eq!(l.contains("DOWN"), n == i, "node {} is frozen:\n{}", i, said);
            assert!(l.starts_with(&n.to_string()) && (n != i || l.contains("accepted the connection but did not answer within 2 s")), "{}", said);
        }
        assert_eq!(said.lines().count(), 4, "{}", said);
    }
    // One that is gone is told apart, and at once.
    c.nodes[2].kill().unwrap();
    c.nodes[2].wait().unwrap();
    let (said, took) = c.status();
    let last = said.lines().last().unwrap();
    assert!(took < Duration::from_secs(1) && last.contains("DOWN") && last.contains("refused"), "{:?}\n{}", took, said);
}

#[test]
fn status_names_a_frozen_node() {
    a_frozen_node_is_named("open", false);
}

/// With a cluster key it hangs in the handshake, which has its own patience.
#[test]
fn status_names_a_frozen_node_with_a_key() {
    a_frozen_node_is_named("key", true);
}
