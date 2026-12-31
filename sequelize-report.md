# Sequelize v6.37.8 MySQL integration comparison

Upstream commit: `cb7f99ad05de56137672ab95586359ff6ceba004`. Identical upstream tests and settings; only the loopback port changes.

**MySQL-passing tests also passed by NADB: 98% passed (1,791 of 1,812).**

| Outcome | Tests |
| --- | ---: |
| passed on both | 1791 |
| failed only on nadb | 6 |
| failed on both | 0 |
| failed only on MySQL | 0 |
| skipped | 3 |
| not reached after a hook failure | 15 |
| other status difference | 0 |

Total registered: 1815.

The upstream `describe.skip("deadlock handling")` disables its three MySQL/MariaDB deadlock tests because the intended deadlock stopped reproducing on those engines.

## failed only on nadb

- test/integration/data-types.test.js: [MYSQL] DataTypes calls parse and bindParam for GEOMETRY [MySQL pass; NADB fail] — Spatial column types are outside the NADB roadmap; the table creation is refused.
- test/integration/data-types.test.js: [MYSQL] DataTypes should parse null GEOMETRY field [MySQL pass; NADB fail] — Spatial column types are outside the NADB roadmap; the table creation is refused.
- test/integration/model.test.js: [MYSQL] Model constructor should allow the user to specify indexes in options [MySQL pass; NADB fail] — FULLTEXT is deferred as a whole feature; NADB reports the index as BTREE.
- test/integration/model.test.js: [MYSQL] Model constructor descending indices (MySQL 8 specific) complains about missing support for descending indexes [MySQL pass; NADB fail] — Accepted difference: NADB accepts a MyISAM descending index that MySQL 9.7.4 refuses.
- test/integration/sequelize/query.test.js: [MYSQL] Sequelize query executes stored procedures [MySQL pass; NADB fail] — Stored procedures are deferred; NADB refuses CREATE PROCEDURE.
- test/integration/transaction.test.js: [MYSQL] Transaction isolation levels should block updates after reading a row using SERIALIZABLE [MySQL pass; NADB fail] — Accepted timing difference: NADB validates dependent reads at COMMIT and refuses a stale transaction instead of blocking the competing writer.

## skipped

- test/integration/transaction.test.js: [MYSQL] Transaction deadlock handling should treat deadlocked transaction as rollback [MySQL pending; NADB pending]
- test/integration/transaction.test.js: [MYSQL] Transaction deadlock handling should release the connection for a deadlocked transaction (1/2) [MySQL pending; NADB pending]
- test/integration/transaction.test.js: [MYSQL] Transaction deadlock handling should release the connection for a deadlocked transaction (2/2) [MySQL pending; NADB pending]

## not reached after a hook failure

- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY works with aliases fields [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY should create a geometry object [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY should update a geometry object [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY works with crs field [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY(POINT) should create a geometry object [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY(POINT) should update a geometry object [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY(POINT) works with crs field [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY(LINESTRING) should create a geometry object [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY(LINESTRING) should update a geometry object [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY(LINESTRING) works with crs field [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY(POLYGON) should create a geometry object [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY(POLYGON) works with crs field [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model GEOMETRY(POLYGON) should update a geometry object [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model sql injection attacks should properly escape the single quotes [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
- test/integration/model/geometry.test.js: [MYSQL] Model sql injection attacks should properly escape the single quotes in coordinates [MySQL pass; NADB unrun] — Spatial CREATE TABLE in the upstream setup hook is refused; the test body is not reached.
