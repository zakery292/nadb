// A connection holding a named lock is never moved to another Peacekeeper
// quietly (P505, the leader's cases). For each case a fresh cluster of three
// (0, 1 data; 2 witness), the peer traffic through a proxy per direction.
// A takes GET_LOCK('job') through node 0's port or node 1's (then its link
// goes to node 0, the Peacekeeper), in a transaction or not; node 0 is frozen
// and cut off; B takes the same lock on node 1, the new Peacekeeper; node 0 is
// thawed. Then A must have been closed by itself (idle), or its next
// statement, an UPDATE, must fail: the row stays as it was.
//   node scripts/lock-holder-test.js BINARY [PORT [OLD_BINARY]]
// With OLD_BINARY, nodes 1 and 2 run it (a version before the lease):
// GET_LOCK must then be refused, saying why (docs/10, docs/13).
// Needs compat/node_modules (mysql2).
const { spawn } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path'), net = require('net');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, p0 = '23100', old] = process.argv.slice(2);
const P = +p0;
const peerPort = (i) => P + i, clientPort = (i) => P + 3 + i, mysqlPort = (i) => P + 6 + i, via = (from, to) => P + 10 + 3 * from + to;
const kind = (i) => (i === 2 ? 'W' : 'D');
const clusterOf = (me) => [0, 1, 2].map((i) => `${i}=${kind(i)}@127.0.0.1:${i === me ? peerPort(i) : via(me, i)}:${clientPort(i)}`).join(',');
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const within = (p, ms) => Promise.race([p, wait(ms).then(() => { throw Object.assign(new Error('no answer'), { code: 'TIMEOUT' }); })]);
let bad = 0;
const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };

async function run(name, port, tx, idle) {
  const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-holder-'));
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
  const start = (i) => {
    // (Mixed: node 0, the new one, must win the first election.)
    const fast = old && i === 0 ? ['--election-ms', '300'] : [];
    nodes[i] = spawn(i > 0 && old ? old : bin, ['serve', ...fresh(i > 0 && old ? old : bin), '--id', i, '--dir', `${dir}/${i}`, ...fast, ...(i < 2 ? ['--mysql', `127.0.0.1:${mysqlPort(i)}`] : [])].map(String),
      { env: { ...process.env, NADB_CLUSTER: clusterOf(i) }, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] });
  };
  const connect = (n) => mysql.createConnection({ host: '127.0.0.1', port: mysqlPort(n), user: 'root', connectTimeout: 9000 });
  try {
    // (Mixed: all three at once. A new Peacekeeper with only an old witness
    // proves no read: docs/16-read-lease.md, 16.8.)
    if (!old) await fresh.before(bin, `${dir}/1`, () => { start(1); return nodes[1]; });
    start(0); start(2);
    if (old) start(1);
    let k = null;
    for (let i = 0; i < 100 && !k; i++) { try { k = await connect(0); await k.query('CREATE DATABASE f'); } catch { if (k) k.end().catch(() => {}); k = null; await wait(200); } }
    if (!k) throw new Error('node 0 did not lead');
    await k.query('CREATE TABLE f.t (id INT PRIMARY KEY, v INT)');
    await k.query('INSERT INTO f.t VALUES (1, 0)');
    k.end().catch(() => {});
    if (!old) start(1);
    await wait(1500);
    const a = await connect(port);
    let closed = null;
    a.on('error', (e) => { closed = closed || `error ${e.code}`; });
    a.connection.stream.on('close', () => { closed = closed || 'closed'; });
    if (tx) await a.query('BEGIN');
    if (old) {
      // (No lease and no round with old voters: refused, saying why. Only a
      // new Peacekeeper can say so: wait until node 0 leads.)
      const { execFileSync } = require('child_process');
      let lead = '';
      for (let i = 0; i < 50 && !/^0 .*peacekeeper/m.test(lead); i++) {
        try { lead = execFileSync(bin, ['status'], { env: { ...process.env, NADB_CLUSTER: clusterOf(-1) }, encoding: 'utf8', timeout: 9000 }); } catch { lead = ''; }
        if (!/^0 .*peacekeeper/m.test(lead)) {
          // (An old node won: pause it until node 0 takes over.)
          if (/^1 .*peacekeeper/m.test(lead)) { nodes[1].kill('SIGSTOP'); await wait(3000); nodes[1].kill('SIGCONT'); }
          await wait(200);
        }
      }
      say(/^0 .*peacekeeper/m.test(lead), `${name}: node 0 (new) is the Peacekeeper`);
      const r = await a.query("SELECT GET_LOCK('job', 0) AS g").then(([x]) => `given ${x[0].g}`, (e) => `error ${e.errno}: ${e.message}`);
      say(/^error/.test(r) && /older/.test(r), `${name}: with old voters GET_LOCK is refused: ${r}`);
      a.destroy();
      return;
    }
    const got = (await a.query("SELECT GET_LOCK('job', 0) AS g"))[0][0].g;
    say(got === 1, `${name}: A has the lock (${got})`);
    // (Through the port of the one cut off, once thawed: answered by the new
    // Peacekeeper, which its port still reaches; only peer links are cut.
    // A node cut off entirely: scripts/no-majority-test.js.)
    const p = port === 0 && !tx && !idle ? await connect(0) : null;
    if (p) await p.query('SELECT 1');
    const t0 = Date.now();
    nodes[0].kill('SIGSTOP');
    cut(0, 1); cut(0, 2);
    let b = null, took = null;
    while (took == null && Date.now() - t0 < 40000) {
      try {
        b = b || await within(connect(1), 3000);
        const [r] = await within(b.query("SELECT GET_LOCK('job', 0) AS g"), 3000);
        if (r[0].g === 1) took = Date.now() - t0;
        else await wait(100);
      } catch { if (b) b.end().catch(() => {}); b = null; await wait(100); }
    }
    say(took != null, `${name}: B took the lock on node 1 at ${took} ms`);
    nodes[0].kill('SIGCONT');
    const thawed = Date.now();
    if (idle) {
      while (!closed && Date.now() - thawed < 10000) await wait(20);
      say(!!closed, `${name}: A, idle, was closed by itself ${closed ? `(${closed}) ${Date.now() - thawed} ms after the thaw` : 'NOT within 10 s'}`);
    } else {
      await wait(30);
    }
    const upd = await within(a.query('UPDATE f.t SET v = 9 WHERE id = 1'), 15000).then(([r]) => `affected ${r.affectedRows}`, (e) => `error ${e.errno || ''} ${e.code || e.message}`.trim());
    say(/^error/.test(upd), `${name}: A's next statement, UPDATE: ${upd}`);
    if (p) {
      for (const [what, f] of [['PREPARE', () => p.prepare('SELECT v FROM f.t WHERE id > ?')], ['SELECT', () => p.query('SELECT v FROM f.t')]]) {
        const t1 = Date.now();
        const r = await within(f(), 30000).then(() => 'answered', (e) => `${e.errno || e.code}`);
        say(r === 'answered' && Date.now() - t1 <= 5000, `${name}: ${what} through the former Peacekeeper's port: ${r} after ${Date.now() - t1} ms`);
      }
      p.destroy();
    }
    const v = (await b.query('SELECT v FROM f.t WHERE id = 1'))[0][0].v;
    say(v === 0, `${name}: the row is unchanged: v=${v}`);
    b.end().catch(() => {});
    a.destroy();
  } catch (e) {
    say(false, `${name}: ${e.message}`);
  } finally {
    for (const n of nodes) if (n) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
    for (const s of servers) s.close();
    await wait(300);
    if (process.env.KEEP) console.log('      kept', dir); else fs.rmSync(dir, { recursive: true, force: true });
  }
}

(async () => {
  if (process.env.ONE) { await run('through node 0', 0, false, false); process.exit(bad ? 1 : 0); }
  await run('through node 0', 0, false, false);
  await run('through node 0, idle', 0, false, true);
  await run('through node 1 (a follower then)', 1, false, false);
  await run('through node 1, idle', 1, false, true);
  await run('through node 0, in BEGIN', 0, true, false);
  await run('through node 1, in BEGIN', 1, true, false);
  process.exit(bad ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(1); });
