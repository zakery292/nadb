// A console backup on a cluster that changes meanwhile, on disposable nodes:
// what the copy holds (empty databases too), a cluster without accounts, a
// hand-over and a planned stop during a copy, and older nodes beside new ones.
//   NADB_BIN=... [NADB_OLD=...] [NADB_AS_ROOT='sudo -E'] node scripts/console-backup-cluster.js
'use strict';
const assert = require('node:assert/strict');
const { execFileSync, spawnSync } = require('node:child_process');
const { randomBytes } = require('node:crypto');
const fs = require('node:fs'), path = require('node:path');
const { dir, bin, ids, nodes, env, password, start, stop, mysql, until, request, login, otp, sleep } = require('./console-factor');
const old = process.env.NADB_OLD;
const folder = i => path.join(dir, 'backups-' + i);
const conf = i => path.join(dir, 'node-' + i + '.conf');
const cli = (...args) => spawnSync(bin, args, { env, encoding: 'utf8', timeout: 60000 });
// (An older version does not know the setting.)
const boot = (i, fresh, binary = bin) => start(i, binary, fresh, binary === bin ? ['--config', conf(i)] : []);
const leader = () => until(() => {
  const line = cli('status').stdout.split('\n').find(s => s.includes('peacekeeper'));
  return line && { id: Number(line.trim().split(/\s+/)[0]) };
}).then(l => l.id);
const parts = i => fs.readdirSync(folder(i)).filter(n => n.endsWith('.part'));
const rows = r => { assert.equal(r.status, 0, String(r.stderr)); return String(r.stdout); };
let secret, recovery, step = 0, token;

async function code() {
  while (step >= Math.floor(Date.now() / 30000) + 1) await sleep(300);
  step = Math.max(step + 1, Math.floor(Date.now() / 30000));
  return otp(secret, step);
}
const list = i => request(i, 'backup', null, token);
const ready = i => until(async () => { const r = await list(i); return r.ok && !r.busy && r; });
async function run(i) {
  const first = await until(async () => { const r = await request(i, 'backup', { action: 'backup' }, token); return r.ticket && r; });
  return request(i, 'backup', { action: 'backup', ticket: first.ticket, code: await code() }, token);
}
// Starts one on `owner` and stops `pause` in its tracks as the copy begins.
async function during(owner, pause, what) {
  let seen = false;
  const watch = fs.watch(folder(owner), (_, name) => {
    if (!seen && name?.endsWith('.part')) { seen = true; if (pause !== null) nodes[pause].kill('SIGSTOP'); }
  });
  try {
    const going = run(owner);
    // (A fresh code can take half a minute.)
    await until(() => seen).catch(() => until(() => seen)).catch(() => until(() => seen));
    await what();
    return await going;
  } finally { watch.close(); if (pause !== null) nodes[pause].kill('SIGCONT'); }
}

async function test() {
  execFileSync(bin, ['key', 'new', dir + '/key']);
  for (const i of ids) {
    fs.mkdirSync(folder(i), { mode: 0o700 });
    fs.writeFileSync(conf(i), 'console-backup-dir = ' + folder(i) + '\n');
    boot(i, true);
  }
  await until(() => mysql(0, 'SELECT 1', '').status === 0);
  for (const body of [null, { action: 'backup' }]) {
    for (const bearer of [undefined, 'nadb1.9999999999.726f6f74.25.00.00']) {
      const r = await request(0, 'backup', body, bearer);
      assert(!r.ok && !r.files && !r.ticket, 'no accounts: ' + JSON.stringify(r));
    }
  }
  console.log('Without accounts nobody lists or makes a backup');

  rows(mysql(0, "CREATE USER root IDENTIFIED BY '" + password + "'", ''));
  const first = await until(async () => (await login(0)).token);
  // Everything but one right, and everything on one database.
  rows(mysql(0, `CREATE USER most IDENTIFIED BY '${password}'; GRANT ALL ON *.* TO most; REVOKE CREATE USER ON *.* FROM most;
    CREATE DATABASE one; CREATE USER part IDENTIFIED BY '${password}'; GRANT ALL ON one.* TO part`));
  for (const user of ['most', 'part']) {
    const t = await until(async () => (await request(0, 'login', { user, password })).token);
    assert.equal((await request(0, 'backup', null, t)).error, 'denied', user);
    assert.equal((await request(0, 'backup', { action: 'backup' }, t)).error, 'denied', user);
  }
  const setup = await request(0, 'factor', { password }, first);
  secret = setup.secret;
  const enabled = await request(0, 'factor', { ticket: setup.ticket, code: await code() }, first);
  assert(enabled.ok, enabled.error);
  recovery = enabled.recovery;
  assert.notEqual((await list(0)).ok, true);
  token = (await login(0, recovery.shift())).token;
  const review = await request(0, 'backup', { action: 'backup' }, token);
  assert.equal((await request(0, 'backup', { action: 'backup', ticket: review.ticket, code: recovery[0] }, token)).error, 'code');
  console.log('Needs every right on everything, a code at login and a fresh one for the backup');

  rows(mysql(0, `CREATE DATABASE nothing_in_it CHARACTER SET latin1 COLLATE latin1_bin; CREATE DATABASE changed;
    ALTER DATABASE changed COLLATE utf8mb4_bin; CREATE DATABASE gone; DROP DATABASE gone;
    CREATE DATABASE drill; CREATE TABLE drill.big (id INT PRIMARY KEY, v LONGBLOB)`));
  for (let n = 1; n <= 48; n++) rows(mysql(0, `INSERT INTO drill.big VALUES (${n}, x'${randomBytes(512 * 1024).toString('hex')}')`));
  const shape = 'SHOW DATABASES; SHOW CREATE DATABASE nothing_in_it; SHOW CREATE DATABASE changed; SELECT COUNT(*), SUM(CRC32(v)) FROM drill.big';
  const before = rows(mysql(0, shape));
  assert(before.includes('latin1_bin') && before.includes('utf8mb4_bin') && !before.includes('gone'));

  // A hand-over while the owner follows, then while it leads.
  let saved;
  for (const leads of [false, true]) {
    const from = await leader(), others = ids.filter(i => i !== from);
    await Promise.all(ids.map(ready));
    const owner = leads ? from : others[0], had = (await list(owner)).files.length;
    // (The copy comes from the first follower.)
    const going = await during(owner, others[0], async () => {
      const r = await until(() => { const h = cli('hand-over'); return h.status === 0 && h; });
      assert(r.stdout, r.stderr);
      assert.equal(await leader(), others[1]);
      const seen = await until(async () => { const l = await list(others[1]); return l.ok && l; });
      assert(seen.busy && seen.owner === owner, 'the page of another node names the owner');
    });
    assert(going.ok, JSON.stringify(going));
    const end = await ready(owner);
    assert.match(end.message, /^Backup made and verified: /);
    assert(end.files.length === had + 1 && end.files.every(f => f.verified));
    assert.equal((await ready(from)).owner, null);
    assert.deepEqual(parts(owner), []);
    if (!leads) saved = path.join(dir, 'kept.backup'), fs.copyFileSync(path.join(folder(owner), end.files[0].name), saved);
    console.log('Handed over during a copy of', leads ? 'the Peacekeeper' : 'a follower', '- made, verified and released');
  }

  // A planned stop of the Peacekeeper that is making one.
  {
    const from = await leader(), [source, other] = ids.filter(i => i !== from);
    await during(from, source, async () => { await stop(from, 'SIGTERM'); });
    const held = await until(async () => { const l = await list(other); return l.ok && l; });
    assert(held.busy && held.owner === from && held.id);
    assert.equal(parts(from).length, 1);
    assert.equal((await run(other)).error, 'busy');
    boot(from, false);
    const back = await ready(from);
    assert.equal(back.message, 'A backup was interrupted. Check the files before using them.');
    assert.deepEqual(parts(from), []);
    await ready(other);
    assert((await run(other)).ok);
    assert.match((await ready(other)).message, /^Backup made and verified: /);
    console.log('Stopped during its copy: held until it is back, then said, cleaned and free');
  }

  // Its machine does not come back: root lets go of exactly that job.
  const [as, ...how] = (process.env.NADB_AS_ROOT || 'unshare -r').split(' ');
  const root = (...args) => spawnSync(as, [...how, ...args], { env, encoding: 'utf8', timeout: 20000 });
  if (root('true').status === 0) {
    const from = await leader(), [source, other] = ids.filter(i => i !== from);
    await during(from, source, () => stop(from, 'SIGKILL'));
    const held = await until(async () => { const l = await list(other); return l.ok && l; });
    assert(held.busy && held.owner === from);
    const clear = id => root(bin, 'backup', 'clear-job', id, '--config', conf(other));
    assert.match(clear(held.id.replace(/.{4}$/, x => x === '0000' ? '1111' : '0000')).stderr, /no longer current/);
    assert((await list(other)).busy);
    const r = clear(held.id);
    assert.equal(r.status, 0, r.stderr);
    assert.match(r.stderr, /by uid \d+, holder of the cluster key/);
    await ready(other);
    boot(from, false);
    await ready(from);
    console.log('Killed for good: clear-job ends that job and no other');
  } else console.log('not checked: clear-job (set NADB_AS_ROOT, sudo -E for instance)');

  if (old) {
    const lead = async (want, binary) => {
      for (let n = 0; n < 12; n++) {
        const l = await leader();
        if (l === want) return;
        await stop(l); await leader(); boot(l, false, binary(l));
        await until(() => mysql(l, 'SELECT 1').status === 0);
      }
      throw Error('node ' + want + ' does not lead');
    };
    const binary = i => i === 1 ? old : bin;
    await stop(1); boot(1, false, old);
    await until(() => mysql(1, 'SELECT 1').status === 0 || spawnSync(old, ['status'], { env }).stdout.includes(' 1 '));
    await sleep(2000);
    if (await leader() === 1) { await stop(1); await leader(); boot(1, false, old); await sleep(2000); }
    const files = (await ready(0)).files.length;
    assert.equal((await run(0)).error, 'versions');
    const said = await ready(0);
    assert(said.message.includes('Finish the upgrade') && said.files.length === files);
    assert.equal(cli('backup', '--to', path.join(dir, 'mixed.backup')).status, 0, 'the command goes on as before');
    console.log('An older data node: the page refuses and says why, the command works');
    await lead(1, binary).catch(e => { console.log('not checked:', e.message); return 'no'; }).then(async no => {
      if (no) return;
      const r = await list(0);
      assert(['versions', 'unavailable'].includes(r.error), JSON.stringify(r));
      await stop(0); boot(0, false); await sleep(5000);
      assert(nodes.every(n => n.exitCode === null));
      console.log('An older Peacekeeper:', r.error, '-', r.detail);
    });
    await stop(1); boot(1, false);
    await until(() => mysql(1, 'SELECT 1').status === 0);
    await until(async () => (await run(0)).ok);
    assert.match((await ready(0)).message, /^Backup made and verified: /);
    console.log('All upgraded: backups work again');
  }

  await Promise.all(ids.map(i => stop(i)));
  for (const i of ids) { fs.rmSync(path.join(dir, String(i)), { recursive: true }); boot(i, true); }
  await until(() => mysql(0, 'SELECT 1', '').status === 0);
  const r = cli('backup', 'restore', saved);
  assert.equal(r.status, 0, r.stderr);
  const after = await until(() => { const q = mysql(0, shape); return q.status === 0 && String(q.stdout); });
  assert.equal(after, before);
  console.log('Restored from the console\'s file: empty databases and their defaults too');
}
test().catch(e => { console.error(e.message, e.stack.split('\n').find(x => x.includes('at ') && x.includes('console-backup-cluster'))); process.exitCode = 1; })
  .finally(async () => {
    nodes.forEach(n => n.kill('SIGCONT'));
    await Promise.all(ids.map(i => stop(i, 'SIGKILL')));
    if (process.env.KEEP_LOGS) ids.forEach(i => fs.copyFileSync(path.join(dir, i + '.log'), path.join(process.env.KEEP_LOGS, 'node-' + i + '.log')));
    fs.rmSync(dir, { recursive: true, force: true });
  });
