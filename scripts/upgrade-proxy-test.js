// An upgrade behind a proxy that sends clients to one node: to node 0, and
// to node 1 only while node 0 gives no greeting (asked each second; two
// answers in a row change it; connections that are open stay where they are).
//   node scripts/upgrade-proxy-test.js NEW_BINARY OLD_BINARY [PORT]
// Its own three nodes (0, 1 data; 2 witness). Node 0 leads and is upgraded
// while much is written, so it comes back behind node 1, which leads; then
// node 1 is upgraded and the lead goes back. Asked all the time: what one
// connection has confirmed, another, through the proxy or not, must see.
// Told: how long nobody led, if the witness ever did, what open connections
// saw, and the COMMITs whose answer was lost. Needs compat/node_modules.
const { spawn } = require('child_process');
const fs = require('fs'), os = require('os'), path = require('path'), net = require('net');
const fresh = require('./new-cluster');
const mysql = require('../compat/node_modules/mysql2/promise');
const [NEW, OLD, p0 = '18950'] = process.argv.slice(2), P = +p0;
const dir = fs.mkdtempSync(path.join(process.env.DATA || os.tmpdir(), 'nadb-proxy-'));
const wrap = (process.env.WRAP || '').split(' ').filter(Boolean);
const cluster = [0, 1, 2].map((i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${P + i}:${P + 3 + i}`).join(',');
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const T0 = Date.now(), at = () => `${((Date.now() - T0) / 1000).toFixed(1).padStart(6)} s `;
let bad = 0;
const note = (w) => console.log(at(), '     ', w), say = (ok, w) => { if (!ok) bad++; console.log(at(), ok ? 'ok   ' : 'BAD  ', w); };
const first = new Map([NEW, OLD].map((b) => [b, fresh(b)])), nodes = [];
const start = (i, bin) => {
  const a = [...wrap, bin, 'serve', ...first.get(bin), '--id', i, '--dir', `${dir}/${i}`, '--cache-mb', 128, ...(i < 2 ? ['--mysql', `127.0.0.1:${P + 6 + i}`] : [])].map(String);
  nodes[i] = spawn(a[0], a.slice(1), { env: { ...process.env, NADB_CLUSTER: cluster }, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] });
};
const stop = async (i) => { const n = nodes[i]; n.kill('SIGTERM'); await new Promise((r) => n.once('exit', r)); };
const ask = (i) => new Promise((done) => {
  let b = '';
  const s = net.connect(P + 3 + i, '127.0.0.1', () => s.write('STATUS\n'));
  s.setTimeout(1500, () => s.destroy()); s.on('error', () => {}); s.on('close', () => { try { done(JSON.parse(b)); } catch { done(null); } });
  s.on('data', (d) => { b += d; if (b.includes('\n')) s.destroy(); });
});

// ---------- who leads ----------
let leads = null, lastLed = Date.now(), noLeader = 0, witnessLed = 0, watching = true, behind = 0;
const watch = async () => {
  while (watching) {
    const s = await Promise.all([0, 1, 2].map(ask)), l = s.findIndex((x) => x && x.role === 'peacekeeper'), now = Date.now();
    if (l >= 0) { noLeader = Math.max(noLeader, now - lastLed); lastLed = now; if (l !== leads) { note(`node ${l} leads`); leads = l; } if (s[0] && s[l]) behind = Math.max(behind, s[l].commit - s[0].applied); }
    if (l === 2) witnessLed++;
    await wait(20);
  }
};
const lead = async (want, ms = 60000) => { for (const end = Date.now() + ms; Date.now() < end; await wait(20)) if (leads === want && Date.now() - lastLed < 100) return true; return false; };

// ---------- the proxy ----------
let to = 0, turns = [];
const greets = (i) => new Promise((done) => {
  const s = net.connect(P + 6 + i, '127.0.0.1');
  s.setTimeout(900, () => { s.destroy(); done(false); }); s.on('error', () => done(false)); s.on('data', () => { s.destroy(); done(true); }); s.on('close', () => done(false));
});
const proxy = net.createServer((c) => {
  const s = net.connect(P + 6 + to, '127.0.0.1');
  c.pipe(s); s.pipe(c);
  for (const [a, b] of [[c, s], [s, c]]) { a.on('error', () => b.destroy()); a.on('close', () => b.destroy()); }
});
const checks = async () => {
  for (let other = 0; watching; await wait(1000)) {
    const want = (await greets(0)) ? 0 : 1;
    other = want === to ? 0 : other + 1;
    if (other === 2) { to = want; other = 0; turns.push(at()); note(`the proxy sends new connections to node ${to}${to === 0 ? ` (node 0 is at most ${behind} entries behind since its start)` : ''}`); }
  }
};

// ---------- clients ----------
const PROXY = P + 9, open = (port) => mysql.createConnection({ host: '127.0.0.1', port, user: 'root', connectTimeout: 2000 });
let on = true, value = 0, sentValue = 0, reads = { proxy: 0, 'new through the proxy': 0, 'node 1': 0, 'node 0': 0 }, stale = [];
const errors = {};
const err = (who, e) => { const k = `${who}: ${String(e.message).slice(0, 100)}`; errors[k] = (errors[k] || 0) + 1; };
// One that counts up, on node 1 or through the proxy by turns.
const counter = async () => {
  let c = null;
  for (let k = 0; on; await wait(2)) {
    try {
      c ??= await open(k++ % 2 ? PROXY : P + 7);
      const v = ++sentValue; await c.query('UPDATE p.c SET v = ? WHERE id = 1', [v]); value = Math.max(value, v);
      if (v % 200 === 0) { c.destroy(); c = null; }
    } catch (e) { err('counter', e); if (c) c.destroy(); c = null; await wait(20); }
  }
  if (c) c.destroy();
};
const reader = async (name, port, once) => {
  let c = null;
  while (on) {
    try {
      c ??= await open(port);
      const low = value, [[x]] = await c.query('SELECT v FROM p.c WHERE id = 1'); reads[name]++;
      if (x.v < low) stale.push(`${name}: ${x.v} after ${low} was confirmed (${at().trim()})`);
      if (once) { c.destroy(); c = null; }
    } catch (e) { err(`reader ${name}`, e); if (c) c.destroy(); c = null; await wait(20); }
    await wait(1);
  }
  if (c) c.destroy();
};
const tx = { yes: new Set(), lost: new Set(), not: new Set() };
let fast = false, n = 0;
const writer = async () => {
  let c = null;
  while (on) {
    const k = ++n; let commit = false;
    try {
      c ??= await open(PROXY);
      await c.query('BEGIN'); await c.query('INSERT INTO p.t (k, body) VALUES (?, ?)', [k, 'x'.repeat(k % 9 ? 300 : 90000)]); await c.query('UPDATE p.c SET v = v + 1 WHERE id = ?', [2 + k % 50]);
      commit = true; await c.query('COMMIT'); tx.yes.add(k);
    } catch (e) { err('writer', e); (commit ? tx.lost : tx.not).add(k); if (c) c.destroy(); c = null; await wait(20); }
    if (!fast) await wait(10);
  }
  if (c) c.destroy();
};
// Open and idle until asked: what does it see of a change?
const idle = async (i, what, act) => {
  const c = await open(P + 6 + i), from = Date.now(); let seen = [];
  c.on('error', () => {});
  await c.query('SELECT 1'); await act();
  for (let k = 0; k < 400; k++) { try { await c.query('UPDATE p.c SET v = v + 1 WHERE id = 60'); seen.push(`goes on ${Date.now() - from} ms after the stop began`); break; } catch (e) { const t = String(e.message).slice(0, 90); if (seen[seen.length - 1] !== t) seen.push(t); if (/closed state|lost/i.test(t)) break; await wait(20); } }
  note(`a connection open to node ${i} (${what}): ${seen.join(' | ')}`); c.destroy();
};
const change = async (i, bin, away) => {
  noLeader = 0; lastLed = Date.now(); behind = 0;
  const began = Date.now();
  const stopped = stop(i);
  const looks = Promise.all([idle(i, 'stopped', async () => {}).catch((e) => note(`a new connection to node ${i} as it stops: ${e.message}`)), idle(i ^ 1, 'the other', async () => { await stopped; })]);
  await stopped;
  say(await lead(i ^ 1), `node ${i} stopped: node ${i ^ 1} led ${Date.now() - began} ms after it was told to stop; nobody led for ${noLeader} ms at most`);
  await looks;
  fast = true; await wait(away); behind = 0;
  const up = Date.now(); start(i, bin);
  for (let k = 0; k < 2000 && !(await greets(i)); k++) await wait(20);
  const s = await ask(i), l = await ask(i ^ 1);
  note(`node ${i} greets ${Date.now() - up} ms after its start, then ${s && l ? l.commit - s.applied : '?'} entries behind`);
  for (const end = Date.now() + 120000; Date.now() < end; await wait(50)) { const [a, b] = [await ask(i), await ask(i ^ 1)]; if (a && b && b.commit - a.applied < 50 && !a.votes_in_ms) break; }
  note(`node ${i} has caught up and votes ${Date.now() - up} ms after its start`);
  fast = false;
};

(async () => {
  for (const i of [0, 1, 2]) start(i, OLD);
  const w = watch();
  for (let i = 0; i < 300 && leads == null; i++) await wait(100);
  if (leads !== 0) { await wait(3000); await stop(1); await lead(0); start(1, OLD); await wait(4000); }
  say(leads === 0, 'node 0 leads, all OLD');
  const c = await open(P + 6);
  await c.query('CREATE DATABASE p'); await c.query('CREATE TABLE p.c (id INT PRIMARY KEY, v INT)'); await c.query('CREATE TABLE p.t (seq BIGINT AUTO_INCREMENT PRIMARY KEY, k INT, body LONGTEXT, KEY (k))');
  await c.query('INSERT INTO p.c VALUES ?', [Array.from({ length: 60 }, (_, i) => [i + 1, 0])]); c.destroy();
  await new Promise((r) => proxy.listen(PROXY, '127.0.0.1', r)); const k = checks();
  const jobs = [counter(), reader('proxy', PROXY), reader('new through the proxy', PROXY, true), reader('node 1', P + 7), reader('node 0', P + 6), ...Array.from({ length: 6 }, writer)];
  await wait(5000);
  await stop(2); start(2, NEW); await wait(3000); note('the witness is NEW');
  await change(0, NEW, 15000); await wait(8000);
  say(leads === 1, 'node 1 (OLD) leads, node 0 (NEW) follows, the proxy is back on node 0');
  await change(1, NEW, 5000); await wait(8000);
  say(leads === 0, 'node 0 leads again, all NEW');
  on = false; await Promise.all(jobs); await wait(1000);
  for (const i of [0, 1]) {
    const c = await open(P + 6 + i), [rows] = await c.query('SELECT k, COUNT(*) c FROM p.t GROUP BY k'), got = new Map(rows.map((r) => [r.k, r.c]));
    const [[x]] = await c.query('SELECT SUM(v) s FROM p.c WHERE id BETWEEN 2 AND 51');
    const missing = [...tx.yes].filter((k) => got.get(k) !== 1).length, twice = rows.filter((r) => r.c > 1).length, ghosts = [...tx.not].filter((k) => got.has(k)).length, lostIn = [...tx.lost].filter((k) => got.has(k)).length;
    say(!missing && !twice && !ghosts && +x.s === rows.length, `asked node ${i}: ${tx.yes.size} COMMITs confirmed, ${missing} missing, ${twice} twice; ${tx.lost.size} with a lost answer, ${lostIn} of them done; ${ghosts} of ${tx.not.size} that never came to COMMIT; rows ${rows.length}, counters ${x.s}`);
    c.destroy();
  }
  say(stale.length === 0 && Object.values(reads).every((n) => n > 50), `reads: ${JSON.stringify(reads)}, older than what was confirmed: ${stale.length}`); stale.slice(0, 5).forEach(note);
  say(witnessLed === 0, `the witness led: ${witnessLed} times seen`);
  note('errors at clients:'); Object.entries(errors).sort((a, b) => b[1] - a[1]).slice(0, 14).forEach(([e, n]) => note(`  ${n} x ${e}`));
  watching = false; await w; await k;
})().catch((e) => { bad++; console.log(at(), 'BAD  ', e.stack); }).finally(async () => {
  on = watching = false; for (const n of nodes) if (n && n.exitCode == null) n.kill('SIGKILL');
  await wait(300); if (bad) note(`logs kept in ${dir}`); else fs.rmSync(dir, { recursive: true, force: true });
  console.log(bad ? `${bad} BAD` : 'all ok'); process.exit(bad ? 1 : 0);
});
