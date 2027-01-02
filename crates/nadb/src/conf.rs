//! The settings file (`--config FILE`): what `nadb serve` takes, one setting a
//! line, under the names of its options.
//!
//!   # The same file for every node; only --id differs.
//!   node.0 = data 10.0.0.1:7100:7200
//!   node.1 = data 10.0.0.2:7100:7200
//!   node.2 = witness 10.0.0.3:7100:7200
//!   key-file = /etc/nadb/cluster.key
//!   mysql = 0.0.0.0:3306
//!
//! It is read into the command line, before that is looked at: so the command
//! line wins, and a setting means what its option means. (Over $NADB_CLUSTER
//! and the like it wins, as an option does.)

/// Those that take a value.
const VALUED: &[&str] = &["id", "dir", "cluster", "key-file", "tls", "tls-cert", "tls-key", "http-origin", "durability", "cache-mb", "min-free-mb", "election-ms", "slow-ms", "differences", "http", "ui", "mysql", "console-backup-dir", "secure-file-priv"];
/// Those that are given alone; here `= true` or `= false`.
const FLAGS: &[&str] = &["insecure-lan", "local-infile"];
/// What a command that only talks to a cluster needs of it.
const FOR_COMMANDS: &[&str] = &["cluster", "key-file", "tls"];

/// The settings in `text` in their order; the `node.N` lines are one `cluster`.
pub fn parse(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut nodes: Vec<(String, String)> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let err = |e: String| format!("line {}: {}", i + 1, e);
        let line = plain(line);
        if line.is_empty() {
            continue;
        }
        let (name, value) = line.split_once('=').map(|(n, v)| (n.trim(), v.trim())).ok_or_else(|| err(format!("'{}' is not a setting: write name = value", line)))?;
        let value = match value.strip_prefix('"') {
            Some(v) => v.strip_suffix('"').ok_or_else(|| err(format!("{}: the closing \" is missing", name)))?,
            None => value,
        };
        if value.is_empty() || value.starts_with("--") {
            return Err(err(format!("{} needs a value (leave the line out for the default)", name)));
        }
        if let Some(id) = name.strip_prefix("node.") {
            let spec = node(id, value).map_err(err)?;
            if nodes.iter().any(|n| n.0 == id) {
                return Err(err(format!("node.{} is there twice", id)));
            }
            nodes.push((id.into(), spec));
            continue;
        }
        // (How nadb setup gets to that machine.)
        if name.strip_prefix("ssh.").is_some_and(|id| id.parse::<u32>().is_ok()) {
            continue;
        }
        if !VALUED.contains(&name) && !FLAGS.contains(&name) {
            return Err(err(format!("unknown setting '{}' (known: node.N {} {})", name, VALUED.join(" "), FLAGS.join(" "))));
        }
        // (Two keys while they are changed, as on the command line.)
        if name != "key-file" && out.iter().any(|o| o.0 == name) {
            return Err(err(format!("{} is there twice", name)));
        }
        if FLAGS.contains(&name) && !matches!(value, "true" | "false") {
            return Err(err(format!("{} is true or false", name)));
        }
        if name == "cluster" {
            crate::cluster::parse(value).map_err(|e| err(format!("cluster: {}", e)))?;
        }
        out.push((name.into(), value.into()));
    }
    if !nodes.is_empty() {
        if out.iter().any(|o| o.0 == "cluster") {
            return Err("the nodes are named twice: by node.N lines and by cluster = ...; keep one of them".into());
        }
        let spec = nodes.into_iter().map(|n| n.1).collect::<Vec<_>>().join(",");
        crate::cluster::parse(&spec)?;
        out.push(("cluster".into(), spec));
    }
    Ok(out)
}

/// The `ssh.N = user@host` lines, for nadb setup: node and machine.
pub fn machines(text: &str) -> Result<Vec<(u32, String)>, String> {
    let mut out: Vec<(u32, String)> = Vec::new();
    for l in text.lines() {
        let Some((name, value)) = plain(l).split_once('=') else { continue };
        let Some(id) = name.trim().strip_prefix("ssh.").and_then(|i| i.parse().ok()) else { continue };
        if out.iter().any(|o| o.0 == id) {
            return Err(format!("ssh.{} is there twice", id));
        }
        out.push((id, value.trim().trim_matches('"').to_string()));
    }
    Ok(out)
}

/// Without a comment: # at the start or after a space, outside of quotes.
pub fn plain(line: &str) -> &str {
    let (mut quoted, mut before) = (false, ' ');
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '#' if !quoted && before.is_whitespace() => return line[..i].trim(),
            _ => {}
        }
        before = c;
    }
    line.trim()
}

/// `node.0 = data 10.0.0.1:7100:7200` as --cluster has it.
fn node(id: &str, value: &str) -> Result<String, String> {
    let how = || format!("node.{}: write node.{} = data HOST:PEERPORT:CLIENTPORT (or witness ...)", id, id);
    let (kind, at) = value.split_once(char::is_whitespace).ok_or_else(how)?;
    let kind = match kind {
        "data" => "D",
        "witness" => "W",
        _ => return Err(how()),
    };
    let at = at.trim();
    if at.contains([',', '=', '@']) || at.contains(char::is_whitespace) {
        return Err(how());
    }
    let spec = format!("{}={}@{}", id, kind, at);
    // (With a data node beside it: a witness alone is no cluster.)
    let other = if id == "0" { 1 } else { 0 };
    crate::cluster::parse(&format!("{},{}=D@x:1:2", spec, other)).map_err(|e| format!("node.{}: {}", id, e.replace(&format!("'{}': ", spec), "")))?;
    Ok(spec)
}

pub fn read(file: &str) -> Result<Vec<(String, String)>, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("--config {}: {}", file, e))?;
    parse(&text).map_err(|e| format!("{}: {}", file, e))
}

/// Put what --config names into the command line, except what is there
/// already. `serve` takes all of it, other commands how to reach the cluster.
pub fn into_args(args: &mut Vec<String>) -> Result<(), String> {
    let Some(at) = args.iter().position(|a| a == "--config") else { return Ok(()) };
    let file = args.get(at + 1).filter(|f| !f.starts_with("--")).cloned().ok_or("--config needs a file")?;
    let given = args.clone();
    let serve = given[0] == "serve";
    for (name, value) in read(&file)? {
        let option = format!("--{}", name);
        if given.contains(&option) || value == "false" && FLAGS.contains(&name.as_str()) || !serve && !FOR_COMMANDS.contains(&name.as_str()) {
            continue;
        }
        args.push(option);
        if !FLAGS.contains(&name.as_str()) {
            args.push(value);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "\u{20}# a comment\n\nnode.0 = data 10.0.0.1:7100:7200\nnode.1=data   db2.example.com:7100:7200 # the second\nnode.2 = witness [::1]:7100:7200\nid = 1\ndir = \"/srv/a # b\"\nkey-file = /k/new\nkey-file = /k/old\ninsecure-lan = false\nmysql = 0.0.0.0:3306\n";

    fn args(a: &str) -> Vec<String> {
        a.split(' ').map(String::from).collect()
    }

    #[test]
    fn reads_what_serve_takes() {
        assert_eq!(parse("console-backup-dir = /backups").unwrap()[0].0, "console-backup-dir");
        assert_eq!(parse("differences = locks=refuse, engines=warn").unwrap(), [("differences".to_string(), "locks=refuse, engines=warn".to_string())]);
        let s = parse(GOOD).unwrap();
        let get = |n: &str| s.iter().filter(|x| x.0 == n).map(|x| x.1.as_str()).collect::<Vec<_>>();
        assert_eq!(get("cluster"), ["0=D@10.0.0.1:7100:7200,1=D@db2.example.com:7100:7200,2=W@[::1]:7100:7200"]);
        assert_eq!((get("dir"), get("key-file"), get("mysql")), (vec!["/srv/a # b"], vec!["/k/new", "/k/old"], vec!["0.0.0.0:3306"]));
        assert_eq!(parse("cluster = 0=D@h:1:2").unwrap(), [("cluster".to_string(), "0=D@h:1:2".to_string())]);
        assert!(parse("").unwrap().is_empty());
        let t = "ssh.0 = root@db1 # first\nid = 1\nssh.2 = \"ssh://a@b:22\"";
        assert_eq!(parse(t).unwrap().len(), 1);
        assert_eq!(machines(t).unwrap(), [(0, "root@db1".to_string()), (2, "ssh://a@b:22".to_string())]);
        assert!(machines("ssh.0 = a\nssh.0 = b").is_err() && parse("ssh.x = a").is_err());
    }

    #[test]
    fn an_error_names_the_line() {
        for (text, line, says) in [
            ("id = 1\nmysqll = 1:2", 2, "unknown setting 'mysqll'"),
            ("\n\nid", 3, "not a setting"),
            ("id =", 1, "needs a value"),
            ("id = --dir", 1, "needs a value"),
            ("id = 1\nid = 2", 2, "twice"),
            ("dir = \"/x", 1, "closing"),
            ("insecure-lan = yes", 1, "true or false"),
            ("cluster = 0=X@h:1:2", 1, "kind must be"),
            ("node.0 = data h:1:2\nnode.0 = data h:1:2", 2, "twice"),
            ("node.0 = date h:1:2", 1, "HOST:PEERPORT"),
            ("node.x = data h:1:2", 1, "bad id"),
            ("node.0 = data h:1", 1, "bad peer port"),
            ("node.0 = data h:1:2,1=D@h:3:4", 1, "HOST:PEERPORT"),
        ] {
            let e = parse(text).unwrap_err();
            assert!(e.starts_with(&format!("line {}: ", line)) && e.contains(says), "{:?}: {}", text, e);
        }
        assert!(parse("node.0 = data h:1:2\ncluster = 0=D@h:1:2").unwrap_err().contains("keep one"));
        assert!(parse("node.0 = witness h:1:2").unwrap_err().contains("at least one data node"));
    }

    #[test]
    fn local_infile_is_an_opt_in_for_serve_only() {
        let file = std::env::temp_dir().join(format!("nadb-infile-conf-{}", std::process::id()));
        for (text, enabled) in [("", false), ("local-infile = false", false), ("local-infile = true", true)] {
            std::fs::write(&file, text).unwrap();
            for command in ["serve", "status"] {
                let mut a = vec![command.into(), "--config".into(), file.to_str().unwrap().into()];
                into_args(&mut a).unwrap();
                assert_eq!(a.iter().any(|v| v == "--local-infile"), enabled && command == "serve");
            }
        }
        std::fs::remove_file(file).unwrap();
        assert!(parse("local-infile = yes").unwrap_err().contains("true or false"));
    }

    #[test]
    fn the_command_line_wins() {
        let f = std::env::temp_dir().join(format!("nadb-conf-{}", std::process::id()));
        std::fs::write(&f, GOOD).unwrap();
        let f = f.to_str().unwrap();
        let mut a = args(&format!("serve --config {} --id 0 --key-file /mine", f));
        into_args(&mut a).unwrap();
        let all = |n: &str| a.iter().zip(&a[1..]).filter(|x| x.0 == n).map(|x| x.1.as_str()).collect::<Vec<_>>();
        assert_eq!((all("--id"), all("--key-file"), all("--dir")), (vec!["0"], vec!["/mine"], vec!["/srv/a # b"]));
        assert!(!a.iter().any(|a| a == "--insecure-lan"));
        let mut a = args(&format!("status --config {}", f));
        into_args(&mut a).unwrap();
        assert_eq!(a.iter().filter(|a| a.starts_with("--")).collect::<Vec<_>>(), ["--config", "--key-file", "--key-file", "--cluster"]);
        std::fs::remove_file(f).unwrap();
        assert!(into_args(&mut args("serve --config /none/there")).unwrap_err().contains("/none/there"));
        assert!(into_args(&mut args("serve --config")).is_err());
    }
}
