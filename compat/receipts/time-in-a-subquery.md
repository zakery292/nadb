# TIME IN (SELECT text) compares texts, as a join does

'10:00:00' is not '10:0'. With IN and a subquery nadb compared them as times until 29 December 2026: it found, and DELETED, rows that are not equal.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit d0d24c2, 2026-12-29T02:55Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME)` | ok | ok |
| 2 | A | `CREATE TABLE u (s VARCHAR(30))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, '10:00:00'), (2, '09:30:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 4 | A | `INSERT INTO u VALUES ('10:0'), ('09:30:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `SELECT t.id FROM t JOIN u ON t.tm = u.s` | 2 | 2 |
| 6 | A | `SELECT id FROM t WHERE tm IN (SELECT s FROM u) ORDER BY id` | 2 | 2 |
| 7 | A | `DELETE FROM t WHERE tm IN (SELECT s FROM u)` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `SELECT id FROM t` | 1 | 1 |

We have not found this in MySQL's manual; the proof is the run above.
