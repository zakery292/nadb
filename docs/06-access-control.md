# 06 — Access control: users, grants, row policies

Status: layer 1 is built on the MySQL port (accounts, passwords, table
grants: doc 10). Not built: roles, tokens, row policies, and any login on the
console, the HTTP API and the internal port. Status of the work: `ROADMAP.md`. The owner chose the layered approach: MySQL-style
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
| `cluster key` / mTLS | Node to node | Peer port refuses anything else (§6) |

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
