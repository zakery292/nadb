# 14. Triggers

Status: built, new in 0.1.6. **0.1.5 has no triggers**: it knows the right `TRIGGER` and refuses `CREATE TRIGGER`.

What is said of MySQL here was tried on 9.7.4 on 31 December 2026, unless it says "not tried".

**To use them** nothing has to be switched on, but every node with data has to run 0.1.6 and be up when a trigger is made (section 5). An example:

```sql
CREATE TABLE orders (id INT PRIMARY KEY, qty INT, changed DATETIME(6));
CREATE TRIGGER orders_bi BEFORE INSERT ON orders FOR EACH ROW SET NEW.changed = NOW(6);

DELIMITER //
CREATE TRIGGER orders_bu BEFORE UPDATE ON orders FOR EACH ROW
BEGIN
  IF NEW.qty < 0 THEN
    SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'qty must not be negative';
  END IF;
END//
DELIMITER ;
```

`DELIMITER` is a word of the `mysql` client; a driver sends the statement as it is, without it. Procedures have [their own page](20-procedures.md).

## 1. What is in

```sql
CREATE [DEFINER = account] TRIGGER [IF NOT EXISTS] [db.]name
  {BEFORE | AFTER} {INSERT | UPDATE | DELETE} ON table FOR EACH ROW
  [{FOLLOWS | PRECEDES} other] body
DROP TRIGGER [IF EXISTS] [db.]name
```

The body is one statement, or `BEGIN ... END` with any number of these, nested or not:

| Statement | Remark |
|---|---|
| `SET NEW.col = ...`, `SET var = ...` | `NEW` in BEFORE INSERT and BEFORE UPDATE only |
| `DECLARE var type [CHARACTER SET ...] [COLLATE ...] [DEFAULT ...]` | at the start of its block |
| `IF ... ELSEIF ... ELSE ... END IF` | |
| `SIGNAL SQLSTATE '...' SET MESSAGE_TEXT = ..., MYSQL_ERRNO = ...` | the text and number reach the client |
| `INSERT`, `REPLACE`, `UPDATE`, `DELETE` | all forms nadb runs, on other tables (section 3) |
| `SELECT ... INTO var, ...` | no row: the variables stay as they are; several rows: 1172 |

`OLD.col` and `NEW.col` can stand wherever a value can, in subqueries too.

**Refused at `CREATE TRIGGER`, with the statement named, never skipped:** `CALL`, loops, `CASE` as a statement, cursors,
`DECLARE ... HANDLER` and `CONDITION`, `RESIGNAL`, `PREPARE`, reading or setting `@variables`, `ROW_COUNT()`, named locks and
`SLEEP`, temporary tables. What MySQL refuses too, with its numbers: `COMMIT` and all DDL (1422), a `SELECT` that would send rows to the
client (1415), `NEW` or `OLD` where there is none (1363), setting them where that has no effect (1362), an unknown column
(1054), a trigger on a view (1347) or a temporary table (1361), a name that is taken (1359). A label (`name: BEGIN`), which MySQL takes, is refused too (1235).

A table that the body names and that does not exist is an error at the write (1146), as in MySQL.

`@variables` live on the node that the client is connected to, not on the Peacekeeper. Leaving them out also means that a body
has no effect outside its transaction, which section 2 rests on.

## 2. How it runs

**On the Peacekeeper, inside the statement.** The body reads through the statement's own changes and adds its own to the same
batch. That batch is one log entry, or part of its transaction's. The other nodes get rows and never run a body (doc 02).
`NOW()`, `UUID()`, `RAND()` and ids are therefore worked out once.

For each row:

1. The values are put together: defaults, and for an UPDATE the new values.
2. BEFORE triggers run, in their order. `NEW` can be changed.
3. Generated columns, `NOT NULL`, `CHECK`, row policies and foreign keys are worked out or checked on what the triggers left.
4. The row is written, with its indexes and cascades.
5. AFTER triggers run.

So a BEFORE trigger can mend a NULL in a `NOT NULL` column. What no trigger set
is then as without triggers: an error in strict mode, and with `IGNORE` or without strict mode the type's own value and a warning. If a trigger itself
sets it to NULL that is error 1048 in every mode. In BEFORE INSERT an id that is not made yet reads as 0, and a
generated column as its value from the row as sent.

| Case | What happens (as MySQL) |
|---|---|
| Error in a body | The whole statement is undone, all rows and all that the triggers wrote. An open transaction stays open. |
| `INSERT IGNORE` and the like | It does not cover the body: an error there, `SIGNAL` too, still undoes the statement. A row passed over as a duplicate has run its BEFORE triggers, and what they wrote stays. |
| `ON DUPLICATE KEY UPDATE` | BEFORE INSERT always. Then AFTER INSERT for a new row, or BEFORE and AFTER UPDATE for one that was there. |
| `REPLACE` | BEFORE INSERT, then BEFORE and AFTER DELETE for each row it removes, then AFTER INSERT. |
| `UPDATE` that changes nothing in a row | Its triggers run all the same. |
| `INSERT ... SELECT`, `UPDATE` and `DELETE` over several tables | For each row of each table written. |
| Foreign key cascades | No triggers for the rows a cascade changes. |
| `TRUNCATE`, `DROP`, the copy an `ALTER` makes | No triggers. |
| `LAST_INSERT_ID()`, rows affected | Of the statement only. Within a body `LAST_INSERT_ID()` is the body's own; none of it shows outside. |

**Where nadb differs from MySQL on purpose:**

- A NULL that a trigger sets in a `NOT NULL` column, under `INSERT IGNORE`: MySQL gives a warning and ends the statement there, and the rows behind it are lost
  without a word. nadb gives the error and writes nothing.
- An id that a failed statement had drawn: MySQL leaves a gap, nadb uses it again.
- `NEW.t > '9:00:00'` with a `TIME` column: MySQL compares these as text in a trigger (and as times elsewhere), nadb always as times.
- A definer whose reads a row policy limits: the write is refused (1235). MySQL has no row policies.

**Who writes.** `USER()`, `CONNECTION_ID()` and `LAST_INSERT_ID()` in a body are those of the connection that writes, `CURRENT_USER()` is the definer.
A node sends these to the Peacekeeper only when they are asked for. If a body asks, by itself or in a view, and they were not sent, the write is turned back before
anything is written and sent once more with them; from then on that connection sends them with each write.

**A statement that runs anew.** If a lock is in its way, or a row it read has changed meanwhile, nadb throws the statement's batch away
and runs it from the start. The bodies run again with it. Nothing is left of the first run, since a body can only write to that batch.

**Locks.** They are taken from what the statement read and wrote (`rowlocks.rs`). That includes the bodies' reads and writes.

**The event loop.** It must not wait for a body. The common write is small: one row, whose trigger changes one other row by its primary key. A thread
for each of those would cost more than the work. So a write with triggers begins on the loop under the limits that a small `UPDATE` has
today: past 512 rows read, those of the bodies counted, or where it would wait for the disk, it is given up and run from its start on the write thread. An
`INSERT` of more than 16 rows into such a table goes to the thread at once. While a statement is there other writes wait, as they do for an
`UPDATE` that searches. The way for rows prepared in parallel (`prepare_insert`) is closed to tables with triggers.

## 3. Triggers that set off triggers

- A body's write runs the triggers of its table, and so on.
- **A body may not write to a table that the outer statement uses, for reading or writing: 1442.** It may read it, and
  sees the rows written so far. So no trigger can set itself off, directly or in a ring.
  What counts is what the statement names. A parent row that is only looked up for a foreign key is no use of its table: a new child whose trigger
  marks its parent is the main case.
- A chain is at most 16 deep, then the statement fails with an error. MySQL has no number for that; its limit is the thread's stack.
- All that one statement and its triggers write has to fit into one log entry. If not, the statement fails, as a large one does today.

## 4. Where it is kept

- One entry of the catalog for each trigger: name, table, time and event, place in the order, text of the body as written, definer,
  `sql_mode`, time of creation. The mode counts when the body runs, whatever the writer's own is (as MySQL).
  The text is the client's own, also in `ANSI` and the like: such a statement is sent on as nadb reads it, with each word that was changed
  behind it in a comment (`ansi.rs`), and the text is read by its mode again each time the catalog is loaded.
- It is parsed once, when the catalog is loaded, and kept beside the tables, by table (`Catalog.triggers`). Without triggers that is empty.
- `CREATE` and `DROP TRIGGER` are changes of the table: they wait for transactions that wrote to it, as `ALTER` does. A
  transaction that used the table before the change does not commit (1213), as after an `ALTER`.
- `DROP TABLE` and `DROP DATABASE` take the triggers along. `RENAME TABLE` keeps them; into another database it is refused (1435).
- Dropping or renaming a column that a body uses is allowed. The next write that runs the body fails with 1054, as in MySQL.
- None can be made on a table of `nadb_system` (1465, as on MySQL's system tables).
- `SHOW TRIGGERS`, `SHOW CREATE TRIGGER` and `information_schema.TRIGGERS` show them. `SHOW TRIGGERS FROM` a database one has no right to is 1044, as in MySQL.
- A body may call [stored functions](21-functions.md) (0.1.8). They see what the body sees.
- MySQL asks for `SUPER` or `log_bin_trust_function_creators` to make a trigger while its binary log is on. nadb does not: its log holds rows.

**Rights.** The privilege `TRIGGER`, on a table, a database or all, for creating, dropping and seeing them. `ALL` includes it.
The body runs with the rights of its definer, who also needs `TRIGGER` on the table. To name another account as the definer takes
`CREATE USER`, as for a view. A definer that does not exist is a warning at `CREATE` and an error at every write (1449, as MySQL). A body
whose definer is under a row policy is refused at the write (1235).

**Dump and restore.** `mysqldump` from nadb writes the triggers, as from MySQL. `nadb restore` makes those of a dump after the rows of their
table, so they do not run for the rows of the dump. One that nadb refuses is named in the report and the exit code is 1.
`nadb backup` copies the catalog, so it has them; no body runs when it is put back. `nadb check` runs
them instead of calling every write to their tables "different".

## 5. Upgrade, and going back

The danger is a node that knows no triggers, leads, and writes rows without running them. Two things stand against it.

**First: no trigger before every node with data can run it.** Each node says what it can do in its answers to the Peacekeeper (a feature bit,
`FEATURE_TRIGGERS`). `CREATE TRIGGER` is refused (1235) until the Peacekeeper has heard that from every other data node over its present link. So a data node that is
down also holds it up. There is no switch to go on without it. A witness does not count: it never leads. Triggers that are there go on.

- A Peacekeeper of 0.1.6 names the node it waits for: `no trigger can be made now: every data node must be up and run a version with triggers, and node 1 has not shown that`.
- While a node of 0.1.5 still leads, the refusal is shorter and names no node: `CREATE is not supported yet: nothing was done`.

**Second: an older node cannot read the catalog once there is a trigger.** Its entry has a version number that 0.1.5 and older do not know. They read the whole
catalog before they run any statement, fail on that entry, and end with an error instead of running the write. A node does this when it begins to lead, at the latest.

| Situation | What happens |
|---|---|
| Nodes of 0.1.5 or older and of 0.1.6 together, no trigger yet | All as before. `CREATE TRIGGER` is refused. |
| All on 0.1.6, a trigger made, then one node put back to an older version by hand | It follows as long as another leads. If it is elected it ends at once, and writes stop until a 0.1.6 leads. With two data nodes and a witness it cannot stand in for the other. Nothing is written without its trigger. |
| All put back to an older version | None can lead, so no statement runs. Go to 0.1.6 again, or drop all triggers **before** going back. |
| All triggers dropped, then back | Works: the entries are gone. |
| A backup with triggers, put back with an older version | Refused before anything is written. |

`nadb upgrade` needs nothing special: while it runs not all nodes are on 0.1.6, so there can be no trigger yet.

Tried on 31 December 2026 with the released 0.1.3, two data nodes and a witness, and a client that writes without a pause. As long as the newer node led, the older one
followed. The newer node killed and started again at once, seven times: writes stood still for 1.2 to 3.3 s, though the older one was elected and ended again and again. The newer node away for
20 s: 21.4 s. No confirmed row was missing.

That an account has everything at a level but `TRIGGER` is kept as a mark, `NO TRIGGER`, in its row of `grants`. A node of 0.1.3 that leads and rewrites
that row (a `GRANT` or `REVOKE` for the same account and level) drops the mark, and the account has `TRIGGER` there again: give and take such rights
when all nodes are on 0.1.6.

## 6. Cost

Whether a table has triggers is asked once for each statement, not for each row. On 31 December 2026 the executor alone, with and without this code, 60 times 1000 rows, mean of
16 starts: INSERT -0.9 %, UPDATE -0.1 %, DELETE +0.3 %, 1000 rows in one INSERT -0.2 %, each give or take about 1 %. Before the last changes to it, three starts on a busy
machine gave INSERT +5 %, UPDATE +4 %, DELETE 0 %. A comparison of two whole clusters, one without this code, is not in this document yet.

With triggers (one client, one node, measured while it was built), INSERTs of one row a second: 3,580 without a trigger, 2,950 with a `SET NEW`,
2,780 with one UPDATE of a parent row in the body, 1,200 when the client sends that UPDATE itself in a transaction. 10,000 rows in one INSERT: 42 ms without, 640 ms with
the trigger that marks the parent.

## 7. Tests

- **Beside MySQL 9.7.4**: a fixed list of triggers and writes, one for each line of the tables above, comparing rows, errors, row counts and ids
  (`compat/triggers.js`). It has to be the same, so it can fail a build. No made-up mass of queries.
- **Undone as a whole**: an error in the last of many rows, in a chain of three, inside a transaction with savepoints: nothing left.
- **Run anew**: writers that wait for each other's locks, with a trigger that counts. The count has to be the number of rows.
- **A Peacekeeper that dies** under writes with an audit trigger: each confirmed row has exactly one audit row, on every node.
- **Upgrade**: with the released 0.1.3: each line of the table in section 5. Also an older node that is elected, ends, and is started again each time by
  systemd: it must not keep a newer one from leading; how long writes stand still is told.
- **Change tracking**, on tables made up for it: a chain of four, 1,000 child rows of one parent in one INSERT, a parent deleted with its
  children by a cascade (no trigger), two writers to children of one parent. Beside MySQL: a child
  with a foreign key to the parent its trigger marks, `INSERT ... SELECT` from the parent, `UPDATE` of child and parent joined.
- **Under load**: 32 writers to children of 8 parents, beside the same work sent by the client, with the retries and the longest wait. The parent row is
  where they meet.
- **The loop**: a body that reads a large table while heartbeats and other reads go on.
- Each of these is seen to fail when the part it is for is taken out.

## 8. Where the code is

`crates/nadb-sql/src/trigger.rs` reads and checks, `triggers.rs` keeps and shows, `fire.rs` runs them. `crates/nadb/src/dumptrig.rs` is for the triggers of a dump.

## 9. Rules that may surprise

1. `@variables` in a body are refused, with the variable named.
2. A data node that is down holds up `CREATE TRIGGER` (section 5).
3. `nadb restore --into-existing` into a table with triggers is refused and names the table: MySQL's client would run them for each row, and rows and
   checksums would not match the dump.
4. Accounts from before 0.1.4 that hold `ALL` at a level get `TRIGGER` there, nobody else. What `SHOW GRANTS` says of them does not change.
   Who could give `ALL` before still can. If they do not hold `TRIGGER` themselves, what they give is without it. `GRANT TRIGGER` by its name still takes holding it. `REVOKE ALL` takes `TRIGGER` too, whoever says it.
5. A dump whose definer does not exist here: the account that restores becomes the definer, and the report says so for each trigger. **The body then
   has that account's rights, whoever writes to the table.** Where that is too much, make the account first, or make the trigger again with another definer.
6. A foreign key set off by a BEFORE UPDATE body may not change rows of the table that is being updated: 1442 (MySQL lets it through). The row is in
   hand then and would be written back over what the cascade did. The same for BEFORE INSERT with `ON DUPLICATE KEY UPDATE`, where MySQL often gives
   1452. Only when it really reaches a row at that write, not because a foreign key could. From all other triggers a cascade runs as in MySQL.
