// node scripts/answer-rules-test.js BINARY FIRST_PORT [current|deadline|refusal]
// Two data nodes and a witness per rule. Only the peer links go through the
// relays. Clients can still ask a node after the other two have lost it.
// Needs compat/node_modules (mysql2). See docs/16-read-lease.md.
'use strict';
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path'), net = require('node:net');
const { once } = require('node:events');
const { createInterface } = require('node:readline');
const { setTimeout: wait } = require('node:timers/promises');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, first, only] = process.argv.slice(2);
const host = '127.0.0.1', base = Number(first);
const election = 500, limit = Math.max(3000, 10 * election);
const data = [0, 1], all = [0, 1, 2];
const point = 'SELECT v FROM f.t WHERE id = 1';
const range = 'SELECT v FROM f.t WHERE id BETWEEN 1 AND 2 ORDER BY id';
const sql = q => `SQL ${Buffer.byteLength(q)} main\n${q}`;

async function within(label, work, ms = limit + 1000) {
  let timer;
  try {
    return await Promise.race([work, new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(label + ' unanswered after ' + ms + ' ms')), ms);
    })]);
  } finally { clearTimeout(timer); }
}

async function until(label, check) {
  const end = performance.now() + 20000;
  do {
    const value = await check();
    if (value) return value;
    await wait(25);
  } while (performance.now() < end);
  throw new Error('never observed ' + label);
}

class Cluster {
  constructor(p) {
    this.p = p;
    this.dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-answers-'));
    this.servers = [];
    this.links = new Set();
    this.nodes = [];
    this.clients = new Set();
    this.cut = null;
    this.lag = null;
  }

  async start() {
    const p = this.p, via = (i, j) => p + 10 + i * 3 + j;
    for (const i of all) for (const j of all) if (i !== j) {
      const server = net.createServer(c => {
        if ([i, j].includes(this.cut)) return c.destroy();
        const u = net.connect(p + j, host);
        const link = { i, j, pause: () => c.pause(), resume: () => c.resume(), close: () => { this.links.delete(link); c.destroy(); u.destroy(); } };
        this.links.add(link);
        for (const s of [c, u]) s.on('error', link.close).on('close', link.close);
        // Keep bytes in order even when the delay is taken off.
        const pending = [];
        const drain = () => {
          while (pending.length && !u.destroyed) {
            const ms = pending[0].due - performance.now();
            if (ms > 0) return setTimeout(drain, Math.ceil(ms));
            const packet = pending.shift();
            u.write(packet.bytes);
            if (packet.slow && this.lag) this.lag.arrivals++;
          }
        };
        c.on('data', bytes => {
          if (this.freezeAt === j) {
            // Freeze just as a peer reply arrives. Let that reply wait in
            // the socket, but hold all later traffic until the links heal.
            this.freezeAt = null;
            this.nodes[j].kill('SIGSTOP');
            this.cut = j;
            for (const l of this.links) if (l.i === j || l.j === j) l.pause();
          }
          const now = performance.now();
          // Introduce the delay gradually so the first gap between
          // heartbeats is still well below the election timeout.
          const lag = this.lag?.to === j ? Math.min(this.lag.ms, now - this.lag.start) : 0;
          pending.push({ bytes, due: now + lag, slow: lag > election / 2 });
          if (pending.length === 1) drain();
        });
        u.pipe(c);
      });
      this.servers.push(server);
      await once(server.listen(via(i, j), host), 'listening');
    }
    for (const i of all) {
      const spec = all.map(j => `${j}=${j === 2 ? 'W' : 'D'}@${host}:${j === i ? p + j : via(i, j)}:${p + 3 + j}`).join(',');
      const args = ['serve', '--new-cluster', '--election-ms', election, '--id', i, '--dir', this.dir + '/' + i];
      if (i !== 2) args.push('--mysql', host + ':' + (p + 6 + i), '--http', host + ':' + (p + 8 + i));
      const log = fs.openSync(this.dir + '/' + i + '.log', 'w');
      const n = spawn(bin, args.map(String), { env: { PATH: process.env.PATH, NADB_CLUSTER: spec }, stdio: ['ignore', 'ignore', log] });
      fs.closeSync(log);
      this.nodes.push(n);
      n.on('exit', (code, sig) => { if (!this.closing) this.died(new Error(`node ${i} exited ${code ?? sig}`)); });
      n.on('error', this.died);
    }
    await until('all nodes listening', async () => {
      try { await Promise.all(all.map(i => this.status(i))); return true; }
      catch (e) { if (e.code !== 'ECONNREFUSED') throw e; }
    });
    return this.ready();
  }

  isolate(i) {
    this.cut = i;
    for (const l of this.links) if (l.i === i || l.j === i) l.close();
  }

  async close() {
    this.closing = true;
    for (const c of this.clients) c.destroy();
    for (const s of this.servers) s.close();
    for (const l of this.links) l.close();
    await Promise.all(this.nodes.map(async n => {
      if (n.pid && n.exitCode == null && !n.signalCode) {
        const done = once(n, 'exit');
        n.kill('SIGKILL');
        await done;
      }
    }));
    fs.rmSync(this.dir, { recursive: true, force: true });
  }

  // Native requests may be pipelined, with one line back for each.
  // Keep the same client open over a change of leader when requested.
  native(i) {
    const socket = net.connect(this.p + 3 + i, host);
    const lines = createInterface({ input: socket })[Symbol.asyncIterator]();
    this.clients.add(socket);
    socket.once('close', () => this.clients.delete(socket));
    const ask = async (text, count = 1, sent) => {
      socket.write(text, sent);
      const replies = [];
      for (let n = 1; n <= count; n++) {
        const line = await within(`client ${i} reply ${n}/${count} to ${text.trim().slice(0, 80)}`, lines.next());
        assert.ok(!line.done, 'client port closed without an answer');
        replies.push(JSON.parse(line.value));
      }
      return replies;
    };
    return { socket, ask };
  }

  async request(i, text) {
    const { socket, ask } = this.native(i);
    try { return (await ask(text))[0]; } finally { socket.destroy(); }
  }

  sql(i, q) { return this.request(i, sql(q)); }
  status(i) { return this.request(i, 'STATUS\n'); }
  console(i) {
    return fetch(`http://${host}:${this.p + 8 + i}/api/rows?table=f.t&limit=5`, { signal: AbortSignal.timeout(limit + 1000) })
      .then(r => r.json());
  }
  async connect(i, user = 'root', password = '') {
    const c = await mysql.createConnection({ host, port: this.p + 6 + i, user, password, connectTimeout: limit + 1000 });
    c.on('error', () => {}); // Queries report the error if an account change closes the connection.
    this.clients.add(c);
    // Cap every MySQL operation, including setup and recovery.
    return {
      query: q => within(q.split(' ', 1)[0], c.query(q)),
      prepare: q => within('prepare', c.prepare(q)),
      execute: q => within('execute', c.execute(q)),
    };
  }

  async ready() {
    const s = await until('a leader and a caught-up follower', async () => {
      const pair = await Promise.all(data.map(i => this.status(i)));
      const a = pair.find(x => x.proven), b = pair.find(x => x.role === 'follower');
      return a && b && a.term === b.term && a.applied >= a.commit && b.applied >= a.commit && a;
    });
    return s.node;
  }

  async replace(i, freeze) {
    assert.equal(await this.ready(), i);
    if (freeze) {
      this.freezeAt = i;
      await until('a peer reply in flight', () => this.cut === i);
    } else this.isolate(i);
    await until('the other data node leading', async () => (await this.status(1 - i)).proven);
    console.log(`${freeze ? 'frozen and cut' : 'cut'} ${i}, elected ${1 - i}`);
    return 1 - i;
  }

  async heal() {
    this.cut = null;
    for (const l of this.links) l.resume();
    return this.ready();
  }
}

function ok(r) {
  assert.equal(r.ok, true, JSON.stringify(r).slice(0, 300));
  return r;
}

async function setup(c, leader) {
  const a = await c.connect(leader);
  await a.query('CREATE DATABASE f');
  await a.query('CREATE TABLE f.t (id INT PRIMARY KEY, v INT)');
  await a.query('INSERT INTO f.t VALUES (1, 0), (2, 0)');
  return a;
}

// Every write sets both rows to the same increasing version. Wait for its
// acknowledgement before calling any reader, then check every result before
// starting another write. Thus each read has exactly one acceptable version.
async function current(c, leader) {
  // A refusal can also carry data. Change an empty restore's ID while the
  // old node is frozen. Even the detail of a locking read must be current.
  const load = async (i, name, step) => ok(await c.request(i, `LOAD 0 ${name} ${step}\n`));
  const locking = point + ' FOR UPDATE';
  await load(leader, 'first', 'begin');
  const { ask } = c.native(leader);
  assert.match((await ask(sql(locking)))[0].detail, /backup first/);
  const next = await c.replace(leader, true);
  await load(next, 'first', 'end');
  await load(next, 'second', 'begin');
  assert.match((await c.sql(next, locking)).detail, /backup second/);
  // Send only after the new name has been confirmed, and wake the
  // old leader only when this read has gone to its open socket.
  const [result] = await ask(sql(locking), 1, () => c.nodes[leader].kill('SIGCONT'));
  if (result.error === 'statement') assert.match(result.detail, /backup second/, `confirmed second but got ${result.detail}`);
  else assert.ok(['timeout', 'not_leader', 'connection_lost'].includes(result.error), JSON.stringify(result));
  await load(next, 'second', 'end');
  leader = await c.heal();

  const writer = await setup(c, leader);
  let version = 0, reads = 0;
  function check(label, values, n) {
    assert.deepEqual(values.map(Number), Array(n).fill(version), `${label} returned [${values}] after confirming ${version}`);
    reads++;
  }
  async function mysqlRead(conn, q, n, interrupted = false) {
    try {
      const [rows] = await (q === range ? conn.execute(q) : conn.query(q));
      check(q, rows.map(r => r.v), n);
    } catch (e) {
      if (!interrupted || !([1053, 1205, 2013, 4031].includes(e.errno) || e.code === 'PROTOCOL_CONNECTION_LOST')) throw e;
    }
  }
  async function otherPorts(i, interrupted = false) {
    await Promise.all([c.sql(i, range), c.console(i)].map(async (answer, j) => {
      const r = await answer;
      if (interrupted && ['not_leader', 'timeout', 'connection_lost'].includes(r.error)) return;
      check(j ? 'console' : 'client', ok(r).rows.map(row => row[j]), 2);
    }));
  }
  async function advance(write) {
    const v = version + 1;
    const r = await write('UPDATE f.t SET v = ' + v);
    assert.equal(r.affectedRows ?? r.affected, 2, JSON.stringify(r));
    version = v;
  }

  // Alternate native and MySQL writes. Ask both MySQL ports immediately,
  // including the one that has to route its reads through a follower.
  const clients = await Promise.all(data.map(i => c.connect(i)));
  for (let i = 0; i < 24; i++) {
    await advance(async q => i % 2 ? ok(await c.sql(leader, q)) : (await writer.query(q))[0]);
    await Promise.all([otherPorts(leader), ...clients.map((a, n) => (n + i) % 2 ? mysqlRead(a, range, 2) : mysqlRead(a, point, 1))]);
  }
  for (const freeze of [false, true]) {
    const old = leader;
    const [key, prepared, tx] = await Promise.all([c.connect(old), c.connect(old), c.connect(old)]);
    await mysqlRead(key, point, 1);
    await mysqlRead(prepared, range, 2);
    await tx.query('BEGIN'); // no snapshot read before the change
    leader = await c.replace(old, freeze);
    await advance(async q => ok(await c.sql(leader, q)));
    const waiting = [mysqlRead(key, point, 1, true), mysqlRead(prepared, range, 2, true),
      mysqlRead(tx, point, 1, true), otherPorts(old, true), otherPorts(leader)];
    if (freeze) c.nodes[old].kill('SIGCONT');
    await Promise.all(waiting);
    leader = await c.heal();
    const follower = 1 - leader, a = await c.connect(follower);
    await a.query('BEGIN');
    await mysqlRead(a, range, 2);
    await a.query('COMMIT');
    assert.equal((await c.console(follower)).error, 'not_leader');
    assert.equal((await c.sql(follower, point)).error, 'not_leader');
  }
  console.log(`checked ${reads} reads across ${version} confirmed versions`);

  // Exercise account changes with a disposable reader on both MySQL ports.
  const root = await c.connect(leader);
  await root.query("CREATE USER 'root'@'%' IDENTIFIED BY 'test-root'");
  const admin = await c.connect(leader, 'root', 'test-root');
  await admin.query("CREATE USER 'reader'@'%' IDENTIFIED BY 'test-one'");
  const grant = "GRANT SELECT ON f.t TO 'reader'@'%'";
  const revoke = "REVOKE SELECT ON f.t FROM 'reader'@'%'";
  await admin.query(grant);
  const readers = await Promise.all(data.map(i => c.connect(i, 'reader', 'test-one')));
  await Promise.all(readers.map(a => mysqlRead(a, point, 1)));
  await admin.query(revoke);
  await Promise.all(readers.map(a => assert.rejects(a.query(point), e => [1142, 1143].includes(e.errno))));
  await admin.query(grant);
  await Promise.all(readers.map(a => mysqlRead(a, point, 1)));
  const old = leader;
  leader = await c.replace(old, true);
  const newer = await c.connect(leader, 'root', 'test-root');
  await newer.query(revoke);
  const denied = readers.map(a => assert.rejects(a.query(point),
    e => [1142, 1143, 1053, 1205, 2013, 4031].includes(e.errno) || e.code === 'PROTOCOL_CONNECTION_LOST'));
  c.nodes[old].kill('SIGCONT');
  await Promise.all(denied);
  leader = await c.heal();
  const change = await c.connect(leader, 'root', 'test-root');
  for (const i of data) {
    const a = await c.connect(i, 'reader', 'test-one');
    await assert.rejects(a.query(point), e => [1142, 1143].includes(e.errno));
  }
  await change.query(grant);
  await change.query("ALTER USER 'reader'@'%' IDENTIFIED BY 'test-two'");
  for (const i of data) {
    await assert.rejects(c.connect(i, 'reader', 'test-one'), { errno: 1045 });
    await mysqlRead(await c.connect(i, 'reader', 'test-two'), point, 1);
  }
  console.log('checked grant, revoke across failover, re-grant and password change');
}

async function deadline(c, leader) {
  // One connection sends two requests without waiting in between. The
  // second depends on the first. Delay peer replies to keep the first in
  // flight, then send nothing at all until both answers have arrived.
  const a = await setup(c, leader);
  const { ask, socket } = c.native(leader);
  ok((await ask('STATUS\n'))[0]);
  c.lag = { to: leader, start: 0, ms: election / 3, arrivals: 0 };
  const [added, ignored] = await ask(sql('INSERT INTO f.t VALUES (3, 0)') +
    sql('INSERT IGNORE INTO f.t VALUES (3, 1)'), 2);
  assert.equal(ok(added).affected, 1);
  assert.equal(ok(ignored).affected, 0);
  socket.destroy();
  c.lag = null;
  console.log('one client got both replies without sending a third request');

  // A rewrite larger than one chunk. No subsequent statement, even STATUS,
  // until the only client has received the ALTER's own answer.
  for (let start = 4; start < 6004; start += 1000) {
    const values = Array.from({ length: 1000 }, (_, i) => `(${start + i},0)`);
    await a.query('INSERT INTO f.t VALUES ' + values.join(','));
  }
  await a.query('ALTER TABLE f.t ADD COLUMN n INT DEFAULT 7, FORCE');
  const [rows] = await a.query('SELECT COUNT(*) AS n FROM f.t WHERE n = 7');
  assert.equal(Number(rows[0].n), 6003);
  console.log('one client got the rewrite and all its rows');

  const clients = await Promise.all([leader, 1 - leader, leader].map(i => c.connect(i)));
  await a.query('BEGIN');
  await a.query(point + ' FOR UPDATE');
  await Promise.all(clients.map(async conn => {
    await conn.query('SET innodb_lock_wait_timeout = 1');
    await assert.rejects(within('row lock', conn.query('UPDATE f.t SET v = 1 WHERE id = 1'), 2200), { errno: 1205 });
  }));
  await a.query('ROLLBACK');

  // Replies arrive regularly, but too late to renew a lease or confirm
  // the current round. The node keeps leading. A timeout must neither be
  // issued immediately nor depend on some later request waking the node.
  c.lag = { to: leader, start: performance.now(), ms: election * 0.65, arrivals: 0 };
  await until('leader without a lease', async () => {
    const s = await c.status(leader);
    return c.lag.arrivals > 0 && s.role === 'peacekeeper' && !s.proven;
  });
  const started = performance.now();
  await Promise.all([c.sql(leader, point), c.sql(leader, range), c.console(leader)].map(async (answer, i) => {
    const r = await answer, ms = Math.round(performance.now() - started);
    assert.equal(r.error, 'timeout', JSON.stringify(r).slice(0, 200));
    assert.ok(ms >= limit - 10 && ms <= limit + 1000, `read ${i} timed out at ${ms} ms, expected ${limit}`);
  }));
  console.log('concurrent reads all reached their deadlines');

  // The same loss of timely replies, but this time the links recover
  // while the clients are waiting. Nothing was written in the meantime.
  const before = c.lag.arrivals;
  const waiting = [c.sql(leader, point + ' FOR UPDATE'), c.sql(leader, point), c.console(leader)];
  await until('more delayed replies', () => c.lag.arrivals >= before + 4);
  c.lag = null;
  for (const reply of await Promise.all(waiting)) assert.ok(ok(reply).rows.length);
  assert.equal(await c.ready(), leader);
  console.log('pending reads completed on recovery');

  // No quorum at all. A client may be redirected or told to try again,
  // but it cannot be left waiting or given a successful write. PREPARE
  // needs a parameter here so that its type depends on the current catalog.
  for (const i of [1 - leader, 2]) c.nodes[i].kill('SIGSTOP');
  await until('the lease expiring', async () => !(await c.status(leader)).proven);
  await Promise.all([a.query(point), clients[0].query('UPDATE f.t SET v = 2 WHERE id = 1'),
    clients[2].prepare('SELECT v FROM f.t WHERE id = ?')].map(p => assert.rejects(p,
    e => [1053, 1205, 2013, 4031].includes(e.errno) || e.code === 'PROTOCOL_CONNECTION_LOST')));
  for (const i of [1 - leader, 2]) c.nodes[i].kill('SIGCONT');
  await c.ready();
  console.log('read, write and prepare refused with no majority');
}

async function refusal(c, leader) {
  const a = await setup(c, leader);
  async function alive() {
    const states = await Promise.all(all.map(i => c.status(i)));
    for (const i of all) assert.equal(ok(states[i]).node, i);
  }
  for (const i of [1 - leader, 2]) {
    for (const command of ['PUT default item test', 'DEL instant item', 'BARRIER']) {
      const r = await c.request(i, command + '\n');
      assert.equal(r.error, 'not_leader', JSON.stringify(r));
    }
    assert.equal((await c.sql(i, 'UPDATE f.t SET v = 1')).error, 'not_leader');
    await alive();
  }
  await assert.rejects(a.query('INSERT INTO f.t VALUES (1, 3)'), { errno: 1062 });
  assert.equal((await a.query(point))[0][0].v, 0);
  await alive();

  // A request may also be refused after admission, on loss of leadership.
  c.isolate(leader);
  const replies = await Promise.all([c.request(leader, 'PUT instant item test\n'),
    c.sql(leader, 'UPDATE f.t SET v = 2 WHERE id = 1')]);
  for (const r of replies) assert.ok(['not_leader', 'indeterminate'].includes(r.error), JSON.stringify(r));
  await alive();
  await until('takeover', async () => (await c.status(1 - leader)).proven);
  leader = await c.heal();
  ok(await c.request(leader, 'BARRIER\n'));
  for (const i of data) {
    const conn = await c.connect(i);
    assert.equal((await conn.query(point))[0][0].v, 0);
  }
  await alive();
  console.log('all nodes responsive after refusals and a change of leader');
}

async function run(rule, p) {
  const start = performance.now(), c = new Cluster(p);
  const died = new Promise((_, reject) => { c.died = reject; });
  try {
    await within(rule.name, Promise.race([died, c.start().then(i => rule(c, i))]), 115000);
    console.log('ok', rule.name, Math.round(performance.now() - start), 'ms');
  } catch (e) {
    for (const i of all) {
      const log = c.dir + '/' + i + '.log';
      if (fs.existsSync(log)) console.error(fs.readFileSync(log, 'utf8').trim().split('\n').slice(-5).join('\n'));
    }
    throw e;
  } finally { await c.close(); }
}

(async () => {
  const rules = [current, deadline, refusal].filter(r => !only || r.name === only);
  assert.ok(bin && rules.length && Number.isInteger(base) && base >= 28000 && base + 60 < 65536);
  for (const [i, rule] of rules.entries()) await run(rule, base + 20 * i);
})().then(() => process.exit(0), e => { console.error('BAD', e); process.exit(1); });
