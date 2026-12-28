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

`grafana-nadb.json` is a dashboard to import.

Worth an alert: `up == 0`; `sum(nadb_peacekeeper) == 0` for a minute (nobody
leads); `nadb_filesystem_free_bytes / nadb_filesystem_bytes < 0.15`;
`increase(nadb_term[15m]) > 3`.
