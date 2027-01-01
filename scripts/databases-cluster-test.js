// node scripts/databases-cluster-test.js NEW OLD [first port]
// A private cluster, two data nodes and a witness. Run with each old release.
// Nothing outside the temporary directory is restored or removed.
'use strict';
const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path');
const mysql = require('../compat/node_modules/mysql2/promise');
const fresh = require('./new-cluster');
const [current, old, start = '26800'] = process.argv.slice(2);
const port = Number(start);
assert(current && old && port > 0 && port + 8 < 65536);
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-databases-'));
const ids = [0, 1, 2], nodes = [];
const network = ids.map(i => i + '=' + (i === 2 ? 'W' : 'D') + '@127.0.0.1:' + (port + i) + ':' + (port + 3 + i)).join(',');
const env = { ...process.env, NADB_CLUSTER: network };
const wait = ms => new Promise(r => setTimeout(r, ms));
const cli = (...args) => execFileSync(current, args, { env, encoding: 'utf8', timeout: 30000, stdio: ['ignore', 'pipe', 'pipe'] });
let store = 'original';
function boot(i, bin) {
  const fd = fs.openSync(path.join(dir, i + '.log'), 'a');
  const sql = i === 2 ? [] : ['--mysql', '127.0.0.1:' + (port + 6 + i)];
  nodes[i] = spawn(bin, ['serve', ...fresh(bin), '--id', String(i), '--dir', path.join(dir, store + i), ...sql], { env, stdio: ['ignore', 'ignore', fd] });
  fs.closeSync(fd);
}
async function stop(i, signal = 'SIGTERM') {
  const n = nodes[i];
  if (!n || n.exitCode !== null || n.signalCode !== null) return;
  n.kill(signal);
  await once(n, 'exit');
}
const stopAll = () => Promise.all(ids.map(i => stop(i)));
async function until(f) {
  const end = Date.now() + 45000;
  let why;
  while (Date.now() < end) {
    try {
      const v = await f();
      if (v !== undefined) return v;
    } catch (e) { why = e; }
    await wait(150);
  }
  throw why || Error('timed out waiting for the cluster');
}
const leader = () => until(() => {
  const line = cli('status').split('\n').find(s => s.includes('peacekeeper'));
  if (line) return Number(line.trim().split(/\s+/)[0]);
});
function connect(i) {
  return mysql.createConnection({ host: '127.0.0.1', port: port + 6 + i, user: 'root', rowsAsArray: true });
}
async function ask(i, sql) {
  const c = await connect(i);
  try { return (await c.query(sql))[0]; } finally { await c.end(); }
}
async function startAll(bin) {
  ids.forEach(i => boot(i, bin));
  const l = await leader();
  await until(() => ask(1 - l, 'SELECT 1'));
  return l;
}
const gated = e => e.errno === 1235 && e.message.includes('ALTER DATABASE');
async function run() {
  let l = await startAll(old);
  await ask(l, 'CREATE TABLE legacy.t (id INT PRIMARY KEY)');
  await ask(l, 'INSERT INTO legacy.t VALUES (7)');
  // While a node is old, databases are as up to 0.1.5, by either port.
  await stop(1 - l);
  boot(1 - l, current);
  await until(() => ask(1 - l, 'SELECT 1'));
  const made = await ask(1 - l, 'CREATE SCHEMA missing');
  assert.deepEqual([made.affectedRows, made.warningStatus], [1, 1]);
  assert.equal((await ask(1 - l, 'DROP DATABASE missing')).affectedRows, 0);
  await ask(1 - l, 'USE missing');
  await ask(1 - l, 'ALTER DATABASE missing CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci');
  await assert.rejects(ask(1 - l, 'ALTER DATABASE missing CHARACTER SET latin1'), e => e.errno === 1235);
  await ask(1 - l, 'USE legacy');
  const existing = await ask(1 - l, 'CREATE DATABASE IF NOT EXISTS legacy');
  assert.equal(existing.affectedRows, 1);
  assert.equal(existing.warningStatus, 0);
  assert.equal(JSON.parse(cli("sql", "CREATE DATABASE IF NOT EXISTS legacy")).ok, true);
  assert.equal(JSON.parse(cli("sql", "CREATE DATABASE IF NOT EXISTS missing")).ok, true);
  assert.equal((await ask(1 - l, 'CREATE DATABASE IF NOT EXISTS missing')).warningStatus, 1);
  console.log('a repeated CREATE works through the new port on the old leader');
  assert.deepEqual(await ask(l, 'SELECT * FROM legacy.t'), [[7]]);
  console.log('a new follower passes them to the old leader as 0.1.5 does');
  await stopAll();
  l = await startAll(current);
  assert.deepEqual(await ask(l, "SHOW DATABASES LIKE 'legacy'"), [['legacy']]);
  await until(async () => (await ask(l, "SHOW DATABASES LIKE 'missing'")).length || undefined);
  await ask(l, 'DROP TABLE legacy.t');
  assert.deepEqual(await ask(1 - l, "SHOW DATABASES LIKE 'legacy'"), [['legacy']]);
  await until(() => ask(l, 'CREATE DATABASE IF NOT EXISTS emptydb CHARACTER SET latin1'));
  await ask(l, 'CREATE DATABASE useddb COLLATE utf8mb4_bin');
  await ask(l, 'CREATE TABLE useddb.t (id INT PRIMARY KEY, label VARCHAR(20))');
  await ask(l, "INSERT INTO useddb.t VALUES (7, 'ok')");
  const check = async i => {
    const rows = await ask(i, 'SHOW CREATE DATABASE emptydb');
    assert.match(rows[0][1], /CHARACTER SET latin1/);
    assert.deepEqual(await ask(i, 'SELECT * FROM useddb.t'), [[7, 'ok']]);
    assert.match((await ask(i, 'SHOW CREATE TABLE useddb.t'))[0][1], /COLLATE=utf8mb4_bin/);
  };
  await check(1 - l);
  await ask(l, 'CREATE TABLE implicit.t (id INT PRIMARY KEY)');
  await stop(1 - l);
  await ask(l, 'CREATE DATABASE offline');
  await ask(l, 'DROP DATABASE offline');
  await ask(l, 'CREATE DATABASE offline_kept');
  boot(1 - l, current);
  await until(() => ask(1 - l, 'USE offline_kept'));
  await assert.rejects(ask(1 - l, 'USE offline'), e => e.errno === 1049);
  console.log('supported peer away, names replicated on return');
  console.log('legacy store and cross-node reads passed');

  // Change the leader in a stream of DDL. Check every acknowledged name
  // before retrying the possibly interrupted one.
  const sent = [];
  const ddl = i => 'CREATE DATABASE IF NOT EXISTS hand' + i;
  const next = 1 - l;
  for (let i = 0; i < 8; i++) {
    await ask(next, ddl(i));
    sent.push('hand' + i);
  }
  const writer = await connect(next);
  const inflight = writer.query(ddl(8)).then(() => sent.push('hand8'), e => {
    if (!/leader|peacekeeper|election|try again|every data node|connection|timed out/i.test(e.message)) throw e;
  });
  await stop(l, 'SIGKILL');
  try { await inflight; } finally { await writer.end(); }
  assert.equal(await leader(), next);
  boot(l, current);
  const seen = (await ask(next, "SHOW DATABASES LIKE 'hand%'")).flat();
  for (const d of sent) assert(seen.includes(d), 'missing acknowledged ' + d);
  await until(() => ask(next, ddl(8)));
  assert.equal((await until(() => ask(l, "SHOW DATABASES LIKE 'hand%'"))).length, 9);
  l = next;
  await check(l);
  console.log('election preserved ' + sent.length + ' acknowledged names');
  const file = path.join(dir, 'db.backup');
  cli('backup', '--to', file);
  cli('backup', 'verify', file);

  await stop(1 - l);
  boot(1 - l, old);
  await until(() => ask(1 - l, 'SELECT * FROM useddb.t'));
  assert.equal((await ask(l, 'CREATE DATABASE blocked')).warningStatus, 1);
  assert.deepEqual(await ask(l, "SHOW DATABASES LIKE 'blocked'"), []);
  assert.equal((await ask(l, 'DROP DATABASE implicit')).affectedRows, 1);
  await ask(l, 'USE implicit');
  await assert.rejects(ask(l, 'ALTER DATABASE emptydb CHARACTER SET ascii'), gated);
  assert.equal((await ask(l, 'DROP DATABASE nothing')).affectedRows, 0);
  await check(l);
  await stopAll();
  l = await startAll(old);
  assert.deepEqual(await ask(l, "SHOW DATABASES LIKE 'emptydb'"), []);
  assert.deepEqual(await ask(l, 'SELECT * FROM useddb.t'), [[7, 'ok']]);
  assert.match((await ask(l, 'SHOW CREATE TABLE useddb.t'))[0][1], /COLLATE=utf8mb4_bin/);
  await stopAll();
  l = await startAll(current);
  await check(l);
  console.log('mixed cluster: DDL as in 0.1.5, old release read table, upgrade recovered empty name');

  await stopAll();
  store = 'restored';
  l = await startAll(current);
  await stop(1 - l);
  boot(1 - l, old);
  await until(() => ask(1 - l, 'SELECT 1'));
  cli('backup', 'restore', file);
  assert.deepEqual(await ask(l, 'SELECT 1'), [[1]]);
  await stop(1 - l);
  boot(1 - l, current);
  await until(() => ask(1 - l, 'SELECT 1'));
  await check(0);
  await check(1);
  assert.deepEqual(await ask(0, "SHOW DATABASES LIKE 'legacy'"), [['legacy']]);
  console.log('backup restored beside an old node, whole on both');
  await stopAll();
  store = 'grants';
  l = await startAll(old);
  await ask(l, "CREATE USER root IDENTIFIED BY 'here'");
  const login = (i, user, database) => mysql.createConnection({
    host: '127.0.0.1', port: port + 6 + i, user, password:'here', database, rowsAsArray:true
  });
  let admin = await login(l, 'root');
  try {
    await admin.query("CREATE USER app IDENTIFIED BY 'here'");
    await admin.query('GRANT SELECT ON previous.* TO app');
    await admin.query('GRANT CREATE ON otherdb.* TO app');
  } finally { await admin.end(); }
  await stopAll();
  ids.forEach(i => boot(i, current));
  l = await leader();
  admin = await until(() => login(l, 'root'));
  try {
    const app = await until(() => login(1 - l, 'app', 'previous'));
    try {
      await app.query('USE otherdb');
      await admin.query('GRANT SELECT ON futuredb.* TO app');
      await assert.rejects(app.query('USE futuredb'), e => e.errno === 1049);
      await app.query('USE previous');
      await until(() => admin.query('DROP DATABASE previous'));
      await assert.rejects(app.query('USE previous'), e => e.errno === 1049);
      await app.query('USE otherdb');
    } finally { await app.end(); }
  } finally { await admin.end(); }
  console.log('legacy grants preserve empty names once, new and retained grants do not create them');
}
run().catch(e => {
  console.error(e, e.stderr || '');
  for (const i of ids) {
    const log = path.join(dir, i + '.log');
    if (fs.existsSync(log)) console.error(fs.readFileSync(log, 'utf8').split('\n').slice(-6).join('\n'));
  }
  process.exitCode = 1;
}).finally(async () => { await stopAll(); fs.rmSync(dir, { recursive: true, force: true }); });
