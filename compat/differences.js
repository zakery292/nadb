// What runs, but not as in MySQL: refused or warned of when a session asks for it (docs/12-check.md).
// NADB_PORT=PORT[,PORT] node --test differences.js
// A disposable local server, best a cluster with both data nodes named: one of them does not lead.
const { test } = require('node:test');
const assert = require('node:assert/strict');
const mysql = require('mysql2/promise');

assert(process.env.NADB_PORT, 'set NADB_PORT for a disposable server');
const ports = process.env.NADB_PORT.split(',').map(Number);

function on(name, run) {
  for (const port of ports) test(`${name} (port ${port})`, async () => {
    const connect = () => mysql.createConnection({ host: '127.0.0.1', port, user: process.env.NADB_USER || 'root', password: process.env.NADB_PWD || '', multipleStatements: true });
    const c = await connect();
    const db = 'differences_' + require('node:crypto').randomBytes(8).toString('hex');
    const q = async (sql) => (await c.query(sql))[0];
    const ways = (w) => q(`SET nadb_differences = '${w}'`);
    try {
      await ways('accept');
      await q(`CREATE DATABASE ${db}`);
      await q(`USE ${db}`);
      await q('CREATE TABLE t (id INT PRIMARY KEY, v INT)');
      await run({ q, ways, c, db, connect });
    } finally {
      await q('ROLLBACK');
      await ways('accept');
      await q(`DROP DATABASE ${db}`);
      await c.end();
    }
  });
}

const refused = (kind) => ({ errno: 1235, sqlState: '42000', message: new RegExp(`^Not as in MySQL: .*\\(nadb_differences: ${kind}\\)$`) });
const KINDS = {
  locks: ['LOCK TABLES t WRITE', '/*!40000 LOCK TABLES t WRITE */', 'FLUSH TABLES WITH READ LOCK'],
  engines: ['CREATE TABLE m (id INT) ENGINE=MEMORY', 'CREATE TABLE m (id INT) /*!40100 ENGINE=MyISAM */', 'ALTER TABLE t ENGINE=MyISAM'],
  settings: ['SET max_join_size = 5', 'SET sql_notes = 1, SESSION completion_type = 1', '/*!40101 SET no_such_setting = 1 */'],
  shows: ['SHOW CREATE TABLE t', 'SHOW INDEX FROM t', 'SHOW GLOBAL STATUS', 'OPTIMIZE TABLE t'],
};

on('each kind is refused, and only that', async ({ q, ways }) => {
  for (const [kind, list] of Object.entries(KINDS)) {
    for (const sql of list) {
      await ways(`${kind}=refuse`);
      await assert.rejects(q(sql), refused(kind), sql);
      assert.equal((await q('SHOW WARNINGS'))[0].Code, 1235);
      await ways(`refuse, ${kind}=accept`);
      await q(sql);
      assert.deepEqual(await q("SHOW WARNINGS"), [], sql);
      await ways('accept');
      await q('DROP TABLE IF EXISTS m');
    }
  }
});

on('a warning, and it runs', async ({ q, ways, c }) => {
  await ways('warn');
  for (const [kind, list] of Object.entries(KINDS)) for (const sql of list) {
    const [r] = await c.query(sql);
    if (r.warningStatus !== undefined) assert.equal(r.warningStatus, 1, sql);
    const [w, more] = await q('SHOW WARNINGS');
    assert.deepEqual([w.Level, Number(w.Code), more], ['Warning', 1235, undefined], sql);
    assert.match(w.Message, refused(kind).message);
    await q('DROP TABLE IF EXISTS m');
  }
});

on('the session reads and sets it', async ({ q, ways, c, connect }) => {
  const now = async () => (await q('SELECT @@nadb_differences AS w'))[0].w;
  assert.equal(await now(), 'accept');
  await ways('locks=refuse, shows=warn');
  assert.equal(await now(), 'locks=refuse,shows=warn');
  assert.deepEqual(Object.keys((await q('SELECT @@SESSION.nadb_differences'))[0]), ['@@SESSION.nadb_differences']);
  assert.equal((await c.execute('SELECT @@session.nadb_differences AS w, id FROM (SELECT 1 AS id) x WHERE id = ?', [1]))[0][0].w, 'locks=refuse,shows=warn');
  await q("SET @was = @@nadb_differences, nadb_differences = 'refuse'");
  assert.equal(await now(), 'refuse');
  await q('SET nadb_differences = @was');
  assert.equal(await now(), 'locks=refuse,shows=warn');
  for (const bad of ["'refused'", "''", "'lock=refuse'", 'NULL', '1']) await assert.rejects(q(`SET nadb_differences = ${bad}`), { errno: 1231 }, bad);
  await assert.rejects(q("SET GLOBAL nadb_differences = 'refuse'"), { errno: 1235 });
  assert.equal(await now(), 'locks=refuse,shows=warn');
  // It is this connection's, and the node's again with DEFAULT.
  const other = await connect();
  const [[node]] = await other.query('SELECT @@nadb_differences AS w, @@global.nadb_differences AS g');
  assert.equal(node.w, node.g);
  await other.end();
  await q('SET nadb_differences = DEFAULT');
  assert.equal(await now(), node.g);
});

on('a refusal ends no transaction and sets nothing', async ({ q, ways }) => {
  await ways('refuse');
  await q('BEGIN');
  await q('INSERT INTO t VALUES (1, 1)');
  for (const list of Object.values(KINDS)) for (const sql of list) await assert.rejects(q(sql), { errno: 1235 }, sql);
  await assert.rejects(q("SET @a = 5, sql_mode = '', max_join_size = 1"), { errno: 1235 });
  const [r] = await q('SELECT @a AS a, @@sql_mode AS m, COUNT(*) AS n FROM t');
  assert.deepEqual([r.a, r.m !== '', Number(r.n)], [null, true, 1]);
  await q('ROLLBACK');
  assert.equal(Number((await q('SELECT COUNT(*) AS n FROM t'))[0].n), 0);
});

on('however it is sent', async ({ q, ways, c }) => {
  await q('CREATE PROCEDURE made() BEGIN CREATE TABLE m (id INT) ENGINE=MEMORY; INSERT INTO t VALUES (7, 7); END');
  await q('CREATE PROCEDURE goes_on() BEGIN DECLARE CONTINUE HANDLER FOR 1235 INSERT INTO t VALUES (8, 8); SHOW INDEX FROM t; END');
  await ways('refuse');
  // In a packet of several: those before it ran, those after it did not.
  await assert.rejects(q('INSERT INTO t VALUES (1, 1); LOCK TABLES t WRITE; INSERT INTO t VALUES (2, 2)'), refused('locks'));
  // Prepared by the driver, and by name: when it is executed, by what is set then.
  await assert.rejects(c.execute('SHOW CREATE TABLE t'), refused('shows'));
  await q("PREPARE s FROM 'SHOW INDEX FROM t'");
  await assert.rejects(q('EXECUTE s'), refused('shows'));
  await ways('accept');
  assert.equal((await q('EXECUTE s')).length, 1);
  assert.equal((await c.execute('SHOW CREATE TABLE t'))[0].length, 1);
  await ways('warn');
  await c.execute('SHOW CREATE TABLE t');
  assert.equal((await q('SHOW WARNINGS')).length, 1);
  await ways('refuse');
  await assert.rejects(c.execute('SHOW CREATE TABLE t'), refused('shows'));
  // MySQL prepares no LOCK TABLES either.
  await assert.rejects(c.execute('LOCK TABLES t WRITE'), { errno: 1295 });
  // In a procedure.
  await assert.rejects(q('CALL made()'), refused('engines'));
  await q('CALL goes_on()');
  assert.deepEqual((await q('SELECT id FROM t ORDER BY id')).map((r) => r.id), [1, 8]);
});

on('a dump can be loaded in a session that accepts', async ({ q, ways }) => {
  const dump = `/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
/*!50503 SET NAMES utf8mb4 */;
/*!40103 SET @OLD_TIME_ZONE=@@TIME_ZONE */;
/*!40103 SET TIME_ZONE='+00:00' */;
/*!40014 SET @OLD_UNIQUE_CHECKS=@@UNIQUE_CHECKS, UNIQUE_CHECKS=0 */;
/*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */;
/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;
/*!40111 SET @OLD_SQL_NOTES=@@SQL_NOTES, SQL_NOTES=0 */;
DROP TABLE IF EXISTS d;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE d (id INT NOT NULL, PRIMARY KEY (id)) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
/*!40101 SET character_set_client = @saved_cs_client */;
LOCK TABLES d WRITE;
/*!40000 ALTER TABLE d DISABLE KEYS */;
INSERT INTO d VALUES (1),(2);
/*!40000 ALTER TABLE d ENABLE KEYS */;
UNLOCK TABLES;
/*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */;
/*!40101 SET SQL_MODE=@OLD_SQL_MODE */;
/*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */;
/*!40014 SET UNIQUE_CHECKS=@OLD_UNIQUE_CHECKS */;
/*!40111 SET SQL_NOTES=@OLD_SQL_NOTES */;`;
  await ways('refuse');
  await assert.rejects(q(dump), refused('locks'));
  // Its LOCK TABLES is all that stands in the way.
  for (const w of ['refuse, locks=accept', 'accept']) {
    await ways(w);
    await q(dump);
    assert.equal(Number((await q('SELECT COUNT(*) AS n FROM d'))[0].n), 2);
  }
});
