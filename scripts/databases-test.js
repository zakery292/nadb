// Run against a fresh local node, or two data nodes of one fresh cluster.
// node scripts/databases-test.js PORT [SECOND_PORT]
'use strict';
const assert = require('node:assert/strict');
const mysql = require('../compat/node_modules/mysql2/promise');
const port = Number(process.argv[2]), other = Number(process.argv[3] || port);
assert.ok([port, other].every(n => Number.isInteger(n) && n > 0 && n < 65536));
const connect = (database, at = port, user = 'root', password = '') =>
  mysql.createConnection({ host: '127.0.0.1', port: at, user, password, database, rowsAsArray: true });
const denied = (p, code) => assert.rejects(p, e => e.errno === code && e.sqlState === '42000');

async function main() {
  let c = await connect();
  const query = async sql => (await c.query(sql))[0];
  try {
    await denied(connect('kk'), 1049);
    await denied(query('USE kk'), 1049);
    await query('CREATE DATABASE kk');
    await assert.rejects(query('CREATE DATABASE kk'), e => e.errno === 1007);
    assert.equal((await query('CREATE DATABASE IF NOT EXISTS kk')).warningStatus, 1);
    assert.equal((await query('SHOW WARNINGS'))[0][1], 1007);
    const second = await connect('kk', other);
    await second.end();
    await query('USE kk');
    await denied(query('USE missing'), 1049);
    assert.deepEqual(await query('SELECT DATABASE()'), [['kk']]);
    await query('DROP DATABASE kk');
    assert.deepEqual(await query('SELECT DATABASE()'), [[null]]);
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
    } finally { await r.end(); }
  } finally { await c.end(); }
}

main().catch(e => { console.error(e); process.exit(1); });
