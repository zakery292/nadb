// Can a Peacekeeper that was frozen or cut off answer a read with a value
// that the next Peacekeeper has already replaced? (P428)
//   node scripts/stale-read-test.js BINARY [PORT] [MODES] [ROUNDS]
// MODES, comma separated: freeze (SIGSTOP, then SIGCONT with reads waiting
// in its sockets), cut (nothing to or from it), in (nothing reaches it),
// out (nothing of it reaches the others). Default: all four.
// Its own three nodes (two data, one witness) on this machine. The peer
// traffic goes through a proxy here, one port for each sender and receiver,
// so one direction can be cut; the client ports are not cut. Reads go on
// connections to the old Peacekeeper that were opened before the fault, as
// text and as prepared statements. A read that answers the value from before
// a write that the new Peacekeeper confirmed is stale: BAD. The same for the
// console (GET /api/rows on a kept HTTP connection), and a follower's console
// must not answer as if current (only with local=1, and then says so).
// Needs compat/node_modules (mysql2).
const { spawn, execFileSync } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path'), net = require('net');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, p0 = '18700', modeArg = 'freeze,cut,in,out', roundsArg = '3'] = process.argv.slice(2);
const P = +p0, MODES = modeArg.split(','), ROUNDS = +roundsArg;
const httpPort = (i) => P + 30 + i, peerPort = (i) => P + i, clientPort = (i) => P + 3 + i, mysqlPort = (i) => P + 6 + i, via = (from, to) => P + 10 + 3 * from + to;
const kind = (i) => (i === 2 ? 'W' : 'D');
// Node `me` sees itself at its own port and every other node through the proxy.
const clusterOf = (me) => [0, 1, 2].map((i) => `${i}=${kind(i)}@127.0.0.1:${i === me ? peerPort(i) : via(me, i)}:${clientPort(i)}`).join(',');
const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-stale-'));
const wait = (ms) => new Promise((r) => setTimeout(r, ms));

// The proxy: blocked[from][to] closes that direction and refuses it.
const blocked = [0, 1, 2].map(() => [false, false, false]);
const open = [0, 1, 2].map(() => [[], [], []]);
const servers = [];
for (const from of [0, 1, 2]) for (const to of [0, 1, 2]) {
  if (from === to) continue;
  const s = net.createServer((c) => {
    if (blocked[from][to]) return c.destroy();
    const u = net.connect(peerPort(to), '127.0.0.1');
    const pair = [c, u];
    open[from][to].push(pair);
    const end = () => { c.destroy(); u.destroy(); open[from][to] = open[from][to].filter((p) => p !== pair); };
    c.on('error', end); u.on('error', end); c.on('close', end); u.on('close', end);
    c.pipe(u); u.pipe(c);
  });
  s.listen(via(from, to), '127.0.0.1');
  servers.push(s);
}
const block = (from, to, yes) => {
  blocked[from][to] = yes;
  if (yes) for (const [c, u] of open[from][to]) { c.destroy(); u.destroy(); }
};
const heal = () => { for (const f of [0, 1, 2]) for (const t of [0, 1, 2]) blocked[f][t] = false; };

const nodes = [0, 1, 2].map((i) => spawn(bin, ['serve', ...fresh(bin), '--id', i, '--dir', `${dir}/${i}`, '--mysql', `127.0.0.1:${mysqlPort(i)}`, ...(i < 2 ? ['--http', `127.0.0.1:${httpPort(i)}`] : [])].map(String),
  { env: { ...process.env, NADB_CLUSTER: clusterOf(i) }, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] }));
const statusEnv = { ...process.env, NADB_CLUSTER: clusterOf(-1) };
// The Peacekeeper as node `n` (or any) says, null if none.
const leader = (n) => {
  try {
    const out = execFileSync(bin, ['status'], { env: statusEnv, timeout: 4000 }).toString().split('\n');
    const l = out.find((x) => x.includes('peacekeeper') && (n == null || +x.trim().split(/\s+/)[0] === n));
    return l ? +l.trim().split(/\s+/)[0] : null;
  } catch { return null; }
};
const connect = (n) => mysql.createConnection({ host: '127.0.0.1', port: mysqlPort(n), user: 'root', connectTimeout: 9000 });
const rows = (n, more = '') => fetch(`http://127.0.0.1:${httpPort(n)}/api/rows?table=f.t&limit=5${more}`).then((r) => r.json());
const within = (p, ms) => Promise.race([p, wait(ms).then(() => { throw Object.assign(new Error('no answer'), { code: 'TIMEOUT' }); })]);

(async () => {
  let bad = 0, reads = 0, stale = 0, errors = 0;
  const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };
  let lead = null;
  for (let i = 0; i < 75 && lead == null; i++) { await wait(200); lead = leader(); }
  if (lead == null) throw new Error('no Peacekeeper');
  {
    const c = await connect(lead);
    await c.query('CREATE DATABASE f'); await c.query('CREATE TABLE f.t (id INT PRIMARY KEY, v INT)');
    await c.query('INSERT INTO f.t VALUES (1, 0)');
    await c.end();
    const f = 1 - lead, [a, b, c2] = await Promise.all([rows(lead), rows(f), rows(f, '&local=1')]);
    say(a.ok && a.rows.length === 1, `console of the Peacekeeper answers: ${JSON.stringify(a.rows || a.error)}`);
    say(b.error === 'not_leader', `console of a follower does not answer as if current: ${b.error || 'answered'}`);
    say(c2.ok && c2.local === true, `console of a follower with local=1 answers its own copy and says so: local=${c2.local}`);
  }
  let value = 0;
  for (const mode of MODES) for (let round = 1; round <= ROUNDS; round++) {
    lead = null;
    for (let i = 0; i < 100 && (lead == null || lead === 2); i++) { lead = leader(); if (lead == null) await wait(200); }
    const other = 1 - lead;
    // Kept connections to the Peacekeeper, used once before the fault.
    const kt = await connect(lead), kp = await connect(lead), kg = await connect(lead);
    const readT = () => kt.query('SELECT v FROM f.t WHERE id = 1').then(([r]) => r[0].v);
    const readP = () => kp.execute('SELECT v FROM f.t WHERE id = ?', [1]).then(([r]) => r[0].v);
    // (Whole in one answer, not as rows, which are checked again as they leave.)
    const readG = () => kg.query('SELECT MAX(v) AS v FROM f.t WHERE id = 1').then(([r]) => r[0].v);
    // (A refusal is no stale answer: it gives the expected value back.)
    const readH = () => rows(lead).then((j) => (j.ok ? +j.rows[0][1] : j.error === 'not_leader' || j.error === 'timeout' ? value : Promise.reject(new Error(j.error))));
    if (await readT() !== value || await readP() !== value || await readH() !== value || await readG() !== value) throw new Error('reads before the fault are wrong');
    const t0 = Date.now();
    if (mode === 'freeze') nodes[lead].kill('SIGSTOP');
    for (const n of [other, 2]) {
      if (mode === 'cut' || mode === 'in') block(n, lead, true);
      if (mode === 'cut' || mode === 'out') block(lead, n, true);
    }
    // A new Peacekeeper, and a write that it confirms.
    let next = null;
    // (Not by status while a node is frozen: status waits for it for 12 s.)
    if (mode === 'freeze') next = other;
    for (let i = 0; i < 100 && next !== other; i++) { await wait(100); next = leader(other); }
    let wrote = false;
    if (next === other) {
      const w = await connect(other);
      for (let i = 0; i < 50 && !wrote; i++) {
        try { await within(w.query('UPDATE f.t SET v = ? WHERE id = 1', [value + 1]), 3000); wrote = true; } catch { await wait(100); }
      }
      w.end().catch(() => {});
    }
    const note = [];
    if (!wrote) {
      console.log(`      ${mode} ${round}: no write through node ${other} (it did not take over); nothing to read`);
    } else {
      value += 1;
      const confirmed = Date.now() - t0;
      // Reads on the kept connections: for a frozen one sent while it stands
      // still (they wait in its sockets), then it goes on.
      const one = async (f, how) => {
        reads++;
        try {
          const v = await within(f(), 4000);
          if (v !== value) { stale++; note.push(`${how} ${v} (wrote ${value})`); }
        } catch (e) { errors++; note.push(`${how} error ${e.errno || e.code}`); }
      };
      if (mode === 'freeze') {
        const first = [one(readT, 'text'), one(readP, 'prepared'), one(readH, 'console'), one(readG, 'aggregate')];
        await wait(50);
        nodes[lead].kill('SIGCONT');
        await Promise.all(first);
      }
      // And again over the next 1.5 s, still cut off.
      for (let i = 0; i < 15; i++) { await Promise.all([one(readT, 'text'), one(readP, 'prepared'), one(readH, 'console'), one(readG, 'aggregate')]); await wait(100); }
      console.log(`      ${mode} ${round}: node ${lead} -> ${other}, write confirmed after ${confirmed} ms; ${note.length ? note.join(', ') : 'all reads new'}`);
    }
    if (mode === 'freeze') nodes[lead].kill('SIGCONT');
    heal();
    kt.end().catch(() => {}); kp.end().catch(() => {}); kg.end().catch(() => {});
    await wait(2500);
  }
  say(stale === 0, `${reads} reads on kept connections of the old Peacekeeper after a confirmed write: ${stale} stale, ${errors} errors or no answer`);
  return bad;
})().catch((e) => { console.error(e); return 1; }).then((bad) => {
  for (const n of nodes) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
  for (const s of servers) s.close();
  setTimeout(() => { fs.rmSync(dir, { recursive: true, force: true }); process.exit(bad ? 1 : 0); }, 300);
});
