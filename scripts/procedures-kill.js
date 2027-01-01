// The Peacekeeper is killed (SIGKILL) again and again while clients CALL procedures (docs/20-procedures.md section 3):
// three nodes of one machine, 0 and 1 data, 2 witness. Each CALL has a number of its own. Some procedures write in one
// transaction, some in two, some each statement by itself, and some have a handler for every error. Then:
//   - what a CALL that answered OK wrote is there, all of it, once;
//   - of a CALL that ended with an error each transaction is there whole or not at all, and none twice;
//   - a handler never went on after an error that leaves open whether the statement ran.
//   node scripts/procedures-kill.js BINARY [PORT [ROUNDS]]     exits 1 if one is not so
// Needs compat/node_modules (mysql2).
'use strict';
const { spawn } = require('child_process');
const fs = require('fs'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const fresh = require('./new-cluster');
const [bin, p0 = '23300', rounds = '8'] = process.argv.slice(2);
const P = +p0, CLIENTS = 6;
const cluster = [0, 1, 2].map(i => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${P + i}:${P + 3 + i}`).join(',');
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-prockill-'));
const wait = ms => new Promise(r => setTimeout(r, ms));
const nodes = [];
const start = (i, more = []) => {
  nodes[i] = spawn(bin, ['serve', ...more, '--id', i, '--dir', `${dir}/${i}`, ...(i < 2 ? ['--mysql', `127.0.0.1:${P + 6 + i}`] : [])].map(String), { env: { ...process.env, NADB_CLUSTER: cluster }, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] });
};
const ended = c => new Promise(r => c.exitCode !== null || c.signalCode !== null ? r() : c.once('exit', r));
const connect = i => mysql.createConnection({ host: '127.0.0.1', port: P + 6 + i, user: 'root', database: 'd', connectTimeout: 3000 });
const until = async (what, ms = 60000) => { for (const end = Date.now() + ms; Date.now() < end; await wait(200)) try { const r = await what(); if (r) return r; } catch { } throw new Error('waited too long'); };
/** Which node leads: what `nadb status` says. */
const leader = () => new Promise(r => { const c = spawn(bin, ['status'], { env: { ...process.env, NADB_CLUSTER: cluster } }); let s = ''; c.stdout.on('data', d => s += d); c.on('close', () => { const m = s.match(/^(\d+)\s+data\s+peacekeeper/m); r(m && [+m[1]]); }); });
// id: the number of the CALL; part: which of its rows. (No key on them: one written twice would show.)
const PROCS = [
  `CREATE PROCEDURE in_one(k INT) BEGIN START TRANSACTION; INSERT INTO w VALUES (k, 1, 1); UPDATE n SET v = v + 1 WHERE id = k % 7; INSERT INTO w VALUES (k, 1, 2); COMMIT; END`,
  `CREATE PROCEDURE in_two(k INT) BEGIN DECLARE i INT DEFAULT 1; WHILE i <= 2 DO START TRANSACTION; INSERT INTO w VALUES (k, i, 1), (k, i, 2); SELECT i; COMMIT; SET i = i + 1; END WHILE; END`,
  `CREATE PROCEDURE each_by_itself(k INT) BEGIN DECLARE i INT DEFAULT 1; WHILE i <= 3 DO INSERT INTO w VALUES (k, i, 1), (k, i, 2); SET i = i + 1; END WHILE; END`,
  // (It tells every error that it took, by which one can see that none was of the kind it must not take.)
  `CREATE PROCEDURE takes_all(k INT, OUT took VARCHAR(200)) BEGIN DECLARE i INT DEFAULT 1; DECLARE e INT; DECLARE m TEXT; DECLARE CONTINUE HANDLER FOR SQLEXCEPTION BEGIN GET DIAGNOSTICS CONDITION 1 e = MYSQL_ERRNO, m = MESSAGE_TEXT; SET took = LEFT(CONCAT(IFNULL(took, ''), i, ':', e, ' '), 200); END; WHILE i <= 3 DO INSERT INTO w VALUES (k, i, 1), (k, i, 2); SET i = i + 1; END WHILE; END`,
];
const WANT = [1, 2, 3, 3];
(async () => {
  for (const i of [0, 1, 2]) start(i, fresh(bin));
  const setup = await until(() => mysql.createConnection({ host: '127.0.0.1', port: P + 6, user: 'root' }));
  for (const s of ['CREATE DATABASE d', 'USE d', 'CREATE TABLE w (id INT, part INT, half INT, KEY (id))', 'CREATE TABLE n (id INT PRIMARY KEY, v INT)', 'INSERT INTO n VALUES (0,0),(1,0),(2,0),(3,0),(4,0),(5,0),(6,0)', ...PROCS]) await until(() => setup.query(s).then(() => 1), 20000);
  await setup.end();
  let next = 0, over = false;
  const calls = [], codes = {};
  const client = async n => {
    let c;
    for (let k; !over;) {
      try { c = c || await connect(n % 2); } catch { await wait(100); continue; }
      const call = { k: k = ++next, kind: k % 4, ok: false };
      calls.push(call);
      try {
        if (call.kind === 3) {
          await c.query('SET @took = NULL');
          call.sent = true;
          await c.query('CALL takes_all(?, @took)', [k]);
          call.took = (await c.query('SELECT @took AS t'))[0][0].t;
        } else { call.sent = true; await c.query(`CALL ${['in_one', 'in_two', 'each_by_itself'][call.kind]}(?)`, [k]); }
        call.ok = true;
      } catch (e) {
        call.error = `${e.errno || e.code}`;
        codes[call.error] = (codes[call.error] || 0) + 1;
        // (A transaction that an error left open is given up, as a program does.)
        try { await c.query('ROLLBACK'); } catch { c.destroy(); c = null; }
      }
    }
    if (c) c.destroy();
  };
  const all = Array.from({ length: CLIENTS }, (_, n) => client(n));
  let kills = 0;
  for (let r = 0; r < +rounds; r++) {
    await wait(1500 + 137 * r);
    const [l] = await until(leader);
    nodes[l].kill('SIGKILL');
    await ended(nodes[l]);
    kills++;
    await wait(r % 3 ? 2500 : 200);
    start(l);
    await until(() => connect(l).then(c => c.query('SELECT COUNT(*) FROM n').then(() => { c.destroy(); return 1; })));
  }
  await wait(1500);
  over = true;
  await Promise.all(all);
  const c = await until(() => connect(0));
  const [rows] = await c.query('SELECT id, part, half, COUNT(*) AS n FROM w GROUP BY id, part, half');
  const [[{ v }]] = await c.query('SELECT SUM(v) AS v FROM n');
  c.destroy();
  const by = new Map();
  for (const r of rows) by.set(r.id, [...(by.get(r.id) || []), r]);
  const bad = [];
  for (const x of calls) {
    const own = by.get(x.k) || [], parts = new Set(own.map(r => r.part));
    if (own.some(r => r.n > 1)) bad.push([`twice`, x, own]);
    if (own.length !== 2 * parts.size) bad.push(['half of a transaction', x, own]);
    // (What it did not write it told.)
    const gone = new Set((x.took || '').split(' ').filter(Boolean).map(t => +t.split(':')[0]));
    if (x.ok && [...Array(WANT[x.kind]).keys()].some(i => !parts.has(i + 1) && !gone.has(i + 1))) bad.push(['answered OK and not there', x, own]);
    if (x.ok && [...gone].some(i => parts.has(i))) bad.push(['a handler took an error of a statement that ran', x, own]);
    if (/:(1053|1317|3024) /.test(x.took || '')) bad.push(['a handler took an error it must not', x]);
    if ([...parts].some((_, i) => !parts.has(i + 1) && !gone.size)) bad.push(['a later part without the one before', x, own]);
  }
  const ones = calls.filter(x => x.kind === 0 && by.has(x.k)).length;
  if (+v !== ones) bad.push([`the counters say ${v}, and ${ones} transactions are there`]);
  bad.slice(0, 20).forEach(b => console.log('BAD ', JSON.stringify(b)));
  const took = calls.filter(x => x.took).length;
  console.log(`${calls.length} CALLs, ${calls.filter(x => x.ok).length} answered OK, ${kills} Peacekeepers killed, errors ${JSON.stringify(codes)}, ${took} with an error that a handler took, ${bad.length} wrong`);
  for (const n of nodes) n.kill('SIGKILL');
  await Promise.all(nodes.map(ended));
  if (!bad.length) fs.rmSync(dir, { recursive: true }); else console.log(`logs in ${dir}`);
  process.exit(bad.length || !calls.some(x => x.ok) || !Object.keys(codes).length ? 1 : 0);
})().catch(e => { console.error(e); for (const n of nodes) n && n.kill('SIGKILL'); process.exit(2); });
