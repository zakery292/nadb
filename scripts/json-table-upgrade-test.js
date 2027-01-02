// node scripts/json-table-upgrade-test.js NEW_BINARY PUBLISHED_0.1.7 [FIRST_PORT]
// JSON_TABLE in the catalog of a mixed cluster, and the FILE privilege: refused
// until every data node knows them, then made, and read by both. A local, disposable cluster of two
// data nodes and a witness. Needs compat/node_modules (mysql2).
'use strict';
const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path');
const { setTimeout: wait } = require('node:timers/promises');
const mysql = require('../compat/node_modules/mysql2/promise');
const [current, old, port = '25380'] = process.argv.slice(2);
const host = '127.0.0.1', base = Number(port), ids = [0, 1, 2], nodes = [];
const env = { NADB_CLUSTER: ids.map(i => i + '=' + (i === 2 ? 'W' : 'D') + '@' + host + ':' + (base + i) + ':' + (base + 3 + i)).join(',') };
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-json-table-'));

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

async function settled() {
  for (let k = 0; k < 300; k++) {
    await wait(200);
    for (const i of ids) {
      if (nodes[i].exitCode !== null || nodes[i].signalCode) throw Error(fs.readFileSync(dir + '/' + i + '.log', 'utf8').slice(-1200));
    }
    let status = '';
    try { status = execFileSync(current, ['status'], { env, encoding: 'utf8', timeout: 5000 }); } catch { continue; }
    const rows = status.split('\n').filter(line => /^[012] /.test(line));
    const leader = rows.find(line => line.includes('peacekeeper'));
    if (rows.length === 3 && leader && !rows.some(line => /DOWN|behind by|votes in/.test(line))) return Number(leader[0]);
  }
  throw Error('Cluster did not settle');
}

async function sql(i, run) {
  const c = await mysql.createConnection({ host, port: base + 6 + i, user: 'root', password: 'local-root', database: 'app', rowsAsArray: true, connectTimeout: 5000 });
  try { await run(async query => (await c.query({ sql: query, timeout: 10000 }))[0]); }
  finally { c.destroy(); }
}

const rows = "SELECT t.id, j.v FROM t, JSON_TABLE(t.doc, '$[*]' COLUMNS (v INT PATH '$')) j";
const kept = [`CREATE VIEW v AS ${rows}`, `CREATE PROCEDURE p() ${rows} ORDER BY 1, 2`,
  "CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW SET NEW.n = (SELECT SUM(v) FROM JSON_TABLE(NEW.doc, '$[*]' COLUMNS (v INT PATH '$')) j)"];

(async () => {
  try {
    ids.forEach(i => start(i, old, true));
    let leader = await settled();
    const c = await mysql.createConnection({ host, port: base + 6 + leader, user: 'root' });
    await c.query('CREATE DATABASE app'); await c.query("CREATE USER root IDENTIFIED BY 'local-root'"); c.destroy();
    await sql(leader, async q => {
      await q('CREATE TABLE t (id INT PRIMARY KEY, doc JSON, n INT)');
      await q("INSERT INTO t VALUES (1, '[1,2]', 3)");
      await assert.rejects(q(rows), e => e.errno === 1235);
    });
    // New Peacekeeper, old follower.
    const last = leader;
    await stop(2); start(2, current); await settled();
    await stop(1 - last); start(1 - last, current); await settled();
    await stop(last); await wait(3000); start(last, old);
    leader = await settled();
    assert.equal(leader, 1 - last);
    await sql(leader, async q => {
      for (const make of kept) await assert.rejects(q(make), e => e.errno === 1235 && e.message.includes(`node ${last} has not shown`), make);
      assert.deepEqual(await q(rows + ' ORDER BY 1, 2'), [[1, 1], [1, 2]]);
      await q("CREATE USER loader IDENTIFIED BY 'x'");
      await q("CREATE USER second IDENTIFIED BY 'x'");
      await q('GRANT SELECT ON app.* TO loader');
      await assert.rejects(q('GRANT FILE ON *.* TO loader'), e => e.errno === 1235 && e.message.includes('FILE'));
      // (With all the others it goes: the old node knows what ALL is.)
      await q('GRANT ALL ON *.* TO second');
      await q(`INSERT INTO t SELECT v + 10, '[5]', 5 FROM JSON_TABLE('[1]', '$[*]' COLUMNS (v INT PATH '$')) j`);
    });
    await sql(last, async q => {
      assert.deepEqual(await q('SELECT id, n FROM t ORDER BY id'), [[1, 3], [11, 5]]);
      assert.deepEqual(await q('SHOW TABLES'), [['t']]);
    });
    console.log('mixed: reads and writes with it, none kept in the catalog, the old node runs');
    await stop(last); start(last, current);
    leader = await settled();
    await sql(leader, async q => {
      for (const make of kept) await q(make);
      await q('GRANT FILE ON *.* TO loader');
      await q("INSERT INTO t (id, doc) VALUES (20, '[7,8]')");
    });
    await settled();
    for (const i of [0, 1]) {
      await sql(i, async q => {
        const want = [[1, 1], [1, 2], [11, 5], [20, 7], [20, 8]];
        assert.deepEqual(await q('SELECT * FROM v ORDER BY 1, 2'), want);
        assert.deepEqual((await q('CALL p()'))[0], want);
        assert.deepEqual(await q('SELECT n FROM t WHERE id = 20'), [[15]]);
        assert.deepEqual((await q('SHOW GRANTS FOR loader')).flat(), ['GRANT FILE ON *.* TO `loader`@`%`', 'GRANT SELECT ON `app`.* TO `loader`@`%`']);
        for (const all of ['root', 'second']) assert.match((await q('SHOW GRANTS FOR ' + all))[0][0], /^GRANT ALL PRIVILEGES ON \*\.\* TO/);
      });
    }
    console.log('upgraded: view, procedure, trigger and FILE made and read on both nodes');
  } finally {
    await Promise.all(ids.map(stop));
    fs.rmSync(dir, { recursive: true });
  }
})().catch(e => { console.error(e); process.exitCode = 1; });
