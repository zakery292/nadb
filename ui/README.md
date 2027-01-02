# nadb console

The web console of a nadb cluster, as in 0.1.7. It reads, and on the Access page it changes who may do
what. It can make [backups](../docs/11-backup.md#console-backups), and cannot change rows or tables or upgrade a node. (0.1.5 has no SQL page, no backups, no list of versions, no *Check for updates*
and no codes at the login.) It is plain HTML, CSS and JavaScript
modules: there is no build step, and it loads nothing from the internet, so it works
on an offline LAN.

## Serving it

From a node:

    nadb serve ... --http 0.0.0.0:7300

(it is in the program; `--ui /path/to/nadb/ui` serves the files there instead, to work on them) then open `http://<node>:7300/`. Any node will do: the
console asks it who the cluster's members are and shows them all, also when
one has moved to another machine. There is no list to type.

From another web server, for example this (the nodes have to be started with
`--http-origin http://localhost:8790`, or they do not let that page read their answers):

    python3 -m http.server 8790 --directory ui

then open `http://localhost:8790/?nodes=10.0.0.1:7300,10.0.0.2:7300,10.0.0.3:7300`.

## Logging in

For an optional second factor, open **Access → You → Set up authenticator**
over HTTPS. Enter your password again, scan the QR on the page and enter a
code. Save the ten single-use recovery codes somewhere safe. Use a new code
or one recovery code at the next login. MySQL still takes the password alone.
A code cannot protect you on a false page. Verify the certificate first.
See [recovery and storage](../docs/console-security.md).

If the cluster has a key and accounts, the page asks for a MySQL account's name and
password (docs/06-access-control.md, section 6). The login is good for an hour on every
node, and ends when the password changes. It is kept for this tab only
(`sessionStorage`) and sent only to the node that gave it and the consoles its answer names
(scheme, host and port), never to other addresses in `?nodes=`; what those say is not
shown. `scripts/console-test.js` tries that in a browser. A login that ends goes back to the
login page, and from there to the same place. Tables, rows and imports show
what the account may read. A cluster without accounts or without a key is open: the page then
says so, and works only on the node's own machine (or with `--insecure-lan`).
Open the page over HTTPS, or passwords and tokens travel in the clear: the same port
takes both (`--tls require`: only HTTPS). The browser has to trust the certificate of
**every** node, also of those the page only asks (docs/06-access-control.md, section 6.5).

A browser does not tell a page why a node cannot be read. The page finds out as far as it can:
*Refused* is a node that answers but does not let a page from this address read it
(`--http-origin`); *No answer* is one that is not reachable or whose certificate the browser does
not trust, with a link to open it; *Down* is one that is not there.

After login, *Check for updates* on Cluster asks the node serving this page to
check GitHub once. Only that button and `nadb upgrade` check for releases.
The result groups older nodes by version and supplies the upgrade checklist.
Nothing is installed. Reloading the page forgets the result.

## Query string and storage

- `nodes`: comma-separated HTTP addresses (`host:port` or full URLs) to start from. Needed
  only when no node serves the page, or when several nodes run on one machine (the members'
  addresses do not tell their console ports). Without a node behind the page, the Nodes field
  in the header edits the list and Watch saves it in this browser (`nadb.console.nodes`).
- `#/cluster` (the default), `#/tables/<database.table>`, `#/imports`, `#/sql` and `#/access` link straight to a screen.

## What it does

- **Cluster**: polls every node's `/api/status` once a second, all at once, with a
  1.5 s timeout. The header lists the versions in use. Each node’s row
  shows its version, or “not known” when it cannot be read. A warning appears if versions differ. Each row has a small ruler of the recent log:
  applied (shaded), received (bar end), flushed (tick) and commit (dashed). Below the rows
  are the Peacekeeper's peer progress, the write rate (the change in the commit index
  between polls, about five minutes kept) and an event log. The log records nodes going
  down and coming back, role and term changes, the Peacekeeper changing and how long
  the election took. The page works all of this out from the polls, so it only knows
  what happened while it was open.
- **Cluster warnings** come first. One logged-in node asks the configured members for
  their status and uses the same warnings as `nadb status`, including those from nodes
  without an HTTP port. The page cannot say Healthy while any warning is present or when
  no node can supply this check. `votes in` appears only while a restarted node is waiting to vote.
- **Upgrade checklist** on Cluster shows the command's order for the release found by
  *Check for updates*. Without a release number it assumes a future version newer than all nodes.
  Now marks the first machine. Wait shows the order, Done means no change is needed
  and No explains what must be fixed before starting. The command can wait for
  catch-up and checks the machine again. The page cannot perform an upgrade.
- **Optimising existing files** appears on Cluster during work after an upgrade. Each
  node reports the step, progress by bytes, file counts and estimated time remaining.
  After a minute without progress the page suggests where to look. Failures stay visible
  as long as the node reports them. Successful steps disappear.
- **SQL** runs one read-only statement on the Peacekeeper with the logged-in
  account's permissions and row policies. Enter the database and a SELECT, SHOW,
  EXPLAIN SELECT or DESCRIBE. Use Run query or Ctrl+Enter. Stop asks the same
  node to cancel the query. The server allows 10 seconds, 1,000 rows, 4 MiB,
  one query per account and three per node. See [HTTP access](../docs/06-access-control.md#64-logins-on-the-http-api-and-the-console).
- **Node health** (on the Cluster screen): one card per node from the `sys` block of
  STATUS (Linux `/proc` on the node: CPU and memory of the nadb process, machine memory,
  disk reads and writes of the process, free disk, data directory size) and from what
  STATUS already carries: log entries received and applied per second, entries waiting
  to be applied, how far the node is behind the Peacekeeper (from the Peacekeeper's peer
  progress), event-loop busy time (from `loop`), table files per level and blocks read
  (from `reads`). Rates are worked out between polls; sparklines cover about two minutes.
  STATUS has no row counter, so rows per second appear only on the Imports screen.
- **Imports**: restores recorded by `nadb restore` in `nadb_system.imports` and
  `nadb_system.import_progress` (read with `/api/rows` every 5 s). A restore writes a
  `running` row at the start, a progress row about every 5 s, and an outcome row (`done`
  or `failed`) whose `report` JSON names the start row (`import_id`) and holds the parity
  report. Running imports show a progress bar and the rate; an import whose progress rows
  stopped more than two minutes ago is shown as no longer reporting. A finished one opens
  a compatibility report: rows confirmed of rows in the dump, statements applied of those
  that change schema or data, tables created and with the same definition, tables with
  identical content, skipped and unsupported statements with reasons, the feature mapping
  and every table. Only measured figures appear. `--verify-only` writes nothing, so
  verifications are not listed. Above the imports, **Driver compatibility** shows the last
  `compat/check.js` run saved to the console folder (`node check.js HOST:PORT --json
  ../ui/compat.json`): passed of total per driver, the failing checks with their reasons and
  every check. Without that file it says not measured. `ui/compat.json` is not committed.
- **Databases**: the catalogue from `/api/tables`, grouped by database. It is read from a
  data node, because witnesses hold no tables. You can count a table's rows when you
  want to: counts are queued and run one at a time. The row browser pages through
  `/api/rows` with the `next` cursor. By default it reads from a follower, so the
  Peacekeeper is spared.

- **Backups** lists files on the node serving the page. The node needs a private
  `console-backup-dir`. An account with all global privileges and an authenticator
  can approve a new backup. Closing the page leaves the worker running.
  See [console backups](../docs/11-backup.md#console-backups).
- **Access**: from `/api/access` (docs/06-access-control.md, section 6.4). *You*: who is logged in
  and what that account may do. *Accounts*, *Roles*, *Row policies* (and the keys tokens are signed
  with, by name) and *Nodes* (cluster key and TLS); a warning stands on every one of these pages
  while a node runs without either. A page that the account may not see says which right it takes.
  To change access, set up an authenticator on **You**. Read each SQL statement
  and approve it with a fresh six-digit code within 60 seconds. Each statement
  runs with your account’s rights. Passwords go separately and appear as `?`.
  To replace your authenticator, confirm the new app and approve the change
  with the old one. Save the replacement recovery codes.

Values are shown exactly as the API sends them. Large integers and decimals arrive as
strings and are never converted to JavaScript numbers. JSON is re-indented as text, so
no digits are lost. Binary values (`{"hex": ...}`) are shown as hex.

## Files

- `index.html`, `style.css`
- `js/app.js`: start-up, node list, header and routing
- `js/backups.js` lists files and requests one approved backup
- `js/login.js`: the login screen, the token and which nodes get it
- `js/cluster.js`: polling, Peacekeeper and term tracking, write rate, events
- `js/overview.js`: the Cluster screen
- `js/health.js`: the node health cards on the Cluster screen
- `js/imports.js`: the Imports screen
- `js/access.js`: the Access screen
- `js/sql.js`: the SQL screen
- `js/statement.js`: rights in plain words, quoting, and the dialog that shows and runs a statement
- `js/tables.js`: the Databases screen, the count queue and the row browser
- `check.html`, `check.css`, `js/check.js`, `js/check-report.js`: the page of `nadb check --page` and
  its report (doc 12). They are built into the program and no part of the console
- `js/util.js`: DOM helpers, formatting, fetch with timeout, the JSON re-indenter
- `setup.html`, `setup.css`, `js/setup.js`: the page of `nadb setup --web` (docs/13), served by
  `crates/nadb/src/setup_page.rs` and not by a node.
