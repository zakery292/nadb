// No client changes the system database, and a cluster whose accounts are
// gone lets nobody in without one.
//   node scripts/system-database-test.js NEW [PORT] [OLD]
// Its own two data nodes and a witness on this machine. With OLD (0.1.5, say)
// also mixed clusters: the Peacekeeper refuses, so an old one does not.
// Needs compat/node_modules (mysql2).
'use strict';
const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path');
const mysql = require('../compat/node_modules/mysql2/promise');
const fresh = require('./new-cluster');
const [current, start = '26900', old] = process.argv.slice(2);
const port = Number(start), ids = [0, 1, 2], nodes = [];
assert(current && port > 0 && port + 11 < 65536);
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-system-'));
fs.writeFileSync(path.join(dir, 'key'), require('node:crypto').randomBytes(32).toString('hex') + '\n', { mode: 0o600 });
const env = { ...process.env, NADB_KEY_FILE: path.join(dir, 'key'), NADB_CLUSTER: ids.map((i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${port + i}:${port + 3 + i}`).join(',') };
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const cli = (...a) => execFileSync(current, a, { env, encoding: 'utf8', timeout: 30000, stdio: ['ignore', 'pipe', 'pipe'] });
let store = 'a', pw = '';
function boot(i, bin) {
  const log = fs.openSync(path.join(dir, i + '.log'), 'a');
  nodes[i] = spawn(bin, ['serve', ...fresh(bin), '--id', String(i), '--dir', path.join(dir, store + i), ...(i === 2 ? [] : ['--mysql', '127.0.0.1:' + (port + 6 + i), '--http', '127.0.0.1:' + (port + 9 + i)])], { env, stdio: ['ignore', 'ignore', log] });
  fs.closeSync(log);
}
async function stop(i) {
  const n = nodes[i];
  if (!n || n.exitCode !== null || n.signalCode !== null) return;
  n.kill('SIGTERM');
  await once(n, 'exit');
}
const stopAll = () => Promise.all(ids.map(stop));
async function until(f) {
  let why;
  for (const end = Date.now() + 45000; Date.now() < end; await wait(150)) {
    try { const v = await f(); if (v !== undefined) return v; } catch (e) { why = e; }
  }
  throw why || Error('timed out');
}
const leader = () => until(() => { const l = cli('status').split('\n').find((s) => s.includes('peacekeeper')); if (l) return Number(l.trim().split(/\s+/)[0]); });
const connect = (i, user = 'root', password = pw, more = {}) => mysql.createConnection({ host: '127.0.0.1', port: port + 6 + i, user, password, rowsAsArray: true, ...more });
async function ask(i, sql, ...who) { const c = await connect(i, ...who); try { return (await c.query(sql))[0]; } finally { await c.end(); } }
async function startAll(bin) { ids.forEach((i) => boot(i, bin)); const l = await leader(); for (const i of [0, 1]) await until(() => ask(i, 'SELECT 1').catch((e) => { if (e.errno === 1045) return 1; throw e; })); return l; }
const code = (p) => p.then(() => 0, (e) => e.errno);

// (Their own certificates, made for this test.)
const http = (i, at, body, token) => new Promise((yes, no) => {
  const q = require('node:https').request({ host: '127.0.0.1', port: port + 9 + i, path: at, method: body ? 'POST' : 'GET', rejectUnauthorized: false, headers: { 'Content-Type': 'application/json', ...(token ? { Authorization: 'Bearer ' + token } : {}) } }, (r) => {
    let text = '';
    r.on('data', (d) => { text += d; }).on('end', () => { let j = {}; try { j = JSON.parse(text); } catch { /* not ours */ } yes({ status: r.statusCode, ...j }); });
  }).on('error', no);
  q.end(body ? JSON.stringify(body) : undefined);
});
const web = async (i, at) => (await http(i, at)).status;

const DATABASE = ['nadb_system', '`nadb_system`', 'NADB_SYSTEM', 'Nadb_System'].flatMap((n) => ['DROP DATABASE #', 'DROP SCHEMA IF EXISTS #', 'CREATE DATABASE #', 'CREATE DATABASE IF NOT EXISTS # COLLATE utf8mb4_bin', 'ALTER DATABASE # CHARACTER SET latin1', "ALTER SCHEMA # ENCRYPTION 'Y'"].map((s) => s.replace('#', n)))
  .concat('CREATE PROCEDURE nadb_system.p() SELECT 1');
const TABLE = ['DROP TABLE nadb_system.users', 'DROP TABLE IF EXISTS `nadb_system`.`grants`', 'TRUNCATE nadb_system.users', 'RENAME TABLE nadb_system.users TO app.u', 'RENAME TABLE app.t TO nadb_system.t', 'ALTER TABLE app.t RENAME nadb_system.t', 'ALTER TABLE nadb_system.users DROP COLUMN id', 'CREATE INDEX i ON nadb_system.users (host)',
  'CREATE TABLE nadb_system.x (a INT)', 'CREATE TABLE nadb_system.x LIKE app.t', 'CREATE TABLE nadb_system.x AS SELECT 1 a', 'CREATE VIEW nadb_system.x AS SELECT 1 a', "INSERT INTO nadb_system.users (user, host) VALUES ('x', '%')", 'REPLACE INTO nadb_system.users SELECT * FROM nadb_system.users', "UPDATE nadb_system.users SET auth_string = ''", 'DELETE FROM nadb_system.users',
  'DELETE u FROM app.t JOIN nadb_system.users u', "UPDATE app.t JOIN nadb_system.users u SET u.auth_string = ''", 'DELETE FROM app.v', "UPDATE app.v SET auth_string = ''", 'INSERT INTO app.g VALUES (1)', 'CALL app.p()'];

async function refuses(i, user, password) {
  const c = await connect(i, user, password, { flags: ['+LOCAL_FILES'], infileStreamFactory: () => require('node:stream').Readable.from([Buffer.from('x\t%\n')]) });
  try {
    for (const mode of ['ANSI_QUOTES', '', 'STRICT_TRANS_TABLES']) {
      if (await code(c.query(`SET sql_mode = '${mode}'`))) continue;
      for (const [list, want] of [[DATABASE, 3552], [TABLE, 3554]]) {
        for (const sql of list) {
          assert.equal(await code(c.query(sql)), want, `${user} ${sql}`);
          await c.query('SET @s = ?', [sql]);
          const prepared = (await code(c.query('PREPARE s FROM @s'))) || (await code(c.query('EXECUTE s')));
          assert([want, 1295].includes(prepared), `${user} prepared ${sql}: ${prepared}`);
          assert([want, 1295].includes(await code(c.execute(sql))), `${user} binary ${sql}`);
        }
      }
    }
    await c.query('USE nadb_system');
    await ask(i, 'SET GLOBAL local_infile = 1');
    for (const sql of ['DROP TABLE users', 'DELETE FROM users', "LOAD DATA LOCAL INFILE 'x' INTO TABLE users (user, host)"]) assert.equal(await code(c.query(sql)), 3554, sql);
    await c.query('BEGIN');
    assert.equal(await code(c.query('DELETE FROM users')), 3554);
    await c.query('COMMIT');
  } finally { await c.end(); }
}

async function objects(i) {
  for (const sql of ['CREATE DATABASE IF NOT EXISTS app', 'CREATE TABLE app.t (id INT PRIMARY KEY)', 'INSERT INTO app.t VALUES (1)', 'CREATE TABLE app.g (id INT PRIMARY KEY)', 'CREATE VIEW app.v AS SELECT user, host, auth_string FROM nadb_system.users',
    'CREATE TRIGGER app.tr AFTER INSERT ON app.g FOR EACH ROW DELETE FROM nadb_system.users', 'CREATE PROCEDURE app.p() DELETE FROM nadb_system.users']) {
    // (A version without triggers or procedures: 1235, and nothing to ask of them.)
    const got = await until(() => ask(i, sql).then(() => 1, (e) => { if (e.errno === 1235) return 2; throw e; }));
    if (got === 2) TABLE.splice(TABLE.indexOf(sql.includes('TRIGGER') ? 'INSERT INTO app.g VALUES (1)' : 'CALL app.p()'), 1);
  }
}

async function run() {
  let l = await startAll(current);
  // Nobody has an account yet: no table to lose, and none to be made.
  assert.equal(await code(ask(l, 'CREATE TABLE nadb_system.users (user INT)')), 3554);
  assert.equal(await code(ask(1 - l, 'DROP DATABASE nadb_system')), 3552);
  await ask(1 - l, "CREATE USER root IDENTIFIED BY 'root-pw'");
  pw = 'root-pw';
  await ask(l, "CREATE USER much IDENTIFIED BY 'pw'");
  await ask(l, 'GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, DROP, ALTER, INDEX, REFERENCES, EXECUTE, CREATE ROUTINE, ALTER ROUTINE, TRIGGER ON *.* TO much');
  await ask(l, "CREATE USER little IDENTIFIED BY 'pw'");
  await objects(l);
  const before = JSON.stringify(await ask(l, 'SELECT * FROM nadb_system.users ORDER BY user'));
  for (const i of [0, 1]) for (const [u, p] of [['root', pw], ['much', 'pw']]) await refuses(i, u, p);
  // Without the right it hears of the right, as before.
  assert.equal(await code(ask(l, 'DROP DATABASE nadb_system', 'little', 'pw')), 1044);
  assert.equal(await code(ask(l, 'DELETE FROM nadb_system.users', 'little', 'pw')), 1142);
  assert.equal(JSON.stringify(await ask(l, 'SELECT * FROM nadb_system.users ORDER BY user')), before);
  console.log('ok    refused on both nodes: ' + (DATABASE.length + TABLE.length) + ' statements, as text and prepared; the accounts are as they were');

  for (const sql of ["CREATE USER a IDENTIFIED BY 'x'", "ALTER USER a IDENTIFIED BY 'y'", 'CREATE ROLE r', 'GRANT SELECT ON app.* TO r', 'GRANT r TO a', 'SET DEFAULT ROLE r TO a', 'GRANT SELECT (id) ON app.t TO a', "SET PASSWORD FOR a = 'z'", 'CREATE POLICY p ON app.t USING (id > 0)', 'ALTER TABLE app.t ENABLE ROW SECURITY', 'RENAME TABLE app.t TO app.t2', 'ALTER TABLE app.t2 RENAME app.t', 'DROP POLICY p ON app.t', 'ALTER TABLE app.t DISABLE ROW SECURITY', 'REVOKE r FROM a', 'DROP USER a', 'DROP ROLE r']) await ask(1 - l, sql).catch((e) => { throw Error(sql + ': ' + e.message); });
  console.log('ok    the statements for accounts, roles, grants and policies');

  // The web page: what it reads with, and what it changes accounts with (an
  // authenticator first, as people have to).
  const { token } = await http(l, '/api/login', { user: 'much', password: 'pw' });
  const query = (sql) => http(l, '/api/sql', { id: require('node:crypto').randomUUID(), db: 'nadb_system', sql }, token);
  assert((await query('SELECT COUNT(*) FROM users')).ok);
  for (const sql of [...DATABASE, ...TABLE]) { const r = await query(sql); assert(!r.ok && r.status < 500, `/api/sql ${sql}: ${JSON.stringify(r)}`); }
  const otp = require('./console-otp'), now = () => Math.floor(Date.now() / 30000);
  const setup = await http(l, '/api/factor', { password: 'pw' }, token);
  const { recovery } = await http(l, '/api/factor', { ticket: setup.ticket, code: otp(setup.secret, now() - 1) }, token);
  const mine = (await http(l, '/api/login', { user: 'much', password: 'pw', code: recovery[0] })).token;
  for (const [n, sql] of ['DROP DATABASE Nadb_System', 'ALTER DATABASE nadb_system CHARACTER SET latin1'].entries()) {
    const action = JSON.stringify({ sql });
    const { ticket } = await http(l, '/api/access', { action }, mine);
    const r = await http(l, '/api/access', { action, ticket, code: otp(setup.secret, now() + n) }, mine);
    assert.deepEqual([r.status, r.error], [400, 'statement'], sql);
  }
  await ask(l, "DROP USER much"); await ask(l, "CREATE USER much IDENTIFIED BY 'pw'");
  const after = JSON.stringify(await ask(l, 'SELECT * FROM nadb_system.users ORDER BY user'));
  console.log('ok    nor by the web page: its query page and its page for accounts');

  const file = path.join(dir, 'b');
  cli('backup', '--to', file);
  await stopAll();
  store = 'b';
  l = await startAll(current);
  await until(() => { cli('backup', 'restore', file); return 1; });
  assert.equal(JSON.stringify(await ask(l, 'SELECT * FROM nadb_system.users ORDER BY user')), after);
  assert.equal(await code(ask(l, 'SELECT 1', 'nobody', '')), 1045);
  console.log('ok    a backup with accounts, restored');

  // The last account dropped: open again, on purpose. That is not damage.
  for (const u of ['much', 'little', 'root']) await ask(l, 'DROP USER ' + u);
  pw = '';
  assert.deepEqual(await until(() => ask(1 - l, 'SELECT 1')), [[1]]);
  await ask(l, "CREATE USER root IDENTIFIED BY 'root-pw'");
  pw = 'root-pw';
  console.log('ok    DROP USER of the last account opens the port, as documented');

  // Damage: the operator's own tool (the cluster key, no account) may do it.
  const open = await connect(l);
  cli('sql', 'DROP DATABASE nadb_system');
  const shut = async () => { for (const i of [0, 1]) for (const [u, p] of [['root', ''], ['nobody', ''], ['root', 'root-pw']]) { assert.equal(await code(ask(i, 'SELECT 1', u, p)), 1045); assert.equal(await code(ask(i, "CREATE USER eve IDENTIFIED BY 'x'", u, p)), 1045); } };
  await shut();
  assert([1045, 1105].includes(await code(open.query("CREATE USER eve IDENTIFIED BY 'x'"))));
  open.destroy();
  for (const i of [0, 1]) { const status = await web(i, '/api/rows?table=app.t'); assert([401, 403, 503].includes(status), 'web page: ' + status); }
  await stopAll();
  await startAll(current);
  await shut();
  console.log('ok    with the accounts gone nobody is let in, also after a start, by MySQL and by the web page');
  await stopAll();

  if (!old) return;
  store = 'c'; pw = '';
  l = await startAll(old);
  await ask(l, "CREATE USER root IDENTIFIED BY 'root-pw'");
  pw = 'root-pw';
  await ask(l, 'CREATE TABLE app.t (id INT PRIMARY KEY)');
  await stop(1 - l); boot(1 - l, current);
  await until(() => ask(1 - l, 'SELECT 1'));
  const c = await connect(1 - l);
  await c.query('BEGIN');
  const passed = await code(c.query("UPDATE nadb_system.users SET created = created WHERE user = 'none'"));
  await c.query('ROLLBACK'); await c.end();
  console.log(`note  an old Peacekeeper, asked through a new node: ${passed ? 'refused with ' + passed : 'does not refuse'}`);
  await stop(l);
  await until(async () => ((await leader()) === 1 - l ? 1 : undefined));
  boot(l, old);
  await until(() => ask(l, 'SELECT 1'));
  for (const sql of ['DROP DATABASE nadb_system', 'DELETE FROM nadb_system.users', 'DROP TABLE nadb_system.users']) for (const i of [0, 1]) { const got = await code(ask(i, sql)); assert([3552, 3554].includes(got), `${i} ${sql}: ${got}`); }
  await ask(l, "CREATE USER b IDENTIFIED BY 'x'"); await ask(l, 'GRANT SELECT ON app.* TO b'); await ask(1 - l, 'DROP USER b');
  console.log('ok    a new Peacekeeper refuses, also through an old node, whose account statements work');
  // And what an old one let happen is found after the upgrade.
  await stopAll(); l = await startAll(old);
  await ask(l, 'DROP DATABASE nadb_system');
  await stopAll(); await startAll(current);
  await shut();
  console.log('ok    accounts lost under the old version: closed after the upgrade');
}
run().catch((e) => {
  console.error(e, String(e.stderr || ''));
  for (const i of ids) if (fs.existsSync(path.join(dir, i + '.log'))) console.error(fs.readFileSync(path.join(dir, i + '.log'), 'utf8').split('\n').slice(-5).join('\n'));
  process.exitCode = 1;
}).finally(async () => { await stopAll(); fs.rmSync(dir, { recursive: true, force: true }); });
