// node scripts/load-data-file-test.js BINARY [FIRST_PORT]
// LOAD DATA INFILE of the server's own files: which files, for whom, what an
// error leaves, and that the node of the connection reads its own folder.
// A local, disposable cluster. Needs compat/node_modules (mysql2).
'use strict';
const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path');
const { setTimeout: wait } = require('node:timers/promises');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, port = '25400'] = process.argv.slice(2);
const host = '127.0.0.1', base = Number(port), ids = [0, 1, 2], nodes = [];
const env = { NADB_CLUSTER: ids.map(i => i + '=' + (i === 2 ? 'W' : 'D') + '@' + host + ':' + (base + i) + ':' + (base + 3 + i)).join(',') };
const top = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-load-file-')));
const folder = i => `${top}/in${i}`;

function start(i, more, fresh) {
  const args = ['serve', '--id', i, '--dir', `${top}/${i}`, ...more, ...(fresh ? ['--new-cluster'] : []), ...(i === 2 ? [] : ['--mysql', host + ':' + (base + 6 + i)])];
  const log = fs.openSync(`${top}/${i}.log`, 'a');
  nodes[i] = spawn(bin, args.map(String), { env, stdio: ['ignore', 'ignore', log] });
  fs.closeSync(log);
}
async function stop(i) {
  const n = nodes[i];
  if (n && n.exitCode === null && n.signalCode === null) { n.kill('SIGTERM'); await once(n, 'exit'); }
}
async function settled() {
  for (let k = 0; k < 300; k++) {
    await wait(200);
    let status = '';
    try { status = execFileSync(bin, ['status'], { env, encoding: 'utf8', timeout: 5000 }); } catch { continue; }
    const rows = status.split('\n').filter(line => /^[012] /.test(line)), leader = rows.find(line => line.includes('peacekeeper'));
    if (rows.length === 3 && leader && !rows.some(line => /DOWN|behind by|votes in/.test(line))) return Number(leader[0]);
  }
  throw Error('Cluster did not settle');
}
async function as(i, user, run) {
  const c = await mysql.createConnection({ host, port: base + 6 + i, user, password: 'pw', database: 'app', rowsAsArray: true });
  try { await run(async sql => (await c.query(sql))[0], c); } finally { c.destroy(); }
}

(async () => {
  try {
    for (const i of [0, 1]) {
      fs.mkdirSync(folder(i));
      fs.writeFileSync(`${folder(i)}/rows`, `${i + 1}\tnode ${i}\n`);
      fs.writeFileSync(`${folder(i)}/bad`, '50\tgood\nx\tbad\n');
    }
    fs.writeFileSync(`${top}/secret`, '99\tsecret\n');
    // A folder that holds the node's data is refused at the start.
    for (const wrong of [top, `${top}/0`, `${top}/none`]) {
      fs.mkdirSync(`${top}/0`, { recursive: true });
      assert.throws(() => execFileSync(bin, ['serve', '--id', '0', '--dir', `${top}/0`, '--new-cluster', '--secure-file-priv', wrong], { env, stdio: 'pipe', timeout: 5000 }), e => String(e.stderr).includes('--secure-file-priv'), wrong);
    }
    // One with the cluster's key in it too, given either way.
    fs.writeFileSync(`${folder(0)}/key`, 'ab'.repeat(32) + '\n', { mode: 0o600 });
    for (const [more, by] of [[['--key-file', `${folder(0)}/key`], env], [[], { ...env, NADB_KEY_FILE: `${folder(0)}/key` }]]) {
      assert.throws(() => execFileSync(bin, ['serve', '--id', '0', '--dir', `${top}/0`, '--new-cluster', '--secure-file-priv', folder(0), ...more], { env: by, stdio: 'pipe', timeout: 5000 }), e => String(e.stderr).includes('the key file'), more[0]);
    }
    fs.rmSync(`${folder(0)}/key`);
    ids.forEach(i => start(i, [], true));
    let leader = await settled();
    const c = await mysql.createConnection({ host, port: base + 6 + leader, user: 'root' });
    await c.query('CREATE DATABASE app'); await c.query("CREATE USER root IDENTIFIED BY 'pw'"); c.destroy();
    const load = (i, file, how = '') => `LOAD DATA INFILE '${file.startsWith('/') ? '' : folder(i) + '/'}${file}' ${how} INTO TABLE t`;
    const no = (q, sql, errno) => assert.rejects(q(sql), e => (assert.equal(e.errno, errno, sql + ': ' + e.message), true));
    await as(leader, 'root', async q => {
      await q('CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(20))');
      for (const u of ['loader', 'writer']) { await q(`CREATE USER ${u} IDENTIFIED BY 'pw'`); await q(`GRANT SELECT, INSERT ON app.* TO ${u}`); }
      await q('GRANT FILE ON *.* TO loader');
      // Off unless the operator names a folder.
      await no(q, load(leader, 'rows'), 1290);
      assert.deepEqual(await q('SELECT @@secure_file_priv'), [[null]]);
    });
    for (const i of ids) { await stop(i); }
    ids.forEach(i => start(i, i === 2 ? [] : ['--secure-file-priv', folder(i)]));
    leader = await settled();
    for (const i of [leader, 1 - leader]) {
      await as(i, 'loader', async q => {
        assert.deepEqual(await q('SELECT @@secure_file_priv'), [[folder(i) + '/']]);
        await no(q, 'SET GLOBAL secure_file_priv = \'/\'', 1238);
        assert.equal((await q(load(i, 'rows'))).info, 'Records: 1  Deleted: 0  Skipped: 0  Warnings: 0');
        // The same again: an error, and IGNORE; nothing of a bad file stays.
        await no(q, load(i, 'rows'), 1062);
        assert.equal((await q(load(i, 'rows', 'IGNORE'))).info, 'Records: 1  Deleted: 0  Skipped: 1  Warnings: 1');
        await no(q, load(i, 'rows', 'REPLACE'), 1142);
        await no(q, load(i, 'bad'), 1366);
        fs.symlinkSync(`${top}/secret`, `${folder(i)}/link`);
        execFileSync('mkfifo', [`${folder(i)}/pipe`]);
        for (const [file, errno] of [['link', 1290], ['../secret', 1290], [`${top}/secret`, 1290], [`${folder(1 - i)}/rows`, 1290], ['/etc/passwd', 1290], ['none', 13], ['pipe', 1085]]) await no(q, load(i, file), errno);
        await no(q, "LOAD DATA INFILE 'rows' INTO TABLE t", 1290);
      });
      await as(i, 'writer', async q => {
        for (const file of ['rows', 'none', '/etc/passwd']) await no(q, load(i, file), 1045);
      });
      // In a transaction only the failed statement is undone.
      await as(i, 'root', async q => {
        await q('BEGIN');
        await q(`INSERT INTO t VALUES (${70 + i}, 'kept'), (${80 + i}, 'kept')`);
        fs.writeFileSync(`${folder(i)}/again`, `${60 + i}\tnew\n${70 + i}\tagain\n`);
        await no(q, load(i, 'again'), 1062);
        await q('COMMIT');
        assert.deepEqual(await q(`SELECT id FROM t WHERE id IN (${60 + i}, ${70 + i}, ${80 + i}) ORDER BY id`), [[70 + i], [80 + i]]);
      });
    }
    const big = 200000;
    for (const i of [0, 1]) fs.writeFileSync(`${folder(i)}/big`, Array.from({ length: big }, (_, k) => `${1000 + k}\trow ${k}\n`).join(''));
    await as(1 - leader, 'root', async q => {
      await q('DELETE FROM t WHERE id >= 60');
      assert.equal((await q(load(1 - leader, 'big'))).affectedRows, big);
      assert.deepEqual((await q('SELECT COUNT(*), MAX(id) FROM t WHERE id >= 1000')).flat().map(Number), [big, 999 + big]);
    });
    await as(leader, 'root', async q => {
      await q('CREATE TABLE u LIKE t');
      let killed = false;
      const run = as(leader, 'root', async (r, k) => {
        const id = (await r('SELECT CONNECTION_ID()'))[0][0];
        setTimeout(() => q('KILL QUERY ' + id).catch(() => {}), 300);
        await r(load(leader, 'big').replace('TABLE t', 'TABLE u')).catch(e => { killed = e.errno === 1317; });
        assert.deepEqual((await r('SELECT COUNT(*) FROM u')).flat().map(Number), [killed ? 0 : big]);
      });
      await run;
      console.log(killed ? 'a KILL stopped it, and nothing was left' : 'it was done before the KILL came');
    });
    console.log('ok');
  } finally {
    await Promise.all(ids.map(stop));
    fs.rmSync(top, { recursive: true });
  }
})().catch(e => { console.error(e); process.exitCode = 1; });
