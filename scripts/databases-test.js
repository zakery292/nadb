// Run against a fresh local node, or two data nodes of one fresh cluster.
// node scripts/databases-test.js PORT [SECOND_PORT]
'use strict';
const assert = require('node:assert/strict');
const mysql = require('../compat/node_modules/mysql2/promise');
const port = Number(process.argv[2]), other = Number(process.argv[3] || port);
assert.ok([port, other].every(n => Number.isInteger(n) && n > 0 && n < 65536));
const connect = (database, at = port, user = 'root', password = '') =>
  mysql.createConnection({ host: '127.0.0.1', port: at, user, password, database, flags: '-CLIENT_QUERY_ATTRIBUTES', rowsAsArray: true });
const denied = (p, code) => assert.rejects(p, e => e.errno === code && e.sqlState === '42000');

// mysql2 has no public select-db method. COM_INIT_DB has the same
// payload and OK/error response as COM_QUERY, with command byte 2.
async function initDb(c, database) {
  const raw = c.connection, write = raw.writePacket;
  raw.writePacket = function (packet) {
    assert.equal(packet.buffer[packet.start + 4], 3);
    packet.buffer[packet.start + 4] = 2;
    return write.call(this, packet);
  };
  try { await c.query(database); } finally { raw.writePacket = write; }
}

async function main() {
  let c = await connect();
  const query = async sql => (await c.query(sql))[0];
  try {
    const long = 'x'.repeat(65);
    await denied(connect(long), 1059);
    await denied(initDb(c, long), 1059);
    for (const verb of ['USE', 'CREATE DATABASE', 'SHOW CREATE DATABASE', 'DROP DATABASE']) {
      await denied(query(verb + ' ' + long), 1059);
    }
    await assert.rejects(query('CREATE DATABASE mysql'), e => e.errno === 3552 && e.sqlState === 'HY000');
    await query('CREATE DATABASE main CHARACTER SET latin1');
    await assert.rejects(query('ALTER DATABASE DEFAULT CHARACTER SET ascii'), e => e.errno === 1046);
    assert.match((await query('SHOW CREATE DATABASE main'))[0][1], /CHARACTER SET latin1/);
    await query('CREATE TABLE main.fallback (id INT PRIMARY KEY)');
    await denied(connect('kk'), 1049);
    await denied(query('USE kk'), 1049);
    await query('CREATE DATABASE kk');
    await assert.rejects(query('CREATE DATABASE kk'), e => e.errno === 1007);
    assert.equal((await query('CREATE DATABASE IF NOT EXISTS kk')).warningStatus, 1);
    assert.equal((await query('SHOW WARNINGS'))[0][1], 1007);
    const second = await connect('kk', other);
    await second.end();
    await initDb(c, 'kk');
    await denied(initDb(c, 'missing'), 1049);
    assert.deepEqual(await query('SELECT DATABASE()'), [['kk']]);
    await query('USE kk');
    await denied(query('USE missing'), 1049);
    assert.deepEqual(await query('SELECT DATABASE()'), [['kk']]);
    await query('DROP DATABASE kk');
    assert.deepEqual(await query('SELECT DATABASE()'), [[null]]);
    for (const sql of ['SELECT * FROM fallback', 'INSERT INTO fallback VALUES (1)', 'CREATE TABLE accidental (id INT)', 'SHOW TABLES']) {
      await assert.rejects(query(sql), e => e.errno === 1046 && e.sqlState === '3D000');
    }
    assert.deepEqual(await query('SELECT * FROM main.fallback'), []);
    await query('DROP DATABASE main');
    await assert.rejects(query('DROP DATABASE kk'), e => e.errno === 1008);
    assert.equal((await query('DROP DATABASE IF EXISTS kk')).warningStatus, 1);
    assert.equal((await query('SHOW WARNINGS'))[0][1], 1008);
    await query("CREATE USER root IDENTIFIED BY 'local-root'");
    await c.end();
    c = await connect(undefined, port, 'root', 'local-root');
    await query('CREATE DATABASE kk');
    await query("CREATE USER reader IDENTIFIED BY 'local-reader'");
    const reader = db => connect(db, other, 'reader', 'local-reader');
    await denied(reader('kk'), 1044);
    await denied(reader('missing'), 1044);
    const bare = await reader();
    try {
      assert.deepEqual((await bare.query('SHOW DATABASES'))[0], [['information_schema'], ['performance_schema']]);
      await denied(bare.query('USE performance_schema'), 1044);
      await denied(bare.query('SHOW CREATE DATABASE kk'), 1044);
    } finally { await bare.end(); }
    await query('CREATE ROLE reports');
    await query('GRANT SELECT ON kk.* TO reports');
    await query('GRANT reports TO reader');
    await query('SET DEFAULT ROLE reports TO reader');
    await query('GRANT SELECT ON missing.* TO reader');
    await denied(reader('missing'), 1049);
    const r = await reader('kk');
    try {
      await denied(r.query('USE missing'), 1049);
      assert.deepEqual((await r.query("SHOW DATABASES LIKE 'kk'"))[0], [['kk']]);
      await denied(r.query('CREATE DATABASE missing'), 1044);
      await denied(r.query('DROP DATABASE kk'), 1044);
      await denied(r.query('ALTER DATABASE kk CHARACTER SET ascii'), 1044);
      await query('CREATE DATABASE hidden_db');
      await query('CREATE TABLE hidden_db.t (id INT PRIMARY KEY, v INT)');
      await denied(initDb(r, 'hidden_db'), 1044);
      assert.deepEqual((await r.query("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME IN ('kk', 'hidden_db')"))[0], [['kk']]);
      await query('GRANT SELECT (id) ON hidden_db.t TO reader');
      await initDb(r, 'hidden_db');
      assert.deepEqual((await r.query("SHOW DATABASES LIKE 'hidden_db'"))[0], [['hidden_db']]);
      await query('DROP DATABASE kk');
      await denied(r.query('USE kk'), 1049);
      await query('CREATE DATABASE kk');
      await query('CREATE TABLE kk.t (id INT PRIMARY KEY)');
      await query('INSERT INTO kk.t VALUES (71)');
      await r.query('USE kk');
      assert.deepEqual((await r.query('SELECT id FROM t'))[0], [[71]]);
      await query('GRANT ALTER ON kk.* TO reader');
      await r.query('ALTER DATABASE kk CHARACTER SET ascii');
    } finally { await r.end(); }
  } finally { await c.end(); }
}

main().catch(e => { console.error(e); process.exit(1); });
