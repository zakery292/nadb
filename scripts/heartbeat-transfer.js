// node scripts/heartbeat-transfer.js NEW_BINARY [FIRST_PORT] [retry]
// Disposable, local, keyless cluster. Each directed peer link has a relay.
// Hold both copies of the UPDATE in flight. The opposite connections must
// carry real empty Appends. Kill the sender while its bytes are held.
'use strict';
const { strict: assert } = require('node:assert');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path'), net = require('node:net');
const mysql = require(require.resolve('mysql2/promise', { paths: [path.join(__dirname, '../compat')] }));
const [binary, first = '31900', mode = 'kill'] = process.argv.slice(2);
const retry = mode === 'retry';
assert(retry || mode === 'kill');
fs.accessSync(binary, fs.constants.X_OK);
const host = Object.values(os.networkInterfaces()).flat().find(x => x.internal && x.family === 'IPv4').address;
const ids = [0, 1, 2], port = Number(first);
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const nodes = [], servers = [], sockets = new Set();
const held = new Set(), beats = ids.map(() => new Set());
const via = (i, j) => i === j ? port + j : port + 9 + 3 * i + j;
let leader, armed = false, prefix, relayError, slow, pausedAt, reconnected;
let resent = 0;

async function relay(from, to) {
  const server = net.createServer(src => {
    const replacement = retry && from === leader && to === slow && held.has(to);
    if (replacement && !reconnected) reconnected = performance.now();
    const dst = net.createConnection(via(to, to), host);
    const close = () => { src.destroy(); dst.destroy(); };
    for (const s of [src, dst]) {
      sockets.add(s);
      s.setNoDelay(true);
      s.on('error', close);
      s.on('close', () => { sockets.delete(s); close(); });
    }
    const observe = fn => data => {
      try { fn(data); } catch (e) { relayError = e; close(); }
    };
    let head = Buffer.alloc(0), left = 0, size = 0, stopped = false;
    src.on('data', observe(data => {
      // Only the four-byte length is needed to identify the large frame.
      let off = 0;
      while (off < data.length) {
        if (!left) {
          const n = Math.min(4 - head.length, data.length - off);
          head = Buffer.concat([head, data.subarray(off, off + n)]);
          off += n;
          if (head.length < 4) break;
          size = left = head.readUInt32LE();
          head = Buffer.alloc(0);
        }
        const n = Math.min(left, data.length - off);
        off += n;
        left -= n;
        if (replacement && size > 40 << 20 && !left) resent++;
        if (armed && from === leader && (!retry || to === slow) && !held.has(to)
            && size > 40 << 20 && size - left >= 1 << 20) {
          assert(left > 30 << 20);
          held.add(to);
          pausedAt = performance.now();
          stopped = true;
          src.pause();
          break;
        }
      }
      if (!dst.write(data) && !stopped) src.pause();
    }));
    dst.on('drain', () => { if (!stopped) src.resume(); });
    let b = Buffer.alloc(0);
    dst.on('data', observe(data => {
      b = Buffer.concat([b, data]);
      while (b.length >= 4 && b.length >= 4 + b.readUInt32LE()) {
        assert.equal(b.readUInt32LE(), 61);
        assert.equal(b[4], 3);
        assert.equal(b.readUInt32LE(53), 0);
        if (armed && to === leader && held.has(from)) {
          assert.equal(b.readBigUInt64LE(13), prefix);
          assert(b.readBigUInt64LE(29) <= prefix && b.readBigUInt64LE(45) <= prefix);
          beats[from].add(b.readBigUInt64LE(57));
        }
        b = b.subarray(65);
      }
      src.write(data);
    }));
  });
  servers.push(server);
  server.listen(via(from, to), host);
  await once(server, 'listening');
}

async function command(i, text = 'STATUS') {
  const s = net.createConnection(port + 3 + i, host);
  s.setTimeout(2000, () => s.destroy(Error('node timeout')));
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

const text = n => Array.from({ length: 13107 }, (_, j) =>
  ((j * 997 + n * 13107) % 1679616).toString(36).padStart(4, '0')).join(' ');

async function run() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-peer-'));
  let writer;
  try {
    for (const i of ids) for (const j of ids) if (i !== j) await relay(i, j);
    for (const i of ids) {
      const cluster = ids.map(j => `${j}=D@${host}:${via(i, j)}:${port + 3 + j}`).join(',');
      const log = fs.openSync(path.join(dir, i + '.log'), 'a');
      nodes[i] = spawn(binary, ['serve', '--id', String(i), '--dir', path.join(dir, String(i)),
        '--mysql', `${host}:${port + 6 + i}`, '--cache-mb', '64', '--new-cluster'],
        { env: { ...process.env, NADB_CLUSTER: cluster }, stdio: ['ignore', log, log] });
      fs.closeSync(log);
    }
    leader = await elected(ids, 30000);
    const survivors = ids.filter(i => i !== leader);
    slow = survivors[0];
    writer = await mysql.createConnection({ host, port: port + 6 + leader, user: 'root' });
    writer.on('error', () => {});
    await writer.query('CREATE DATABASE ft');
    await writer.query('CREATE TABLE ft.b (id INT PRIMARY KEY,c INT,b TEXT,FULLTEXT f(b))');
    for (let i = 1; i <= 60; i += 2) {
      await writer.query(`INSERT INTO ft.b VALUES (${i},1,'${text(i)}'),(${i + 1},1,'${text(i + 1)}')`);
    }
    assert.equal(await elected(ids, 15000), leader);
    const check = 'CHECKSUM ft.b id,c,b';
    const before = await command(leader, check);
    assert(before.ok && before.rows === 60);
    const old = await command(leader);
    prefix = BigInt(old.applied);
    armed = true;
    let result;
    const write = writer.query(`UPDATE ft.b SET b='${text(82)}'`).then(() => result = 'confirmed', e => result = e.code);
    const deadline = performance.now() + 45000;
    const copies = retry ? 1 : 2;
    while (held.size !== copies && performance.now() < deadline && result === undefined) await wait(3);
    if (relayError) throw relayError;
    assert.equal(held.size, copies, 'expected partial frames');
    await wait(800);
    if (relayError) throw relayError;
    const mid = await Promise.all(ids.map(i => command(i)));
    if (retry) {
      // Hold just one copy. The other one can commit, but the stalled
      // follower can advance only after the sender reconnects and resends.
      assert.equal(BigInt(mid[slow].commit), prefix);
      assert(beats[slow].size > 1);
      assert(!reconnected);
      while (performance.now() < deadline && !resent && !relayError) await wait(20);
      if (relayError) throw relayError;
      assert(resent > 0, 'no complete retransmission on a new link');
      const elapsed = Math.round(reconnected - pausedAt);
      assert(elapsed > 1000 && elapsed < 5000, 'unexpected reconnect delay ' + elapsed);
      await write;
      assert.equal(result, 'confirmed');
      assert.equal(await elected(ids, 15000), leader);
      const checks = await Promise.all(ids.map(i => command(i, check)));
      assert(checks.every(x => x.ok && x.rows === 60 && x.sum === checks[0].sum && x.sum !== before.sum));
      console.log({ leader, slow, rounds: beats[slow].size, elapsed, resent });
      return;
    }
    assert(mid.every(n => n.leader === leader && n.term === old.term && BigInt(n.commit) === prefix));
    assert(survivors.every(i => beats[i].size > 1), 'missing independent heartbeat rounds');
    assert.equal(result, undefined);
    const at = performance.now();
    nodes[leader].kill('SIGKILL');
    const successor = await elected(survivors, 1500);
    const elapsed = Math.round(performance.now() - at);
    await write;
    assert.notEqual(result, 'confirmed');
    for (const i of survivors) {
      const actual = await command(i, check);
      assert(actual.ok && actual.rows === 60 && actual.sum === before.sum);
    }
    console.log({ leader, successor, rounds: survivors.map(i => beats[i].size), elapsed, result });
  } catch (e) {
    for (const i of ids) {
      const log = path.join(dir, i + '.log');
      if (fs.existsSync(log)) console.error(fs.readFileSync(log, 'utf8').slice(-900));
    }
    throw e;
  } finally {
    if (writer) writer.destroy();
    for (const s of servers) s.close();
    for (const s of sockets) s.destroy();
    await Promise.all(nodes.map(async p => {
      if (p.exitCode != null || p.signalCode != null) return;
      const exited = once(p, 'exit');
      p.kill('SIGTERM');
      await exited;
    }));
    fs.rmSync(dir, { recursive: true, force: true });
  }
}
run().catch(e => { console.error(e); process.exitCode = 1; });
