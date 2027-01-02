# Known faults of nadb

Everything we know to be wrong, with what to do about it. The newest release is 0.1.8; what it repairs is under [Fixed in 0.1.8](#fixed-in-018).
**If you run 0.1.7, everything under it is still wrong there.**
Faults of triggers, procedures, full-text search and `LOAD DATA LOCAL` concern 0.1.6 and newer: 0.1.5 does not have them.
Each repair has a test. The differences from MySQL with their proof are in [`receipts`](../compat/receipts).

- [Open: the cluster](#open-the-cluster)
- [Open: SQL and restore](#open-sql-and-restore)
- [Limits, and what to know when running it](#limits)
- [Upgrading](#upgrading)
- [Fixed in 0.1.8](#fixed-in-018)
- [Fixed in 0.1.7](#fixed-in-017)
- [Fixed in 0.1.6](#fixed-in-016)
- [Fixed in 0.1.5](#fixed-in-015)
- [Fixed in 0.1.4](#fixed-in-014)
- [Fixed in 0.1.3](#fixed-in-013)
- [Fixed in 0.1.2](#fixed-in-012)
- [Fixed in 0.1.1](#fixed-in-011)
- [Fixed in 0.1.0, but older versions have them](#fixed-in-010)

## Open: the cluster

- **A prepared `SELECT` of a table fails with 1205 on a connection to a witness,** also for one row. Nothing wrong is answered. Connect programs that
  prepare their statements (most drivers can) to a data node; the same statement sent as text works through a witness.
- With [concurrent 30 MiB inserts](16-read-lease.md#concurrent-30-mib-inserts) a small write waited up to 9.645 s on the current build. On 1 Gbit/s links the leader once stepped down and won again. Two 4 GiB leaders ran out of memory sending snapshots. [Merge memory and log retention](07-storage-engine.md#keeping-the-log-after-a-snapshot) are now bounded. A slow follower can still need more than one copy, and large concurrent statements still take memory.
- An unrelated write waited **1,238 ms** behind one 49 MB FULLTEXT UPDATE in a three-node trial on two CPUs. The leader kept log order while it prepared and published the changes. Smaller transactions shorten that wait.
- When a stopped transfer resumes on a new connection, the sender can send the same large entry several times. In the one-follower stall test the relay saw four complete copies after reconnect. The table checksums agreed.
- On a connection without [return heartbeats](16-read-lease.md#heartbeats-during-a-large-transfer), a heartbeat can wait behind the whole frame. Before this change the same UPDATE delayed it by 310 ms. Two of three runs changed leaders and returned error 1053 before confirmation. The write may have taken effect. With return heartbeats all ten runs kept their leader, but an unrelated write still waited up to 2,821 ms.
- **Some work on very many rows still runs on the main loop,** and others wait for it. Measured on two CPUs shared by three nodes: `ALTER TABLE ... ADD CONSTRAINT ... CHECK` reads the whole table there, 91 ms for 100,000 short rows, 122 ms with four indexes, 338 ms for 20,000 rows of 8 KB, and it grows with the table. `ROLLBACK TO SAVEPOINT` over 50,000 rows with four indexes took 109 ms, one INSERT of 40,000 such rows in a transaction 101 ms at its end. An `UPDATE` and a `DELETE` [no longer do](02-write-path.md#a-statement-that-changes-very-many-rows).
- **A write that makes several 100,000 FULLTEXT entries at once can hold the main loop up to about a second and set off an election** (three of the five
  below, two CPUs shared by three nodes, election 300 ms). Nothing is lost. Tables without a FULLTEXT index are not affected. The entries of one
  write are applied in one go; they are to be applied in pieces. Until then write long texts a few at a time. The longest that other writes waited,
  before the encoding went to a thread and now: 20 long texts inserted 459, 148 ms; 60 inserted 3,002, 517 ms; 60 changed 2,870, 1,283 ms; 20,000
  short messages inserted 803, 292 ms; 25,000 deleted 401, 467 ms (that DELETE itself takes 1.9 s instead of 1.15).
- **When two of three nodes fail at once and one of them has lost its files, the cluster waits and gives no answer,**
  also after all three run again. A write may have been confirmed by just those two, and no node can know. Nothing is
  thrown away: keep the directory of every node, and start each one with its own files if they are still there. Since 0.1.1 `nadb status` says
  the reason, and `nadb go-on` goes on without a node that will not come back with its files (docs/02, part 5).
- **To check: the leader stood still for 0.9 s once, and another node took over.** Version 0.1.3, 31 December 2026, while 20 GB were loaded over five
  connections. Nothing was lost. It worked all that time and waited neither for the disk nor for a processor; one of 141,000 turns of its main
  loop. The cause is not known. A slow turn will say in the log which part of it took the time (roadmap P12).
- **With more than three nodes, never let two be without their files at the same time.** Each waits to hear all the others first, so
  neither gets a copy. The others go on with every confirmed row, but with five nodes they stop at the next failure. We know no way out yet.
- **Stopping the Peacekeeper under load can interrupt writes for over a second.** SIGTERM can invite a
  successor without waiting for readers or probes. If a write is still pending it can fall back to an ordinary
  election. Even through a surviving node the client may lose the answer to a write that did reach the table.
  For planned stops use [`nadb hand-over`](16-read-lease.md#handing-over-the-lead) first and check `nadb status`.
- **Only if you set `--durability default`: two failures within moments can lose the last confirmed writes.** As nadb comes since 0.1.7 (`instant`) no such
  loss was seen in any simulation: every confirmed write is on the disks of a majority. At `default` with three data nodes: two crash after the confirmation
  and before their flush, and the third cannot be reached when they are back (33 writes of 11.3 million in 5,000 simulated runs of crashes and
  cuts; 193 of 12.6 million before 0.1.7). With two data nodes and a witness: one crashes in that moment and the Peacekeeper is cut off. While a node
  is down a write waits for the disks, and no such loss was seen. One more way was worked out and not seen: a node that is only behind takes the
  write seconds later and crashes too. See [the write path](02-write-path.md).
- **Several failures at once can leave the database standing still, although one node has all the data.** With three data nodes:
  one has lost its files, one has crashed and is back, one is healthy. The healthy one needs the vote of the second, the second
  waits for two healthy nodes, and the first waits for a Peacekeeper to copy from. Nothing is lost and no wrong answer is given,
  but nothing is answered either. Seen in the simulator (2 of 100 runs with crashes, power cuts and wiped disks together).
  The way out, only for a cluster that stands still. Tried with three nodes, five, and four with a witness, not needed with four data
  nodes and harmful there. One node lost its files while another was down: if those files still exist, start that
  node with them and do nothing else. If they are gone, start it with an empty directory. Be sure that this node had really stopped: `nadb status` says `DOWN` also of
  one that runs and is only slow or cut off, and if it still has its files, the `kill -9` below can lose confirmed `default` writes
  that only it has. Leave the node that `nadb status` calls
  `recovering` running. Check that the `follower` shows the same number under `buffer` and `on-disk`, stop that one with `kill -9` (a
  normal stop does not help) and start it again. In 10 of 10 tries the cluster went on within 2 s with every confirmed row.
  Confirmed `instant` writes are then all there; `default` writes of the last moment before the first crash can be missing if the
  `follower` was cut off or behind at that time.
  **Since 0.1.1** there is `nadb go-on` for the case that a node will not come back with its files. It first only shows
  what may be lost and gives a code that is good for exactly this state; see [the write path](02-write-path.md). Known limit: with five data
  nodes of which two came back empty at the same time, those two still wait for each other.
- **Under many faults at once writes stop.** With fewer than two healthy nodes nadb refuses rather
  than guesses. In our Jepsen runs of 0.1.0 that lasted up to 93 seconds. In that run the test had killed the only
  node with the newest rows and left it down for 92 of them; the other data node lacked confirmed rows, so it must not take over. The first
  write came 1.4 seconds after the node was started again. In other runs the wait was up to 23
  seconds although a restarted node with all sampled rows and the witness, or a second data node, were running and connected. A node that
  crashed waits to hear two others, as it cannot know whether it lost what it had confirmed from memory. Five such waits, rebuilt with
  live servers, are as long with the change that lets such a node vote for the one that led before it: in all five the third
  node was away, and writes went on about a second after it was back and connected (8 seconds in one case, where the network was cut again). So these waits last as long as the third node is away.
- **A gap in a check, not a fault seen:** `scripts/power-mutants.sh` plants "a start does not sync the names it read" in the
  store, and the power cut tests do not notice it (300 seeds, 31 December 2026). The sync itself is there.

Jepsen's tests are run by us; this is not a review by the Jepsen company. The records are kept for 90 days with each
[run](https://github.com/zakery292/nadb/actions/workflows/jepsen.yml).

## Open: SQL and restore

- **A join that is given up costs time.** If a look at some rows says that another order reads far less, and it does not, the join starts again as
  written. Measured in a debug-build example: about twice the time of the written order alone. In a subquery it is tried ever more seldom.
- **`MIN` and `MAX` of texts that are equal but for their case** (`Ab0`, `aB0`) may show either one after such a join. MySQL showed the first it met.
- **A query of WITH names, or views, that multiply each other can end a node for lack of memory,** also from a user who may only SELECT, and also when it is only
  prepared. Give the right to SELECT only to those you trust with the node. Found 1 January 2027, not limited yet.
- **A session variable in WHERE can be read as its default.** After `SET div_precision_increment = 7`, `SELECT 1 FROM DUAL WHERE @@div_precision_increment = 7` finds no row;
  `SELECT @@div_precision_increment` is right. Put the value in the program. Found 1 January 2027.
- **`ORDER BY -id` after a LEFT or RIGHT JOIN with `USING (id)` can give the wrong order** when the query also selects `-a.id` or `-b.id`: nadb sorts by that one,
  MySQL by the joined column. Write `ORDER BY -a.id` with the table you mean. Found 1 January 2027 by compare.js, in 0.1.5 too.
- `UPDATE t SET v = DATABASE()`, prepared, still writes the name of a database that was dropped after the prepare; MySQL writes NULL. `CONCAT(@a, @b)` beside a text can be refused with 1267 where MySQL answers.
  A date with a time as the parameter of `ADDTIME` or `TIMEDIFF` beside a TIME, and a number as that of `COALESCE(date, ?)`, give NULL, in MySQL a value.
- `/*!80000 a /*!80000 b */ */`, one executable comment within another, runs. MySQL refuses it (1064).
- MySQL 9.7.4 rejects nested executable comments (1064) when mysqldump wraps a trigger containing `/*!90704 … */` in `/*!50003 … */`. For MySQL, dump with `--skip-triggers` and run the triggers’ SHOW CREATE statements separately after loading the rows.

### Not a fault but a limitation: statements that nobody writes

Of 26,214 `DELETE`s that an AI made up to be difficult nadb answers 2,805 otherwise than MySQL, and in 1,408 it deletes a row that MySQL keeps. We
know of no program that sends one, other databases differ more, and to match MySQL in all of them is not a goal: [a page of their own](unusual-statements.md).

### Other differences

- On a busy machine the line `slow statement` of a slow `UPDATE` is sometimes missing from the log: in 2 of 60 runs of `crates/nadb/tests/slow.rs`, the same with 0.1.7.
- When a collation treats two spellings as equal, GROUP BY and MAX can return a different spelling from MySQL 9.7.4. The [range comparison](../compat/index-ranges.js) with seed 48172 shows this on 0.1.5 too.
  In runs with three differences, MAX chose another spelling at 1781 and 2271. GROUP BY at 5094 returned `Ä22` for `a22` with the same minimum and maximum IDs.
  In runs with nine differences these three were among them.
- A transaction that took over a `UNIQUE` value which another one gave up after its first read sees two rows with it. Until it ends, `information_schema` takes that key for an ordinary one:
  `STATISTICS.NON_UNIQUE` is 1, `COLUMNS.COLUMN_KEY` is `MUL`, and the key is missing in `TABLE_CONSTRAINTS` and `KEY_COLUMN_USAGE`. The key itself stays unique.
- [LOAD DATA LOCAL INFILE](10-mysql-protocol.md#load-data-local-infile) defaults to utf8mb4. Enclosure and escape characters must each fit one byte. Fixed widths use the column widths reported by nadb for supported types. Use separated fields for other types. The global switch uses the CREATE USER right. MySQL has a separate administration right.
- LOCAL runs ordinary inserts in groups within one transaction. Time functions and auto-increment allocation can reflect the groups. SHOW WARNINGS can put field-count warnings before conversion warnings and number rows within a group. A file that MySQL accepts may exceed nadb's current **63 MiB of encoded transaction writes** or its shared memory budget. An older leader checks entry size only at COMMIT.

- `COMPRESS` can choose different DEFLATE blocks from MySQL 9.7.4. Both
  servers read each other's output. Compare `UNCOMPRESS` results when moving
  data between them.

- **A strict `UPDATE` or `DELETE` can be refused (1292) because of a row that it does not concern.** In a subquery tied to the outer row
  (`WHERE x.g = t.g AND x.s > 1`, `s` a text), from the 16th outer row on nadb also tests the values of inner rows that belong to no outer row. If one
  of them is no number, the statement is refused where MySQL runs it, and nothing is changed; a `SELECT` gives its right rows with too many warnings.
  Also in 0.1.4 and 0.1.5. Way round: keep numbers in a number column, or leave such rows out earlier in the subquery (`AND x.g < 50 AND x.s > 1`).
- **A strict `UPDATE` or `DELETE` can pass over a text that does not fit, where MySQL refuses it (1292).** MySQL looks at a constant such as `'x'` beside a number
  before it reads a row, nadb at the first row that comes to it. With `s = 2 AND s IS NULL` on a text column with a key nadb reads only the NULLs, and no text
  is found that is no number. An `OR` never narrows such a write ([doc 08](08-sql-and-restore.md)).
- **`d IS NULL` does not find the date `0000-00-00`.** In MySQL it does if `d` is a `DATE` or `DATETIME` that is `NOT NULL` and the condition stands by itself
  or beside others with `AND` (not within an `OR`). Such dates exist only if `sql_mode` allows them. Write `d = '0000-00-00'`.
- **What a prepared statement works out from a parameter can be another text than in MySQL.** Of 1,980 pairs of an expression and a value (ten column
  types; `+ - * /`, `COALESCE`, `IF`, `CASE`, `LEAST`, `GREATEST` and others with one parameter, each answered and stored) 314 differ, before the
  repairs of 1 January 2027 485. What is left: beside a date sent as a date MySQL works with six digits after the point, nadb with a `DOUBLE`; a
  number after a date in the same statement is `2024-03-01 00:00:00.000000` where MySQL has `2024-03-01`; and beside a `TIME` column a statement that had
  a date and time before its table changed still makes one of `'1.50'`, or NULL.
  In a kept `JSON_ARRAY(?)`, a date text after a number can give just the year as a number. In a kept
  `IF(g = 1, ?, i)` a decimal sent as text can give the right values with a DOUBLE column type instead of DECIMAL(30).
  In a kept `TIMEDIFF(c, ?)`, with a TIME column, sending a datetime and then a time can give a
  difference where MySQL gives NULL. A text parameter in a nested CASE can also take the wrong WHEN arm.
- **Some texts for a number column are still read otherwise than by MySQL 9.7.4** ([random texts](../compat/number-texts-random.js)). `'0x1F'` is 31, where MySQL
  stops at the x. (A bound text `'0'` for a `BIT` is stored as 48 in MySQL too, it gives its bytes: bind a number.) `'5e'` for a whole number is refused or gives warning 1265 where MySQL takes 5, and a bound `'1e 7'` where it takes 10000000. A `YEAR` from a text with a sign, a fraction, an exponent
  or space around it can be another year. A bound `'-0.08'` for an `UNSIGNED` is 0 without error 1264. A number past 1e81 for a `DECIMAL` is refused with
  1264, not 1366. MySQL can give the same warning twice, nadb gives it once.
- **Rare comparisons with bound values that differ from MySQL 9.7.4:** `y <=> ?` on a `YEAR` with the text `'0'` finds 2000 and not
  the zero year; a Buffer beside an indexed `BIT` in `IN (?)` or `>=`, with the byte FF, or under `IGNORE INDEX`, finds another row or
  gives 1292; text with the byte FF beside a `BLOB` lacks warning 1292. 7 of 36,000 random ones.
- **Some bound numbers are still treated otherwise than by MySQL 9.7.4** ([every type of number into every type of column](../compat/number-binds.js)).
  Stored: -0 is 0; a DOUBLE too long for a short CHAR or BINARY is refused or cut where MySQL writes it shorter (`2e7`); a DECIMAL out of range for a
  `BIT` has error 1264, not 1406, and -1 is refused where MySQL fills a `BIT(64)`; a BIGINT UNSIGNED past 2^63 for a `TIME` is refused, not a second
  below zero. In WHERE: a number that is no date or time (300, 0.5, 1e20) finds no row and a strict UPDATE or DELETE refuses it, MySQL compares
  some of them; `d IN (?)` with the number 0 does not find the zero date (`d = ?` does); a FLOAT of 14 digits is no date; a `TIME` beside a number
  that is a date finds other rows, and a lax UPDATE finds a row for 1e20 beside a `TIME`.
  Beside a `YEAR`, `y > 1` is after 2001, with and without an index, where MySQL without one compares 1 itself and finds more;
  an integer past 32767 is compared as it is, where MySQL wraps it; `y <= '0'` can find other rows. Beside a `BIT`, the bytes of a BIT that a program
  has read before (a Buffer in mysql2) find their row by `b = ?` in a SELECT if an index begins with the column. Without one, and for `<>` and `IN`, MySQL
  reads them as the number 0 and so does nadb (a strict write is refused, 1292): use a number, or `b = b'1'`. A text `'1'` as the first value is
  the number 1 here, in MySQL by an index the bits of the character. A text that is a number below zero or past 2^64 is stored in a `BIT` with another code.
  The number of equal warnings can differ.
- **An `UPDATE` or `DELETE ... LIMIT` that finds its rows early does not look at a value it never needs:** with `... OR a < '2024-13-01'` on an `INT` column
  MySQL refuses the whole statement (1292) where nadb changes the rows that the other condition found.
- **A prepared comparison of a date with something that is none gives NULL where MySQL gives 0:** `SELECT d = ?` or `d < ?` with `6` or `''`, and
  `UPDATE ... SET o = (d = ?)` stores it. The same in 0.1.4.
- **When a date or time column was made a text column, a kept `h IN (?, ?)` or `NOT IN` compares texts at once,** as one prepared after the change does in
  both; in MySQL the kept one still compares times. So a kept `UPDATE` or `DELETE` can take other rows than in MySQL. The same in 0.1.4.
- **Turning one type into another can still be refused, and without strict mode store another value.** Of 45864 `UPDATE`s, `INSERT ... SELECT`s and
  `ALTER`s in strict mode, every type into every type, 12 stored something else than MySQL (719 before 1 January 2027; five of them are right since that count, the smallest `DOUBLE`s into a
  `DOUBLE(10,3)` are most of the others) and 695 were refused that MySQL takes (3,681). Without strict mode 238 (2,106) and 6,255 (9,765): most of the refused are
  `ALTER`s, which nadb does as in strict mode, and most of the others texts that are no date and time into a `DATETIME`. A value from `(SELECT ...)` in
  place of a column is still converted without its type: an `ENUM` or a `TIME` is refused there. All numbers: [compat/receipts/matrix.md](../compat/receipts/matrix.md).
- **Through a node that has lost its leader, a prepared statement answers late and with the wrong error.** After 3 seconds it says 1205, `this node does
  not have the last change to a table yet`, though the reason is that nobody leads. Nothing was done; send it again. Other statements say it rightly, with 1053.
- **While tables are created, altered or dropped without a pause, a prepared statement can be refused with error 1205.**
  `this node does not have the last change to a table yet; nothing was done, try again` is meant so: nothing was written, a
  transaction stays open, send the statement again. The node waits for the last change of any table, not only of its
  own. With up to 50 changes a second none of 97,000 statements was refused (on a node that follows the slowest 1 % took
  up to 101 ms); with about 400 a second most were, on that node. Load a schema first, then start the programs.
- **`nadb restore` can leave you without the old rows.** A file drops a table and makes it again. Once the new table is made the old rows are
  gone, also if the file's rows are refused after that or the import is broken off. Load into an empty database, or keep a backup. (If the
  new table itself is refused, the old one stays, since 0.1.1.) What a repair needs: the old table kept under another name until the file is through,
  then dropped or put back. The names of foreign keys, the triggers and the row policies would have to move with it in one entry of the log that all
  nodes know (a feature bit), and the disk needs room for both.
- **Differences from MySQL that an application can meet are listed with their proof** in [compat/receipts](../compat/receipts/README.md),
  beside the answers of MySQL 9.7.4. Rare ones are not listed one by one: dates with a day of zero, texts that are no date, comparisons
  of unlike types. In such statements a DELETE can remove rows that MySQL keeps ([how many, and examples](unusual-statements.md)).
- **A write is refused (1235) if it sets off a trigger whose definer is under a row policy.** Its body would have to see only the definer's
  rows, and that is not built. Make the trigger with a definer that no policy limits.
- **`WITH` in the body of a trigger is refused:** in `SET NEW.v = (WITH ...)` with 1105 when the trigger is made, in `WITH ... SELECT ... INTO` with 1235. Write it as a
  subquery in `FROM`.
- **While nodes of 0.1.3 or 0.1.4 are still there, their clients get another text with error 1105** when a trigger's body asks who writes (`USER()`,
  `CONNECTION_ID()`): "a trigger asks who writes, and that was not said". Nothing is written. It is gone when all nodes are upgraded.
- **A trigger's write is refused (1442) if a foreign key would carry it back to the row that is being updated:** a BEFORE UPDATE trigger of a child that
  deletes or renumbers its parent, with `ON DELETE CASCADE | SET NULL` or `ON UPDATE CASCADE`. MySQL takes it. Do it in an AFTER UPDATE trigger.
- **`SHOW TRIGGERS` and `information_schema.TRIGGERS` show a trigger's body as it was written.** MySQL shows `'it''s'` in it as `'it's'`, which is no
  SQL any more. `SHOW CREATE TRIGGER`, which mysqldump reads, is the same on both.
- **A `SIGNAL` text of more than 128 characters is cut, outside STRICT, without MySQL's warning 1647** in `SHOW WARNINGS`. The error itself is the same.
- **An upsert that a trigger brings back to the row as it was counts 1 row, in MySQL 2.** The row is the same.
- **A CALL is refused (1235) if the procedure runs as a definer who is under a row policy, or the session logged in with a token.** It is not settled whose
  policies count. Make the procedure with `SQL SECURITY INVOKER`, or with a definer that no policy limits. More that differs: [docs/20](20-procedures.md), section 6.
- **An `UNSIGNED` variable, parameter or `NEW.column` in the body of a trigger or procedure counts as a signed number.** `1 - 2` of two of them is -1, in
  MySQL error 1690. In a [stored function](21-functions.md) it is right. A column of a table in a statement of the body is right everywhere.
- **`CAST('25:00:01' AS TIME) + INTERVAL 1 SECOND` is NULL with a warning;** MySQL says `25:00:02`. Found on 2 January 2027. `ADDTIME` is right.
- **A subquery that gives one whole number, divided, has too many decimals:** `(SELECT 3) / 2` is `1.500000000`, in MySQL `1.5000`. The value is the same.
- **A stored function is refused (1235) if it reads a table whose row policies hold the account it runs as.** More that is refused or differs: [docs/21](21-functions.md), sections 1 and 4.
- **While a cluster is being upgraded, a client of a node of 0.1.5 or older gets error 1105** ("a trigger asks who writes, and that was not said")
  where a column's default or a view asks for `CONNECTION_ID()` or `USER()`, if a newer node leads. Nothing is written. Before it was 0 and `root@%`.
- **`CURRENT_USER()` in a view is the account that reads it.** In MySQL it is the view's definer, unless the view says `SQL SECURITY INVOKER`.
- **Random statements answered otherwise than by MySQL 9.7.4, sorted on 31 December 2026** (`compat/compare.js`, 28 parts, 644 differences
  that were in no list). In 427 nadb answers as MySQL 8.0.46 did and MySQL has changed since; in 158 both versions of MySQL agree against nadb;
  52 are between the two, and 7 come from the test. What changes data is mostly a statement that MySQL refuses and nadb carries out: a joined `UPDATE` that reads
  its own target in a subquery (1093 in MySQL), and in strict mode a condition that mixes dates and numbers in one `COALESCE`, `IF` or `CASE` (1292). What a program
  can notice of the changes in MySQL: it has no `MD5()` any more (nadb has), `YEAR()` is typed YEAR and not INT, a foreign key wants a unique parent key (6125),
  `INSTR` finds é for E by the collation, and some warnings have other numbers or words. None of it is repaired.
- **Digits of `FLOAT(7,3)` and the zeros of a `ZEROFILL` are lost on the way through a derived table,** `COALESCE` or `IF`, and `LIKE` does not see the
  zeros: there MySQL shows `1.500` and `00007`, nadb `1.5` and `7`. A `ZEROFILL` column by itself is shown without zeros too, and so is a `DECIMAL` one.
- **`nadb restore` does not make a view with a dot in its name again.** The import says so (`already exists`, NOT at parity) and ends with an error; the
  tables are restored. Make the view by hand. (The `nadb restore` of 0.1.3 loads no table or view with such a name.) Found 31 December 2026.
- **A strict `UPDATE` or `DELETE` can change rows where MySQL refuses it (1292) because a text is no number.** It happens when the text comes out of a `CASE`
  that gives a text in one row and a number in another: `DELETE FROM t WHERE n IN (CASE g WHEN 1 THEN name WHEN 2 THEN f END, 5)` with the name `'x'`.
  Also in 0.1.5. Way round: compare each column by itself, `(g = 1 AND n = name) OR (g = 2 AND n = f)`; then both refuse the `'x'`.
- **Without strict mode, a text looked for in a list of dates and other values can find other rows:** `'7.0' IN (IF(g = 1, DATE'2024-05-06', e), d)`, with `e` an
  `ENUM` and `d` a `DATE`, finds no row where MySQL finds one. Also in 0.1.5. Way round: compare each column with a value of its own kind, joined with `OR`.
- **A prepared `LEAST(d, ?)` on a date, given the empty text, is NULL without strict mode;** MySQL gives the date, and an `UPDATE` stores it. Also in 0.1.5. Way
  round: `IF(? = '', d, LEAST(d, ?))`, or write the value into the statement.
- **A prepared statement keeps the database it was prepared in as its `DATABASE()`, also when that database has been dropped since.** MySQL gives NULL then. So
  `UPDATE other.t SET v = DATABASE()` stores the old name. Also in 0.1.5. Way round: prepare it again after the `DROP DATABASE`.
- **Rows that are their own parent: where nadb differs from MySQL on purpose, or by more than an error number.** If a key of two or more columns refers to its own table,
  MySQL 9.7.4 stores a row such as `(a, b) = (3, 3)` with `(c, d) = (3, 4)`, which has no parent; nadb refuses it (1452). A new row that names the
  `AUTO_INCREMENT` id it is about to get as its parent is stored by nadb, refused by MySQL (1452). An `UPDATE` of a parent's text that changes only
  upper and lower case (`'a'` to `'A'`) is taken by nadb, which leaves the children as they are; MySQL takes it for a change (1451 within one table).
- **A subquery that compares a date with `IFNULL(date, number)` can be refused (1525), also without strict mode:**
  `(SELECT COUNT(*) FROM b WHERE b.m = IFNULL(a.d, 0.50))`. MySQL answers, and a `DELETE` with it runs there. Nothing is changed. Also in 0.1.5. Way round: give
  `IFNULL` a date as its second value.
- **`CAST('1 2' AS TIME)` gives 26:00:00, MySQL 00:00:01** with a warning: one digit behind the day is not read as hours there. `'1 02'` is the same in both. And `'1e20'` is 00:00:01, MySQL NULL; `'10000000000.0'` is 838:59:59, MySQL 00:00:00. Found 2 January 2027.
- **On a connection with `utf8mb4_unicode_ci` a text of a JSON_TABLE or a derived table `'b '` is not equal to `'b'`;** in MySQL it is. Found 2 January 2027.
- **In a cluster of two versions `REVOKE INSERT ON *.*` from an account with ALL is refused** (1235): what is left has the FILE right, which the older nodes do not know. `REVOKE FILE, INSERT ON *.*` works, or upgrade all nodes first. Found 2 January 2027.
- **Texts such as `'0.125'` and `'1.1.1'` as a date are read otherwise than by MySQL:** `CAST('0.125' AS DATE)` is NULL (an INSERT refuses it), MySQL 2000-12-05; `'1.1.1'` is the year 1, MySQL 2001. Found 2 January 2027.
- **Some refused statements have another error number than in MySQL.** `CREATE TRIGGER` and `DROP TRIGGER` in a database that does not exist: 1435 and
  1360, MySQL 1049. `GREATEST` of a JSON value and a
  date in the `WHERE` of a write: 1292, MySQL 3156. `ALTER TABLE ... MODIFY c DOUBLE` over a text that is no number: 1265, MySQL 1366. Nothing is changed
  in either. Also in 0.1.5.

## Limits

- **Sequelize 6's MySQL integration suite has three remaining kinds of difference** ([paired results](sequelize-v6-integration.md)).
  A MyISAM table accepts a descending index that MySQL 9.7.4 refuses; this is an accepted engine difference. Spatial column types
  come only when somebody asks for them, so their setup also blocks tests that follow. SERIALIZABLE
  checks a dependent write at COMMIT, where it can refuse the transaction, rather than blocking the competing writer when
  the earlier read occurs; this is the documented design in [MySQL protocol](10-mysql-protocol.md).
- **Full-text search**: a `FULLTEXT` index takes `TEXT` and `VARCHAR` columns in `utf8mb4_0900_ai_ci`. `WITH QUERY EXPANSION`, and `MATCH` in `UPDATE`, `DELETE` and views, [are refused](19-fulltext.md).
- **Full-text search, small differences.** A search in Boolean mode over one column can give a row whose score is exactly 0, which MySQL leaves out. `MATCH` in the body
  of a trigger was refused (1235) in the two forms we tried. Found 2 January 2027.
- **An `UPDATE` through a view takes the name of an index on a hidden column** in `USE INDEX`; MySQL refuses it. No value of the column is shown. Found 2 January 2027.
- [Database defaults](10-mysql-protocol.md#databases) support the character sets and collations nadb can order. An encrypted table is refused. Creating or moving a table into a missing database can create it implicitly. The global SHOW DATABASES grant is unsupported.
- **A plain `CREATE USER ... IDENTIFIED WITH caching_sha2_password` gives no warning,** though the account is made with `mysql_native_password`. Clients log in all the same.
- **`SHOW PRIVILEGES` leaves out `EXECUTE`, `CREATE ROUTINE` and `ALTER ROUTINE`,** which can be granted.
- **`nadb check` says that `FLOAT(M,D)` is not rounded.** Since 0.1.6 it is, as in MySQL. That line of its report can be passed over.
- A new column grant took effect on the open nadb connection. In the MySQL 9.7.4 test with a default role, the account needed to reconnect before it could use the database.
- **Many clients on few CPUs with a slow disk.** 0.1.3 had three faults that made statements wait for each other, found with 400 users on 2 CPUs,
  where most requests failed in the end. They are [repaired in 0.1.4](#fixed-in-014). What is left: subqueries, `UNION`, views and some others still wait
  for one of 16 places when that many long reads run.
- **Of several indexes nadb can still take the worse one.** It keeps no statistics. Since 0.1.4 it estimates from the index in memory how much each would
  read; the estimate is rough and leaves out what the transaction itself has written. `EXPLAIN` shows which one it takes, `FORCE INDEX` names another.
  If the estimate is low, an [OR over a covering index](08-sql-and-restore.md#or-by-keys) that needs primary key order may exceed the 16 MiB budget. The reader then tries again with primary keys. EXPLAIN warns when it may do this.
- **A read of a range also loads and copies the row after its end,** which may be the first of another table. If that is a value of many MB, a short
  read beside it is slow, and is not answered before its turn (see below). Found in the code and in a load of our own, not repaired.
- **Damage to the last write, together with a power cut, is not seen.** A node that finds its log
  damaged (a flipped bit, a piece missing or in the wrong place) refuses to start, so that it cannot
  help to go on without confirmed writes. One case looks like a write that was simply cut short: the
  power goes, and the disk has lost or damaged something from the last moment before, although it
  had said that it was safe. If other nodes are down or damaged as well then, confirmed writes can
  be lost (docs/02, part 5).
- **Two data nodes and a witness can lose confirmed writes to one broken disk.** The witness keeps
  no rows. While one data node is down or behind, the other and the witness can confirm
  both `default` and `instant` writes with only one data copy. If that disk breaks before the
  other node catches up, nobody has those writes and the cluster stops. Three data nodes do
  not have this gap.
  In every setup, keep backups.
- **A new cluster has to be called new.** A node that starts with an empty directory cannot know
  whether it lost its data. It waits for a copy from the others and does not vote before. Every node
  of a new cluster is therefore started once with `--new-cluster` (`nadb setup` and `nadb try` do it).
  A node that got a copy does not vote and cannot lead for 30 s after its start; a new cluster waits for nothing.
- **Do not put a node's directory back from a copy.** Not from a backup of the files and not by
  returning a virtual machine to a snapshot: the node has then forgotten what it confirmed, and nothing
  in the directory shows it. Two leaders in one term or lost writes can follow. Start the node with an
  empty directory instead; it gets a copy from the others. One file put back is noticed, except an older
  `hardstate` that lacks only votes from the last 100 ms before a power cut (docs/02, part 5).
- **A `SELECT` can show a write that a power cut then takes back,** also at `--durability instant`, the usual one. It sees a write as soon
  as `default` would confirm it, which can be some milliseconds before it is on two disks and its writer is told. If all
  nodes lose power in that moment, the row can be gone although somebody has read it. Writes that were confirmed are
  not lost by this. MySQL does the same without its binary log, and not with it, which is its default. Found on 29 December 2026.
- **A named lock (`GET_LOCK`) ends when its Peacekeeper is cut off,** and the connection that held it is closed. Before
  0.1.0 two clients could hold it for a moment. What a client does outside the database after it lost its
  connection is not stopped by that, as with MySQL.
- **The console's table view shows the node it is open on.** On a node that follows it can be a
  moment behind, without any fault. Queries through MySQL are not affected. Part of R9.
- **An answer that must be built first is refused if it is larger than 256 MiB** (1105, "the result is too large for this node's memory"; one eighth of the
  memory limit if that is less). It counts for all running queries together, so small queries can be refused beside large ones.
  Such answers are: sorting without an index, `GROUP BY`, `DISTINCT`, aggregates, window functions, joins. A plain read of one table is sent
  row by row since 0.1.1 and has no such limit, `mysqldump` included. **In 0.1.0 it has it too, and `mysqldump` of a larger table fails;** take
  `nadb backup` there, or read in pieces (`WHERE id > ... LIMIT ...`). Loading has no such limit.
  A part of the memory, 1/32 and at most 4 MiB, is kept for answers up to 16 KiB, so short queries go on beside large ones; the
  large ones are refused a little earlier for it, before their first row and without waiting for room.
- **Rows of about 1 MB read by several clients at once can take a node over its memory limit, and the system kills it.** 0.1.4 does it too.
  300 such rows, clients that each sort some of them, 64 MB of cache: 1 client took the node to about 850 MB, 8 clients to 1,400 MB, and
  16 clients got it killed at a limit of 1,500 MB. About half of that is memory already freed that the allocator keeps. With rows of 65 KB,
  8 clients took it to about 410 MB.
  Until it is repaired: give the node more memory, or let fewer connections read such rows at the same time. (The environment variable
  `MALLOC_ARENA_MAX` does not help: the node sets that itself when it starts.)
- **Whether what a transaction read is still so is told at `COMMIT` by a hash of 64 bits.** Two different states with the same hash would
  pass for the same. By chance that is about one in 2^64 for each comparison; it is no protection against values made for it.
- **"Identical" in the report of `nadb restore` means: nadb holds the rows of the file as nadb read it.** The MySQL server is
  not asked. Compare some rows of your own before you rely on it.
- **Many large values at once can end a node that has little memory.** A value is in memory about six times while it is written (packet, text, value,
  row, log entry, memtable) and up to eight times while it is read, and nothing bounds how many such statements run at once. With a limit of 1 GiB,
  24 clients that each write and read back a row of 1 to 8 MiB every 2 seconds did it after about 1.5 minutes, 12 seconds before merges held less
  (`scripts/large-values-test.js`). Give such a node more memory, or send it fewer of them at once. Turns for these statements were tried. In the
  first form they made statements wait for each other for ever, and in the second a random mix of packets, `CALL`, transactions and clients that stop
  reading still ended the node after 7 minutes, so they are not in. What was counted in that mix: a `SELECT` in a procedure or in a packet of several
  statements makes its whole answer in one piece before the answer budget counts it (306 MiB in 12 answers), and the connection's own copy of it is
  not counted (189 MiB). With those in turns, too, 850 MiB were held most of the time. What took the last 150 MiB is not known.
- **Large values that are overwritten often take much disk.** Old versions stay for the last 100,000 log entries, however large they are. 2,452 writes
  of 1 to 8 MiB over about 1 GiB of live rows left 16 GiB of files: 11 GiB of versions and 5 GiB of a merge that was not finished.

## Upgrading

- **From 0.1.7 on a node without `--durability` uses `instant`: a write is confirmed once a majority has it on disk.** Before, it was `default`.
  0.1.7 with both settings, three nodes on one machine with a fast disk, writes a second over one connection: 2,490 at `default` and 2,400 at
  `instant` with three data nodes, 2,700 and 2,370 with two and a witness; with 16 connections no difference beyond the spread of the runs.
  **A disk that is slow to flush costs far more.** On an ordinary NVMe disk that three nodes shared, 16 connections that only write did 551 transactions a second with 0.1.7
  and 4,441 with 0.1.6, which confirmed them from memory; MySQL 9.7.4, which also waits for its disk, did 668 ([all figures](STATUS.md#017-beside-016-and-mysql-974)).
  Give each node a disk of its own, best one with protection against power loss, which confirms a flush at once. To keep what you had, start **every** node with `--durability default`. During the upgrade the node that leads decides.

- **Before you go back from 0.1.8 to 0.1.7 or older,** undo what the older version cannot read; otherwise that node ends as soon as it should lead, or does not start. Nothing is damaged: start 0.1.8 again, do this, then go back.
  - Drop all [stored functions](21-functions.md#5-where-it-is-kept-upgrade-and-going-back) and [events](22-events.md#5-where-it-is-kept-upgrade-and-going-back).
  - Drop [FULLTEXT indexes over several columns](19-fulltext.md), and procedures and triggers with a `MATCH` inside.
  - Drop views, triggers and procedures with `JSON_TABLE`, and take back the FILE right: `REVOKE FILE ON *.* FROM ...`.
  - `ALTER TABLE t FORCE` for every table that [lost an index](10-mysql-protocol.md) since the upgrade; the older node names such a table in its log.

- **Going back to 0.1.5 or older** blocks accounts marked for authenticator codes or denied web access on both HTTP and MySQL. See [going back](13-setup.md#4a-upgrading-nadb-upgrade).

- In the upgrade test on the minimal Ubuntu image, `dpkg --verify nadb` reported a missing `/usr/share/doc/nadb/NOTICE` but exited successfully. The package includes the file.

- **Make no FULLTEXT index while nodes of 0.1.5 and 0.1.6 run together.** While a node of 0.1.5 leads, `ALTER TABLE ... ADD FULLTEXT INDEX` is taken, also through a node of 0.1.6, and makes
  an ordinary index without a word; `MATCH` then says 1191. What to do with such an index: `ALTER TABLE t DROP INDEX f, ADD FULLTEXT f(body)` once all nodes are on 0.1.6 ([docs/19](19-fulltext.md)).
  While a node of 0.1.6 leads it is refused, and the error names the node that is waited for.
- **While a node of 0.1.5 leads, prepared SELECTs of programs with the C client library fail as in 0.1.5 alone** (2014, or an error 0), through a node of 0.1.6 too: the
  leader answers the prepare. It ends when a node of 0.1.6 leads. Until then send statements as text.
- **Before you put a node back from 0.1.6 to an older version, drop all FULLTEXT indexes.** A node that cannot read them ends as soon as it should lead.
- `nadb hand-over` works once **all** nodes, the witness too, run 0.1.6. During the upgrade it is refused and the lead goes over by an election.
- Create a database before naming it at login or in `USE`. A missing name
  now gives 1049, even with global CREATE. An upgraded store recovers
  databases from tables, views and explicit grants. An empty database with
  no such record cannot be distinguished from a typo. Connect without a
  database and run `CREATE DATABASE IF NOT EXISTS` for those names.
  An old grant may also name a database that was planned or already dropped.
  Check the names once after upgrading, especially if grants were changed
  during a downgrade.

- During an upgrade [databases behave as in 0.1.5](10-mysql-protocol.md#databases): a database created while nodes of different versions run is kept once it has a table; if it is still empty after the upgrade, create it again. A data node that has never been heard counts as old. Changes made while downgraded can leave old defaults
  or names that reappear on upgrade.
- A restore of a backup with triggers or FULLTEXT indexes stops if an older data node joins meanwhile. Upgrade that node and run the same command again.

- **Since 0.1.4 new database names** cannot contain a dot in `CREATE DATABASE` and `CREATE SCHEMA`.
  Existing databases work as in 0.1.3 and share table names with the database before the dot, so `` `m.n`.`t` `` and `` `m`.`n.t` `` name the same table.
  During the upgrade, quote both parts separately when writing to these tables, since a new node reads `` `n.t` `` as one table name in the current database.
- **Do not use what was built from `main` on 29 December 2026 from 09:25 UTC until 0.1.0 was put there** (commits 1353653 to 2271498). It can
  delete rows that every other version and MySQL keep: `DELETE ... WHERE DATE(d) = 20240101101112` took every row of that day. The
  change that did it is taken out; it is in no release.
- **Upgrade in this order: the witness, then the data node that does not lead, the Peacekeeper last,** one at a time,
  and never while a node is down. Otherwise nothing can be read until the others are upgraded. On its first start with
  0.1.0 or newer, coming from an older one, a node does not vote for 30 s; go on when `nadb status` shows that it votes. `nadb install` refuses
  another order. While versions are mixed, change no tables and rely on no `GET_LOCK` ([docs/13](13-setup.md)).
  Do not replace a node or empty its directory in between: nodes from before 0.1.0 cannot give a copy to one of 0.1.0. It
  waits, the others go on; upgrade them, and it gets its copy.
- **Change no tables while the nodes run different versions.** A following node older than 29 December 2026 types a
  prepared statement by the columns before the change: `v = ?` with `007` also finds, updates and deletes the row with `7`.
- **After an upgrade run `CHECK TABLE` on tables with generated columns, keys on expressions or CHECKs.** Where a version
  repairs what an expression gives, rows written before keep the old value. nadb looks for them after an upgrade, names
  them in the log and in `CHECK TABLE`, and says what to do: mostly `ALTER TABLE t FORCE`. A UNIQUE key over such a column can
  hold duplicates; the message has the query that finds them. Until a table is found clean, conditions are not answered
  from its keys on expressions, so such queries are slower. nadb changes no row by itself. More:
  [doc 10](10-mysql-protocol.md), "Values of expressions of an older version".
- **Make your views again after an upgrade from a version older than 0.1.0** (29 December 2026, 02:50 UTC), at least those with a
  subquery of their own, and those whose `GROUP BY`, `ORDER BY` or `HAVING` names something that is a column and a
  title too. When the right column is later renamed or dropped, such an old view can take the name from somewhere
  else, and a `DELETE` through it can delete other rows. nadb cannot repair them by itself: it no longer knows which
  table was meant.

- **Drop all stored functions before you put all nodes back from 0.1.8 to an older version.** A node that cannot read them ends as soon as it should lead
  ([docs/21](21-functions.md), section 5).
- **Drop all procedures before you put all nodes back from 0.1.6 to an older version.** A node that cannot read them ends as soon as it should lead
  ([docs/20](20-procedures.md), section 5).
- **Before you put nodes back from 0.1.6 to an older version, drop what has `COMPRESS`, `UNCOMPRESS` or `VALIDATE_PASSWORD_STRENGTH` saved in it:** views,
  defaults, generated columns, CHECKs and keys. A node that cannot read such a definition ends as soon as it should lead.
- **Drop all triggers before you put a node back from 0.1.6 to an older version.** Those cannot run them, so with a trigger in the database such a
  node ends as soon as it should lead, and writes stop until a node of 0.1.6 leads. Nothing is written without its trigger ([docs/14](14-triggers.md), section 5).

## Fixed in 0.1.8

- **A write through a view could use columns that the view does not show.** An account with UPDATE or DELETE on a view
  alone could copy such a column into one it sees, ask for it in WHERE, and overwrite it. With SELECT on the view and a table
  of its own that is called as the one under the view, it could overwrite it too. Found in 0.1.7; older versions with views were not tried.
  Now refused, mostly with MySQL's 1054. Some writes that MySQL runs are refused as well (1235), if the hidden column has the name
  of one they use: a NATURAL JOIN, a name without its table in a subquery, and `b.c` where the view goes by `b` as well as another table. Until you upgrade: do not rely on a view to keep columns from an account.
- **The block cache held less than half of what fits into its room.** All blocks were kept unpacked. Most are kept packed now ([doc 07](07-storage-engine.md)).
  A statement that finds a packed block unpacks it, which takes more CPU time than before and far less than a read from a disk that seeks.
- **A node with hundreds of table files could take many seconds to start on a disk that seeks.** It opened them one after the other. Now eight at a time.
- **A recursive `WITH` query gave only its first rows, without an error, when its recursive part joined a derived table**
  (`... UNION ALL SELECT n + 1 FROM x JOIN (SELECT 1 a) d WHERE n < 3`).
- **`LATERAL` on texts or documents over 32 MiB gave each row the answer of the first,** and its time grew with the square of a
  long value.

## Fixed in 0.1.7

- **With one of three data nodes down, the crash of a second could lose confirmed `default` writes,** if the one that led was then cut off. Such a write was held in
  the memory of two nodes only. It now waits for all three, or for the disks of a majority. SQL writes use `instant` unless you choose otherwise, so they wait for
  the disks of a majority in any case ([upgrading](#upgrading)).
- **A row that is its own parent was refused, or could go, in some tables.** With `UNIQUE KEY (b), UNIQUE KEY (a), FOREIGN KEY (b) REFERENCES t (a)` nadb
  refused `(1, 1, 1)` (1452), and it deleted such a row where MySQL 9.7.4 refuses (1451). In which order a table names its keys makes no difference now.
  An `UPDATE` that gives a row a new key and makes it its own parent by it at once (`SET id = 7, up = 7`) is refused now as in MySQL 9.7.4 (1452; 1451
  if the row was its own parent before). Set `up` to NULL first. Where a row would lose both its children and its parent the error is 1451, as in MySQL.
- **`REPLACE` of a parent row deleted its children, or was refused.** nadb took it for a `DELETE` also where the new row has the same key values: with
  `ON DELETE CASCADE` the children went, with `SET NULL` they lost their parent, else 1451, also for a row that is its own parent. MySQL 9.7.4 leaves the
  children alone as long as the values they refer to stay, and nadb does so now. If the values change, `ON DELETE` counts as before. Older versions of nadb: use
  `INSERT ... ON DUPLICATE KEY UPDATE`. Still different: MySQL stores a row whose parent was the row it takes the place of, without a parent; nadb refuses it (1452).
- **Rows that are each other's parent could not be deleted with `ON DELETE CASCADE`.** The cascade went round until it was deeper than 15 (error 1105). Each row
  goes once now, as in MySQL. Nothing was changed by the error.
- **An `ALTER TABLE` that copies the table did not ask its rows for their parents.** If rows without one were loaded with `foreign_key_checks=0`, MySQL refuses such a
  change (1452), for instance `MODIFY x BIGINT` on an `INT`, `ADD CHECK` or `ALGORITHM=COPY`. nadb does too now, with the checks on, for every foreign key that refers to a
  primary or unique key. A large table is asked in pieces. To find such rows: `SELECT c.n FROM c LEFT JOIN p ON p.n = c.n WHERE c.n IS NOT NULL AND p.n IS NULL`.
  What it costs: `ADD CHECK`, or `ALGORITHM=COPY` beside a default or a comment, now copies a table that has a foreign key, where nadb used to read it or only changed
  its definition. Writes to the table wait meanwhile. With `foreign_key_checks=0` nothing changes.
- **`AUTO_INCREMENT = n` was passed over beside a change that writes the rows again,** such as `MODIFY x BIGINT, AUTO_INCREMENT = 50`.
- **A table in a database that does not exist gave 1146, MySQL 1049.** SELECT, INSERT, REPLACE, UPDATE, DELETE, ALTER TABLE, RENAME TABLE, SHOW, DESCRIBE, EXPLAIN and CHECK
  TABLE say 1049, `Unknown database 'x'`, now. `TRUNCATE` stays at 1146 and `DROP TABLE` at 1051, as in MySQL. As long as a data node of 0.1.5 or older is in the cluster it
  stays 1146 everywhere. Still different: a `CREATE TABLE`, or a rename into such a database, makes it, and `LOCK TABLES` takes the name.

## Fixed in 0.1.6

- **Some joins and subqueries over large tables took minutes, or never ended.** The answers were right. Five kinds are repaired:
  an `OR` whose arms all hold the same join condition (it joined every row with every row); a join of several tables of which one is too large
  for memory, and a join with a subquery in `WHERE` (both ran in the written order, however much that read); `EXISTS` and `NOT EXISTS`
  without an index, and `SUM`, `AVG` and the like for each row outside (once their table did not fit in memory it was read again for each row);
  and `<>` or `<` beside the `=` that ties an `EXISTS` to the row outside. TPC-H 2, 9, 17, 19, 20, 21 and 22 are of these kinds. How it is
  decided is in [doc 08](08-sql-and-restore.md#joins-and-grouping). Still slow: a tie by anything but whole numbers or texts of one collation, a
  subquery with several tables and no index, and such an `OR` if it holds a `LIKE` or a comparison that could raise a warning (a text with a number). In older versions write the join condition once, before the `OR`.
- **Java: MySQL Connector/J 9.5 with `useServerPrepStmts=true` saw no rows,** without an error: every prepared SELECT looked empty. It reads them only from a
  server with `CLIENT_DEPRECATE_EOF`, which nadb has now. With `useCursorFetch=true` it also needs cursors: nadb
  has them too ([doc 10](10-mysql-protocol.md#parameters)). Connector/J 8 and the default of 9.5 (`useServerPrepStmts=false`) read the rows before. Found in the code after 0.1.5; 0.1.4 and 0.1.5 do not offer `CLIENT_DEPRECATE_EOF` either.
- **Programs of the C client library could fail with prepared SELECTs: 2014, "Commands out of sync", or an error 0 without a text.** The answer to a prepare
  always said 0 columns. A program that asks for their number (`mysql_stmt_field_count`, `mysql_stmt_result_metadata`) then fetched no rows, and its next
  command found them in the way. sysbench does this with its default settings. Nothing wrong was stored. Versions up to 0.1.5 have it, 0.1.4 and 0.1.5 were
  tried; 0.1.6 repairs it. Until then send statements as text (sysbench: `--db-ps-mode=disable`). mysql2 was not affected. The prepare
  now names the columns as MySQL 9.7.4 does, and refuses a query with an unknown column. It costs more: see [doc 10](10-mysql-protocol.md#parameters).
- **`ORDER BY` could be wrong, and with `LIMIT` the wrong row came, in a transaction that had read before.** It took three things: the transaction (at
  REPEATABLE READ) had read; then another one gave up a value of a `UNIQUE` key; then this one wrote that value into another row. It sees both rows
  ([doc 10](10-mysql-protocol.md)), and `WHERE u = 7 ORDER BY id` could give them as 2, 1, or with `LIMIT 1` give row 2. nadb took the order of the key for
  the order of the rows. It happened in tables with a row policy, and without one in a subquery or view, or with a `LIMIT`. With a bound from a subquery
  (`u >= 2 AND id <= (SELECT ...)`) a row could also come, and be counted, twice. Nothing stored was changed by the read
  itself; a program that wrote back what it had read that way could pick the wrong row. Locking reads, `UPDATE` and `DELETE` with `ORDER BY ... LIMIT` were right.
  Tried and wrong in 0.1.5; older versions were not tried. In those write `ORDER BY id + 0`. In the same moment `GROUP BY u` with other columns was
  refused (1055); it runs now. [moved-order-test.js](../scripts/moved-order-test.js) asks each statement with and without the key.
- **A node that had lost its files could end by itself right after it had its copy** (`No such file or directory`), now and then, on a busy machine. Two threads removed
  the same empty folder `store.old`. Nothing was lost: the next start, which systemd makes, worked.
  A running node that took two snapshots soon after each other could end in the same way.
- **An `UPDATE` or `DELETE` of very many rows in a transaction held the main loop, and could cost the Peacekeeper its lead.** 100,000 rows with four indexes took one turn of 1.3 to 1.6 s on two CPUs shared by three nodes. All others waited that long, and one UPDATE of three failed because the lead was lost. Its row locks and its writes are now [put together on threads](02-write-path.md#a-statement-that-changes-very-many-rows), and so is the COMMIT. No turn reached 50 ms after that, with short rows, with four indexes and with rows of 8 KB.
- **Statements were refused while a large entry or a slow disk held up the Peacekeeper.** A read that had waited 3 s for the node itself got "no majority confirmed this node as Peacekeeper", although the lease held and no majority had been asked. This came with the large entries that a thread applies. With no account defined, a look at the accounts could fail in the same way and refuse the statement (1205, or 1105 at a login). The time a node holds statements back itself no longer counts. A Peacekeeper also needs no such look while what waits changes no account ([doc 07](07-storage-engine.md)). On a witness 0.1.5 has the fault too.
- **`nadb backup` into a folder on the disk of the data could fill it until the cluster refused writes (1021),** and tried again from the next node. It now stops before that and says why ([doc 11](11-backup.md#console-backups)). With an older `nadb`, back up to another disk. A `nadb backup` that is stopped with Ctrl-C or `kill` still leaves its unfinished `.part` file: delete it. A node that is stopped does not protect its own disk from a backup written there.
- **An upgrade of the package could put a service file that was changed by hand back to ours.** The changed one is kept now, as `/etc/systemd/system/nadb.service`.
- A snapshot and a compaction could each hold a large row and its decoded block for every table they read. [Merge inputs](07-storage-engine.md#memory-for-a-merge) now share a budget and take a value when its key wins.

- **`c IS NULL OR c > x` beside an equality did not use the key for `c`.** The answers were right, but with `KEY (a, c)` nadb read every row with that `a`,
  and an `UPDATE` locked them. In a table of 500,000 rows one such query looked at some 18,200 blocks for 29 rows; now it looks at 34. This goes for every
  OR about one column (`c < 3 OR c > 9`), for columns with NULLs and without. In older versions leave out `c IS NULL` if the column is `NOT NULL`, else
  write two queries with `UNION ALL` ([doc 08](08-sql-and-restore.md)). [null-or.js](../compat/null-or.js) compares random ones with MySQL.
- **Empty databases were missing.** CREATE and ALTER DATABASE now keep names and defaults in the catalog. Login, USE and COM_INIT_DB check the name. DROP DATABASE counts tables and views and clears the current selection. See [databases](10-mysql-protocol.md#databases).
- **The peer queue reserved space for SQL jobs it never carried.** Smaller slots save about 48 MiB per node on a 64-bit build.
  Peer writers also share the log buffer for small single-entry messages ([doc 02](02-write-path.md)).
- **MySQL clients could not send a file with [LOAD DATA LOCAL INFILE](10-mysql-protocol.md#load-data-local-infile).** Both client and server must enable it. Start the node with `--local-infile` or use SET GLOBAL until restart. The file goes through one transaction. A failed import now reports the loss of an open transaction and waits for the end of the upload before answering. KILL QUERY cancels the import. Unfinished rows now count towards the memory shared by open transactions.
- **A text that is no number gave other errors than MySQL 9.7.4.** For a DOUBLE or FLOAT it is 1366 now, not 1265, but `ALTER TABLE ... MODIFY` to one of them still gives 1265. A text for a whole number that begins with a line end is refused (1366), or 0 under IGNORE, if it stands in the statement. As the parameter of a prepared statement it is the number, as in MySQL. A whole number too big with more after it gives 1264, and a vertical tab counts as space.
- **A short SELECT woke three threads, and more if its rows were streamed.** It went from its connection to the main loop, to a query thread and back,
  and a column with an ENUM or an `IN` list added about two waits. With other programs on the same CPUs each of them waited for its turn to run.
  On a MySQL port of the Peacekeeper the connection runs it itself now, within the bounds of a try; in a transaction only the loop is asked first.
  Longer reads, and reads through another node, go the old way ([doc 10](10-mysql-protocol.md#who-runs-a-select)).
- **The main loop waited for the lock of the memory allocator,** most of all near the memory limit, where free memory was handed
  back to the system under that lock: messages of other nodes waited 150 to 230 ms, and an election can start after 300. nadb now
  has jemalloc as its allocator on Linux ([doc 09](09-network-and-roles.md)). Found 1 January 2027.
- **A block cache that had once made room for other memory stayed small for as long as the node was busy.** It is cut when the node uses more
  than seven eighths of its memory limit, and the cut aims for three quarters; it grew again only below three quarters. It now grows
  up to thirteen sixteenths, by the same small steps and after the same two quiet minutes. 0.1.1 to 0.1.5 have it. Found 1 January 2027.
- **The number 0 of a Node program was stored in a `BIT` column as 48.** mysql2 sends every JavaScript number as a DOUBLE, and nadb stored the bytes of its
  text: a `BIT(1)` flag was refused or wrong. A bound DOUBLE for a `BIT`, `ENUM` or `SET` is the whole number now. Numbers for date and time columns
  follow MySQL too (0 is the zero date, 300 is a day of zero, 20240203040506 for a `DATE`), a `YEAR` keeps reading texts as numbers after a DOUBLE or
  DECIMAL was bound, and a TEXT or BLOB column beside a number no longer fails a strict UPDATE or DELETE with 1292. After a number, a text `'1'` (a BigInt
  in mysql2) is the number for a `BIT`, `ENUM` or `SET` too.
- **A `YEAR` beside a bound number found or deleted other rows than in MySQL.** `DELETE ... WHERE y < 1` took the years up to 2000. Now only `=`, `>` and
  `>=` read 1 to 99 as years of two digits, a fraction is cut (2000.5 is 2000), and BETWEEN compares the numbers themselves. Bytes that are no text are no number
  for a comparison (they were the number of their hexadecimal digits), a strict write refuses them.
- **The rows of one LOAD DATA got different times.** `NOW()`, `CURRENT_TIMESTAMP` defaults and `\N` for a `TIMESTAMP NOT NULL` are the start of the statement in every row.
- **A newly elected Peacekeeper could spend seconds reading the catalog on its main loop.** One turn took 7.9 s on a cold disk during an upgrade, and
  writes stood still for 13 s. A follower now prepares the catalog on a thread of its own. If it is still missing or has changed, SQL waits while the
  loop goes on ([doc 02](02-write-path.md)).
- **Reading the first open jobs grew slower when jobs closed out of order.** Each short run of deletes
  between two long runs could cost a fresh search of every table in the scan. Reads now
  [join those runs](07-storage-engine.md#stretches-without-a-live-row) when they cross them.
  If a newer write prevents a join, an old scan stops trying to record more runs, saving repeated
  searches through recent writes under the lock.
- **`column IS NULL` was never looked up in an index.** With no other condition that has a key it read the whole table. It reads the entries with a NULL
  now, also as an arm of an OR, unless they are more than about a twelfth of the index ([doc 08](08-sql-and-restore.md)).
- **`UPDATE` and `DELETE ... ORDER BY key LIMIT n` read, sorted and locked every row that fits the WHERE**: a job queue (`ORDER BY id LIMIT 1`) or old rows
  deleted in pieces took as long as the table is large, and sessions blocked each other. They walk the key and stop at the n-th row now.
- `nadb check` no longer warns that `SET explain_format` has no effect or that `SHOW ENGINE INNODB STATUS` returns no rows.

- `CREATE TABLE ... IGNORE` and `REPLACE` before a SELECT now use the duplicate handling of the corresponding insert.

- Direct calls of `COMPRESS` and `VALIDATE_PASSWORD_STRENGTH` work during a rolling upgrade on new nodes. Saved expressions require support on every data node.

- `COMPRESS` writes MySQL-compatible zlib data and `UNCOMPRESS` warns on bad input. The password strength function reports that no validation component is installed.

- Monitoring clients can read engine status, plugins, privileges and a redacted user definition. `SHOW ENGINES` reports savepoint support.

- The MySQL port defaults to TREE for `EXPLAIN` and accepts JSON and TRADITIONAL, per statement or per connection.

- A connection can read statement and condition information into user variables with `GET [CURRENT] DIAGNOSTICS`.

- `CHECKSUM TABLE` now returns a checksum of the visible columns, or NULL for QUICK, a missing table, a view or a table subject to a row policy.

- **After each compaction what was read often was read from disk again.** The blocks of the new files that replace blocks in the cache are put there
  while they are written ([doc 07](07-storage-engine.md)).
- **A column written into a column of another type could become a wrong value without a word,** by `UPDATE`, `INSERT ... SELECT`, `ON DUPLICATE KEY UPDATE`
  and `ALTER TABLE ... MODIFY`: the bytes `'12'` of a `VARBINARY` were 12594 in an `INT`, a `TIME`, a `DATE` or an `ENUM` was refused or read as text. What
  MySQL makes of it goes by the type the value had, and nadb asks for that type now. Values already stored are not looked through: compare such a column
  with the one it came from if you ever copied between a `VARBINARY`, `BIT`, `JSON`, `ENUM`, `TIME` or `DATETIME` column and a number.
- **A prepared statement stored decimals with 30 digits after the point.** `UPDATE t SET o = n + ?`, a `DECIMAL` given `1.50`, puts `9.00` into a text column
  now, as MySQL does; it was `9.000000000000000000000000000000`. And once a table had changed, a parameter of `COALESCE`, `IF`, `CASE`, `LEAST` or `GREATEST`
  that had been given a date before read `1.5` as one: NULL was answered and stored.
- **A `FLOAT` showed more digits than in MySQL.** It has six now, in an answer as text and in `CONCAT`, `CAST AS CHAR` and other text functions (0.1, not
  0.10000000149011612); over the binary protocol all of its number goes out, as from MySQL. `FLOAT(7,3)` and `DOUBLE(7,3)` are rounded to three digits when
  written, refused (1264) beyond their range, and shown with three. A `ZEROFILL` has its zeros where it is made into text. Rows written before keep
  the value they have. Values that an expression made before (a generated column, a key on `CONCAT(f)`) are looked through again, as after every such change (doc 10).
- **A node whose disk had no room for a copy of the other nodes' data asked for it again at once, for ever,** and said so only in its log. The part that came
  is deleted now, and a copy ends when less than 64 MiB are free before its next part, so that the log has room. `nadb status` says what is wrong and how
  many tries there were, the metric `nadb_copy_no_room` is not 0. It asks again after 5 s, then 10, up to 5 minutes, or as soon as there is clearly more
  room. (A node that starts without its files is `DOWN` in `nadb status` until it has its copy; there only its log says why.)
- **A column's default or a view that asks for `CONNECTION_ID()` or `USER()` gave 0 and `root@%`,** and `DATABASE()` in a default NULL. The node that
  writes is now told whose connection it is, as it is for a trigger. `ALTER TABLE ... ADD` of a column with such a default is refused when the table has
  rows, with MySQL's 1674: nobody can say whose connection those rows should name. Rows written before stay as they are.
- **An error inside the thread that takes connections (clients, HTTP or MySQL) left the node without it:** it went on, and nobody could connect. The log says
  so now and the thread begins again with the same port. An error while a large answer is written ends that answer, with an error for its client; before, the
  fourth such error left nobody to write large answers.
- The large-entry crash test could miss its kill point when publication
  beat the log flush. It now holds the exact entry before publication and
  checks the flush before killing the node.
- **ALTER ADD FULLTEXT could silently make a BTREE.** Rebuild those explicitly using `DROP INDEX f, ADD FULLTEXT f(body)` in one ALTER after upgrading all data nodes ([doc 19](19-fulltext.md)).
- **Clients saw an older MySQL version.** The greeting and SQL now report `9.7.4-nadb`. On input, executable comments for
  newer versions are skipped. Existing definitions retain their meaning, and are shown
  and dumped without such a guard ([doc 10](10-mysql-protocol.md)).

- A string function such as `REPLACE` could run a node out of memory by expanding a small input. Results over `max_allowed_packet` (64 MiB) now give NULL and warning 1301.

- **A view with `||` in `sql_mode` `PIPES_AS_CONCAT` or `ANSI` was kept with a byte of nadb's own** if its `CREATE` stood in a comment with a version, as
  mysqldump writes it (`/*!50001 CREATE*/ ... VIEW`): it answered right, but no dump with it could be loaded. It is refused now, as without the comment: write
  `CONCAT()`. One made before stays as it is: make it again.
- **`CREATE PROCEDURE` and `CALL` were refused.** Procedures run now, and `nadb restore` makes those of a dump taken with `--routines`
  ([docs/20](20-procedures.md)). Stored functions and events came with 0.1.8 ([docs/21](21-functions.md), [docs/22](22-events.md)).
- **`CREATE TRIGGER` was refused.** Triggers run now, and `nadb restore` makes those of a dump
  ([docs/14](14-triggers.md)).

## Fixed in 0.1.5

Version 0.1.4 and older have these faults, unless it says otherwise.

- **A condition that names no column (`AND 1 = 0`, `AND NULL`, a parameter that is false) was left out of a subquery tied by a key (`WHERE a.g = o.g AND 1 = 0`) from the 16th row outside on, without an error, also in `UPDATE` and `DELETE`.**
- **The system database was not protected from accounts with wide rights on every database.** Clients can no longer change it (3552, 3554), and a cluster whose accounts are gone lets nobody in ([doc 06](06-access-control.md#63-before-the-first-account)). The Peacekeeper checks this, so it holds once the Peacekeeper is upgraded.
- **A read that wanted a small column of a row with long texts read the texts too.** Table files that are mostly long values have a second, small
  file beside them without these; old files get theirs in the background after the start ([doc 07](07-storage-engine.md)).
- **A node killed while it wrote a large change could take minutes to start.** It looked for good log records behind the torn one and
  checksummed up to the whole rest at every byte. 95 seconds were seen once. It looks at the length and number of a record first.
- **Ranges were read from disk again and again.** Of most only the first block stayed in the block cache, of walks none. Those of a range that is
  not very long stay now, and new blocks begin in a small part of the cache, so that what is read once does not push out what is used
  often. Blocks read by a compaction counted as misses in the status, which showed as dips every few minutes; they are not
  counted any more ([doc 07](07-storage-engine.md)).
- **`column <=> value` in a WHERE or ON read the whole table, even the primary key.** The answers were right, but an UPDATE with such a condition beside
  others read every row, and locked it. Now it reads the keys that `=` reads, also several parts of one, either way round, in a row
  `(a, b) <=> (1, 2)` and in a join; with a NULL, the entries that hold one ([doc 08](08-sql-and-restore.md)). In older versions write `=` where the
  value is known not to be NULL. Still read whole: `IS NULL` with no other key, and a
  joined table for the rows before it whose value is NULL.
- **With two keys to choose from, `ORDER BY ... LIMIT` took the one defined first**, even if nearly every row has that value (`a = 77 AND f = 0 ORDER BY id LIMIT
  5` with `KEY(f)` before `KEY(a)`): it takes the one that finds fewer rows. And a joined table with such a condition of its own (`y.a = x.b AND y.f = 0`)
  was read whole even for a few rows before it.

## Fixed in 0.1.4

Version 0.1.3 and older have these faults, unless it says otherwise.

- **`SELECT DISTINCT a ... ORDER BY b` was refused (3065) also where `ONLY_FULL_GROUP_BY` is off.** WordPress sends that when it reads categories and
  tags: 17 of 295 recorded statements. [The comparison that found it](../compat/receipts/application-comparison/README.md), 31 December 2026.
- **Java: every UPDATE failed in MySQL Connector/J 9.5** ("Buffer length is less than expected payload length"), after the server had done it. The text
  "Rows matched: ..." went out without its length before it. Found 31 December 2026. The
  node also says at the login that it sends the length (SESSION_TRACK), or mysql2 for Node shows it as a character
  before the text ("(Rows matched: ..."). It reports no change of the session itself.
- **A second statement in a query ran for every client.** MySQL runs `a; b` only for a client that asked for several statements; that keeps what an
  SQL injection puts behind a `;` from running. nadb ran both. Now it answers 1064 and runs neither. A program that sends several statements in
  one query must ask for it, as with MySQL (`multipleStatements` in mysql2, `allowMultiQueries` in JDBC). Found 31 December 2026.
- **After `DROP TABLE`, `TRUNCATE` or an `ALTER` that copied a large table, 0.1.3 can stand still for seconds** (32 s seen on a slow disk),
  and another node takes over; a node that takes over goes on with the same work and can stand still too. It clears away the old rows on
  its main loop, and before the first one it reads past all that were deleted earlier. Nothing is lost. In 0.1.3: do such a change
  when little goes on, and let the node with the fastest disk be the Peacekeeper until it is done.
  Since 0.1.4 it is done beside everything else, in pieces of 50 ms: with a disk of 20 ms a read no write waited 300 ms, before 9 s. The
  price: the clearing itself takes longer (20 s instead of 14 there), and very long where the system keeps none of the pages just read.

- **`nadb upgrade` of 0.1.3 stops at a service that has its nodes from the environment** (`NADB_CLUSTER`): "the service names its nodes neither
  in a settings file nor with --cluster". Nothing is changed. The same holds for `NADB_KEY_FILE` and `NADB_TLS`: it does not see them. The
  program that does the work is the one you start, so download the new file and run `sudo ./nadb upgrade` with that ([doc 13](13-setup.md), section 4a).
- **Long reads held each other up while they waited for the disk.** A read past 512 rows needs one of a few places (the machine's CPUs less
  one), and kept it while it waited: on two CPUs a slow disk let one long read run at a time. Now the place is free during the wait.
  With a slowed disk, two CPUs and a load of our own: 3.8 statements a second before, 42.8 after. The price: beside 30 such reads a short read
  takes longer, on two CPUs 2.3 ms instead of 0.8 (middle), on one CPU at worst 40 ms instead of 4 (the slowest 1 %).
- **A short read waited until one of 16 long ones ended.** Now two more threads try it before its turn. If it needs no more than 1,024 rows,
  4 MiB and 200 ms, it is answered at once. If not, it keeps its place in the line. On two CPUs beside 40 long reads, a `SELECT` with
  `LIMIT 5` and a join of 21 rows took 33 s before (middle), 0.02 s now. With a slowed disk (one block in ten took 40 ms) the join took 0.07 s, but
  1 in 300 still waited for its turn. The long reads, reads by key and writes took about as long as before. A read that is clearly longer
  (known from the index in memory, without a read) is not tried, and tries that come to nothing may take 1 % of the time of one CPU
  (more only if each computes for more than 20 ms). For up to 2 s after such a try short reads wait for their turn. So does a short read
  of wide rows (10 rows of 20 KB) whose table shares its file with many small rows: it is taken for a longer one.
  Without these two bounds 100 clients with reads of 1,500 rows on two CPUs got 37 % less done. With them
  the loss with reads of 400 to 5,000 rows is within what we can measure there: 3 to 5 % at most.
  Subqueries, `UNION`, views, tables with row policies for the one who asks and some functions (`REGEXP`, `SHA2`, JSON) are not tried ([doc 09](09-network-and-roles.md)),
  nor is a transaction that has written. They still wait. The log line `slow statement` now also says how long the statement stood in line.
- **`USE INDEX`, `FORCE INDEX` and `IGNORE INDEX` were checked but not followed.** Now they are ([doc 10](10-mysql-protocol.md), "Index hints").
- **A table name with a dot in it, in one pair of quotes, was taken for a database and a table:** `` `archive.users` `` for `` `archive`.`users` ``. So `SHOW INDEX`,
  `SHOW COLUMNS` and `ALTER TABLE` did not find such a table. Found by [Sequelize's tests](sequelize-v6-integration.md), as were the next two.
- **`ALTER TABLE ... DROP CONSTRAINT PRIMARY` was refused,** and `information_schema` showed nadb's own table of accounts among those of the application.
- **Of several indexes that fit, the first by a fixed rule was taken,** also if it found far more rows than another. Now nadb estimates what each would read
  and takes the cheapest, in reads and writes ([doc 08](08-sql-and-restore.md), "Planner").
- **`id > (SELECT MAX(id) - 100 FROM t)` read the whole table,** and `MIN` or `MAX` without `GROUP BY` every row of its range. Now both read by the key: they seek the
  end of the range, and the range is narrowed once a row has asked for the subquery's value, if both are whole numbers or of the same `DATE` or `DATETIME` type.
- **`SELECT ... FOR UPDATE` locked the name of the session's time zone,** if that is a named one. A write in another database, by a session with the same
  zone, then waited until the transaction ended. Now that lookup is shared.
- **New data with only one copy was not told.** Now `nadb status`, the log and the metrics say so once it has lasted 5 s, and which machine to keep. How
  writes are confirmed has not changed.

## Fixed in 0.1.3

- **Up to 0.1.2, `REVOKE SELECT, GRANT OPTION FROM u` (single privileges and no `ON`) takes every right of the account**, and `REVOKE ALL FROM u` the grant option too. MySQL
  refuses both, and so does nadb since 0.1.3. Name the level: `REVOKE SELECT ON db.* FROM u`.

- **If a background thread of the store failed, the node did not notice.** It went on confirming writes, which were in its log, until one hung.
  We have only seen it when we made such an error on purpose: nine more writes of 4 MB were confirmed, the next got no answer. Now the node stops
  at once and its log says which thread ended; another node takes over. In 0.1.2 and older a node that hangs so must be killed and started again.

- **With a slow disk and a cold cache the leader could lose the lead over one statement.** A write by key, an `INSERT` with values or a small
  `UPDATE` or `DELETE` read its blocks on the thread that also answers the other nodes. With 25 ms a read, one `UPDATE` of 80 rows held it
  for 2 seconds, and the others elected a new leader. Now such a statement (also the check at `COMMIT`) that needs a block from the disk goes to a
  thread of its own. The log line `slow loop turn` now also tells the kind of statement and its table, and how long it ran, waited for a
  processor and read. A leader that gets too little processor time can still be slow: this does not change that.
  `ALTER` and some other kinds of statement still read on that thread. A bulk `INSERT` that meets other writes three times runs alone, and
  small writes wait for it: up to 4 seconds in a test with slowed reads.

- **A row of 20 KB or more took two reads from the disk, one of them for nothing.** nadb looked into the block before it too, for a newer version. Now it does so only if there can be
  one. And a query over many rows made a new empty row of all columns for each; now it uses one.

- **`GRANT USAGE` and `REVOKE USAGE` were refused.** They are taken now, and change no right, as in MySQL.

## Fixed in 0.1.2

- **0.1.1 and older: a confirmed `default` write could be lost after one crash, if the leader was cut off soon after.** A node confirmed a
  write from memory, crashed before it was on disk and started again. A message of the leader that was sent before the crash and arrived
  after the restart told it that it had everything. It then could be elected without the write. Found by the nightly simulator (1 of 1,000
  clusters with three data nodes; no confirmed write was lost in that run). `instant` writes were not at risk. Now a node that crashed
  believes the leader only after it has answered a question asked since the restart.

- **A join of many tables could run for ever.** `FROM a, b, c, ... WHERE` with 17 tables or more, written in an order in which neighbours have nothing to
  do with each other, multiplied their rows. Now each table follows one that it is tied to: all joins of up to 61 tables in the public suite take less
  than 0.1 s each. In 0.1.1 write the tables in the order in which they are joined.

- **Two conditions joined by `OR` read the whole table, even if each has a key.** So did `a = 1 OR a = 2`, a list of
  pairs, and `at < x OR (at = x AND id < y)` with `ORDER BY at DESC LIMIT 20`. The answers were right, but the time grew with the
  table: two ranges of the primary key took 2.6 seconds in 1.6 million rows, and an `UPDATE` locked every row. Now each arm is
  read by its key ([doc 08](08-sql-and-restore.md)). In 0.1.0 and 0.1.1 write `IN` where it says the same, or one query for each
  arm, put together with `UNION`. Still read whole: an arm without a key, or with `<>` or a function of the column (and `IS NULL`, before 0.1.6).
  [or-keys.js](../compat/or-keys.js) compares random conditions with the same table without keys and with MySQL.

## Fixed in 0.1.1

Version 0.1.0 has these faults. Upgrading cannot undo a write: check rows already changed.

- **`nadb restore` could take the old table away and the row security with it.** If the new table was refused for a foreign key to a table that is
  not there, the old one was gone already; and a table with row security was made again without it, open to everyone with a grant. Now the old
  table stays until the new one is made, and one with row security or policies is not replaced: the report names it.
- **A data node needed much more memory than its cache, and the system could kill it at its limit.** Once the block cache is
  full and old blocks make way for new ones, 0.1.0 takes about 1.6 times what it counts for the cache. Seen in a test with a real
  application: 4 GB of memory, `--cache-mb 2048` (nadb allows up to three quarters without a word), and the leading node was killed
  three times in 25 minutes; MySQL did the same work in 2.3 GB. The other node took over each time, statements on their way got an
  error; every row we could check that had been confirmed was still there. **With 0.1.0 leave `--cache-mb` at its default (a quarter
  of the memory).** Since 0.1.1 the buffers are used again and the cache shrinks before the limit: with 768 MiB, where 0.1.0
  was killed, it ran 15 minutes and 11 million replaced blocks. After such a moment the cache stays small until the restart. A jump
  in memory faster than the check (four times a second) can still reach the limit. `nadb_resident_bytes` in `/metrics` shows the use.
  Reproduce on a disposable node with `scripts/cache-memory-test.js`.
- **A long SELECT could end with error 1053 after 120 seconds** even with every node healthy. The server stops
  waiting for the first answer on either data node's port. Its message about a possible lack of a majority is misleading.
  Ask in smaller parts along the primary key. Since 0.1.1 the wait no longer limits a read. Time spent computing
  rows also does not count against a client's delivery rate. KILL, `max_execution_time` and loss of leadership still
  interrupt reads. The regression test is [long-read-test.py](../scripts/long-read-test.py).
- **A data node that fell far behind could stay behind.** If it needs a whole copy, and its `term` in `nadb status` is higher
  than that of the leading node, it gets no copy and its `applied` stands still. No write is lost and no answer is
  wrong, but this node is no second copy meanwhile. Restarting the leading node ends it; a clean restart of the node
  that is behind may not. Found in the simulator only (7 of 600 seeds; none of them with the repair).
- **A node started within moments of a `kill -9` could refuse to start:** `a node is running with ...`. The old process has not let go of its
  files yet. Seen once in our Jepsen runs, two nodes stayed down. As a service it is started again after 2 seconds; with a
  script of your own, wait until the old process is gone, or try again. Since 0.1.1 `nadb serve` logs the wait once
  and retries for up to 10 seconds. If the directory is still locked it refuses to start. `nadb log cut` still refuses at once.

- **A strict `UPDATE` or `DELETE` with a value its date or time column cannot take ran and could empty the table.** On a `DATE`
  `d <> 20240513.5`, on a `TIME` `v < 'x'` or `v <> '25:61:00'` took every row with a value. MySQL refuses them (1292), nadb now too, with
  the same message. [refusals.js](../compat/refusals.js) asks such values again in every check.
- **A value made by a function that is no date or time did not stop a strict write,** as in `a = NULLIF(b, LOWER('NOPE'))`.
- **A date or time used as a number was read as its first digits only.** `DELETE FROM t WHERE NOT tm` also took `00:05:00`.
- **A numeric column compared with an ENUM in a mixed list could delete extra rows.**
  In `DELETE FROM r WHERE u IN (IFNULL(i,t), e)`, the label `'0'` of
  `e` could match a numeric zero even though its ENUM index is positive.
  The repair uses the index for this comparison. A transaction in
  [mixed comparisons](../compat/fixed/mixed.sql) checks the surviving keys.
- **The type of another result or bound could change a comparison.**
  For example, a range on `IFNULL(y,e)` with a YEAR and an ENUM could
  match a different set of rows after conversion to a common type.
  The same [regression cases](../compat/fixed/mixed.sql) cover the individual
  comparisons in CASE, temporal bounds and the values left after UPDATE.
- **The type of an unselected branch could change which rows matched.** Given `2024-5-6`,
  IF with a DECIMAL now compares
  the leading numbers of both date texts. COALESCE with a number and a text
  yields text even for the numeric alternative, so extracting minutes from an oversized time gives 59, as in MySQL 8;
  MySQL 9.7.4 gives 0, which makes it an open fault again.
- **A prepared range with a text column and a date column could take the wrong rows.**
  In 0.1.0, `DELETE FROM t WHERE NOT (? BETWEEN name AND day)` could take too many or too few rows.
  The repair compares moments or numbers according to the third operand. The tests
  `a_date_and_a_text_column_in_one_range` and `a_range_after_its_table_changed` cover operand
  order, a change to the table, and a parameter given values of different types.
- **Mixed text and numeric branches could take the wrong rows.** In 0.1.0, `DELETE FROM t WHERE IFNULL(name, 0) = 'x'`
  also deletes rows with a NULL name. Use `IFNULL(name, '0')` in that release. The repair gives `IFNULL`,
  `COALESCE`, `IF` and `CASE` one result type for text comparisons. The test
  `one_of_several_values_is_of_the_type_of_all` checks equality, ranges, groups and joins.
- **A date or time in `NULLIF` and a parameter beside a `YEAR` could select extra rows.** In 0.1.0,
  `NULLIF(d, 0) = 2024` could match dates throughout 2024. A prepared `NULLIF(tm, ?) IS NOT NULL` given 5
  could include `00:00:05`. The repair compares the operands as for equality and keeps the numeric or text
  interpretation needed on the next execution. `kept_nullif_comparisons` checks the rows left after each
  DELETE, including a text after a number in `IFNULL(NULLIF(y, 0), ?)`.

## Fixed in 0.1.0

- **Versions before 0.1.0 can lose confirmed writes: please upgrade,** in the order under "Upgrading". (1) With damaged or
  missing files a node started all the same, as if it had never had what was in them; with another node down or behind,
  confirmed writes were gone without an error (played with real servers: 20 confirmed rows, 3 of 3 runs). It refuses now. (2) When the leading node changed while another node
  copied the whole state, and the new leading node then failed as well, a confirmed write could be lost (3 of 3 clusters whose copy was slowed down on purpose). (3) With three
  data nodes, one of them lost and another in need of a whole copy, a new leading node could refuse to send it. Nothing
  was confirmed for some time (between 4 and 74 s in three tests on real servers; 1 to 2 s now), and no write was lost by it. Found in our tests, not reported from a running cluster.
- **Versions without the read lease (before 29 December 2026, 05:45 UTC) can answer with old data: please upgrade, in the order under "Upgrading".** When the leading node
  (the Peacekeeper) was frozen or cut off and woke up after another node had taken over, it could still answer from
  its old state, `SELECT ... FOR UPDATE`, "0 rows changed" and "duplicate entry" included. Confirmed writes were not
  lost by it. Side by side on one busy machine, a frozen Peacekeeper and 12 reads waiting for it: the version before
  gave old answers in 22 of 60 clusters, this one in 0 of 60, with all 720 reads answered. A node now answers only
  while a majority has promised it not to elect another. That rests on clocks: no node's clock may run twice as
  fast as another's, and **a virtual machine that is paused or moved while its clock stands still is not covered**: stop
  the node first. How it works, what it does not cover and how to repeat each test: [docs/16](16-read-lease.md).
  Our full Jepsen set on 0.1.0 found no old answer.
- **The read lease of the versions before 0.1.0 had a gap: in a rare moment an old answer was still possible.** A node
  that had just asked whether it may stand for election could hear the old Peacekeeper again, promise it not to elect
  another, and go on with the election all the same when the answer came. The old one, cut off again in that moment, could
  answer from its old state for half an election timeout at most. Found on 29 December 2026 by reading the code and then
  shown in a test of the protocol, at default settings; not seen on running servers. A node started again with less than
  half the `--election-ms` could do so for longer. Fixed: a node that has promised gives no vote, itself included.
- **Versions before 0.1.0 can have run pieces of a dump that `nadb restore` loaded.** Of stored procedures, functions, events
  and some triggers, pieces of the body ran as statements: an `INSERT` put its row in, a `DROP TABLE` took a table away. A plain
  `mysqldump` was enough if a trigger had a `/* comment */` in its body. Whole tables with a text in a `CHECK`, a generated
  column or an expression default were left out (NOT CREATED in the report). `SET sql_mode` in a file was passed over: with
  `NO_BACKSLASH_ESCAPES` a text with a backslash was stored changed, and called identical; what `mysqldump` writes by itself
  is not hit by that. Fixed, but not in what is loaded already: if you loaded such a dump, load it again into an empty cluster.
- **Versions before 0.1.0 can write other rows with a prepared statement.** Four ways, fixed (a fifth, with `IF`, is still open). If any table
  was made, altered or dropped between its prepare and its run, a parameter inside `COALESCE`, `IF` or `LEAST` was taken
  as it was sent: `DELETE ... WHERE COALESCE(d, ?) = '2024-05-06'` given `2024-5-6` deleted nothing, MySQL 4 rows, and
  `DELETE ... WHERE IF(g = 1, ?, i) = 0` given `b-7` deleted 4 rows, MySQL refuses it. After `USE` it ran in the new
  database and not in the one it was prepared in. And one prepared through a view, whose column was then made a
  `VARCHAR`, gone for a moment and back, could compare texts and not numbers on a node that follows: `v <> ?` with `'007'`
  also deleted the row with `7`. And one prepared beside a `DATE`, `DATETIME` or `TIME` column that was then made a `VARCHAR`
  compared texts: `DELETE ... WHERE d <> ?` given `2024-5-6` also deleted the rows of that day. What was written so
  stays: look at such rows if tables changed while programs ran.
- **Versions before 29 December 2026 lost the keys on `a` in `ALTER TABLE t DROP COLUMN a, ADD COLUMN a ...`,** a
  `UNIQUE` one too, and duplicates were stored from then on. Fixed, but a lost key does not come back by itself:
  how to look for it and put it back is in [doc 10](10-mysql-protocol.md), "ALTER TABLE".
- **Versions before 0.1.0 can delete too much with `TIME IN (SELECT text ...)`:** they compare as times, MySQL
  as texts, and so find rows that are not equal. Fixed.
- **Versions before 0.1.0 read the parameter of `? BETWEEN text AND number` as a text.** MySQL compares all three as numbers; a
  `DELETE` took other rows, too many as well.
- **`ALTER VIEW` in versions before 0.1.0 can let people read what they have no right to.** It forgot
  `SQL SECURITY INVOKER` and the `DEFINER` of the view: from then on everyone who may read the view read with the
  rights of whoever altered it. Fixed: it keeps both, as in MySQL. The upgrade does not repair a view that was altered
  before, for nadb no longer knows what it said. Look at every such view with `SHOW CREATE VIEW`, and say it anew where
  it is wrong: `ALTER DEFINER = ... SQL SECURITY INVOKER VIEW v AS SELECT ...`.
- **Versions before 0.1.0 took a table with the same name twice,** `CREATE TABLE t (a INT, a INT)`, and lost
  the value of the second column: `1, 2` was stored as `1, 1`. Now refused with 1060, as in MySQL. A table made that way
  still opens; make it again.
