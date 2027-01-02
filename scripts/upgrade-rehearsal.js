// The upgrade of a cluster in use, and the way back, before it is done where it counts.
//   node scripts/upgrade-rehearsal.js NEW_BINARY OLD_BINARY [PORT]
// Its own three nodes on this machine (0, 1 data; 2 witness), filled by the
// OLD version with rows of long values, clients writing and reading all the
// time. Order of an operator: the witness, the node that follows, the leader.
// In turn, each told with how long writes stood still:
//   1  OLD alone, for the figures to compare with
//   2  halfway up (witness and follower NEW) and back to OLD
//   3  halfway up again; mixed versions in use, kill -9 of the OLD leader and
//      of the NEW one
//   4  all NEW; until the short rows beside the old table files are made
//   5  all back to OLD, the last one after a kill -9 of NEW
//   6  all NEW again, and the end: each data node alone has every row
// Counted: each write goes in once under a number of its own and is never
// sent again. Confirmed: it is there once. No answer: once or not at all.
// Env: MB (data, default 2000), ALONE (seconds of 1 and 5, default 60), MIXED (seconds of 3, default 600), FILES
// (most seconds to wait in 4, default 1200), CACHE (MB, default 384),
// DATA (folder, default the temporary one), WRAP (words before each node,
// such as a systemd-run with limits). Needs compat/node_modules (mysql2).
const { spawn, spawnSync } = require('child_process');
const fs = require('fs'), os = require('os'), path = require('path'), net = require('net'), crypto = require('crypto');
const fresh = require('./new-cluster');
const mysql = require('../compat/node_modules/mysql2/promise');
const [NEW, OLD, p0 = '18900'] = process.argv.slice(2).map((a, i) => (i < 2 ? path.resolve(a) : a));
const env = (k, d) => +(process.env[k] || d);
const MB = env('MB', 2000), MIXED = env('MIXED', 600), FILES = env('FILES', 1200), ALONE = env('ALONE', 60), P = +p0;
const dir = fs.mkdtempSync(path.join(process.env.DATA || os.tmpdir(), 'nadb-rehearsal-'));
const wrap = (process.env.WRAP || '').split(' ').filter(Boolean);
const cluster = [0, 1, 2].map((i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${P + i}:${P + 3 + i}`).join(',');
const wait = (ms) => new Promise((r) => setTimeout(r, ms)), rnd = (n) => Math.floor(Math.random() * n);
const T0 = Date.now(), at = () => `${String(Math.round((Date.now() - T0) / 1000)).padStart(5)} s `;
let bad = 0;
const note = (...a) => console.log(at(), '     ', ...a);
const say = (ok, what) => { if (!ok) bad++; console.log(at(), ok ? 'ok   ' : 'BAD  ', what); };

// ---------- the nodes ----------
// (Read once, before any client runs: it reads the whole program.)
const first = new Map([NEW, OLD].map((b) => [b, fresh(b)]));
const nodes = [], isNew = [];
const log = (i) => `${dir}/${i}.log`;
function start(i, bin) {
  const args = [...wrap, bin, 'serve', ...first.get(bin), '--id', i, '--dir', `${dir}/${i}`, '--cache-mb', env('CACHE', 384), ...(i < 2 ? ['--mysql', `127.0.0.1:${P + 6 + i}`] : [])].map(String);
  nodes[i] = spawn(args[0], args.slice(1), { env: { ...process.env, NADB_CLUSTER: cluster }, stdio: ['ignore', 'ignore', fs.openSync(log(i), 'a')] });
  isNew[i] = bin === NEW;
}
async function stop(i, signal = 'SIGTERM') {
  const n = nodes[i];
  if (n.exitCode == null && n.signalCode == null) { n.kill(signal); await new Promise((r) => n.once('exit', r)); }
}
const ask = (i, line) => new Promise((done) => {
  let b = '';
  const s = net.connect(P + 3 + i, '127.0.0.1', () => s.write(line + '\n'));
  s.setTimeout(3000, () => s.destroy()); s.on('error', () => {}); s.on('close', () => { try { done(JSON.parse(b)); } catch { done(null); } });
  s.on('data', (d) => { b += d; if (b.includes('\n')) s.destroy(); });
});
const all = () => Promise.all([0, 1, 2].map((i) => ask(i, 'STATUS')));
async function leader(ms = 60000) {
  for (const end = Date.now() + ms; Date.now() < end; await wait(100)) {
    const l = (await all()).findIndex((s) => s && s.role === 'peacekeeper');
    if (l >= 0) return l;
  }
  throw new Error('nobody leads');
}
// As `nadb upgrade` waits: all three answer, one leads, each data node has
// what is confirmed, and each votes.
async function settled(ms = 180000) {
  const from = Date.now();
  for (let good = 0; Date.now() - from < ms; await wait(250)) {
    const s = await all(), l = s.find((x) => x && x.role === 'peacekeeper');
    good = l && s.every(Boolean) && s.slice(0, 2).every((x) => x.applied >= l.commit - 200) && s.every((x) => !x.votes_in_ms) ? good + 1 : 0;
    if (good === 4) return Date.now() - from - 750;
  }
  say(false, `after ${ms / 1000} s the nodes have not caught up: ${JSON.stringify((await all()).map((s) => s && [s.role, s.applied, s.commit, s.votes_in_ms]))}`);
}
const store = (i) => fs.readdirSync(`${dir}/${i}/store`).map((f) => { try { return [f, fs.statSync(`${dir}/${i}/store/${f}`).size]; } catch { return [f, 0]; } });
const size = (i, end) => store(i).filter(([f]) => f.endsWith(end)).reduce((a, [, n]) => [a[0] + 1, a[1] + n], [0, 0]);
const mb = (n) => `${(n / 1048576).toFixed(0)} MB`;

// ---------- the load ----------
const LENGTHS = [200, 3000, 40000, 120000, 400], MEAN = LENGTHS.reduce((a, b) => a + b) / LENGTHS.length * 0.76;
const N = Math.round(MB * 1e6 / MEAN), HOT = 500;
const body = (i, v) => crypto.createHash('shake256', { outputLength: Math.ceil(LENGTHS[i % 5] * 3 / 4) }).update(`${i}/${v}`).digest('base64').slice(0, LENGTHS[i % 5]);
const WRITERS = 4;
const sent = Array(HOT).fill(0), acked = Array(HOT).fill(0);
const events = Array.from({ length: WRITERS }, () => ({ n: 0, yes: new Set(), maybe: new Set(), refused: new Set() }));
let on = true, paused = false, inHand = 0, phase = null;
let late = 0;
const wrongs = [], errors = new Map();
const wrong = (w) => { if (wrongs.length < 20) wrongs.push(w); };
const begin = (name) => { const was = phase; phase = { name, from: Date.now(), lat: {}, last: Date.now(), gap: 0, errs: 0, slow: [] }; return was; };
const count = (e) => { const s = String(e.message).replace(/\d+/g, '#').slice(0, 110); errors.set(s, (errors.get(s) || 0) + 1); phase.errs++; };
function confirmed() { const now = Date.now(); phase.gap = Math.max(phase.gap, now - phase.last); phase.last = now; }
function done(what) {
  const p = phase;
  p.gap = Math.max(p.gap, Date.now() - p.last);
  const f = Object.entries(p.lat).map(([k, a]) => { a.sort((x, y) => x - y); return `${k} ${a.length} (${a[a.length >> 1]}/${a[Math.floor(a.length * 0.99)]}/${a[a.length - 1]})`; });
  note(`${what}: ${((Date.now() - p.from) / 1000).toFixed(0)} s, writes stood still ${p.gap} ms at most, ${p.errs} errors at clients. Count (middle/99 %/longest ms): ${f.join(', ')}`);
  p.slow.slice(0, 6).forEach((s) => note(`  slow: ${s}`));
}
const LIMIT = 40000; // no statement may take so long: the client gives up
async function client(k, turn) {
  let at = k % 2, c = null;
  while (on) {
    if (paused) { await wait(50); continue; }
    inHand++;
    try {
      c ??= await mysql.createConnection({ host: '127.0.0.1', port: P + 6 + at, user: 'root', connectTimeout: 3000 });
      await turn(async (kind, sql, args) => {
        const from = Date.now();
        try { return (await c.query({ sql, timeout: LIMIT }, args))[0]; } finally {
          const ms = Date.now() - from;
          (phase.lat[kind] ??= []).push(ms);
          if (ms > 5000) phase.slow.push(`${kind} ${ms} ms on node ${at} (${new Date(from).toISOString().slice(11, 19)} UTC)`);
          if (ms >= LIMIT) late++;
        }
      });
    } catch (e) { count(e); if (c) c.destroy(); c = null; at ^= 1; await wait(100); } finally { inHand--; }
    await wait(5);
  }
  if (c) c.destroy();
}
// An error that says that nothing was done; anything else may have run.
const refused = (e) => /not run|nothing was|not_leader|ECONNREFUSED|nearly full/i.test(e.message);
const writer = (w) => async (q) => {
  const e = events[w], n = ++e.n, i = rnd(HOT / WRITERS) * WRITERS + w;
  let asked = false;
  try {
    if (n % 3 === 0) {
      asked = true; await q('row', 'INSERT INTO r.events (w, n) VALUES (?, ?)', [w, n]);
      await q('add', 'UPDATE r.sums SET v = v + 1 WHERE w = ?', [w]).then(() => e.adds = (e.adds || 0) + 1, (x) => { e.maybeAdds = (e.maybeAdds || 0) + 1; throw x; });
    } else if (n % 3 === 1) {
      await q('begin', 'BEGIN'); await q('row in tx', 'INSERT INTO r.events (w, n) VALUES (?, ?)', [w, n]);
      await q('add in tx', 'UPDATE r.pairs SET v = v + 1 WHERE w = ?', [w]);
      asked = true; await q('commit', 'COMMIT'); e.pairs = (e.pairs || 0) + 1;
    } else {
      asked = true; await q('row', 'INSERT INTO r.events (w, n) VALUES (?, ?)', [w, n]);
      const v = ++sent[i];
      await q('long value', 'UPDATE r.t SET v = ?, body = ? WHERE id = ?', [v, body(i, v), i]); acked[i] = v;
    }
    e.yes.add(n); confirmed();
  } catch (x) {
    if (n % 3 === 1 && asked) e.maybePairs = (e.maybePairs || 0) + 1;
    (asked && !refused(x) ? e.maybe : e.refused).add(n);
    throw x;
  }
};
const check = (i, v, text, low, how) => {
  if (v < low || v > sent[i]) wrong(`${how}: row ${i} has version ${v}, confirmed before the question ${low}, sent ${sent[i]}`);
  if (text !== undefined && text !== body(i, v)) wrong(`${how}: row ${i} has not the text of its version ${v}`);
};
const readers = [
  async (q) => { const low = acked.slice(), g = rnd(40), x = await q('list', 'SELECT id, v, at FROM r.t WHERE g = ? ORDER BY id DESC LIMIT 200', [g]); x.forEach((r) => r.id < HOT && check(r.id, r.v, undefined, low[r.id], 'list')); },
  async (q) => { const low = acked.reduce((a, b) => a + b), [x] = await q('sum', 'SELECT COUNT(*) n, SUM(v) s FROM r.t WHERE id < ?', [HOT]); if (x.n !== HOT || +x.s < low) wrong(`sum: ${x.n} rows, ${x.s} of at least ${low}`); },
  async (q) => { const i = rnd(HOT), low = acked[i], [x] = await q('whole row', 'SELECT id, v, body FROM r.t WHERE id = ?', [i]); check(i, x.v, x.body, low, 'whole row'); },
  async (q) => { const i = HOT + rnd(N - HOT), [x] = await q('old row', 'SELECT id, v, body FROM r.t WHERE id = ?', [i]); if (x.v !== 0 || x.body !== body(i, 0)) wrong(`old row ${i}`); },
];

// ---------- the steps ----------
async function swap(i, bin, signal) {
  const was = (await leader()) === i, from = Date.now();
  begin(''); await stop(i, signal); const down = Date.now(); start(i, bin);
  const ready = await settled();
  done(`node ${i}${i === 2 ? ' (witness)' : was ? ' (led)' : ''} ${signal === 'SIGKILL' ? 'killed, then' : 'to'} ${bin === NEW ? 'NEW' : 'OLD'}: stopped in ${down - from} ms, caught up and votes after ${ready} ms more`);
  begin('');
}
const order = async () => { const l = await leader(); return [2, l === 0 ? 1 : 0, l === 0 ? 0 : 1]; };
const companions = async (i) => {
  const [n, b] = size(i, '.slim.apart'), [f, t] = size(i, '.sst'), s = ((await ask(i, 'STATUS')) || {}).steps || [];
  const step = s.find((x) => x.name === 'rows without long values');
  return { text: `node ${i}: ${n} of ${f} table files, ${mb(b)} beside ${mb(t)}${step ? `, ${step.files} of ${step.of_files} old files done` : ''}`, over: n >= f || (step && step.over) };
};
async function same() {
  // All that runs has its answer first.
  paused = true;
  for (let i = 0; inHand && i < 900; i++) await wait(50);
  await settled();
  for (const alone of [0, 1]) {
    await stop(alone ^ 1);
    // (A read may be told to ask again, as while a leader is elected.)
    let c, last;
    const query = async (sql, args) => {
      for (const end = Date.now() + 90000; Date.now() < end; await wait(300)) {
        try {
          c ??= await mysql.createConnection({ host: '127.0.0.1', port: P + 6 + alone, user: 'root', connectTimeout: 3000 });
          return await c.query(sql, args);
        } catch (e) { last = e.message; if (c) c.destroy(); c = null; }
      }
      throw new Error(`node ${alone} alone does not answer: ${last}`);
    };
    const before = wrongs.length;
    const [ids] = await query('SELECT id, v FROM r.t ORDER BY id'); // (without the long column)
    let n = 0;
    for (let from = 0; from < N; from += 250) {
      const [x] = await query('SELECT id, v, body FROM r.t WHERE id >= ? ORDER BY id LIMIT 250', [from]);
      for (const r of x) {
        if (ids[n]?.id !== r.id || ids[n].v !== r.v || r.id !== n) wrong(`node ${alone}: row ${r.id} differs with and without its text`);
        n++;
        if (r.id < HOT) check(r.id, r.v, r.body, acked[r.id], `node ${alone}`); else if (r.v !== 0 || r.body !== body(r.id, 0)) wrong(`node ${alone}: old row ${r.id}`);
      }
    }
    if (n !== N) wrong(`node ${alone}: ${n} of ${N} rows`);
    // (In parts: after an hour all of them are more than a small node holds for one answer.)
    const got = events.map(() => new Map()), PART = 20000, [[most]] = await query('SELECT MAX(n) n FROM r.events');
    for (let from = 0; from <= (most.n || 0); from += PART) {
      const [rows] = await query('SELECT w, n, COUNT(*) c FROM r.events WHERE n >= ? AND n < ? GROUP BY w, n', [from, from + PART]);
      rows.forEach((r) => got[r.w].set(r.n, r.c));
    }
    let yes = 0, maybe = 0, maybeIn = 0;
    events.forEach((e, w) => {
      for (const k of e.yes) { yes++; if (got[w].get(k) !== 1) wrong(`node ${alone}: confirmed ${w}/${k} is there ${got[w].get(k) || 0} times`); }
      for (const k of e.maybe) { maybe++; const x = got[w].get(k) || 0; maybeIn += x; if (x > 1) wrong(`node ${alone}: ${w}/${k} is there ${x} times`); }
      for (const k of e.refused) if (got[w].get(k)) wrong(`node ${alone}: refused ${w}/${k} is there`);
      for (const k of got[w].keys()) if (!e.yes.has(k) && !e.maybe.has(k) && !e.refused.has(k)) wrong(`node ${alone}: ${w}/${k} was never sent`);
    });
    for (const [table, a, b] of [['sums', 'adds', 'maybeAdds'], ['pairs', 'pairs', 'maybePairs']]) {
      const [x] = await query(`SELECT w, v FROM r.${table}`);
      x.forEach((r) => { const e = events[r.w], lo = e[a] || 0, hi = lo + (e[b] || 0); if (r.v < lo || r.v > hi) wrong(`node ${alone}: ${table} of ${r.w} is ${r.v}, ${lo} to ${hi} would be right`); });
    }
    c.destroy();
    say(wrongs.length === before, `node ${alone} alone: ${N} rows with their text, ${yes} confirmed writes each there once, ${maybe} without an answer (${maybeIn} of them there)`);
    start(alone ^ 1, isNew[alone ^ 1] ? NEW : OLD);
    await settled();
  }
  paused = false;
}

(async () => {
  note(`${dir}: ${N} rows, about ${MB} MB`);
  for (const i of [0, 1, 2]) start(i, OLD);
  await leader(); await settled();
  const lead = await leader(), c = await mysql.createConnection({ host: '127.0.0.1', port: P + 6 + lead, user: 'root' });
  await c.query('CREATE DATABASE r');
  await c.query('CREATE TABLE r.t (id INT PRIMARY KEY, g INT, v INT, at DATETIME, body LONGTEXT, KEY (g))');
  await c.query('CREATE TABLE r.events (seq BIGINT AUTO_INCREMENT PRIMARY KEY, w INT, n INT, KEY (w, n))');
  for (const t of ['sums', 'pairs']) { await c.query(`CREATE TABLE r.${t} (w INT PRIMARY KEY, v INT)`); await c.query(`INSERT INTO r.${t} VALUES ?`, [events.map((_, w) => [w, 0])]); }
  let next = 0;
  await Promise.all([0, 1, 2, 3].map(async () => {
    const c = await mysql.createConnection({ host: '127.0.0.1', port: P + 6 + lead, user: 'root' });
    while (next < N) { const f = next; next += 40; await c.query('INSERT INTO r.t VALUES ?', [Array.from({ length: Math.min(40, N - f) }, (_, j) => [f + j, (f + j) % 40, 0, '2026-06-01 00:00:00', body(f + j, 0)])]); }
    c.destroy();
  }));
  c.destroy(); await settled();
  note(`filled by OLD: ${mb(size(0, '.sst')[1])} of table files on node 0`);
  begin('');
  const jobs = [...events.map((_, w) => client(w, writer(w))), ...readers.map((r, k) => client(k, r)), ...readers.map((r, k) => client(k + 1, r))];
  await wait(ALONE * 1000); done('1  OLD alone');
  // (Since 0.1.5 an old node makes short rows too, and keeps them.)
  const makes = [0, 1].some((i) => size(i, '.slim.apart')[0] > 0);

  let o = await order();
  for (const i of o.slice(0, 2)) await swap(i, NEW);
  await wait(15000); done('2  halfway, mixed'); note((await companions(o[1])).text);
  await swap(o[1], OLD); await swap(2, OLD);
  await wait(10000); done('   back from halfway');

  o = await order();
  for (const i of o.slice(0, 2)) await swap(i, NEW);
  const led = o[2], other = o[1];
  await wait(MIXED * 400); done('3  mixed, OLD leads');
  await swap(led, OLD, 'SIGKILL'); note(`now node ${await leader()} leads (${isNew[await leader()] ? 'NEW' : 'OLD'})`);
  await wait(MIXED * 300); done('   mixed after the first kill');
  await swap(other, NEW, 'SIGKILL'); note(`now node ${await leader()} leads (${isNew[await leader()] ? 'NEW' : 'OLD'})`);
  await wait(MIXED * 300); done('   mixed after the second kill'); note((await companions(other)).text);

  for (const i of await order()) if (!isNew[i]) await swap(i, NEW);
  say(isNew.every(Boolean), '4  all three are NEW');
  for (const end = Date.now() + FILES * 1000; Date.now() < end;) {
    await wait(Math.min(60000, FILES * 1000)); done('4  all NEW');
    const two = await Promise.all([0, 1].map(companions)); two.forEach((x) => note('  ' + x.text));
    begin('');
    if (two.every((x) => x.over)) break;
  }
  await same();

  // (The last one is killed: OLD starts with what a crash of NEW left.)
  for (const [k, i] of (await order()).entries()) await swap(i, OLD, k === 2 ? 'SIGKILL' : undefined);
  await wait(ALONE * 1000); done('5  all back to OLD');
  for (const i of [0, 1]) say(makes || size(i, '.slim.apart')[0] === 0, `   ${(await companions(i)).text}: OLD ${makes ? 'knows short rows' : 'took the short rows away'}`);
  await same();

  for (const i of await order()) await swap(i, NEW);
  await wait(30000); done('6  all NEW again');
  await same();
  on = false; await Promise.all(jobs);
  note('what clients were told:'); [...errors].sort((a, b) => b[1] - a[1]).forEach(([e, n]) => note(`  ${n} x ${e}`));
  note(`statements without an answer in ${LIMIT / 1000} s: ${late} (a disk too slow for the load; look at the slow log)`);
  say(wrongs.length === 0, `wrong, lost or doubled: ${wrongs.length}`); wrongs.slice(0, 10).forEach((w) => note('  ' + w));
  const words = [0, 1, 2].flatMap((i) => fs.readFileSync(log(i), 'utf8').split('\n').filter((l) => /panic|corrupt|damaged|dropping connection|not be read/i.test(l)).slice(0, 5).map((l) => `node ${i}: ${l.slice(0, 200)}`));
  say(words.length === 0, `words of damage in the logs: ${words.length}`); words.forEach((w) => note('  ' + w));
})().catch((e) => { bad++; console.log(at(), 'BAD  ', e.stack); wrongs.slice(0, 10).forEach((w) => note('  ' + w)); }).finally(async () => {
  on = false;
  for (const n of nodes) if (n && n.exitCode == null) n.kill('SIGKILL');
  await wait(300);
  if (bad) note(`logs and data kept in ${dir}`); else fs.rmSync(dir, { recursive: true, force: true });
  console.log(bad ? `${bad} BAD` : 'all ok'); process.exit(bad ? 1 : 0);
});
