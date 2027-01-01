// A three-node kill during publication, and a mixed version run.
// node scripts/large-entry-test.js NEW_BINARY OLD_BINARY [FIRST_PORT]
// Needs mysql2 from compat. All databases are disposable and local.
'use strict';
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path'), net = require('node:net');
const mysql = require(require.resolve('mysql2/promise', { paths: [path.join(__dirname, '../compat')] }));
const [binary, previous, first = '31840'] = process.argv.slice(2);
assert(binary && previous, 'supply the new and previous binaries');
for (const bin of [binary, previous]) fs.accessSync(bin, fs.constants.X_OK);
const host = Object.values(os.networkInterfaces()).flat().find(x => x.internal && x.family === 'IPv4').address;
const ids = [0, 1, 2], port = +first;
const cluster = ids.map(i => `${i}=D@${host}:${port + i}:${port + 3 + i}`).join(',');
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));

function request(i, line) {
  const s = net.createConnection(port + 3 + i, host);
  s.setTimeout(15000, () => s.destroy(new Error('node timeout')));
  s.write(line + '\n');
  return s;
}

async function command(i, line = 'STATUS') {
  const s = request(i, line);
  let text = '';
  for await (const piece of s) {
    text += piece;
    if (text.includes('\n')) return JSON.parse(text.split('\n')[0]);
  }
  throw Error('short answer');
}

async function ready() {
  const until = Date.now() + 60000;
  let last;
  while (Date.now() < until) {
    try {
      last = await Promise.all(ids.map(i => command(i)));
      const { leader, applied } = last[0];
      if (leader != null && applied > 0 && last.every(n => n.leader === leader && n.applied === applied && n.commit === applied)) return { leader: +leader, applied };
    } catch (e) {
      if (e.code !== 'ECONNREFUSED' && e.code !== 'ECONNRESET') throw e;
    }
    await wait(50);
  }
  throw Error('no common published index ' + JSON.stringify(last));
}

// CHECKSUM reads the published version. SNAPSHOT is also limited by the
// durable commit this node has heard about, which can lag even a local
// flush. Wait for the header index, never for a particular row count.
async function snapshotAt(i, index) {
  const until = Date.now() + 15000;
  for (;;) {
    const copy = await snapshot(i, true);
    if (copy && copy.at === BigInt(index)) return copy;
    if (copy && copy.at > index) throw Error(`node ${i} snapshot passed ${index}, now at ${copy.at}`);
    if (Date.now() >= until) throw Error(`node ${i} snapshot at ${copy?.at ?? 'none'}, expected ${index}`);
    await wait(50);
  }
}

async function snapshot(i, waiting = false) {
  const s = request(i, 'SNAPSHOT');
  let b = Buffer.alloc(0), rows = 0, at;
  for await (const piece of s) {
    b = Buffer.concat([b, piece]);
    while (b.length >= 4 && b.length >= 4 + b.readUInt32LE()) {
      const end = 4 + b.readUInt32LE(), page = b.subarray(4, end);
      b = b.subarray(end);
      if (page[0] === 4) at = page.readBigUInt64LE(5);
      else if (page[0] === 1) rows += page.readUInt32LE(1);
      else if (page[0] === 2) {
        assert.equal(BigInt(rows), page.readBigUInt64LE(1));
        return { at, rows, sum: page.readBigUInt64LE(9) };
      } else if (waiting && page[0] === 3 && page.toString('utf8', 1) === 'nothing durable to send yet') {
        return null;
      } else throw Error('snapshot refused');
    }
  }
  throw Error('short snapshot');
}

function stop(p, signal = 'SIGTERM') {
  if (!p || p.exitCode !== null || p.signalCode !== null) return Promise.resolve();
  return new Promise(resolve => { p.once('exit', resolve); p.kill(signal); });
}

const text = n => Array.from({ length: 13107 }, (_, j) =>
  ((j * 997 + n * 13107) % 1679616).toString(36).padStart(4, '0')).join(' ');
const insert = 'INSERT INTO ft.b VALUES ' + Array.from({ length: 60 }, (_, i) =>
  `(${i + 1},1,'${text(i + 1)}')`).join(',');

const stateNeverSeen = Symbol('state never seen');

async function run(level, victimRole) {
  for (let attempt = 1; attempt <= 5; attempt++) {
    // Only an explicit miss can repeat. Every exception ends the test.
    if (await runOnce(level, victimRole, attempt) !== stateNeverSeen) return;
  }
  assert.fail(`${level} ${victimRole} state never seen in 5 attempts`);
}

async function runOnce(level, victimRole, attempt) {
  const mixed = victimRole === 'mixed';
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-publication-'));
  const nodes = [];
  const start = (i, reopen = false) => {
    const log = fs.openSync(path.join(dir, i + '.log'), 'a');
    nodes[i] = spawn(mixed && i === 2 ? previous : binary, [
      'serve', '--id', String(i), '--dir', path.join(dir, String(i)), '--mysql', `${host}:${port + 6 + i}`,
      '--cache-mb', '64', '--durability', level, ...(reopen ? [] : ['--new-cluster']),
    ], { env: { ...process.env, NADB_CLUSTER: cluster }, stdio: ['ignore', log, log] });
    fs.closeSync(log);
  };
  let writer, reader, rival;
  try {
    for (const i of ids) start(i);
    const { leader } = await ready();
    writer = await mysql.createConnection({ host, user: 'root', port: port + 6 + leader });
    writer.on('error', () => {}); // The leader kill closes its socket.
    await writer.query('CREATE DATABASE ft');
    await writer.query('CREATE TABLE ft.b (id INT PRIMARY KEY, c INT, b TEXT' + (mixed ? '' : ', FULLTEXT f(b)') + ')');
    const { applied } = await ready();
    const victim = ['leader', 'race'].includes(victimRole) ? leader : (leader + 1) % 3;
    if (victimRole === 'race') {
      reader = await mysql.createConnection({ host, user: 'root', port: port + 6 + leader });
      rival = await mysql.createConnection({ host, user: 'root', port: port + 6 + leader });
    }
    const before = await snapshotAt(victim, applied);
    let result, missed;
    const write = writer.query(insert).then(([r]) => result = r.affectedRows, e => result = e.code);
    if (!mixed) {
      // There is just one write after the DDL. Flush and publication
      // race. Once this entry is public, waiting for a later one would
      // exercise the wrong kill point.
      const target = applied + 1;
      const until = Date.now() + 15000;
      const seen = [];
      for (;;) {
        const n = await command(victim);
        const state = [n.commit, n.applied, n.flushed].join('/');
        if (state !== seen.at(-1)) seen.push(state);
        if (n.commit === target && n.applied === applied && n.flushed >= target) break;
        if (n.leader === leader && n.commit === target && n.applied === target && Date.now() < until) {
          missed = `entry ${target} on node ${victim}, commit/applied/flushed ${seen.join(' -> ')}`;
          break;
        }
        assert(n.applied < target && Date.now() < until,
          `missed the flushed private entry ${target} on node ${victim}, commit/applied/flushed ${seen.join(' -> ')}`);
        await wait(3);
      }
    }
    if (!mixed && !missed) {
      const [mid, count] = await Promise.all([snapshot(victim), command(victim, 'COUNT ft.b')]);
      assert.deepEqual(mid, before);
      assert.equal(count.rows, 0);
      const n = await command(victim);
      assert(n.applied < n.commit, 'publication completed before the probe');
      if (victimRole === 'race') {
        // A fresh read and a writer of one of the same rows must see the
        // complete committed batch, even if the lease is renewed meanwhile.
        assert.equal(result, undefined);
        const [read, update] = await Promise.all([
          reader.query('SELECT COUNT(*) AS n FROM ft.b'),
          rival.query('UPDATE ft.b SET c=c+1 WHERE id=1'),
        ]);
        assert.equal(Number(read[0][0].n), 60);
        assert.equal(update[0].affectedRows, 1);
        const [rows] = await reader.query('SELECT c FROM ft.b WHERE id=1');
        assert.equal(Number(rows[0].c), 2);
      } else {
        if (victimRole === 'leader') assert.equal(result, undefined);
        await stop(nodes[victim], 'SIGKILL');
        start(victim, true);
      }
    }
    await write;
    // A missed attempt did not kill anyone. Require a successful write
    // and check every copy before discarding the cluster and starting over.
    if (missed || victimRole !== 'leader') assert.equal(result, 60);
    else assert.notEqual(result, 60);
    const { applied: at } = await ready();
    const checks = await Promise.all(ids.map(i => command(i, 'CHECKSUM ft.b id,c,b')));
    assert(checks.every(x => x.ok && x.rows === 60 && x.sum != null && x.sum === checks[0].sum));
    for (const check of checks) assert.equal(check.at, at);
    const copies = await Promise.all(ids.map(i => snapshotAt(i, at)));
    assert.deepEqual(copies[0], copies[1]);
    assert.deepEqual(copies[0], copies[2]);
    assert(copies[0].rows >= (mixed ? 60 : 786000));
    if (missed) {
      console.warn(`${level} ${victimRole} attempt ${attempt} state never seen, ${missed}`);
      return stateNeverSeen;
    }
    console.log(level, victimRole, result, checks[0].sum, copies[0]);
  } catch (e) {
    for (const i of ids) console.error(fs.readFileSync(path.join(dir, i + '.log'), 'utf8').slice(-1200));
    throw e;
  } finally {
    for (const c of [writer, reader, rival]) if (c) c.destroy();
    await Promise.all(nodes.map(p => stop(p)));
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

(async () => {
  for (const level of ['default', 'instant']) {
    for (const role of ['follower', 'leader', 'race']) await run(level, role);
  }
  await run('default', 'mixed');
})().catch(e => { console.error(e); process.exitCode = 1; });
