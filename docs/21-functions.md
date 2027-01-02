# 21. Stored functions

Status: built, new in 0.1.8; **0.1.7 and older have no stored functions** and refuse them. Functions that read, not functions that write. What is said of MySQL here was tried on 9.7.4 on 2 January 2027, unless it says "not tried".

**To use them** nothing has to be switched on, but every node with data has to run 0.1.8 and be up when a function is made (section 5). An example, for the `mysql` client:

```sql
CREATE TABLE orders (id INT PRIMARY KEY, customer INT, total DECIMAL(10,2));

DELIMITER //
CREATE FUNCTION spent(c INT) RETURNS DECIMAL(10,2) READS SQL DATA
BEGIN
  DECLARE s DECIMAL(10,2);
  SELECT SUM(total) INTO s FROM orders WHERE customer = c;
  RETURN IFNULL(s, 0);
END//
DELIMITER ;

SELECT spent(1);
```

## 1. What is in

```sql
CREATE [DEFINER = account] FUNCTION [IF NOT EXISTS] [db.]name (parameter type, ...) RETURNS type
  [COMMENT '...'] [LANGUAGE SQL] [[NOT] DETERMINISTIC]
  [CONTAINS SQL | NO SQL | READS SQL DATA | MODIFIES SQL DATA] [SQL SECURITY {DEFINER | INVOKER}]
  body
DROP FUNCTION [IF EXISTS] [db.]name
SHOW CREATE FUNCTION name      SHOW FUNCTION STATUS [LIKE ... | WHERE ...]
information_schema.ROUTINES and PARAMETERS
```

A function may be called wherever a value may stand: in `SELECT`, `WHERE`, `ON`, `GROUP BY`, `HAVING`, `ORDER BY`, in the values of `INSERT`, `REPLACE`, `UPDATE`, `DELETE`, in `SET @x = ...`, `DO` and the arguments of `CALL`, in views, procedures, triggers and other functions.

A body is one `RETURN`, or a `BEGIN ... END` with these of a [procedure](20-procedures.md): `DECLARE` of variables, conditions, cursors and handlers, `SET` of variables, `SELECT ... INTO` variables, `IF`, `CASE`, `WHILE`, `REPEAT`, `LOOP`, `LEAVE`, `ITERATE`, `OPEN`, `FETCH`, `CLOSE`, `SIGNAL`, `RESIGNAL`, `GET DIAGNOSTICS`, and `RETURN`.

**Refused at `CREATE FUNCTION`, with the thing named:**

| What | Error |
|---|---|
| `INSERT`, `UPDATE`, `DELETE`, `REPLACE`, `CALL` in a function: **one that writes is not in yet** | 1235 |
| `@variables`, `@@settings` and `SET SESSION` in a function | 1235 |
| `SLEEP`, `GET_LOCK` and its like, `ROW_COUNT()`, `FOUND_ROWS()`, `LAST_INSERT_ID(n)` | 1235 |
| `SELECT ... FOR UPDATE` or `FOR SHARE`, temporary tables | 1235 |
| `RETURNS ENUM(...)` or `SET(...)` | 1235 |
| A `SELECT` or `SHOW` that would answer to the client | 1415, as MySQL |
| `COMMIT`, `CREATE TABLE` and all that commits, `PREPARE` | 1422, 1336, as MySQL |
| No `RETURN` at all | 1320, as MySQL |
| `CREATE FUNCTION ... SONAME` (a library), `ALTER FUNCTION` | 1235 |

A function cannot stand in a generated column, a `DEFAULT`, a `CHECK` or an index (3763, 3770, 3814), as in MySQL. `GRANT ... ON FUNCTION`: 1064; rights are given on a database or on all.

A function and a built-in one of the same name: the built-in one is called, unless the database is written before it (`shop.upper(x)`). MySQL says so when the function is made (note 1585), and nadb too.

## 2. What a function sees

**It reads what the statement that calls it reads.** The same moment of the data, with what the transaction wrote before, on whichever node the client is connected to. It is a part of the statement: nothing of it goes to another node or to the log by itself. An `UPDATE` puts into the log the values that came out, not the call, so every node gets the same rows, also from a function with `RAND()` or `UUID()`.

**In a write, it sees the table as the trigger bodies do: with the rows that the same statement has already changed.** MySQL lets a function see these too, in the order in which it happens to write. nadb takes no chance there:

- A write of one row whose function reads the table that is written: runs.
- A write of several rows whose function reads that table: refused (1235), once the function has read it again after a change. Write the value into a variable first (`SET @n = count_all(); UPDATE ...`).
- All functions that read other tables: run.

**How often it is called.** Once for each row, and each time it stands in the statement. One case is different: a `DETERMINISTIC` function with nothing but constants as arguments is worked out once for a statement, and its value is used to look into an index (`WHERE id = next_id(5)`). The word alone decides, as in MySQL. A function without it, and every one that is given a column, is never taken for a constant, and its answer is never kept for the next statement.

**The session around it.** The database of a body is the function's own, and its `sql_mode` is the one it was made in. Nothing that it does shows outside: no warnings of its own, no `LAST_INSERT_ID()`, no row count.

**In a transaction** that reads an older moment, the functions are those of now, as its accounts and rights are. What they read is of that moment.

**Rights.** `EXECUTE` to call it, asked before the statement runs and for every call in it, `CREATE ROUTINE` to make one, `ALTER ROUTINE` to drop one: on a database or on all. With `SQL SECURITY DEFINER` (also if nothing is said) a body reads with the definer's rights, with `INVOKER` with those of whoever runs the statement. A view asks `EXECUTE` of whom it runs for, and says 1356 if that fails. A definer that does not exist: 1449. **Row policies:** a body may not read a table whose row policies hold the account it runs as, directly, through a view or through another function (1235, and no rows). That account is the definer, or with `INVOKER` the caller. A definer who is above the policies reads all rows, whoever calls. Other tables and other functions are not touched by it.

## 3. Time and limits

| What | Limit |
|---|---|
| A function that calls itself, also by way of others | 1424, as MySQL |
| Functions within functions | 16, then 1456 |
| Time, in a statement that reads | That of the statement: `max_execution_time`, `KILL QUERY`. Asked at every step of a body |
| Time, in a statement that writes | 10 seconds for a call, then 3024, and nothing is written: other writes wait for it meanwhile. `KILL QUERY` ends it as well |
| Variables of a call | 16 MiB, then 1038 |

A statement with a function goes the long way in nadb: no prepared shortcut, no answer kept, no work split over several threads. It takes that way on a worker, not on the event loop. Measured beside MySQL 9.7.4 on one busy machine, 10,000 calls in one `SELECT`: `RETURN x + 1` 31 ms (MySQL 17), `CONCAT(UPPER(s), ...)` 320 ms (23), a `SELECT` of one row by its key 690 ms (107). A loop that counts whole numbers, 100,000 rounds: 46 ms (98). So work out texts in the statement itself where many rows go through, and join instead of reading a row for each row.

## 4. Where nadb differs from MySQL on purpose

- A number that is out of range or cannot be read on its way into the result is an error as in MySQL, but names the function alone (`for column 'f' at row 1`). MySQL writes the whole call there if it stands in the select list.
- Rounding a `DECIMAL` on its way out of a function gives no note 1265.
- `EXPLAIN` does not show that a `DETERMINISTIC` function of constants is looked up in an index, as with any subquery. It is.
- `BIGINT value is out of range in '...'` shows the values, not the names of the variables.
- `CHAR(5) COLLATE ...` without a `CHARACTER SET` is taken as a parameter. MySQL refuses it.
- MySQL asks for `SUPER` or `log_bin_trust_function_creators` to make a function while its binary log is on, and refuses one that says none of `DETERMINISTIC`, `NO SQL` and `READS SQL DATA` (from its manual, not tried). nadb does not: its log holds rows.
- Whoever makes a function gets no rights on it for that (MySQL gives `EXECUTE` and `ALTER ROUTINE`), but the definer needs none.

## 5. Where it is kept, upgrade and going back

One entry of the catalog for each function, next to those of the procedures: its name, definer, `sql_mode`, time, parameters, type, and text as the client wrote it. A procedure may have the same name. `DROP DATABASE` takes the functions along.

| Situation | What happens |
|---|---|
| Some data node runs 0.1.7 or older, or is down | `CREATE FUNCTION` is refused (1235) and names the node (`FEATURE_FUNCTIONS_EVENTS`, asked as for triggers in [doc 14](14-triggers.md), section 5). All else as before. |
| All on 0.1.8, a function made, one node put back to 0.1.7 | It follows. It cannot read the catalog, so it ends when it is elected, and runs no statement. Tried with a program of 0.1.7. |
| All are to go back | Drop all functions first. |

**Dumps.** `mysqldump` leaves functions out unless it is given `--routines`. With it, it writes the functions of nadb, and a dump of MySQL's loads with the `mysql` client and with `nadb restore`. One that nadb refuses, such as one that writes, is named in the report and the exit code is 1.

## 6. Scheduled events

They have a page of their own: [doc 22](22-events.md).

## 7. Tests

`crates/nadb-sql/src/functions_tests.rs` (what a function does in a statement), `access.rs` (`EXECUTE` wherever a call stands), `crates/nadb/tests/restore.rs` (functions of a dump), `compat/functions.js` (beside MySQL 9.7.4: answers, titles, types, errors, warnings and rows, as text and prepared).
