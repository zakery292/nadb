// node scripts/large-rows.js BINARY WRITERS direct|relay [SECONDS] [FIRST_PORT]
// Three disposable data nodes. Linux with systemd user scopes and mysql2.
// Use a fresh working directory for the logs and results of each run.
// CATCHUP=1 with relay: slow the replication link into one follower to
// 25 MB/s. Require it to cross the leader's commit index at the time it
// installed its first snapshot, by log replay while writes continue.
'use strict';
const { strict: assert } = require('node:assert');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path'), net = require('node:net');
const mysql = require(require.resolve('mysql2/promise', { paths: [path.join(__dirname, '../compat')] }));
const [binary, writers, mode, seconds = '120', first = '31900'] = process.argv.slice(2);
fs.accessSync(binary, fs.constants.X_OK);
assert(['direct', 'relay'].includes(mode) && +writers > 0 && +seconds > 0);
const host = Object.values(os.networkInterfaces()).flat().find(x => x.internal && x.family === 'IPv4').address;
const ids = [0, 1, 2], port = Number(first);
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const nodes = [], servers = [], sockets = new Set(), clients = new Set();
const via = (i, j) => i === j || mode === 'direct' ? port + j : port + 9 + 3 * i + j;
const now = () => performance.now();

// As in heartbeat-transfer, each node connects through a separate listener
// for each peer. Charge all sockets in the same direction to the same link,
// including return traffic. Allow up to 3 ms of credit for timer granularity.
const catchup = process.env.CATCHUP === '1';
if (catchup) assert.equal(mode, 'relay');
let slow;
const links = {};
function pace(src, dst, key) {
  const link = links[key] ??= { due: 0, bytes: 0 };
  src.on('data', data => {
    const t = now();
    link.bytes += data.length;
    link.due = Math.max(t - 3, link.due) + data.length / (+key[2] === slow ? 25000 : 125000);
    const delay = Math.ceil(link.due - t);
    if (delay > 0) {
      src.pause();
      setTimeout(() => { if (dst.write(data)) src.resume(); }, delay);
    } else if (!dst.write(data)) src.pause();
  });
  dst.on('drain', () => src.resume());
}

// Trace only frame headers. Each sample gives the first and last times the
// relay saw bytes, direction, return socket flag, size and message tag,
// followed by previous index, entry count and heartbeat timestamp, or
// the reported received and flushed indices and success bit.
const frames = [];
let origin;
function trace(src, key, reverse) {
  let off = 0, end = 4, began;
  const head = Buffer.alloc(65);
  src.on('data', data => {
    for (let p = 0; p < data.length;) {
      if (!off) began = now();
      const n = Math.min(end - off, data.length - p);
      if (off < head.length) data.copy(head, off, p, p + n);
      off += n;
      p += n;
      if (off !== end) continue;
      if (end === 4) {
        end += head.readUInt32LE();
        if (end > 4) continue;
      }
      if (origin) {
        const tag = head[4];
        const index = i => Number(head.readBigUInt64LE(i));
        const fields = tag === 3 && end >= 57 ? [index(13), head.readUInt32LE(53), end === 65 ? index(57) : null]
          : tag === 4 && end >= 30 ? [index(14), index(22), head[13]] : [];
        frames.push([Math.round(began - origin), Math.round(now() - origin), key, reverse, end, tag, ...fields]);
      }
      end = 4;
      off = 0;
    }
  });
}

async function relay(from, to) {
  const server = net.createServer(src => {
    const dst = net.createConnection(via(to, to), host);
    const close = () => { src.destroy(); dst.destroy(); };
    for (const s of [src, dst]) {
      sockets.add(s);
      s.setNoDelay(true);
      s.on('error', close);
      s.on('close', () => { sockets.delete(s); close(); });
    }
    trace(src, from + '>' + to, false);
    trace(dst, to + '>' + from, true);
    pace(src, dst, from + '>' + to);
    pace(dst, src, to + '>' + from);
  });
  servers.push(server);
  server.listen(via(from, to), host);
  await once(server, 'listening');
}

async function command(i, text = 'STATUS') {
  const s = net.createConnection(port + 3 + i, host);
  s.setTimeout(text.startsWith('CHECKSUM ') ? 180000 : 2000, () => s.destroy(Error('node timeout')));
  s.write(text + '\n');
  let reply = '';
  for await (const b of s) {
    reply += b;
    if (reply.includes('\n')) return JSON.parse(reply.split('\n')[0]);
  }
  throw Error('short reply');
}

async function elected(group, timeout) {
  const end = performance.now() + timeout;
  while (performance.now() < end) {
    try {
      const ns = await Promise.all(group.map(i => command(i)));
      const l = ns[0].leader;
      if (l != null && group.includes(+l) && ns.every(n => n.leader === l && n.applied > 0 && n.commit === n.applied && n.applied === ns[0].applied)) return +l;
    } catch (e) {
      if (e.code !== 'ECONNREFUSED') throw e;
    }
    await wait(10);
  }
  throw Error('no common leader');
}

async function run() {
  let running = true, leader, start, timer, sampling, error;
  const logs = ids.map(i => fs.openSync(i + '.log', 'wx'));
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-large-rows-'));
  const exits = [];
  const elapsed = () => Math.round(now() - start);
  const history = [], lastState = [], lastStatus = [], events = [];
  const peak = ids.map(() => 0);
  const copies = [];
  let replayed = false;
  function record(i, s) {
    const state = [s.term, s.role, s.leader].join('/');
    if (state !== lastState[i]) {
      lastState[i] = state;
      history.push([elapsed(), i, state]);
      console.log('state', ...history.at(-1));
    }
    if (i === slow && copies.length === 1 && elapsed() < span) {
      const { index, through } = copies[0];
      if (s.applied > index && s.applied >= through) replayed = true;
    }
    lastStatus[i] = s;
    if (s.leader != null) leader = Number(s.leader);
  }
  async function observe(i) {
    while (running) {
      try { record(i, await command(i)); } catch (e) { events.push([elapsed(), i, e.message]); }
      await wait(200);
    }
  }
  async function connect(i) {
    const c = await mysql.createConnection({ host, port: port + 6 + i, user: 'root', connectTimeout: 5000 });
    c.on('error', () => {});
    clients.add(c);
    return c;
  }
  const big = { ok: 0, errors: {} }, small = { ok: 0, errors: {} };
  let last = 0, gap = 0, serial = 0;
  const gaps = [];
  // v0.1.4 returns NULL for a single REPEAT over 16 MiB.
  const payload = "CONCAT(REPEAT('x',15728640),REPEAT('x',15728640))";
  const span = Number(seconds) * 1000;
  async function write(c, counters) {
    let target = leader;
    while (running && elapsed() < span) {
      const id = ++serial;
      const q = counters === small ? 'INSERT INTO g.s VALUES (' + id + ')'
        : 'INSERT INTO g.b VALUES (' + id + ',' + payload + ')';
      try {
        if (!c || target !== leader) {
          if (c) { c.destroy(); clients.delete(c); }
          target = leader;
          c = await connect(target);
        }
        await c.query(q);
        const t = elapsed();
        if (t > span || !running) return;
        counters.ok++;
        if (counters === small) {
          if (t - last > 100) gaps.push([last, t - last]);
          gap = Math.max(gap, t - last);
          last = t;
        }
      } catch (e) {
        if (!running || elapsed() >= span) return;
        const code = e.code || 'unknown';
        if (!counters.errors[code]) console.log(elapsed(), code, e.message.slice(0, 200));
        counters.errors[code] = (counters.errors[code] || 0) + 1;
        if (c) { c.destroy(); clients.delete(c); c = null; }
        await wait(50);
      }
    }
  }
  try {
    if (mode === 'relay') for (const i of ids) for (const j of ids) if (i !== j) await relay(i, j);
    for (const i of ids) {
      const cluster = ids.map(j => j + '=D@' + host + ':' + via(i, j) + ':' + (port + 3 + j)).join(',');
      const child = nodes[i] = spawn('systemd-run', ['--user', '--scope', '-q', '-p', 'CPUQuota=200%',
        '-p', 'MemoryMax=4G', '-p', 'MemorySwapMax=0', binary, 'serve', '--id', String(i),
        '--dir', path.join(dir, String(i)), '--mysql', host + ':' + (port + 6 + i), '--new-cluster'],
      { env: { ...process.env, NADB_CLUSTER: cluster }, stdio: ['ignore', 'pipe', 'pipe'] });
      for (const stream of [child.stdout, child.stderr]) {
        require('node:readline').createInterface({ input: stream }).on('line', line => {
          const installed = i === slow && line.match(/installed a snapshot at index (\d+)/);
          if (installed) {
            copies.push({ ms: elapsed(), index: Number(installed[1]), through: lastStatus[leader].commit });
          }
          fs.writeSync(logs[i], (start ? elapsed() : -1) + ' ' + line + '\n');
        });
      }
      exits.push(once(child, 'close').then(([code, signal]) => {
        if (running) error = Error('node ' + i + ' exited ' + [code, signal]);
      }));
    }
    leader = await elected(ids, 30000);
    const writer = await connect(leader);
    await writer.query('CREATE DATABASE g');
    await writer.query('CREATE TABLE g.s (id BIGINT PRIMARY KEY)');
    await writer.query('CREATE TABLE g.b (id BIGINT PRIMARY KEY,b LONGBLOB NOT NULL)');
    const [rows] = await writer.query('SELECT LENGTH(' + payload + ') AS bytes');
    assert.equal(Number(rows[0].bytes), 30 << 20);
    const pool = await Promise.all(Array.from({ length: Number(writers) }, () => connect(leader)));
    assert.equal(await elected(ids, 15000), leader);
    const initial = await Promise.all(ids.map(i => command(i)));
    const groups = nodes.map(n => {
      const group = '/sys/fs/cgroup' + fs.readFileSync('/proc/' + n.pid + '/cgroup', 'utf8').trim().split('::')[1];
      const read = name => fs.readFileSync(group + '/' + name, 'utf8').trim();
      assert.equal(Number(read('memory.max')), 4 * 1024 ** 3);
      const [quota, period] = read('cpu.max').split(' ').map(Number);
      assert.equal(quota / period, 2);
      return group;
    });
    assert.equal(new Set(groups).size, 3);
    console.log({ leader, groups, mode, writers, seconds });
    const delay = require('node:perf_hooks').monitorEventLoopDelay();
    delay.enable();
    if (catchup) slow = (leader + 1) % ids.length;
    origin = start = now();
    const pauses = [];
    let previous = 0;
    sampling = setInterval(() => {
      const t = elapsed();
      if (t - previous > 25) pauses.push([previous, t]);
      previous = t;
    }, 5);
    initial.forEach((s, i) => record(i, s));
    const observers = ids.map(observe);
    const workers = pool.map(c => write(c, big));
    workers.push(write(writer, small));
    timer = setInterval(() => console.log(elapsed(), big, small, { gap, peak }), 15000);
    while (!error && elapsed() < span) {
      const disk = fs.statfsSync(dir);
      if (disk.bavail * disk.bsize < 6 * 1024 ** 3) throw Error('low space');
      for (const [i, n] of nodes.entries()) {
        if (n.exitCode == null && n.signalCode == null) {
          const status = fs.readFileSync('/proc/' + n.pid + '/status', 'utf8');
          peak[i] = Math.max(peak[i], Number(status.match(/VmHWM:\s+(\d+)/)?.[1] || 0));
        }
      }
      await wait(Math.min(200, span - elapsed()));
    }
    running = false;
    delay.disable();
    // A failed trial ends when a node dies. Do not report the rest of
    // the planned duration as time spent waiting for a confirmation.
    const measuredMs = Math.min(span, elapsed());
    gap = Math.max(gap, measuredMs - last);
    const result = { mode, writers, seconds, measuredMs, failure: error?.message, big, small, gap, last, peak, history, events, gaps,
      initial, lastStatus, links, pauses, clientLoopMaxMs: delay.max / 1e6 };
    if (frames.length) fs.writeFileSync('frames.json', JSON.stringify(frames), { flag: 'wx' });
    fs.writeFileSync('result.json', JSON.stringify(result, null, 2), { flag: 'wx' });
    const leaders = new Map();
    for (const [, , state] of history) {
      const [term, , id] = state.split('/');
      if (id) leaders.set(Number(term), id);
    }
    const electedIds = [...leaders.keys()].sort((a, b) => a - b).map(t => leaders.get(t));
    const changes = electedIds.filter((id, i) => i && id !== electedIds[i - 1]).length;
    console.log({ big, small, measuredMs, gap, peak, changes, clientLoopMaxMs: result.clientLoopMaxMs });
    if (error) throw error;
    assert(big.ok > 0 && small.ok > 0);
    await Promise.all(observers);
    if (catchup) {
      clearInterval(timer);
      let deadline;
      try {
        await Promise.race([Promise.all(workers), new Promise((_, reject) => {
          deadline = setTimeout(() => reject(Error('writers did not drain')), 60000);
        })]);
      } finally {
        clearTimeout(deadline);
      }
      await elected(ids, 150000);
      console.log({ slow, copies, replayed, commonMs: elapsed() });
      for (const query of ['CHECKSUM g.b id,b', 'CHECKSUM g.s id']) {
        const checks = await Promise.all(ids.map(i => command(i, query)));
        console.log(checks);
        const first = checks[0];
        assert(first.sum != null && first.rows > 0);
        assert(checks.every(c => c.ok && c.rows === first.rows && c.at === first.at && c.sum === first.sum));
      }
      // A later stall can exhaust the bounded grace period. A later
      // snapshot must never count as replay of the first one's tail.
      assert(copies.length > 0, 'the test did not trigger a snapshot');
      assert(replayed, 'the first snapshot had no usable log tail during the load');
    } else {
      await Promise.race([Promise.all(workers), wait(5000)]);
    }
  } finally {
    running = false;
    clearInterval(timer);
    clearInterval(sampling);
    for (const c of clients) c.destroy();
    for (const s of sockets) s.destroy();
    for (const s of servers) s.close();
    for (const n of nodes) n.kill('SIGKILL');
    await Promise.all(exits);
    for (const fd of logs) fs.closeSync(fd);
    fs.rmSync(dir, { recursive: true });
  }
}
run().catch(e => { console.error(e); process.exitCode = 1; });
