// node scripts/catalog-queue-test.js MYSQL_PORT
// On a disposable local data node. Needs mysql2 from compat.
'use strict';
const assert = require('node:assert/strict');
const mysql = require(require.resolve('mysql2/promise', {paths: [__dirname + '/../compat']}));
const host = Object.values(require('node:os').networkInterfaces()).flat()
  .find(a => a.internal && a.family === 'IPv4').address;
const port = Number(process.argv[2]);
const db = 'catalog_queue_' + process.pid;

async function run() {
  const clients = [];
  const open = async () => {
    const c = await mysql.createConnection({host, port, user: 'root'});
    clients.push(c);
    return c;
  };
  try {
    const ddl = await open(), writer = await open();
    await ddl.query('CREATE DATABASE ' + db);
    await ddl.query('CREATE TABLE ' + db + '.t (id INT PRIMARY KEY)');
    await writer.query('INSERT INTO ' + db + '.t VALUES (1)');
    const readers = await Promise.all(Array.from({length: 20}, open));
    // Fill all 16 ordinary slots. The remaining SELECTs qualify for the
    // two short-query workers (no outer FROM). The catalog used to wait
    // behind them after DDL.
    const text = 'SELECT (SELECT SLEEP(3) FROM ' + db + '.t LIMIT 1) AS n';
    let completed = 0;
    const all = Promise.all(readers.map(async c => {
      const [rows] = await c.query(text);
      ++completed;
      assert.equal(Number(rows[0].n), 0);
    }));
    // Allow the requests to reach the server. SHOW PROCESSLIST here may
    // itself need to read the account tables through the busy queue.
    await new Promise(resolve => setTimeout(resolve, 500));
    assert.equal(completed, 0, 'the readers must overlap');
    const start = performance.now();
    await ddl.query('CREATE TABLE ' + db + '.u (k INT PRIMARY KEY)');
    const created = performance.now();
    const [r] = await writer.query('INSERT INTO ' + db + '.u VALUES (2)');
    const written = performance.now(), beforeWrite = completed;
    await all;
    assert.equal(r.affectedRows, 1);
    assert.equal(beforeWrite, 0, 'the catalog waited for user SELECTs');
    console.log('ok DDL and confirmed INSERT before any of the twenty SELECTs',
      Math.round(created - start), Math.round(written - created), 'ms');
  } finally {
    await Promise.all(clients.map(c => c.end()));
  }
}
run().catch(e => { console.error(e); process.exitCode = 1; });
