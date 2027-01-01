// Run against a disposable local server with NADB_PORT set.
// Each test creates a separate schema and removes it when the connection closes.
const { test } = require('node:test');
const assert = require('node:assert/strict');
const mysql = require('mysql2/promise');

function command(name, run) {
  test(name, async () => {
    assert(process.env.NADB_PORT, 'set NADB_PORT for a disposable server');
    const c = await mysql.createConnection({
      host: '127.0.0.1', port: Number(process.env.NADB_PORT),
      user: process.env.NADB_USER || 'root', password: process.env.NADB_PWD || '',
      supportBigNumbers: true, bigNumberStrings: true,
    });
    const db = 'commands_' + require('node:crypto').randomBytes(8).toString('hex');
    const query = async sql => (await c.query(sql))[0];
    try {
      await query('CREATE DATABASE ' + db);
      try {
        await query('USE ' + db);
        await run(query, db, c);
      } finally {
        await query('ROLLBACK');
        await query('DROP DATABASE ' + db);
      }
    } finally {
      await c.end();
    }
  });
}

command('CHECKSUM reads the transaction without committing it', async (q, db) => {
  await q('CREATE TABLE t (id INT PRIMARY KEY, v TEXT)');
  await q('BEGIN');
  await q("INSERT INTO t VALUES (1,'a'), (2,NULL)");
  const [a, missing] = await q('CHECKSUM TABLE t, missing EXTENDED');
  assert.equal(a.Table, db + '.t');
  assert.notEqual(BigInt(a.Checksum), 0n);
  assert.deepEqual(missing, { Table: db + '.missing', Checksum: null });
  assert.equal(Number((await q('SHOW WARNINGS'))[0].Code), 1146);
  assert.equal((await q('CHECKSUM TABLE t QUICK'))[0].Checksum, null);
  await q('ROLLBACK');
  assert.equal(BigInt((await q('CHECKSUM TABLE t'))[0].Checksum), 0n);
});

command('GET DIAGNOSTICS keeps conditions across assignments', async (q, db) => {
  await q('CREATE TABLE t (id INT PRIMARY KEY)');
  await q('INSERT IGNORE INTO t VALUES (1), (1), (2)');
  await q('GET CURRENT DIAGNOSTICS @n=NUMBER, @r=ROW_COUNT');
  await q('GET DIAGNOSTICS CONDITION @n @s=RETURNED_SQLSTATE, @e=MYSQL_ERRNO, @m=MESSAGE_TEXT');
  await q('GET DIAGNOSTICS CONDITION 1 @origin=CLASS_ORIGIN, @col=COLUMN_NAME');
  const [row] = await q('SELECT @n n, @r r, @s s, @e e, @m m, @origin o, @col c');
  assert.equal(Number(row.n), 1);
  assert.equal(Number(row.r), 2);
  assert.equal(row.s, '23000');
  assert.equal(Number(row.e), 1062);
  assert.match(row.m, /Duplicate entry/i);
  assert.equal(row.o, 'ISO 9075');
  assert.equal(row.c, '');
  await assert.rejects(q('SELECT * FROM missing'), { errno: 1146 });
  await q('GET DIAGNOSTICS CONDITION 1 @s=RETURNED_SQLSTATE, @m=MESSAGE_TEXT');
  await q('GET DIAGNOSTICS CONDITION 0 @s=RETURNED_SQLSTATE');
  const warnings = await q('SHOW WARNINGS');
  assert.deepEqual(warnings.map(w => Number(w.Code)), [1146, 1758]);
  assert.deepEqual((await q('SELECT @s s, @m m'))[0], { s: '42S02', m: "Table '" + db + ".missing' doesn't exist" });
});

command('EXPLAIN reports the chosen access without running a write', async (q, db, c) => {
  await q('CREATE TABLE t (id INT PRIMARY KEY, v TEXT)');
  await q("INSERT INTO t VALUES (1,'a')");
  assert.equal((await q('SELECT @@session.explain_format AS f'))[0].f, 'TREE');
  const [plan] = await q('EXPLAIN SELECT * FROM t');
  assert.deepEqual(Object.keys(plan), ['EXPLAIN']);
  assert.match(plan.EXPLAIN, /-> Table scan on t/);
  const [json] = await q('EXPLAIN FORMAT=JSON SELECT * FROM t');
  const doc = JSON.parse(json.EXPLAIN);
  assert.equal(doc.query_type, 'select');
  assert.equal(doc.query_plan.table_name, 't');
  assert.equal(doc.query_plan.access_type, 'table');
  assert.equal(doc.query_plan.estimated_total_cost, undefined);
  await q("SET SESSION explain_format='TRADITIONAL'");
  assert.equal((await q('EXPLAIN SELECT * FROM t WHERE id=1'))[0].key, 'PRIMARY');
  const [[tree]] = await c.execute('EXPLAIN FORMAT=TREE DELETE FROM t WHERE id=?', [1]);
  assert.match(tree.EXPLAIN, /PRIMARY/);
  assert.equal((await q('SELECT v FROM t'))[0].v, 'a');
  await q('SET explain_format=DEFAULT');
  assert.equal((await q("SHOW VARIABLES LIKE 'explain_format'"))[0].Value, 'TREE');
  await assert.rejects(q("SET explain_format='bogus'"), { errno: 1231 });
});

command('SHOW reports the facilities of this server', async q => {
  const [status] = await q('SHOW ENGINE INNODB STATUS');
  assert.deepEqual(Object.keys(status), ['Type', 'Name', 'Status']);
  assert.equal(status.Type, 'nadb');
  assert.match(status.Status, /LSM/);
  // What nadb has not is missing, not a mistake: a PREPARE of it is taken, as in MySQL.
  for (const missing of ['INNODB MUTEX', 'PERFORMANCE_SCHEMA STATUS']) {
    await q(`PREPARE p FROM 'SHOW ENGINE ${missing}'`);
    await assert.rejects(q(`SHOW ENGINE ${missing}`), { errno: 1235 });
  }
  await assert.rejects(q('SHOW ENGINE INNODB'), { errno: 1064 });
  const [engine] = await q('SHOW ENGINES');
  assert.equal(engine.Engine, 'nadb');
  assert.equal(engine.Savepoints, 'YES');
  const plugins = await q('SHOW PLUGINS');
  assert.deepEqual(Object.keys(plugins[0]), ['Name', 'Status', 'Type', 'Library', 'License']);
  assert.ok(plugins.some(p => p.Name === engine.Engine && p.Type === 'STORAGE ENGINE'));
  const rights = await q('SHOW PRIVILEGES');
  assert.deepEqual(Object.keys(rights[0]), ['Privilege', 'Context', 'Comment']);
  assert.ok(rights.some(p => p.Privilege === 'Select'));
  await assert.rejects(q("SHOW CREATE USER 'missing'@'%'"), { errno: 1396 });
});

command('COMPRESS uses MySQL framing and UNCOMPRESS reads MySQL 9.7.4 streams', async q => {
  const [r] = await q("SELECT HEX(COMPRESS(REPEAT('abc ',30))) z, HEX(COMPRESS(0x1f)) pad, HEX(COMPRESS('')) empty_z, COMPRESS(NULL) n");
  // The encoder may choose different DEFLATE blocks from MySQL's.
  const z = Buffer.from(r.z, 'hex'), pad = Buffer.from(r.pad, 'hex');
  assert.equal(z.readUInt32LE(), 120);
  assert.equal(require('node:zlib').inflateSync(z.subarray(4)).toString(), 'abc '.repeat(30));
  assert.equal(pad.readUInt32LE(), 1);
  assert.equal(r.pad.slice(-4), '202E');
  assert.deepEqual(require('node:zlib').inflateSync(pad.subarray(4, -1)), Buffer.of(31));
  assert.equal(r.empty_z, '');
  assert.equal(r.n, null);
  // These two streams came from COMPRESS on MySQL 9.7.4.
  const [source] = await q("SELECT UNCOMPRESS(0x78000000789C4B4C4A56481C000C0013A72635) z, HEX(UNCOMPRESS(0x01000000789C930700002000202E)) pad");
  assert.equal(source.z.toString(), 'abc '.repeat(30));
  assert.equal(source.pad, '1F');
  assert.equal((await q("SELECT UNCOMPRESS(COMPRESS('abc')) AS v"))[0].v.toString(), 'abc');
  await q("SELECT UNCOMPRESS('x')");
  assert.equal(Number((await q('SHOW WARNINGS'))[0].Code), 1259);
  const [f] = await q("SELECT FORMAT_BYTES(512) b, FORMAT_PICO_TIME(188732396662000) t, VALIDATE_PASSWORD_STRENGTH('example') v");
  assert.equal(f.b, ' 512 bytes');
  assert.equal(f.t, '3.15 min');
  assert.equal(Number(f.v), 0);
});

command('CREATE TABLE applies IGNORE and REPLACE in SELECT order', async q => {
  await q('CREATE TABLE source_rows (id INT, v INT)');
  await q('INSERT INTO source_rows VALUES (1,10), (1,20), (2,30)');
  const ignored = await q('CREATE TABLE ig (PRIMARY KEY(id)) IGNORE AS SELECT * FROM source_rows ORDER BY v');
  assert.equal(ignored.affectedRows, 2);
  const warnings = await q('SHOW WARNINGS');
  assert.deepEqual(warnings.map(w => Number(w.Code)), [1062]);
  assert.equal(warnings[0].Level, 'Warning');
  assert.equal(warnings[0].Message, "Duplicate entry '1' for key 'ig.PRIMARY'");
  assert.deepEqual(await q('SELECT * FROM ig ORDER BY id'), [{ id: 1, v: 10 }, { id: 2, v: 30 }]);
  const replaced = await q('CREATE TABLE rep (PRIMARY KEY(id)) REPLACE SELECT * FROM source_rows ORDER BY v');
  assert.equal(replaced.affectedRows, 4);
  assert.deepEqual(await q('SHOW WARNINGS'), []);
  assert.deepEqual(await q('SELECT * FROM rep ORDER BY id'), [{ id: 1, v: 20 }, { id: 2, v: 30 }]);
  await assert.rejects(q('CREATE TABLE ordinary (PRIMARY KEY(id)) AS SELECT * FROM source_rows'), { errno: 1062 });
  assert.deepEqual(await q("SHOW TABLES LIKE 'ordinary'"), []);
});
