# 06 — Access control: users, grants, row policies

Status: layer 1 is built (accounts, passwords, roles, grants on tables and
columns: doc 10) on the MySQL port, the console and the HTTP API, and so is
layer 2 (row policies and tokens, §3). The nodes' own ports take the cluster
key, and TLS is under all of them (§6). Not built: the offline feed (§4).
This page describes the source beside it. **New in 0.1.6, not in 0.1.5:** codes at the console's login, approving changes with
a code, `nadb login`, SQL and *Check for updates* in the console, and the rights `EXECUTE`, `CREATE ROUTINE` and `ALTER ROUTINE`.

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
  optional limits (not built: max connections; the source network is part of the
  account's host, §2.1).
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
| `mysql_native_password` | MySQL clients and drivers | A client that begins with `caching_sha2_password`, MySQL's default, is asked to switch, so existing drivers work unchanged. Stored as MySQL's hash for it (SHA-1 twice, no salt), never the password. `caching_sha2_password` itself is not built: `CREATE USER ... IDENTIFIED WITH caching_sha2_password` is taken without a warning and makes a `mysql_native_password` account |
| `token` (JWT) | Services that act for a user, over the MySQL port | Beside an account, not instead of one: the service logs in with its password and sends the user's token with its statements (§3.3). A login with a token alone is not built |
| `cluster key` (built); mTLS | Node to node, nadb's own commands | The peer and client ports refuse anything else (§6) |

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

`ALTER USER 'plants_svc' ACCOUNT LOCK` (`UNLOCK`; also at the end of `CREATE
USER`) keeps an account and lets nobody log in as it: 3118 with the right
password, 1045 with a wrong one. As in MySQL, connections that are open go on;
its logins on the console end. Every node has to run a version that knows
this: an older one ignores the lock.

Levels: global, database, table, column. Privileges: `SELECT`, `INSERT`,
`UPDATE`, `DELETE`, `CREATE`, `ALTER`, `DROP`, `INDEX`, `REFERENCES`, `TRIGGER`,
`CREATE TEMPORARY TABLES`, and for procedures and functions `EXECUTE`, `CREATE ROUTINE`, `ALTER ROUTINE` ([doc 20](20-procedures.md), [doc 21](21-functions.md)) (global or database), `CREATE USER`, `GRANT OPTION`. Not built: the nadb-only `SUBSCRIBE` (may open
a change feed, doc 05) and `ACCESS_ADMIN`.

A column grant counts wherever a column is named: in the select list, `*`,
conditions, `GROUP BY`, `ORDER BY`, `HAVING`, window clauses, subqueries and
the columns a write sets. MySQL lets a forbidden column stand in a derived
table or CTE as long as nothing outside uses it; nadb refuses that (1143).

One rule of MySQL is easy to trip over, and nadb has it too. Where the rights
to write are all on the database (or global), SELECT on the *table* does not
count for the columns that an UPDATE, a DELETE or an INSERT reads of the table
it writes: `UPDATE ON app.*` with `SELECT ON app.orders` refuses
`UPDATE orders SET n = n + 1` (1143). SELECT on the database or on the columns
counts, and so does SELECT on the table once one of the rights to write is
there too. An UPDATE of several tables asks this of every table it names.

`SHOW COLUMNS`, `DESCRIBE` and `SHOW INDEX` take any right on the table or a
column of it; of the rights on its database only SELECT.

### 2.1 Which account a login is for

As in MySQL an account is a name *and* a host, and `'bob'@'%'` and
`'bob'@'192.0.2.%'` are two accounts, each with its own password, grants, roles and
options. Of the accounts with the name, the one whose host fits the client's
address and says it most closely is the one. It is chosen **before** the
password is looked at and no other is tried: from `192.0.2.7` the password of
`'bob'@'%'` is refused if there is a `'bob'@'192.0.2.%'`. `CURRENT_USER()` is the
account chosen, `USER()` the name and where the client is. The order (measured
on MySQL 8.0.45, `crates/nadb/src/hosts.rs`):

1. an IPv4 address: `192.0.2.7`
2. a network with its bits, `192.0.2.0/24`; of several the *widest* (so MySQL
   does it: `/8` before `/24`)
3. a network with its mask, `192.0.2.0/255.255.255.0`; the narrowest
4. text without wildcards: `localhost`, an IPv6 address
5. text with `%` or `_`, the later the first of them stands the better:
   `192.0.2.%` before `192.%` before `%.7`
6. `%`, then `''`; both are any address

Equals go by the text of the host. A network with bits set outside of its mask
(`192.0.2.7/8`) or a mask with holes fits nothing. A client that comes as
`::ffff:192.0.2.7` is `192.0.2.7`. IPv6 addresses are compared as text, in the
short form (`2001:db8::%`); there are no IPv6 networks.

`localhost` is a client from `127.0.0.1` or `::1`, as in MySQL without
`skip_name_resolve`. **nadb looks up no other host name**: whoever answers for
an address chooses its name. An account like `'bob'@'app.example.org'` is
made, with a warning (1105), and nobody can log in to it; where it is the only
`bob`, `bob` cannot log in (1045). Before this rule nadb let such a name in
from anywhere: before an upgrade look for hosts other than `%` in
`nadb_system.users`, that of the administrator first.

The same on the MySQL port and for the console and HTTP API. A token of the
HTTP API is of the account chosen at the login, and is refused (401
`elsewhere`) from an address where a new login would get another account, or
none. The same for an open connection: once an account that says its host more
closely is made, or its own is dropped, its statements are refused (1045) but
for COMMIT and ROLLBACK, until it connects again. (MySQL goes on with the
rights of the new account.) The same once its account is dropped, also if one
is made again under the same name: that is another account, with its own id
(`nadb_system.users.id`, one half of `CREATE USER`, one of the password), and
gets nothing of the old one's connections. Prepared statements, statements in a
transaction and those that ask for no table (`SELECT 1`, `GET_LOCK`,
`SHOW PROCESSLIST`, `SET`, `KILL`, a ping) are refused as well, and the named
locks of the connection are given back with the first refusal. (MySQL gives the
old connection the grants on databases and tables of the new account. nadb
takes the safe side.) A new password ends no connection, as in MySQL. An
account from before there were ids is told by when it was made, in whole
seconds. So who makes `'root'@'localhost'` while connected
as `'root'@'%'` from there has to connect again. `KILL`, `SHOW PROCESSLIST`,
`DEFINER`, `SET PASSWORD` and `ALTER USER CURRENT_USER()` mean the account
chosen too, and so does `current_user()` in a policy (`bob@192.0.2.%`).

Deliberately **not** copied from MySQL:
- Grants of another account of the same name. MySQL looks up grants on
  databases and tables by the client's host once more, so where the account
  chosen has none, those of `'bob'@'%'` count for `'bob'@'192.0.2.%'` too. In nadb an
  account has what it was granted and what its roles have, nothing else.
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
follows its table through `RENAME`, and goes with `DROP`. (`nadb restore` does not
replace a table that has one: doc 08.) A column a policy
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
  the allowed rows only, or the error to send. `/api/rows` and `/api/count`
  ask it (§6.4).
- **What is said beside the rows.** `CHECK TABLE` of a table held to policies
  says whether something is wrong and no numbers, and `SHOW CREATE TABLE` and
  `information_schema.TABLES` leave its `AUTO_INCREMENT` counter out. `SKIP LOCKED` neither shows
  nor holds hidden rows. No warning is about a hidden row's value; and where a
  statement reads through a view, a warning about a value that was no number
  or date shows `...` in its place, as the view may hide that row or column
  (accounts that manage accounts see it).
- **What can be told all the same.** That a hidden row is there or was changed
  shows in what the others may do: a value refused by a unique key, a wait for
  a row that is locked, and at SERIALIZABLE a COMMIT refused (1213) because a
  hidden row in a range that was read has changed meanwhile (P327). It says
  that there was a change, not in which row or what. PostgreSQL is the same in
  this. A row that becomes visible has to be a conflict, so what is read is
  noted before the policy, not after.
- **`IGNORE`** passes over a key that is taken, by a hidden row too (the warning
  shows the value sent). A row that a policy refuses is an error with it too.
- **On the way between nodes** every statement carries whose it is, its roles
  and its token. A node keeps none of that by link, so links that go from one
  client to the next (links.rs) hand nothing on.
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
an index takes longer over a larger table. A lock may wait for a hidden row (or be
refused for one, with `NOWAIT`).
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
- **Bootstrap**: §6.3. There is no default account and no default password.

## 6. The network side

Built: the cluster key, TLS, the console's logins, and nodes that keep to
their own machine without a key. `scripts/break-in.py` tries to get past all
of this section.

**What it does not protect.** With `--tls off`, or without a cluster key,
connections between nodes are in the clear. A MySQL client or a browser that
does not ask for TLS talks in the clear unless the node says
`--tls require`; one that asks for it but does not check the certificate can
be fooled by somebody on the path (§6.5). Whoever records traffic today and
has a quantum computer one day could read it: the key exchange is X25519 only.

### 6.1 The cluster key

`nadb key new FILE` makes one (32 random bytes in hex; base64 is read too).
Every node and every command that talks to the cluster gets it, with
`--key-file FILE` or `$NADB_KEY_FILE`. A file that anybody but its owner may
use is refused. **Whoever has the key has the cluster**: the client port does
everything, without an account.

The peer port and the client port take nobody who has not proven the key, and
nobody talks to a node that has not proven it back. The key itself is never
sent (`link.rs`):

| | Message, always this long | |
|---|---|---|
| caller | hello, 43 bytes | version, role (peer or client), its node id (all ones: a command), 32 random bytes |
| node | challenge, 41 | version, its node id, 32 random bytes |
| caller | proof, 32 | HMAC-SHA-256 over `nadb link 1`, `c`, role, both ids, both random values, the TLS session's value |
| node | result, 33 | yes or no, and the same HMAC with `n` for `c` |

- Fresh random values on both sides: a recorded handshake is worth nothing.
  The direction, the role and the ids are part of the proof: one cannot be
  sent back to who made it, or used at another port or node.
- The HMAC keys come from the cluster key with HKDF-SHA-256, a different one
  for handshakes and for tokens. (Crate: `ring`, which TLS uses too.)
- This runs inside TLS, and the proof covers a value that only the two ends of
  that TLS session can work out (32 bytes of its key material, exported under
  the label `EXPORTER-nadb-link`). Somebody in between has a session with each
  end and so two different values: the proof he passes on is wrong. That is why
  the certificate between nodes does not matter and nobody has to hand any out.
  All connections are made in `link::connect` and taken in `link::admit`.
- One handshake per connection, on a small thread of its own, two round trips
  after those of TLS.
- Before the proof a caller gets 5 s in all, at most 43 bytes are read (after TLS, whose handshake is bounded too), and
  there is room for 256 such connections per port (fewer when files or address
  space are short). One more ends the oldest of the address that has most of
  them, so who floods a port pushes out their own.
- A refusal is logged with the address and the reason, one line per address in
  10 s with the number left out.

**Changing the key** without a stop: `--key-file` may be given twice. The first
is used to call, both are accepted. Restart the nodes one at a time, three
times round: `OLD NEW`, then `NEW OLD`, then `NEW`. Commands use `NEW` from the
second round on; consoles log in again after the third.
Going from no key to a key (or back) needs all nodes stopped at once.

**A running cluster gets its key.** The data stays as it is, and so do
accounts. Out for as long as one stop and start of all nodes takes (1.3 s with
three nodes on one machine).

    nadb backup --to DIR                       # with the old binary; keep that binary
    nadb key new cluster.key                   # keep a copy off the nodes
    export NADB_KEY_FILE=cluster.key           # and no --insecure-lan in NADB_SERVE_ARGS
    scripts/hosts-cluster.sh deploy            # binary, console and key; nothing restarts yet
    scripts/hosts-cluster.sh stop && scripts/hosts-cluster.sh start
    nadb status                                # all up, one Peacekeeper

Every `nadb` command (backups, checks) needs the key from then on, the console
asks for a login, and MySQL clients go on as before, with TLS if they ask for
it. To try the new binary first: `deploy` without the key and with
`--insecure-lan` in NADB_SERVE_ARGS, and restart one node after the other; old
and new nodes work together as long as none has a key.

Back: `stop`, `deploy` the old binary with the old script, `start`. The files
are the same for both; an old binary leaves `users.id` alone.

### 6.2 Without a key

A node without a key listens on this machine only. If its address in
`--cluster`, `--http` or `--mysql` is one that others can reach, it does not
start and says why. `--insecure-lan` turns that off, for test rigs on a
trusted network: everybody there can read and change everything, and the node
says so at each start.

With a key a node listens on every address, but one that `--cluster` says is
at 127.x is on its own machine only, key or not. `nadb check` works that way:
the node it starts for itself has a key and a password nobody else gets to
know, and both go with its folder.

### 6.3 Before the first account

A new cluster has no accounts, and somebody has to make the first. Until then
the MySQL port and the HTTP API take connections from the node's own machine
only (or from everywhere with `--insecure-lan`); the console says that the
cluster is open. The first account gets every right and ends this at once,
as any change of accounts (6.4). (A proxy on the node's machine makes everybody look local: create the
account first.)

Dropping the last account opens the cluster again. If the table of accounts
is missing in a cluster that had accounts, that is damage: nobody is let in
(1045) until a backup is restored. No client may change the database
`nadb_system`, whatever its rights (3552 and 3554, as MySQL answers for its
own). Use the statements for accounts, roles, grants and policies. The command
`nadb sql` with the cluster key is the operator's and is not held back.

### 6.4 Logins on the HTTP API and the console

`POST /api/login` with a MySQL account’s `user` and `password` and, if set up, `code` as JSON strings
gives a token for `Authorization: Bearer`. It is good for an hour, on every
node, because one page shows them all. No cookie, so no other page can use
it. Only `/api/health`, the login and the console's files work without one.
`/metrics` (for Prometheus, `monitoring/README.md`) also takes an account's name
and password with each request (HTTP Basic); nothing else does, as a browser
sends those by itself. Use a separate restricted monitoring account. Basic cannot
supply an authenticator code or use an account barred from the web.

A new login needs a Peacekeeper. During an outage an existing session or an
already authenticated monitoring client can still check status. On a machine
in the cluster, run `nadb status` to see what is happening.

#### Adding an authenticator

Open **Access → You → Set up authenticator** on a node over HTTPS. All nodes,
including witnesses, must be online and support this feature. Enter your password
again and scan the QR code or type the key into an authenticator app. Keep the
key private. You have five minutes to enter the six digits from the app. Only
then do codes take effect. This ends your console logins. Save the ten recovery
codes away from your phone. The console shows them once.

**A code cannot protect you on a false page.** You can use an IP address and
accept the node’s own certificate. Verify its fingerprint independently first.
Someone on the network can otherwise relay your password and code immediately
or read the setup key. Prefer HTTPS with a certificate your browser trusts.

For the next login enter a new code or one recovery code with the password.
Each works once across all nodes. The cluster needs a majority to record its use.
Codes change every 30 seconds. The node accepts one interval either side,
but never a step at or before one already accepted. Check both clocks if a
fresh code fails. Recovery codes accept lower case and spaces.

After ten wrong authenticator codes with the right password, wait one minute. Each further
failure doubles the wait up to an hour. Recovery codes never wait.
Wrong ones are only limited to 10 a minute from one address, so tries from
elsewhere cannot keep you from using yours.
The count and spent codes survive a restart or a change of Peacekeeper.
A successful login shows the number of wrong authenticator codes and clears
it. A new password also clears it. Wrong recovery codes are in the node's log. If you see attempts you did not make, change your password.

The MySQL port still takes the password alone. Limit who can reach it.
An SQL administrator can create a different account. The node logs factor removal.
Run these commands as root on a node. Give NAME@HOST if several accounts
share a name. Each command ends the account’s console sessions and reports
the real user ID to the system log. Anyone holding the cluster key has the
same power over the cluster.

- `nadb login reset NAME` removes the factor after a lost phone or restore. Enrol again promptly.
- `nadb login block NAME` bars an account without a factor from the console.
- `nadb login allow NAME` removes that block.

A node owner with the cluster key can read the sealed secrets. Backups omit
them. See [storage and recovery](console-security.md#where-the-setup-secret-lives).

#### The login token

    nadb1.<expires, unix seconds>.<user>.<host>.<stamp>.<mac>

User, host, stamp and mac are in hex. The mac is an HMAC-SHA-256 of what is
before it, with the token key. The stamp is one over the account, its password
hash, when it was created and a random id that `CREATE USER` and every new
password give it (the hash has no salt, so it is the same for the same
password): a new password, also an earlier one, or `DROP USER` ends every
token of the account at once. Nodes keep no list of tokens; logging
out makes the browser forget its own.

- Rows and counts are what a `SELECT` of the account would see with the roles
  it has at a login: the columns it may read, the rows its policies allow. The
  list of tables shows those it may read something of. The node's status takes
  any account. Roles do not log in.
- That is looked at twice: by the accounts as last read from the Peacekeeper,
  and by those of the moment the rows are of, as this node has them.
- A page of rows says where the `next` begins by its last primary key. An
  account that may not read that key gets one page, with `"more": true` if
  there is more. Views are not shown (they take a query).
- There is no way yet to send an app's token (§3.3) with a request: policies
  that ask for `session('...')` show nothing there, and an account with
  `REQUIRE NADB TOKEN` is refused.
- A wrong password and an unknown user get the same answer. After 10 failures from one address, or 30 for one name, in a minute,
  logins are refused until it is over. The node and the Peacekeeper each keep these password limits in memory. (So somebody can keep a name out of
  the console by guessing; tokens already given go on working.)
- A change of accounts, roles, grants or policies counts from when it is
  applied, not after some time: each node counts such changes, and what it
  keeps of the accounts is good while that number is what it was when they were
  read. On the node that answered the change, and on the Peacekeeper, it holds
  for every request after the answer. The other data node has it as soon as it
  has applied it: it can be behind by its replication lag (some ms; more while
  it catches up). A node that is not told of changes, because it holds no data
  or has not heard of the Peacekeeper for a second, reads the accounts again
  each second. While there is no Peacekeeper, those last read count, but not if
  they are known to have changed. A node that has not read any since it started
  shows its status, and nothing else, to a token of this cluster.
- The answer to a login names the consoles of all members (`consoles`: scheme,
  host and port; a node learns the others' ports from them, over connections
  that proved the cluster key). The page sends the token to those and to where
  it logged in, and to nobody else: not to other ports of the same machines, not
  to addresses in a link. It follows no redirects. What an address that was not
  named says is not shown. A node that was down at the login and has not been
  asked since the other started is not named: log in again once it is up.
- Which other pages may use the API (CORS): those from a member's console, host
  and port, and those in `--http-origin URL[,URL]`. That option is also needed
  if you open the console by a DNS name that is not in `--cluster`: the other
  nodes refuse that page otherwise.

#### Cluster warnings

`GET /api/cluster` needs a logged-in account. The server asks only its configured members
for STATUS and returns the warnings of `nadb status`. It does not acknowledge a warning.
The same report includes the upgrade order and what each node must wait for. With
`?to=0.1.6` the order is for that release. Without a target, it assumes a release
newer than every node. Neither request downloads anything or starts an upgrade.

A logged-in user can choose *Check for updates* (`POST /api/updates` with an empty
JSON object). Only this button and `nadb upgrade` ask GitHub about releases.
The node serving the page sends no cluster details and keeps no record of the check.

#### Read-only SQL

A logged-in account can send `POST /api/sql` to the Peacekeeper. The JSON body
contains `sql`, a unique request `id` and optionally `db` (default `main`). The
page uses only an origin named by the login. An open cluster cannot run this.

The server parses one SELECT, SHOW, EXPLAIN SELECT or DESCRIBE. It refuses
locking reads, maintenance, connection-only commands, waits and named locks.
Each request is its own read-only transaction, using the current account, its
login roles, grants and row policies. No SQL session is kept between requests.
Results are text or null, with binary values shown in hex.

The limits are 32 KiB of input, 10 seconds including queuing, 1,000 rows and
4 MiB of result. The server refuses larger answers. A query that needs a large
intermediate result may also be refused. Only one query per account and three
per node may run at once. `POST /api/sql/stop` with the same `id` on the same
node asks the query worker to stop. The slot remains held until it exits.

#### Which statements read most

`GET /api/statements` (monitoring/README.md) names tables of any database, so it
takes an account with `SELECT` on `*.*`; others get 403. It holds no value of a
statement, and neither does the line in the log for a slow one.

#### Seeing and changing accounts over HTTP

`GET /api/access` is what the console's Access page shows: who the login is and
what it may do, and the rest as far as the same account could ask for it on the
MySQL port.

| Part | Who gets it |
|---|---|
| `me`: account, active roles, rights, the tables whose policies hold for it | everybody, about himself |
| `nodes`: whether each has a cluster key, and its TLS | everybody (as `/api/status`) |
| `accounts`: accounts and roles with rights, lock, last change | SELECT on `nadb_system`, as `SHOW GRANTS FOR` |
| `security`, `tokens`: policies; the names, issuers and algorithms of token keys | CREATE USER, as `SHOW POLICIES` |

No password hash, key or token is in it. (SELECT on `nadb_system.users` itself
does show the hashes, as MySQL's `mysql.user`.)

#### Approving one change

Changing an account, role or policy through `POST /api/access` requires an
authenticator and HTTPS. The server checks the login and the account’s rights.
MySQL clients still follow the MySQL login and grant rules.

1. Send `{"action": ...}`. The value is a string containing the exact JSON
   for one statement, `{"sql": ..., "password": ...}`. Omit the password
   for a statement that needs none. This step returns a ticket and changes nothing.
2. Send the same string in `action` to the same node and path, with the
   returned `ticket` and a fresh six-digit `code`. The ticket expires in 60 seconds.
   It is bound to this login and every byte of the action, including the target.
   A recovery code can log you in but cannot approve a change. If the old
   phone is lost, have root run `nadb login reset NAME` on a node before you
   set up another authenticator.

Check names in both dialogs. The console shows hidden characters as escapes
and gives a warning. Letters from different alphabets can still look alike.
Two logins to the same account in the same second can share a token and
therefore an approval ticket. Older nodes require this token format.

The cluster records the use of the code before starting the change.
Even a wrong code recorded by the cluster ends outstanding approvals for this authenticator. If a
change fails or the answer is lost, check the current state before starting
again. A spent code stays spent even if the statement fails.

Replacing an authenticator through `POST /api/factor` uses the same approval
steps. First give the password again for a new setup key. The action contains
the new setup ticket and a code from the new app. Approve it with the old app.
Initial setup only needs the password and a code from the new app.

The following rules apply to account statements.

- JSON only, 32 KiB at most, and the origin rule of `/api/login`. The login is
  looked at before the statement is read.
- One statement of these kinds, by what the parser makes of it: `CREATE`, `ALTER`
  and `DROP USER`, `CREATE` and `DROP ROLE`, `SET PASSWORD`, `GRANT`, `REVOKE`,
  `SET DEFAULT ROLE`, `CREATE`, `ALTER` and `DROP POLICY`, and `ALTER TABLE ...
  ROW SECURITY`. Not token mappings: those hold keys.
- A password stands as `?` in the statement and goes apart, in `password`. One
  written in the text is refused. So the statement can be shown, and is written
  to the node's log with the account that ran it; the password is in neither.
- What would leave nobody who can log in and administer accounts is refused
  (409 `last_administrator`): dropping, locking or stripping the last one. Only
  here: the MySQL port does what MySQL does.
- Changes of accounts are SERIALIZABLE transactions, on this port and the other:
  two administrators who lock each other at the same moment leave one of them.

| Answer | Meaning |
|---|---|
| 400 `statement` | not one statement of these kinds, or a password in the text |
| 401 | no login, or it ended |
| 403 `origin` | a page from elsewhere |
| 409 `refused` | what the MySQL port would answer: its number in `mysql`, its text in `detail` |
| 403 `factor_required` | set up an authenticator first |
| 409 `approval` | review the change again and get a new ticket |
| 409 `last_administrator` | see above |
| 503 `busy` | no Peacekeeper, or the outcome is not known: look before trying again |

#### Backups from the console

Backups start switched off. On each machine that should save files,
set `console-backup-dir` to an existing private folder and restart the node.
Open that node over HTTPS. **Backups** shows only files on this machine.
A backup contains all databases, including rows the account normally cannot
see. Both listing and making backups require an authenticator and
`ALL PRIVILEGES ON *.*`. Grant option is unnecessary.

`GET /api/backup` lists names, sizes, times and whether this node has verified
the file since startup. It also shows the active job across the cluster.
`POST /api/backup` takes the [one-change approval](#approving-one-change)
with the string `backup` as its action. A fresh code starts one job. The
destination is fixed on the node. 409 `versions`: a data node still runs an
older version, or its version is not known. The browser cannot provide a filename,
download the file, delete it or restore it.

A job can continue after a browser closes or a new Peacekeeper takes over.
If the machine stops, see [interrupted backups](11-backup.md#console-backups).
The command line still works independently of this setting.

### 6.5 TLS

On by default, TLS 1.3 between nodes, 1.2 or 1.3 for others (crate: `rustls`).
One setting, `--tls` or `$NADB_TLS`, the same for every node and every command:

| `--tls` | Between nodes, and nadb's commands | MySQL port and console |
|---|---|---|
| `on` (default) | encrypted, if there is a cluster key; a caller without TLS is refused | for those who ask for it |
| `require` | the same | a MySQL client without it gets error 3159, the API answers 403, the page sends the browser to HTTPS; only `/api/health` still answers over HTTP |
| `off` | in the clear, and the key's proof alone (§6.1): somebody on the path can take a connection over after its handshake | in the clear |

Nothing falls back: a node or command with TLS never goes on without it. So
changing between `off` and the others needs all nodes stopped at once; between
`on` and `require` it does not.

HTTPS and HTTP share the console's port, and MySQL clients start TLS inside
their own handshake, as with MySQL: no other ports to open.

**The certificate.** Each node makes one for itself at its first start and
keeps it: `tls-cert.pem` and `tls-key.pem` in its data directory, good for ten
years, made out to its address in `--cluster`, those in `--http`, `--mysql` and
`--http-origin`, and `localhost`. Its SHA-256 fingerprint is in the log at each
start. Remove both files and the next start makes new ones (also after a node
has got another address). Nobody has signed it, so **who connects must be told
to trust it, or is encrypted but not sure whom he talks to**:

- `mysql`: by default it uses TLS and checks nothing. To check: copy the node's
  `tls-cert.pem` and give `--ssl-mode=VERIFY_IDENTITY --ssl-ca=tls-cert.pem`.
  For several nodes put their certificates into one file, one after the other.
- mysql2 and Sequelize: without an `ssl` option there is no TLS. With
  `ssl: { ca: fs.readFileSync('tls-cert.pem') }` (Sequelize: in
  `dialectOptions`) it is checked. `rejectUnauthorized: false` checks nothing.
- A browser warns at `https://node:7300/`. Compare the fingerprint it shows with
  the one in the node's log, then accept it, or import `tls-cert.pem` as a
  trusted certificate. The page asks every node, so this is needed **for each
  node**: until then the others show as "cannot connect".

**A certificate of your own** ends all of that: `--tls-cert FILE --tls-key FILE`
(PEM; the certificate first, then those between it and the authority). It is
for the MySQL port and the console, and is read at start: restart the node when
it is renewed. The key file may not be open to everybody. One certificate that
names all nodes can be given to all of them. Between nodes the cluster key
decides, whatever certificate there is.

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
