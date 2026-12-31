# Watching nadb with Prometheus and Grafana

Every node with a console (`--http`) answers `GET /metrics`: roles, elections,
the log, CPU, memory, disk, the block cache, and for the connections of its own
MySQL port the statements, how long they took and the errors sent. No figure
names a table, an account or a value.

With a cluster key it takes the name and password of a MySQL account
(HTTP Basic, on this address only). The account needs no rights:

```sql
CREATE USER prometheus IDENTIFIED BY '...';
```

```yaml
scrape_configs:
  - job_name: nadb            # one job per cluster: the dashboard picks by it
    scheme: https
    tls_config: { insecure_skip_verify: true }  # or ca_file with your own certificate
    basic_auth: { username: prometheus, password_file: /etc/prometheus/nadb.pw }
    static_configs:
      - targets: ['node0:7300', 'node1:7300', 'node2:7300']
```

`grafana-nadb.json` is a dashboard to import. Its row "Why was it slow?" shows
for each node how long it waited for the disk, the longest turn of its main
loop, how long that had no processor, and its memory, with a line where another
node began to lead.

## Which statement was it?

The node that runs a statement (reads and writes: the one that leads) writes a
line to its log for each that took a second or longer (`--slow-ms`, or
`slow-ms` in the config file; 0: none), at most ten lines in ten seconds:

```
nadb: slow statement: 2140 ms, 12 rows given, 91022 blocks visited, 40100 blocks read from files, 1710 ms waiting for those (all its threads added up): SELECT a, b FROM t WHERE c = ? AND d IN (?, ...)
```

`GET /api/statements` on the console's address gives the 20 shapes that read
most blocks from files on that node since it started. It takes an account with
SELECT on `*.*`. The node keeps 300 shapes; one that read little may be
forgotten and start again from nothing. `missed` counts statements that are
neither there nor in the log, as too many ended at once.

Both show a statement's shape only. `?` stands for every value, `TRUE` and
`FALSE` too; for every title (what follows `AS`, or a name given without it, of
a column or a table), also where it is named again; and for a name in quotes
that is not plain letters, digits, `_` or `$`. Other names of tables, columns
and variables are shown, and those of `WITH` lists and windows. Of a text longer than 16 KB only the tables are, once
a SELECT begins. Of anything but reading and changing rows only the first word
is. A bare word where a value was meant (`email = bob`) is a column to SQL, and
is shown as one.
Blocks are read ahead, so more may be read than visited. "Read from files" may still have come from the system's memory: the waiting
time tells.

Worth an alert: `up == 0`; `sum(nadb_peacekeeper) == 0` for a minute (nobody
leads); `nadb_filesystem_free_bytes / nadb_filesystem_bytes < 0.15`;
`increase(nadb_term[15m]) > 3`; `max(nadb_one_copy) == 1` (new data is on one
machine only: if its disk dies now, what was written since is gone. Bring the
other data node back, and do not switch off or empty the one that leads).

`nadb_writes_confirmed_one_copy_total` counts those writes, by level. It also
goes up under load when all is well: a write may be confirmed some milliseconds
before the second copy is there (6 to 11 of 100 in two tests). So the alert is on `nadb_one_copy`, which only
the node that leads has, and which is 0 where the cluster has one data node by
design.
