// node scripts/databases-joining-test.js NEW OLD [first port] [restores]
// An old data node that is joining: from its first answer on databases are as
// in 0.1.5, and a restore that has begun ends whole on it too. Private cluster, two
// data nodes and a witness, in a directory of its own.
'use strict';
const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs'), net = require('node:net'), os = require('node:os'), path = require('node:path');
const mysql = require('../compat/node_modules/mysql2/promise');
const fresh = require('./new-cluster');
const [current, old, start = '26800', restores = '10'] = process.argv.slice(2);
const port = Number(start), ids = [0, 1, 2], nodes = [];
assert(current && old && port > 0);
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-joining-'));
const wait = ms => new Promise(r => setTimeout(r, ms));
// `slow`: the node reaches the other data node's peer port by way of `slow`.
const network = (slow, me) => ids.map(i => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${slow && i === 1 - me ? slow : port + i}:${port + 3 + i}`).join(',');
const env = (slow, me) => ({ ...process.env, NADB_CLUSTER: network(slow, me) });
const cli = args => spawnSync(current, args, { env: env(), encoding: 'utf8', timeout: 120000 });
let store = 'a';
function boot(i, bin, slow) {
  const fd = fs.openSync(path.join(dir, i + '.log'), 'a');
  const at = path.join(dir, store + i);
  nodes[i] = spawn(bin, ['serve', ...fresh(bin), '--id', String(i), '--dir', at, ...(i === 2 ? [] : ['--mysql', '127.0.0.1:' + (port + 6 + i)])], { env: env(slow, i), stdio: ['ignore', 'ignore', fd] });
  fs.closeSync(fd);
}
async function stop(i, signal = 'SIGTERM') {
  const n = nodes[i];
  if (!n || n.exitCode !== null || n.signalCode !== null) return;
  const end = once(n, 'exit');
  n.kill(signal);
  await end;
}
const stopAll = () => Promise.all(ids.map(i => stop(i)));
async function until(f) {
  let why;
  for (const end = Date.now() + 45000; Date.now() < end; await wait(20)) {
    try { const v = await f(); if (v !== undefined) return v; } catch (e) { why = e; }
  }
  throw why || Error('timed out waiting for the cluster');
}
async function ask(i, sql) {
  const c = await mysql.createConnection({ host: '127.0.0.1', port: port + 6 + i, user: 'root', rowsAsArray: true });
  try { return (await c.query(sql))[0]; } finally { await c.end(); }
}
async function startAll(bin) {
  ids.forEach(i => boot(i, bin));
  const l = await until(() => { const s = cli(['status']).stdout.split('\n').find(s => s.includes('peacekeeper')); return s && Number(s.trim().split(/\s+/)[0]); });
  await until(() => ask(1 - l, 'SELECT 1'));
  return l;
}
// As in 0.1.5: nothing is refused, and no name is listed.
async function plain(i, name) {
  const c = await mysql.createConnection({ host: '127.0.0.1', port: port + 6 + i, user: 'root', rowsAsArray: true });
  try {
    assert.equal((await c.query('CREATE DATABASE ' + name))[0].warningStatus, 1, name);
    assert.match((await c.query('SHOW WARNINGS'))[0][0][2], /listed once it has a table/);
    await c.query('USE ' + name);
    assert(!(await names(i)).includes(name), name);
    await c.query(`ALTER DATABASE ${name} CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci`);
    await c.query('ALTER DATABASE DEFAULT CHARACTER SET = utf8mb4');
    await assert.rejects(c.query(`ALTER DATABASE ${name} CHARACTER SET latin1`), e => e.errno === 1235);
    assert.equal((await c.query('DROP DATABASE nothing'))[0].affectedRows, 0);
  } finally { await c.end(); }
}
const names = async i => (await ask(i, 'SHOW DATABASES')).flat();

async function joining() {
  const l = await startAll(current), other = 1 - l;
  await until(() => ask(l, 'CREATE DATABASE one'));
  await stop(other);
  await ask(l, 'CREATE DATABASE two');
  await ask(l, 'DROP DATABASE two');
  console.log('ok    one data node away: databases are made and dropped');

  // Its link to the Peacekeeper comes four seconds late: what it is must not
  // wait for that. (Under load this is a fraction of a second, by itself.)
  const late = new Set();
  const slow = net.createServer(s => {
    late.add(s.on('error', () => {}));
    setTimeout(() => { const to = net.connect(port + l, '127.0.0.1'); late.add(to.on('error', () => {})); s.pipe(to).pipe(s); }, 4000);
  }).listen(port + 9, '127.0.0.1');
  await once(slow, 'listening');
  boot(other, old, port + 9);
  await until(() => ask(other, 'SELECT 1'));
  await plain(l, 'early');
  await ask(l, 'CREATE DATABASE fourth CHARACTER SET latin1');
  await ask(l, 'CREATE DATABASE gone');
  await ask(l, 'DROP DATABASE gone');
  await ask(l, 'CREATE TABLE early.t (id INT PRIMARY KEY)');
  await ask(other, 'CREATE DATABASE second');
  await ask(other, 'CREATE TABLE second.t (id INT PRIMARY KEY)');
  await ask(l, 'DROP TABLE second.t');
  assert(!(await names(l)).includes('second'));
  await ask(l, 'DROP DATABASE one');
  await stop(other);
  await plain(l, 'third');
  await stop(l);
  boot(l, current);
  await until(() => ask(l, 'SELECT 1'));
  await plain(l, 'third');
  late.forEach(s => s.destroy());
  slow.close();
  console.log('ok    an old node is old from its first answer on, also when it is away again');
  boot(other, current);
  await until(() => ask(other, 'SELECT 1'));
  assert.equal((await ask(l, 'CREATE DATABASE late')).warningStatus, 0);
  for (const i of [l, other]) {
    await until(async () => (await names(i)).includes('late') || undefined);
    await ask(i, 'USE early');
    await ask(i, 'USE third');
    await until(async () => (await names(i)).includes('third') && (await names(i)).includes('fourth') || undefined);
    assert.match((await ask(i, 'SHOW CREATE DATABASE fourth'))[0][1], /latin1/);
    assert.deepEqual((await names(i)).filter(n => ['one', 'second', 'gone'].includes(n)), []);
  }
  await ask(l, 'CREATE TABLE third.t (id INT PRIMARY KEY)');
  await ask(other, 'USE third');
  await ask(l, 'DROP DATABASE third');
  await wait(2500);
  assert(!(await names(l)).includes('third'));
  console.log('ok    the new version there: at once again, with the names of the time before');

  // Silence is no word: a node that stands still has what it had.
  for (let n = 0; n < 3; n++) {
    nodes[other].kill('SIGSTOP');
    const thaw = setTimeout(() => nodes[other].kill('SIGCONT'), n === 2 ? 8000 : 2600);
    assert.equal((await ask(l, 'CREATE DATABASE still' + n)).warningStatus, 0);
    clearTimeout(thaw);
    nodes[other].kill('SIGCONT');
    for (const i of [l, other]) await until(() => ask(i, 'USE still' + n));
  }
  console.log('ok    the other node stands still meanwhile: kept all the same');
  await stop(other);
  await stop(l);
  boot(l, current);
  await until(() => ask(l, 'SELECT 1'));
  await ask(l, 'CREATE DATABASE two');
  await ask(l, 'DROP DATABASE two');
  console.log('ok    the same with one away and the other started again');
  boot(other, current);
  await until(() => ask(other, 'SELECT 1'));
  await wait(3000);
  await stop(l, 'SIGKILL');
  await until(() => ask(other, 'SELECT 1'));
  await ask(other, 'CREATE DATABASE two');
  await ask(other, 'DROP DATABASE two');
  console.log('ok    the same by the node that takes over when the Peacekeeper is killed');
  await stopAll();
}

async function restoring() {
  store = 'b';
  let l = await startAll(current);
  await until(() => ask(l, 'CREATE DATABASE bare COLLATE utf8mb4_bin'));
  await ask(l, 'CREATE TABLE app.t (id INT PRIMARY KEY, a LONGTEXT)');
  const big = require('node:crypto').randomBytes(400000).toString('hex');
  for (let i = 0; i < 100; i++) await ask(l, `INSERT INTO app.t VALUES (${i}, '${i}${big}')`);
  const file = path.join(dir, 'backup');
  const made = cli(['backup', '--to', file]);
  assert.equal(made.status, 0, made.stderr);
  await stopAll();
  const sum = 'SELECT COUNT(*), SUM(LENGTH(a)) FROM app.t';
  let middle = 0;
  for (let n = 1; n <= Number(restores); n++) {
    store = 'r' + n + '-';
    l = await startAll(current);
    const away = 1 - l;
    await stop(away);
    const run = () => {
      const p = spawn(current, ['backup', 'restore', file], { env: env(), stdio: ['ignore', 'pipe', 'pipe'] });
      p.said = '';
      for (const s of [p.stdout, p.stderr]) s.on('data', d => { p.said += d; });
      return p;
    };
    let p = run();
    await until(async () => { try { await ask(l, 'SELECT 1'); } catch (e) { if (/unfinished/.test(e.message)) return true; } });
    boot(away, old);
    await until(() => { const s = net.connect(port + 3 + away, '127.0.0.1'); return new Promise((y, no) => { s.on('connect', () => { s.destroy(); y(true); }); s.on('error', no); }); });
    if (p.exitCode === null) middle++;
    if (n % 2 === 0) {
      // Broken off as well, and begun again with the old node there.
      const end = once(p, 'exit');
      if (p.exitCode === null) { p.kill('SIGKILL'); await end; }
      p = run();
    }
    if (p.exitCode === null) await once(p, 'exit');
    if (n % 2) assert.equal(p.exitCode, 0, p.said);
    else assert(p.exitCode === 0 || /not empty/.test(p.said), p.said); // (it had ended just before)
    const want = [[100, 100 * 800000 + 190]].map(String);
    for (const i of [l, away]) assert.deepEqual((await until(() => ask(i, sum))).map(String), want, 'node ' + i);
    assert((await names(l)).includes('bare'));
    await stop(away);
    boot(away, current);
    await until(async () => (await names(away)).includes('bare') || undefined);
    // By itself: what its own files hold.
    await stop(l);
    await until(async () => (await names(away)).includes('bare') || undefined);
    assert.deepEqual((await until(() => ask(away, sum))).map(String), want);
    await stopAll();
    ids.forEach(i => fs.rmSync(path.join(dir, store + i), { recursive: true }));
  }
  console.log(`ok    ${restores} restores with an old node joining, ${middle} of them before the end: whole on both nodes`);
  assert(middle * 2 >= Number(restores), 'the file is too small for this machine');
}

joining().then(restoring).catch(e => {
  console.error(e);
  for (const i of ids) {
    const log = path.join(dir, i + '.log');
    if (fs.existsSync(log)) console.error(fs.readFileSync(log, 'utf8').split('\n').slice(-5).join('\n'));
  }
  process.exitCode = 1;
}).finally(async () => { await stopAll(); fs.rmSync(dir, { recursive: true, force: true }); process.exit(); });
