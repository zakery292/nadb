# Sequelize 6 MySQL integration suite

Sequelize's own unmodified MySQL integration tests from [v6.37.8](https://github.com/sequelize/sequelize/releases/tag/v6.37.8), commit `cb7f99ad05de56137672ab95586359ff6ceba004`, ran against two disposable loopback databases: official `mysql:9.7.4` (image digest `sha256:5f4a2cb7e07ec00c119d129fea05b4f6013017ff1967eec9754c33dbb076be96`) and NADB 0.1.3 from `d0f8acc`. The tests, MySQL dialect, root credentials, database `test`, and connection settings were the same; only the port changed. Dependencies came from the npm registry. Run `python3 scripts/sequelize-suite.py` to fetch the pinned upstream checkout, build the local NADB, run both suites, and write per-test results into a new private `/tmp` folder. The upstream tests are neither copied into this repository nor edited.

## Before the repairs: NADB 0.1.3

Four full paired runs had the same counts, including a clean one-command run that fetched Sequelize and installed its npm dependencies itself. That whole local run took about 4 minutes 24 seconds with a warm Cargo cache: 96.0 seconds for MySQL (Mocha exit 0) and 104.9 seconds for NADB (Mocha exit 53), plus fetch, install, build, and startup. A later run reusing the checkout took 213.6 seconds end to end. A cold GitHub-hosted run has not yet been measured. No individual test changed pass, fail, pending, or blocked status across the four runs. Failure names, messages, codes, and SQL were also identical in the three runs that captured those fields.

| Outcome | Tests |
| --- | ---: |
| Passed on both | 1,743 |
| Failed only on NADB | 46 |
| Failed on both | 0 |
| Failed only on MySQL | 0 |
| Skipped by upstream on both | 3 |
| Passed on MySQL, not reached on NADB after a failed setup hook | 23 |
| **Registered** | **1,815** |

The 23 blocked tests are kept apart from assertion failures. They are six schema tests in `model.test.js`, two in `schema.test.js`, and fifteen spatial tests in `model/geometry.test.js`. Seven NADB setup hooks failed: two on schema-qualified `SHOW INDEX`, five on spatial `CREATE TABLE`. The `Tests affected` column below counts directly failed tests plus tests blocked by a hook of the same kind, so its total is 69.

## After the scoped repairs

The same unmodified suite was run against this branch twice after the quoted-name and primary-constraint repairs. The first repaired run took **319.7 seconds** end to end, including a 144-second release rebuild; MySQL took 92.8 seconds (exit 0) and NADB took 67.9 seconds (Mocha exit 11). The second took **274.2 seconds** end to end; MySQL took 97.9 seconds (exit 0) and NADB took 99.0 seconds (Mocha exit 11). Both used only disposable loopback databases. All 1,815 test identities kept the same pass, fail, pending, or blocked status; failed-test messages and codes and all five hook identities and errors were also unchanged. This is two repaired runs, not a claim of ten identical results after the repairs.

| Outcome | Before | After |
| --- | ---: | ---: |
| Passed on both | 1,743 | **1,791** |
| Failed only on NADB | 46 | **6** |
| Failed on both / only on MySQL | 0 / 0 | **0 / 0** |
| Skipped by upstream on both | 3 | **3** |
| Passed on MySQL, blocked by a NADB setup hook | 23 | **15** |
| **MySQL-passing tests also passed by NADB** | **1,743/1,812** | **1,791/1,812** |

The parser had treated the dot inside one quoted table name as the separator between database and table. Correcting that shared cause cleared 39 direct failures and eight blocked schema tests. A table in `app` called `` `archive.users` `` now stays distinct from `` `archive`.`users` ``; SQL reads, schema changes, indexes, foreign keys, metadata, restore checks and rights have targeted regressions. `nadb backup` stores catalog keys and data directly rather than reconstructing SQL table names. The last primary-key assertion came from `nadb_system.users`: Sequelize's constraint query filters by table name but not schema, and NADB exposed its internal account table in `information_schema`. Removing PRIMARY through Sequelize's `ALTER TABLE ... DROP CONSTRAINT` and excluding internal account tables from application metadata cleared that test. The NADB tests cover both `DROP INDEX PRIMARY` and `DROP CONSTRAINT PRIMARY`. For `ALTER TABLE ... DROP CONSTRAINT PRIMARY`, MySQL 9.7.4 and NADB each report primary rows as 1/1/1 before and 0/0/0 after in `TABLE_CONSTRAINTS`, `KEY_COLUMN_USAGE`, and `STATISTICS` for the target table.

Comparing exact test identities, 40 NADB failures became passes and eight previously blocked tests ran and passed; no MySQL test changed status. The remaining six direct failures are two spatial type refusals, one FULLTEXT metadata mismatch, one accepted MyISAM descending-index difference, one stored-procedure refusal, and one SERIALIZABLE timing difference. Fifteen spatial test bodies remain blocked by five spatial setup hooks. Each direct failure and each blocked test has an explicit reason in [`sequelize-known-failures.json`](../scripts/sequelize-known-failures.json). An upstream skip remains a skip, not a NADB failure. No test was altered in Sequelize's checkout.

### Review follow-up: foreign keys and older catalogs

The quoted-name review found that a foreign key's stored CREATE text could retain an internal parser mark. A child with its own index then failed to find a quoted dotted parent after catalog reload; a 0.1.3 catalog could also lose its intended cascade after upgrade. References are now stored as two quoted identifiers for database and table at CREATE, ALTER and RENAME. The catalog loader interprets a single quoted dotted reference from 0.1.3 with its old database/table meaning. SHOW CREATE TABLE omits the database only when the parent's database is exactly the child's, including case; its output loaded into another database preserved the target. CREATE TABLE LIKE copies no foreign keys, as before.

Flat catalog keys cannot distinguish a database `m.n` with table `t` from database `m` with table `n.t`. The repair refuses database names containing a dot and hides ambiguous old table and view entries so rights on `m.*` cannot expose or overwrite the old database's rows. Dotted view names are refused until their catalog format records the name boundary. [`known-faults.md`](known-faults.md#upgrading) gives the release note and move-before-upgrade instruction. `nadb restore` now accepts a single quoted dotted table name: a real mysqldump of one row restored into another database with a 1/1 row and content parity report.

The focused FK regression failed before the repair and passed after it. A separate cross-database case-only SHOW CREATE regression failed before its correction; all 11 dotted-name SQL regressions and the three focused restore tests passed after. The SQL crate's full run passed 478/478 before the final one-line SHOW CREATE correction; the affected 11 tests passed after it. A directory created by the published 0.1.3 binary reopened on the repaired binary: an existing indexed child remained readable, another insert and ALTER succeeded, and deleting both parents cascaded to zero children. On a fresh, untouched 0.1.3 catalog, both mixed orders (old Peacekeeper/new follower and new Peacekeeper/old follower) inserted and deleted an indexed child with the cascade leaving zero children. No schema change was made during either mixed run.

The official pinned paired suite remained **1,791 of 1,812** with the same six direct known failures, fifteen known hook-blocked tests, three upstream skips, and nightly gate exit **0**. The final local run took **352.4 seconds** including the release rebuild; MySQL took 95.8 seconds (exit 0), NADB 100.3 seconds (Mocha exit 11). This local run used uncommitted repair files, so its generated `nadb_commit` field names the previous HEAD; the committed nightly run will supply the repair commit.

| Remaining kind and revealing statement | MySQL 9.7.4 | NADB | Tests affected | Reason |
| --- | --- | --- | ---: | --- |
| ``SHOW INDEX FROM `models` `` after a `FULLTEXT INDEX` | `FULLTEXT` | `BTREE` | 1 | FULLTEXT comes later as one feature. |
| ``ALTER TABLE `models` ADD UNIQUE INDEX `a_b_uniq` USING BTREE (`fieldB`, `fieldA`(5) DESC)`` on MyISAM | Refuses descending index | Accepts it | 1 | Accepted engine difference. |
| The upstream SERIALIZABLE ``UPDATE `users` SET `username`=$1,`updatedAt`=$2 WHERE `username`=$3`` on a second connection | Waits for reading transaction | Returns before it commits | 1 | NADB checks a dependent transaction at COMMIT. |
| `CREATE TABLE ... field GEOMETRY` and the spatial setup variants | Creates the table | Refuses spatial types | 2 direct, 15 blocked | Spatial types are outside the roadmap. |
| `CREATE PROCEDURE foo() SELECT * FROM Users` | Creates routine | Refuses it | 1 | Stored routines come later. |

## Before repairs: wrong results and timing

The statements below come from Sequelize's test or its MySQL query generator. They run after the preceding setup in that test; they are not standalone queries against an empty database.

| Kind and smallest revealing statement or operation | MySQL 9.7.4 | NADB | Tests affected |
| --- | --- | --- | ---: |
| After Sequelize adds `FULLTEXT INDEX` on `models.fieldC`, ``SHOW INDEX FROM `models` `` | Reports `FULLTEXT` | Reports `BTREE` | 1 |
| ``ALTER TABLE `models` ADD UNIQUE INDEX `a_b_uniq` USING BTREE (`fieldB`, `fieldA`(5) DESC)`` on MyISAM | Refuses: `The storage engine for the table doesn't support descending indexes` | Accepts the index | 1 |
| Sequelize removes the key with ``ALTER TABLE `users` DROP CONSTRAINT `PRIMARY` `` and reads `INFORMATION_SCHEMA.TABLE_CONSTRAINTS` | No `PRIMARY` row for `users` | NADB also returned its internal `nadb_system.users` primary row | 1 |
| In a `SERIALIZABLE` transaction, read `users`; on another connection run the dialect's ``UPDATE `users` SET `username`=$1,`updatedAt`=$2 WHERE `username` = $3`` (bindings from the upstream test: `joe`, timestamp, `jan`) | Update waits until the reading transaction commits | Update completes before commit; the upstream four-second check fails | 1 |

The last row establishes a concurrency difference, not a lost confirmed write. Its commit-outcome proof is below.

## Before repairs: refusals

| Kind and smallest revealing statement | MySQL 9.7.4 | NADB | Direct failures | Hook-blocked | Tests affected |
| --- | --- | --- | ---: | ---: | ---: |
| ``SHOW INDEX FROM `archive.UserXYZs` `` after Sequelize syncs that table | Returns index metadata | `ER_NO_SUCH_TABLE`: `test.archive.UserXYZs` does not exist | 31 | 8 | 39 |
| ``ALTER TABLE `archive.users` DROP `firstName` `` after Sequelize syncs that column (other cases use `CHANGE`) | Alters the qualified table | Says the column does not exist | 5 | 0 | 5 |
| ``SHOW FULL COLUMNS FROM `archive.users` `` after Sequelize syncs that table | Returns column descriptions | Empty description, surfaced by Sequelize as `No description found` | 3 | 0 | 3 |
| ``CREATE TABLE IF NOT EXISTS `users` (`id` INTEGER NOT NULL auto_increment , `field` GEOMETRY, PRIMARY KEY (`id`)) ENGINE=InnoDB;`` (other upstream hooks use `POINT`, `LINESTRING`, `POLYGON`) | Creates the spatial column | Refuses spatial types as unsupported | 2 | 15 | 17 |
| `CREATE PROCEDURE foo() SELECT * FROM Users;` | Creates and executes the routine | Refuses stored routines as unsupported | 1 | 0 | 1 |

The qualified-name failures were separate observations in the baseline; the repair established their shared parser cause. All statements above are from the upstream suite or generated by its MySQL dialect; no compatibility test was changed or added to the upstream checkout.

## Why the three tests were skipped

The three pending tests are `should treat deadlocked transaction as rollback`, `should release the connection for a deadlocked transaction (1/2)`, and `should release the connection for a deadlocked transaction (2/2)`. All are inside Sequelize's `describe.skip('deadlock handling')` in `test/integration/transaction.test.js`. Its comment says the intended MySQL/MariaDB deadlock stopped reproducing, so upstream disabled that suite. They were skipped on both endpoints for the same reason; none is counted as a NADB failure.

This is the Sequelize part of M6.3 only. Prisma, Django, Laravel, and Hibernate remain unrun. The baseline measurement used no engine repair, production database, remote cluster, or GitHub job. The later repairs and comparison also stayed local and disposable.

## SERIALIZABLE result proof

The upstream SERIALIZABLE test expects MySQL's competing writer to wait. NADB uses the documented optimistic rule instead: a transaction that has read shared state and then writes checks those reads at COMMIT. The added `--serializable-only` path in [`stream-test.js`](../scripts/stream-test.js) uses a disposable local NADB node: transaction A reads row 2, transaction B changes row 2 and commits, then A uses the value it read to write row 1. A's COMMIT returns 1213 and row 1 remains unchanged. The capped local proof exited 0. This shows the result is safe for a dependent write, while retaining the measured timing difference from MySQL.

## Nightly gate and badge proposal

The runner writes `counts.json`, `badge.json`, and `badge.svg` beside the detailed comparison. The measured repaired run's badge reads **Sequelize 6.37.8 | 98% passed**. The version comes from the pinned upstream version verified by the run; if setup ends before a comparison, the incomplete badge leaves the version off. The numerator is the tests MySQL passes that NADB also passes; the denominator is all tests MySQL passes. The counts, **1,791 of 1,812**, are in the generated SVG's accessible label and on this page. The displayed percentage is rounded down, so 100% requires every MySQL-passing test to pass NADB. Colour uses the exact fraction: below 90% red, 90% to below 95% orange, 95% to below 99% yellow, and 99% or more green. Blocked tests count in the denominator and never in the numerator. The six direct known failures, fifteen hook-blocked tests, and five exact setup-hook fingerprints are listed with reasons in [`sequelize-known-failures.json`](../scripts/sequelize-known-failures.json); the three upstream `describe.skip('deadlock handling')` identities remain separate. The [badge in the README](../README.md) loads from `results` after the first nightly run and links to that run's failure report.

The gate exits 1 for a new NADB failure, a changed known failure fingerprint, a known failure or blocked test that now passes while still listed, or an unexpected MySQL baseline failure. It exits 2 for an incomplete run: an unrecognized failed hook, an unrun test without its listed matching hook, an added skip, a changed test set, or a missing reporter result. A listed hook with the same fingerprint and only its listed blocked tests is a known failure, so it does not make the job red. Setup errors exit 3. An incomplete run writes a new badge marked **incomplete**; if no comparison was made, it says **not measured · incomplete** and never reuses the last figure. The first repaired run exited **2** under the earlier rule that treated all failed hooks as incomplete; replaying its unchanged reporter records through the revised gate exits **0**. The second repaired paired run exited **0** directly, with zero unknown failures, zero stale known entries, and zero unrecognized hooks. Both measured 1,791/1,812. Nine small gate tests pass, including a new failure, stale known entries, an unexpected hook, an unexplained unrun test, a missing figure, floor rounding, and exact colour thresholds. A cold GitHub-hosted run has not been timed.

The proposed nightly workflow is committed as [`sequelize.yml`](../.github/workflows/sequelize.yml) for leader review, but has not been pushed or run on GitHub. On a hosted Ubuntu VM, it runs the one-command pinned suite against disposable MySQL and NADB, uploads the small JSON, badge and failure report, then applies the suite exit code. It publishes `sequelize.svg`, `sequelize-counts.json`, and `sequelize-report.md` to `results` even if the comparison fails. An incomplete run replaces the old badge with one marked **incomplete**; if no comparison exists, it says **not measured · incomplete** and publishes a page explaining that no result was measured. The README points to the `results` badge and current failure page, with no dated local figure. Both this job and the public SQL [`check.yml`](../.github/workflows/check.yml) job use [`publish-results.sh`](../scripts/publish-results.sh): each fetches the current `results` tip, changes only its own files, pushes without force, and retries a rejected push from the new tip. A capped local two-publisher race check preserved both sets of files, and a separate check created an absent `results` branch. No GitHub job was started.
