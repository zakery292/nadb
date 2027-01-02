# 20. Stored procedures

Status: built, new in 0.1.6; **0.1.5 has no procedures** and refuses them. Procedures only: [stored functions](21-functions.md) and [events](22-events.md) have pages of their own. What is said of MySQL here was tried on 9.7.4 on 1 January 2027, unless it says "not tried".

**To use them** nothing has to be switched on, but every node with data has to run 0.1.6 and be up when a procedure is made (section 5). An example, for the `mysql` client:

```sql
CREATE TABLE orders (id INT PRIMARY KEY, qty INT);

DELIMITER //
CREATE PROCEDURE add_order(IN p_id INT, IN p_qty INT, OUT p_total INT)
BEGIN
  DECLARE EXIT HANDLER FOR SQLEXCEPTION
  BEGIN
    ROLLBACK;
    RESIGNAL;
  END;
  START TRANSACTION;
  INSERT INTO orders (id, qty) VALUES (p_id, p_qty);
  SELECT SUM(qty) INTO p_total FROM orders;
  COMMIT;
END//
DELIMITER ;

CALL add_order(1, 5, @total);
SELECT @total;
```

## 1. What is in

```sql
CREATE [DEFINER = account] PROCEDURE [IF NOT EXISTS] [db.]name ([IN | OUT | INOUT] parameter type, ...)
  [COMMENT '...'] [LANGUAGE SQL] [[NOT] DETERMINISTIC]
  [CONTAINS SQL | NO SQL | READS SQL DATA | MODIFIES SQL DATA] [SQL SECURITY {DEFINER | INVOKER}]
  body
DROP PROCEDURE [IF EXISTS] [db.]name
CALL [db.]name[(value, ...)]
SHOW CREATE PROCEDURE name      SHOW PROCEDURE STATUS [LIKE ... | WHERE ...]
information_schema.ROUTINES and PARAMETERS
```

The body is one statement or a `BEGIN ... END` with any number of these:

| Statement | Remark |
|---|---|
| `DECLARE variable type [DEFAULT ...]`, `SET variable = ...` | also several in one `SET`, mixed with `@variables` |
| `SELECT`, `SHOW` | each answers to the client with a result set of its own |
| `SELECT ... INTO variable or @variable, ...` | no row: warning 1329 and the variables stay; several rows: 1172 |
| `INSERT`, `REPLACE`, `UPDATE`, `DELETE`, `TRUNCATE` | all forms nadb runs |
| `IF`, `CASE`, `WHILE`, `REPEAT`, `LOOP`, `LEAVE`, `ITERATE`, labels | |
| `DECLARE ... CURSOR`, `OPEN`, `FETCH`, `CLOSE` | the rows are read at `OPEN` and kept |
| `DECLARE ... HANDLER`, `DECLARE ... CONDITION`, `SIGNAL`, `RESIGNAL`, `GET DIAGNOSTICS` | `CONTINUE` and `EXIT`; for a number, `SQLSTATE`, a named condition, `SQLWARNING`, `NOT FOUND`, `SQLEXCEPTION` |
| `START TRANSACTION`, `COMMIT`, `ROLLBACK`, `SAVEPOINT` and the like | |
| `CREATE`, `ALTER`, `DROP`, `RENAME` of a table, view or index | commit first, as outside |
| `CALL` | at most 16 deep; a procedure that calls itself, also by way of others: 1456, as MySQL does by default |
| `PREPARE`, `EXECUTE`, `DEALLOCATE`, `DO`, `SET @x`, `SET SESSION ...` | |

Variables stand wherever a value can, in subqueries and in `LIMIT` too. A variable goes before a column of the same name, as in MySQL.

**Refused at `CREATE PROCEDURE`, with the statement named:** statements about accounts and rights, `CREATE` of another trigger or procedure (1303), `USE`, `LOCK TABLES`
and `LOAD DATA` (1314), `RETURN` (1313), `SELECT ... INTO OUTFILE`, and all that nadb does not run outside (1235, with what to do instead). `ALTER PROCEDURE`: 1235.
An event made in a body: 1576. `GRANT ... ON PROCEDURE`: 1064; rights are given on a database or on all. Nothing is kept that would fail for a reason nadb knows at `CREATE`. A table that is not there is an error when the statement runs (1146), as in MySQL.

`DELIMITER` is a word of the `mysql` client, not of the server.

## 2. How a CALL runs

**On the node that the client is connected to, statement by statement.** A trigger's body runs on the Peacekeeper inside one statement. A procedure cannot: it may
`COMMIT`, and it sends rows to the client on its way. So each statement of the body goes the way it would go had the client sent it: the same
parser, the same rights, the same locks, the same log entries. Nothing in consensus, storage or the log is new. The language around the statements (variables,
loops, handlers) is worked out on the connection's own thread. The event loop takes no part in it.

1. The node asks for the definition. That asks for the right to run it, and is answered by the newest catalog.
2. The arguments are worked out and turned into the types of the parameters.
3. The body runs. A variable is put into the statement's text as a literal of its type, in the way `@variables` are.
4. `OUT` and `INOUT` parameters are written back, if the body did not end with an error.
5. The client gets OK with the row count of the last statement, as from MySQL.

**Transactions.** Each statement is one of the session's transaction. With autocommit on and no open transaction each commits by itself: a CALL is not one
transaction, in nadb as in MySQL. Who wants all or nothing writes `START TRANSACTION` ... `COMMIT` around the CALL or in the body.

**Answers.** Every result set goes out as it is ready, with the mark that more follows, and OK at the end. With a prepared CALL the `OUT` and `INOUT` parameters that were sent as `?` come as one more row before
that OK, marked as MySQL marks it. A client that did not say it reads several result sets gets 1312.

**The session around it.** The body's own database is the procedure's, and its `sql_mode` is the one it was made in. Both are as before when the CALL ends, whatever the body set.

**Rights.** `EXECUTE` to run it, `CREATE ROUTINE` to make one, `ALTER ROUTINE` to drop one: on a database or on all. The definer needs no right to run, see or drop a procedure of its own (MySQL gives these to whoever made it).
To name another account as the definer takes `CREATE USER`. The text is shown to who may make or drop procedures there, and to the definer.
With `SQL SECURITY DEFINER` (also if nothing is said) each statement is asked for with the definer's rights and default roles, and `CURRENT_USER()` is the definer; with `INVOKER` the caller's. `USER()` is always the client's.
The account of the connection is looked at before each statement too: one that is dropped while a CALL runs ends it. A definer that does not exist: 1449. A definer who is under a row policy, or a session with a token: 1235 until
it is settled whose policies count.

## 3. When the Peacekeeper changes during a CALL

Each statement of the body is confirmed by itself, by the same rules as outside ([doc 10](10-mysql-protocol.md)). So:

- **A CALL is never run again by nadb.** Not as a whole and not in part. A statement that surely did not run is sent again by itself, as today. One that may have run is not, and the CALL
  ends with the error that says so.
- A lost transaction is lost whole. The CALL ends with the error, unless a handler of the body catches it. What earlier transactions of the same CALL committed stays.
- **Three errors are not caught by any handler:** that it is not known whether the statement ran (1053), that it was stopped with `KILL` (1317), and that its time was over (3024).
  Else a `CONTINUE HANDLER FOR SQLEXCEPTION` would go on as if nothing had been written, and might write it again.
- **A handler that takes 1213 goes on outside the transaction.** If the leader is killed inside a transaction of the body, the next statement gets 1213 and all of the transaction is gone.
  If a `CONTINUE HANDLER` takes that (for 1213, `SQLSTATE '40001'` or `SQLEXCEPTION`), the statements behind it run with no transaction open: with autocommit on, a later `INSERT` commits by itself, a later
  `COMMIT` has nothing to do, and the CALL says OK, though the first half is missing. MySQL 9.7.4 does the same after a deadlock of its own (tried: the row written before is gone, the one written
  after is there for others at once, the CALL says OK, a `ROLLBACK` takes nothing back). In nadb a change of leader is one more cause for it. Who wants all or nothing uses an `EXIT HANDLER` with `ROLLBACK` and `RESIGNAL`, or none.
- An error after a part of a result set went to the client ends the whole CALL. No handler takes it, in an outer procedure neither: nothing else can follow on the connection.
- Result sets that were sent stay with the client. They say what was read, not that all after them was done: only the last OK says that.

A client that runs a CALL again after an error does what it does with any run of several statements: it has to know whether it may. One transaction around it makes that
simple.

## 4. Limits

| What | Limit |
|---|---|
| Rounds of a loop, statements of a CALL | None, as in MySQL. Each statement has its own time limit. Between two rounds the thread looks whether it was stopped with `KILL`, or its client is gone. |
| Calls within calls | 16, then 1456 |
| All variables of a connection, its procedures' with them | 16 MiB, then 1038 |
| Rows of the open cursors | Counted as results are; past that, 1038 |
| A body | What fits into one statement |

Loops cost the connection's thread, not the cluster: 1,000 `INSERT`s in a loop are 1,000 writes to the log, each waited for. Inside a transaction they are one.

## 5. Where it is kept, upgrade and going back

One entry of the catalog for each procedure: its name, definer, `sql_mode`, time, parameters, and text as the client wrote it. It stands among those of the views and triggers, under a name that neither can have, and is read once when the
catalog is loaded. Names are the same in any case (`P` and `p`), as in MySQL. `DROP DATABASE` takes the procedures along.

| Situation | What happens |
|---|---|
| Some data node runs 0.1.5 or older, or is down | `CREATE PROCEDURE` is refused (1235) and names the node (`FEATURE_PROCEDURES`, asked as for triggers in [doc 14](14-triggers.md), section 5). While a node of 0.1.5 leads, the error names no node. All else as before. |
| All on 0.1.6, a procedure made, one node put back to 0.1.5 | It follows. It cannot read the catalog, so it ends when it is elected, and runs no statement. |
| All are to go back | Drop all procedures first. |

An older node could do no harm by leading, as it would with triggers: no write needs a procedure. But it would drop rows of rights it does not know, and lose the procedures of a database
that is dropped. So it is kept out in the same way.

`EXECUTE`, `CREATE ROUTINE` and `ALTER ROUTINE` are new in 0.1.6; `SHOW PRIVILEGES` does not list them yet. Accounts that hold `ALL` at a level get them there, nobody else. What is missing beside all others is kept as a mark, as for `TRIGGER`.

**Dumps.** `mysqldump` leaves procedures out unless it is given `--routines`. With it, it writes the procedures of nadb, and a dump of MySQL's loads with the `mysql` client and with `nadb restore`. One that nadb refuses is named in the report and the exit code is 1.

## 6. Where nadb differs from MySQL on purpose

- A cursor reads its rows at `OPEN`. MySQL may see later changes of the table, or not: it leaves that open.
- `max_sp_recursion_depth` is always 0: `SET` to another number is refused (1235).
- The three errors of section 3 pass every handler. In MySQL a `CONTINUE HANDLER FOR SQLEXCEPTION` also takes 1317: after `KILL QUERY` the body goes on, and a loop
  may never end. In nadb the CALL ends.
- A variable of a type such as `INT` is answered as `BIGINT`, since it stands in the statement as a number. The value is the same.
- `SIGNAL` and `RESIGNAL` run in a body only. Sent by itself, `SIGNAL` is refused (1235).
- `SELECT @a := ...` in a body is refused (1235): write `SELECT ... INTO @a` or `SET`.
- `SELECT ... INTO` of a value that does not fit warns (1292) where MySQL in strict mode gives an error.
- `GET DIAGNOSTICS` knows `NUMBER`, `ROW_COUNT`, `RETURNED_SQLSTATE`, `MYSQL_ERRNO` and `MESSAGE_TEXT`. `SHOW WARNINGS` in a body is refused.
- A mistake in the syntax of a body is told as 1235 with the place, not as 1064.
- `DECLARE v CHAR(5) COLLATE ...` without a `CHARACTER SET` is taken. MySQL refuses it.
- The title of a column that is only a variable with an odd name is shown in backticks, also where `ANSI_QUOTES` had it written in `"`.
- `CALL` has to be the first word of the statement: with a comment before it, it is refused (1235). MySQL takes it.
- `EXECUTE ... USING` as a statement (not the drivers' way) gives no value back for a `?` of an `OUT` parameter: 1414. Use `@variables`.
- In the row of the `OUT` parameters the last status says that an OK follows. MySQL does not say it there, and some drivers lose the connection by that.

## 7. Tests

`crates/nadb-sql/src/procedure_tests.rs` (reading), `procs_tests.rs` (what is kept reads back), `crates/nadb/tests/one_statement.rs` (what a client reads when a CALL breaks off or does not begin), `compat/procedures.js` (beside MySQL 9.7.4: answers, errors, row counts, drivers' prepared CALL), `scripts/procedures-kill.js` (a leader killed during CALLs, three nodes).
