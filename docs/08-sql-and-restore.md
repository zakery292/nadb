# 08 — Tables, rows and SQL; acceptance test = restore the reference application backup

Status: steps A and B are done, C largely (what differs from MySQL is
`ROADMAP.md` M), D not started; services were tried on masked development data.

**The owner's framing (2026-12-26): the question is not "do we match MySQL"
but can we (1) restore from a SQL backup, (2) have on parity the same
things as before, even under other names, and (3) run it and query it.**
nadb is not a MySQL clone. MySQL is the source format we read and the
behaviour we must not lose; nadb's own names and syntax are fine.

## 1. Goal and acceptance test

The owner: after benchmarks comes CLI and UI polish, and **ideally nadb recovers
from an the reference application backup and runs from it**. That is the acceptance test for the
SQL layer, in four steps:

| Step | Test | Needs |
|---|---|---|
| A ✅ | nadb reads the **whole the reference application schema** (all `CREATE TABLE`s of a dump) | Dump parser |
| B ✅ (7 of 9 dev DBs) | **Restore**: nadb loads a dump (schema + rows) through the replicated log; a **parity report** lists every table, row count, **content checksum** (§8a) and feature, with nadb's equivalent or a gap. A table is at parity only if its row count and its content checksum both match | Catalog, row encoding, indexes, constraints, bulk load |
| C | **Query**: the data can be queried (`nadb sql`), and answers agree with MySQL on the same data | Query subset, planner |
| D | The same with the **production nightly backup** (15 GB of SQL), then an the reference application service reading from nadb | Wire protocol the services' drivers speak |

Step D uses customer data, so where it runs is the owner's decision (§9).

### Step B result (2026-12-26, dev data, three machines)

Cluster: data nodes on two LXCs, witness on a third; the restore client on
the witness box, over the network. `nadb restore DUMP --db NAME` streams the
mysqldump, sends each statement to the Peacekeeper and prints the parity
report.

Seven of the nine dev service databases (0.1 MB to 230 MB of SQL each; the
largest table 2.8 M rows). Per-database contents stay out of this public
repo.

**113 of 113 tables, 3.47 M rows, identical counts; zero elections during
the load; 15–34 k rows/s.** Killing the Peacekeeper (SIGKILL) 30 s into the
shop load: the client followed the new Peacekeeper, two statements came back
"indeterminate" and were settled by retry (statements are atomic; on a keyed
table a retry either succeeds or hits a duplicate key on its first row), all
24 tables identical, and the restarted node caught up to the same count at
the same log index.

Not loaded in that run: energy (1.6 GB) and history (4.6 GB). They waited for
log compaction and snapshot transfer, which are built since (doc 07 §6).

What the dev data found (all fixed, each with a test or simulator coverage):

| Found | Fix |
|---|---|
| Multi-MB INSERTs stalled the Peacekeeper's loop; nodes coming back from a stall called elections (293 terms in one load) and the higher term deposed the working Peacekeeper | **Pre-vote** (Raft thesis §9.6) in the core; statements parsed off the loop and executed in ~5 ms slices; the simulator now injects **stalls** (a node frozen 50–600 ms, its events queued) |
| Heartbeats resent everything in flight | Heartbeats continue from `next`; Appends capped by bytes; per-peer in-flight window (empty Appends only on heartbeats: the simulator found a reply↔Append loop otherwise) |
| fsyncs on the event loop (MANIFEST after every flush/compaction; Raft hard state) took seconds under compaction load | MANIFEST written by a background job with version numbers (newest wins, old tables deleted only after it is durable); hard state in two alternating slots, one `fdatasync`, torn slot falls back to the other |
| Every compaction rewrote the whole store; tables piled up (63) and the disk saturated | **Size-tiered** compaction of the newest run; delete markers kept unless the merge includes the oldest table; table output synced every 8 MB so other fsyncs do not wait behind GBs of dirty pages |
| A leader with a node down stepped down after a 150 ms loop stall (replies queued unread) | Quorum check skipped on the first tick after a stall (liveness rule; terms keep safety) |
| Memtable copied per scan page (0.4 s/page during a load) | Memtables walked in place; a flush never waits behind a compaction (own thread); new statements wait while a flush is behind (bounded memory) |
| `COUNT` of 2.8 M rows froze the loop for 1.6 s | Row counts run one 10 k-row page per loop turn at a fixed version |

Every loop turn over 50 ms is logged with what it was doing
(`nadb: slow loop turn`); in the final runs the worst was 58 ms.

## 2. What the reference application schema uses (measured 2026-12-26)

From `mysqldump --no-data` of 9 dev service databases (auth not reached):
143 tables, 2,831 columns.

| Feature | Count | Plan |
|---|---|---|
| Column types | int 664, varchar 450, float 381, datetime 275, char 246, decimal 210, tinyint 139, enum 114, json 108, timestamp 88, text 74, bigint 55, date, double, smallint, longtext, time, varbinary, mediumblob | All, stage 1 |
| Primary keys | 119 single, 24 composite, 0 tables without | Not required: a table without one gets a hidden row id |
| Secondary indexes / unique keys | 382 / 97 (4 descending) | Stage 1 |
| Foreign keys | 40 (25 ON DELETE CASCADE, 9 SET NULL, 4 RESTRICT, 27 ON UPDATE CASCADE) | Stage 1, enforced unless the connection turns the checks off (doc 10) |
| AUTO_INCREMENT | 46 | Stage 1, allocated by the Peacekeeper (§4) |
| DEFAULT CURRENT_TIMESTAMP / ON UPDATE | 133 / 52 | Stage 1, time from the log entry (§4) |
| Expression defaults `DEFAULT (...)` | 15 | Stage 1 (UUID() etc. made deterministic, §4) |
| Generated columns | 12 (STORED and VIRTUAL: arithmetic, `IN`, `coalesce`, `crc32`) | Stage 1 |
| Collations | utf8mb4_unicode_ci 478, utf8mb4_bin 89, utf8mb4_0900_ai_ci 69, utf8mb3_unicode_ci 18 | §5 |
| Views | 1 | Built |
| Triggers, procedures, functions, events, FULLTEXT, SPATIAL, partitions | 0 | Not needed by this schema. What comes when: [roadmap](ROADMAP.md#next) |

The dump file itself adds: `/*!40101 ... */` conditional comments, `SET`
statements, `LOCK TABLES` / `UNLOCK TABLES`, `ALTER TABLE ... DISABLE KEYS`,
multi-row `INSERT` statements. These are parsed and mostly ignored.

## 3. Rows on the storage engine (doc 07)

Every key starts with a table id, then an index id, so one table's rows and
each index are contiguous ranges:

```
row:            t{table:u32} i{0}       {pk columns, memcomparable}       → row value
secondary:      t{table:u32} i{idx:u16} {index columns, memcomparable}{pk} → (empty)
unique:         t{table:u32} i{idx:u16} {index columns, memcomparable}     → pk
catalog:        t{0}         ...                                           → table/column/index definitions
```

- **Memcomparable**: byte order equals SQL order, so the engine's sorted
  scans become index range scans. Integers big-endian with the sign bit
  flipped; floats with the usual bit flip; strings as **collation sort keys**
  (§5) escaped and terminated; NULL sorts first, as in MySQL.
- **Row value**: a version byte, then (column id, value) pairs, so adding a
  column does not rewrite rows (missing → the column's default).
- **Unique check** = one point read of the unique key. FK check = one point
  read of the parent's key (or a prefix scan of the child index for
  `ON DELETE`).

## 4. Who executes a statement: the Peacekeeper, row-based

Doc 04 decided "the log orders results, not work". So:

1. A write statement runs **on the Peacekeeper**, against its newest state:
   the engine at its applied index **plus** the row changes of entries it has
   proposed but not yet applied (an in-memory overlay).
2. It produces a **change batch**: puts and deletes of row and index keys,
   plus the statement's result (affected rows, last insert id, warnings).
3. The batch is one log entry, so a statement is atomic on every node.
   Replicas never parse SQL; they apply the batch.
4. A new Peacekeeper executes nothing until it has applied its whole log,
   so its starting state includes every earlier batch.

Non-deterministic things are decided once, on the Peacekeeper, and travel
in the batch: `NOW()` / `CURRENT_TIMESTAMP` (the entry's time), AUTO_INCREMENT
values, `UUID()`, `RAND()`. Every node therefore holds the same bytes.

Why not statement-based (replicate the SQL, run it everywhere)? MySQL moved
away from that for good reasons: different binary versions during a rolling
upgrade could compute different results. Row-based keeps replicas simple.

Transactions run side by side, with row locks and MySQL's isolation levels
(doc 10, "Transactions"); the changes of one become one batch at `COMMIT`.

## 5. Text comparison (collations)

Two thirds of the reference application's text columns compare case- and accent-insensitively.
`Bob@x.com` and `bob@x.com` are the same for `=` and for unique keys, and
every character sorts where MySQL puts it: nadb has the weights of the
collations it takes (`crates/nadb-sql/src/collate.rs`; which they are is in doc
10, "Collations"). An index holds a text in a form whose bytes are in the
collation's order. That order has a version, and data of another version is
refused (doc 11 section 7).

## 6. SQL

The first three points are the plan of the first stage; much more is built
since: doc 10.

- **DDL**: `CREATE TABLE` (MySQL syntax in full, unknown options kept as
  text), `DROP TABLE`, `CREATE INDEX`, `ALTER TABLE ADD COLUMN / ADD INDEX`.
  A schema change is a catalog batch through the log like any write.
- **DML**: `INSERT` (multi-row, `ON DUPLICATE KEY UPDATE`, `IGNORE`),
  `REPLACE`, `UPDATE` and `DELETE` with `WHERE`, `ORDER BY`, `LIMIT`.
- **Queries**: one table at first: `WHERE` with comparisons, `AND` / `OR` /
  `NOT`, `IN`, `BETWEEN`, `LIKE`, `IS NULL`; `ORDER BY`, `LIMIT` / `OFFSET`;
  `COUNT` / `SUM` / `MIN` / `MAX` / `AVG` with `GROUP BY`; JSON `->`/`->>`.
  Then joins (inner and left, nested-loop over indexes), which the reference application needs
  (doc 01 measured its queries).
- `ORDER BY ... LIMIT` on one table reads a key that is already in that
  order, forwards or backwards, and stops: the primary key, or an index
  whose leading columns are fixed by `=` and whose next columns are the
  ORDER BY columns (an index entry ends with the primary key), texts too, in
  the collation of the column. Not used with
  GROUP BY or DISTINCT. Otherwise every match is read, and only the
  best LIMIT + OFFSET rows (at most about twice that) are held.
  Of several such keys the one that finds fewer rows is walked. If a key in
  another order finds so few that they are read and sorted sooner, that is done.
- **`UPDATE` and `DELETE ... ORDER BY ... LIMIT n`** walk such a key too, and stop
  at the n-th row (`ordered_write`). What lies behind is not read, so it is not
  locked and in no conflict. Two sessions that take the first open job read the
  same row: the second waits or is done again, and takes the next. For rows that
  are equal by ORDER BY, which ones go is open, as in MySQL.
- **`<=>`** reads the keys that `=` reads, in the same types and collations. With
  a NULL it reads the entries that hold one, which in a unique key may be many.
  Between two tables (`a.x <=> b.y`) it finds the rows of the later one by a key
  in the order written, if no `=` ties them (then that one does); for a NULL of
  the earlier table the later one is read whole and held, as the NULLs may be
  most of it (EXPLAIN does not say so).
- **`IS NULL`** reads the entries that hold a NULL, alone, with other conditions
  and as an arm of an OR, if the column may hold one. NULLs that seem to be more
  than a twelfth of the key narrow nothing (`mostly_null`): then the plan is that
  of the other conditions. So `deleted_at IS NULL ORDER BY id LIMIT 10` walks the
  primary key where most rows are not deleted. The same goes for `<=> NULL`. A
  table with row policies is read for NULLs by no key: the store's numbers would
  tell of rows not to be seen.
- **A joined table with conditions of its own** (`y.a = x.b AND y.f = 0`) is looked
  up by its key for each row before it, and held only once those lookups have
  cost about a quarter of reading it (`Buffer::too_soon`). Asked at 2, 4, 8 ...
  rows, as how many will come is not known.
- **An OR about one column** (`nullor.rs`) gives a key its ranges, after the parts
  that an equality fixes. With `KEY (a, c)`, `a = 1 AND (c IS NULL OR c > 5)` reads
  two ranges: the NULLs, and from 5 on. The same goes for `<`, `=`, `IN`, `BETWEEN`
  and `LIKE 'x%'`, for more arms, and for a `NOT` around them. At most 64 ranges
  for one part of the key. If the OR is all that a key is asked for, the next
  point applies, unless there is another key to compare it with.
  In a time zone that changes its clocks a `TIMESTAMP` takes one range and the
  NULLs, no more.
- **A column that cannot be NULL**: `c IS NULL` is never true and `c IS NOT NULL`
  always. This is worked out before the key is chosen, also within `AND`, `OR`
  and `NOT`. So `c IS NULL OR c > 5` is the range `c > 5`, and `c IS NULL` alone
  reads nothing (EXPLAIN: `Impossible WHERE`; for a `DATE` or `DATETIME` the table
  is still read). It says nothing of the NULLs that a LEFT JOIN, a ROLLUP or a
  derived table adds: those are found as before. Every row read is still asked
  the whole condition.
  A strict write uses these two points only if no row can make a condition of the
  statement an error (`m > 'x'` of a number, a division): a row that must refuse
  the write is still read.
- **Two keys with the same equalities and one range each**: the block index in
  memory says how much of each key lies in its range, and the smaller part wins.
  Nothing is read for that. Ranges that lie within one block look the same: then
  the key defined first is taken.
- **OR by keys** (`anyof.rs`). If no one key serves the WHERE but one serves
  each arm of an OR (with what is ANDed to it), the arms are read by their
  keys: `a = 1 OR b = 2`, `a IN (..) OR s LIKE 'x%'`, a list of pairs,
  `(dev = 'A' AND ts < ..) OR (dev = 'B' AND ts < ..)`. Arms on the primary key
  become ranges of the table. Of other keys the primary keys found are put
  together, sorted, each once, and the rows read in the order of the table,
  so the answer and what a LIMIT keeps are those of the full read. In a time
  zone that changes its clocks, a `TIMESTAMP` in the key has a different order
  by the clock than as stored (UTC): the arms' ranges are then not put
  together, and the primary keys found are sorted and each taken once, by the
  clock, also for a primary key; a LIMIT without ORDER BY may then keep other
  rows than the full read, each still fitting the WHERE. The whole
  WHERE is checked on every row. An arm without a column (`? IS NULL OR
  a = ?`) is worked out first. The table is read as before if one arm has no
  key (`<>`, `IS NOT NULL`, a function of the column), beyond 2,000 arms or a
  bound on what planning costs (what is ANDed to the OR is worked out once for
  all arms, and a list of over 1,000 values narrows no key), if the
  keys found would take more than 16 MiB, or if they would find too much: over
  a twelfth of the table in a plain read, a quarter by the primary key, a
  third where what is read is locked or noted for COMMIT. A strict write
  does it only if every condition is `column op constant` (or `IN`,
  `BETWEEN`, `IS NULL`), so that a row that must refuse the write is still
  reached. `UPDATE` and `DELETE` lock the ranges of the arms and the rows
  found, not the table.
- **A cursor with OR**: `at < x OR (at = x AND id < y) ORDER BY at DESC, id DESC
  LIMIT 20`. All arms together bound `at`, so the key is walked from `x` and
  stops at the LIMIT (without an `=` before it only for a LIMIT + OFFSET up to
  1,000).
- A joined table is read by an OR for each row before it (`ON t.a = s.x OR
  t.b = s.y`) if it is longer than some 300 kB and no one key serves it. A
  first table of at most 200 rows is then not turned round.
- A WHERE no key can narrow reads every row, but copies few: conditions of
  the form `column op constant` (also `IN`, `BETWEEN`, `IS [NOT] NULL`) are
  tested on the stored bytes, up to the first condition that is anything
  else, and only the columns the statement uses are decoded. A long
  read is split over several threads, each unpacking and testing stretches
  of the table; the rows that pass come back in key order to the one thread
  that does the rest (sorting, joining). Helper threads are
  at most the CPUs less one, all reads together; with none free a read runs
  on its own thread alone. Finished parts waiting for that thread are at most three
  per helper, each about 1 MiB or one row if a row is larger, so rows of
  megabytes can hold that much more memory than the budget counts. In a
  transaction the rows are read in pages by one thread,
  and COMMIT checks them again.
- **Indexed group minima and maxima.** For `SELECT device, MAX(ts) FROM
  readings GROUP BY device ORDER BY device`, an index on `(device, ts)`
  lets the reader seek to each group's endpoints and skip its interior.
  This works with `MIN`, `MAX` or both on the same column, immediately
  after the group columns in the key. NULLs are skipped unless all values
  in the group are NULL. Complete integer secondary keys supply the values
  directly. Decimal and date keys may need the corresponding table rows.
  A secondary index requires all group columns in `ORDER BY` to preserve
  first-seen order for ties. A matching primary key already has that order.
  Filters, HAVING, joins, ungrouped output columns, floats and text use
  ordinary grouping. A periodic sample can switch back to scanning when
  groups are small.
- **Group keys.** Each part starts with a type and the byte length of
  its text. Integer digits and lengths go straight from a stack buffer
  into the key. Grouping reuses that key buffer across rows. The decimal
  text of an integer is exact even above 2⁵³, and equal numbers such as
  `1`, `1.00` and `1e0` still have the same key.
- **Grouping on several threads.** `GROUP BY` and aggregates over a long
  range of one table's rows are computed by several threads, each taking
  the next stretch of the table when done with one, and put together at the
  end. A group keeps the place of its first row, so groups, their first
  rows and equal MIN/MAX values come out as one thread gives them. Sums of
  floating-point numbers are kept exactly and rounded once, so they do not
  depend on how the rows were shared out, nor on the node. (MySQL adds in
  row order; its last digits can differ from these.) Not for joins, reads
  inside a transaction, `GROUP_CONCAT`, `SUM/AVG(DISTINCT)`, subqueries or
  reads through an index. If anything fails, it is done again by one thread.
  Over 2.55 M rows of 39 columns, 3 of 4 CPUs: `GROUP BY` with an average
  2.6 s → 0.56 s, a filtered count 0.6 → 0.3 s, a plain count 0.3 → 0.08 s.
- **Short of threads.** If a thread cannot be started (a process or
  address-space limit; each reserves 32 MB of address space for deep
  statements), the statement is refused as `busy` (1040, safe to retry), a
  new connection gets "Too many connections", and helpers of a scan or an
  INSERT are done without. The node stays up. Tested with 24 clients on a
  cluster limited to 95 and 135 threads: no wrong answer, no acknowledged
  write lost; before, the Peacekeeper's process ended.
- **CPU budget.** Long queries, their helpers included, run on at most the
  CPUs less one at any moment. A query asks for a slot after reading
  512 rows, all its reads together, so lookups never queue; slots go round in order every few thousand rows and
  are never held while waiting for another thread, nor, since 0.1.4, for the
  disk. (4 CPUs, 12 full scans at once: 3.98 cores
  before, 2.74 after; one-row reads beside them p95 6.2 → 3.7 ms, writes
  7.3 → 5.4 ms; the scans take 1.5 times as long.) Not covered: what an
  UPDATE or DELETE reads on the event loop (one that needs a block from the
  disk goes on on a thread), and work before the 512th row.
- **How a join is done** (`join.rs`). Nested loops in the written order are
  the base: every other way must give the same rows, and gives up in favour
  of nested loops when it does not fit, runs out of memory or fails.
  - The key a table is looked up by is worked out once per statement, not once
    per row; a whole unique key is one point read. Rows found by a key are
    kept (up to 1/16 of the result pool, given up if keys seldom repeat), so
    many readings of few devices read each device once.
  - A table no key serves is read once into memory and looked up there by the
    joined columns (a hash join). Its rows are lent to the joined row, not
    copied.
  - A long table that a key has given over 2,000 rows of is held as above from
    then on, if it has no more than six times as many rows to hold: each row
    found by an index is a read of its own. (Not in a transaction; with a
    LIMIT only where the order of the rows stays the same.)
  - *Little to read first.* If the first table has no key to narrow it and
    another inner-joined one has (`FROM child JOIN parent ... WHERE
    parent.id = 7`), that one goes first, if indexes or equalities lead back from it. So does
    the first table itself if the written order multiplies tables that no equality
    ties to those before them (then given up after 1,000,000 rows). If
    `ORDER BY ... LIMIT` is by columns of one table and a key has that order,
    the table is read in it until the LIMIT is met. Both are given up after
    10,000 rows (3,333 for a range, up to 100,000 for a large LIMIT).
  - *Several threads.* The rows of one long table are shared out over the
    scan threads (same CPU budget); all other tables are held in memory, each
    at most a quarter of the result pool, and small next to the long one. The
    long table is the one with many rows per match, wherever it is written;
    of two tables also the LEFT JOINed one. With an index on it, a sample
    tells how many rows would be looked up: fewer than 3,000, or fewer than
    one in 32 of the table, are looked up. Not in a transaction (it would
    note, and lock, rows the statement does not need), not with subqueries,
    `RAND()`, `UUID()`, DISTINCT or a locking read; grouped only with the
    aggregates that grouping on several threads takes.
  - *Same answer each time.* Without `LIMIT` the row order is open. With it,
    threads are used only where each row's place in the nested loops is
    known, and rows are put in that order, so ties at the LIMIT do not depend
    on the threads or on what is still in the memtable.
  - A LEFT JOIN whose NULLs the WHERE, or a later inner join, refuses
    (`WHERE joined.x = 1`) is done as an inner join. Inner joins in brackets
    lose the brackets. `a JOIN b RIGHT JOIN c` is `c LEFT JOIN (a JOIN b)`: in
    the brackets the table goes first that the ON ties to c.
  - RAND() and UUID() have a value for each row: such a condition is no key,
    and a join with one keeps to nested loops.
  - A WITH query named twice is one held result; threads only read it.
  - In a write, where a division by zero is an error, a join that divides (or
    takes a logarithm) keeps to nested loops too, so the error comes only for
    rows they meet.
- **Joins in brackets** (`a LEFT JOIN (b JOIN c ON ...) ON ...`) join as one:
  when no combination of the group matches, all its tables are NULL. Checked
  against MySQL with random join trees (`compare.js`, parts `joins`, `jointypes` and `nesting`), no difference.
- **Nesting limits.** Parsing and running a statement recurse, and a stack
  that overflows ends the process, so depth is bounded: 200 levels of
  brackets, functions, subqueries and prefix operators (a subquery in
  brackets counts for two), and 2,000 operators in one unbracketed row such
  as `1+1+1...`. Past either is error 1436. Lists of `AND`, `OR` or `XOR`
  have no limit: they are kept as a balanced tree. A FROM has at most 61
  tables (1116, as MySQL). Threads have 32 MiB stacks to hold this.
- Column names are checked before anything is read. `LIMIT 0` then reads
  nothing, unless a clause has a function or a subquery (they run, as they
  may be errors) or the FROM has a derived table (it is still built).
- **Planner** (simple, honest): primary-key or index point/range when the
  `WHERE` allows it, one for each arm of an OR (see "OR by keys"), otherwise a
  full scan. `EXPLAIN` tells which (doc 10). Of several keys that fit, a whole
  unique one comes first. For the others (since 0.1.4) the block index in memory says
  roughly what share of each key would be read; a share of a secondary key counts twelve
  times, as its rows are looked up one by one, and the smallest is taken. Reads and writes
  reckon the same. Without an estimate a fixed rule decides: the most columns with `=`, then
  a range. An index hint goes before all of it. nadb keeps no statistics.
- **Access**: `nadb sql` (native protocol) for loading and tests first;
  the MySQL wire protocol (doc 10), so the `mysql` client, mysqldump replay and
  the reference application services' drivers connect unchanged. Grants and policies (doc 06)
  plug into the same executor.

## 7. Bulk load

A mysqldump `INSERT` holds many rows (typically ~1 MB of SQL). Each becomes
one change batch = one log entry, so the dump replays at the speed of the
log plus row encoding. Indexes are written in the same batch as their rows.
mysqldump's `SET FOREIGN_KEY_CHECKS=0` is followed; rows without their parent
are counted at the end ("Rows without their parent" below).

What a dump holds beside tables, views and rows is told of, by name, and the
exit code is 1: functions and events (`DELIMITER` is
followed, nothing inside them is run), tables with partitions, spatial types or
full-text keys. A table's `TABLESPACE` is left out without a word: it says only
where MySQL keeps its file. The dump must be in UTF-8, as mysqldump 8 writes it;
one with `SET NAMES latin1` stops at the first character that is not ASCII.
A file in UTF-16 (`>` in PowerShell writes that) is refused by its name.

**Triggers** are made when every row is in, in the order of the file, so none runs for
the rows of the dump: what it did is in them already. Each is read back and compared: table, time,
event, body, definer, `sql_mode` and order. The body is kept in the file's own words, also where its
`sql_mode` reads `||` or `"` in another way (`ANSI`). A `DROP TRIGGER` after its `CREATE` takes it away, as in
MySQL. A trigger whose table in nadb is not the one of the dump is not made, and is an error. A
`collation_connection` other than nadb's (`utf8mb4_0900_ai_ci`) is told as a remark. One that nadb does not run yet
([doc 14](14-triggers.md)) is named with the reason, and the exit code is 1. A definer without an
account is told as a remark: until it is made, a write that sets the trigger off is refused (1449).
Rows that come after a trigger of their own table are an error, since MySQL would run it for them;
mysqldump writes them before it.

**Procedures** (`mysqldump --routines`) are made after that, each in the `sql_mode` it was written in, and read back. One that nadb does not run yet
([doc 20](20-procedures.md)) is named with the reason, and the exit code is 1. A definer without an account is a remark here too: a `CALL` is refused (1449) until it is made.

**What is run** is a short list: `CREATE TABLE`, `CREATE TRIGGER`, `CREATE PROCEDURE`, `INSERT` of values, `CREATE VIEW`,
and the `DROP` of a table, view, trigger or procedure that the same file makes again. Rows go only
into tables that the file makes; `--into-existing` lets them into others too, for
a dump taken with `--no-create-info`. Everything else is named and not run.

**Where the file is not understood the restore stops**, with exit code 1 and the
lines it did not read. It reads the file as the `mysql` client does (`DELIMITER`,
`\d`, `\g`, a mark of UTF-8 in front), and apart from that it looks at each
statement: one that can only be a piece of a routine (`END`, `DECLARE`, a
`BEGIN` without its `END`), two statements in one, or an end of the file within
a statement mean that something was cut, and what follows may be a routine's
inside. What was loaded before it stays.

**A `SET` is followed or refused** (`crates/nadb/src/dumpset.rs`), beginning with what a
connection to MySQL 8 has by default: `sql_mode` in all its forms, with
`NO_BACKSLASH_ESCAPES` and `ANSI_QUOTES` also for where a text ends;
`foreign_key_checks`; the character sets; the values kept in `@OLD_...`. A mode
nadb is not able to be in, and a `time_zone` other than UTC, stop the restore at
the next statement that would be run (mysqldump writes `+00:00`; without any,
nadb takes the times of `TIMESTAMP` columns as UTC, as a MySQL whose session is at UTC does, and
the report has a remark that names the tables: a dump made with `--skip-tz-utc` on
a server in another zone is off by that much). A few settings that change neither how a file is read nor what is stored
are passed over, each with its reason in the code; `unique_checks` is one: a duplicate is
refused in any case, by MySQL 8 too. Any other `SET` stops the restore by its name.

**Transactions are followed too**: with `SET autocommit=0` or `BEGIN`, rows that the
file does not commit before it ends, or that it takes back with `ROLLBACK`, are ones MySQL
would not keep. nadb loads every statement as it comes, so they are in, and the
report says so with their lines and tables, exit code 1. A dump cut off in the
middle looks like that. One cut off between two statements that lacks
mysqldump's last line (`-- Dump completed`) gets a remark.

**The old table goes only when the new one is there**: a `DROP` is run together
with the `CREATE` of that name that follows, as one change of the catalog. If the new table is
refused, for whatever reason, the old one stays with its rows and the report says
so. (With MySQL's client it is gone.) The same for a view. mysqldump makes a stand-in for
each view first: that one replaces the old view, and stays if the real one is refused, which
the report tells by the view's name.
Once the new table is there the old rows are gone, also if rows of the file are refused after
that: keep a backup. A table with row security or policies (doc 06) is not replaced: a dump holds
neither, and the new table would be open to every account with a grant. The restore names it,
leaves it as it is and ends with 1; drop the table yourself, or take its row security off first. (`nadb
backup restore` keeps both.)

**Rows without their parent**: mysqldump switches the foreign key checks off, and
MySQL then loads such rows without a word. So does nadb, but it counts them at
the end, for each key, and the rows that break a `CHECK ... NOT ENFORCED`: a
remark in the report, no failure. (An enforced `CHECK` refuses its row.)
A dump of several databases goes into the one of `--db`, and that is told too.

## 8a. Content checksum (restore verification)

Tried with dumps of mysqldump 8.0.46. One small database each from MySQL 5.6, 5.7 and 8.4 loaded through the `mysql` client too, MariaDB 11.8 did not (its collation `utf8mb4_uca1400_ai_ci`); larger dumps of 5.7 and MariaDB are **untried**: what is
known of their SETs is followed, and one that nadb does not know stops the restore.

"Identical" in the report means that nadb holds the rows of the file as nadb read
it. The MySQL server the file came from is not asked: a text that nadb read
otherwise than MySQL would not show here.

Equal row counts do not show the data is right. `nadb restore` therefore
also checksums every table's content on both sides:

- **Dump side**: each INSERT row is hashed from the literals as the dump
  wrote them, before any column coercion, so a coercion that changes a value
  shows up. Only the columns the INSERT names are covered (mysqldump leaves
  generated columns out of its column list; nadb computes them).
- **nadb side**: `CHECKSUM db.table col1,col2,...` on the client port reads
  the stored rows on its own thread over a frozen store view (like `COUNT`)
  and hashes the same columns.
- Both use `nadb_sql::canon`: per row, FNV-1a over canonical value bytes;
  per table, the row count and the wrapping 64-bit sum of the splitmix64-mixed
  row hashes (independent of row order). Canonical bytes by column kind:
  integers, BIT and YEAR by integer value; DECIMAL by its exact text (dumps
  print the column scale); FLOAT/DOUBLE by the bits of the number (FLOAT at
  single precision; their text forms are not comparable); text, JSON, dates
  and times by exact text; binary by bytes; NULL as its own tag.
- On a difference the report names the columns that differ (a sum per
  column is kept on the dump side and asked of nadb one column at a time).
- A table's content counts as **not comparable, and fails parity**, when
  the dump uses REPLACE / INSERT IGNORE / ON DUPLICATE KEY (rows may
  overwrite each other), different column lists, non-literal values, or
  binary data written as text that is not UTF-8 (dump with `--hex-blob`;
  without it such bytes are lost when the dump is read).

The checksum found its first bug while being built: DOUBLE values dumped
with 17 significant digits were converted through a rounded integer and
could be stored 1 ulp off (`123456789.12345679`); conversion now goes
through the decimal text.

## 8. Tests

- Step A as a test: every `CREATE TABLE` in the measured schema parses, and
  `SHOW CREATE TABLE` from nadb round-trips to the same definition.
- Encoding: property tests that memcomparable byte order equals value
  order, for every type and collation.
- **Differential testing against MySQL 8** (SQLancer style): random rows and
  random queries on both, results compared; every difference is a bug or a
  documented incompatibility.
- Cluster: load the dev dump, kill the Peacekeeper mid-load, finish; row
  counts and content checksums (§8a) equal the dump's.
- `canon` unit tests: an honest restore (literal → coercion → row encoding
  → decode) gives the dump's sum for every column kind, including negatives,
  trailing-zero decimals, 17-digit doubles, FLOAT, zero dates, fractional
  seconds, UTF-8, hex blobs and NULL; one changed, missing or extra row
  changes the sum; row order does not.

## 9. Decisions for the owner

- (decided 2026-12-26) Parity of function, not MySQL compatibility.

- **Step D data**: the prod backup holds customer data. Options: load it on
  the owner's own test hardware, or only dev data until nadb is further along.
- the reference application services keep MySQL in production throughout; nadb runs beside it.
