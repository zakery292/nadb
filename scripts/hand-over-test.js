// node scripts/hand-over-test.js BIN [PORT] [check|command|command-all|command-busy|command-write|stop|plain|mixed|mixed-data|three] [ROUNDS|OLD_BIN]
// Two data nodes and a witness. 50 MySQL connections stay on the witness,
// which forwards them. Each does one insert and one read every 125 ms.
// With 'command-all' they are on all three nodes. With 'command-busy' 15 more
// connections, 5 on each node, read one row after the other without a pause.
// With 'command-write' those 15 raise counters by key, each in 100 rows of its own
// (NADB_AHEAD=check: each is worked out by its connection first).
// 'plain' measures SIGTERM on a binary from before hand-over.
const { spawn, execFile } = require('child_process');
const assert = require('node:assert/strict');
const { promisify } = require('util');
const fs = require('fs'), path = require('path'), os = require('os'), net = require('net');
const mysql = require(require.resolve('mysql2/promise', { paths: [path.join(__dirname, '../compat')] }));
const [bin, port = '25650', mode = 'check', arg] = process.argv.slice(2);
const old = mode.startsWith('mixed') ? arg : null;
const rounds = Number(arg || 20), P = Number(port);
const ids = [0, 1, 2], bins = [bin, bin, bin];
if (old) bins[mode === 'mixed-data' ? 1 : 2] = old;
const flags = new Map([...new Set(bins)].map(b => [b, require('./new-cluster')(b)]));
const cluster = ids.map(i => `${i}=${i === 2 && mode !== 'three' ? 'W' : 'D'}@127.0.0.1:${P+i}:${P+3+i}`).join(',');
const env = { ...process.env, NADB_CLUSTER: cluster };
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-hand-over-'));
const nodes = [], logs = ['', '', ''], clients = [];
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const now = () => performance.now();

function start(i) {
  const n = nodes[i] = spawn(bins[i], ['serve', ...flags.get(bins[i]), '--id', String(i), '--dir', path.join(dir, String(i)),
    '--mysql', '127.0.0.1:' + (P + 6 + i)], { env, stdio: ['ignore', 'ignore', 'pipe'] });
  n.stderr.on('data', b => { logs[i] += b; });
  n.done = new Promise(resolve => n.once('exit', resolve));
}

function line(i, msg) {
  return new Promise((resolve, reject) => {
    const s = net.connect(P + 3 + i, '127.0.0.1', () => s.write(msg + '\n'));
    let buf = '';
    s.setTimeout(3000, () => s.destroy(new Error('timeout ' + msg)));
    s.on('error', reject).on('close', () => reject(new Error('closed ' + msg)));
    s.on('data', chunk => {
      buf += chunk;
      if (buf.includes('\n')) {
        s.destroy();
        try { resolve(JSON.parse(buf)); } catch (e) { reject(e); }
      }
    });
  });
}

async function settled() {
  const end = now() + 45000;
  while (now() < end) {
    const all = await Promise.all(ids.map(i => line(i, 'STATUS').catch(() => null)));
    const head = all.find(n => n?.role === 'peacekeeper');
    if (head && all.every(n => n && n.leader === head.node && n.term === head.term &&
        !n.votes_in_ms && n.role !== 'recovering') && head.peers.every(p => p.flushed > 0)) return head;
    await wait(40);
  }
  throw new Error('cluster did not settle');
}

async function connect(i) {
  const c = await mysql.createConnection({ host: '127.0.0.1', port: P + 6 + i, user: 'root' });
  clients.push(c);
  return c;
}

async function command() {
  const { stdout } = await promisify(execFile)(bin, ['hand-over'], { env, timeout: 10000 });
  return stdout.trim();
}

// Wait for the other data node to lead before restarting the first.
// A direct restart could let the same node win again on an older build.
async function stopAndWait(i) {
  nodes[i].kill('SIGTERM');
  assert.equal(await nodes[i].done, 0);
  const end = now() + 10000;
  while ((await line(1 - i, 'STATUS')).role !== 'peacekeeper') {
    assert(now() < end, 'the other data node did not take over');
    await wait(50);
  }
  start(i);
  return settled();
}

async function three(head) {
  const a = head.node, b = (a + 1) % 3, target = (a + 2) % 3;
  nodes[b].kill('SIGSTOP');
  try {
    assert.equal((await line(a, 'PUT instant key kept')).ok, true);
    assert.match(await command(), new RegExp('handed over to node ' + target));
  } finally {
    nodes[b].kill('SIGCONT');
  }
  assert.equal((await settled()).node, target);
  assert.equal((await line(target, 'GET key')).value, 'kept');
}

async function check(head) {
  const a = head.node, b = 1 - a, c = await connect(2);
  await c.query('INSERT INTO f.t VALUES (1,1)');
  if (old) {
    const refused = await line(a, 'HANDOVER');
    assert.equal(refused.error, 'hand_over');
    assert.match(refused.detail, /support/);
    assert.equal((await settled()).term, head.term);
    assert.equal((await c.query('SELECT v FROM f.t WHERE id=1'))[0][0].v, 1);
    assert.equal((await stopAndWait(a)).node, b);
    assert(!logs[a].includes('handed over'));
    return;
  }
  // A recent successful flush report alone is insufficient. A frozen
  // data voter cannot answer the new probe. The witness cannot stand.
  nodes[b].kill('SIGSTOP');
  try {
    const answer = line(a, 'HANDOVER');
    await wait(25);
    const write = c.query('INSERT INTO f.t VALUES (2,2)');
    const [refused] = await Promise.all([answer, write]);
    assert.equal(refused.error, 'hand_over');
    assert.match(refused.detail, /still leading/);
    assert.equal((await line(a, 'STATUS')).term, head.term);
    // Known beforehand now: refused at once, and no write is held.
    const t = now();
    assert.match((await line(a, 'HANDOVER')).detail, /answered within the last heartbeats/);
    assert(now() - t < 250, 'a refusal known beforehand took ' + (now() - t));
  } finally {
    nodes[b].kill('SIGCONT');
  }
  await settled();
  // That attempt held a write for nothing: the next one has to wait.
  assert.match((await line(a, 'HANDOVER')).detail, /held writes/);
  await wait(5000);
  for (const level of ['fast', 'default', 'instant']) {
    assert.equal((await line(a, 'PUT ' + level + ' ' + level + ' kept')).ok, true);
  }
  // Start the hand-over between the first and last row of an open
  // stream. Its terminal frame also needs proof from this leader.
  const q = c.connection.query('SELECT id FROM f.t WHERE id=1 OR SLEEP(0.15)=0 ORDER BY id');
  const ids = [];
  const first = new Promise((resolve, reject) => q.once('result', resolve).once('error', reject));
  const done = new Promise((resolve, reject) => {
    q.on('result', row => ids.push(row.id));
    q.once('error', reject).once('end', resolve);
  });
  const [output] = await Promise.all([first.then(() => command()), done]);
  assert.deepEqual(ids, [1, 2]);
  assert.match(output, new RegExp('handed over to node ' + b));
  const after = await settled();
  assert.equal(after.node, b);
  assert.equal(after.term, head.term + 1);
  for (const level of ['fast', 'default', 'instant']) {
    assert.equal((await line(b, 'GET ' + level)).value, 'kept');
  }
  await c.query('INSERT INTO f.t VALUES (3,3)');
  const [rows] = await c.query('SELECT id,v FROM f.t ORDER BY id');
  assert.deepEqual(rows.map(r => [r.id, r.v]), [[1,1],[2,2],[3,3]]);
}

async function measure() {
  const users = await Promise.all(Array.from({length: 50}, (_, k) => connect(['command-all', 'command-busy', 'command-write'].includes(mode) ? k % 3 : 2)));
  const written = new Set(), errors = new Map();
  let end = false, reads = 0, id = 0, changes = 0;
  const t = now();
  let last = t, lastRead = t, writeGap = 0, readGap = 0;
  async function work(c, k) {
    for (let due = t + k * 2.5; !end; due += 125) {
      if (due > now()) await wait(due - now());
      if (end) break;
      const key = ++id;
      try {
        await c.query('INSERT INTO f.t VALUES (?,?)', [key, key]);
        written.add(key);
        const at = now();
        writeGap = Math.max(writeGap, at - last);
        last = at;
        const [rows] = await c.query('SELECT v FROM f.t WHERE id=?', [key]);
        assert.equal(rows[0]?.v, key, 'missing confirmed row ' + key);
        const got = now();
        readGap = Math.max(readGap, got - lastRead);
        lastRead = got;
        reads++;
      } catch (e) {
        if (e.code === 'ERR_ASSERTION') throw e;
        const reason = (written.has(key) ? 'read ' : 'write ') + (e.errno || e.code || e.message);
        if (!errors.has(reason)) console.log('first error', key, reason, e.message);
        errors.set(reason, (errors.get(reason) || 0) + 1);
      }
    }
  }
  const busy = mode === 'command-busy' || mode === 'command-write' ? await Promise.all(Array.from({length: 15}, (_, k) => connect(k % 3))) : [];
  async function readOn(c) {
    while (!end) {
      try {
        await c.query('SELECT v FROM f.t WHERE id=1');
        reads++;
      } catch (e) {
        const reason = 'busy read ' + (e.errno || e.code || e.message);
        if (!errors.has(reason)) console.log('first error', reason, e.message);
        errors.set(reason, (errors.get(reason) || 0) + 1);
      }
    }
  }
  const raised = Array(busy.length * 100).fill(0);
  async function writeOn(c, k) {
    for (let n = 0; !end; n++) {
      const row = k * 100 + n % 100;
      try {
        const [r] = await c.query('UPDATE f.t SET v=v+1 WHERE id=?', [-1 - row]);
        assert.equal(r.affectedRows, 1);
        raised[row]++;
      } catch (e) {
        if (e.code === 'ERR_ASSERTION') throw e;
        const reason = 'busy write ' + (e.errno || e.code || e.message);
        if (!errors.has(reason)) console.log('first error', reason, e.message);
        errors.set(reason, (errors.get(reason) || 0) + 1);
      }
    }
  }
  if (mode === 'command-write') await users[0].query('INSERT INTO f.t VALUES ' + raised.map((_, k) => `(${-1 - k},0)`).join());
  const load = Promise.all([...users.map(work), ...busy.map(mode === 'command-write' ? writeOn : readOn)]);
  try {
    for (let j = 0; j < rounds; j++) {
      await wait(1000);
      const head = await settled(), a = head.node;
      const at = now();
      if (mode.startsWith('command')) {
        await command();
      } else {
        nodes[a].kill('SIGTERM');
        assert.equal(await nodes[a].done, 0);
        start(a);
      }
      const after = await settled();
      // A stopped node can win again after restart. Count and report
      // that case too, and check the number of changes after all stops.
      assert(after.term > head.term);
      if (after.node === 1 - a) changes++;
      console.log('round', j + 1, a, '->', after.node, 'all voting again in ms', Math.round(now() - at));
    }
    await wait(1000);
  } finally {
    end = true;
    await load;
  }
  const seconds = (now() - t) / 1000;
  const [data] = await users[0].query('SELECT id,v FROM f.t');
  const seen = new Map(data.map(r => [r.id, r.v]));
  const transfers = logs.reduce((n, l) => n + (l.match(/handed over to node/g) || []).length, 0);
  console.log(JSON.stringify({ mode, changes, transfers, seconds, attempted: id, writes: written.size,
    reads, writeGap, readGap, errors: Object.fromEntries(errors), rows: data.length }));
  for (const key of written) assert.equal(seen.get(key), key, 'missing confirmed row ' + key);
  if (mode === 'command-write') {
    console.log('raised', raised.reduce((a, b) => a + b));
    raised.forEach((n, k) => assert.equal(seen.get(-1 - k), n, 'counter ' + k));
  }
  assert.equal(changes, rounds);
  if (mode !== 'plain') {
    assert.equal(transfers, rounds);
    assert.equal(errors.size, 0);
  }
}

(async () => {
  try {
    assert(['check', 'mixed', 'mixed-data', 'three', 'command', 'command-all', 'command-busy', 'command-write', 'plain', 'stop'].includes(mode));
    if (mode.startsWith('mixed')) assert(old, 'supply an older binary');
    ids.forEach(start);
    let head = await settled();
    if (old && bins[head.node] === old) head = await stopAndWait(head.node);
    const c = await connect(2);
    await c.query('CREATE DATABASE f');
    await c.query('CREATE TABLE f.t (id INT PRIMARY KEY, v INT)');
    if (mode === 'three') await three(head);
    else if (mode === 'check' || old) await check(head);
    else await measure();
    console.log('ok', mode);
  } catch (e) {
    console.error(e, logs.map(l => l.slice(-1000)));
    if (process.env.VERBOSE) console.error(logs);
    process.exitCode = 1;
  } finally {
    clients.forEach(c => c.destroy());
    for (const n of nodes) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
    await Promise.all(nodes.map(n => n.done));
    fs.rmSync(dir, {recursive: true, force: true});
  }
})();
