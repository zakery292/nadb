# nadb console

A read-only web console for a nadb cluster. It is plain HTML, CSS and JavaScript
modules: there is no build step, and it loads nothing from the internet, so it works
on an offline LAN.

## Serving it

From a node:

    nadb serve ... --http 0.0.0.0:7300 --ui /path/to/nadb/ui

then open `http://<node>:7300/`. When no addresses are given, the console watches
the node that served it.

From anywhere else (the API allows any origin), for example:

    python3 -m http.server 8790 --directory ui

then open `http://localhost:8790/?nodes=10.0.0.1:7300,10.0.0.2:7300,10.0.0.3:7300`.

## Query string and storage

- `nodes`: comma-separated HTTP addresses (`host:port` or full URLs) of the nodes to
  watch. If it is missing, the console uses the list saved in this browser
  (localStorage key `nadb.console.nodes`). If nothing is saved, it uses the page's own host.
  The Nodes field in the header edits the list. Choosing Watch saves it and updates the address bar.
- `#/cluster` (the default) and `#/tables/<database.table>` link straight to a screen.

## What it does

- **Cluster**: polls every node's `/api/status` once a second, all at once, with a
  1.5 s timeout. It shows one row per node. Each row has a small ruler of the recent log:
  applied (shaded), received (bar end), flushed (tick) and commit (dashed). Below the rows
  are the Peacekeeper's peer progress, the write rate (the change in the commit index
  between polls, about five minutes kept) and an event log. The log records nodes going
  down and coming back, role and term changes, the Peacekeeper changing and how long
  the election took. The page works all of this out from the polls, so it only knows
  what happened while it was open.
- **Tables**: the catalogue from `/api/tables`, grouped by database. It is read from a
  data node, because witnesses hold no tables. You can count a table's rows when you
  want to: counts are queued and run one at a time. The row browser pages through
  `/api/rows` with the `next` cursor. By default it reads from a follower, so the
  Peacekeeper is spared.

Values are shown exactly as the API sends them. Large integers and decimals arrive as
strings and are never converted to JavaScript numbers. JSON is re-indented as text, so
no digits are lost. Binary values (`{"hex": ...}`) are shown as hex.

## Files

- `index.html`, `style.css`
- `js/app.js`: start-up, node list, header and routing
- `js/cluster.js`: polling, Peacekeeper and term tracking, write rate, events
- `js/overview.js`: the Cluster screen
- `js/tables.js`: the Tables screen, the count queue and the row browser
- `js/util.js`: DOM helpers, formatting, fetch with timeout, the JSON re-indenter
