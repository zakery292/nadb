# 11 — Backup, restore and the way out

Status: built (`crates/nadb/src/backup.rs`, `crates/nadb-sql/src/load.rs`).
Status of the work: `ROADMAP.md`.

```bash
nadb backup --to DIR|FILE [--node N]   # all data of one moment, from a running cluster
nadb backup verify FILE                # whole? and what is in it; needs no cluster
nadb backup restore FILE               # into an empty cluster: new data directories, started with --new-cluster
scripts/backup-drill.sh                # all of this proved, in about a minute
```

## Console backups

On a machine set up with the package or `nadb install`, add this to
`/etc/nadb/nadb.conf` and restart the node:

    console-backup-dir = /var/lib/nadb-backup

The service makes that folder itself, for its user alone. Beside its data
folder it may write nowhere else. To keep the files on another disk, mount it
there. A node installed with 0.1.5 or before has the service file of then, and
an upgrade changes nothing in it: run `systemctl edit nadb` once, add

    [Service]
    StateDirectory=nadb-backup
    StateDirectoryMode=0700

and restart. For a folder elsewhere add `ReadWritePaths=` with it instead, and
make it yourself: owned by the user of the service, mode 0700. The page says
before a backup starts if nadb may not write to the folder. Keep it outside
the data directory. A folder inside that of `--ui` is refused: anybody can read
the files there. `nadb uninstall` leaves the backups.

Give it enough space for the full backup, on a disk of its own if you can.
**On the disk of the data a backup stops, and removes its unfinished file,
before that disk is so full that writes stop** (`min-free-mb`). It leaves that
much free, a tenth of it more (128 MiB at most) and another 64 MiB. To verify
a file takes no room. This holds for `nadb backup` too, for every node that
answers and has its data on that disk. Finished backups are never deleted:
that is yours to do. The node's log says who started a backup from the page,
and how it ended.

Use **Backups** in
the console of the machine that should keep it. See [access requirements](06-access-control.md#backups-from-the-console).

The cluster reserves one console backup at a time. The node writes a private
temporary file and publishes it after the copy finishes. It then reads the whole
file back with the same checks as `nadb backup verify`. The page shows **Yes**
only for an unchanged file checked by this process. After restart or if in
doubt, verify the file on the machine. Files ending in `.part` are incomplete
and stay out of the list. If a node stops during a copy, it removes that
file when it starts again with the same setting.

The file is like that of `nadb backup`: empty databases and their defaults
are in it, the authenticators and the reservation are not. After a restore
root resets the console login of each account that had one.

Until every data node runs 0.1.6, a console backup is refused before it
starts: an older node that came to lead could not end the job. `nadb backup`
works during an upgrade.

A change of Peacekeeper, also by `nadb hand-over`, keeps the reservation. An unreachable node may
still be writing, so there is no timeout that hands its work to another
node. The page shows the owner, start time and job ID. Restart the owner
to clear an interrupted job, even if its backup setting has been removed.
At startup the cluster also clears a job whose owner is no longer a member.

If the machine cannot return, **first ensure it has stopped and cannot
continue writing**. Root on a node can then run `nadb backup clear-job ID`
with the exact ID shown. This is logged. It releases only that reservation.
It does not stop a worker, delete a file or verify a copy.

## 1. What a backup is

One file with the cluster data at one log index, including rows,
index entries, empty databases, database defaults, table definitions, views, triggers, procedures, stored functions, AUTO_INCREMENT counters, accounts and
grants, and the notes of dropped tables whose rows are not cleared yet. Not in
it: older versions of rows (time travel starts anew), the log, the
cluster's own settings (members, start options), and which tables were found
clean (doc 10): a restored table is looked through anew.

For backups with database records, use the current restore command and upgrade
all data nodes first. A new Peacekeeper checks for support before the restore
starts. An old version can read the tables but ignores the database records.

The backup omits console authenticator secrets and recovery codes. Account
markers remain. After restoring, root must run `nadb login reset NAME` on a node
for each protected account before the owner can enrol again.

**The file holds the accounts' password hashes.** It is made
with mode 600 and is not encrypted: keep it where only its owner can read it,
and encrypt it before it leaves the machine. A checksum finds damage; it does
not show that somebody changed the file on purpose. On the wire it is
encrypted if the cluster has a key (doc 06 §6). `nadb backup` needs the cluster
key (`--key-file`); on a cluster without one, who reaches the client port can
take a backup, or restore into an empty cluster.

## 2. Taking one

A data node already sends its whole state to a node that was left behind
(`snapshot.rs`): a frozen view, read by a thread of its own, in pages. A backup
is that same stream (line `BACKUP` on the client port), written to a file by the
`nadb` command. There is no second way of reading the store to keep right.

- **One moment.** The view is of one log index, and a write is one log entry,
  so a transaction is in it whole or not at all. Writes go on.
- **Not old.** The command asks the Peacekeeper what it has committed and takes
  only a state at that index or later: everything confirmed before the command
  began is in the file. With no Peacekeeper it refuses, unless `--node N` says
  whose data to take (then it warns).
- **From a follower**, so the Peacekeeper keeps its time for writes; from the
  Peacekeeper if no follower can. If the sending node dies, it starts again
  from another one, three rounds at most.
- **Memory.** A page closes at 8 MiB or 4,096 rows, whichever is first, a larger
  row alone. At most a few pages are held on each side.
- **Clean-up is not held back for ever.** The view keeps replaced files on
  disk while it is read. A reader for which the node has waited ten minutes
  must have taken 1 MiB a second, or it is cut off; one that takes nothing for
  60 s is cut off at once. A node sends two states at a time at most (backups
  and nodes catching up together); the command waits up to 20 s for its turn.
- **Broken off** means no file: it is written as `NAME.<pid>.part`, synced, and
  only then gets its name. After `kill -9` of the command the `.part` stays; it
  is refused like any cut file, and can be deleted. An existing file is never
  written over.

## 3. The file

The line `NADB BACKUP 2` (the format's version; another one is refused), then
parts: a header (index, term, node, time, version of nadb), pages of rows (LZ4),
an end. Each part has a checksum over its place in the file, its kind, its sizes
and its bytes. The end holds the number of parts and rows, a checksum of all
rows (which does not depend on how they are cut into pages) and one of all
parts. `verify` reads it all and also loads the table definitions, so a file
from a newer nadb with statements this one cannot read is found here. It then
prints each table with its rows, its keys (index entries too) and a checksum:
two backups can be compared with `diff`.

A changed byte, a missing end, bytes after the end, parts that are lost, twice
or in another order: all refused (unit tests change every byte of a file).

## 4. Restoring

`nadb backup restore` reads the whole file first; nothing of a damaged one is
ever written. Then:

1. **Begin.** The Peacekeeper checks that the cluster is empty: no key at all
   (but the mark every Peacekeeper sets, doc 10), so a cluster that had a table
   once is not empty either. Use new data directories, start every node once with `--new-cluster`
   ([doc 13](13-setup.md#5-the-settings-file)), and make no account first: the accounts are in the backup. It writes a mark into the catalog: the id of this backup.
2. **Rows** go through the log in pieces of 1 MiB, eight at a time, as writes do,
   so every data node gets them, and a change of Peacekeeper is just waited out.
   A piece whose answer was lost is sent again: writing it twice changes nothing.
3. **Compare.** Every data node that answers sends its state back, and it must hold
   exactly the keys of the file. (A node that is down is named, not compared; it
   catches up from the log like after any other write.)
4. **End** removes the mark, and the tables are there.

While the mark stands, every statement on every port is refused with "this
cluster holds an unfinished restore", and so are a backup of it and a restore of
another file. A restore that broke off cannot be taken for a finished one. Run
the same command again (it starts from the beginning, over what is there), or
start with empty data directories.

Why through the log and not by copying files into the data directories: it needs
no access to the machines, works for any number of nodes, and cannot leave two
nodes with different data.

## 5. The drill

`scripts/backup-drill.sh` starts a cluster of its own and: loads many types,
views, foreign keys, counters, values of 4 MiB and an account; backs up while
three clients move money between accounts and note each move (the total, and each
account against its moves, must agree in the backup); kills the Peacekeeper
during a second backup, and the sending node during a third; changes and cuts
copies; wipes and restores; kills a restore half-way, and the Peacekeeper during
the next; compares every table by count, content and definition; and writes on,
also over a change of Peacekeeper. Run it after any change to the store, the log
or the catalog.

## 5a. Measured (2026-12-27)

Three nodes, the clients and the command on one shared machine, all together
limited to 2 CPUs and 3 GB; 2 million rows with one more index, 4.0 million
keys, 499 MB (355 MB in the file: digits, which LZ4 shrinks little):

| | |
|---|---|
| Backup, four clients writing | 9.8 s: 408,000 keys/s, 51 MB/s |
| Restore | 23.6 s to load (170,000 keys/s, 21 MB/s), 6.5 s to compare both nodes |
| `verify` | 1.6 s |
| Inserts during it | 885 a second; 1,340 before, 1,489 after |
| The same from the Peacekeeper | 951 a second |
| Memory of a node (RSS) | backup: 7 MB more on the sender; restore: at most 273 MB |
| Memory of the command | 8 MB (backup), 14 MB (restore) |

The writers lose about a third because everything shares two CPUs; with a
machine for each node, one is not measured yet. No election in any run.

## 6. The way out: mysqldump

```bash
mysqldump -h HOST -P PORT -u USER -p --single-transaction --routines --databases a b > out.sql
```

This is a dump of one moment, taken while others write, and MySQL and nadb
both load it. `scripts/dump-drill.sh` proves it: same rows of every type, in
MySQL too when it is given one.

- **`--routines` is needed** for stored procedures and functions: without it mysqldump leaves them out and says nothing. Triggers are in the dump without an option.
- **`--single-transaction` is needed** while anybody writes. `LOCK TABLES`,
  mysqldump's other way, is accepted by nadb and locks nothing. The SELECTs of
  a transaction that writes nothing all read one moment, and it always commits
  (doc 10).
- Name the databases to export with `--databases`. With `--all-databases`,
  mysqldump 8.0.46 dumps nothing until it sees a database called `mysql`.
  Older nodes can therefore give an empty dump without an error. Fully
  upgraded nodes list `mysql` and include empty databases.
- To recreate an empty database, load its dump with the MySQL client.
  `nadb restore` creates the database named by `--db` but reports a nonzero
  exit status when there are no tables to verify.
- Accounts are not in it (they are not where MySQL keeps them): make them anew.
- A view and a trigger keep their definer: that account must exist where they are loaded.
- A backup taken while an ALTER copies a big table holds the table as it was and
  the part copied. After the restore the ALTER goes on by itself.
- The next AUTO_INCREMENT number is not in it: it goes on after the largest id
  that is there. `nadb backup` keeps the counter itself.
- `FLOAT` as from MySQL: mysqldump writes the digits shown.
- **Only in 0.1.0** a table larger than the answer budget (1/8 of memory, 256 MiB at
  most) is refused, and mysqldump ends with that error. (Since 0.1.1 the rows of a
  table are sent one by one, whatever its size.) Dump such a table in pieces there: `mysqldump ... db table --where "id
  BETWEEN 1 AND 1000000"`, the later ones with `--no-create-info`. Pieces are
  separate moments.

## 7. Data with its texts in another order

An index holds texts in the order of their collation. That order has a number,
one for the whole cluster (`collate::VERSION`). Read with another order, an
index would miss rows without an error, so nadb refuses, and changes nothing:

- to **start** on a directory of another number, or of a version from before
  there was a number (`crates/nadb/src/order.rs`; a node that was stopped
  before it wrote its first tables has only a log: that is refused too);
- to **talk to a node** of another number, with or without a cluster key, or
  to take its state. Such a cluster is changed all at once, not node by node;
- to **restore a backup** of another format: it holds keys as they were.
  Nothing is written then.

A directory whose *file format* is newer than the binary (after going back to an
older nadb) is refused too, and says so; damage says "is corrupt".

The way over is SQL, through the nadb that wrote the data:

1. Start the old nadb on its directories. (A refused start changed nothing.)
2. Dump the databases with mysqldump, as in section 6. If the old nadb is 0.1.0 or
   older, a table larger than the answer budget (1/8 of the node's memory, 256 MiB at
   most) is refused with an error, and **mysqldump then ends there: look at how it ended**. Dump such a
   table by itself in ranges of its primary key, with nobody writing meanwhile:

   ```bash
   mysqldump ... --ignore-table=app.big --databases app > app.sql
   mysqldump ... app big --where "id < 1000000" > big-1.sql
   mysqldump ... app big --no-create-info --where "id >= 1000000 AND id < 2000000" > big-2.sql
   mysqldump ... app big --no-create-info --where "id >= 2000000" > big-3.sql
   ```

   The first range has no lower end and the last no upper one. A primary key
   that is a text goes the same way (`--where "code < 'm'"`). `nadb restore`
   takes the files without a `CREATE TABLE` only with `--into-existing`; its
   report compares the whole table with one file, so it says "differs" for a part.
3. Start the new nadb on **empty** directories, load the files, and make the
   accounts anew. Compare the number of rows of each table.
4. Keep the old directories until then.

Two values that were different before may be equal now (a UNIQUE key then
refuses the second with 1062, as MySQL does): one of them has to be changed in
the old data first.
