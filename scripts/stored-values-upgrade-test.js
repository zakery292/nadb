// From a version that works some expressions out otherwise, the whole way
// (docs/10 "Values of expressions of an older version"):
//   node scripts/stored-values-upgrade-test.js NEW_BINARY OLD_BINARY [PORT]
// The two must differ in LEFT('abcdef', '2x') without STRICT, in IF(tm, 1, 0)
// for 00:05:00 (as before and after 29 December 2026), else the test says
// that it shows nothing.
// Its own three nodes (0, 1 data; 2 witness) on this machine, no key: tables
// of the old version; an upgrade in the documented order (the witness, the
// data node that does not lead, the Peacekeeper); an old node that leads once
// more in between; a restart; a backup restored elsewhere; the message in the
// log and in CHECK TABLE; ALTER ... FORCE; clean, and clean after a restart
// and a takeover. At every stage and on every data node: WHERE on the
// expression of a key finds all rows, whether or not the key is used.
// Needs compat/node_modules (mysql2).
const { spawn, execFileSync } = require('child_process');
const fs = require('fs'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [NEW, OLD, p0 = '18930'] = process.argv.slice(2);
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
let bad = 0;
const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };
const base = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-values-'));

class Cluster {
  constructor(name, P, bins) {
    Object.assign(this, { P, bins, nodes: [], dir: `${base}/${name}` });
    fs.mkdirSync(this.dir);
    this.env = { ...process.env, NADB_CLUSTER: [0, 1, 2].map((i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${P + i}:${P + 3 + i}`).join(',') };
  }
  start(i, args = []) {
    this.nodes[i] = spawn(this.bins[i], ['serve', '--id', i, '--dir', `${this.dir}/${i}`, ...(i < 2 ? ['--mysql', `127.0.0.1:${this.P + 6 + i}`] : []), ...args].map(String),
      { env: this.env, stdio: ['ignore', 'ignore', fs.openSync(`${this.dir}/${i}.log`, 'a')] });
  }
  async stop(i) {
    const n = this.nodes[i];
    if (n && n.exitCode == null && n.signalCode == null) { n.kill('SIGTERM'); await new Promise((r) => n.once('exit', r)); }
  }
  run(...args) { return execFileSync(NEW, args, { env: this.env, encoding: 'utf8', timeout: 60000, stdio: ['ignore', 'pipe', 'pipe'] }); }
  status() { try { return this.run('status'); } catch (e) { return String(e.stdout || ''); } }
  role(i, s = this.status()) { return (s.split('\n').find((l) => l.startsWith(`${i} `)) || '').trim().split(/\s+/)[2] || 'DOWN'; }
  /** All of them up, one leads and nobody waits to vote: which. */
  async settled(nodes = [0, 1, 2]) {
    for (let k = 0; k < 400; k++) {
      const s = this.status(), lead = [0, 1].find((i) => this.role(i, s) === 'peacekeeper');
      if (lead != null && nodes.every((i) => this.role(i, s) !== 'DOWN') && !/votes in/.test(s)) return lead;
      await wait(300);
    }
    throw new Error(`did not settle:\n${this.status()}`);
  }
  async sql(i, f) {
    let c;
    for (let k = 0; ; k++) {
      try {
        c = null;
        c = await mysql.createConnection({ host: '127.0.0.1', port: this.P + 6 + i, user: 'root', dateStrings: true, connectTimeout: 5000 });
        // (Compared as the key was made: the driver names a collation.)
        await c.query('SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci');
        await c.query("SET sql_mode = ''");
        await c.query('SELECT COUNT(*) FROM information_schema.tables');
        break;
      } catch (e) {
        if (c) c.destroy();
        if (k > 60) throw e;
        await wait(500);
      }
    }
    try { return await f(async (s) => (await c.query(s))[0]); } finally { c.destroy(); }
  }
  log(i) { return fs.readFileSync(`${this.dir}/${i}.log`, 'utf8'); }
  async end() { for (const i of [0, 1, 2]) await this.stop(i); }
}

const KEY = "LEFT('abcdef', s)";
const MADE = [
  'CREATE DATABASE u',
  `CREATE TABLE u.a (id INT PRIMARY KEY, tm TIME, s VARCHAR(9), g INT AS (IF(tm, 1, 0)) STORED, KEY (g), KEY e ((${KEY})))`,
  "INSERT INTO u.a (id, tm, s) VALUES (1, '00:05:00', '2x'), (2, '10:00:00', '2'), (3, NULL, '3')",
  // 6,000 rows: FORCE copies it in pieces.
  `CREATE TABLE u.big (id INT PRIMARY KEY, s VARCHAR(9), KEY e ((${KEY})))`,
  ...[0, 1, 2, 3, 4, 5].map((k) => `INSERT INTO u.big (id, s) VALUES ${Array.from({ length: 1000 }, (_, i) => `(${k * 1000 + i}, '${i % 100 < 2 ? 2 : 3}${i % 2 ? 'x' : ''}')`)}`),
  // Two rows with one value by the new rules: the UNIQUE key let both in.
  'CREATE TABLE u.b (id INT PRIMARY KEY, tm TIME, o INT AS (IF(tm, NULL, id DIV 3)) STORED, p INT AS (IF(tm, 7, NULL)) STORED, UNIQUE KEY up (p))',
  "INSERT INTO u.b (id, tm) VALUES (1, '10:00:00'), (2, '00:05:00'), (3, '00:00:00')",
  'CREATE TABLE u.c (id INT PRIMARY KEY, tm TIME, n INT, CONSTRAINT k CHECK (NOT tm OR n > 0))',
  "INSERT INTO u.c VALUES (1, '00:05:00', 0), (2, '10:00:00', 1)",
  // Nothing in it that the two see otherwise, so far.
  `CREATE TABLE u.x (id INT PRIMARY KEY, s VARCHAR(9), KEY e ((${KEY})))`,
  "INSERT INTO u.x VALUES (1, '2'), (2, '3')",
];
const count = async (q, t) => (await q(`SELECT COUNT(*) n FROM u.${t} WHERE ${KEY} = 'ab'`))[0].n;
const uses = async (q, t) => (await q(`EXPLAIN FORMAT=TRADITIONAL SELECT id FROM u.${t} WHERE ${KEY} = 'ab'`))[0].key === 'e';
const RIGHT = { a: 2, big: 120, x: 1 };

/** Every row is found, on each of these nodes; is the key used? */
async function finds(c, what, nodes, clean) {
  for (const i of nodes) {
    await c.sql(i, async (q) => {
      for (const t of ['a', 'big', 'x']) {
        const n = await count(q, t);
        let k; // (A clean one is used once it was looked through.)
        for (let w = 0; w < 100; w++) { k = await uses(q, t); if (k || !clean.includes(t)) break; await wait(100); }
        const again = await count(q, t);
        say(n === RIGHT[t] && again === n && k === clean.includes(t), `${what}, node ${i}: ${t} ${n}, ${again} of ${RIGHT[t]} rows, ${k ? '' : 'not '}from the key`);
      }
    });
  }
}
/** Has node `i` told of all of these tables since `from`? */
async function told(c, i, from, tables, what) {
  const missing = () => tables.filter((t) => !new RegExp(`u\\.${t}: .* rows hold values that this version`).test(c.log(i).slice(from)));
  for (let k = 0; k < 100 && missing().length; k++) await wait(100);
  say(!missing().length, `${what}: the log of node ${i} names ${tables.join(', ')}${missing().length ? `, but not ${missing()}` : ''}`);
}

(async () => {
  const c = new Cluster('one', +p0, [OLD, OLD, OLD]), r = new Cluster('two', +p0 + 9, [NEW, NEW, NEW]);
  try {
    const fresh = fs.readFileSync(OLD).includes('--new-cluster') ? ['--new-cluster'] : [];
    for (const i of [0, 1, 2]) c.start(i, i < 2 ? fresh : []);
    let lead = await c.settled();
    await c.sql(lead, async (q) => {
      for (const s of MADE.slice(0, 3)) await q(s);
      const [a] = await q('SELECT g FROM u.a WHERE id = 1'), n = await count(q, 'a');
      if (a.g !== 0 || n !== 1) throw new Error(`the two versions do not differ in this: the test shows nothing (${a.g}, ${n})`);
      for (const s of MADE.slice(3)) await q(s);
    });
    const step = async (i) => { await c.stop(i); c.bins[i] = NEW; c.start(i); return c.settled(); };
    lead = await step(2);
    const first = lead, second = 1 - lead;
    lead = await step(second);
    say(lead === first, 'the old Peacekeeper still leads');
    say(!/rows hold values/.test(c.log(second)), 'a new node that follows an old one tells nothing');

    // It takes over, finds them, and marks the clean one.
    let from = c.log(second).length;
    await c.stop(first);
    await c.settled([second, 2]);
    await told(c, second, from, ['a', 'big', 'b', 'c'], 'takeover');
    await finds(c, 'the new one leads', [second], ['x']);

    // The old one leads once more and writes by its own rules.
    c.start(first);
    await c.settled();
    await c.stop(second);
    await c.settled([first, 2]);
    await c.sql(first, async (q) => { await q("INSERT INTO u.x VALUES (3, '2x')"); });
    RIGHT.x = 2;
    c.start(second);
    await c.settled();
    from = c.log(second).length;
    await c.stop(first);
    await c.settled([second, 2]);
    await finds(c, 'after an old one led again', [second], []);
    await told(c, second, from, ['x'], 'after an old one led again');

    // All are new.
    c.bins[first] = NEW;
    c.start(first);
    await c.settled();
    await finds(c, 'all new', [0, 1], []);
    for (const i of [0, 1, 2]) await c.stop(i);
    for (const i of [0, 1, 2]) c.start(i);
    lead = await c.settled();
    await finds(c, 'after a restart of all', [0, 1], []);

    // A backup of it, elsewhere: looked through anew.
    const file = `${base}/all.backup`;
    c.run('backup', '--to', file);
    for (const i of [0, 1, 2]) r.start(i, i < 2 && fs.readFileSync(NEW).includes('--new-cluster') ? ['--new-cluster'] : []);
    await r.settled();
    r.run('backup', 'restore', file);
    const there = await r.settled();
    await told(r, there, 0, ['a', 'big', 'b', 'c', 'x'], 'restored');
    await finds(r, 'restored', [0, 1], []);
    await r.end();

    // What CHECK TABLE says, and FORCE.
    await c.sql(lead, async (q) => {
      const check = async (t) => (await q(`CHECK TABLE u.${t}`)).filter((x) => x.Msg_type === 'warning').map((x) => x.Msg_text);
      const force = async (t) => { try { await q(`ALTER TABLE u.${t} FORCE`); return 0; } catch (e) { return e.errno; } };
      const ask = async (t) => q((await check(t)).find((w) => /finds them/.test(w)).match(/: (SELECT .*) finds them/)[1]);
      for (const t of ['a', 'big', 'x']) {
        const w = await check(t);
        say(w.length === 1 && w[0].includes(`ALTER TABLE \`u\`.\`${t}\` FORCE`), `CHECK TABLE ${t}: ${w}`);
        say(await force(t) === 0 && (await check(t)).length === 0, `ALTER TABLE ${t} FORCE mends it`);
      }
      say(await force('b') === 1062, 'FORCE of a UNIQUE key with duplicates: 1062');
      const twice = await ask('b');
      say(twice.length === 1, `its query finds ${JSON.stringify(twice)}`);
      await q('DELETE FROM u.b WHERE id = 2');
      say(await force('b') === 0 && (await check('b')).length === 0, 'without them: mended');
      say(await force('c') === 3819, 'FORCE with a row its CHECK refuses: 3819');
      const refused = await ask('c');
      say(refused.length === 1 && refused[0].id === 1, `its query finds ${JSON.stringify(refused)}`);
      await q('DELETE FROM u.c WHERE id = 1');
      say((await check('c')).length === 0, 'without it: nothing to tell');
    });
    await finds(c, 'after FORCE', [0, 1], ['a', 'big', 'x']);

    // It stays so.
    await c.stop(lead);
    await c.settled([1 - lead, 2]);
    await finds(c, 'after a takeover', [1 - lead], ['a', 'big', 'x']);
    c.start(lead);
    await c.settled();
    const at = [0, 1].map((i) => c.log(i).length);
    for (const i of [0, 1, 2]) await c.stop(i);
    for (const i of [0, 1, 2]) c.start(i);
    await c.settled();
    await finds(c, 'clean, after a restart of all', [0, 1], ['a', 'big', 'x']);
    say([0, 1].every((i) => !/rows hold values/.test(c.log(i).slice(at[i]))), 'and nothing more is told');
  } catch (e) {
    say(false, e.stack);
  } finally {
    await c.end();
    await r.end();
    if (process.env.KEEP) console.log('kept', base); else fs.rmSync(base, { recursive: true, force: true });
    console.log(bad ? `${bad} BAD` : 'all ok');
    process.exit(bad ? 1 : 0);
  }
})();
