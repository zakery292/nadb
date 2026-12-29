// A rolling upgrade in the order docs/13 gives (the witness, then the data
// node that does not lead, the Peacekeeper last), and after every step each
// data node killed in turn: a fresh login, a write and a read on the other
// data node must go on, and the time until they do is printed.
//   node scripts/upgrade-order-test.js NEW_BINARY OLD_BINARY [PORT]
// Its own three nodes (0, 1 data; 2 witness) on this machine, no key.
// Before each step (and each kill) every node answers and gives votes, as
// nadb install demands. Limit for one case: LIMIT_MS (default 45000: a
// first start with a version that keeps the promise votes after 30 s).
// Needs compat/node_modules (mysql2).
const { spawn, execFileSync } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [NEW, OLD, p0 = '25300'] = process.argv.slice(2);
const P = +p0, LIMIT = +(process.env.LIMIT_MS || 45000);
const peerPort = (i) => P + i, clientPort = (i) => P + 3 + i, mysqlPort = (i) => P + 6 + i;
const cluster = [0, 1, 2].map((i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${peerPort(i)}:${clientPort(i)}`).join(',');
const env = { ...process.env, NADB_CLUSTER: cluster };
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const within = (p, ms) => Promise.race([p, wait(ms).then(() => { throw new Error('no answer'); })]);
let bad = 0;
const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };
const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-order-'));
const nodes = [], bins = [OLD, OLD, OLD];

function start(i) {
  nodes[i] = spawn(bins[i], ['serve', ...fresh(bins[i]), '--id', i, '--dir', `${dir}/${i}`, ...(i < 2 ? ['--mysql', `127.0.0.1:${mysqlPort(i)}`] : [])].map(String),
    { env, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] });
}
async function stop(i, sig = 'SIGKILL') {
  const n = nodes[i];
  if (!n || n.exitCode != null || n.signalCode) return;
  await new Promise((r) => { n.once('exit', r); n.kill(sig); });
}
function status() {
  try { return execFileSync(NEW, ['status'], { env, encoding: 'utf8', timeout: 9000 }); } catch (e) { return String(e.stdout || ''); }
}
const role = (s, i) => (s.split('\n').find((l) => l.startsWith(`${i} `)) || '').trim().split(/\s+/)[2];
// Every node up and voting (what nadb install asks before a restart).
async function settled(what) {
  const t0 = Date.now();
  while (Date.now() - t0 < 90000) {
    const s = status();
    if ([0, 1, 2].every((i) => role(s, i) && role(s, i) !== 'DOWN') && !/votes in/.test(s) && /peacekeeper/.test(s)) return s;
    await wait(300);
  }
  say(false, `${what}: the cluster did not settle in 90 s:\n${status()}`);
  return status();
}
async function client(i) {
  return mysql.createConnection({ host: '127.0.0.1', port: mysqlPort(i), user: 'root', connectTimeout: 5000 });
}
let n = 0;
// A fresh login on node `on`, a write, and its read-back, until it works.
async function works(on) {
  const t0 = Date.now(), v = ++n;
  let last = '';
  while (Date.now() - t0 < LIMIT) {
    let c = null;
    try {
      c = await within(client(on), 6000);
      await within(c.query('INSERT INTO f.t VALUES (?)', [v]), 6000);
      const [r] = await within(c.query('SELECT COUNT(*) AS k FROM f.t WHERE v = ?', [v]), 6000);
      c.end().catch(() => {});
      if (r[0].k === 1) return { ms: Date.now() - t0 };
      last = `read ${r[0].k}`;
    } catch (e) { last = e.message; if (c) c.destroy(); }
    await wait(200);
  }
  return { ms: null, last };
}

(async () => {
  try {
    for (const i of [0, 1, 2]) start(i);
    let s = await settled('start');
    const pk0 = [0, 1].find((i) => role(s, i) === 'peacekeeper');
    const c = await client(pk0);
    await c.query('CREATE DATABASE f');
    await c.query('CREATE TABLE f.t (v INT PRIMARY KEY)');
    c.end().catch(() => {});
    const steps = [['all old', null], ['witness new', () => 2], ['follower new', (s) => [0, 1].find((i) => role(s, i) !== 'peacekeeper')], ['Peacekeeper new', (s) => [0, 1].find((i) => role(s, i) === 'peacekeeper')]];
    for (const [name, which] of steps) {
      s = await settled(name);
      if (which) {
        const i = which(s);
        await stop(i, 'SIGTERM');
        bins[i] = NEW;
        start(i);
        s = await settled(`${name} (node ${i})`);
        console.log(`      ${name}: node ${i} upgraded; versions ${bins.map((b) => (b === NEW ? 'new' : 'old')).join(' ')}`);
      }
      for (const d of [0, 1]) {
        s = await settled(`${name}, before killing node ${d}`);
        const was = role(s, d);
        await stop(d);
        const r = await works(1 - d);
        say(r.ms != null, `${name}: node ${d} (${was}) killed: login, write and read on node ${1 - d} ${r.ms != null ? `after ${r.ms} ms` : `NOT within ${LIMIT} ms (${r.last})`}`);
        start(d);
      }
    }
    s = await settled('end');
    say(bins.every((b) => b === NEW), 'all nodes new at the end');
  } catch (e) {
    say(false, e.stack);
  } finally {
    for (const i of [0, 1, 2]) await stop(i);
    if (process.env.KEEP) console.log('      kept', dir); else fs.rmSync(dir, { recursive: true, force: true });
    process.exit(bad ? 1 : 0);
  }
})();
