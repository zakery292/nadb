// Answers with no entry of their own from a Peacekeeper that was cut off
// (P477, P482; the table of answers in docs/16-read-lease.md).
//   node scripts/stale-answer-test.js BINARY [PORT] [CASE...]
// For each case a fresh cluster of three (0, 1 data; 2 witness, default
// timeouts), the peer traffic through a proxy per direction. Node 0 leads
// and keeps a MySQL connection. Then: node 0 frozen and cut off from both;
// node 1 takes over and confirms a change; the statement of the case is
// sent on node 0's connection while it stands, and node 0 thawed. Its
// answer must not be the one its old rows give (an error is fine: it
// cannot know). Needs compat/node_modules (mysql2).
const { spawn, execFile } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path'), net = require('net');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, p0 = '22900', ...only] = process.argv.slice(2);
const P = +p0;
const peerPort = (i) => P + i, clientPort = (i) => P + 3 + i, mysqlPort = (i) => P + 6 + i, via = (from, to) => P + 10 + 3 * from + to;
const kind = (i) => (i === 2 ? 'W' : 'D');
const clusterOf = (me) => [0, 1, 2].map((i) => `${i}=${kind(i)}@127.0.0.1:${i === me ? peerPort(i) : via(me, i)}:${clientPort(i)}`).join(',');
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const within = (p, ms) => Promise.race([p, wait(ms).then(() => { throw Object.assign(new Error('no answer'), { code: 'TIMEOUT' }); })]);

// [name, statement confirmed on node 1, statements on node 0 before the
// freeze, the statement on node 0 after it, is this answer the old rows'?]
const rows = (r) => (Array.isArray(r) ? r : []);
const CASES = [
  ['for update', 'UPDATE f.t SET v = 1 WHERE id = 1', [], 'SELECT v FROM f.t WHERE id = 1 FOR UPDATE', (r) => rows(r)[0]?.v === 0],
  ['for share', 'UPDATE f.t SET v = 1 WHERE id = 1', [], 'SELECT v FROM f.t WHERE id = 1 FOR SHARE', (r) => rows(r)[0]?.v === 0],
  ['delete matching nothing', 'UPDATE f.t SET v = 1 WHERE id = 1', [], 'DELETE FROM f.t WHERE v = 1', (r) => r.affectedRows === 0],
  ['update matching nothing', 'INSERT INTO f.t VALUES (2, 7)', [], 'UPDATE f.t SET v = 8 WHERE id = 2', (r) => r.affectedRows === 0],
  ['insert ignore', 'DELETE FROM f.t WHERE id = 1', [], 'INSERT IGNORE INTO f.t VALUES (1, 5)', (r) => r.affectedRows === 0],
  ['duplicate key', 'DELETE FROM f.t WHERE id = 1', [], 'INSERT INTO f.t VALUES (1, 5)', (r) => r.errno === 1062],
  ['replace', 'DELETE FROM f.t WHERE id = 1', [], 'REPLACE INTO f.t VALUES (1, 5)', (r) => r.affectedRows === 2],
  ['on duplicate key update', 'DELETE FROM f.t WHERE id = 1', [], 'INSERT INTO f.t VALUES (1, 0) ON DUPLICATE KEY UPDATE v = VALUES(v)', (r) => r.affectedRows === 0],
  ['insert select, empty source', 'INSERT INTO f.s VALUES (1)', [], 'INSERT INTO f.t SELECT id + 10, 0 FROM f.s', (r) => r.affectedRows === 0],
  ['table made since', 'CREATE TABLE f.u (id INT PRIMARY KEY)', [], 'INSERT INTO f.u VALUES (1)', (r) => r.errno === 1146],
  ['table made since, read', 'CREATE TABLE f.u (id INT PRIMARY KEY)', [], 'SELECT * FROM f.u', (r) => r.errno === 1146],
  // (prepare-after-ddl-test.js has no proxies to cut a node off: here.)
  // Typed by the old INT column, '000' finds the row v = 0; by the new
  // VARCHAR one it does not ('0' is not '000').
  ['prepare after a change', 'ALTER TABLE f.t MODIFY v VARCHAR(16)', [],
    async (k) => { const st = await k.prepare('SELECT id FROM f.t WHERE v = ?'); try { return (await st.execute(['000']))[0]; } finally { st.close(); } },
    (r) => rows(r).some((x) => x.id === 1)],
  // A backup from a machine that reaches only node 0 and the witness (node
  // 1's client address does not answer there): taken up to node 0's old
  // commit, it would leave out the confirmed write without a word.
  ['backup', 'UPDATE f.t SET v = 1 WHERE id = 1', [],
    async (k, x) => {
      const file = `${x.dir}/b.nadb`, run = (args, cluster) => new Promise((r) => execFile(bin, args, { env: { ...process.env, NADB_CLUSTER: cluster }, timeout: 60000 }, (e, out, err) => r({ e, out: String(out) + String(err) })));
      const only = [0, 1, 2].map((i) => `${i}=${kind(i)}@127.0.0.1:${peerPort(i)}:${i === 1 ? P + 99 : clientPort(i)}`).join(',');
      const b = await run(['backup', '--to', file], only);
      if (!fs.existsSync(file)) return { errno: 'refused', code: b.out.trim().split('\n').pop() };
      const index = +(/index (\d+)/.exec((await run(['backup', 'verify', file], only)).out) || [])[1];
      const st = await run(['status'], [0, 1, 2].map((i) => `${i}=${kind(i)}@127.0.0.1:${peerPort(i)}:${clientPort(i)}`).join(','));
      const commit = +(st.out.split('\n').find((l) => /^1 /.test(l)) || '').trim().split(/\s+/)[6];
      return { affectedRows: undefined, index, commit, code: `backup at index ${index}, node 1 has committed ${commit}` };
    },
    (r) => r.index != null && r.commit != null && r.index < r.commit],
  // Named locks (P505, the reviewer's replay): node 1 gives 'shared' to its
  // client; node 0, cut off, must not give it to another.
  ['named lock', "SELECT GET_LOCK('shared', 0) AS g", ["SELECT GET_LOCK('seed', 0)"], "SELECT GET_LOCK('shared', 0) AS g", (r) => rows(r)[0]?.g === 1],
  ['read in a transaction', 'UPDATE f.t SET v = 1 WHERE id = 1', ['BEGIN'], 'SELECT v FROM f.t WHERE id = 1', (r) => rows(r)[0]?.v === 0],
  ['empty write in a transaction', 'UPDATE f.t SET v = 1 WHERE id = 1', ['BEGIN'], 'DELETE FROM f.t WHERE v = 1', (r) => r.affectedRows === 0],
  ['locking read in a transaction', 'UPDATE f.t SET v = 1 WHERE id = 1', ['BEGIN'], 'SELECT v FROM f.t WHERE id = 1 FOR UPDATE', (r) => rows(r)[0]?.v === 0],
];

async function run([name, onNew, first, onOld, old]) {
  const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-answer-'));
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
    nodes[i] = spawn(bin, ['serve', ...fresh(bin), '--id', i, '--dir', `${dir}/${i}`, ...(i < 2 ? ['--mysql', `127.0.0.1:${mysqlPort(i)}`] : [])].map(String),
      { env: { ...process.env, NADB_CLUSTER: clusterOf(i) }, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] });
  };
  const connect = (n) => mysql.createConnection({ host: '127.0.0.1', port: mysqlPort(n), user: 'root', connectTimeout: 9000 });
  try {
    await fresh.before(bin, `${dir}/1`, () => { start(1); return nodes[1]; });
    start(0); start(2);
    let k = null;
    for (let i = 0; i < 100 && !k; i++) { try { k = await connect(0); await k.query('CREATE DATABASE f'); } catch { if (k) k.end().catch(() => {}); k = null; await wait(200); } }
    if (!k) throw new Error('node 0 did not lead');
    await k.query('CREATE TABLE f.t (id INT PRIMARY KEY, v INT)');
    await k.query('CREATE TABLE f.s (id INT PRIMARY KEY)');
    await k.query('INSERT INTO f.t VALUES (1, 0)');
    start(1);
    // Not frozen before node 1 has everything: without that it rightly does
    // not lead, and the case would ask nothing (seen on a busy machine).
    const row = async (i) => (await new Promise((r) => execFile(bin, ['status'], { env: { ...process.env, NADB_CLUSTER: [0, 1, 2].map((n) => `${n}=${kind(n)}@127.0.0.1:${peerPort(n)}:${clientPort(n)}`).join(',') }, timeout: 15000 }, (e, out) => r(String(out)))))
      .split('\n').map((l) => l.trim().split(/\s+/)).find((l) => l[0] === String(i)) || [];
    let has = false;
    for (let i = 0; i < 150 && !has; i++) { const [a, b] = [await row(0), await row(1)]; has = a[2] === 'peacekeeper' && b[2] === 'follower' && +a[6] > 0 && +b[7] >= +a[6]; if (!has) await wait(200); }
    if (!has) return [false, `${name}: node 1 had not everything after 30 s`];
    await wait(800);
    for (const q of first) await k.query(q);
    const t0 = Date.now();
    nodes[0].kill('SIGSTOP');
    cut(0, 1); cut(0, 2);
    let w = null, wrote = null; const tried = [];
    while (wrote == null && Date.now() - t0 < 20000) {
      try {
        w = w || await within(connect(1), 3000);
        const [r] = await within(w.query(onNew), 2000); tried.push([Date.now() - t0, JSON.stringify(Array.isArray(r) ? r : r.affectedRows)]);
        if (r.affectedRows >= 1 || (Array.isArray(r) && r[0]?.g === 1) || /^(CREATE|ALTER)/.test(onNew)) wrote = Date.now() - t0;
      } catch (e) { tried.push([Date.now() - t0, String(e.code || e.message).slice(0, 60)]); if (w) w.end().catch(() => {}); w = null; await wait(50); }
    }
    if (wrote == null) {
      // (Seen once in some hundred runs and not explained: so it says what it saw.)
      const short = []; for (const [at, what] of tried) { const l = short[short.length - 1]; if (l && l.what === what) { l.times++; l.last = at; } else short.push({ first: at, what, times: 1, last: at }); }
      console.log('      asked of node 1 (ms):', JSON.stringify(short).slice(0, 1500));
      const st = await new Promise((r) => execFile(bin, ['status'], { env: { ...process.env, NADB_CLUSTER: [0, 1, 2].map((i) => `${i}=${kind(i)}@127.0.0.1:${peerPort(i)}:${clientPort(i)}`).join(',') }, timeout: 15000 }, (e, o, x) => r(`${o}${x}`)));
      console.log(`${st}\n${fs.readFileSync(`${dir}/1.log`, 'utf8').trim().split('\n').slice(-8).join('\n')}`.replace(/^/gm, '      '));
      return [false, `${name}: node 1 confirmed nothing in 20 s`];
    }
    const late = within(typeof onOld === 'function' ? onOld(k, { dir }).then((r) => [r]) : k.query(onOld), +(process.env.ANSWER_MS || 15000)).then(([r]) => r, (e) => ({ errno: e.errno, code: e.code, message: e.message }));
    await wait(20);
    nodes[0].kill('SIGCONT');
    const got = await late;
    const at = Date.now() - t0;
    if (w) w.end().catch(() => {});
    k.end().catch(() => {});
    const said = Array.isArray(got) ? JSON.stringify(got) : got.errno != null || got.code ? `error ${got.errno || ''} ${got.code || ''}`.trim() : `affected ${got.affectedRows}`;
    return [!old(got), `${name}: node 1 confirmed at ${wrote} ms; old node 0 answered ${said} at ${at} ms`];
  } finally {
    for (const n of nodes) if (n) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
    for (const s of servers) s.close();
    await wait(300);
    if (process.env.KEEP) console.log("      kept", dir); else fs.rmSync(dir, { recursive: true, force: true });
  }
}

(async () => {
  let bad = 0;
  for (const c of CASES.filter((c) => !only.length || only.includes(c[0]))) {
    const [ok, what] = await run(c);
    if (!ok) bad++;
    console.log(ok ? 'ok   ' : 'BAD  ', what);
  }
  process.exit(bad ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(1); });
