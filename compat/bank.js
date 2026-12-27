// Transaction stress: random transfers between accounts from many
// connections at once; money is never created or lost.
//
//   node bank.js host:port[,host:port...] [--workers 16] [--seconds 30] [--accounts 20]
//
// Several endpoints = several nodes' MySQL ports; workers spread over them,
// and a worker whose node dies moves to the next. Each transfer retries on
// 1213 (conflict / transaction lost) and on connection errors when the
// outcome is known (the COMMIT was never sent). A COMMIT whose answer was
// lost may or may not have happened: counted as "unknown", and the check
// then allows the total to be off only by such transfers... which it never
// may be, since a transfer moves money and keeps the total. So the total
// must be exact whatever happened.

const mysql = require('mysql2/promise');
const args = process.argv.slice(2);
const opt = (n, d) => { const i = args.indexOf(n); return i >= 0 ? Number(args[i + 1]) : d; };
const eps = (args.find((a) => !a.startsWith('--') && a.includes(':')) || '127.0.0.1:3306').split(',');
const WORKERS = opt('--workers', 16), SECONDS = opt('--seconds', 30), ACCOUNTS = opt('--accounts', 20);
const conn = (i) => { const [host, port] = eps[i % eps.length].split(':'); return mysql.createConnection({ host, port: Number(port), user: 'root', database: 'bank' }); };

(async () => {
  {
    const [host, port] = eps[0].split(':');
    const c = await mysql.createConnection({ host, port: Number(port), user: 'root' });
    await c.query('CREATE DATABASE IF NOT EXISTS bank');
    await c.query('DROP TABLE IF EXISTS bank.acct');
    await c.query('CREATE TABLE bank.acct (id INT PRIMARY KEY, bal INT NOT NULL)');
    await c.query('INSERT INTO bank.acct VALUES ' + Array.from({ length: ACCOUNTS }, (_, i) => `(${i}, 1000)`).join(','));
    await c.end();
  }
  const stats = { committed: 0, conflicts: 0, lost: 0, unknown: 0, errors: {} };
  const until = Date.now() + SECONDS * 1000;
  const worker = async (w) => {
    let ep = w, c = null;
    while (Date.now() < until) {
      try {
        if (!c) c = await conn(ep);
        const a = Math.floor(Math.random() * ACCOUNTS);
        let b = Math.floor(Math.random() * (ACCOUNTS - 1)); if (b >= a) b++;
        const amt = 1 + Math.floor(Math.random() * 50);
        await c.query('BEGIN');
        const [[ra]] = await c.query('SELECT bal FROM acct WHERE id = ?', [a]);
        const [[rb]] = await c.query('SELECT bal FROM acct WHERE id = ?', [b]);
        await c.query('UPDATE acct SET bal = ? WHERE id = ?', [ra.bal - amt, a]);
        await c.query('UPDATE acct SET bal = ? WHERE id = ?', [rb.bal + amt, b]);
        try { await c.query('COMMIT'); stats.committed++; } catch (e) {
          if (e.errno === 1213) stats.conflicts++;
          else if (e.errno === 1205) stats.unknown++; // may or may not have committed
          else throw e;
        }
      } catch (e) {
        if (e.errno === 1213) { stats.conflicts++; continue; }
        const k = e.code || e.message; stats.errors[k] = (stats.errors[k] || 0) + 1;
        if (c) { c.destroy(); c = null; }
        ep++; // try the next node
        await new Promise((r) => setTimeout(r, 200));
      }
    }
    if (c) await c.end().catch(() => {});
  };
  await Promise.all(Array.from({ length: WORKERS }, (_, i) => worker(i)));
  let total = null, rows = null;
  for (let i = 0; i < eps.length * 20 && total === null; i++) {
    try {
      const c = await conn(i);
      const [r] = await c.query('SELECT COUNT(*) AS n, SUM(bal) AS s FROM acct');
      total = Number(r[0].s); rows = r[0].n; await c.end();
    } catch (e) { await new Promise((r) => setTimeout(r, 500)); }
  }
  const ok = total === ACCOUNTS * 1000 && rows === ACCOUNTS;
  console.log(JSON.stringify({ ok, total, expected: ACCOUNTS * 1000, rows, ...stats }));
  process.exit(ok ? 0 : 1);
})().catch((e) => { console.error(e); process.exit(2); });
