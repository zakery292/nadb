# Bytes in JSON (JSON_ARRAY, JSON_OBJECT, JSON_ARRAYAGG of a VARBINARY or BLOB): refused

MySQL keeps them as base64.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4, 5, 6.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (b VARBINARY(9), j JSON)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (x'4142', NULL)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT CAST(JSON_ARRAY(b) AS CHAR) FROM t` | ERROR 3144: Cannot create a JSON value from a string with CHARACTER SET 'binary'. | ["base64:type15:QUI="] |
| 4 | A | `SELECT CAST(JSON_ARRAYAGG(b) AS CHAR) FROM t` | ERROR 3144: Cannot create a JSON value from a string with CHARACTER SET 'binary'. | ["base64:type15:QUI="] |
| 5 | A | `UPDATE t SET j = JSON_OBJECT('b', b)` | ERROR 3144: Cannot create a JSON value from a string with CHARACTER SET 'binary'. | ok, 1 row(s) |
| 6 | A | `SELECT CAST(j AS CHAR) FROM t` | null | {"b": "base64:type15:QUI="} |

We have not found this in MySQL's manual; the proof is the run above.
