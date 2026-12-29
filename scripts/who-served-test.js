// Do @@nadb_node, @@nadb_term and @@nadb_applied tell the truth about the
// statement they stand in?
//   node scripts/who-served-test.js BINARY [PORT] [ROUNDS]
// Its own three nodes (two data, one witness) on this machine, their traffic
// through a proxy here, so a node can be cut off. Checked:
// - asked on either node's port: the Peacekeeper, its term and its applied
//   entry (compared with `nadb status`), as text and prepared;
// - in transactions: the moment the statement really read; NULL when rows of
//   two moments may stand in one answer;
// - NULL wherever it is not known: no table, a locking read, INSERT ... SELECT;
// - a Peacekeeper that is cut off or frozen while reads go on, on both ports:
//   no answer names it for what the next one confirmed, one node per term,
//   terms and entries never go back on a connection, and an entry names one value.
// Needs compat/node_modules (mysql2).
const { spawn, execFileSync } = require('child_process');
const fs = require('fs'), os = require('os'), path = require('path'), net = require('net');
const mysql = require('../compat/node_modules/mysql2/promise');
const fresh = require('./new-cluster');
const [bin, p0 = '23900', roundsArg = '3'] = process.argv.slice(2);
const P = +p0, ROUNDS = +roundsArg;
const peerPort = (i) => P + i, clientPort = (i) => P + 3 + i, mysqlPort = (i) => P + 6 + i, via = (from, to) => P + 10 + 3 * from + to;
const clusterOf = (me) => [0, 1, 2].map((i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${i === me ? peerPort(i) : via(me, i)}:${clientPort(i)}`).join(',');
const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-served-'));
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const within = (p, ms) => Promise.race([p, wait(ms).then(() => { throw Object.assign(new Error('no answer'), { code: 'TIMEOUT' }); })]);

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
const cutOff = (n, yes) => {
  for (const m of [0, 1, 2]) for (const [f, t] of m === n ? [] : [[m, n], [n, m]]) {
    blocked[f][t] = yes;
    if (yes) for (const [c, u] of open[f][t]) { c.destroy(); u.destroy(); }
  }
};
const nodes = [0, 1, 2].map((i) => spawn(bin, ['serve', ...fresh(bin), '--id', i, '--dir', `${dir}/${i}`, ...(i < 2 ? ['--mysql', `127.0.0.1:${mysqlPort(i)}`] : [])].map(String),
  { env: { ...process.env, NADB_CLUSTER: clusterOf(i) }, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] }));
// The Peacekeeper as node `n` (or any) says: { node, term, applied }.
const leader = (n) => {
  try {
    const lines = execFileSync(bin, ['status'], { env: { ...process.env, NADB_CLUSTER: clusterOf(-1) }, timeout: 4000 }).toString().split('\n');
    const head = lines.find((l) => /\bterm\b/.test(l) && /\bapplied\b/.test(l)).trim().split(/\s+/);
    const of = lines.filter((l) => l.includes('peacekeeper')).map((l) => l.trim().split(/\s+/)).find((l) => n == null || +l[0] === n);
    return of ? { node: +of[0], term: +of[head.indexOf('term')], applied: +of[head.indexOf('applied')] } : null;
  } catch { return null; }
};
const until = async (f, ms = 20000) => { for (const end = Date.now() + ms; Date.now() < end; await wait(100)) { const r = f(); if (r) return r; } return null; };
const connect = (n) => mysql.createConnection({ host: '127.0.0.1', port: mysqlPort(n), user: 'root', connectTimeout: 9000 });
const SERVED = '@@nadb_node AS node, @@nadb_term AS term, @@nadb_applied AS applied';
const READ = `SELECT v, ${SERVED} FROM f.t WHERE id = 1`;
const one = (c, q = READ) => c.query(q).then(([r]) => r[0]);
const nulls = (r) => r.node === null && r.term === null && r.applied === null;

(async () => {
  let bad = 0;
  const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };
  const j = JSON.stringify;
  let lead = await until(() => leader());
  if (!lead) throw new Error('no Peacekeeper');
  const setup = await connect(lead.node);
  for (const q of ['CREATE DATABASE f', 'CREATE TABLE f.t (id INT PRIMARY KEY, v INT, w INT, KEY (w))', 'INSERT INTO f.t VALUES (1, 0, 0), (2, 0, 0)', 'CREATE TABLE f.log (id INT PRIMARY KEY AUTO_INCREMENT, node BIGINT, term BIGINT, applied BIGINT)']) await setup.query(q);

  // (What a dropped temporary table leaves is swept in entries of its own, some
  // time after its connection is gone.)
  const quiet = async () => { for (let l = leader(), n = 0; n < 5;) { await wait(400); const m = leader(); n = m && l && m.applied === l.applied ? n + 1 : 0; l = m; } };
  // Nobody writes: a read says what `nadb status` says. (The sweep of a
  // temporary table may still add an entry of its own: then the read lies
  // between the status before it and the one after, both of one term.)
  const same = (r, l) => l && r.node === l.node && r.term === l.term && r.applied === l.applied;
  const between = (r, b, a) => b && a && b.node === a.node && b.term === a.term && r.node === b.node && r.term === b.term && r.applied >= b.applied && r.applied <= a.applied;
  for (const n of [0, 1]) {
    await quiet();
    const c = await connect(n), l = leader();
    const text = await one(c), prepared = (await c.execute(`SELECT v, ${SERVED} FROM f.t WHERE id = ?`, [1]))[0][0];
    const agg = await one(c, `SELECT COUNT(*) AS n, ${SERVED} FROM f.t`), sub = await one(c, `SELECT d.v, ${SERVED} FROM (SELECT v FROM f.t WHERE id = 1) d`);
    const la = leader();
    const where = n === l.node ? 'the Peacekeeper' : 'the other node (forwarded)';
    say(same(text, l) || between(text, l, la), `on the port of ${where}: ${j(text)}, status ${j(l)} then ${j(la)}`);
    say(same(prepared, l) || between(prepared, l, la), `... prepared: ${j(prepared)}`);
    say((same(agg, l) && same(sub, l)) || (between(agg, l, la) && between(sub, l, la)), `... with COUNT(*) and over a derived table: ${j([agg, sub])}`);
    const lb = leader();
    await setup.query('UPDATE f.t SET v = v + 1 WHERE id = 2');
    const after = await one(c);
    const lw = leader();
    say(lb && after.applied === lb.applied + 1 || (lb && between(after, { ...lb, applied: lb.applied + 1 }, lw)), `... after one more write: ${j(after)}, status ${j(lb)} then ${j(lw)}`);
    const none = await one(c, `SELECT ${SERVED}`);
    say(nulls(none), `... with no table: ${j(none)}`);
    const lock = await one(c, `${READ} FOR UPDATE`);
    say(nulls(lock), `... FOR UPDATE: ${j(lock)}`);
    await c.query('INSERT INTO f.log (node, term, applied) SELECT @@nadb_node, @@nadb_term, @@nadb_applied FROM f.t WHERE id = 1');
    const logged = await one(c, 'SELECT node, term, applied FROM f.log ORDER BY id DESC LIMIT 1');
    say(nulls(logged), `... INSERT ... SELECT: ${j(logged)}`);
    await c.query('CREATE TEMPORARY TABLE f.x (a INT)');
    await c.query('INSERT INTO f.x VALUES (1)');
    const tb = leader();
    const temp = await one(c, `SELECT a, ${SERVED} FROM f.x`);
    const now = leader();
    say(same(temp, now) || between(temp, tb, now) || nulls(temp), `... from a temporary table: ${j(temp)}, status ${j(tb)} then ${j(now)}`);
    await c.end();
  }


  // In transactions, on both ports.
  for (const n of [0, 1]) for (const level of ['REPEATABLE READ', 'READ COMMITTED', 'SERIALIZABLE']) {
    await quiet();
    const c = await connect(n), l = leader();
    await c.query(`SET SESSION TRANSACTION ISOLATION LEVEL ${level}`);
    await c.query('START TRANSACTION');
    const first = await one(c);
    if (level !== 'SERIALIZABLE') await setup.query('UPDATE f.t SET v = v + 1 WHERE id = 1');
    else await setup.query('UPDATE f.t SET v = v + 1 WHERE id = 2');
    const second = await one(c);
    const moved = second.applied === l.applied + 1, still = second.applied === l.applied;
    const right = level === 'REPEATABLE READ' ? still && second.v === first.v : level === 'READ COMMITTED' ? moved && second.v === first.v + 1 : moved || still;
    say(same(first, l) && right && second.node === l.node && second.term === l.term, `${level} on node ${n}: ${j(first)}, then another's write, ${j(second)}`);
    await setup.query('UPDATE f.t SET v = v + 1 WHERE id = 1');
    await c.query('UPDATE f.t SET w = w + 1 WHERE id = 1').catch(() => {});
    const own = await one(c).catch((e) => ({ error: e.errno }));
    const top = leader().applied;
    if (level === 'REPEATABLE READ') say(own.applied === null && own.node === l.node, `... after a write of its own over a newer row: ${j(own)}`);
    else if (level === 'READ COMMITTED') say(own.applied === top && own.node === l.node, `... after a write of its own: ${j(own)}`);
    else say(own.error || own.applied === top, `... after a write of its own: ${j(own)}`);
    await c.query('ROLLBACK').catch(() => {});
    await c.end();
  }

  // A Peacekeeper that is cut off, or frozen, while reads go on.
  let value = (await one(setup)).v;
  setup.end().catch(() => {});
  const nodeOf = new Map(), valueOf = new Map(), wrong = [];
  let answers = 0, late = 0, errors = 0, unknown = 0;
  for (const how of ['cut', 'freeze']) for (let round = 1; round <= ROUNDS; round++) {
    lead = await until(() => { const l = leader(); return l && l.node < 2 ? l : null; });
    const old = lead.node, other = 1 - old;
    await wait(500);
    // [term, first value] of what the new Peacekeeper confirmed.
    let confirmed = null, on = true, seen = [0, 0];
    const judge = (n, r, before, last) => {
      answers++;
      if (r.node === null || r.term === null || r.applied === null) { unknown++; return; }
      if (before && (r.v < before.value || r.term < before.term || r.node === old)) wrong.push(`${how} ${round}: port ${n} ${j(r)} after ${j(before)}`);
      if (nodeOf.has(r.term) && nodeOf.get(r.term) !== r.node) wrong.push(`term ${r.term}: nodes ${nodeOf.get(r.term)} and ${r.node}`);
      if (valueOf.has(r.applied) && valueOf.get(r.applied) !== r.v) wrong.push(`entry ${r.applied}: values ${valueOf.get(r.applied)} and ${r.v}`);
      if (r.term < last.term || r.applied < last.applied) wrong.push(`port ${n}: ${j(last)}, then ${j(r)}`);
      nodeOf.set(r.term, r.node); valueOf.set(r.applied, r.v);
      if (before) seen[n]++;
    };
    const reader = async (n) => {
      let c = null, last = { term: 0, applied: 0 };
      while (on) {
        const before = confirmed;
        try {
          c = c || await within(connect(n), 3000);
          const r = await within(one(c), 6000);
          judge(n, r, before, last);
          if (r.applied !== null) last = r;
        } catch (e) { errors++; if (c) c.destroy(); c = null; }
        await wait(5);
      }
      if (c) c.destroy();
    };
    // Connections to the old one that stand idle until the new one confirmed.
    const idle = await Promise.all([0, 0, 0].map(() => connect(old)));
    for (const c of idle) await one(c);
    // (Several on each: some wait inside the node while it stands.)
    const readers = [0, 0, 0, 1, 1, 1].map(reader);
    await wait(300);
    if (how === 'freeze') nodes[old].kill('SIGSTOP');
    cutOff(old, true);
    const w = await until(() => null, 1500) || await within(connect(other), 9000);
    for (let i = 0; i < 100 && !confirmed; i++) {
      try {
        const [r] = await within(w.query('UPDATE f.t SET v = ? WHERE id = 1', [value + 1]), 3000);
        if (r.affectedRows === 1) { value++; const at = await one(w); confirmed = { value, term: at.term }; if (at.node !== other || at.v !== value) wrong.push(`the new Peacekeeper: ${j(at)}`); }
      } catch { await wait(100); }
    }
    // Asked after the write was confirmed: of a frozen one while it stands (the
    // statements wait in its sockets), then it goes on.
    const asked = idle.map((c) => within(one(c), 6000).then((r) => { late++; judge(old, r, confirmed, { term: 0, applied: 0 }); }, () => { errors++; }));
    await wait(100);
    if (how === 'freeze') nodes[old].kill('SIGCONT');
    await Promise.all(asked);
    for (const c of idle) c.destroy();
    await wait(1500);
    cutOff(old, false);
    // (Its port forwards again once it follows.)
    await until(() => null, 2500);
    on = false;
    await Promise.all(readers);
    w.destroy();
    if (!confirmed) say(false, `${how} ${round}: node ${other} confirmed no write`);
    else console.log(`      ${how} ${round}: node ${old} (term ${lead.term}) -> ${other} (term ${confirmed.term}); answers after its write: ${seen[old]} on the old one's port, ${seen[other]} on the new one's`);
    if (confirmed && !(seen[0] && seen[1])) say(false, `${how} ${round}: no answer after the write on one of the ports`);
  }
  for (const x of wrong.slice(0, 20)) console.log('      ', x);
  say(!wrong.length, `${answers} reads around ${2 * ROUNDS} changes of Peacekeeper: ${wrong.length} say something untrue, ${unknown} NULL, ${errors} errors; ${late} of ${6 * ROUNDS} asked on the old one's kept connections were answered`);
  return bad;
})().catch((e) => { console.error(e); return 1; }).then((bad) => {
  for (const n of nodes) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
  for (const s of servers) s.close();
  setTimeout(() => { if (!bad) fs.rmSync(dir, { recursive: true, force: true }); else console.log(`logs: ${dir}`); process.exit(bad ? 1 : 0); }, 300);
});
