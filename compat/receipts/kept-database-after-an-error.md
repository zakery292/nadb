# A prepared statement whose table is dropped and made again writes to the database it was prepared in

Prepared in nadb_receipt, run (1146) and run again while another database is chosen that has the same table. After the error nadb took the database chosen by then: it changed the row of the other one (step 20).

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T04:47Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 7)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `DROP DATABASE IF EXISTS nadb_receipt_b` | ok | ok |
| 4 | A | `CREATE DATABASE nadb_receipt_b` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `CREATE TABLE nadb_receipt_b.t (id INT PRIMARY KEY, v INT)` | ok | ok |
| 6 | A | `INSERT INTO nadb_receipt_b.t VALUES (1, 9)` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `prepare s: UPDATE t SET v = v + 100 WHERE id = 1` | ok | ok |
| 8 | A | `prepare w: UPDATE t SET v = v + ? WHERE id = 1` | ok | ok |
| 9 | A | `PREPARE p FROM 'UPDATE t SET v = v + 100 WHERE id = 1'` | ok | ok |
| 10 | A | `USE nadb_receipt_b` | ok | ok |
| 11 | A | `DROP TABLE nadb_receipt.t` | ok | ok |
| 12 | A | `execute s []` | ERROR 1146: Table 'nadb_receipt.t' doesn't exist | ERROR 1146: Table 'nadb_receipt.t' doesn't exist |
| 13 | A | `execute w [100]` | ERROR 1146: Table 'nadb_receipt.t' doesn't exist | ERROR 1146: Table 'nadb_receipt.t' doesn't exist |
| 14 | A | `EXECUTE p` | ERROR 1146: Table 'nadb_receipt.t' doesn't exist | ERROR 1146: Table 'nadb_receipt.t' doesn't exist |
| 15 | A | `CREATE TABLE nadb_receipt.t (id INT PRIMARY KEY, v INT)` | ok | ok |
| 16 | A | `INSERT INTO nadb_receipt.t VALUES (1, 11)` | ok, 1 row(s) | ok, 1 row(s) |
| 17 | A | `execute s []` | ok, 1 row(s) | ok, 1 row(s) |
| 18 | A | `execute w [100]` | ok, 1 row(s) | ok, 1 row(s) |
| 19 | A | `EXECUTE p` | ok, 1 row(s) | ok, 1 row(s) |
| 20 | A | `SELECT v, (SELECT v FROM nadb_receipt_b.t) other FROM nadb_receipt.t` | 311, 9 | 311, 9 |
| 21 | A | `DROP DATABASE nadb_receipt_b` | ok, 1 row(s) | ok, 1 row(s) |

We have not found this in MySQL's manual; the proof is the run above.
