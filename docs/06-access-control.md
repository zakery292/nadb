# 06 — Access control: users, grants, row policies

Status: layer 1 is built on the MySQL port (accounts, passwords, table
grants: doc 10) and on the console and HTTP API; the nodes' own ports take the
cluster key, and TLS is under all of them (§6). Not built: roles, tokens from
outside (JWT), row policies. Status of the work: `ROADMAP.md`. The owner chose the layered approach: MySQL-style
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
- **Built-in roles**:
  - `nadb_admin`: everything, including access-control changes. Bypasses row policies.
  - `nadb_replica`: used by nodes to talk to each other; no SQL access.
  - `public`: every user has it; holds nothing by default.

### Authentication methods

| Method | Used by | Notes |
|---|---|---|
| `caching_sha2_password` | MySQL clients and drivers (the reference application services today) | MySQL 8's default, so existing drivers work unchanged. Stored as a salted hash, never the password |
| `token` (JWT) | Apps talking to nadb directly, and offline devices (doc 05) | Signature checked against a configured key set (JWKS URL or PEM). A **token mapping** turns claims into a nadb user and session values (§3.2) |
| `cluster key` (built); mTLS | Node to node, nadb's own commands | The peer and client ports refuse anything else (§6) |

A token user does not need a stored row per person: the mapping says
"tokens from issuer X with `aud=myapp` log in as role `app_user`, and
`sub` becomes `session.user_id`". Thousands of app users, one role.

## 2. Layer 1: grants (MySQL style)

Syntax follows MySQL so tools and habits carry over:

```sql
CREATE USER 'plants_svc' IDENTIFIED BY '...';
CREATE ROLE 'orders_rw';
GRANT SELECT, INSERT, UPDATE, DELETE ON app.orders TO 'orders_rw';
GRANT SELECT (id, name) ON app.users TO 'orders_rw';   -- column grant
GRANT 'orders_rw' TO 'plants_svc';
REVOKE DELETE ON app.orders FROM 'orders_rw';
SHOW GRANTS FOR 'plants_svc';
```

Levels: global, database, table, column. Privileges: `SELECT`, `INSERT`,
`UPDATE`, `DELETE`, `CREATE`, `ALTER`, `DROP`, `INDEX`, `REFERENCES`,
`GRANT OPTION`, plus nadb-only `SUBSCRIBE` (may open a change feed, doc 05)
and `ACCESS_ADMIN`.

Deliberately **not** copied from MySQL:
- Host-qualified users (`'bob'@'10.%'`). Source-network limits are an
  attribute of the user instead, so `bob` is one user, not several.
- Implicit user creation by `GRANT`. A grant to an unknown user is an error.
- Anonymous users. None, ever.

## 3. Layer 2: row policies (Postgres / Supabase style)

### 3.1 Shape

```sql
ALTER TABLE timesheets ENABLE ROW SECURITY;

CREATE POLICY own_rows ON timesheets
  FOR ALL TO app_user
  USING      (owner_id = session('user_id'))   -- which rows you can see / change
  WITH CHECK (owner_id = session('user_id'));  -- what you may write
```

- `USING` filters reads, and the rows `UPDATE` and `DELETE` can touch.
- `WITH CHECK` is tested on the row being written (insert, and the new
  version on update). A write that fails it is rejected, not silently dropped.
- Several policies on one table and command combine with **OR** (any
  policy lets you in). `AS RESTRICTIVE` policies combine with **AND**, for
  rules that must always hold ("never rows with `deleted = 1`").
- **Default deny**: a table with row security on and no policy for your
  role returns no rows and accepts no writes.
- Grants are checked first. A policy never grants what layer 1 refused.
- `nadb_admin` and roles with `BYPASS ROW SECURITY` skip policies. The reference application
  internal services would use such a role during migration (§7).

### 3.2 Session values

A policy can read:
- `current_user()`, `current_role()`
- `session('name')`: values set at login from token claims by the token
  mapping, or by an admin-only `SET SESSION nadb.name = ...` for trusted
  services that act on behalf of a user.

Session values are fixed for the session (a token refresh opens a new
session context). A client cannot change its own claims.

### 3.3 What a policy expression may contain (v1)

To keep policies fast, deterministic and usable for offline sync:

- the row's own columns, session values, constants
- comparison, `AND` / `OR` / `NOT`, `IN (...)`, `IS NULL`
- **prefix match**: `starts_with(hierarchy_path, session('hierarchy_path'))`
  (a typical tree visibility rule, `ORG/REGION/TEAM/user`)
- no subqueries, no functions with side effects, no time-dependent functions

Lookups into other tables ("rows of any team I belong to") are the obvious
next need. They are left for v2 because they make the offline feed hard:
a change to the membership table changes which rows of *another* table a
user can see (§4).

### 3.4 Indexes

The planner treats a policy as an extra `WHERE` clause, so an index on
`owner_id` or `hierarchy_path` serves it. `EXPLAIN` shows policy filters.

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
- A change takes effect at its log index. A statement checks grants and
  resolves policies at its start, against the catalog it reads (its
  snapshot). A transaction that started before a `REVOKE` and commits after
  it is **re-checked at commit**: if it no longer has the privilege for a
  table it wrote, the commit fails. No write lands after its revoke in log order.
- Sessions are closed when their user is dropped or loses `LOGIN`.
- **Bootstrap** (built differently for now, §6.3): the first `nadb serve --init` creates `root` with
  `nadb_admin` and reads its password from a file or prints a one-time
  token. There is no default password.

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
cluster is open. The first account gets every right and ends this within a
second. (A proxy on the node's machine makes everybody look local: create the
account first.)

### 6.4 Logins on the HTTP API and the console

`POST /api/login` with `{"user": ..., "password": ...}` of a MySQL account
gives a token for `Authorization: Bearer`. It is good for an hour, on every
node, because one page shows them all. No cookie, so no other page can use
it. Only `/api/health`, the login and the console's files work without one.

    nadb1.<expires, unix seconds>.<user>.<host>.<stamp>.<mac>

User, host, stamp and mac are in hex. The mac is an HMAC-SHA-256 of what is
before it, with the token key. The stamp is one over the account, its password
hash, when it was created and a random id that `CREATE USER` and every new
password give it (the hash has no salt, so it is the same for the same
password): a new password, also an earlier one, or `DROP USER` ends every token of the account, within a second. Nodes keep no list of tokens; logging out
makes the browser forget its own.

- Rows and counts need `SELECT` on the table, and the list of tables shows
  only those. The node's status takes any account.
- A wrong password and an unknown user get the same answer after the same
  work. After 10 failures from one address, or 30 for one name, in a minute,
  logins are refused until it is over. (So somebody can keep a name out of
  the console by guessing; tokens already given go on working.)
- Accounts are read from the Peacekeeper at most once a second. While there is
  none, those last read count. A node that has not read any since it started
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
