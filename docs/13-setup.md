# 13. Setup: from the download to a cluster

This page describes 0.1.8. New in 0.1.6: `nadb hand-over`, `nadb login`, the setting `local-infile` and
*Check for updates* in the console.

Status: built: `nadb try`, `nadb setup` in the terminal and in a browser, the settings file,
`nadb install` and `nadb uninstall`, `nadb upgrade`, and the release files. Not built:
adding a node to a running cluster, or taking one away. (A machine or disk that failed can be replaced: install the same `--id` again with an
empty data folder and **without** `--new-cluster`, section 3.)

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

## 2. A real cluster: `nadb setup`

    ./nadb setup

on any Linux machine that reaches the others with `ssh`; it may be one of them
(`local`). It asks which machines, looks at them, shows the plan, asks once, and ends
with the console's address and a `mysql` command.

**Which machines.** Two with the data and a witness (a small one that only votes), or
three with the data. Two are not enough: when one is gone, the other cannot
know whether it was cut off itself. Setup says so if the choice could be
better, and does it all the same.
Allow 256 MiB of RAM for a witness. Each full 64 MiB log file has about 8.4 MiB of offsets in memory, which the witness can reuse once it removes the file.

**How it gets there.** With the system's `ssh`, and so with your keys, agent,
`~/.ssh/config` and known hosts. It never takes a password: log in once yourself
to a machine that ssh does not know yet. There it has to be root, or somebody
whose `sudo` asks for no password; otherwise it says what to run by hand.

**What it looks at**, before anything is changed: system, processor, an nadb that is
there already, the data folder, ports, disk, memory, clocks, and whether the
nodes reach each other: each opens its two ports for a moment and the others
try them. Green is good, amber works and could be better, red stands in the way.
For this nadb itself is copied into a folder in the home folder there, which is
removed at the end.

**What it does** after the yes: `nadb install` (section 4) on all machines at once, waits until all
answer and one leads, reads a first write back from every node with data, and makes the
first account. A machine that has a node or data on it is never touched.

- **Broken off?** The same command goes on. Each machine has a record of what
  was made there (`/etc/nadb/run-...`); nothing is kept where setup runs but your answers,
  in `nadb-setup.conf`.
  A file of that name that setup did not write goes as it is and is never changed;
  a link or another user's file there is refused.
- **Undo:** `nadb setup --undo` takes away what this setup made, and nothing else.
  It starts only when every machine of the plan answers: one that does not may be
  in use already.
  Once the cluster is finished it refuses, as there may be data in it: then it is
  `nadb uninstall --data` on each machine.
- **The key** is made by setup, goes through ssh into `/etc/nadb/cluster.key` of each machine and is in no other
  file. Keep a copy of it somewhere safe.
- **`tls = require`** in the plan is fine: the first account is made over TLS.
- **Firewalls** are not changed. Red says which ports are closed.

**In a browser:**

    ./nadb setup --web

prints one address and leads through the same steps on a page. It is for the machine
where setup runs: it listens on 127.0.0.1 only. If the browser is on another one,
`ssh -L PORT:127.0.0.1:PORT user@machine` there first, with the port of the address on both
sides; the text says it in full. `--web PORT` names a port, `--plan FILE` takes the
machines from your file, `--user NAME` names the account.

- The address opens once. Every request needs its token, and other web sites in the
  same browser are refused.
- The cluster key never goes to the page. A password that was made up is shown there
  once; if the page was closed before, the terminal says it at the end.
- It ends when the cluster runs, or after 30 minutes without a click. Ctrl-C ends it at any time. The
  same command goes on from there, and the page can undo it too.

Without questions:

    ./nadb setup --plan nadb-setup.conf --yes --password-file FILE

The plan is a settings file (section 5) with a line for each machine that says how
to get there:

    node.0 = data 10.0.0.1:7100:7200
    ssh.0 = root@10.0.0.1
    node.1 = data 10.0.0.2:7100:7200
    ssh.1 = root@10.0.0.2
    node.2 = witness 10.0.0.3:7100:7200
    ssh.2 = root@10.0.0.3
    mysql = 0.0.0.0:3306
    http = 0.0.0.0:7300

`--check` only looks and shows the plan. `--user NAME` names the account (`root`
without it). Without `--password-file` a password is made up and shown once;
with `--json` the file is needed: what a program prints ends up in logs.
Machines with another processor need the file of that kind from the same release beside
this one.

`--json` says everything as one JSON object a line, for a program that shows it:

| `step` | |
|---|---|
| `check` | `node` (null: the cluster), `what`, `light` (`green`, `amber`, `red`), `said`, `fix` |
| `plan` | `node`, `kind`, `machine`, `ports`, `steps` (as `nadb install --dry-run --json`) |
| `do` | `node`, `state` (`doing`, `done`, `failed`), `said` |
| `end` | `ok`, `error`; when it is done `seconds`, `console`, `mysql`, `user` |

## 3. The same by hand

**The settings**, one file, the same for all (`nadb.conf`):

    node.0 = data 10.0.0.1:7100:7200
    node.1 = data 10.0.0.2:7100:7200
    node.2 = witness 10.0.0.3:7100:7200
    mysql = 0.0.0.0:3306
    http = 0.0.0.0:7300

**The key**, one file, the same for all. Whoever has it has the cluster:

    nadb key new cluster.key

**Each machine** gets the program and both files (over `scp`, not by mail), and:

    sudo ./nadb install --new-cluster --id 0 --config nadb.conf --key-file cluster.key

with `--id 1` and `--id 2` on the others. `--new-cluster` says that there is no data
yet, anywhere. Without it a node with an empty folder waits for a copy from the
others: that is right for a machine or disk that was replaced, and only then
(doc 02 §5). `--dry-run` shows every file, user and
command and changes nothing; it needs no root. Delete the copies of the
key that you no longer need.

**The first account**, on one of the machines, as until then nobody else is let in:

    mysql -h 127.0.0.1 -P 3306 -u root
    mysql> CREATE USER 'root'@'%' IDENTIFIED BY '...';

(Or, for a script: `sudo nadb account new --user root --password-stdin --config
/etc/nadb/nadb.conf`.) `sudo nadb status --config /etc/nadb/nadb.conf` shows all nodes,
and `nadb wait` instead of `nadb status` returns once all answer and one leads.

Between the machines the two ports of each `node.N` line must be open (here 7100
and 7200); for programs `mysql`, for browsers `http`. nadb changes no firewall.

## 4. What `nadb install` does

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
folder and to `/var/lib/nadb-backup` ([console backups](11-backup.md#console-backups)) and nowhere else, and gets at most 80% of the machine's memory
(caches are sized by that). To change it: `systemctl edit nadb`.

- It can be repeated: with new settings, or with a new program (to upgrade there is
  `nadb upgrade`, section 4a, which does the looking and waiting too). It
  restarts the node only if something changed. **An upgrade goes in this
  order: the witness first, then the data node that does not lead, the
  Peacekeeper last; never while a node is down.** (A Peacekeeper of a version
  with the read lease needs a voter of that version to prove a read: with
  only older ones beside it, nothing can be read, and the error names the
  older node.) `nadb install` refuses a restart out of that order, or while a
  node does not answer or gives no votes yet, and changes nothing. **One machine at a time**, the next
  once `nadb status` shows this one as up and without `(votes in ... s)`: a node
  that starts gives no vote until every promise it may have given before has run
  out (its election timeout; 30 s, the longest allowed, when it finds no promise
  on disk, as on the first start after an upgrade from a version without one).
  Restarted sooner, two nodes that do not vote yet can leave no majority.
  The cost, once: on the **first** start with a version that keeps the promise
  on disk, a node finds none and gives no vote for 30 s. If the Peacekeeper is
  lost in those 30 s, writes stop for up to 30 s and an election. From then on
  every node keeps its promise on disk, and a later restart waits only its own
  election timeout.
  Until the last node is on 0.1.6 or newer, the console of an older one still allows account
  changes without a fresh code for accounts without an authenticator.
  While the versions are mixed, run no migrations and rely on no `GET_LOCK`:
  a new Peacekeeper with older voters refuses named locks (without a lease
  none can be given safely, docs/10), and an older Peacekeeper gives them as
  that version always did, which a cut can let overlap.
  What to look at after an upgrade: doc 10, "ALTER TABLE", "Coming from a
  version before"; and `CHECK TABLE` of the tables with generated columns, keys
  on expressions or CHECKs (doc 10, "Values of expressions of an older version").
- It refuses, and changes nothing, if the data folder holds something that is
  not this node's, if this machine is another node or has another key, or if a
  port is in use.
- The key is never printed, logged or put on a command line. `--key-stdin` reads
  it from stdin, so that no copy is left.
- `--check` looks at the machine and changes nothing. Read its lights: it ends with 0 also when one is red. `--json` answers in one line.
- `--run NAME` writes down what is made, in `/etc/nadb/run-NAME`, each thing before it
  is made; `nadb uninstall --undo NAME` removes that. `nadb setup` works that way.
  The folder for the data gets a mark of the run (`.nadb-run`) while it is still empty:
  an undo leaves data without it, and says so.

`nadb uninstall` stops the service and removes it and the program. The data, the
settings and the key stay, and `nadb install` goes on with them. `nadb uninstall
--data` deletes those too: it says what, and asks. Before removing the package,
run that if you want nothing to be left.

## 4a. Upgrading: `nadb upgrade`

    sudo nadb upgrade --check
    sudo nadb upgrade

(`nadb --upgrade` is the same.) On each machine, one after the other. The node gets
the newest release, and **its data stays where it is**: the command reads names, sizes and
times in the data folder and writes, moves or deletes nothing there. `--check` says
which version runs, which is the newest, whether this node can be upgraded now and in which
order the nodes go, and changes nothing.

**The first time, from 0.1.2 or older**, the program that is installed does not know the
command. The one of 0.1.3 does, but stops at a service that has its nodes from `NADB_CLUSTER` in the environment
([known faults](known-faults.md#fixed-in-014)). In both cases fetch the new one by hand, and let that do it:

    curl -LO https://github.com/zakery292/nadb/releases/download/vVERSION/nadb-VERSION-linux-x86_64
    curl -LO https://github.com/zakery292/nadb/releases/download/vVERSION/SHA256SUMS
    sha256sum --check --ignore-missing SHA256SUMS
    chmod +x nadb-VERSION-linux-x86_64
    sudo ./nadb-VERSION-linux-x86_64 upgrade

**The order** is the witness, then the data nodes that do not lead, then the Peacekeeper. It is
always exactly one node's turn. On any other the command changes nothing and says where
to go first.

**What it does**, in this order:

1. It looks: every node answers, gives votes, follows the same Peacekeeper and has all that
   was confirmed; it is this node's turn; there is room on the disks. If not, it says what to do.
2. It fetches the file for this processor from the release, over HTTPS with the server's certificate
   checked, compares it with that release's `SHA256SUMS`, and runs it once to see its version.
   Then it looks at the cluster again.
3. It keeps the program that runs beside the new one, as `nadb.old`, puts the new one in its place in
   one step (a rename), and restarts the service: a clean stop, then a start.
4. It waits until the node answers, has caught up, votes, and has stayed so for three seconds. Then it says so, and who is next.

**After it.** The upgrade is over then, and the database is in use. A new version may still have to read the files of the
old one once, to be faster with them (doc 07, "One block for a row, not two"). The node does that by itself beside normal use:
it changes no data, gives way to queries, and goes on after a restart. At a terminal the command shows
a bar of how far this node is; Ctrl+C stops the bar, not the work. In a script, or with `--yes`, it says so in
one line and ends. `nadb status` has a line for each node that is still at it, the metrics have `nadb_step_*`, and if it
stands still or something could not be done, all of them say so. The next node need not wait for it.
The change to the 64 MiB limit on function results also means that the cluster checks indexes on expressions again after this upgrade.

**How long writes wait.** Connections to a node that stops must reconnect.
A client using another node can keep its connection. When all voters
support [hand-over](16-read-lease.md#handing-over-the-lead) (all nodes and the witness on 0.1.6 or newer), a Peacekeeper
receiving SIGTERM can invite a data node that has already flushed the
whole log. It stops without waiting for a successor. An older voter or
a pending write can mean an ordinary election.
For a planned stop under load, first use `nadb hand-over --config FILE`
and check with `nadb status` that another node leads. The command lets
existing reads finish for up to five seconds while still taking writes.
A direct stop can leave the result of a write unknown even through
another node.
Open transactions and named locks do not move.
While you upgrade from 0.1.5 or older, `nadb hand-over` is refused until the last node is done. From 0.1.6 it works all the time.

| Option | |
|---|---|
| `--version X` | that release, not the newest |
| `--file FILE` | a machine without internet: the file, brought by hand. With `SHA256SUMS` beside it it is compared; without, the command says that it was not |
| `--yes` | nobody looks: no bar at the end |
| `--from URL` | releases from a mirror with the layout of GitHub's (`URL/latest`, `URL/download/vX/FILE`), https only |
| `--service NAME` | the systemd service, if it is not `nadb` |
| `--user-service NAME` | the same for a service of this user (`systemctl --user`) |

**An older version** than the one that runs is refused, always: it may not be able to read
what the newer one has written, and it could not always tell.

**If the new version does not start** (it ends three times soon after its start, or does not answer for ten minutes), the old
program goes back in its place and is started, and the command says so and ends with an
error. That happens only if it is safe:

- the new program changed nothing in the data folder (the command compares the folder
  before and after: every file, its size and times); or
- it did, but both versions write the same format. A program says which with `nadb version --data`;
  for 0.1.2 it is known.

Otherwise it does **not** go back. The node stays stopped with the new program in place, the others go
on without it, and nothing is deleted. The tables and their list carry a mark of their format, so an older nadb
refuses newer ones; the log and the votes carry none, and an older nadb could take what it does not know
for damage. Then there are two ways:

- a version that starts: put its program in the place of the service's and `sudo systemctl start nadb`;
- or let the node copy everything from the others. Only while all others are up and one leads: with the service
  stopped, move the data folder away (do not delete it), make an empty one with the same
  owner and mode, put `nadb.old` in place and start the service, **without** `--new-cluster`. It
  gives no vote until it has its copy (doc 02 §5).

Going back by hand later, when the new version has run for a while, is safe only if both say the same
format, and only while no table was made or changed with something that the older version does not know.
Before going back to 0.1.5 or older, plan for accounts with an authenticator or web block.
Older nodes refuse those accounts on **both** ports. Keep an independent operator
account or use the newer program to remove the restrictions locally first.
Removing a restriction permits password-only web access.

**From the `.deb`:** the command sees that the program belongs to the package, fetches the `.deb` of the new
version, checks it the same way and gives it to `dpkg -i`; `--file` takes the `.deb` then. If it goes back, the
old program is in place, but dpkg still lists the new version: install the old package again to put
that right. `apt` alone works too: it replaces the program and restarts nothing; then
`sudo systemctl restart nadb`, one node at a time in the order above.

**What it does not replace:** a script or another program that the service starts and that starts nadb in turn. Then it changes
nothing and says so. As root it also runs no nadb that somebody other than root could have written:
the file and every folder above it have to be root's. A `/usr/local/bin` that a group may write to (some
older systems) is refused too: `sudo chmod go-w /usr/local /usr/local/bin`, then again. If the file of the program was replaced while it
ran, only its path is compared with that of the service, as the old file is gone.

**Not kept apart:** two people who upgrade to different versions at the same moment, on two machines. And if the
command is killed (`kill -9`), the fetched file stays in `/var/tmp/nadb-upgrade-...`; delete it.

**Not a systemd service** (`nadb try`, a container, a script of your own): replace the program and restart
the nodes yourself, in the same order, the next one once `nadb status` shows every node without
`behind by` and `votes in`.

**There are no automatic checks or upgrades.** Only the *Check for updates* button on
Cluster and the command `nadb upgrade` ask GitHub for releases. The button needs a login.
The node serving the page asks once, sends no cluster details and saves no result.
Follow the release link to read the notes. Run the command on the machine to upgrade.

**What the check of the download is worth.** `SHA256SUMS` comes from the same place as the program. It finds a file that was
damaged on the way. It does not find a forged release: whoever can change the program there can change
the list too. That would take a signature with a key that is not kept there.

## 5. The settings file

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
| `slow-ms` | a statement that takes longer is written to the log, without its values: default 1000, 0: none (monitoring/README.md) |
| `differences` | What the MySQL port does with statements that run, but not as in MySQL: `accept` (default), `warn` or `refuse`, or by kind: `locks=refuse, engines=warn` ([doc 12](12-check.md#refuse-it-when-it-is-sent)). New after 0.1.8. Set it on every node with a MySQL port. |
| `local-infile` | `true` enables [LOAD DATA LOCAL INFILE](10-mysql-protocol.md#load-data-local-infile) on this node at startup. Default `false`. Set it on every node the proxy can choose for imports. |
| `secure-file-priv` | A folder whose files accounts with the FILE right may read with [LOAD DATA INFILE](10-mysql-protocol.md#load-data-infile). Off if omitted. Only for 0.1.8 and newer. |
| `console-backup-dir` | Private folder for [console backups](11-backup.md#console-backups). Off if omitted. |
| `insecure-lan` | `true` or `false`, doc 06 §6.2 |

`ssh.N` lines are for `nadb setup`; a node ignores them.

`--new-cluster` is for the command line only, for the first start of each node of a
new cluster. It changes nothing once a node has data. For a service that `nadb
install` did not make, an empty file `new-cluster` in the data folder does the
same, once: the first start deletes it. Do neither for a node that has lost its
data.
`nadb setup` and `nadb try` give it by themselves. An upgrade needs it on no
node: one that has its data is not new, and its first start adds the files that
the older version did not have.

A name that it does not know is an error that says the line: so add `local-infile` only where 0.1.6 runs already, and `differences`
only on a node of 0.1.8 or newer. The command line
wins over the file, and the file over `$NADB_CLUSTER`, `$NADB_KEY_FILE`,
`$NADB_TLS` and `$NADB_DIFFERENCES`. Commands that talk to a cluster take `--config` too and use what
they need of it: the nodes, the key and `tls`.

## 6. Making a release

First a green run of `check` for the commit: nadb's own tests and all of `sqllogictest`, the public SQL suite
(`scripts/public-suite.sh PORT` runs it by hand). No release without it.

`scripts/not-worse.sh OLD NEW MYSQL_PORT` counts how many of the made-up queries are answered otherwise than by MySQL, with the
program of the newest release and the one to be released. It is a report: no release waits for it (doc 00).
With `OUT` set, give a directory that does not exist yet under an existing parent, without symbolic links.
Each run keeps its log and both programs there. Without `OUT` it makes a temporary directory and prints its name.

A missing or empty list supplied with `LIST`, a broken connection, a busy server or a prepared
statement limit makes the check exit 2. A supplied list must have at least one expression in
each partition. Use `PARTS=1` for a single expression. Each partition reports the number of cases
measured. A MySQL refusal to create the table counts as a table refusal. MySQL receives every case. The final line shows how often each version differs from
MySQL per mode and form, even when both versions give the same wrong value. DELETE counts
distinguish extra deletions, missed deletions, refusals, and execution where MySQL refuses.
A different set of remaining rows counts as extra deletions if any expected row is missing. Each prepared SQL text keeps its connection through both modes.

For `NULLIF` of a TIME the check repeats pairs of values across the table change, including
an out-of-range number followed by a timestamp. A kept DELETE fails the check for any newly deleted row that the old version and MySQL keep. It also fails
when the old version matches MySQL and the new one differs, including a refusal or too few deletions.
To apply the 0.1.0 exceptions after review, set `VALUE_ORDER_ALLOW=0.1.0` explicitly.
Only the 19 strict-mode refusals in [the list](../compat/value-order-0.1.0.json) qualify. Each needs the
same expression, input history, table change, remaining rows and error 1292. The check prints the reason
and every match and counts them in both `newWorse` and `allowed`. Extra deletions always fail.
`VALUE_ORDER_ALLOW=bound` does the same for the 28 refusals in [its list](../compat/value-order-bound.json): a date bound beside a
TIME column after an `ALTER`, which 0.1.0 answered wrongly too. 

(The numbers of a run belong to the program it names by its SHA-256, not to a later build.)

If this version writes anything that the one before could not read, `WRITES` in
`crates/nadb/src/upgrade.rs` has to be one higher: `nadb upgrade` goes by it when it decides whether going
back is safe.

Set `version` in `Cargo.toml`, commit, tag that commit `v` and the version, and push the
tag. `.github/workflows/release.yml` tests and builds on GitHub's own machines, x86_64
and aarch64 each on its own kind, on Ubuntu 22.04 for its older glibc. It puts the
programs, the packages and `SHA256SUMS` into a draft release, which a person
looks at and publishes.
