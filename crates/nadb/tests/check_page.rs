//! `nadb check --page`: who may ask it, and a check from drop to report; and
//! `--source` and `--html` as a person runs them.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Page {
    child: Child,
    dir: PathBuf,
    port: u16,
    ticket: String,
    key: String,
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nadb-page-test-{}-{}", name, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

impl Page {
    fn open(name: &str) -> Page {
        let dir = folder(name);
        let mut child = Command::new(env!("CARGO_BIN_EXE_nadb")).args(["check", "--page"]).env("TMPDIR", &dir).stdout(Stdio::piped()).spawn().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap()).lines();
        let l = out.by_ref().map(Result::unwrap).find(|l| l.contains("http://")).unwrap();
        // (The rest, so that it can write it.)
        std::thread::spawn(move || out.count());
        let (at, ticket) = l.trim().split_once("/#").unwrap();
        Page { child, dir, port: at.strip_prefix("http://127.0.0.1:").unwrap().parse().unwrap(), ticket: ticket.into(), key: String::new() }
    }

    /// The status, and the answer.
    fn raw(&self, first: &str, head: &str, body: &[u8]) -> (u16, String) {
        let mut c = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        c.write_all(format!("{} HTTP/1.1\r\n{}Content-Length: {}\r\n\r\n", first, head, body.len()).as_bytes()).unwrap();
        let _ = c.write_all(body);
        let mut a = Vec::new();
        let _ = c.read_to_end(&mut a);
        let a = String::from_utf8_lossy(&a).into_owned();
        let (h, b) = a.split_once("\r\n\r\n").unwrap_or((&a, ""));
        (h.get(9..12).and_then(|s| s.parse().ok()).unwrap_or(0), b.to_string())
    }

    fn ask(&self, first: &str, body: &[u8]) -> (u16, String) {
        self.raw(first, &format!("Host: 127.0.0.1:{0}\r\nOrigin: http://127.0.0.1:{0}\r\nX-Nadb-Check: {1}\r\n", self.port, self.key), body)
    }

    fn until(&self, state: &str) -> String {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            let (_, s) = self.ask("GET /state", b"");
            if s.contains(&format!("\"state\":\"{}\"", state)) {
                return s;
            }
            assert!(Instant::now() < end, "{}", s);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn enter(&mut self) {
        let (code, a) = self.ask("POST /open", self.ticket.clone().as_bytes());
        assert_eq!(code, 200, "{}", a);
        self.key = a.split("\"key\":\"").nth(1).unwrap().split('"').next().unwrap().into();
    }
}

fn files_in(d: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(d).into_iter().flatten().flatten().flat_map(|e| if e.path().is_dir() { files_in(&e.path()) } else { vec![e.path()] }).collect()
}

#[test]
fn only_the_page_itself_may_ask() {
    let mut p = Page::open("who");
    let (port, ticket) = (p.port, p.ticket.clone());
    // The page has nothing of anybody's in it, nor the token.
    let (code, page) = p.ask("GET /", b"");
    assert!(code == 200 && page.contains("Everything stays on this machine") && !page.contains(&ticket));
    // Another name for this machine, another site, no key.
    assert_eq!(p.raw("GET /", &format!("Host: evil.example:{}\r\n", port), b"").0, 403);
    assert_eq!(p.raw("GET /", "", b"").0, 403);
    for h in ["Origin: http://evil.example", "Origin: null", "Origin: http://127.0.0.1:1", "Sec-Fetch-Site: cross-site", "Sec-Fetch-Site: same-site"] {
        assert_eq!(p.raw("POST /open", &format!("Host: 127.0.0.1:{}\r\n{}\r\n", port, h), ticket.as_bytes()).0, 403, "{}", h);
    }
    for (what, body) in [("POST /open", "wrong"), ("POST /open", ""), ("GET /state", ""), ("GET /report.json", ""), ("PUT /file?path=a.sql", "x"), ("POST /start", "{}"), ("POST /stop", ""), ("POST /new", "")] {
        assert_eq!(p.ask(what, body.as_bytes()).0, 403, "{}", what);
    }
    // The token works, once.
    p.enter();
    assert_eq!(p.ask("POST /open", ticket.as_bytes()).0, 403);
    assert_eq!(p.ask("GET /state", b"").0, 200);
    let foreign = format!("Host: 127.0.0.1:{}\r\nOrigin: http://evil.example\r\nX-Nadb-Check: {}\r\n", port, p.key);
    assert_eq!(p.raw("GET /state", &foreign, b"").0, 403, "not even with the key");
    // No way out of its folder, and no option among the files.
    for path in ["..%2Fa", "%2Ftmp%2Fa", "a%2F..%2F..%2Fb", "", "a%00", "%zz", "."] {
        assert_eq!(p.ask(&format!("PUT /file?path={}", path), b"x").0, 409, "{}", path);
    }
    assert_eq!(p.ask("PUT /file?path=--report", b"SELECT 1;").0, 200);
    assert_eq!(p.ask("PUT /file?path=--report", b"SELECT 2;").0, 409, "not over another");
    for body in ["{\"sql\":[\"../x\"]}", "{\"sql\":[\"nothere.sql\"]}", "{\"sql\":[],\"db\":\"--page\"}", "{"] {
        assert_eq!(p.ask("POST /start", body.as_bytes()).0, 409, "{}", body);
    }
    assert_eq!(p.ask("POST /start", b"{\"sql\":[\"--report\"]}").0, 200);
    p.until("done");
    // Only this machine: every address it listens on is 127.0.0.1.
    let hex = format!(":{:04X}", port);
    let tcp = std::fs::read_to_string("/proc/net/tcp").unwrap() + &std::fs::read_to_string("/proc/net/tcp6").unwrap_or_default();
    let on: Vec<&str> = tcp.lines().filter_map(|l| l.split_whitespace().nth(1).filter(|_| l.split_whitespace().nth(3) == Some("0A"))).filter(|a| a.ends_with(&hex)).collect();
    assert_eq!(on, [format!("0100007F{}", hex)]);
}

#[test]
fn from_drop_to_report() {
    use std::os::unix::fs::PermissionsExt;
    let mut p = Page::open("run");
    p.enter();
    let dump = "CREATE DATABASE shop;\nUSE shop;\nCREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(5));\nINSERT INTO t VALUES (1,'a'),(2,'b'),(3,'c');\nINSERT INTO t VALUES (4,'<script>alert(1)</script>');\nCREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.v = @x;\n";
    assert_eq!(p.ask("PUT /file?path=my%20shop.sql", dump.as_bytes()).0, 200);
    assert_eq!(p.ask("PUT /file?path=app%2Fdb%2Fa.js", b"q('SELECT v FROM t WHERE id = ' + id);\nq(`SELECT * FROM ${x}`);\nq('SELECT v FROM t')").0, 200);
    let kept = files_in(&p.dir);
    assert_eq!(kept.len(), 2);
    for f in &kept {
        assert_eq!(std::fs::metadata(f).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(f.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    }
    assert_eq!(p.ask("POST /start", b"{\"sql\":[\"my shop.sql\"],\"log\":\"\",\"source\":true,\"db\":\"\"}").0, 200);
    p.until("done");
    let (_, part) = p.ask("GET /report", b"");
    assert!(part.contains("2 things must change before this database can move") && part.contains("my shop.sql:5") && part.contains("app/db/a.js:2"), "{}", part);
    assert!(part.contains("&lt;script&gt;alert(1)") && !part.contains("<script"));
    assert!(part.contains("shop.t") && part.contains("3 rows put in"), "{}", part);
    let (_, json) = p.ask("GET /report.json", b"");
    assert!(json.contains("\"must_change\":2,") && json.contains("\"source\":{\"files\":1,\"statements\":3,\"not_put_together\":1}") && json.contains("{\"name\":\"shop.t\",\"rows\":3}"), "{}", json);
    assert!(files_in(&p.dir).is_empty(), "what was dropped is gone");

    // Stopped in the middle: it says so, and nothing is left.
    let mut long = String::from("CREATE TABLE t (id INT PRIMARY KEY AUTO_INCREMENT, v INT);\n");
    (0..200_000).for_each(|i| long += &format!("INSERT INTO t (v) VALUES ({});\n", i));
    assert_eq!(p.ask("POST /new", b"").0, 200);
    assert_eq!(p.ask("PUT /file?path=long.sql", long.as_bytes()).0, 200);
    assert_eq!(p.ask("POST /start", b"{\"sql\":[\"long.sql\"]}").0, 200);
    let end = Instant::now() + Duration::from_secs(30);
    while !p.ask("GET /state", b"").1.contains("\"statements\":") {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(p.ask("POST /new", b"").0, 409);
    assert_eq!(p.ask("POST /stop", b"").0, 200);
    assert!(p.until("failed").contains("The check was stopped."));
    assert!(files_in(&p.dir).is_empty());

    // Ctrl-C in the middle of another.
    assert_eq!(p.ask("PUT /file?path=long.sql", long.as_bytes()).0, 200);
    assert_eq!(p.ask("POST /start", b"{\"sql\":[\"long.sql\"]}").0, 200);
    std::thread::sleep(Duration::from_millis(700));
    assert!(Command::new("kill").args(["-INT", &p.child.id().to_string()]).status().unwrap().success());
    assert_eq!(p.child.wait().unwrap().code(), Some(0));
    assert_eq!(std::fs::read_dir(&p.dir).unwrap().count(), 0, "no folder is left");
}

#[test]
fn source_and_html() {
    let dir = folder("html");
    let nadb = |args: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_nadb")).arg("check").args(args).current_dir(&dir).env("TMPDIR", &dir).output().unwrap();
        (o.status.code().unwrap(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    std::fs::create_dir_all(dir.join("app/node_modules")).unwrap();
    std::fs::write(dir.join("t.sql"), "CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(20));\nINSERT INTO t VALUES (1,'a');\n").unwrap();
    std::fs::write(dir.join("app/node_modules/x.js"), "q('SELECT nothing FROM here')").unwrap();
    let source = "cur.execute('DROP TABLE t')\ncur.execute('DELETE FROM t')\ncur.execute('SELECT v FROM t WHERE id = %s', (i,))\ncur.execute('SELECT v FROM t WHERE MATCH(v) AGAINST (%s WITH QUERY EXPANSION)', (i,))\ncur.execute(f'SELECT {c} FROM t')\nprint('select a file from the list')\ncur.execute('SELECT v FROM t WHERE id = 1')\n";
    std::fs::write(dir.join("app/m.py"), source).unwrap();
    let (code, said) = nadb(&["t.sql", "--source", "app", "--report", "r.json", "--html", "r.html"]);
    assert_eq!(code, 1, "{}", said);
    assert!(said.contains("Must change (1)\n  app/m.py:4 ") && said.contains("7 SQL statements found in 1 source file; 1 of them"), "{}", said);
    // Neither took the table or its row from the others, and none of what
    // was not run counts as run.
    assert!(!said.contains("table app.t does not exist") && said.contains("1 CREATE TABLE, 1 DELETE, 1 INSERT, 1 SELECT"), "{}", said);
    assert!(said.contains("query builders and ORMs make") && said.contains("left out: node_modules"), "{}", said);

    // The page, from the check and from its JSON.
    let page = std::fs::read_to_string(dir.join("r.html")).unwrap();
    assert!(page.contains("1 thing must change before this database can move") && page.contains("app/m.py:4"));
    assert_eq!(nadb(&["r.json", "--html", "again.html"]).0, 0);
    assert_eq!(std::fs::read_to_string(dir.join("again.html")).unwrap(), page);
    std::fs::write(dir.join("no.json"), "{\"a\":1}").unwrap();
    assert_eq!(nadb(&["no.json", "--html", "x.html"]).0, 2);
    assert_eq!(nadb(&["t.sql", "--source", "nowhere"]).0, 2);
    assert_ne!(nadb(&["t.sql", "--page", "1"]).0, 0);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A file that is half here is not checked (P267: the rest came after the
/// report, which said that all is well).
#[test]
fn a_half_file_is_not_checked() {
    let mut p = Page::open("half");
    p.enter();
    let mut c = TcpStream::connect(("127.0.0.1", p.port)).unwrap();
    let (first, rest) = ("SELECT 1;\n", "SELECT nope FROM nowhere;\n");
    write!(c, "PUT /file?path=half.sql HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nOrigin: http://127.0.0.1:{0}\r\nX-Nadb-Check: {1}\r\nContent-Length: {2}\r\n\r\n{3}", p.port, p.key, first.len() + rest.len(), first).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let ask = br#"{"sql":["half.sql"]}"#;
    assert_eq!(p.ask("POST /start", ask).0, 409);
    assert_eq!(p.ask("POST /new", b"").0, 409);
    c.write_all(rest.as_bytes()).unwrap();
    let mut a = String::new();
    c.read_to_string(&mut a).unwrap();
    assert!(a.contains("200 OK"), "{}", a);
    assert_eq!(p.ask("POST /start", ask).0, 200);
    p.until("done");
    let r = p.ask("GET /report.json", b"").1;
    assert!(r.contains("nowhere"), "{}", r);
}
