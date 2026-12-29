# JSON_ARRAY_INSERT(j, '$[0].a[5]', v) where j is an object: nothing is inserted

In JSON_SET and JSON_ARRAY_APPEND $[0] of an object is the object, in JSON_ARRAY_INSERT it is not. nadb took it for the object everywhere until 29 December 2026. Found by compare with another seed; our own cases had arrays there.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T09:09Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, j JSON)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '{"a": [1, 2]}'), (2, '[{"a": [1, 2]}]')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id, JSON_ARRAY_INSERT(j, '$[0].a[5]', 9) v, JSON_ARRAY_INSERT(j, '$.a[0]', 9) w FROM t ORDER BY id` | 1, {"a": [1, 2]}, {"a": [9, 1, 2]} / 2, [{"a": [1, 2, 9]}], [{"a": [1, 2]}] | 1, {"a": [1, 2]}, {"a": [9, 1, 2]} / 2, [{"a": [1, 2, 9]}], [{"a": [1, 2]}] |
| 4 | A | `SELECT JSON_SET(j, '$[0].a[5]', 9) v, JSON_ARRAY_APPEND(j, '$[0].a', 9) w FROM t WHERE id = 1` | {"a": [1, 2, 9]}, {"a": [1, 2, 9]} | {"a": [1, 2, 9]}, {"a": [1, 2, 9]} |

We have not found this in MySQL's manual; the proof is the run above.
