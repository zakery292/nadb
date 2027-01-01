// On a fresh disposable NADB server. This creates its first account.
// node scripts/load-data-policy-test.js MYSQL_PORT
'use strict';
const assert = require('node:assert/strict');
const { Readable } = require('node:stream');
const mysql = require(require.resolve('mysql2/promise', { paths: [__dirname + '/../compat'] }));
const host = Object.values(require('node:os').networkInterfaces()).flat().find(a => a.internal && a.family === 'IPv4').address;
const port = Number(process.argv[2]);

async function run() {
  let sent = 0, data;
  const open = user => mysql.createConnection({
    host, port, user, infileStreamFactory(path) {
      assert.equal(path, 'rows');
      sent++;
      return Readable.from([Buffer.from(data)]);
    }
  });
  const fresh = await open('root');
  try { await fresh.query('CREATE USER root'); } finally { await fresh.end(); }
  const admin = await open('root');
  const q = async sql => (await admin.query(sql))[0];
  try {
    await q('SET GLOBAL local_infile=ON');
    await q('CREATE DATABASE files');
    await q('CREATE TABLE files.t (id INT PRIMARY KEY, n INT)');
    await q('CREATE USER loader');
    await q('ALTER TABLE files.t ENABLE ROW SECURITY');
    await q('CREATE POLICY positive ON files.t TO loader USING (n>0)');
    await q('CREATE TABLE files.base (id INT PRIMARY KEY, x INT)');
    await q('CREATE VIEW files.v AS SELECT id, x AS n FROM files.base WHERE x>0 WITH CHECK OPTION');
    const c = await open('loader');
    const load = "LOAD DATA LOCAL INFILE 'rows' ";
    const into = 'INTO TABLE files.t';
    try {
      await assert.rejects(c.query('SET GLOBAL local_infile=OFF'), { errno: 1227 });
      await assert.rejects(c.query(load + into), { errno: 1142 });
      await q('GRANT INSERT ON files.t TO loader');
      await assert.rejects(c.query(load + 'REPLACE ' + into), { errno: 1142 });
      await assert.rejects(c.query("LOAD DATA INFILE 'rows' " + into), { errno: 1235 });
      assert.equal(sent, 0);
      data = '1\t5\n';
      await c.query(load + into);
      assert.equal(sent, 1);
      data = '2\t5\n3\t-1\n';
      await assert.rejects(c.query(load + into), { errno: 1369 });
      assert.equal(sent, 2);
      assert.deepEqual(await q('SELECT * FROM files.t'), [{id:1,n:5}]);
      await assert.rejects(c.query(load + 'INTO TABLE files.v'), { errno: 1142 });
      assert.equal(sent, 2);
      await q('GRANT INSERT ON files.v TO loader');
      data = '3\t5\n';
      await c.query(load + 'INTO TABLE files.v');
      await assert.rejects(c.query(load + 'INTO TABLE files.base'), { errno: 1142 });
      assert.equal(sent, 3);
      assert.deepEqual(await q('SELECT * FROM files.base'), [{id:3,x:5}]);
      console.log('ok admin, INSERT and DELETE rights, server file refusal and row checks');
    } finally { await c.end(); }
  } finally {
    await q('SET GLOBAL local_infile=OFF').finally(() => admin.end());
  }
}
run().catch(e => { console.error(e); process.exitCode = 1; });
