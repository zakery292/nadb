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
