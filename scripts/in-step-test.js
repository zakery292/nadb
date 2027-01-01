// What other connections see while a large entry waits to be published: with
// no account their statements are not refused for a look at the accounts, no
// read is refused as "no majority" for having waited, and
// an account that is dropped or loses a right beside it is out at once on the
// Peacekeeper, within its second on the other nodes; a locked one logs in no
// more (its open connections stay, as in MySQL).
//   node scripts/in-step-test.js BINARY [PORT]
// Its own two data nodes and a witness on this machine, by the hook
// NADB_TEST_PAUSE_LARGE. Needs compat/node_modules (mysql2).
'use strict';
const assert = require('node:assert/strict');
const { execFileSync, spawn } = require('node:child_process');
const fs = require('node:fs'), net = require('node:net'), os = require('node:os'), path = require('node:path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [binary, start = '26900'] = process.argv.slice(2);
const port = Number(start), ids = [0, 1, 2];
assert(binary && port > 0 && port + 8 < 65536);
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-in-step-'));
const pause = (i) => path.join(dir, i + '.pause'), log = (i) => path.join(dir, i + '.log');
fs.writeFileSync(path.join(dir, 'key'), require('node:crypto').randomBytes(32).toString('hex') + '\n', { mode: 0o600 });
const cluster = ids.map((i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${port + i}:${port + 3 + i}`).join(',');
const env = { ...process.env, NADB_CLUSTER: cluster, NADB_KEY_FILE: path.join(dir, 'key') };
const leader = () => {
  const l = execFileSync(binary, ['status'], { env, encoding: 'utf8' }).split('\n').find((s) => s.includes('peacekeeper'));
  return l ? Number(l.trim().split(/\s+/)[0]) : null;
};
const nodes = ids.map((i) => {
  const out = fs.openSync(log(i), 'a');
  const n = spawn(binary, ['serve', '--new-cluster', '--id', String(i), '--dir', path.join(dir, String(i)), '--cache-mb', '64', '--mysql', '127.0.0.1:' + (port + 6 + i)],
    { env: { ...env, NADB_TEST_PAUSE_LARGE: pause(i) }, stdio: ['ignore', out, out] });
  fs.closeSync(out);
  n.done = new Promise((r) => n.once('exit', r));
  return n;
});
const connect = async (i, user = 'root', password = '') => {
  const c = await mysql.createConnection({ host: '127.0.0.1', port: port + 6 + i, user, password });
  c.on('error', () => {});
  return c;
};
const holds = (i) => (fs.readFileSync(log(i), 'utf8').match(/test holding large entry/g) || []).length;
const ask = async (c, sql) => {
  const t = Date.now();
  const e = await c.query(sql).then(() => null, (e) => e);
  return { t, ms: Date.now() - t, no: e && (e.errno || e.code), text: e && e.message };
};
let row = 0;
// A large entry that `at` holds; `free` publishes it.
async function large(c, at) {
  const before = holds(at);
  fs.writeFileSync(pause(at), '');
  const rows = Array.from({ length: 40 }, () => `(${++row},'${'x'.repeat(60000)}')`).join(',');
  const done = ask(c, 'INSERT INTO f.t VALUES ' + rows);
  for (const end = Date.now() + 15000; holds(at) === before; await wait(5)) assert(Date.now() < end, 'no large entry was held');
  return async () => { fs.rmSync(pause(at)); const r = await done; assert.equal(r.no, null, r.text); };
}
const bad = [];
(async () => {
  let c, at;
  for (const end = Date.now() + 60000; ; await wait(100)) {
    try {
      c = await connect(0);
      await c.query('CREATE DATABASE IF NOT EXISTS f');
      // (Until the same one has led for two seconds.)
      at = leader();
      await wait(2000);
      if (at !== null && at !== 2 && leader() === at) break;
      assert(Date.now() < end, 'no Peacekeeper that stays');
    } catch (e) { assert(Date.now() < end, e.message); }
  }
  c = await connect(at);
  await c.query('CREATE TABLE f.t (id INT PRIMARY KEY, s LONGTEXT)');
  await c.query('CREATE TABLE f.small (id INT PRIMARY KEY)');
  // 1. No account: nothing is refused for the look.
  const others = await Promise.all(['SET @a = 1', 'DO 1', 'INSERT INTO f.small VALUES (1)', 'SELECT COUNT(*) FROM f.small'].map(async (sql) => [sql, await connect(at)]));
  for (const [, o] of others) await o.query('SET @b = 1');
  let free = await large(c, at);
  await wait(1200);
  const asked = others.map(async ([sql, o]) => [sql, await ask(o, sql)]);
  asked.push(connect(at).then((o) => o.destroy(), (e) => e).then((e) => ['a login', { ms: '-', no: e && e.errno, text: e && e.message }]));
  await wait(4500);
  await free();
  for (const [sql, r] of await Promise.all(asked)) {
    console.log(`no account, Peacekeeper: ${sql}: ${r.no || 'ok'} after ${r.ms} ms`);
    if (sql.startsWith('INSERT')) assert(r.ms > 3500, 'the Peacekeeper held nothing back');
    if (r.no) bad.push(sql + ': ' + r.text);
  }
  // 2. Accounts that change beside it.
  await c.query("CREATE USER boss IDENTIFIED BY 'p'");
  c = await connect(at, 'boss', 'p').catch(async () => connect(at));
  await c.query('GRANT ALL ON *.* TO boss WITH GRANT OPTION').catch(() => {});
  const admin = await connect(at, 'boss', 'p');
  for (const [name, change] of [['DROP USER', 'DROP USER w1'], ['ACCOUNT LOCK', 'ALTER USER w2 ACCOUNT LOCK'], ['REVOKE', 'REVOKE SELECT ON f.* FROM w3']]) {
    for (const first of [true, false]) { // the change goes before the large entry, or behind it
      const u = change.match(/w\d/)[0];
      await admin.query(`DROP USER IF EXISTS ${u}`);
      await admin.query(`CREATE USER ${u} IDENTIFIED BY 'p'`);
      await admin.query(`GRANT SELECT ON f.* TO ${u}`);
      await wait(300);
      const seen = [];
      let stop = false;
      const sql = name === 'REVOKE' ? 'SELECT COUNT(*) FROM f.small' : 'DO 1';
      const all = await Promise.all(ids.map((i) => connect(i, u, 'p')));
      const login = async (i) => { const t = Date.now(); const e = await connect(i, u, 'p').then((o) => o.destroy(), (e) => e); return { t, no: e && e.errno }; };
      const loops = all.map(async (o, i) => { while (!stop) { const r = await (name === 'ACCOUNT LOCK' ? login(i) : ask(o, sql)); (seen[i] ||= []).push(r); await wait(10); } });
      await wait(100);
      let told;
      if (first) {
        const before = ask(admin, change).then((r) => { told = Date.now(); return r; });
        free = await large(c, at);
        await wait(1500);
        await free();
        assert.equal((await before).no, null);
      } else {
        free = await large(c, at);
        const after = ask(admin, change).then((r) => { told = Date.now(); return r; });
        await wait(1500);
        await free();
        assert.equal((await after).no, null);
      }
      await wait(2500);
      stop = true;
      await Promise.all(loops);
      const late = seen.map((l) => Math.max(0, ...l.filter((r) => !r.no && r.t > told).map((r) => r.t - told)));
      console.log(`${name} ${first ? 'before' : 'behind'} a large entry: still let in after the answer, ms: Peacekeeper ${late[at]}, follower ${late[1 - at]}, witness ${late[2]}`);
      if (late[at] > 0 || late[1 - at] > 1500 || late[2] > 1500) bad.push(name + ' ' + late);
      all.forEach((o) => o.destroy());
    }
  }
  assert.equal(leader(), at, 'another Peacekeeper');
  assert.deepEqual(bad, []);
  console.log('ok');
})().catch((e) => { console.error(e); process.exitCode = 1; }).finally(async () => {
  nodes.forEach((n) => n.kill('SIGKILL'));
  await Promise.all(nodes.map((n) => n.done));
  fs.rmSync(dir, { recursive: true, force: true });
  process.exit();
});
