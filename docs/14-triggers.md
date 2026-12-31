# 14. Triggers

Status: being built for 0.1.5, in the steps of section 8. Done: all five (1 and 2 are in 0.1.4: accounts can hold the right `TRIGGER`, and `CREATE TRIGGER` is refused there). Triggers run, and `nadb restore` makes those of a dump. Triggers only: no procedures, functions or events.

What is said of MySQL here was tried on 9.7.4 on 31 December 2026, unless it says "not tried".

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

**What comes first** is change tracking: an AFTER trigger on a child table marks the parent row as changed (`UUID()`, `NOW(6)`), a BEFORE UPDATE
trigger does so for its own row if a column really changed (`<=>`), and the parent may be looked up with `SELECT ... INTO`. The rest follows (section 8).

`OLD.col` and `NEW.col` can stand wherever a value can, in subqueries too.

**Refused at `CREATE TRIGGER`, with the statement named, never skipped:** `CALL`, loops, `CASE` as a statement, cursors,
`DECLARE ... HANDLER` and `CONDITION`, `RESIGNAL`, `PREPARE`, reading or setting `@variables`, `ROW_COUNT()`, named locks and
`SLEEP`, temporary tables. What MySQL refuses too, with its numbers: `COMMIT` and all DDL (1422), a `SELECT` that would send rows to the
client (1415), `NEW` or `OLD` where there is none (1363), setting them where that has no effect (1362), an unknown column
(1054), a trigger on a view (1347) or a temporary table (1361), a name that is taken (1359). A label (`name: BEGIN`) is a syntax error.

A table that the body names and that does not exist is an error at the write (1146), as in MySQL.

`@variables` live on the node that the client is connected to, not on the Peacekeeper. Leaving them out also means that a body
has no effect outside its transaction, which section 2 rests on. They come later if a real trigger needs them.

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

**Two traps in today's code**, each with a test of its own:

- The hidden id of a row in a table without a primary key is made of the statement's time, seed and row number. Two rows written by
  two runs of a body would get the same id, and the second would replace the first. Rows need one count for the whole statement.
- The state of the ids of an INSERT (`ctx.more`) belongs to the outer statement. It is put aside for a body and put back.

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
- `SHOW TRIGGERS FROM` a database one has no right to is 1044, as in MySQL (nadb gave an empty list before).
- `SHOW TRIGGERS`, `SHOW CREATE TRIGGER` and `information_schema.TRIGGERS` show them (the last is empty today).
- MySQL asks for `SUPER` or `log_bin_trust_function_creators` to make a trigger while its binary log is on. nadb does not: its log holds rows.

**Rights.** A new privilege `TRIGGER`, on a table, a database or all, for creating, dropping and seeing them. `ALL` includes it.
The body runs with the rights of its definer, who also needs `TRIGGER` on the table. To name another account as the definer takes
`CREATE USER`, as for a view. A definer that does not exist is a warning at `CREATE` and an error at every write (1449, as MySQL). The row policies that
count in the body would be the definer's: until that is built, a body whose definer has any is refused at the write.

**Dump and restore.** `mysqldump` from nadb writes the triggers, as from MySQL. `nadb restore` makes those of a dump after the rows of their
table, so they do not run for the rows of the dump. One that nadb refuses is named in the report and the exit code is 1, as for all of them today.
`nadb backup` copies the catalog, so it has them; no body runs when it is put back. `nadb check` runs
them instead of calling every write to their tables "different".

## 5. Upgrade, and going back

The danger is a node that knows no triggers, leads, and writes rows without running them. Two things stand against it.

**First: no trigger before every node with data can run it.** A node says so in the answers it already sends to the Peacekeeper:
one more feature bit in `AppendResp` (`FEATURE_TRIGGERS`), as the read lease has. 0.1.3 passes over bits it does not know. `CREATE TRIGGER` is refused while
the Peacekeeper has not had that bit from every other data node over its present link. The error names the nodes. A witness does not count: it never leads.
So a data node that is down also holds up `CREATE TRIGGER`. Existing triggers go on.

**0.1.4 counts as a version without triggers,** though it sends a bit for them already (49), because its code keeps triggers and runs none. 0.1.5 therefore has to ask
for a bit of its own and to write entries of another version, which 0.1.4 refuses as 0.1.3 does. Not tried yet with a 0.1.4.

**Second: an older node cannot read the catalog once there is a trigger.** Its entry stands among those of the views (`V`), under a name no view
can have and with a version number that 0.1.3 and before do not know. These versions load the whole catalog before they run any statement. They
fail on that entry, and the node ends with an error instead of running the write. A node does this when it begins to lead, at the latest.

**0.1.4 counts as a version without triggers.** It has the code that keeps them, closed, and says so with a bit of its own (49). 0.1.5 asks for
another bit (50) and writes entries of another version, so what is said here of 0.1.3 holds for 0.1.4 too. Tried on
31 December 2026 with nodes built from `main` before 0.1.4: `CREATE TRIGGER` refused while one of them was there; with a trigger made, one put back
followed, ended itself when it was elected, and wrote nothing.

**Tried on 31 December 2026** with the released 0.1.3 and an entry made in that way (by a program built only for this). Two data nodes and a witness:

- With the newer node leading, 0.1.3 follows, takes its rows, and passes statements of its clients on to the leader.
- When the newer node was stopped, 0.1.3 was elected and ended at once: `catalog entry for view ...: of another version`. Two writes sent
  to it were not carried out. When the newer node was back, it led and took writes.
- `nadb backup verify` and `restore` of 0.1.3 refuse a backup with such an entry; nothing is written.
- With the entry dropped, 0.1.3 runs as before.

**Tried again the same day** with the real code (a trial build that let triggers be made), 0.1.3 started again 2 s after each end, as systemd does, and
a client that writes without a pause:

- As long as the newer node led, 0.1.3 followed and never ended. The newer node restarted: writes stood still for 1.3 s. Killed and started again at
  once, seven times: 1.2 to 3.3 s. So the older one, elected and ending again and again, does not keep the newer one from leading.
- The newer node away for 20 s: writes stood still for 21.4 s, that is until it was back. No confirmed row was missing in any of these.
- `CREATE TRIGGER` with a node of 0.1.3 up, or with a node down: refused, and the error names the node. So is putting back a backup that holds a
  trigger; the same command runs through once all are up.

What follows from it:

| Situation | What happens |
|---|---|
| Nodes of 0.1.3 or 0.1.4 and of 0.1.5 together, no trigger yet | All as today. `CREATE TRIGGER` is refused. |
| All on 0.1.5, a trigger made, then one node put back to 0.1.3 by hand | It follows as long as another leads. If it is elected it ends at once, and writes stop until a 0.1.5 leads. With two data nodes and a witness it cannot stand in for the other. Nothing is written without its trigger. |
| All put back to 0.1.3 | None can lead, so no statement runs. Go to 0.1.5 again, or drop all triggers **before** going back. |
| All triggers dropped, then back to 0.1.3 | Works: the entries are gone. |
| A backup with triggers, put back with 0.1.3 | Refused before anything is written. |

`nadb upgrade` needs no change: while it runs not all nodes are on 0.1.5, so there can be no trigger yet.

That an account has everything at a level but `TRIGGER` is kept as a mark, `NO TRIGGER`, in its row of `grants`. A node of 0.1.3 that leads and rewrites
that row (a `GRANT` or `REVOKE` for the same account and level) drops the mark, and the account has `TRIGGER` there again: give and take such rights
when all nodes are on 0.1.5.

## 6. Cost without triggers

The target is none that can be measured. The catalog gets one list that is empty. Whether it is empty is asked once for each statement,
not for each row, and no new thread, lock or read is added.

Measured in two ways, before each merge:

1. **The executor alone**: the version before and the new one in one program, in turn, 60 times 1000 rows by INSERT, UPDATE and DELETE, and the mean
   of 16 starts of it. One start says nothing: the same program was 5 % faster in one and 6 % slower in the next. The old version beside a
   copy of itself shows what is chance: up to 2 %, once 3.6 %. (Counting instructions was planned; the machines we have do not allow it.)
   Step 2: INSERT -0.9 %, UPDATE -0.1 %, DELETE +0.3 %, 1000 rows in one INSERT -0.2 %, each give or take about 1 %.
2. **A cluster of three**, both versions side by side: many small writes, and a load of large INSERTs. Only runs whose clusters started in the same
   mode are compared, since two starts of one version differ by more than what is looked for.

   Step 3, three starts on a busy machine: INSERT +5 %, UPDATE +4 %, DELETE 0 %, 1000 rows in one INSERT +2 %. For an INSERT that is 0.2 millionths of a
   second, of about 280 that the whole statement takes on one node. These were taken before the review; the cluster comparison is made before 0.1.5 goes out.

With triggers the cost is told and not promised. One client, one node, INSERTs of one row a second: 3,580 without a trigger, 2,950 with a `SET NEW`,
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

## 8. Built in steps

Each can be merged by itself. Until its step is there, a trigger is refused at `CREATE`, so none is ever kept that does not run.

1. ✅ **The language** (`crates/nadb-sql/src/trigger.rs`): parser and all checks at `CREATE`. A body with `;` and comments in it arrives whole when a driver sends it as one query. Nothing can be made yet.
2. ✅ **Kept and guarded** (`crates/nadb-sql/src/triggers.rs`): catalog entry, feature bit, rights, `SHOW`, `DROP`, rename. Still closed. The bit is part of the consensus messages, so
   the simulator's seeds and `scripts/mutants.sh` run.
3. ✅ **Change tracking** (`crates/nadb-sql/src/fire.rs`): BEFORE and AFTER for every kind of write, `SET NEW`, `IF`, `DECLARE`, `SELECT ... INTO`, `UPDATE` of another
   table, several triggers for one time and event in the order they were made, chains, 1442, the way through the loop. `INSERT`, `REPLACE` and `DELETE` in a body run too.
4. ✅ **Restore, `mysqldump`, `nadb check`** (`crates/nadb/src/dumptrig.rs`, `scripts/dump-drill.sh`): a database with such triggers moves over whole ([doc 08](08-sql-and-restore.md)). `nadb restore` makes them after the rows and reads each back.
5. ✅ **The rest of the list**: `SIGNAL` (its text and number go through the server as a word of their own, so none of nadb's checks for an error text can meet it), `FOLLOWS` and `PRECEDES` (the triggers after it move one on).

## 9. Decided (31 December 2026)

1. `@variables` in a body are refused, with the variable named.
2. A data node that is down holds up `CREATE TRIGGER`. There is no switch to go on without it.
3. `nadb restore --into-existing` into a table with triggers is refused and names the table: MySQL's client would run them for each row, and rows and
   checksums would not match the dump.
4. Accounts from before 0.1.4 that hold `ALL` at a level get `TRIGGER` there, nobody else. What `SHOW GRANTS` says of them does not change.
   Who could give `ALL` before still can. If they do not hold `TRIGGER` themselves, what they give is without it, and it is not given by a later version
   either. `GRANT TRIGGER` by its name still takes holding it. `REVOKE ALL` takes `TRIGGER` too, whoever says it.
5. A dump whose definer does not exist here: the account that restores becomes the definer, and the report says so for each trigger. **The body then
   has that account's rights, whoever writes to the table.** Where that is too much, make the account first, or make the trigger again with another definer.
6. A foreign key set off by a BEFORE UPDATE body may not change rows of the table that is being updated: 1442 (MySQL lets it through). The row is in
   hand then and would be written back over what the cascade did. The same for BEFORE INSERT with `ON DUPLICATE KEY UPDATE`, where MySQL often gives
   1452. Only when it really reaches a row at that write, not because a foreign key could. From all other triggers a cascade runs as in MySQL.
