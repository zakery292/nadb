# 13. Setup: from the download to a cluster

Status: built: `nadb try`, the settings file, `nadb install` and
`nadb uninstall` (one machine at a time), and the release files. Not built:
`nadb setup`, which does several machines at once over SSH, and the same in a
browser.

nadb is one file: server, commands and web console. It needs nothing else.

    sha256sum --check --ignore-missing SHA256SUMS
    chmod +x nadb-*-linux-x86_64 && mv nadb-*-linux-x86_64 nadb

The files are for Linux with glibc 2.35 or newer: Ubuntu 22.04, Debian 12 and
later. (Not Alpine: a static program was half as fast with many
connections.) The `.deb` puts
the same program into `/usr/bin` and its unit beside it; it starts nothing.

## 1. To look at: `nadb try`

    ./nadb try

starts two data nodes and a witness on this machine and prints the console's
address and a `mysql` command that is ready to use. Ctrl-C stops it, as does
`nadb try --stop` from elsewhere. The data stays in `~/nadb-try` (`--dir`), and
the same command goes on with it; delete the folder to be rid of it.

It is for trying only: it is all on one machine, with small caches, and only
that machine can reach it. It takes 12 ports in a row, from 7500 or the first
that are free (`--port`). The folder holds the cluster's key and the password of
its account, so only its owner may read it.

To see another node take over, kill the one that `nadb status` calls the
peacekeeper: `nadb try` says that it ended, and writes go on.

## 2. A real cluster, by hand

Three machines: two for data and a witness (a small one that only votes), or
three for data. Two are not enough: when one is gone, the other cannot know
whether it is the one that was cut off.

**The settings**, one file, the same for all (`nadb.conf`):

    node.0 = data 10.0.0.1:7100:7200
    node.1 = data 10.0.0.2:7100:7200
    node.2 = witness 10.0.0.3:7100:7200
    mysql = 0.0.0.0:3306
    http = 0.0.0.0:7300

**The key**, one file, the same for all. Whoever has it has the cluster:

    nadb key new cluster.key

**Each machine** gets the program and both files (over `scp`, not by mail), and:

    sudo ./nadb install --id 0 --config nadb.conf --key-file cluster.key

with `--id 1` and `--id 2` on the others. `--dry-run` shows every file, user and
command and changes nothing; it needs no root. Delete the copies of the
key that you no longer need.

**The first account**, on one of the machines, as until then nobody else is let in:

    mysql -h 127.0.0.1 -P 3306 -u root
    mysql> CREATE USER 'root'@'%' IDENTIFIED BY '...';

`sudo nadb status --config /etc/nadb/nadb.conf` shows all nodes.

Between the machines the two ports of each `node.N` line must be open (here 7100
and 7200); for programs `mysql`, for browsers `http`. nadb changes no firewall.

## 3. What `nadb install` does

Linux with systemd, as root.

| What | Where |
|---|---|
| the program | `/usr/local/bin/nadb` (not copied if it is the package's `/usr/bin/nadb`) |
| user and group `nadb`, without a login | `/etc/passwd` |
| settings, with this node's `id`, `dir` and `key-file` | `/etc/nadb/nadb.conf` (640, root, group nadb) |
| the cluster key | `/etc/nadb/cluster.key` (600, nadb) |
| data | `/var/lib/nadb`, or `dir` in the settings (700, nadb) |
| the service, enabled and started | `/etc/systemd/system/nadb.service` |

The service sees no home folders, has a `/tmp` of its own, can write to its data
folder and nowhere else, and gets at most 80% of the machine's memory
(caches are sized by that). To change it: `systemctl edit nadb`.

- It can be repeated: with new settings, or with a new program to upgrade. It
  restarts the node only if something changed. **One machine at a time**, the next
  once `nadb status` shows this one as up.
- It refuses, and changes nothing, if the data folder holds something that is
  not this node's, if this machine is another node or has another key, or if a
  port is in use.
- The key is never printed, logged or put on a command line.

`nadb uninstall` stops the service and removes it and the program. The data, the
settings and the key stay, and `nadb install` goes on with them. `nadb uninstall
--data` deletes those too: it says what, and asks. Before removing the package,
run that if you want nothing to be left.

## 4. The settings file

`nadb serve --config FILE`. One `name = value` a line; `#` begins a comment;
a value may stand in `"..."`. The names are those of the options of `nadb serve`:

| Name | |
|---|---|
| `node.N` | `data` or `witness`, then `HOST:PEERPORT:CLIENTPORT`; one line for each node (or `cluster = SPEC`, as `--cluster`) |
| `id`, `dir` | which node this is, and its data folder |
| `key-file` | the cluster key; twice while keys are changed (doc 06 §6.1) |
| `mysql`, `http` | addresses of the MySQL port and of the console; not there: none |
| `ui`, `http-origin` | the console's files from a folder; other pages that may use the API |
| `tls`, `tls-cert`, `tls-key` | doc 06 §6.5 |
| `durability`, `cache-mb`, `min-free-mb`, `election-ms` | doc 02 §2, doc 09 §4a |
| `insecure-lan` | `true` or `false`, doc 06 §6.2 |

A name that it does not know is an error that says the line. The command line
wins over the file, and the file over `$NADB_CLUSTER`, `$NADB_KEY_FILE` and
`$NADB_TLS`. Commands that talk to a cluster take `--config` too and use what
they need of it: the nodes, the key and `tls`.

## 5. Making a release

Set `version` in `Cargo.toml`, commit, tag that commit `v` and the version, and push the
tag. `.github/workflows/release.yml` tests and builds on GitHub's own machines, x86_64
and aarch64 each on its own kind, on Ubuntu 22.04 for its older glibc. It puts the
programs, the packages and `SHA256SUMS` into a draft release, which a person
looks at and publishes.
