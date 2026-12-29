// A locking read in a transaction whose proof of leadership does not come
// (P477: the leader's question on 353c17d). Three nodes, default timeouts.
// On node 0, the Peacekeeper: BEGIN; then both voters frozen past the
// lease; SELECT ... FOR UPDATE, answered only with proof; the voters
// thawed after FREEZE ms. What does the client see, what is left of the
// transaction, and is its lock let go?
//   node scripts/held-lock-test.js BINARY [PORT [FREEZE_MS]]
// Needs compat/node_modules (mysql2).
const { spawn } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, p0 = '23700', f0 = '3000'] = process.argv.slice(2);
const P = +p0, FREEZE = +f0;
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const within = (p, ms) => Promise.race([p, wait(ms).then(() => { throw Object.assign(new Error('no answer'), { code: 'TIMEOUT' }); })]);
const said = (p) => p.then(([r]) => (Array.isArray(r) ? JSON.stringify(r) : `affected ${r.affectedRows}`), (e) => `error ${e.errno || ''} ${e.code || e.message}`.trim());
let bad = 0;
const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };

(async () => {
  const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-lock-'));
  const env = { ...process.env, NADB_CLUSTER: `0=D@127.0.0.1:${P}:${P + 3},1=D@127.0.0.1:${P + 1}:${P + 4},2=W@127.0.0.1:${P + 2}:${P + 5}` };
  const nodes = [];
  const start = (i) => (nodes[i] = spawn(bin, ['serve', ...fresh(bin), '--id', i, '--dir', `${dir}/${i}`, ...(i < 2 ? ['--mysql', `127.0.0.1:${P + 6 + i}`] : [])].map(String), { env, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] }));
  const connect = (n) => mysql.createConnection({ host: '127.0.0.1', port: P + 6 + n, user: 'root', connectTimeout: 9000 });
  try {
    await fresh.before(bin, `${dir}/1`, () => { start(1); return nodes[1]; });
    start(0); start(2);
    let a = null;
    for (let i = 0; i < 100 && !a; i++) { try { a = await connect(0); await a.query('CREATE DATABASE f'); } catch { if (a) a.end().catch(() => {}); a = null; await wait(200); } }
    if (!a) throw new Error('node 0 did not lead');
    await a.query('CREATE TABLE f.t (id INT PRIMARY KEY, v INT)');
    await a.query('INSERT INTO f.t VALUES (1, 0)');
    start(1);
    await wait(1500);
    const b = await connect(0);
    await a.query('BEGIN');
    const t0 = Date.now();
    nodes[1].kill('SIGSTOP'); nodes[2].kill('SIGSTOP');
    await wait(700); // past the lease (half a promise of 1 s)
    const locked = said(within(a.query('SELECT v FROM f.t WHERE id = 1 FOR UPDATE'), 20000)).then((x) => [x, Date.now() - t0]);
    await wait(FREEZE - 700);
    nodes[1].kill('SIGCONT'); nodes[2].kill('SIGCONT');
    const [first, at] = await locked;
    console.log(`      FOR UPDATE in the transaction: ${first} at ${at} ms (voters thawed at ${FREEZE} ms)`);
    say(!/"v":0/.test(first) || at >= FREEZE, 'no answer from rows before the proof came');
    const next = await said(within(a.query('UPDATE f.t SET v = 5 WHERE id = 1'), 20000));
    const commit = await said(within(a.query('COMMIT'), 20000));
    console.log(`      the same transaction then: UPDATE ${next}; COMMIT ${commit}`);
    const t1 = Date.now();
    const other = await said(within(b.query('UPDATE f.t SET v = v + 10 WHERE id = 1'), 20000));
    console.log(`      another connection on the row: ${other} after ${Date.now() - t1} ms`);
    say(!/TIMEOUT|1205/.test(other), 'the lock was let go: another connection could write the row');
    const c = await connect(0).catch(() => connect(1));
    const end = await said(within(c.query('SELECT v FROM f.t WHERE id = 1'), 20000));
    console.log(`      the row at the end: ${end}`);
    const v = /"v":(\d+)/.exec(end)?.[1];
    // (The transaction's write counts if both it and COMMIT were confirmed.)
    const want = (/^affected 1/.test(next) && /^affected/.test(commit) ? 5 : 0) + (/^affected 1/.test(other) ? 10 : 0);
    say(v != null && +v === want, `the end agrees with what the clients were told: v=${v}, told ${want}`);
    for (const x of [a, b, c]) x.end().catch(() => {});
  } finally {
    for (const n of nodes) if (n) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
    await wait(300);
    fs.rmSync(dir, { recursive: true, force: true });
  }
  process.exit(bad ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
