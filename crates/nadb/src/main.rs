//! nadb — Not Another Database (experimental).
//!
//!   nadb try    [--dir DIR] [--port N]       a cluster of three on this machine, to look at (Ctrl-C or nadb try --stop ends it)
//!   nadb setup  [--plan FILE] [--yes | --check | --undo] [--user NAME] [--password-file FILE] [--json]   a cluster on machines that ssh reaches: asks, looks, shows the plan, does it (docs/13-setup.md)
//!   nadb setup  --web [PORT] [--plan FILE] [--user NAME]   the same as a page in a browser on this machine
//!   nadb install --id N --config FILE [--new-cluster] [--key-file FILE | --key-stdin] [--dry-run | --check] [--json]   this machine as node N: a systemd service (--new-cluster: there is no data yet on any node; docs/13-setup.md)
//!   nadb upgrade [--check] [--yes] [--version X | --file FILE] [--from URL] [--service NAME | --user-service NAME]   this machine's node on the newest release, its data where it is (also: nadb --upgrade; docs/13-setup.md, 4a)
//!   nadb uninstall [--data] [--yes] [--dry-run] [--undo NAME]   the service away again; with --data its data, settings and key too
//!   nadb serve  --id N --dir PATH --cluster SPEC | --config FILE   a node, in the foreground
//!                                            [--mysql ADDR [--local-infile]] [--http ADDR [--ui DIR]] [--new-cluster] [--insecure-lan]
//!                                            [--durability instant|default] [--cache-mb N] [--min-free-mb N] [--election-ms N] [--slow-ms N]
//!                                            [--differences WAYS]
//!                                            (--http: HTTP API and console, --ui: its files from DIR; all of them: docs/13-setup.md, 5)
//!   nadb status [--cluster SPEC]
//!   nadb hand-over [--cluster SPEC]          the lead to another data node, before a planned stop (every node has to know this command)
//!   nadb go-on                               nobody leads, and a node will not come back with its files: what is lost
//!                                            without it, and how to go on (--give-up-node N --code CODE)
//!   nadb short-rows stop|go|faster [--node N]   companions of older table files: make none, a tenth, half of the time (docs/07)
//!   nadb status --seen                       somebody has seen that the cluster went on after a majority had crashed: say it no more
//!   nadb top [--once] [--cluster SPEC]      live dashboard (q quits)
//!   nadb put KEY VALUE [--fast | --instant] [--cluster SPEC]
//!   nadb get KEY [--at INDEX] [--node N] [--cluster SPEC]
//!   nadb scan PREFIX|'*' [--limit N] [--at INDEX] [--node N] [--json]
//!   nadb del KEY [--fast | --instant] [--cluster SPEC]
//!   nadb sql "STATEMENT" [--db NAME]         as the operator, past accounts and policies
//!   nadb restore DUMP.sql --db NAME          load a mysqldump, then print the parity report
//!   nadb restore DUMP.sql --db NAME --verify-only   check an already loaded database against the dump (writes nothing)
//!   nadb restore DUMP.sql --db NAME --into-existing   rows also into tables that the dump does not make
//!   nadb backup --to DIR|FILE [--node N]     all data of one moment, from a running cluster
//!   nadb backup clear-job ID [--config FILE]   as root, only after the owning machine has stopped
//!   nadb backup verify FILE                  is it whole, and what is in it (needs no cluster)
//!   nadb backup restore FILE                 into an empty cluster (new data folders, no account made yet)
//!   nadb check FILE.sql|FOLDER... [--queries LOG] [--source FOLDER] [--db NAME] [--beside mysql://USER@HOST:PORT] [--report FILE.json] [--html FILE.html]
//!                                            can a MySQL database move? (runs it on a nadb of its own; docs/12-check.md)
//!   nadb check --page [PORT]                 the same on a page in your browser
//!   nadb zones [--from DIR]                  named time zones: this machine's /usr/share/zoneinfo into the cluster
//!   nadb log --dir DIR                       what is in a stopped node's log, and is it whole
//!   nadb log compare                         how far every node's log goes, and who has the rows
//!   nadb log cut --dir DIR --drop FROM..TO   a stopped node gives up entries that nobody has any more (docs/02-write-path.md, 5)
//!   nadb wait   --config FILE [--secs N] [--write] [--json]   until all nodes answer and one leads
//!   nadb login reset|block|allow NAME[@HOST] [--config FILE]   console login, as root on a node: take the authenticator away, bar the account, let it in again
//!   nadb account new --user NAME --password-stdin --config FILE   the first account, on a node's own machine
//!   nadb key new FILE                        a new cluster key
//!   nadb version
//!   nadb bench [--n 10000] [--conc 8] [--level default] [--size 100] [--cluster SPEC]
//!
//! SPEC: "0=D@host:peerport:clientport,1=D@...,2=W@..." (D = data, W = witness).
//! Every command also reads it from $NADB_CLUSTER.
//! --key-file FILE: the cluster key, for every command that talks to a cluster
//! (or $NADB_KEY_FILE). Given twice while keys are changed: the first is used,
//! both are accepted ($NADB_KEY_FILE=new,old).
//! A node without one listens on this machine only, unless --insecure-lan.
//! --tls on|require|off (or $NADB_TLS, the same for every node and command): on
//! is the default: with a key everything between nodes and from these commands is
//! encrypted, and MySQL clients and browsers may ask for it; require: they must.
//! --tls-cert FILE --tls-key FILE: the certificate those are shown (PEM), in place
//! of the one the node makes for itself.
//! --console-backup-dir DIR: allow approved backups in this private folder.
//! --differences accept|warn|refuse, or for some kinds only, locks=refuse,engines=warn
//! (or $NADB_DIFFERENCES): what the MySQL port does with a statement that runs, but not
//! as in MySQL. Kinds: locks, engines, settings, shows; without it all are accepted (docs/12-check.md).
//! --secure-file-priv DIR: LOAD DATA INFILE may read files in this folder.
//! --http-origin URL[,URL]: other pages that may use the HTTP API.
//! --config FILE: these from a file, one `name = value` a line (docs/13-setup.md);
//! what stands on the command line wins. Every command that talks to a cluster takes it.

mod cluster;
mod cluster_status;
mod conf;
mod copies;
mod copyroom;
mod codec;
mod differences;
mod fetch;
mod json;
mod kv;
mod link;
mod links;
mod tls;
mod login;
mod factor;
mod logtool;
mod server;
mod steps;
mod stream;
mod direct;
mod settings;
mod skip;
mod slow;
mod top;
mod reach;
mod remote;
mod setup;
mod setup_page;
mod trial;
mod restore;
mod http;
mod mysql;
mod accounts;
mod console;
mod console_sql;
mod hosts;
mod install;
mod room;
mod rowsec;
mod rules;
mod tokens;
mod kept;
mod auth;
mod snapshot;
mod start;
mod sysinfo;
mod wal;
mod diagnostics;
mod warnings;
#[cfg(test)]
mod power_tests;
mod limits;
mod memory;
mod locks;
mod order;
mod own;
mod parts;
mod equal_rows;
mod events;
mod overlay;
mod rowlocks;
mod prio;
mod rawtext;
mod plan_format;
mod processes;
mod quick;
mod words;
mod metrics;
mod answer;
mod backup;
mod web_backup;
mod check;
mod cut;
mod dumpset;
mod dumpproc;
mod dumptrig;
mod check_beside;
mod check_page;
mod upgrade;
mod updates;
mod uservars;
mod voters;
mod waiting;
mod goon;
mod rebuild;
mod refusal;
mod zones;
#[cfg(feature = "alloc-trace")]
mod alloctrace;
#[cfg(feature = "alloc-trace")]
#[global_allocator]
static TRACE: alloctrace::Trace = alloctrace::Trace;
#[cfg(all(target_os = "linux", target_env = "gnu", not(feature = "alloc-trace")))]
#[global_allocator]
static JEMALLOC: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

use cluster::Member;
use link::{connect, Role, Stream};

fn main() {
    nadb_sql::functions::hooks(|e| mysql::error_code("statement", e), || nadb_store::cpu::rows(1));
    // Statements are parsed, run and dropped by recursion, up to the depth
    // the parser allows (nadb-sql parser.rs MAX_DEPTH, MAX_HEIGHT). The
    // default 2 MiB is not enough for that and overflowing a stack ends the
    // process, so every thread gets 32 MiB (address space; only what is
    // touched is memory), this one included.
    if std::env::args().nth(1).as_deref() == Some("serve") {
        limits::files();
        limits::keep();
    }
    std::env::set_var("RUST_MIN_STACK", STACK.to_string());
    let main = std::thread::Builder::new().name("main".into()).stack_size(STACK).spawn(real_main).expect("start the main thread");
    if main.join().is_err() {
        std::process::exit(101);
    }
}

pub const STACK: usize = 32 << 20;

fn real_main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // (`nadb check --page` and `nadb setup --web`: any free port.)
    if let Some(i) = args.iter().position(|a| a == "--page" || a == "--web").filter(|i| args.get(i + 1).is_none_or(|p| p.starts_with("--"))) {
        args.insert(i + 1, "0".into());
    }
    if args.first().is_some_and(|a| a == "--upgrade") {
        args[0] = "upgrade".into();
    }
    let local_admin = args.first().is_some_and(|a| a == "login") || args.starts_with(&["backup".into(), "clear-job".into()]);
    if local_admin && !args.iter().any(|a| a == "--config") {
        args.extend(["--config".into(), "/etc/nadb/nadb.conf".into()]);
    }
    // (Those read the file themselves.)
    if args.first().is_none_or(|a| !matches!(a.as_str(), "install" | "account")) {
        conf::into_args(&mut args).unwrap_or_else(|e| die(&e));
    }
    // (`uninstall --undo NAME`, and `setup --undo` alone.)
    let valued = |a: &str| VALUED.contains(&a) || a == "--undo" && args[0] == "uninstall";
    // Every option is known: an unknown or misspelt one (--verify-only=true)
    // must stop the command, never be ignored (a "verify" that restores).
    const FLAGS: &[&str] = &["--fast", "--instant", "--default", "--json", "--once", "--verify", "--verify-only", "--insecure-lan", "--local-infile", "--progress", "--stop", "--data", "--dry-run", "--check", "--key-stdin", "--finish", "--yes", "--listen", "--password-stdin", "--write", "--new-cluster", "--into-existing", "--seen"];
    const VALUED: &[&str] = &["--console-backup-dir", "--secure-file-priv", "--drop", "--at", "--beside", "--cache-mb", "--cluster", "--code", "--conc", "--config", "--db", "--dir", "--durability", "--election-ms", "--slow-ms", "--differences", "--file", "--from", "--give-up-node", "--html", "--http", "--http-origin", "--id", "--key-file", "--level", "--limit", "--min-free-mb", "--mysql", "--n", "--node", "--page", "--password-file", "--plan", "--port", "--queries", "--report", "--run", "--secs", "--size", "--service", "--source", "--tls", "--tls-cert", "--tls-key", "--to", "--ui", "--user", "--user-service", "--version", "--web"];
    {
        // Options each command takes (anything else is refused: `restore
        // --verify` must not run a restore because bench knows --verify).
        let cmd_takes: &[&str] = match args.first().map(String::as_str) {
            Some("restore") => &["--config", "--cluster", "--key-file", "--tls", "--db", "--verify-only", "--into-existing"],
            Some("backup") => &["--config", "--cluster", "--key-file", "--tls", "--to", "--node"],
            Some("check") => &["--queries", "--db", "--report", "--beside", "--html", "--source", "--page", "--progress"],
            Some("zones") => &["--config", "--cluster", "--key-file", "--tls", "--from"],
            Some("bench") => &["--config", "--cluster", "--key-file", "--tls", "--n", "--conc", "--level", "--size", "--verify"],
            Some("try") => &["--dir", "--port", "--stop"],
            Some("install") => &["--new-cluster", "--id", "--config", "--key-file", "--key-stdin", "--dry-run", "--check", "--json", "--run", "--finish"],
            Some("upgrade") => &["--check", "--version", "--file", "--from", "--service", "--user-service", "--yes"],
            Some("setup") => &["--plan", "--yes", "--check", "--undo", "--user", "--password-file", "--json", "--web"],
            Some("reach") => &["--config", "--cluster", "--key-file", "--tls", "--id", "--run", "--listen", "--json"],
            Some("log") => &["--config", "--cluster", "--key-file", "--tls", "--dir", "--drop"],
            Some("hand-over") => &["--config", "--cluster", "--key-file", "--tls"],
            Some("go-on") => &["--config", "--cluster", "--key-file", "--tls", "--give-up-node", "--code"],
            Some("short-rows") => &["--config", "--cluster", "--key-file", "--tls", "--node"],
            Some("wait") => &["--config", "--cluster", "--key-file", "--tls", "--secs", "--write", "--json"],
            Some("login") => &["--config", "--cluster", "--key-file", "--tls"],
            Some("account") => &["--config", "--user", "--password-stdin", "--json"],
            Some("uninstall") => &["--data", "--undo", "--yes", "--dry-run", "--json"],
            Some("serve") => &["--console-backup-dir", "--secure-file-priv", "--new-cluster", "--config", "--cluster", "--key-file", "--insecure-lan", "--local-infile", "--tls", "--tls-cert", "--tls-key", "--http-origin", "--id", "--dir", "--durability", "--cache-mb", "--min-free-mb", "--election-ms", "--slow-ms", "--differences", "--http", "--ui", "--mysql"],
            _ => &[],
        };
        let mut i = 1;
        while i < args.len() {
            let a = args[i].as_str();
            if a.starts_with('-') && !a.starts_with("--") && a.parse::<f64>().is_err() {
                die(&format!("unknown option {} (options start with --)", a));
            }
            if a.starts_with("--") && a != "--key-file" && args[i + 1..].iter().any(|b| b == a) {
                die(&format!("{} given twice", a));
            }
            if a.starts_with("--") && !cmd_takes.is_empty() && !cmd_takes.contains(&a) {
                die(&format!("{} does not take {} (it takes: {})", args[0], a, cmd_takes.join(" ")));
            }
            if a.starts_with("--") {
                if valued(a) {
                    if args.get(i + 1).is_none_or(|v| v.starts_with("--")) {
                        die(&format!("{} needs a value", a));
                    }
                    i += 1;
                } else if !FLAGS.contains(&a) && a != "--undo" {
                    die(&format!("unknown option {} (options take no '=': write --db NAME, and flags alone)", a));
                }
            }
            i += 1;
        }
    }
    let get = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let positional: Vec<&String> = {
        let mut out = Vec::new();
        let mut skip = false;
        for a in args.iter().skip(1) {
            if skip {
                skip = false;
                continue;
            }
            if a.starts_with("--") {
                skip = valued(a);
                continue;
            }
            out.push(a);
        }
        out
    };
    let key_files = || -> Vec<String> {
        let given: Vec<String> = args.iter().enumerate().filter(|(_, a)| *a == "--key-file").filter_map(|(i, _)| args.get(i + 1).cloned()).collect();
        if given.is_empty() { std::env::var("NADB_KEY_FILE").unwrap_or_default().split(',').map(str::trim).filter(|f| !f.is_empty()).map(String::from).collect() } else { given }
    };
    let cluster = || -> Vec<Member> {
        let spec = get("--cluster").or_else(|| std::env::var("NADB_CLUSTER").ok()).unwrap_or_else(|| die("which cluster? Give --config FILE, --cluster SPEC or $NADB_CLUSTER"));
        let members = cluster::parse(&spec).unwrap_or_else(|e| die(&format!("--cluster: {}", e)));
        // Whoever talks to the cluster has its key.
        let files = key_files();
        if files.len() > 2 {
            die("two cluster keys at most: the new one and the one it replaces");
        }
        link::set_keys(&files).unwrap_or_else(|e| die(&e));
        link::set_members(&members);
        tls::set_mode(get("--tls").or_else(|| std::env::var("NADB_TLS").ok()).as_deref()).unwrap_or_else(|e| die(&e));
        members
    };
    let level = || if flag("--instant") { "instant" } else if flag("--fast") { "fast" } else { "default" };

    match args.first().map(String::as_str) {
        Some("serve") => {
            let id = get("--id").and_then(|s| s.parse().ok()).unwrap_or_else(|| die("serve needs --id N"));
            let dir = get("--dir").unwrap_or_else(|| die("serve needs --dir PATH"));
            let tls_files = match (get("--tls-cert"), get("--tls-key")) {
                (Some(c), Some(k)) => Some((c, k)),
                (None, None) => None,
                _ => die("--tls-cert and --tls-key go together"),
            };
            #[cfg(feature = "power")]
            if let Ok(to) = std::env::var("NADB_POWER_TRACE") {
                let fault = std::env::var("NADB_POWER_FAULT").ok();
                let sync = std::env::var("NADB_POWER_SYNC_MS").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
                nadb_power::trace::Tracer::start(dir.as_ref(), to.as_ref(), fault.as_deref(), Duration::from_millis(sync)).unwrap_or_else(|e| die(&format!("{to}: {e}")));
            }
            // A node whose tables cannot be read stops: another one has them.
            nadb_store::stop_with(|said| abort(said));
            nadb_store::slim::shorten_with(steps::shorten);
            nadb_store::slim::room_by(room::room);
            if let Some(mb) = get("--cache-mb") {
                nadb_store::cache::global().set_capacity(cache_bytes(&mb, limits::memory()).unwrap_or_else(|e| die(&e)));
            }
            nadb_sql::query::LOCAL_INFILE.store(flag("--local-infile"), std::sync::atomic::Ordering::Relaxed);
            if let Some(folder) = get("--secure-file-priv") {
                let folder = mysql::good_folder(folder.as_ref(), dir.as_ref(), &key_files().into_iter().chain(get("--tls-key")).collect::<Vec<_>>()).unwrap_or_else(|e| die(&e));
                let _ = nadb_sql::query::SECURE_FILE_PRIV.set(folder);
            }
            crate::slow::LIMIT.store(slow_us(get("--slow-ms")).unwrap_or_else(|e| die(&e)), std::sync::atomic::Ordering::Relaxed);
            if let Some(d) = get("--differences").or_else(|| std::env::var("NADB_DIFFERENCES").ok().filter(|d| !d.is_empty())) {
                differences::set_node(differences::read(&d).unwrap_or_else(|e| die(&format!("--differences: {}", e))));
            }
            server::serve(server::ServeOpts { id, backup_dir: get("--console-backup-dir").map(Into::into), min_free: min_free(get("--min-free-mb")).unwrap_or_else(|e| die(&e)), dir: dir.into(), cluster: cluster(), election_ms: election_ms(get("--election-ms")).unwrap_or_else(|e| die(&e)), durability: durability(get("--durability")).unwrap_or_else(|e| die(&e)), http: get("--http"), insecure_lan: flag("--insecure-lan"), new_cluster: flag("--new-cluster"), tls_files, http_origin: get("--http-origin").map(|o| o.split(',').map(|o| o.trim().trim_end_matches('/').to_string()).collect()).unwrap_or_default(), ui: get("--ui").map(Into::into), mysql: get("--mysql") });
        }
        Some("try") => {
            if !positional.is_empty() {
                die("usage: nadb try [--dir DIR] [--port N] [--stop]");
            }
            trial::run(trial::Ask { dir: get("--dir"), port: get("--port"), stop: flag("--stop") }).unwrap_or_else(|e| die(&e));
        }
        Some("setup") => {
            if let Some(p) = positional.first() {
                die(&format!("setup does not take '{}'", p));
            }
            let json = flag("--json");
            let done = setup::run(setup::Ask { plan: get("--plan"), yes: flag("--yes"), check: flag("--check"), undo: flag("--undo"), json, user: get("--user"), password_file: get("--password-file"), web: get("--web").map(|p| p.parse().unwrap_or_else(|_| die("--web takes a port"))) });
            if let Err(e) = done {
                if json {
                    println!("{}", json::obj([("step", "end".into()), ("ok", false.into()), ("error", e.into())]));
                    std::process::exit(1);
                }
                die(&e);
            }
        }
        Some("reach") => {
            let id = get("--id").and_then(|n| n.parse().ok()).unwrap_or_else(|| die("reach needs --id N"));
            let run = get("--run").unwrap_or_default();
            let spec = get("--cluster").unwrap_or_else(|| die("reach needs --config FILE"));
            let c = cluster::parse(&spec).unwrap_or_else(|e| die(&e));
            let me = c.iter().find(|m| m.id == id).unwrap_or_else(|| die("no such node"));
            say(if flag("--listen") { reach::listen(me, &run) } else { Ok(reach::look(&c, id, &run)) }, flag("--json"));
        }
        Some("wait") => {
            let secs = get("--secs").map_or(60, |n| n.parse().unwrap_or_else(|_| die("--secs takes a number")));
            say(reach::wait(&cluster(), secs, flag("--write")), flag("--json"));
        }
        Some("login") => {
            let [action, name] = positional[..] else { die("usage: nadb login reset|block|allow NAME[@HOST] [--config FILE]") };
            login::manage(cluster(), action, name).unwrap_or_else(|e| die(e));
        }
        Some("account") => {
            if positional.iter().map(|p| p.as_str()).collect::<Vec<_>>() != ["new"] || !flag("--password-stdin") {
                die("usage: nadb account new --user NAME --password-stdin --config FILE (the password on stdin, never on the command line)");
            }
            let file = get("--config").unwrap_or_else(|| die("account needs --config FILE"));
            let settings = conf::read(&file).unwrap_or_else(|e| die(&e));
            let mysql = settings.iter().find(|s| s.0 == "mysql").map(|s| s.1.as_str());
            let mut password = String::new();
            std::io::stdin().read_line(&mut password).unwrap_or_else(|e| die(&e.to_string()));
            say(reach::account(mysql, &get("--user").unwrap_or_else(|| "root".into()), password.trim_end_matches(['\r', '\n'])), flag("--json"));
        }
        Some(cmd @ ("install" | "uninstall")) => {
            if let Some(p) = positional.first() {
                die(&format!("{} does not take '{}'", cmd, p));
            }
            if args.iter().filter(|a| *a == "--key-file").count() > 1 {
                die("--key-file given twice");
            }
            let done = if cmd == "install" {
                install::install(&install::Ask { id: get("--id"), file: get("--config"), key_file: get("--key-file"), key_stdin: flag("--key-stdin"), dry: flag("--dry-run"), check: flag("--check"), run: get("--run"), finish: flag("--finish"), new_cluster: flag("--new-cluster") })
            } else {
                install::uninstall(flag("--data"), get("--undo").as_deref(), flag("--dry-run"), flag("--yes"))
            };
            say(done, flag("--json"));
        }
        Some("upgrade") => {
            if let Some(p) = positional.first() {
                die(&format!("upgrade does not take '{}'", p));
            }
            let service = match (get("--service"), get("--user-service")) {
                (Some(_), Some(_)) => die("--service and --user-service: one of them"),
                (_, Some(s)) => upgrade::Service { name: s, user: true },
                (s, None) => upgrade::Service { name: s.unwrap_or_else(|| "nadb".into()), user: false },
            };
            upgrade::run(&upgrade::Ask { check: flag("--check"), yes: flag("--yes"), version: get("--version"), file: get("--file"), from: get("--from"), service }).unwrap_or_else(|e| die(&e));
        }
        // (What nadb upgrade asks the old and the new program.)
        Some("version" | "--version") if flag("--data") => println!("nadb {} ({})\ndata {}", env!("CARGO_PKG_VERSION"), std::env::consts::ARCH, upgrade::data_format()),
        Some("version" | "--version") => println!("nadb {} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::ARCH),
        Some("key") => match positional.iter().map(|s| s.as_str()).collect::<Vec<_>>()[..] {
            ["new", file] => {
                link::new_key(file).unwrap_or_else(|e| die(&format!("{}: {}", file, e)));
                println!("wrote a new cluster key to {}. Copy it to every node and to where nadb's commands run, and give each of them --key-file {}. Whoever has it can read and change everything.", file, file);
            }
            _ => die("usage: nadb key new FILE"),
        },
        Some("status") if flag("--seen") => {
            let mut told = 0;
            for m in &cluster() {
                let said = match request(&m.client_addr(), "SEEN") {
                    Ok(r) if field(&r, "ok") == Some("true") => {
                        told += 1;
                        "seen".to_string()
                    }
                    Ok(r) => format!("not told: {}", field(&r, "error").unwrap_or("?")),
                    Err(e) => format!("not told: {e}. Once it runs it hears of it from the others"),
                };
                println!("node {}: {said}", m.id);
            }
            if told == 0 {
                std::process::exit(1);
            }
        }
        Some("short-rows") => {
            let (c, node) = (cluster(), get("--node"));
            let to: Vec<&Member> = c.iter().filter(|m| m.kind == nadb_core::NodeKind::Data && node.as_ref().is_none_or(|n| *n == m.id.to_string())).collect();
            let [how @ ("stop" | "go" | "faster")] = positional.iter().map(|s| s.as_str()).collect::<Vec<_>>()[..] else {
                die("usage: nadb short-rows stop|go|faster [--node N]: the companions of older table files (docs/07-storage-engine.md)");
            };
            let mut bad = to.is_empty();
            for m in to {
                let said = match request(&m.client_addr(), &format!("SHORTROWS {how}")) {
                    Ok(r) if field(&r, "ok") == Some("true") => format!("{how}, until its next start"),
                    Ok(r) => { bad = true; format!("not done: {}", field(&r, "error").unwrap_or("?")) }
                    Err(e) => { bad = true; format!("not done: {e}") }
                };
                println!("node {}: {said}", m.id);
            }
            if bad {
                die("not every node was told");
            }
        }
        Some("status") => status(&cluster()),
        Some("log") => {
            let dir = || std::path::PathBuf::from(get("--dir").unwrap_or_else(|| die("--dir DIR: the data folder of a stopped node")));
            let said = match (positional.iter().map(|p| p.as_str()).collect::<Vec<_>>()[..].first(), get("--drop")) {
                (None, None) => logtool::show(&dir()),
                (Some(&"cut"), Some(range)) => logtool::cut(&dir(), &range),
                (Some(&"compare"), None) => Ok(logtool::compare(&cluster())),
                _ => Err("usage: nadb log --dir DIR | nadb log compare | nadb log cut --dir DIR --drop FROM..TO".into()),
            };
            println!("{}", said.unwrap_or_else(|e| die(&e)));
        }
        Some("hand-over") => {
            if !positional.is_empty() {
                die("usage: nadb hand-over [--config FILE | --cluster SPEC]");
            }
            let leader = find_leader(&cluster()).unwrap_or_else(|| die("no Peacekeeper found"));
            let r = request(&leader.client_addr(), "HANDOVER").unwrap_or_else(|e| die(&format!("hand-over outcome unknown ({e}), check nadb status")));
            if field(&r, "ok") != Some("true") {
                die(field(&r, "detail").unwrap_or("hand-over refused, check that all voters support it"));
            }
            println!("Node {} handed over to node {} in term {}.", leader.id,
                field(&r, "node").unwrap_or("?"), field(&r, "term").unwrap_or("?"));
        }
        Some("go-on") => println!("{}", goon::run(&cluster(), get("--give-up-node"), get("--code")).unwrap_or_else(|e| die(&e))),
        Some("top") => top::run(cluster(), flag("--once")),
        Some("put") => {
            let (k, v) = match positional.as_slice() {
                [k, v, ..] => (k.as_str(), v.as_str()),
                _ => die("usage: nadb put KEY VALUE [--fast|--instant]"),
            };
            if k.contains(' ') {
                die("keys cannot contain spaces (yet)");
            }
            let t = Instant::now();
            let r = write_to_leader(&cluster(), &format!("PUT {} {} {}", level(), k, v));
            println!("{}  ({:.2} ms)", r, t.elapsed().as_secs_f64() * 1000.0);
        }
        Some("del") => {
            let k = positional.first().map(|s| s.as_str()).unwrap_or_else(|| die("usage: nadb del KEY"));
            println!("{}", write_to_leader(&cluster(), &format!("DEL {} {}", level(), k)));
        }
        Some(cmd @ ("get" | "scan")) => {
            let usage = "usage: nadb get KEY [--at INDEX] [--node N]  |  nadb scan PREFIX|'*' [--limit N] [--at INDEX] [--node N]";
            let k = positional.first().map(|s| s.as_str()).unwrap_or_else(|| die(usage));
            let c = cluster();
            let target = match get("--node") {
                Some(n) => c.iter().find(|m| m.id.to_string() == n).cloned().unwrap_or_else(|| die("no such node")),
                None => find_leader(&c).unwrap_or_else(|| die("no Peacekeeper reachable; try --node N for a (possibly stale) local read")),
            };
            let mut line = format!("{} {}", cmd.to_ascii_uppercase(), k);
            if let Some(at) = get("--at") {
                line += &format!(" AT {}", at);
            }
            if let Some(l) = get("--limit") {
                line += &format!(" LIMIT {}", l);
            }
            match request(&target.client_addr(), &line) {
                Ok(r) if cmd == "scan" && !flag("--json") && field(&r, "ok") == Some("true") => print_scan(&r),
                Ok(r) => println!("{}", r),
                Err(e) => die(&format!("node {}: {}", target.id, e)),
            }
        }
        Some("sql") => {
            let text = positional.first().map(|s| s.as_str()).unwrap_or_else(|| die("usage: nadb sql \"STATEMENT\" [--db NAME]"));
            let mut c = SqlConn::new(cluster());
            println!("{}", c.run(&get("--db").unwrap_or_else(|| "main".into()), text));
        }
        Some("restore") => {
            if positional.len() != 1 {
                die(&format!("usage: nadb restore DUMP.sql --db NAME [--verify-only | --into-existing] (one dump file; got {})", positional.len()));
            }
            let file = positional[0].to_string();
            let db = get("--db").unwrap_or_else(|| die("restore needs --db NAME (the database the dump's tables go into)"));
            if flag("--verify-only") && flag("--into-existing") {
                die("--verify-only writes nothing: leave out --into-existing");
            }
            restore::run(cluster(), &file, &db, flag("--verify-only"), flag("--into-existing"));
        }
        Some("backup") => match (positional.iter().map(|s| s.as_str()).collect::<Vec<_>>()[..].as_ref(), get("--to")) {
            ([], Some(to)) => backup::take(&cluster(), &to, get("--node").as_deref()),
            (["clear-job", id], None) if get("--node").is_none() => web_backup::clear(&cluster(), id).unwrap_or_else(|e| die(e)),
            (["verify", file], None) => backup::verify(file),
            (["restore", file], None) if get("--node").is_none() => backup::restore(&cluster(), file),
            _ => die("usage: nadb backup --to DIR|FILE [--node N]  |  nadb backup verify FILE  |  nadb backup restore FILE"),
        },
        Some("check") => {
            let files: Vec<String> = positional.iter().map(|s| s.to_string()).collect();
            if let Some(p) = get("--page") {
                if args.len() != 3 {
                    die("--page takes a port at most: the rest is given on the page");
                }
                std::process::exit(check_page::serve(p.parse().unwrap_or_else(|_| die("--page takes a port"))));
            }
            std::process::exit(check::run(&files, &check::Ask { queries: get("--queries"), db: get("--db"), report: get("--report"), html: get("--html"), source: get("--source"), beside: get("--beside"), progress: flag("--progress") }));
        }
        Some("zones") => {
            if !positional.is_empty() {
                die("usage: nadb zones [--from DIR] (default /usr/share/zoneinfo)");
            }
            zones::load(cluster(), &get("--from").unwrap_or_else(|| "/usr/share/zoneinfo".into()));
        }
        Some("bench") => bench(
            &cluster(),
            get("--n").and_then(|s| s.parse().ok()).unwrap_or(10_000),
            get("--conc").and_then(|s| s.parse().ok()).unwrap_or(8),
            get("--level").unwrap_or_else(|| "default".into()),
            get("--size").and_then(|s| s.parse().ok()).unwrap_or(100),
            flag("--verify"),
        ),
        _ => {
            eprintln!("{}", include_str!("main.rs").lines().take_while(|l| l.starts_with("//!")).map(|l| l.trim_start_matches("//!")).collect::<Vec<_>>().join("\n"));
            std::process::exit(2);
        }
    }
}

/// What a command of a setup has to say, for a person or a program.
fn say(done: Result<install::Said, String>, json: bool) {
    match done {
        Ok((_, j)) if json => println!("{}", j),
        Ok((text, _)) => print!("{}", text),
        Err(e) if json => {
            println!("{}", json::obj([("ok", false.into()), ("error", e.into())]));
            std::process::exit(1)
        }
        Err(e) => die(&e),
    }
}

/// When an SQL write is confirmed (`--durability`, doc 02 §2).
fn durability(given: Option<String>) -> Result<nadb_core::Durability, String> {
    match given.as_deref() {
        Some("default") => Ok(nadb_core::Durability::Default),
        None | Some("instant") => Ok(nadb_core::Durability::Instant),
        Some(_) => Err("--durability takes instant (a majority has the write on disk; this is so without it) or default (the data nodes have it in memory)".into()),
    }
}

/// From where a statement is slow (`--slow-ms`), in microseconds.
fn slow_us(given: Option<String>) -> Result<u64, String> {
    let Some(g) = given else { return Ok(1_000_000) };
    g.parse::<u64>().ok().filter(|n| *n <= 86_400_000).map(|n| n * 1000).ok_or_else(|| "--slow-ms takes a number of milliseconds (0: no slow statement is written to the log)".into())
}

/// Bytes of the disk that stay free (`--min-free-mb`).
fn min_free(given: Option<String>) -> Result<Option<u64>, String> {
    let Some(g) = given else { return Ok(None) };
    g.parse::<u64>().ok().filter(|n| *n < 1 << 30).map(|n| Some(n << 20)).ok_or_else(|| "--min-free-mb takes a number of MiB (0: no limit)".into())
}

/// The size of the block cache (`--cache-mb`), in bytes: at most three
/// quarters of what this process may use. The server lowers that further
/// when needed to leave room for its other allocations (memory.rs).
fn cache_bytes(given: &str, memory: Option<usize>) -> Result<u64, String> {
    let most = memory.map_or(1 << 24, |m| (m as u64 >> 20) / 4 * 3);
    match given.parse::<u64>() {
        Ok(mb) if (16..=most).contains(&mb) => Ok(mb << 20),
        _ => Err(format!("--cache-mb takes 16 to {} here (MiB, at most three quarters of the memory; without it a quarter, up to 4096)", most)),
    }
}

/// How long the other nodes wait for a silent Peacekeeper (`--election-ms`).
fn election_ms(given: Option<String>) -> Result<u64, String> {
    let Some(g) = given else { return Ok(nadb_core::Config::default().election_timeout / 1000) };
    let most = nadb_core::MAX_ELECTION_TIMEOUT / 1000;
    g.parse().ok().filter(|ms| (100..=most).contains(ms)).ok_or_else(|| format!("--election-ms takes 100 to {} (milliseconds, the same on every node)", most))
}

fn request(addr: &str, line: &str) -> std::io::Result<String> {
    request_wait(addr, line, Duration::from_secs(12))
}

/// As `request`, waiting up to `wait` for the answer (a row count of a big
/// table takes minutes; giving up early leaves the server counting anyway).
fn request_wait(addr: &str, line: &str, wait: Duration) -> std::io::Result<String> {
    let s = connect(addr, Role::Client, Duration::from_millis(500))?;
    s.sock().set_read_timeout(Some(wait))?;
    let mut w = s.clone();
    w.write_all(format!("{}\n", line).as_bytes())?; // one write: no Nagle stall
    let mut resp = String::new();
    // A connection closed without a reply is a failure, not an empty answer
    // (review of 5b4bd77: callers took "" as a final reply).
    if BufReader::new(s).read_line(&mut resp)? == 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "connection closed without a reply"));
    }
    if field(&resp, "error") == Some("key") {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, field(&resp, "detail").unwrap_or("it needs the cluster key").to_string()));
    }
    Ok(resp.trim().to_string())
}

/// Tiny JSON field reader for our own flat replies (no dependency).
pub fn field<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    if json == stream::TAG { return None; }
    let pat = format!("\"{}\":", key);
    let start = json.find(&pat)? + pat.len();
    let rest = &json[start..];
    if let Some(r) = rest.strip_prefix('"') {
        let end = r.find('"')?;
        Some(&r[..end])
    } else {
        let end = rest.find([',', '}', ']']).unwrap_or(rest.len());
        Some(rest[..end].trim())
    }
}

/// The node that reports itself as Peacekeeper. Other nodes' hints can name a
/// Peacekeeper that just died (until their election timeout), so they are not trusted.
///
/// All are asked at once: one that hangs held up every write by 12 s (P364).
/// With one found, the others have a moment to name a later term.
pub fn find_leader(c: &[Member]) -> Option<Member> {
    find_leader_until(c, None)
}

/// How long a statement on a MySQL port may look for a Peacekeeper, in all:
/// as long as a read waits for a majority (max(10 × election timeout, 3 s)),
/// then the client hears that it did not run.
pub static STATEMENT_LIMIT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(3_000);

/// The look of the statement this thread serves (a MySQL connection's):
/// since when it has waited for a Peacekeeper without one answering. Every
/// wait for one below the statement ends at that + STATEMENT_LIMIT_MS: the
/// search, the retries, the accounts, the catalog. The time a statement runs
/// on a Peacekeeper that answers is not counted (`answered` moves it on).
pub mod look {
    use std::cell::Cell;
    use std::time::{Duration, Instant};
    thread_local!(static SINCE: Cell<Option<Instant>> = const { Cell::new(None) });
    /// A statement begins (each of several in one COM_QUERY too).
    pub fn begin() {
        SINCE.with(|s| s.set(Some(Instant::now())));
    }
    /// A Peacekeeper answered: the look starts again from now.
    pub fn answered() {
        SINCE.with(|s| if s.get().is_some() { s.set(Some(Instant::now())) });
    }
    pub fn since() -> Option<Instant> {
        SINCE.with(|s| s.get())
    }
    pub fn limit() -> Duration {
        Duration::from_millis(super::STATEMENT_LIMIT_MS.load(std::sync::atomic::Ordering::Relaxed))
    }
    /// Until when a wait for a Peacekeeper may last, None: no statement.
    pub fn until() -> Option<Instant> {
        since().map(|s| s + limit())
    }
}

/// As find_leader, giving up at `until`. (A paused node still takes the
/// connection, and answers nothing.)
pub fn find_leader_until(c: &[Member], until: Option<std::time::Instant>) -> Option<Member> {
    let left = || until.map_or(Duration::from_secs(15), |u| u.saturating_duration_since(std::time::Instant::now()));
    let mut best: Option<(u64, Member)> = None;
    let (mut talks, mut wrong) = (false, None);
    let (tx, rx) = std::sync::mpsc::channel();
    for m in c.iter().cloned() {
        let tx = tx.clone();
        nadb_store::threads::detached(std::thread::Builder::new(), move || {
            let r = request(&m.client_addr(), "STATUS");
            let _ = tx.send((m, r));
        })
        .expect("start a thread");
    }
    drop(tx);
    while let Ok((m, r)) = rx.recv_timeout(if best.is_some() { Duration::from_millis(100).min(left()) } else { left().min(Duration::from_secs(15)) }) {
        talks |= r.is_ok();
        wrong = r.as_ref().err().filter(|e| e.kind() == std::io::ErrorKind::PermissionDenied).map(|e| format!("node {}: {}", m.id, e)).or(wrong);
        if let Ok(r) = r {
            if field(&r, "role") == Some("peacekeeper") {
                let term = field(&r, "term").and_then(|t| t.parse().ok()).unwrap_or(0);
                if best.as_ref().map_or(true, |(t, _)| term > *t) {
                    best = Some((term, m.clone()));
                }
            }
        }
    }
    // "No Peacekeeper" would send whoever has the wrong key looking for
    // the wrong thing. (A node goes on trying.)
    if let Some(w) = wrong.filter(|_| !talks && link::is_tool()) {
        die(&w);
    }
    best.map(|(_, m)| m)
}

fn write_to_leader(c: &[Member], line: &str) -> String {
    let mut target = find_leader(c).map(|m| m.client_addr());
    for _ in 0..5 {
        let Some(addr) = target.clone() else {
            std::thread::sleep(Duration::from_millis(300));
            target = find_leader(c).map(|m| m.client_addr());
            continue;
        };
        match request(&addr, line) {
            Ok(r) if field(&r, "error") == Some("not_leader") => {
                target = field(&r, "leader").filter(|l| *l != "null").map(String::from);
                if target.is_none() {
                    std::thread::sleep(Duration::from_millis(300));
                    target = find_leader(c).map(|m| m.client_addr());
                }
            }
            Ok(r) => return r,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(300));
                target = find_leader(c).map(|m| m.client_addr());
            }
        }
    }
    die("could not reach a Peacekeeper (is a majority of nodes up?)")
}

/// How long `nadb status` waits for a node: somebody looks because one hangs.
const GLANCE: Duration = Duration::from_secs(2);

/// What every node says of itself, all asked at once and none waited for
/// longer than `wait`, wherever it hangs: a frozen one still accepts the
/// connection (its kernel does), and then neither proves that it has the key
/// nor answers.
fn glance(c: &[Member], wait: Duration) -> Vec<(Member, std::io::Result<String>)> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let until = Instant::now() + wait;
    let ask = |m: &Member| {
        let (tx, rx) = std::sync::mpsc::channel();
        let named = std::sync::Arc::new(AtomicBool::new(false));
        let (addr, found) = (m.client_addr(), named.clone());
        let _ = limits::thread("status", server::SMALL_STACK * 2, move || {
            let known = std::net::ToSocketAddrs::to_socket_addrs(&addr).map(drop);
            found.store(true, Ordering::Relaxed);
            let _ = tx.send(known.and_then(|_| request_wait(&addr, "STATUS", wait)));
        }); // If no thread can start, a closed receiver reports no answer.
        (m.clone(), named, rx)
    };
    let asked: Vec<_> = c.iter().map(ask).collect();
    let late = |named: &AtomicBool| {
        // (Not to be reached at all takes half a second, see `request_wait`.)
        let what = if named.load(Ordering::Relaxed) { "it accepted the connection but did not answer" } else { "its name was not found" };
        std::io::Error::new(std::io::ErrorKind::TimedOut, format!("{} within {} s", what, wait.as_secs_f32()))
    };
    asked.into_iter().map(|(m, named, rx)| {
        // (The time to read an answer runs out as the first of the two, or as the second.)
        let r = rx.recv_timeout(until.saturating_duration_since(Instant::now()));
        let r = r.unwrap_or_else(|_| Err(late(&named))).map_err(|e| if e.kind() == std::io::ErrorKind::WouldBlock { late(&named) } else { e });
        (m, r)
    }).collect()
}

fn status(c: &[Member]) {
    println!("{:<5} {:<8} {:<12} {:>5} {:>9} {:>9} {:>9} {:>9} {:>7}  {}", "node", "kind", "role", "term", "buffer", "on-disk", "commit", "applied", "tables", "address");
    let rows = glance(c, GLANCE);
    let report = cluster_status::Report::read(&rows);
    for (m, r) in rows {
        match r {
            Ok(r) => {
                let f = |k| field(&r, k).unwrap_or("-").to_string();
                let lag = report.suffix(m.id);
                println!("{:<5} {:<8} {:<12} {:>5} {:>9} {:>9} {:>9} {:>9} {:>7}  {}{}", m.id, f("kind"), f("role"), f("term"), f("last"), f("flushed"), f("commit"), f("applied"), f("tables"), m.client_addr(), lag);
            }
            Err(e) => println!("{:<5} {:<8} {:<12} {:>5} {:>9} {:>9} {:>9} {:>9} {:>7}  {}  ({})", m.id, if m.kind == nadb_core::NodeKind::Data { "data" } else { "witness" }, "DOWN", "-", "-", "-", "-", "-", "-", m.client_addr(), e),
        }
    }
    for said in report.notes {
        println!("\n{said}");
    }
    if !report.work.is_empty() {
        let works: Vec<_> = report.work.into_iter().map(|w| w.0).collect();
        println!("\nBeside normal use:\n{}", works.join("\n"));
    }
}

fn bench(c: &[Member], n: usize, conc: usize, level: String, size: usize, verify: bool) {
    let leader = find_leader(c).unwrap_or_else(|| die("no Peacekeeper reachable"));
    let addr = leader.client_addr();
    println!("bench: {} writes, {} connections, level {}, {} B values, against node {} ({})", n, conc, level, size, leader.id, addr);
    let value: String = "x".repeat(size);
    let per = n.div_ceil(conc);
    // Unique keys per run, so --verify can check every acknowledged write.
    let run = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0) % 1_000_000_000;
    let t0 = Instant::now();
    let members = c.to_vec();
    let handles: Vec<_> = (0..conc)
        .map(|t| {
            let (addr, level, value, members) = (addr.clone(), level.clone(), value.clone(), members.clone());
            std::thread::spawn(move || -> (Vec<f64>, usize, Vec<String>, f64) {
                // On a broken connection or a refusal, find the (new) Peacekeeper
                // and carry on; the longest gap between acks is the failover stall.
                let connect = |a: &str| -> Option<(Stream, BufReader<Stream>)> {
                    let s = link::connect(a, Role::Client, Duration::from_secs(3)).ok()?;
                    s.sock().set_read_timeout(Some(Duration::from_secs(12))).ok();
                    Some((s.clone(), BufReader::new(s)))
                };
                let mut conn = connect(&addr);
                let mut lat = Vec::with_capacity(per);
                let mut errors = 0;
                let mut acked = Vec::new();
                let mut line = String::new();
                let mut last_ack = Instant::now();
                let mut stall: f64 = 0.0;
                let deadline_per_write = Duration::from_secs(10);
                for i in 0..per {
                    let key = format!("b{}-{}-{}", run, t, i);
                    let first_try = Instant::now();
                    loop {
                        if conn.is_none() {
                            std::thread::sleep(Duration::from_millis(20));
                            conn = find_leader(&members).and_then(|m| connect(&m.client_addr()));
                        }
                        if let Some((w, r)) = conn.as_mut() {
                            let started = Instant::now();
                            line.clear();
                            let ok = w.write_all(format!("PUT {} {} {}\n", level, key, value).as_bytes()).is_ok()
                                && r.read_line(&mut line).map(|n| n > 0).unwrap_or(false);
                            if ok && line.contains("\"ok\":true") {
                                lat.push(started.elapsed().as_secs_f64() * 1000.0);
                                stall = stall.max(last_ack.elapsed().as_secs_f64() * 1000.0);
                                last_ack = Instant::now();
                                acked.push(key);
                                break;
                            }
                            errors += 1;
                            // indeterminate = may have committed; not retried, not counted as acked
                            if ok && line.contains("indeterminate") {
                                break;
                            }
                            conn = None;
                        }
                        if first_try.elapsed() > deadline_per_write {
                            errors += 1;
                            break;
                        }
                    }
                }
                (lat, errors, acked, stall)
            })
        })
        .collect();
    let mut all = Vec::new();
    let mut errors = 0;
    let mut acked = Vec::new();
    let mut stall: f64 = 0.0;
    for h in handles {
        let (l, e, a, st) = h.join().unwrap();
        all.extend(l);
        errors += e;
        acked.extend(a);
        stall = stall.max(st);
    }
    let secs = t0.elapsed().as_secs_f64();
    all.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |p: f64| all.get(((all.len() as f64 * p) as usize).min(all.len().saturating_sub(1))).copied().unwrap_or(0.0);
    println!(
        "  {} ok, {} errors in {:.2} s = {:.0} writes/s; latency ms p50 {:.2}  p90 {:.2}  p99 {:.2}  max {:.2}",
        all.len(), errors, secs, all.len() as f64 / secs, pct(0.50), pct(0.90), pct(0.99), all.last().copied().unwrap_or(0.0)
    );
    println!("  longest gap between acks on one connection: {:.0} ms (a failover shows up here)", stall);
    if verify {
        // Every acknowledged write must be readable from the current
        // Peacekeeper (fast writes may legitimately be lost after a failover).
        let mut leader = None;
        for _ in 0..100 {
            leader = find_leader(c);
            if leader.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let leader = leader.unwrap_or_else(|| die("verify: no Peacekeeper within 10 s"));
        let s = connect(&leader.client_addr(), Role::Client, Duration::from_secs(3)).unwrap_or_else(|e| die(&format!("verify: {}", e)));
        s.sock().set_read_timeout(Some(Duration::from_secs(12))).ok();
        let mut w = s.clone();
        let mut r = BufReader::new(s);
        let mut missing = 0;
        let mut line = String::new();
        for k in &acked {
            w.write_all(format!("GET {}\n", k).as_bytes()).unwrap();
            line.clear();
            r.read_line(&mut line).unwrap();
            if !line.contains("\"found\":true") {
                missing += 1;
                if missing <= 5 {
                    eprintln!("  missing: {}", k);
                }
            }
        }
        println!("  verify on node {}: {} of {} acknowledged writes present, {} missing", leader.id, acked.len() - missing, acked.len(), missing);
    }
}

/// Ends the process, also when nobody can be told why: eprintln! panics when
/// stderr is closed or its disk is full, and then only the thread would end.
pub fn die(msg: &str) -> ! {
    let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("nadb: {msg}\n").as_bytes());
    std::process::exit(1)
}

/// The same with SIGABRT, for tables that cannot be read.
fn abort(said: &str) -> ! {
    let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("{said}\n").as_bytes());
    std::process::abort()
}

/// Pretty-print a SCAN reply: rows are ["key","value",version].
fn print_scan(r: &str) {
    let Some(start) = r.find("\"rows\":[") else { return println!("{}", r) };
    let body = &r[start + 8..r.len().saturating_sub(2)];
    let mut rows = Vec::new();
    let mut cur = String::new();
    let mut fields: Vec<String> = Vec::new();
    let (mut in_str, mut esc) = (false, false);
    for ch in body.chars() {
        if in_str {
            if esc {
                cur.push(match ch { 'n' => '\n', c => c });
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            ',' | ']' => {
                if !cur.is_empty() || ch == ',' && !fields.is_empty() {
                    fields.push(std::mem::take(&mut cur));
                }
                if ch == ']' && fields.len() == 3 {
                    rows.push(std::mem::take(&mut fields));
                }
            }
            '[' => fields.clear(),
            c if c.is_ascii_digit() => cur.push(c),
            _ => {}
        }
    }
    let kw = rows.iter().map(|r| r[0].chars().count()).max().unwrap_or(3).clamp(3, 40);
    println!("{:<kw$}  {:>9}  value", "key", "version", kw = kw);
    for r in &rows {
        println!("{:<kw$}  {:>9}  {}", r[0], r[2], r[1], kw = kw);
    }
    println!("({} rows as of index {})", rows.len(), field(r, "at").unwrap_or("?"));
}

/// A database's name as one word of a frame's first line. A client chooses
/// it: a space or a line's end in it would be read as more words, or as
/// another frame, which nobody's rights are asked for.
fn wire_name(db: &str) -> String {
    if db.is_empty() {
        return "main".into();
    }
    use std::fmt::Write;
    let mut name = String::with_capacity(db.len());
    for c in db.chars() {
        if c == '%' || c.is_whitespace() || c.is_control() {
            for b in c.encode_utf8(&mut [0; 4]).bytes() { write!(name, "%{:02x}", b).unwrap(); }
        } else {
            name.push(c);
        }
    }
    name
}

/// The name `wire_name` wrote.
pub(crate) fn name_of_wire(w: &str) -> String {
    let b = w.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod wire_tests {
    #[test]
    fn a_name_is_one_word() {
        for db in ["main", "a b", "x\nSQL 9 main\nDROP", "50%25", "%", "\u{2028}\r\t", "caf\u{e9}"] {
            let w = super::wire_name(db);
            assert_eq!(w.split_whitespace().count(), 1, "{:?}", db);
            assert_eq!(w.lines().count(), 1);
            assert_eq!(super::name_of_wire(&w), db);
        }
    }
}

/// A connection for SQL frames that follows the Peacekeeper across failovers.
pub struct SqlConn {
    pub stream: bool,
    members: Vec<Member>,
    conn: Option<(Stream, BufReader<Stream>)>,
    /// In place of `conn`: the Peacekeeper is this node.
    here: Option<direct::Direct>,
    /// The transaction statements belong to (`tx:<id>` on each frame).
    pub tx: Option<u64>,
    /// `tx` is not known to have begun: its isolation level goes with each
    /// statement (`begin:<level>`) until one is answered. BEGIN itself is not
    /// sent. A statement that failed did nothing, so the next one may begin
    /// it anew; after any other answer it never may, or what a transaction
    /// did before its leader was lost would silently be missing.
    pub begin: Option<&'static str>,
    /// Something of it was sent.
    pub begun: bool,
    /// SET FOREIGN_KEY_CHECKS = 0 (`nofk` on each frame).
    pub nofk: bool,
    /// The next statement's parameters were typed at this log index (`at:`).
    pub typed_at: Option<u64>,
    /// This one asks which log entry last changed a table (`tables_at`).
    asks: bool,
    /// Other settings of the connection, on each frame (`settings.rs`).
    pub opts: String,
    /// A SELECT of the client's: the milliseconds it may run.
    pub due: Option<u64>,
    /// What the statement asks of its connection (LAST_INSERT_ID() ...).
    pub who: String,
    /// Its token, once it made a temporary table (`temp:<token>` likewise).
    pub temp: Option<u64>,
    /// Whose statement it is, and the roles it has active (`as:`, `roles:`):
    /// the Peacekeeper checks what they may do. Empty: this program's own.
    pub access: String,
    /// The node whose MySQL port this serves (`via:<node>` on each frame).
    pub via: Option<nadb_core::NodeId>,
    /// Named locks are held over this connection: it is not replaced by
    /// another when it is lost, but `dropped` (locks.rs).
    pub pinned: bool,
    pub dropped: bool,
    /// The statement of the next `run`, if it was parsed already.
    pub given: Option<nadb_sql::ast::Stmt>,
    /// Who waits for the answers: once gone, the connection is closed, which
    /// ends the statement.
    pub client: Option<Stream>,
    /// What KILL names this connection's statements by, and what it sets.
    pub key: Option<(u64, nadb_store::cpu::Stop)>,
    /// Where `conn` goes to.
    at: String,
    /// The statement only reads: once more, should its link break.
    again: bool,
    /// Who led, as this node knew it when `conn` was opened (links::moved).
    seen: u64,
    /// The link is not for the next client: a statement is on its way, or
    /// one was given up on and may still do something.
    spoilt: bool,
    /// So many looks (LOOK) without an answer are one too many.
    looks: u32,
    /// While a statement looks for a Peacekeeper: until when (ask).
    until: Option<std::time::Instant>,
    /// The next request looks for a Peacekeeper only this long (a look at
    /// the accounts it may do without, before its statement).
    pub short: Option<Duration>,
    /// How long this node may have no Peacekeeper while recv waits.
    quiet_limit: Duration,
}

/// A node's link goes to the next client, if this one left nothing on it.
impl Drop for SqlConn {
    fn drop(&mut self) {
        if self.via.is_some() && self.tx.is_none() && !(self.pinned || self.dropped || self.spoilt) {
            if let Some(l) = self.conn.take() {
                links::put(std::mem::take(&mut self.at), l);
            }
        }
    }
}

/// How often a connection that waits for an answer looks at its client.
const LOOK: Duration = Duration::from_secs(1);
const LOOKS: u32 = 130;

pub const LOCKS_LOST: &str = "the Peacekeeper changed: the locks this connection held (GET_LOCK) are gone, and so is the connection";

impl SqlConn {
    pub fn new(members: Vec<Member>) -> SqlConn {
        SqlConn { stream: false, members, conn: None, here: None, tx: None, begin: None, begun: false, nofk: false, typed_at: None, asks: false, opts: String::new(), due: None, who: String::new(), access: String::new(), temp: None, via: None, pinned: false, dropped: false, given: None, client: None, key: None, at: String::new(), again: false, seen: 0, spoilt: false, looks: LOOKS, until: None, short: None, quiet_limit: Duration::from_secs(3) }
    }

    /// For the clients of node `me`.
    pub fn of_node(members: Vec<Member>, me: nadb_core::NodeId) -> SqlConn {
        let mut c = SqlConn::new(members);
        c.via = Some(me);
        c
    }

    /// `ask`: do not go by who this node thinks leads.
    fn connect(&mut self, addr: Option<String>, ask: bool) {
        let seen = links::seen();
        let known = || (self.via.is_some() && !ask).then(|| links::leader(&self.members)).flatten();
        let addr = addr.or_else(known).or_else(|| find_leader_until(&self.members, self.until).map(|m| m.client_addr()));
        self.at = addr.clone().unwrap_or_default();
        self.seen = seen;
        self.spoilt = false;
        self.here = addr.as_deref().filter(|_| self.via.is_some()).and_then(direct::Direct::to);
        if self.here.is_some() {
            self.conn = None;
            return;
        }
        self.conn = addr.and_then(|a| {
            let most = Duration::from_secs(if self.via.is_some() && !ask { 1 } else { 3 });
            let left = self.until.map_or(most, |u| u.saturating_duration_since(std::time::Instant::now()).max(Duration::from_millis(50)));
            let s = link::connect(&a, Role::Client, most.min(left)).ok()?;
            s.sock().set_read_timeout(Some(LOOK)).ok();
            Some((s.clone(), BufReader::new(s)))
        });
    }

    fn once(&mut self, db: &str, text: &str) -> std::io::Result<String> {
        // (`r` before the length: with an account's rights. A Peacekeeper of
        // an older version cannot read that and hangs up, rather than run
        // the statement without asking for them. `p`: and row policies count,
        // which those before them cannot read either.)
        let kind = match self.access.is_empty() || self.access == mysql::UNNAMED {
            true => "",
            _ if self.access.contains(" token:") || server::ROW_SECURITY.load(std::sync::atomic::Ordering::Relaxed) => "p",
            _ => "r",
        };
        // Keep the same order and rights markers on both links.
        use std::fmt::Write as _;
        let mut head = String::with_capacity(128 + db.len() + self.opts.len() + self.who.len() + self.access.len());
        write!(head, "SQL {}{} {}", kind, text.len(), wire_name(db)).unwrap();
        if let Some(t) = self.temp { write!(head, " temp:{}", t).unwrap(); }
        if let Some(n) = self.via { write!(head, " via:{}", n).unwrap(); }
        if let Some(k) = &self.key { write!(head, " k:{:x}", k.0).unwrap(); }
        if let Some(t) = self.tx {
            write!(head, " tx:{}", t).unwrap();
            if let Some(l) = self.begin { write!(head, " begin:{}", l).unwrap(); }
        }
        if self.nofk { head.push_str(" nofk"); }
        head.push_str(&self.opts);
        if let Some(ms) = self.due { write!(head, " due:{}", ms).unwrap(); }
        head.push_str(&self.who);
        head.push_str(&self.access);
        match self.typed_at {
            Some(n) => write!(head, " at:{}", n).unwrap(),
            None if self.asks => head.push_str(" last"),
            None => {}
        }
        if self.stream { head.push_str(" stream:1"); }
        if let Some(d) = &mut self.here {
            return d.ask(&head, text, self.given.take(), self.client.as_ref());
        }
        head.push('\n');
        // Header and text written apart: no copy of a large statement.
        let (w, _) = self.conn.as_mut().ok_or_else(|| std::io::Error::other("not connected"))?;
        w.write_all(head.as_bytes())?;
        w.write_all(text.as_bytes())?;
        self.recv()
    }

    /// Pipelining: send a statement without waiting for its answer
    /// (connecting first if needed). Answers come back in order (`recv`).
    pub fn send(&mut self, db: &str, text: &str) -> std::io::Result<()> {
        if self.conn.is_none() {
            self.connect(None, false);
        }
        let temp = self.temp.map(|t| format!(" temp:{}", t)).unwrap_or_default();
        let opts = format!("{}{}{}{}", temp, self.via.map(|n| format!(" via:{}", n)).unwrap_or_default(), if self.nofk { " nofk" } else { "" }, self.opts);
        let (w, _) = self.conn.as_mut().ok_or_else(|| std::io::Error::other("not connected"))?;
        let mut frame = format!("SQL {} {}{}\n", text.len(), wire_name(db), opts).into_bytes();
        frame.extend_from_slice(text.as_bytes());
        w.write_all(&frame)
    }

    /// The answer to the oldest statement sent and not yet answered.
    pub fn recv(&mut self) -> std::io::Result<String> {
        let (_, r) = self.conn.as_mut().ok_or_else(|| std::io::Error::other("not connected"))?;
        let (mut line, mut had, mut looks) = (Vec::new(), 0, 0);
        loop {
            let read = r.read_until(b'\n', &mut line);
            // Even an incomplete stream tag means it has started. Spaces
            // alone are keepalives while the statement waits to run.
            if self.stream && line.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'N') {
                self.again = false;
            }
            match read {
                Ok(0) if line.is_empty() => return Err(std::io::Error::other("connection closed")),
                Ok(_) => return Ok(String::from_utf8(line).map_err(std::io::Error::other)?.trim().to_string()),
                // (What was read so far is in `line`.)
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    looks = if line.len() > had { 0 } else { looks + 1 };
                    had = line.len();
                    if looks >= self.looks {
                        return Err(e);
                    }
                    if self.client.as_ref().is_some_and(|c| c.gone()) {
                        return Err(std::io::Error::other("the client is gone"));
                    }
                    // (One that froze would be waited for until it thaws.)
                    if self.via.is_some() && links::moved(&self.members, &self.at, self.seen) {
                        return Err(std::io::Error::other("another node leads now"));
                    }
                    // (Nor one that this node has not heard from as long as a
                    // statement may look for a Peacekeeper: paused, or cut off.)
                    // (The look's own limit: a short look at the accounts
                    // gives up as soon.)
                    if self.via.is_some() && crate::mysql::LED.quiet() >= self.quiet_limit {
                        return Err(std::io::Error::other("no Peacekeeper with a majority"));
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Does another node lead now than the one at the end of this link?
    fn moved(&self) -> bool {
        self.via.is_some() && self.conn.is_some() && links::moved(&self.members, &self.at, self.seen)
    }

    pub fn members(&self) -> &[Member] {
        &self.members
    }

    /// Forget the connection (after a failure mid-pipeline).
    pub fn reset(&mut self) {
        (self.conn, self.here) = (None, None);
    }

    /// Run one statement on the Peacekeeper. Retries only when the statement
    /// certainly did not run (sent to a node that is not the Peacekeeper).
    pub fn run(&mut self, db: &str, text: &str) -> String {
        self.run_given(db, text, None)
    }

    /// `given`: the statement in `text`, if it was parsed already. (It goes
    /// with this text only.)
    fn run_given(&mut self, db: &str, text: &str, given: Option<nadb_sql::ast::Stmt>) -> String {
        self.again = self.tx.is_none() && given.as_ref().is_some_and(server::is_read);
        self.given = given;
        let ans = self.ask(|c| {
            c.once(db, text)
        });
        (self.given, self.again) = (None, false);
        if self.tx.is_some() && self.begin.is_some() {
            self.begun = true;
            if !matches!(field(&ans, "error"), Some("statement" | "syntax" | server::MOVED)) {
                self.begin = None;
            }
        }
        ans
    }

    /// The log entry that last changed a table or view, by the Peacekeeper,
    /// which has applied it. One of an older version cannot say: then the last
    /// entry of all that it has confirmed (more to wait for, never too
    /// little). Err: its answer, when there is none that could.
    pub fn tables_at(&mut self) -> Result<u64, String> {
        // (Not of the open transaction, which may not have begun there yet.)
        let (tx, due) = (self.tx.take(), self.due.take());
        (self.asks, self.again) = (true, true);
        let ans = self.ask(|c| c.once("main", "SELECT NULL"));
        (self.asks, self.again, self.tx, self.due) = (false, false, tx, due);
        if field(&ans, "ok") != Some("true") {
            return Err(ans);
        }
        let number = |of: &str, name: &str| field(of, name).and_then(|n| n.parse().ok());
        // (Within the statement's one limit.)
        let left = look::until().map_or(look::limit(), |u| u.saturating_duration_since(std::time::Instant::now())).clamp(Duration::from_millis(50), Duration::from_secs(2));
        number(&ans, "tables_at").or_else(|| number(&request_wait(&self.at, "STATUS", left).ok()?, "commit")).ok_or_else(String::new)
    }

    /// The same for a statement that only reads. It may go over a link that
    /// another client left: should that turn out to be dead, asking again
    /// does no harm.
    pub fn read(&mut self, db: &str, text: &str) -> String {
        if self.via.is_some() && self.conn.is_none() && self.here.is_none() && !self.dropped {
            let seen = links::seen();
            if let Some((at, l)) = links::take(&self.members) {
                (self.conn, self.at, self.seen, self.spoilt, self.looks) = (Some(l), at, seen, true, 2);
                let r = self.once(db, text);
                self.looks = LOOKS;
                if let Ok(r) = r {
                    if !matches!(field(&r, "error"), Some("not_leader" | "timeout")) {
                        self.spoilt = false;
                        return r;
                    }
                }
                self.conn = None;
                links::forget(&self.at);
            }
        }
        self.run(db, text)
    }

    /// What tells, from another thread, that the link holding this
    /// connection's named locks is gone (P505).
    pub fn link_lost(&self) -> Option<Box<dyn Fn() -> bool + Send>> {
        if let Some(d) = &self.here {
            return Some(d.lost_check());
        }
        let (s, _) = self.conn.as_ref()?;
        let link = s.tcp().try_clone().ok()?;
        Some(Box::new(move || crate::locks::hung_up(&link)))
    }

    /// Is the connection that holds named locks gone? Looked at before a
    /// statement that is answered without the Peacekeeper.
    pub fn lost_locks(&mut self) -> bool {
        if self.pinned {
            if self.here.as_ref().is_some_and(|d| d.lost()) || self.here.is_none() && self.conn.as_ref().is_none_or(|(s, _)| s.gone()) {
                self.reset();
                (self.pinned, self.dropped) = (false, true);
            }
        }
        self.dropped
    }

    /// One request of a line (not SQL), on the same connection as the
    /// statements.
    pub fn line(&mut self, line: &str) -> String {
        self.ask(|c| {
            if let Some(d) = &mut c.here {
                return d.ask(line, "", None, c.client.as_ref());
            }
            let (w, _) = c.conn.as_mut().ok_or_else(|| std::io::Error::other("not connected"))?;
            w.write_all(format!("{}\n", line).as_bytes())?;
            c.recv()
        })
    }

    fn ask(&mut self, send: impl Fn(&mut Self) -> std::io::Result<String>) -> String {
        // (Within the statement's look: what it waited before, for its
        // accounts or its catalog, counts.)
        let full = look::limit();
        let short = self.short.take();
        let now = std::time::Instant::now();
        let (since, limit) = match (short, look::since()) {
            (Some(s), _) => (now, s.min(full)),
            (None, Some(t)) => (t, full),
            (None, None) => (now, full),
        };
        // (A look that ran out before this one began, in a long part of the
        // statement on this node, still gets one try: a tenth of the limit.)
        let (since, limit) = if since + limit < now + full / 10 { (now, full / 10) } else { (since, limit) };
        self.until = Some(since + limit);
        self.quiet_limit = limit;
        let r = self.ask_within(since, limit, send);
        self.until = None;
        if !matches!(field(&r, "error"), Some("no_peacekeeper" | "not_leader" | "timeout" | "connection_lost")) {
            look::answered();
        }
        r
    }

    fn ask_within(&mut self, since: std::time::Instant, limit: Duration, send: impl Fn(&mut Self) -> std::io::Result<String>) -> String {
        for attempt in 0.. {
            // One limit for the search, in all: then the client hears that
            // the statement did not run (it was sent nowhere, or refused by
            // a node that does not lead).
            if attempt > 0 && since.elapsed() >= limit {
                return format!("{{\"ok\":false,\"error\":\"no_peacekeeper\",\"detail\":\"no Peacekeeper with a majority answered within {} ms; the statement did not run\"}}", limit.as_millis());
            }
            // (KILL, while there is no Peacekeeper to run it.)
            if attempt > 0 && self.key.as_ref().is_some_and(|k| k.1.load(std::sync::atomic::Ordering::Relaxed)) {
                return format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"{}\"}}", nadb_store::cpu::STOPPED);
            }
            // Nothing was sent yet: over a new link. (A transaction that was
            // begun went with the old one, as the new one will say.)
            if self.moved() {
                links::forget(&self.at);
                self.reset();
                if self.pinned {
                    (self.pinned, self.dropped) = (false, true);
                    return format!("{{\"ok\":false,\"error\":\"locks_lost\",\"detail\":\"{}\"}}", LOCKS_LOST);
                }
            }
            if self.conn.is_none() && self.here.is_none() {
                self.connect(None, attempt > 0);
                if self.conn.is_none() && self.here.is_none() {
                    // (Not past the limit: it is looked at next.)
                    std::thread::sleep(Duration::from_millis(250).min(limit.saturating_sub(since.elapsed())));
                    continue;
                }
            }
            let was = std::mem::replace(&mut self.spoilt, true);
            let answer = send(self);
            if let Ok(r) = &answer {
                self.spoilt = was || field(r, "error") == Some("timeout") || r == stream::TAG;
            }
            let lost = answer.as_ref().map_or(true, |r| field(r, "error") == Some("not_leader"));
            if self.pinned && lost {
                self.reset();
                (self.pinned, self.dropped) = (false, true);
                return format!("{{\"ok\":false,\"error\":\"locks_lost\",\"detail\":\"{}\"}}", LOCKS_LOST);
            }
            match answer {
                Ok(r) if field(&r, "error") == Some("not_leader") => {
                    let hint = field(&r, "leader").filter(|l| *l != "null").map(String::from);
                    self.reset();
                    if attempt > 0 {
                        std::thread::sleep(Duration::from_millis(150).min(limit.saturating_sub(since.elapsed())));
                    }
                    self.connect(hint, true);
                }
                Ok(r) => return r,
                Err(_) => {
                    // It may have been received: retrying could apply it twice.
                    self.reset();
                    let gone = self.client.as_ref().is_some_and(|c| c.gone());
                    if std::mem::take(&mut self.again) && !gone && since.elapsed() < limit {
                        continue;
                    }
                    return "{\"ok\":false,\"error\":\"connection_lost\",\"detail\":\"connection to the Peacekeeper dropped; the statement may or may not have run\"}".into();
                }
            }
        }
        unreachable!()
    }
}

pub fn simple_request(c: &[Member], line: &str) -> Option<String> {
    let l = find_leader(c)?;
    request(&l.client_addr(), line).ok()
}

pub fn slow_request(c: &[Member], line: &str, wait: Duration) -> Option<String> {
    let l = find_leader(c)?;
    request_wait(&l.client_addr(), line, wait).ok()
}

#[cfg(test)]
mod tests {
    /// In a process of its own, whose stderr nobody reads any more.
    #[test]
    fn unreadable_tables_stop_a_node_that_cannot_say_so() {
        use std::os::unix::process::ExitStatusExt;
        use std::process::{Command, Stdio};
        const CHILD: &str = "NADB_TEST_ABORT_CHILD";
        if std::env::var_os(CHILD).is_some() {
            std::thread::sleep(std::time::Duration::from_millis(200));
            let _ = std::thread::spawn(|| super::abort("made on purpose")).join();
            std::process::exit(42);
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture", "tests::unreadable_tables_stop_a_node_that_cannot_say_so"])
            .env(CHILD, "1").stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        drop(child.stderr.take());
        let end = child.wait().unwrap();
        assert_eq!((end.signal(), end.code()), (Some(6), None));
    }

    #[test]
    fn the_cache_leaves_room_for_the_rest() {
        let f = |g| super::cache_bytes(g, Some(8 << 30));
        assert_eq!(f("4096"), Ok(4 << 30));
        assert_eq!(f("6144"), Ok(6 << 30));
        for bad in ["6145", "15", "0", "-1", "4G", ""] {
            assert!(f(bad).unwrap_err().contains("16 to 6144"), "{bad}");
        }
    }
}
