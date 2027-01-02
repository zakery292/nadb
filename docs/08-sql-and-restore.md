# 08 — Tables, SQL and restore

## 1. Which interface to use

This describes 0.1.7. For a MySQL client, use the
[MySQL port](10-mysql-protocol.md). It greets clients as `9.7.4-nadb`.
Check the [known differences](known-faults.md) before moving an application.

| Input | How nadb handles it |
|---|---|
| SQL from a client | The connection keeps the current database, transaction and session settings. |
| A local text file of rows | [LOAD DATA LOCAL INFILE](10-mysql-protocol.md#load-data-local-infile) takes the file from the client. It is off by default. The changes must fit one transaction. |
| A mysqldump file | `nadb restore` loads one target database and checks the result. Read sections 7 and 8 before loading. |
| A native backup | Use [nadb backup restore](11-backup.md) on an empty cluster. |

## 2. Databases and tables

`CREATE DATABASE` records the name and defaults even when there are no
tables. A database inherited from an older store can still be found through
its tables. `USE` and the initial database at login are checked. A missing
database gives 1049. See [Databases](10-mysql-protocol.md#databases) for
visibility, defaults and the effect of dropping the current database.

## 3. Rows on the storage engine

[The catalog](../crates/nadb-sql/src/catalog.rs) starts a key with a
four-byte table number and a two-byte index number, both big-endian.
Table zero holds metadata. For example, `T` followed by a name identifies
a table definition and `D` followed by a database name holds its defaults.

| Kind | Rest of the key | Value |
|---|---|---|
| Table row, index zero | Primary key | Encoded row |
| Ordinary secondary index | Indexed columns, then primary key | Empty |
| Unique index with no NULL in the key | Indexed columns | Primary key |
| Unique index with a NULL | Indexed columns, then primary key | Empty |

The last case lets several rows have a NULL in a unique key. An index's
number is its place in the CREATE TABLE. Once one was dropped the stored text
begins with the word `NADB_NUMBERED`, which older versions cannot read, and says
the numbers that are no longer the place (`KEY /*nadb:ix=3*/ ...`), so that no
entry has to move. An ALTER that writes such a table again gives it a new table
number and the indexes their places; the word goes.
[Row encoding](../crates/nadb-sql/src/value.rs) writes a version and the
count of non-NULL values. Each carries its column number, type tag and
value. [Full-text indexes](19-fulltext.md) have their own layout.

## 4. Who executes a write

The Peacekeeper orders writes. It can see proposed changes that have yet
to reach the local store through an [overlay](../crates/nadb/src/overlay.rs).
An explicit transaction keeps its changes private until commit. See
[concurrency](04-concurrency.md) for row locks and validation.

The log carries the resulting changes to rows and indexes. Replicas apply
those changes without evaluating the original statement again. That
includes values chosen by `AUTO_INCREMENT` and changes made by triggers.
The [write path](02-write-path.md) says when the client gets confirmation.
One transaction must fit a log entry. The current limit on the encoded
change is 63 MiB. The size of the input text alone cannot tell you whether
it will fit.

## 5. Text comparison

A text key uses the column's collation. Two different strings can have
the same key and collide in a unique index. See [the supported
collations](10-mysql-protocol.md#collations) and
[the weight lookup](../crates/nadb-sql/src/collate.rs).

## 6. SQL

### Planner

[EXPLAIN](10-mysql-protocol.md#explain) shows the access path.
[The planner](../crates/nadb-sql/src/query.rs) considers index hints,
equality on a complete unique key and ranges on a key's leading columns.
When it can estimate a range from the store's block index, it accounts for
the cost of fetching rows through a secondary key. Without an estimate
it can use the number of equality columns and the next range.

Since 0.1.7 a single-table SELECT can read a
[covering index](../crates/nadb-sql/src/query/cover.rs). The index must
supply every column used by the query, including its filters. The primary
key is available in the same entry. `EXPLAIN` shows `Using index`.
A prefix or collation weight cannot give the original string. For
floating-point zero the reader fetches the row to recover the sign.
Locking reads, readers that track rows for a commit, row policies and
transactions with pending changes keep the ordinary lookups.
In a `SERIALIZABLE` transaction, `EXPLAIN` plans the `SELECT` with the
same restrictions. Its planning lookups do not enter the set of reads
checked at `COMMIT`.

A key in `ORDER BY` order can stop at the limit, including on a backwards
walk. Equality can fix columns before the ordered part. A narrower range
and a sort can still cost less. Ordered updates and deletes can also stop
at the last row needed. Include a unique tie-breaker if the choice among
equal rows matters.

`<=>` can use an equality lookup, including for NULL. For `IS NULL` the
planner normally skips a key that appears to have more than one NULL in
twelve entries. Row policies restrict the use of estimates.

### OR by keys

[Conditions on one column](../crates/nadb-sql/src/nullor.rs) can give up
to 64 ranges on one part of a key. For instance, an equality on the first
part can precede a choice between NULL and a range on the second part.

[Different arms](../crates/nadb-sql/src/anyof.rs) can also use different
keys. The reader combines the candidates, removes duplicates and checks
the whole condition. It can fall back to a scan if an arm has no usable
key or the work costs too much. Limits include 2,000 arms and a 16 MiB
budget for collected keys. When one index covers all arms, the reader
can sort whole entries by primary key within that budget. If the
estimated cost in memory exceeds it, the reader collects only primary
keys and `EXPLAIN` omits `Using index`. The estimate is coarse. For a
buffered plan `EXPLAIN` also warns that the reader may need row lookups
if the entries do not fit. An ungrouped integer aggregate
can skip the sort when a test of integer intervals is the entire filter.
The intervals come from the expression. The reader still checks each
candidate even if the planner chose a wider range.
For an order-independent integer aggregate with integer filters, the
planner can use a covering range over up to a quarter of the index
even when the cost of fetching rows would have ruled it out.

A strict write needs additional checks before
it can skip a row that might raise an error.

### Joins and grouping

[Joins](../crates/nadb-sql/src/join.rs) can look up a key for each preceding
row or hold a table in memory and find matches there. A selective inner
table can go first. With `ORDER BY` and a limit, the executor can try a key
in order and give up after a bounded number of rows. That is the
`Tried first` count in `EXPLAIN`.

If the written order would multiply tables, or read a long one again for
each row, [another order](../crates/nadb-sql/src/query/order.rs) is worked
out. It uses the sizes the store knows, the keys, and up to 200 rows of
each table. It is taken if it should read less than half. It is given up
after four times the rows expected of it, or a quarter of those expected of
the written order if that is more; rows found in memory count too. Subqueries in `WHERE` are
asked last. With a `LIMIT` the rows are put back in the written order. This
is for a `SELECT` whose reads need not be recorded: not in a `SERIALIZABLE`
transaction, nor in one that has written, and not in `INSERT ... SELECT`.
Every join starts in the written order, and none of this is worked out before
it has read 10,000 rows. A join in a subquery runs for each row outside. After each look for another
order that was in vain, it goes twice as many runs without one.

`(a.x = b.x AND a.y = 1) OR (a.x = b.x AND b.z = 2)` is joined by
`a.x = b.x`, and each table is narrowed by
[its own part of the arms](../crates/nadb-sql/src/query/arms.rs). If a row
could raise a warning there, or there is a `LIKE` in it, the `OR` stays as it is.

A subquery tied to the row outside by `=` is answered
[from its table read once](../crates/nadb-sql/src/members.rs), or by an index.
Beside the `=` it may compare columns of the same type with `<>`, `<`, `<=`,
`>` or `>=`. If the rows do not fit in memory, `EXISTS` holds each key once,
and groups are made in 4 or 16 parts, each with a read of the table.

Some scans, joins and groups can share work across threads. A grouped
minimum or maximum can skip to group boundaries on a suitable key.
Floating-point sums use [an exact accumulator](../crates/nadb-sql/src/fsum.rs)
so the order of partial results does not change the last digits. MySQL
can round differently. See [streaming SELECT](17-streaming-select.md) for
what must finish before the first row goes out.

## 7. Bulk load

Keep a backup. **A restore can replace tables and leave earlier changes in
place if it fails.** Try it first on an isolated cluster. Run these commands
with the [connection settings](13-setup.md) for that cluster.

```sh
nadb restore DUMP.sql --db NAME
nadb restore DUMP.sql --db NAME --verify-only
```

The first command creates a normal target database if needed, even for
an empty dump. The second reads the dump and checks the target without
writing. Use `--into-existing` for a rows-only dump when the tables already
exist. Without table definitions the content check may be incomplete.

[The loader](../crates/nadb/src/restore.rs) sends rows to the database
named by `--db`. Source database markers do not switch the destination.
Multiple source databases cause an error in the report even if rows were
already loaded. Dump each separately. To replay database selection as SQL,
use the MySQL client instead.

- Write the dump in UTF-8. Use `--hex-blob` for binary values. Keep the
  UTC settings for `TIMESTAMP`. Without a time zone the loader assumes UTC.
- The [statement reader](../crates/nadb-sql/src/split.rs) follows delimiter
  changes. [Session settings](../crates/nadb/src/dumpset.rs) affect both
  quoting and how values are read. Check the line range in a stop report.
- A matching `DROP` and `CREATE` can replace a table together. A rejected
  definition leaves the old table in place. Once the new table is there,
  errors loading its rows do not bring the old rows back. The loader
  refuses to replace a table protected by [row security](06-access-control.md).
  A temporary stand-in for a view can remain if the final definition fails.
- The loader applies statements as it goes. If the file rolls rows back or
  ends before committing them, it reports the rows and fails. They remain
  in the target. An uncertain insert can only be retried safely when its
  rows supply a key that settles the outcome.
- Rows loaded with foreign key checks off can lack a parent. The report
  counts these and violations of unenforced checks as remarks. Enforced
  checks can refuse a row.
- The loader makes [stored functions](21-functions.md) where the dump has them,
  so that a later view can call them. It installs [triggers](14-triggers.md)
  after the rows and then [procedures](20-procedures.md). It reads them back. Rows following a
  trigger on their own table in the file are an error. A missing definer
  can cause error 1449 when the definition runs. Functions that
  nadb refuses (those that write) are named. [Events](22-events.md) are named and not made: they
  would change the rows that are compared.

## 8. Content checksum

A successful comparison means the stored rows agree with the dump **as
nadb read it**. It cannot detect every difference in interpretation from
the source server. Compare with the source separately when that matters.

[The checksum](../crates/nadb-sql/src/canon.rs) covers the columns named
by the inserts. The loader hashes literal values before column conversion
and compares them with the stored values. It combines the row count with
a wrapping 64-bit sum of mixed row hashes. Row order does not matter.
Integers use their value, floating-point numbers their bits at the column's
precision, decimals their text and binary columns their bytes. NULL has
its own tag. A mismatch can be narrowed to individual columns.

Different column lists, nonliteral input and inserts that can overwrite
rows can prevent comparison. Check the report and the exit status. A
failed parity check exits with code 1. See [the dump
drill](../scripts/dump-drill.sh) and [how to repeat the tests](18-repeat-the-tests.md).
