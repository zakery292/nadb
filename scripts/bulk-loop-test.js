// An UPDATE and a DELETE of very many rows in a transaction, and its COMMIT:
// their work is not done on the main loop (its share of the CPU), and locks,
// undoing, duplicates, foreign keys, triggers, counters and what a second
// session sees are as with few rows.
//   node scripts/bulk-loop-test.js BINARY [PORT] [ROWS]
// Its own single node on this machine. Needs compat/node_modules (mysql2).
'use strict';
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [binary, start = '26900', rows = '40000'] = process.argv.slice(2);
const port = Number(start), N = Number(rows), wait = (ms) => new Promise((r) => setTimeout(r, ms));
assert(binary && N >= 10000);
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-bulk-'));
const node = spawn(binary, ['serve', '--new-cluster', '--id', '0', '--dir', dir, '--cache-mb', '256', '--mysql', '127.0.0.1:' + (port + 2)],
  { env: { ...process.env, NADB_CLUSTER: `0=D@127.0.0.1:${port}:${port + 1}` }, stdio: 'ignore' });
const gone = new Promise((r) => node.once('exit', r));
const connect = async () => { const c = await mysql.createConnection({ host: '127.0.0.1', port: port + 2, user: 'root' }); c.on('error', () => {}); return c; };
// CPU of the main loop's thread and of all, in ticks.
let loop;
const main = () => loop ||= fs.readdirSync(`/proc/${node.pid}/task`).find((t) => fs.readFileSync(`/proc/${node.pid}/task/${t}/comm`, 'utf8') === 'main\n');
const cpu = () => [`/proc/${node.pid}/task/${main()}/stat`, `/proc/${node.pid}/stat`].map((f) => fs.readFileSync(f, 'utf8').split(') ')[1].split(' ')).map((a) => +a[11] + +a[12]);
const no = (p) => p.then(() => 0, (e) => e.errno || e.code);
const bad = [];
const is = (what, got, want) => { const ok = JSON.stringify(got) === JSON.stringify(want); console.log(`${ok ? 'ok   ' : 'WRONG'} ${what}${ok ? '' : ': ' + JSON.stringify(got) + ', not ' + JSON.stringify(want)}`); if (!ok) bad.push(what); };
(async () => {
  let a;
  for (const end = Date.now() + 60000; !a; await wait(100)) a = await connect().catch((e) => assert(Date.now() < end, e.message));
  const one = async (c, q) => Object.values((await c.query(q))[0][0]).map(Number);
  await a.query('CREATE DATABASE b'); await a.query('USE b');
  const b = await connect(); await b.query('USE b'); await b.query('SET innodb_lock_wait_timeout = 1');
  await a.query('CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a INT, b INT, c VARCHAR(20), v INT, KEY (a), KEY (b), KEY (c), KEY (v, a))');
  const fill = async (from) => { for (let i = from; i < from + N; i += 5000) await a.query('INSERT INTO t VALUES ' + Array.from({ length: 5000 }, (_, k) => `(${i + k},${(i + k) % 977},${i + k},'c${(i + k) % 500}',0)`).join()); };
  await fill(1);
  const sums = 'SELECT COUNT(*), SUM(v), SUM(a) FROM t', was = await one(b, sums);
  const share = async (what, work) => { const x = cpu(); await work(); const y = cpu(); const s = (y[0] - x[0]) / (y[1] - x[1]); is(`${what}: the main loop did ${(100 * s).toFixed(0)} % of the work, less than 15`, s < 0.15, true); };
  // UPDATE: others see nothing of it and wait for its rows, not for others.
  await a.query('BEGIN');
  await share('UPDATE', () => a.query('UPDATE t SET v = v + 1'));
  is('its own session sees it', await one(a, sums), [N, N, was[2]]);
  is('another does not', await one(b, sums), was);
  is('another waits for a row of it', await no(b.query('UPDATE t SET v = 9 WHERE id = 77')), 1205);
  is('and FOR UPDATE NOWAIT', await no(b.query('SELECT * FROM t WHERE id = 78 FOR UPDATE NOWAIT')), 3572);
  is('and SKIP LOCKED gets none', (await b.query('SELECT id FROM t WHERE id < 50 FOR UPDATE SKIP LOCKED'))[0].length, 0);
  await a.query('SAVEPOINT s');
  await a.query('UPDATE t SET v = v + 10 WHERE id > 5');
  is('a second one over the first', await one(a, sums), [N, N + 10 * (N - 5), was[2]]);
  await a.query('ROLLBACK TO s');
  is('back to the savepoint', await one(a, sums), [N, N, was[2]]);
  await share('COMMIT', () => a.query('COMMIT'));
  is('another sees it after COMMIT', await one(b, sums), [N, N, was[2]]);
  is('and may write', await no(b.query('UPDATE t SET v = v + 0 WHERE id = 77')), 0);
  // ROLLBACK, of a DELETE.
  await a.query('BEGIN');
  await share('DELETE', () => a.query('DELETE FROM t'));
  is('all gone for itself', (await one(a, 'SELECT COUNT(*) FROM t'))[0], 0);
  const waits = no(b.query('UPDATE t SET v = v + 1 WHERE id = 3'));
  await wait(100);
  await a.query('ROLLBACK');
  is('who waited goes on after ROLLBACK', await waits, 0);
  is('all there again', await one(b, sums), [N, N + 1, was[2]]);
  // Two at once, each its half; then a deadlock.
  const c = await connect(); await c.query('USE b');
  await a.query('BEGIN'); await c.query('BEGIN');
  const half = Math.floor(N / 2);
  await Promise.all([a.query(`UPDATE t SET v = 2 WHERE id <= ${half}`), c.query(`UPDATE t SET v = 3 WHERE id > ${half}`)]);
  const two = [no(a.query(`UPDATE t SET v = 4 WHERE id = ${half + 9}`)), wait(200).then(() => no(c.query('UPDATE t SET v = 5 WHERE id = 9')))];
  is('two of them that want each other\'s rows: one is the victim', (await Promise.all(two)).sort(), [0, 1213]);
  await a.query('COMMIT'); await c.query('COMMIT');
  // A statement of many rows outside, where one that is open holds one of them.
  await a.query('BEGIN'); await a.query('UPDATE t SET v = 7 WHERE id = 500');
  is('a large one waits for a row that is held', await no(b.query('UPDATE t SET v = 0')), 1205);
  await a.query('ROLLBACK');
  // A duplicate undoes the statement, not the transaction.
  await a.query('ALTER TABLE t ADD UNIQUE KEY u (b)');
  await a.query('UPDATE t SET v = 0');
  await a.query('BEGIN'); await a.query('UPDATE t SET v = 1 WHERE id < 3000');
  is('a duplicate', await no(a.query(`UPDATE t SET v = v + 1, b = IF(id = ${N}, 1, b)`)), 1062);
  is('undoes its statement only', await one(a, sums), [N, 2999, was[2]]);
  // Counters: others take numbers between its INSERTs and COMMIT.
  await a.query('INSERT INTO t (a, b, v) VALUES ' + Array.from({ length: 3000 }, (_, k) => `(1,${N + 1 + k},0)`).join());
  await b.query(`INSERT INTO t (a, b, v) VALUES (1, ${N + 90000}, 0)`);
  await a.query('COMMIT');
  const most = (await one(b, 'SELECT MAX(id) FROM t'))[0];
  const next = (await b.query(`INSERT INTO t (a, b, v) VALUES (1, ${N + 90001}, 0)`))[0].insertId;
  is('the next number is past all', next > most && most >= N + 3001, true);
  // Foreign keys and triggers.
  await a.query('CREATE TABLE p (id INT PRIMARY KEY)'); await a.query('CREATE TABLE k (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES p (id) ON DELETE CASCADE)');
  await a.query('CREATE TABLE said (n INT PRIMARY KEY, c INT)'); await a.query('INSERT INTO said VALUES (1, 0)');
  for (let i = 0; i < 10000; i += 5000) for (const [t, f] of [['p', (x) => `(${x})`], ['k', (x) => `(${x},${x})`]]) await a.query(`INSERT INTO ${t} VALUES ` + Array.from({ length: 5000 }, (_, x) => f(i + x)).join());
  await a.query('CREATE TRIGGER g AFTER DELETE ON p FOR EACH ROW UPDATE said SET c = c + 1');
  await a.query('BEGIN'); await a.query('DELETE FROM p WHERE id >= 4000');
  is('the children go too, for itself', await one(a, 'SELECT (SELECT COUNT(*) FROM k), (SELECT c FROM said)'), [4000, 6000]);
  is('and not yet for another', await one(b, 'SELECT (SELECT COUNT(*) FROM k), (SELECT c FROM said)'), [10000, 0]);
  is('a child of one that goes waits', await no(b.query('INSERT INTO k VALUES (20000, 5000)')), 1205);
  await a.query('COMMIT');
  is('both after COMMIT', await one(b, 'SELECT (SELECT COUNT(*) FROM k), (SELECT c FROM said)'), [4000, 6000]);
  is('then there is no parent', await no(b.query('INSERT INTO k VALUES (20000, 5000)')), 1452);
  // Its connection ends right after: nothing is left of it, nor its locks.
  await c.query('BEGIN'); c.query('DELETE FROM t').catch(() => {});
  await wait(150); c.destroy();
  let free = 1205;
  for (let i = 0; i < 20 && free; i++) free = await no(b.query('UPDATE t SET v = 1 WHERE id = 1'));
  is('a connection that ends within it leaves no locks', free, 0);
  is('nor anything deleted', (await one(b, 'SELECT COUNT(*) FROM t'))[0], N + 3002);
  // Many statements of 1,000 rows in one that stays open: what others pay
  // for a look at its locks does not grow with their number. (The main loop's
  // CPU for the same INSERTs beside it, after 50 statements and after 400.)
  await a.query('CREATE TABLE m (id BIGINT PRIMARY KEY, a INT, KEY (a))');
  let x = 1n;
  const some = () => 'INSERT INTO m VALUES ' + Array.from({ length: 1000 }, () => { x = (x * 6364136223846793005n + 1442695040888963407n) % (1n << 62n); return `(${x},${x % 1000000007n})`; }).join();
  const beside = async () => { await wait(400); const t = cpu()[0]; for (let i = 0; i < 20; i++) await b.query(some()); return cpu()[0] - t; };
  await beside();
  await a.query('BEGIN');
  const held = some(), key = /\((\d+)/.exec(held)[1];
  await a.query(held);
  for (let i = 1; i < 50; i++) await a.query(some());
  const few = await beside();
  for (let i = 50; i < 400; i++) await a.query(some());
  const many = await beside();
  is(`20 INSERTs beside 50 and 400 statements: ${few} and ${many} ticks of the main loop, less than three times`, many < 3 * Math.max(few, 10), true);
  is('a row of its first statement is still held', await no(b.query(`UPDATE m SET a = 1 WHERE id = ${key}`)), 1205);
  is('and SKIP LOCKED does not give it', (await b.query(`SELECT id FROM m WHERE id = ${key} FOR UPDATE SKIP LOCKED`))[0].length, 0);
  await a.query('SAVEPOINT s');
  for (let i = 0; i < 5; i++) await a.query(some());
  await a.query('ROLLBACK TO s');
  is('after ROLLBACK TO as well', await no(b.query(`INSERT INTO m VALUES (${key}, 1)`)), 1205);
  for (let i = 0; i < 3; i++) await a.query(some());
  await a.query('ROLLBACK'); // (Threads may still be joining its locks.)
  is('all are free after ROLLBACK', await no(b.query(held)), 0);
  assert.deepEqual(bad, []);
})().catch((e) => { console.error(e); process.exitCode = 1; }).finally(async () => {
  node.kill('SIGKILL'); await gone;
  fs.rmSync(dir, { recursive: true, force: true });
  process.exit();
});
