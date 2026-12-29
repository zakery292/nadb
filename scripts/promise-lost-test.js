// A voter that lost its promise file must not vote before the promise it
// gave has run out (P473; the reviewer's replay on 701d594, docs/16-read-lease.md).
//   node scripts/promise-lost-test.js BINARY [PORT]
// Three nodes here (0, 1 data; 2 witness), the peer traffic through a
// proxy per direction. Node 0 leads with --election-ms 1000, the witness
// runs with 5000 and has promised that much. Then: node 0 frozen and cut
// off, the witness killed, only its promise file removed, started again
// with 100. Node 1 takes over and writes; node 0, thawed, must not answer
// the old value on a connection it had before. A second round keeps the
// file (the control). Needs compat/node_modules (mysql2).
const { spawn } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path'), net = require('net');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, p0 = '22700'] = process.argv.slice(2);
const P = +p0;
const peerPort = (i) => P + i, clientPort = (i) => P + 3 + i, mysqlPort = (i) => P + 6 + i, via = (from, to) => P + 10 + 3 * from + to;
const kind = (i) => (i === 2 ? 'W' : 'D');
const clusterOf = (me) => [0, 1, 2].map((i) => `${i}=${kind(i)}@127.0.0.1:${i === me ? peerPort(i) : via(me, i)}:${clientPort(i)}`).join(',');
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const within = (p, ms) => Promise.race([p, wait(ms).then(() => { throw Object.assign(new Error('no answer'), { code: 'TIMEOUT' }); })]);
let bad = 0;
const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };

async function round(keepFile) {
  const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-promise-'));
  const blocked = [0, 1, 2].map(() => [false, false, false]), open = [0, 1, 2].map(() => [[], [], []]), servers = [];
  for (const from of [0, 1, 2]) for (const to of [0, 1, 2]) {
    if (from === to) continue;
    const s = net.createServer((c) => {
      if (blocked[from][to]) return c.destroy();
      const u = net.connect(peerPort(to), '127.0.0.1'), pair = [c, u];
      open[from][to].push(pair);
      const end = () => { c.destroy(); u.destroy(); open[from][to] = open[from][to].filter((p) => p !== pair); };
      c.on('error', end); u.on('error', end); c.on('close', end); u.on('close', end);
      c.pipe(u); u.pipe(c);
    });
    s.listen(via(from, to), '127.0.0.1');
    servers.push(s);
  }
  const cut = (a, b) => { for (const [f, t] of [[a, b], [b, a]]) { blocked[f][t] = true; for (const [c, u] of open[f][t]) { c.destroy(); u.destroy(); } } };
  const nodes = [];
  const start = (i, ms) => {
    nodes[i] = spawn(bin, ['serve', ...fresh(bin), '--id', i, '--dir', `${dir}/${i}`, '--election-ms', ms, ...(i < 2 ? ['--mysql', `127.0.0.1:${mysqlPort(i)}`] : [])].map(String),
      { env: { ...process.env, NADB_CLUSTER: clusterOf(i) }, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] });
  };
  const connect = (n) => mysql.createConnection({ host: '127.0.0.1', port: mysqlPort(n), user: 'root', connectTimeout: 9000 });
  const label = keepFile ? 'file kept (control)' : 'file removed';
  try {
    // Node 1 once before the others: it is new then. One that starts beside a
    // cluster with a log gets a copy first, and votes after 30 s only.
    start(1, 500);
    for (let i = 0; i < 100 && !fs.existsSync(`${dir}/1/node`); i++) await wait(100);
    nodes[1].kill('SIGKILL');
    await wait(200);
    start(0, 1000); start(2, 5000);
    let k = null;
    for (let i = 0; i < 100 && !k; i++) { try { k = await connect(0); await k.query('CREATE DATABASE f'); } catch { if (k) k.end().catch(() => {}); k = null; await wait(200); } }
    if (!k) throw new Error('node 0 did not lead');
    await k.query('CREATE TABLE f.t (id INT PRIMARY KEY, v INT)');
    await k.query('INSERT INTO f.t VALUES (1, 0)');
    start(1, 500);
    await wait(1300);
    const file = `${dir}/2/promise`;
    const promised = fs.existsSync(file) ? fs.readFileSync(file).readBigUInt64LE(0) : null;
    say(promised === 5000000n, `${label}: the witness promised 5 s on disk (${promised})`);
    if ((await k.query('SELECT v FROM f.t WHERE id = 1'))[0][0].v !== 0) throw new Error('read before the fault');
    const t0 = Date.now();
    nodes[0].kill('SIGSTOP');
    cut(0, 1); cut(0, 2);
    nodes[2].kill('SIGKILL');
    await new Promise((r) => (nodes[2].exitCode != null || nodes[2].signalCode != null ? r() : nodes[2].once('exit', r)));
    if (!keepFile) fs.rmSync(file);
    start(2, 100);
    // (A login waits for a Peacekeeper: connect again until there is one.)
    let w = null, wrote = null;
    while (wrote == null && Date.now() - t0 < 40000) {
      try {
        w = w || await within(connect(1), 3000);
        const [r] = await within(w.query('UPDATE f.t SET v = 1 WHERE id = 1'), 2000);
        if (r.affectedRows === 1) wrote = Date.now() - t0;
      } catch { if (w) w.end().catch(() => {}); w = null; await wait(50); }
    }
    const late = within(k.query('SELECT v FROM f.t WHERE id = 1'), 8000).then(([r]) => r[0].v, (e) => `error ${e.code || e.message}`);
    await wait(20);
    nodes[0].kill('SIGCONT');
    const got = await late;
    // (The write must also be there to read: a stalled cluster passes nothing.)
    let back = null;
    if (wrote != null) try { back = (await within(w.query('SELECT v FROM f.t WHERE id = 1'), 3000))[0][0].v; } catch (e) { back = `error ${e.code || e.message}`; }
    if (w) w.end().catch(() => {});
    say(wrote != null && wrote >= 4000, keepFile
      ? `${label}: node 1 wrote, once the 5 s promise ran out (at ${wrote} ms)`
      : `${label}: node 1 wrote, once the longest promise (30 s) was waited out, not before 4 s (at ${wrote} ms)`);
    say(back === 1, `${label}: node 1 reads back the write: ${back}`);
    say(got !== 0, `${label}: the thawed Peacekeeper did not answer the old value: ${got}`);
    k.end().catch(() => {});
  } finally {
    for (const n of nodes) if (n) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
    for (const s of servers) s.close();
    await wait(300);
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

(async () => {
  await round(false);
  await round(true);
  process.exit(bad ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(1); });
