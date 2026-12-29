# ALTER VIEW keeps the definer, the SQL SECURITY and the ALGORITHM it does not name

A view reads with the rights of its definer, or, with SQL SECURITY INVOKER, of who asks. Before the repair a plain ALTER VIEW made it one of whoever altered it, with SQL SECURITY DEFINER: after an administrator altered it, everyone who may read the view read with his rights. CREATE OR REPLACE VIEW does start anew, in both.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from 8288645, 2026-12-29T07:16Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, x INT)` | ok | ok |
| 2 | A | `CREATE ALGORITHM = TEMPTABLE DEFINER = 'someone'@'%' SQL SECURITY INVOKER VIEW v AS SELECT id FROM t` | ok | ok |
| 3 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | someone@%, INVOKER, NONE, NO | someone@%, INVOKER, NONE, NO |
| 4 | A | `ALTER VIEW v AS SELECT x FROM t` | ok | ok |
| 5 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | someone@%, INVOKER, NONE, NO | someone@%, INVOKER, NONE, NO |
| 6 | A | `ALTER SQL SECURITY DEFINER VIEW v AS SELECT x FROM t` | ok | ok |
| 7 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | someone@%, DEFINER, NONE, NO | someone@%, DEFINER, NONE, NO |
| 8 | A | `ALTER ALGORITHM = MERGE DEFINER = 'another'@'%' VIEW v AS SELECT id FROM t` | ok | ok |
| 9 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | another@%, DEFINER, NONE, YES | another@%, DEFINER, NONE, YES |
| 10 | A | `ALTER DEFINER = CURRENT_USER VIEW v AS SELECT x FROM t` | ok | ok |
| 11 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | the one logged in, DEFINER, NONE, YES | the one logged in, DEFINER, NONE, YES |
| 12 | A | `CREATE OR REPLACE DEFINER = 'someone'@'%' SQL SECURITY INVOKER VIEW v AS SELECT x FROM t WITH CASCADED CHECK OPTION` | ok | ok |
| 13 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | someone@%, INVOKER, CASCADED, YES | someone@%, INVOKER, CASCADED, YES |
| 14 | A | `CREATE OR REPLACE VIEW v AS SELECT x FROM t` | ok | ok |
| 15 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | the one logged in, DEFINER, NONE, YES | the one logged in, DEFINER, NONE, YES |

We have not found this in MySQL's manual; the proof is the run above.
