# Benchmark B · Application SQL compatibility

**NADB 0.1.3 versus MySQL 9.7.4**  
The first release decision I would make from this run is to fix WordPress taxonomy queries under the application's SQL mode. Keep the generated-expression suite in separate regression monitoring. This workload found a repeatable application issue with a five-statement reproduction.

## Results

One audit pass per application. Counts represent executed statements, including repeats. Each engine received the same sequence. The replay followed MySQL's captured path even when NADB returned an error. These figures cannot certify a live application installation.

| Measure | WordPress 6.8.1 | OpenCart 3.0.3.9 |
|---|---:|---:|
| Captured SQL statements | 295 | 113 |
| Successful on MySQL | 295 | 113 |
| Successful on NADB | 278 | 113 |
| SELECTs with matching values on both engines | 205 / 222 | 84 / 84 |
| Metadata queries with matching results | 6 / 6 | — |
| Writes with matching affected counts and insert IDs | 67 / 67 | 29 / 29 |
| Writes with matching target-table contents | 67 / 67 | 29 / 29 |
| DELETE statements checked | 8 | 12 |
| Tables compared at start and end | 12 | 25 |
| Errors on NADB only | 17 | 0 |
| Same rows with different order among tied sort keys | 0 | 4 |

All 391 mutually successful statements returned matching values or write counts. Column names matched on every mutually successful read. No unexpected deletions or changed rows were observed. Of 20 deletes, 12 removed one row each and eight removed none. OpenCart lines 105 and 106 attempted to edit and delete a different customer's address. Both engines changed zero rows and the record remained readable by its owner. A match with MySQL establishes agreement on this fixture. It does not independently prove business correctness.

### WordPress finding

NADB returned 3065 for 17 calls to two related SELECT DISTINCT patterns when reading terms during post creation, search and cleanup. The queries select term IDs and sometimes object IDs, ordering by the unselected term name. MySQL executed them with WordPress's session mode. The first failure is line 77 in wordpress.json, indexed from one within trace. Line 229 demonstrates the second form.

The reduced query in [wordpress-3065.sql](wordpress-3065.sql) returns IDs 2 then 1 on MySQL with ONLY_FULL_GROUP_BY off. NADB reports 3065. Enabling that flag makes both reject it. I verified the full line 77 query under both modes too. [The release validator](https://github.com/zakery292/nadb/blob/d0f8acc/crates/nadb-sql/src/query.rs#L847-L866) explicitly checks this in every mode. A narrow regression test should check both modes and both patterns. Preserve rejection with the flag on. No engine changes were made.

### OpenCart finding

Image queries at 15, 22, 29 and 36 order only by sort_order. All returned rows had sort_order zero. Both orders satisfy that SQL. Adding product_image_id as a secondary sort key produced identical sequences. These four observations are recorded as order-only differences. With InnoDB requested instead of the installer's MyISAM, all 113 statements matched even in order. An application requiring stable image order should specify a unique tiebreaker.

### Separate controls

Neither capture contains an explicit multi-statement transaction. The supplemental probes used two connections to a WordPress options table under REPEATABLE READ. Both engines passed 10 checks covering write count, seeing one's own write, hiding uncommitted changes, a temporary deletion, savepoint restore, commit visibility, rollback and snapshot refresh. This schedule exercises basic isolation. It does not cover competing writers, failover or crash recovery.

Both rejected all four deliberate errors. Duplicate key, missing column and missing table returned the same error number and SQLSTATE. For SELECT FROM wp_options, MySQL returned 1064 / 42000 and NADB returned 1054 / 42S22. The row remained unchanged after the failed insert and the subsequent read after the errors matched. See probes.json.

## Client latency

Milliseconds, median / P95. A separate set of five sequential passes per application used fresh databases, one application connection per engine, alternating which engine ran each statement first. The timed interval includes the mysql2 call, transport and returned data. It excludes schema setup, observer checks, metadata requests and rejected queries. The audit pass is excluded. Per-query numbers pool the five passes, without a throughput or concurrency test.

| Operation | Samples per engine | MySQL | NADB |
|---|---:|---:|---:|
| WordPress SELECT | 1,025 | 1.405 / 5.189 | 2.041 / 7.029 |
| WordPress write | 335 | 3.295 / 10.451 | 3.022 / 7.570 |
| OpenCart SELECT | 420 | 2.093 / 6.694 | 3.430 / 12.243 |
| OpenCart write | 145 | 1.737 / 7.727 | 3.362 / 22.153 |
| OpenCart InnoDB control SELECT | 420 | 1.998 / 5.873 | 3.062 / 11.275 |
| OpenCart InnoDB control write | 145 | 2.675 / 7.106 | 2.867 / 7.469 |

MySQL served the reads faster in this environment. WordPress write medians slightly favoured NADB. OpenCart's original 25 tables request MyISAM, which has different write semantics from NADB. Changing the requested engine to InnoDB narrowed the median write gap substantially. The control ran later, so warm-up or host activity may also have contributed. MySQL binary logging was disabled. NADB used one data node with instant durability. Both ran in containers through loopback port forwarding on a shared host with tiny fixtures. These timings are exploratory. They should not be used to rank clustered performance or forecast the IoT load test.

## Where the SQL came from

* [WordPress core 6.8.1](https://github.com/WordPress/WordPress/tree/1ac25ef6dc468fca9365abbf90cffae928e3bf40) emitted SQL through its query filter during core API calls with synthetic content. wordpress.php sets up a minimal core schema and exercises options, taxonomy, post creation, metadata, WP_Query, comments and cleanup. Installation, plugins and theme rendering are excluded.
* [OpenCart 3.0.3.9](https://github.com/opencart/opencart/tree/8e69d02a19cd709779a57ac0206e5ede50814e1b) emitted SQL through catalog and account models called from opencart.php with a small adapter for the database, user and configuration. The adapter actually executed the statements against MySQL to drive model branches. It used a subset of the installer schema and demo data plus synthetic customers. Cart checkout, payments and the full framework are excluded.
* The fixtures contain public demo data and synthetic records. No production logs were supplied. The JSON files carry the captured SQL and setup. Replay uses mysql2 text statements, utf8mb4 and the recorded SQL modes. Eight wishlist INSERT calls replace NOW() with a fixed timestamp for cross-engine comparisons. Capture-time literal dates are preserved. Time filters in reads retain NOW(), so results may change on future dates.
* Each write is followed in the audit by a separate observer's read of its target table to avoid interfering with FOUND_ROWS(). Row arrays are compared with duplicates retained. Unordered results are compared as multisets. ORDER BY and SHOW output also receive a sequence comparison. Every selected table is checked at the end of each pass. The script flags different order for review because it cannot infer tie semantics in general. It does not compare every wire type or warning text.
* A positive result applies to the tested code paths and values only. For the next corpus, replay a sanitised capture of the actual monitoring application, with parameter types, session boundaries and client retry decisions preserved. Track changes by query pattern and workflow so frequent repetitions cannot conceal a failing operation.

## Reproduce on a disposable host

Use Node.js, Python 3, Docker and a verified [NADB release executable](https://github.com/zakery292/nadb/releases/tag/v0.1.3). The x86_64 executable here had SHA-256 417ca284a003961d519ee19e969d44848e0fb45ea71fb9a12c929b4fd282a575. Use an isolated, trusted test host only. Services have no passwords, host ports are bound to loopback, and NADB permits connections on its dedicated container network. Do not point these scripts at live services. Run in a copy to preserve the included evidence.

~~~sh
npm ci --ignore-scripts
./start.sh /absolute/path/to/nadb
# Wait for both database servers to be ready before running the checks.
node probes.cjs
node bench.cjs 5
node bench.cjs 5 --innodb
python3 score.py
python3 score.py --innodb
./stop.sh
~~~

The runner creates fresh databases inside the disposable containers. Only use the stop script on containers created by the included launcher. To recapture instead of replaying, run wordpress.php and opencart.php with PHP 8.4 CLI, mysqli, mbstring and the respective checked-out project root as the first argument while the test MySQL server is running. Recapture replaces the JSON traces and can change date literals. Upstream licenses are included.

The CSV files list individual statements in capture order with one-based line numbers. The JSON evidence contains driver outcomes, timings, row counts and state checks. In summary.json and innodb-summary.json latency arrays are median, P95 and P99 in milliseconds. In results.json and innodb.json m means MySQL and n means NADB. Round zero is the audit. For probes.json, MySQL is first, NADB second.
