// Read lease across versions (P428): a cluster of old and new binaries
// while clients read and write, and nodes are swapped one at a time.
//   node scripts/mixed-version-test.js NEW_BINARY OLD_BINARY [PORT]
// Its own three nodes (0, 1 data; 2 witness) on this machine, no key. Cases:
//   up    new Peacekeeper, two old voters: reads go on without proof (as
//         before) and it says so; both voters become new without an
//         election; then the Peacekeeper is frozen, the other one is
//         elected and writes, and the thawed one must not answer the old
//         value.
//   down  all new, the voters go back to the old binary one by one: the
//         Peacekeeper's proof of their version ends with their links, it
//         reads without proof again (and says so), nothing is refused.
//   old   old Peacekeeper, new voters: writes and reads go on.
// If the old binary has the read lease itself (from 29 December 2026 on), its
// voters prove the reads: then no read may be without proof, in no case.
// In every case: no node drops a link for a message it cannot read, and
// the writes and reads that run all the time are all answered.
// Needs compat/node_modules (mysql2).
const { spawn, execFileSync } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [NEW, OLD, p0 = '18800'] = process.argv.slice(2);
const P = +p0;
// (STATUS of a version with the lease says when the node votes.)
const oldProves = fs.readFileSync(OLD).includes('votes_in_ms');
const peerPort = (i) => P + i, clientPort = (i) => P + 3 + i, mysqlPort = (i) => P + 6 + i;
const cluster = [0, 1, 2].map((i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${peerPort(i)}:${clientPort(i)}`).join(',');
const env = { ...process.env, NADB_CLUSTER: cluster };
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const within = (p, ms) => Promise.race([p, wait(ms).then(() => { throw Object.assign(new Error('no answer'), { code: 'TIMEOUT' }); })]);
let bad = 0;
const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };

async function run(name, bins, body) {
  const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), `nadb-mixed-${name}-`));
  const nodes = [];
  const log = (i) => `${dir}/${i}.log`;
  // A node with data that starts without a promise on disk (the first
  // start with a version that keeps one) votes only after the longest, 30 s:
  // if the Peacekeeper is lost meanwhile, writes stop that long, plus an
  // election. Only then may a statement wait so long; else 5 s.
  let unpromised = -Infinity;
  const start = (i, bin) => {
    if (fs.existsSync(`${dir}/${i}`) && !fs.existsSync(`${dir}/${i}/promise`)) unpromised = Date.now();
    nodes[i] = spawn(bin, ['serve', ...fresh(bin), '--id', i, '--dir', `${dir}/${i}`, ...(i < 2 ? ['--mysql', `127.0.0.1:${mysqlPort(i)}`] : [])].map(String),
      { env, stdio: ['ignore', 'ignore', fs.openSync(log(i), 'a')] });
    nodes[i].bin = bin;
  };
  const stop = async (i) => {
    const n = nodes[i];
    if (n.exitCode == null && n.signalCode == null) { n.kill('SIGTERM'); await new Promise((r) => n.once('exit', r)); }
  };
  const leader = () => {
    try {
      const l = execFileSync(NEW, ['status'], { env, timeout: 4000 }).toString().split('\n').find((x) => x.includes('peacekeeper'));
      return l ? +l.trim().split(/\s+/)[0] : null;
    } catch { return null; }
  };
  const lead = async (want) => {
    for (let i = 0; i < 150; i++) { const l = leader(); if (l != null && (want == null || l === want)) return l; await wait(200); }
    return null;
  };
  const connect = (n) => mysql.createConnection({ host: '127.0.0.1', port: mysqlPort(n), user: 'root', connectTimeout: 9000 });
  // Clients all the time, on the Peacekeeper of the moment: a write and a
  // read every 50 ms, each answered (an error with not_leader during a
  // change counts as answered: it is told where to go).
  const load = { on: true, writes: 0, reads: 0, lost: 0, value: 0, notes: [] };
  let loop = null;
  const begin = () => (loop = (async () => {
    let c = null, at = null;
    while (load.on) {
      try {
        const l = leader();
        if (l == null || l === 2) { await wait(100); continue; }
        if (at !== l) { if (c) c.end().catch(() => {}); c = await connect(l); at = l; }
        const bound = () => Math.max(5000, unpromised + 30000 + 3000 - Date.now());
        await within(c.query('UPDATE f.t SET v = v + 1 WHERE id = 2'), bound()); load.writes++;
        await within(c.query('SELECT v FROM f.t WHERE id = 2'), bound()); load.reads++;
      } catch (e) {
        if (!/not_leader|Peacekeeper|ECONNREFUSED|closed|ECONNRESET/i.test(String(e.message))) { load.lost++; if (load.notes.length < 5) load.notes.push(e.code || e.message); }
        if (c) c.end().catch(() => {}); c = null; at = null;
        await wait(100);
      }
      await wait(50);
    }
    if (c) c.end().catch(() => {});
  })());
  try {
    // Node 0 and the witness first, so node 0 leads; then node 1.
    await fresh.before(bins[1], `${dir}/1`, () => { start(1, bins[1]); return nodes[1]; });
    start(0, bins[0]); start(2, bins[2]);
    if (await lead(0) !== 0) throw new Error('node 0 did not lead');
    start(1, bins[1]);
    const c = await connect(0);
    await c.query('CREATE DATABASE f'); await c.query('CREATE TABLE f.t (id INT PRIMARY KEY, v INT)');
    await c.query('INSERT INTO f.t VALUES (1, 0), (2, 0)');
    await c.end();
    begin();
    await wait(2000);
    await body({ nodes, start, stop, lead, connect, log, wait, dir });
  } finally {
    load.on = false;
    await loop;
    say(load.lost === 0 && load.writes > 0, `${name}: ${load.writes} writes and ${load.reads} reads all the time, ${load.lost} not answered${load.notes.length ? ' (' + load.notes.join(', ') + ')' : ''}`);
    const dropped = [0, 1, 2].map((i) => (fs.existsSync(log(i)) ? fs.readFileSync(log(i), 'utf8') : '').split('\n').filter((l) => l.includes('dropping connection from node')).length);
    say(dropped.every((d) => d === 0), `${name}: links dropped for a message that could not be read: ${dropped.join(', ')}`);
    for (const n of nodes) if (n) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
    await wait(300);
    if (bad === 0) fs.rmSync(dir, { recursive: true, force: true }); else console.log(`      logs kept in ${dir}`);
  }
}

const unproven = (text) => text.split('\n').filter((l) => l.includes('reads without proof of leadership')).length;
const swap = async (t, i, bin) => { await t.stop(i); t.start(i, bin); await t.wait(3000); };

(async () => {
  await run('up', [NEW, OLD, OLD], async (t) => {
    if (oldProves) say(unproven(fs.readFileSync(t.log(0), 'utf8')) === 0, 'up: the old voters know the lease: no read without proof');
    else say(unproven(fs.readFileSync(t.log(0), 'utf8')) > 0, 'up: the new Peacekeeper with old voters says its reads have no proof');
    await swap(t, 1, NEW); await swap(t, 2, NEW);
    const upgraded = Date.now();
    say(await t.lead() === 0, 'up: both voters new, no election (node 0 still leads)');
    // (P473: an upgraded voter writes its promise before its first echo.
    // The Peacekeeper promises nothing: it takes no Append.)
    const files = [1, 2].map((i) => fs.existsSync(`${t.dir}/${i}/promise`));
    say(files.every(Boolean), `up: both upgraded voters have their promise on disk: ${files.join(', ')}`);
    // Freeze, elect, write, thaw: the thawed one must not answer the old value.
    const k = await t.connect(0);
    const before = (await k.query('SELECT v FROM f.t WHERE id = 1'))[0][0].v;
    t.nodes[0].kill('SIGSTOP');
    const next = await t.lead(1);
    let wrote = false;
    if (next === 1) {
      const w = await t.connect(1);
      try { await within(w.query('UPDATE f.t SET v = ? WHERE id = 1', [before + 1]), 30000); wrote = true; } catch {}
      w.end().catch(() => {});
    }
    const late = within(k.query('SELECT v FROM f.t WHERE id = 1'), 8000).then(([r]) => r[0].v, (e) => `error ${e.code || e.message}`);
    await t.wait(50);
    t.nodes[0].kill('SIGCONT');
    const got = await late;
    say(wrote && got !== before, `up: after freeze, election and a write of ${before + 1}, the thawed Peacekeeper answered ${got}${wrote ? '' : ' (no write: node 1 did not take over)'}`);
    k.end().catch(() => {});
    // Once the longest promise (30 s) from the upgrade has run out, every
    // node keeps its own on disk, the Peacekeeper too: a later start of any
    // of them waits its own election timeout, not 30 s.
    await t.wait(Math.max(0, upgraded + 35000 - Date.now()));
    const all = [0, 1, 2].map((i) => fs.existsSync(`${t.dir}/${i}/promise`));
    say(all.every(Boolean), `up: 35 s after the upgrade all three have their promise on disk: ${all.join(', ')}`);
  });
  await run('down', [NEW, NEW, NEW], async (t) => {
    say(unproven(fs.readFileSync(t.log(0), 'utf8')) === 0, 'down: all new: no read without proof');
    await swap(t, 1, OLD); await swap(t, 2, OLD);
    await t.wait(2000);
    say(await t.lead() === 0, 'down: both voters old again, no election');
    if (oldProves) say(unproven(fs.readFileSync(t.log(0), 'utf8')) === 0, 'down: the old voters know the lease: still no read without proof');
    else say(unproven(fs.readFileSync(t.log(0), 'utf8')) > 0, 'down: the Peacekeeper forgot their new version with the links and says its reads have no proof');
  });
  await run('old', [OLD, NEW, NEW], async (t) => {
    await t.wait(4000);
    say(await t.lead() === 0, 'old: an old Peacekeeper with new voters stays');
  });
  process.exit(bad ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(1); });
