# 06 — Access control: users, grants, row policies

Status: layer 1 is built on the MySQL port (accounts, passwords, roles,
grants on tables and columns: doc 10), and so is layer 2 (row policies and
tokens, §3). Not built: any login on the console, the HTTP API and the internal
port, which row policies do not hold back either, and the offline feed (§4).
Status of the work: `ROADMAP.md`. The owner chose the layered approach: MySQL-style
users and grants first, then Postgres/Supabase-style row policies on top.

## 0. What nadb does and does not do

| nadb does | nadb does not |
|---|---|
| Hold users, roles, grants and policies, replicated like any data | Run sign-up, password reset, email, OAuth or social login |
| Check a password (MySQL wire) or verify a signed token (JWT) | Issue tokens to end users |
| Enforce grants on every statement and policies on every row | Decide *who* a person is in your product: that stays in your auth service |

Logins are an application concern, the same line as regions (doc 03).
For the reference application the identity service issues tokens; nadb only checks them.

## 1. Principals

- **User**: a name, one or more ways to authenticate, a set of roles, and
  optional limits (max connections, allowed source networks).
- **Role**: a named bundle of grants. Users get roles; roles can include
  roles (no cycles). MySQL 8 has the same model (`CREATE ROLE`, `GRANT role TO user`).
  Built as MySQL has it: a role is an account that cannot log in, active
  only when it is a default role or set by `SET ROLE` (doc 10).
- **Built-in roles** (not built; `ALL ON *.* WITH GRANT OPTION` is the
  administrator today):
  - `nadb_admin`: everything, including access-control changes. Bypasses row policies.
  - `nadb_replica`: used by nodes to talk to each other; no SQL access.
  - `public`: every user has it; holds nothing by default.

### Authentication methods

| Method | Used by | Notes |
|---|---|---|
| `caching_sha2_password` | MySQL clients and drivers (the reference application services today) | MySQL 8's default, so existing drivers work unchanged. Stored as a salted hash, never the password |
| `token` (JWT) | Services that act for a user, over the MySQL port | Beside an account, not instead of one: the service logs in with its password and sends the user's token with its statements (§3.3). A login with a token alone is not built |
| `cluster key` / mTLS | Node to node | Peer port refuses anything else (§6) |

A token's user does not need a stored row per person: the mapping says
"tokens from issuer X with `aud=myapp` are given the role `app_user`, and
`sub` becomes `session('user_id')`". Thousands of app users, one role.

## 2. Layer 1: grants (MySQL style)

Syntax follows MySQL so tools and habits carry over:

```sql
CREATE USER 'plants_svc' IDENTIFIED BY '...';
CREATE ROLE 'orders_rw';
GRANT SELECT, INSERT, UPDATE, DELETE ON app.orders TO 'orders_rw';
GRANT SELECT (id, name) ON app.users TO 'orders_rw';   -- column grant
GRANT 'orders_rw' TO 'plants_svc';
SET DEFAULT ROLE 'orders_rw' TO 'plants_svc';          -- else SET ROLE turns it on
REVOKE DELETE ON app.orders FROM 'orders_rw';
SHOW GRANTS FOR 'plants_svc';
```

Levels: global, database, table, column. Privileges: `SELECT`, `INSERT`,
`UPDATE`, `DELETE`, `CREATE`, `ALTER`, `DROP`, `INDEX`, `REFERENCES`,
`CREATE TEMPORARY TABLES` (global or database), `CREATE USER`, `GRANT OPTION`. Not built: the nadb-only `SUBSCRIBE` (may open
a change feed, doc 05) and `ACCESS_ADMIN`.

A column grant counts wherever a column is named: in the select list, `*`,
conditions, `GROUP BY`, `ORDER BY`, `HAVING`, window clauses, subqueries and
the columns a write sets. MySQL lets a forbidden column stand in a derived
table or CTE as long as nothing outside uses it; nadb refuses that (1143).

Deliberately **not** copied from MySQL:
- Host-qualified users (`'bob'@'10.%'`). Source-network limits are an
  attribute of the user instead, so `bob` is one user, not several.
- Implicit user creation by `GRANT`. A grant to an unknown user is an error.
- Anonymous users. None, ever.

## 3. Layer 2: row policies (Postgres / Supabase style)

The aim: a call that forgets `WHERE user_id = ...` still sees and changes only
the rows of the user it is made for, because the token it carries says who
that is.

### 3.1 Shape

```sql
ALTER TABLE timesheets ENABLE ROW SECURITY;   -- DISABLE | FORCE | NO FORCE

CREATE POLICY own_rows ON timesheets
  FOR ALL TO app_user                          -- AS RESTRICTIVE before FOR
  USING      (owner_id = session('user_id'))   -- which rows you can see / change
  WITH CHECK (owner_id = session('user_id'));  -- what you may write

ALTER POLICY own_rows ON timesheets USING (...);   -- also TO, WITH CHECK, RENAME TO
DROP POLICY own_rows ON timesheets;
SHOW POLICIES [ON timesheets];
```

- `USING` filters reads, and the rows `UPDATE` and `DELETE` can touch.
- `WITH CHECK` is tested on the row being written (insert, and the new
  version on update); left out, it is `USING`. A write that fails it is
  refused with 1369, never silently dropped, also with `IGNORE`.
- Several policies on one table and command combine with **OR** (any
  policy lets you in). `AS RESTRICTIVE` policies combine with **AND**, for
  rules that must always hold ("never rows with `deleted = 1`").
- **Default deny**: a table with row security on and no policy for you
  returns no rows and accepts no writes.
- Grants are checked first. A policy never grants what layer 1 refused.
- `TO` names roles (active ones, and the roles those hold) or accounts; left
  out, or `PUBLIC`: everybody.
- Only an administrator (`CREATE USER` on `*.*`) makes or changes policies:
  `ALTER` on the table is not enough, as services often hold it.

Who is not held to them:
- the cluster's own statements, and accounts with `BYPASS ROW SECURITY`
  (`ALTER USER svc BYPASS ROW SECURITY`, `NO BYPASS ROW SECURITY`; a role may
  have it too, and gives it while active);
- administrators, unless the table has `FORCE ROW SECURITY`.

### 3.2 Which policies count for what

| Statement | the rows it finds must pass | the rows it writes must pass |
|---|---|---|
| `SELECT`, and every read inside any statement | `SELECT` | |
| `SELECT ... FOR UPDATE` / `FOR SHARE` | `SELECT` and `UPDATE` | |
| `UPDATE` | `SELECT` and `UPDATE` | `UPDATE`'s check |
| `DELETE` | `SELECT` and `DELETE` | |
| `INSERT` | | `INSERT`'s check |
| `ON DUPLICATE KEY UPDATE` | the row that is there: `SELECT` and `UPDATE`, else refused | `INSERT`'s check, then `UPDATE`'s |
| `REPLACE` | each row it takes the place of: `SELECT` and `DELETE`, else refused | `INSERT`'s check |

Unlike PostgreSQL, the new row of an `UPDATE` need not pass the `SELECT`
policies: only the check decides.

**Temporary tables** are under no policy and need no grant: they hold what
their connection put there. `CREATE TEMPORARY TABLE ... AS SELECT` reads the
allowed rows only, also under the name of the protected table, which stays
protected for the views that read it and is there again when the temporary one
goes. None can be made in `nadb_system`.

**Foreign keys** follow PostgreSQL: whether a parent exists, and what a
cascade changes, is decided on all rows, whatever the policies say, as
otherwise a policy could break the key. So a key says whether a hidden parent
or child row exists. A cascade's errors do not show values of hidden rows.

**Views** read with the rights of their definer (§2), but always under the
policies of **who asks**. In PostgreSQL a view made by an administrator shows
everybody every row; that would be the forgotten `WHERE` again. The same for
UPDATE, DELETE and INSERT through a view: they become writes on its table, whose
policies are asked for the rows found and the rows written, beside the view's
own `WITH CHECK OPTION`. The answer of a subquery and a derived table that is
used twice are kept for one statement only, and made of allowed rows.

Who is held to a table's policies may not change the table itself: `ALTER`,
`CREATE INDEX`, `RENAME`, `TRUNCATE` and `DROP` are refused (1142) whatever
the grants, because each reads, removes or uncovers hidden rows. A policy
follows its table through `RENAME`, and goes with `DROP`. A column a policy
names cannot be dropped or renamed (of a large table that is copied in
pieces, this is asked at the start and again before the copy takes its place).

`CREATE TABLE new LIKE t` needs `SELECT` on `t`, as in MySQL. It copies the
definition only: no row is read, so it is allowed on a table with policies,
and the new table has none.

**A dropped account** leaves the policies that name it, in the transaction of
the `DROP USER` or `DROP ROLE`. A policy that was for nobody else is dropped
(with an empty list it would be for everybody). So a new account of that name
starts with nothing. A role that a token mapping gives cannot be dropped
(3628): drop the mapping first.

### 3.3 Session values and tokens

A policy can read `current_user()`, `current_role()` and `session('name')`.
Session values come **only** from the claims of a signed token (JWT). No
statement sets one: `SET nadb.user_id = ...` is refused. One that is not set,
or set to an empty text, is NULL, and a comparison with NULL lets nothing in.

```sql
CREATE TOKEN MAPPING app
  ISSUER 'https://login.example.com' AUDIENCE 'app'
  ALGORITHM RS256                       -- or ES256, EdDSA, HS256
  KEY '-----BEGIN PUBLIC KEY-----...'   -- PEM, a JWKS, or HS256's secret (32+ bytes)
  VALUES (user_id FROM 'sub', path FROM 'org.path')
  ROLE app_user                         -- or ROLE FROM 'role'; may be left out
  LEEWAY 30;                            -- seconds of clock difference, 0 to 300
ALTER TOKEN MAPPING app KEY '...';      -- a new key; the old one stops counting at once
DROP TOKEN MAPPING app;
SHOW TOKEN MAPPINGS;                    -- never shows a secret
```

- The algorithm is the mapping's. A token whose header names another one is
  refused, so `none` and RS256 turned into HS256 cannot work. Keys named in a
  token (`jwk`, `jku`, `x5u`) are not looked at; `crit` is refused.
- `iss`, `aud`, `exp` (required) and `nbf` are checked. A token is at most 8 KiB.
- A claim that is a text, a whole number or a boolean becomes a value; any
  other kind is as if it were not there.
- The role a token names must be granted to the account that sends it, and is
  active for the statements that carry the token.
- No key is fetched from the network: an administrator gives them.

How a token reaches a statement. Services share pooled connections: a token
left on one would give the next request somebody else's rows.

| | | gone |
|---|---|---|
| statement | `/*+ NADB_TOKEN('eyJ...') */ SELECT ...` (or right after the first word) | with the statement |
| transaction | `SET LOCAL nadb.token = 'eyJ...'` | at `COMMIT`, `ROLLBACK`, or when the transaction is lost |
| session | `SET SESSION nadb.token = 'eyJ...'` (`= NULL` takes it away) | at a connection reset and disconnect |

The first of these that is there counts. **A pool should use the first two.**
A token that is not valid takes away the one before it. `SET LOCAL` outside a
transaction is refused. Every statement checks the token's time again: when it
expires in the middle of a session or transaction, the next statement fails
with a clear error. A bad token is an error for every statement that carries
it, whatever it reads; no token at all just leaves the values NULL.

`ALTER USER svc REQUIRE NADB TOKEN` (`REQUIRE NONE`): a statement of that
account on a table with row security, without a token, is an error instead
of an empty answer. Recommended for every service: a forgotten token is then
noticed on the first call.

The port passes the token on beside the statement, and the Peacekeeper checks
its signature on the connection's thread, against the mappings of its catalog.
Checked tokens are remembered (by hash, 4096 of them) until they expire or the
mapping changes. The text of a token is taken out of the statement
first, so it is in no process list, log or error.

### 3.4 What a policy expression may contain (v1)

To keep policies fast, deterministic and usable for offline sync:

- the row's own columns, session values, constants
- comparison, `AND` / `OR` / `NOT`, `IN (...)`, `BETWEEN`, `IS NULL`
- **prefix match**: `starts_with(hierarchy_path, session('path'))`
  (a typical tree visibility rule, `ORG/REGION/TEAM/user`). It compares bytes;
  give the value its closing `/`, or `ORG/A` also matches `ORG/AB`.
- no subqueries, no other functions, nothing that depends on the time

Comparison is that of a `WHERE`, so under the column's collation: with
`utf8mb4_0900_ai_ci`, `'Bob'` is also `'bob'`. With one exception: a session
value never bends to a number. `'5abc'` equals an INT column's 5 in a
`WHERE`, but not as a session value: it must be exactly a value of the
column's type, or it is NULL.

Lookups into other tables ("rows of any team I belong to") are the obvious
next need. They are left for v2 because they make the offline feed hard:
a change to the membership table changes which rows of *another* table a
user can see (§4).

### 3.5 How it is enforced

Not by adding a condition to each kind of statement, where one forgotten path
is a hole. A table under policies is given to the statement as **another
table that only holds the allowed rows**: when the tables of a FROM are looked
up, it gets a definition with an id of its own, and the reader the statement
runs on answers that id with the allowed rows and index entries of the real
one. Counts, `MIN`/`MAX` from an index, ordered and parallel reads, joins,
subqueries, views and `EXPLAIN` need not know, and nothing a user writes is
ever evaluated on a hidden row, so its errors tell nothing. Without the
reader the id has no rows; a place that forgets both is refused.

Writes go to the real table: unique keys and foreign keys see all rows.

- **Indexes**: what the policy asks of a column is given to the planner like a
  condition of the `WHERE`, so an index on `owner_id` or `hierarchy_path`
  serves it. `EXPLAIN` says `Using row policy`.
- **At COMMIT** a transaction fails with 1213 if the policies of a table it
  wrote, or the mapping of its token, changed since it wrote (§5). That its
  token expired after the last statement does not stop it.
- **Other readers of a table** (an HTTP answer with rows) ask
  `nadb_sql::policy::readable(catalog, reader, session, "db.table", ...)`: it
  gives the definition, the columns the account may see, and a reader that has
  the allowed rows only, or the error to send. `/api/rows` and `/api/count` do
  not call it yet: they come with logins on HTTP (A1). Until then
  `/api/rows` refuses `token_mappings` to everybody.
- **During an upgrade**: turn row security on after every node runs a version
  that knows it. A node of an older version that is the Peacekeeper hangs up on
  statements that rest on policies; one that is not is refused every statement
  of accounts with limits (1227) while any table has row security.
- The tables are `nadb_system.row_security`, `row_policies` and
  `token_mappings`. The last holds HS256's secret as it was given, and who
  reads it can sign tokens. So only accounts that may make mappings (`CREATE
  USER` on `*.*`) can read, change or see that table: for all others it is as
  if it were not granted, also with rights on `*.*` or on the table itself.
  A dump by such an account does not have it. **Prefer the algorithms with a
  public key** (RS256, ES256, EdDSA): then nothing in the database can sign.

What still tells something about hidden rows: a duplicate key (1062) says that
the key is taken (the value it shows is the one that was sent), a foreign key
says that a row exists, `AUTO_INCREMENT` ids have gaps, and a query without
an index takes longer over a larger table. A lock may wait for a hidden row.
Use random ids where that matters.

## 4. Policies drive offline sync (doc 05)

The per-user change feed **is** the `SELECT` policy evaluated against the
log:

- a committed change to a row the user can see → sent
- a row that stops matching (owner changed, moved out of the hierarchy) →
  a **leave** event; the device drops it
- a row that starts matching → an **enter** event with the full row
- a session-value change (user moved in the hierarchy) → the device's
  shape is recomputed: enter/leave events for the difference

Offline mutations replayed by the server (doc 05 §4) run as that user, so
they pass the same grants and `WITH CHECK` policies as an online write.
Visibility is defined once, in the database, instead of in app code
(doc 05 §7 notes the phone app computes it in app code today).

## 5. Where access control lives in the cluster

- Users, roles, grants, policies and token mappings are **catalog tables**,
  written through the log like any data. Every data node holds them; the
  witness holds only metadata, as for all data.
- Built: the grants are part of the catalog in memory on every node. A write
  to one of those tables, by whatever statement, carries a mark in its batch
  that makes every node read them again. The MySQL port sends the account and
  its active roles with each statement; the Peacekeeper checks it on the
  connection's thread, and the main loop only compares the catalog's number,
  asking again if anything changed since.
- A change takes effect at its log index. A statement checks grants and
  resolves policies at its start, against the accounts as they are then, also
  in a transaction that reads its data from an earlier moment. So at every
  isolation level a right that was taken away, or a policy that was made, counts
  for the next statement of a transaction that is open, as for any other
  connection; only rows and table definitions are of the earlier moment.
  Rights and policies are of names. If a view was changed since, or a table
  renamed, dropped, made anew or copied by an `ALTER` while there is row
  security, a `SELECT` of the earlier one by an account with limits fails with
  MySQL's 1412 (start the transaction again).
- A transaction that started before a `REVOKE` and commits after it is
  **re-checked at commit**: if it no longer has every right to change a table
  it wrote that it had when it wrote (SELECT, INSERT, UPDATE, DELETE), the
  commit fails with 1213 and nothing is written. If it wrote through a view,
  that goes for the view, and for its definer's rights on the table too. No
  write lands after its revoke in log order.
- A session whose user is dropped stays open and is refused every statement.
  (Closing it is not built.)
- **Bootstrap**: the first `nadb serve --init` creates `root` with
  `nadb_admin` and reads its password from a file or prints a one-time
  token. There is no default password.

## 6. Transport

- Client port: TLS (required unless `--insecure-lan`), MySQL protocol and
  the native protocol.
- Peer port: mTLS or a shared cluster key; refuses unauthenticated peers.
  Today's prototype has neither (fixed membership, trusted network), and it
  says so on start-up.
- Note: a deployment on a private LAN its owner controls may accept plain connections
  there. Open-source users will not all have that, so the defaults are secure.

## 7. The reference application migration sketch (later)

1. Each service gets a nadb user with grants matching its own tables
   (today: one MySQL user per service DB).
2. Services keep using a `BYPASS ROW SECURITY` role at first; behaviour
   is unchanged.
3. Read paths that apply hierarchy scoping in code move to a
   `hierarchy_path` prefix policy, one service at a time, with a shadow
   check that compares the old code's result with the policy's result.

## 8. Tests (charter doc 00)

- Parser fuzzing for `GRANT` / `CREATE POLICY` / policy expressions.
- Differential tests: policy-filtered query results equal a reference
  filter written separately in the test, over random rows and sessions.
- Simulator: grants and revokes interleaved with writes and failovers;
  checker asserts no committed write follows its revoke in log order.
- Feed tests: random row moves and session changes; the device's set
  always equals the policy applied to the server's state at that position.
- Auth: wrong passwords and bad, expired or wrong-issuer tokens all fail
  closed; timing of the password check does not depend on whether the user exists.

## 9. Open questions

- v2 lookups in policies (membership tables), and how the feed handles them.
- Column-level policies (masking) or only column grants.
- Audit log of logins and access-control changes: built in, or a change feed on the catalog.
- Per-user rate and resource limits.
