// Transfers between accounts from many connections at once, checked against a ledger.
//
//   node compat/bank.js host:port[,host:port...] [--how serializable|lock|cond|unsafe|all]
//        [--workers 16] [--seconds 10] [--accounts 20] [--instant]
//
// DROPS the database `nadb_bank`. User and password: NADB_USER, NADB_PWD (default root, none).
// It works against MySQL as well, and should give the same there.
//
//   serializable  plain reads, new balances worked out here, at SERIALIZABLE
//   lock          the same at REPEATABLE READ with SELECT ... FOR UPDATE, lower id first
//   cond          UPDATE ... SET bal = bal - n WHERE bal >= n, affected rows looked at
//   unsafe        plain reads at REPEATABLE READ, the default level. MySQL loses updates there and so
//                 must nadb: this run passes only if the checks below NOTICE it
//
// Every transfer writes its row to a ledger in the same transaction. Passes if: money was moved at all;
// the sum is exact; no account is below zero, in any read on the way and at the end; every balance is
// what the ledger says; every confirmed transfer is in the ledger, and none that was refused.

const mysql = require('mysql2/promise');
const args = process.argv.slice(2);
const opt = (n, d) => { const i = args.indexOf(n); return i >= 0 ? args[i + 1] : d; };
const eps = (args.find((a) => !a.startsWith('--') && a.includes(':')) || '127.0.0.1:3306').split(',');
const [WORKERS, SECONDS, ACCOUNTS] = [['--workers', 16], ['--seconds', 10], ['--accounts', 20]].map(([n, d]) => Number(opt(n, d)));
const HOW = opt('--how', 'all'), KINDS = ['serializable', 'lock', 'cond', 'unsafe'], START = 100;
if (HOW !== 'all' && !KINDS.includes(HOW)) { console.error('--how is one of ' + KINDS.join(', ') + ', all'); process.exit(2); }
const login = { user: process.env.NADB_USER || 'root', password: process.env.NADB_PWD || process.env.MYSQL_PWD || '' };
const conn = async (i, database) => {
  const [host, port] = eps[i % eps.length].split(':');
  const c = await mysql.createConnection({ host, port: Number(port), database, ...login });
  c.on('error', () => {});
  if (args.includes('--instant')) await c.query("SET SESSION nadb_durability = 'instant'");
  return c;
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function run(how) {
  const s = await conn(0);
  for (const q of ['DROP DATABASE IF EXISTS nadb_bank', 'CREATE DATABASE nadb_bank', 'USE nadb_bank',
    'CREATE TABLE acct (id INT PRIMARY KEY, bal INT NOT NULL)', 'CREATE TABLE ledger (id VARCHAR(40) PRIMARY KEY, src INT, dst INT, n INT)',
    'INSERT INTO acct VALUES ' + Array.from({ length: ACCOUNTS }, (_, i) => `(${i}, ${START})`).join()]) await s.query(q);
  s.destroy();
  const out = { confirmed: 0, conflicts: 0, too_little: 0, unknown: 0, bad_reads: 0, errors: {} };
  const yes = new Set(), maybe = new Set(), until = Date.now() + SECONDS * 1000;
  let serial = 0;
  const transfer = async (c, id) => {
    const a = Math.floor(Math.random() * ACCOUNTS), b = (a + 1 + Math.floor(Math.random() * (ACCOUNTS - 1))) % ACCOUNTS, n = 1 + Math.floor(Math.random() * 40);
    await c.query('BEGIN');
    if (how === 'cond') {
      const [r] = await c.query('UPDATE acct SET bal = bal - ? WHERE id = ? AND bal >= ?', [n, a, n]);
      if (!r.affectedRows) return false;
      await c.query('UPDATE acct SET bal = bal + ? WHERE id = ?', [n, b]);
    } else {
      const have = {};
      for (const x of [a, b].sort((p, q) => p - q)) have[x] = (await c.query('SELECT bal FROM acct WHERE id = ?' + (how === 'lock' ? ' FOR UPDATE' : ''), [x]))[0][0].bal;
      if (have[a] < n) return false;
      await c.query('UPDATE acct SET bal = ? WHERE id = ?', [have[a] - n, a]);
      await c.query('UPDATE acct SET bal = ? WHERE id = ?', [have[b] + n, b]);
    }
    await c.query('INSERT INTO ledger VALUES (?, ?, ?, ?)', [id, a, b, n]);
    return true;
  };
  const worker = async (w) => {
    let ep = w, c = null;
    while (Date.now() < until) {
      const id = `${w}-${++serial}`;
      let committing = false;
      try {
        if (!c) { c = await conn(ep, 'nadb_bank'); await c.query('SET SESSION TRANSACTION ISOLATION LEVEL ' + (how === 'serializable' ? 'SERIALIZABLE' : 'REPEATABLE READ')); }
        if (!(await transfer(c, id))) { out.too_little++; await c.query('ROLLBACK'); continue; }
        committing = true;
        await c.query('COMMIT');
        yes.add(id); out.confirmed++;
        if (serial % 8 === 0) { // in one statement: whole transfers only
          const [[r]] = await c.query('SELECT SUM(bal) s, MIN(bal) low FROM acct');
          if (Number(r.s) !== ACCOUNTS * START || r.low < 0) out.bad_reads++;
        }
      } catch (e) {
        if (e.errno === 1213) { out.conflicts++; await c.query('ROLLBACK').catch(() => {}); continue; }
        if (committing && !yes.has(id)) { maybe.add(id); out.unknown++; }
        const k = e.code || e.message; out.errors[k] = (out.errors[k] || 0) + 1;
        if (c) { c.destroy(); c = null; }
        ep++; await sleep(200); // the next node
      }
    }
    if (c) c.destroy();
  };
  await Promise.all(Array.from({ length: WORKERS }, (_, i) => worker(i)));
  let acct, ledger;
  for (let i = 0; !ledger; i++) {
    try { const c = await conn(i, 'nadb_bank'); [acct] = await c.query('SELECT id, bal FROM acct ORDER BY id'); [ledger] = await c.query('SELECT * FROM ledger'); c.destroy(); }
    catch (e) { if (i > 60) throw e; await sleep(500); }
  }
  const want = Array(ACCOUNTS).fill(START), there = new Set(ledger.map((l) => l.id)), wrong = [];
  for (const l of ledger) { want[l.src] -= l.n; want[l.dst] += l.n; }
  const total = acct.reduce((x, r) => x + r.bal, 0);
  const off = acct.filter((r) => r.bal !== want[r.id]).length, below = acct.filter((r) => r.bal < 0).length;
  const lost = [...yes].filter((id) => !there.has(id)).length, ghosts = [...there].filter((id) => !yes.has(id) && !maybe.has(id)).length;
  if (acct.length !== ACCOUNTS) wrong.push(`${acct.length} accounts, not ${ACCOUNTS}`);
  if (total !== ACCOUNTS * START) wrong.push(`the sum is ${total}, not ${ACCOUNTS * START}`);
  if (off) wrong.push(`${off} balances differ from the ledger`);
  if (below) wrong.push(`${below} accounts below zero`);
  if (out.bad_reads) wrong.push(`${out.bad_reads} reads with a wrong sum or below zero`);
  if (lost) wrong.push(`${lost} confirmed transfers are not there`);
  if (ghosts) wrong.push(`${ghosts} refused transfers are there`);
  const idle = out.confirmed < WORKERS;
  // `unsafe`: lost updates are wanted, lost or invented transfers are not.
  const ok = !idle && !lost && !ghosts && (how === 'unsafe' ? off > 0 : !wrong.length);
  if (idle) wrong.push(`only ${out.confirmed} transfers: this proves nothing`);
  if (how === 'unsafe' && !off) wrong.push('no lost update was noticed: the check may be blind, or there were too few workers');
  console.log(`${ok ? 'ok    ' : 'FAILED'} ${how.padEnd(12)} ${JSON.stringify(out)}${wrong.length ? (ok ? '  noticed, as wanted: ' : '  ') + wrong.join('; ') : ''}`);
  return ok;
}
(async () => {
  let bad = 0;
  for (const how of HOW === 'all' ? KINDS : [HOW]) if (!(await run(how))) bad++;
  process.exit(bad ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
