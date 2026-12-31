// node scripts/dotted-names-upgrade-test.js NEW_BINARY PUBLISHED_0.1.3 [FIRST_PORT]
// A local, disposable upgrade and rollback. Needs compat/node_modules (mysql2).
'use strict';
const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path');
const { setTimeout: wait } = require('node:timers/promises');
const mysql = require('../compat/node_modules/mysql2/promise');
const [current, old, port = '25360'] = process.argv.slice(2);
const host = '127.0.0.1', base = Number(port), ids = [0, 1, 2], nodes = [];
const env = { NADB_CLUSTER: ids.map(i => i + '=' + (i === 2 ? 'W' : 'D') + '@' + host + ':' + (base + i) + ':' + (base + 3 + i)).join(',') };
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-dotted-'));

function start(i, bin, fresh = false) {
  const args = ['serve', '--id', i, '--dir', dir + '/' + i];
  if (fresh) args.push('--new-cluster');
  if (i !== 2) args.push('--mysql', host + ':' + (base + 6 + i));
  const log = fs.openSync(dir + '/' + i + '.log', 'a');
  nodes[i] = spawn(bin, args.map(String), { env, stdio: ['ignore', 'ignore', log] });
  fs.closeSync(log);
}

async function stop(i) {
  const n = nodes[i];
  if (n && n.exitCode === null && n.signalCode === null) {
    n.kill('SIGTERM');
    await once(n, 'exit');
  }
}

async function settled(up = ids) {
  for (let k = 0; k < 200; k++) {
    await wait(200);
    for (const i of up) {
      if (nodes[i].exitCode !== null || nodes[i].signalCode) throw Error(fs.readFileSync(dir + '/' + i + '.log', 'utf8').slice(-1200));
    }
    const status = execFileSync(current, ['status'], { env, encoding: 'utf8', timeout: 5000 });
    const rows = status.split('\n').filter(line => /^[012] /.test(line) && up.includes(Number(line[0])));
    const leader = rows.find(line => line.includes('peacekeeper'));
    if (rows.length === up.length && leader && !rows.some(line => /DOWN|behind by|votes in/.test(line))) return Number(leader[0]);
  }
  throw Error('Cluster did not settle');
}

async function sql(i, user, run) {
  const c = await mysql.createConnection({ host, port: base + 6 + i, user: user || 'root',
    password: user ? 'local-' + user : '', rowsAsArray: true, connectTimeout: 5000 });
  try { await run(async query => (await c.query({ sql: query, timeout: 10000 }))[0]); }
  finally { c.destroy(); }
}

async function seed(i) {
  await sql(i, '', q => q("CREATE USER root IDENTIFIED BY 'local-root'"));
  await sql(i, 'root', async q => {
    await q('CREATE DATABASE `my.db`');
    await q('USE `my.db`');
    await q('CREATE TABLE t (id INT PRIMARY KEY)');
    await q('INSERT INTO t VALUES (7)');
    await q('CREATE VIEW ok.v AS SELECT * FROM `my.db`.t');
    await q('CREATE TABLE m.`n.alt` (id INT PRIMARY KEY)');
    await q('ALTER TABLE m.`n.alt` ADD COLUMN v INT');
    await q('INSERT INTO m.`n.alt` VALUES (1, 10)');
    await q('CREATE TABLE m.`n.idx` (id INT PRIMARY KEY, v INT)');
    await q('CREATE INDEX ix ON m.`n.idx` (v)');
    await q('CREATE TABLE `m.n.one` (id INT PRIMARY KEY)');
    await q('CREATE VIEW m.`n.v` AS SELECT * FROM m.`n.alt`');
    await q('CREATE TABLE m.child (id INT PRIMARY KEY, p INT, KEY kp(p), FOREIGN KEY(p) REFERENCES m.`n.alt`(id) ON DELETE CASCADE)');
    await q("CREATE USER reader IDENTIFIED BY 'local-reader'");
    await q('GRANT SELECT ON m.`n.alt` TO reader');
    await q('GRANT SELECT ON `my.db`.t TO reader');
  });
}

let value = 10;
async function check(label, leader) {
  await sql(leader, 'root', async q => {
    await q('UPDATE `m`.`n.alt` SET v=v+1 WHERE id=1');
    value++;
    await q('INSERT INTO `m`.`n.alt` VALUES (2, 0)');
    await q('INSERT INTO m.child (id,p) VALUES (1, 2)');
    await q('DELETE FROM `m`.`n.alt` WHERE id=2');
  });
  for (const i of [0, 1]) {
    await sql(i, 'root', async q => {
      assert.deepEqual((await q('SHOW TABLES FROM m')).flat(), ['child', 'n.alt', 'n.idx', 'n.one', 'n.v']);
      assert.ok((await q('SHOW INDEX FROM m.`n.idx`')).some(row => row.includes('ix')));
      assert.deepEqual(await q('SELECT * FROM m.`n.one`'), []);
      assert.deepEqual(await q('SELECT * FROM m.`n.v`'), [[1, value]]);
      assert.deepEqual(await q('SELECT * FROM m.child'), []);
      await q('USE `my.db`');
      assert.deepEqual(await q('SELECT * FROM t'), [[7]]);
      assert.deepEqual(await q('SELECT * FROM ok.v'), [[7]]);
    });
    await sql(i, 'reader', async q => {
      assert.deepEqual(await q('SELECT * FROM m.`n.alt`'), [[1, value]]);
      assert.deepEqual(await q('SELECT * FROM `my.db`.t'), [[7]]);
      for (const table of ['`m.n`.alt', 'my.`db.t`', 'm.`n.idx`']) {
        await assert.rejects(q('SELECT * FROM ' + table), e => e.errno === 1142);
      }
      await assert.rejects(q('UPDATE m.`n.alt` SET v=0'), e => e.errno === 1142);
    });
  }
  console.log(label, 'leader', leader, 'value', value, 'both nodes OK');
}

async function replace(i, bin) {
  await stop(i);
  start(i, bin);
  return settled();
}

(async () => {
  try {
    ids.forEach(i => start(i, old, true));
    let leader = await settled();
    await seed(leader);
    await check('0.1.3', leader);
    leader = await replace(2, current);
    assert.equal(await replace(1 - leader, current), leader);
    await check('old leader, new follower', leader);
    await stop(leader);
    const next = await settled([1 - leader, 2]);
    start(leader, old);
    assert.equal(await settled(), next);
    await check('new leader, old follower', next);
    leader = await replace(1 - next, current);
    await check('upgraded', leader);
    await sql(leader, 'root', async q => {
      // The old nodes must also read definitions written by the new build.
      await q('ALTER TABLE m.child ADD COLUMN extra INT');
      await q('CREATE OR REPLACE VIEW m.`n.v` AS SELECT id, v FROM m.`n.alt`');
      await assert.rejects(q('CREATE DATABASE `new.db`'), /database names containing a dot/);
      await assert.rejects(q('CREATE SCHEMA IF NOT EXISTS `new.db`'), /database names containing a dot/);
    });
    await Promise.all(ids.map(stop));
    ids.forEach(i => start(i, current));
    await check('restarted', await settled());
    leader = await replace(2, old);
    leader = await replace(1 - leader, old);
    await check('rolled back', await replace(leader, old));
  } finally {
    await Promise.all(ids.map(stop));
    fs.rmSync(dir, { recursive: true });
  }
})().catch(e => { console.error(e); process.exitCode = 1; });
