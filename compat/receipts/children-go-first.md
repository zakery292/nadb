# DELETE of parent and child in one statement: MySQL refuses or not, by the order its optimizer takes the tables in

nadb deletes the rows of the child first and always succeeds. MySQL deletes such a pair in step 5, where STRAIGHT_JOIN gives the order, and refuses the next one in step 6. The manual: "the MySQL optimizer might process tables in an order that differs from that of their parent/child relationship. In this case, the statement fails and rolls back."

**Claim: they differ: either is allowed.** Steps that differ: 6. MySQL itself gives nadb's answer of step 6 in step 5.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY)` | ok | ok |
| 2 | A | `CREATE TABLE c (id INT PRIMARY KEY, pid INT, FOREIGN KEY (pid) REFERENCES p (id))` | ok | ok |
| 3 | A | `INSERT INTO p VALUES (1), (2)` | ok, 2 row(s) | ok, 2 row(s) |
| 4 | A | `INSERT INTO c VALUES (1, 1), (2, 2)` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `DELETE p, c FROM c STRAIGHT_JOIN p ON c.pid = p.id WHERE p.id = 2` | ok, 2 row(s) | ok, 2 row(s) |
| 6 | A | `DELETE p, c FROM p JOIN c ON c.pid = p.id WHERE p.id = 1` | ok, 2 row(s) | ERROR 1451: Cannot delete or update a parent row: a foreign key constraint fails (`nadb_receipt`.`c`, CONSTRAINT `c_ibfk_1` FOREIGN KEY (`pid`) REFERENCES `p` (`id`)) |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/delete.html
