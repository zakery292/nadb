// Two versions that work an expression out differently, side by side: is it
// worked out once, by the Peacekeeper, or again on each node that applies
// the entry? Again would leave two copies that differ for good.
//   node scripts/mixed-version-values-test.js NEW_BINARY OLD_BINARY [PORT]
// The two must differ in IF(tm, 1, 0) for 00:05:00 (0 before 29 December
// 2026), else the test says that it shows nothing. SPOIL=1 changes one row
// of one copy before the comparison: that must be told.
// Its own three nodes (0, 1 data; 2 witness) on this machine, no key. For an
// old and a new Peacekeeper: writes through both ports, generated columns,
// keys on expressions, DEFAULT, CHECK, CREATE TABLE AS, ALTER ... FORCE; the
// other node takes over, changes and deletes rows the first one wrote; both
// together again. Then each copy is opened alone, by the same binary, and
// all rows and CHECK TABLE are compared.
// Needs compat/node_modules (mysql2).
const { spawn, execFileSync } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [NEW, OLD, p0 = '18900'] = process.argv.slice(2);
const P = +p0;
const node = (i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${P + i}:${P + 3 + i}`;
const ALL = [0, 1, 2].map(node).join(',');
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
let bad = 0;
const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };

const TABLES = [
  "CREATE TABLE a (id INT PRIMARY KEY, tm TIME, s VARCHAR(9), n INT, g INT AS (IF(tm, 1, 0)) STORED, v VARCHAR(30) AS (FORMAT(tm, 1)) VIRTUAL, w VARCHAR(9) DEFAULT (LEFT('abcdef', '2x')), KEY (g), KEY (v), KEY e ((LEFT('abcdef', s))))",
  'CREATE TABLE b (id INT PRIMARY KEY, m DECIMAL(9,1), o VARCHAR(30) AS (OCT(m)) STORED, UNIQUE (o))',
  'CREATE TABLE c (id INT PRIMARY KEY, tm TIME, n INT, CHECK (NOT tm OR n > 0))'];
/** Writes of round `r`, ids from 100 * r. */
const writes = (r) => [
  ...[0, 1, 2, 3, 4, 5].map((i) => `INSERT INTO a (id, tm, s, n) VALUES (${100 * r + i}, '0${i % 3}:05:00', '${i}x', ${i})`),
  ...[0, 1, 2].map((i) => `INSERT IGNORE INTO b (id, m) VALUES (${100 * r + i}, ${8 * r + 2 * i + 0.5})`),
  `INSERT IGNORE INTO c VALUES (${100 * r}, '00:05:00', 0), (${100 * r + 1}, '10:00:00', 1)`,
  `INSERT INTO a (id, tm, s, n) SELECT id + 10, tm, s, IF(tm, 7, 8) FROM a WHERE id BETWEEN ${100 * r} AND ${100 * r + 3}`,
  `INSERT INTO a (id, tm, s, n) VALUES (${100 * r}, '00:05:00', '4x', 1) ON DUPLICATE KEY UPDATE n = OCT(9.5), s = '4x'`,
  `UPDATE a SET n = FORMAT(tm, 0) WHERE id = ${100 * r + 3}`,
  `CREATE TABLE d${r} AS SELECT id, LEFT('abcdef', s) l, IF(tm, 1, 0) i, OCT(n + 0.5) o FROM a`,
];
/** What the second Peacekeeper does to rows of the first. */
const later = ['UPDATE a SET n = 77 WHERE id = 101', "UPDATE a SET tm = '00:07:00' WHERE id = 104", 'DELETE FROM a WHERE id = 102', "DELETE FROM a WHERE LEFT('abcdef', s) = 'abc'", 'DELETE FROM b WHERE id = 101', 'UPDATE b SET m = 60.5 WHERE id = 100'];

async function run(name, bins) {
  const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-values-'));
  const nodes = [];
  const start = (i, bin, cluster = ALL) => {
    nodes[i] = spawn(bin, ['serve', ...fresh(bin), '--id', i, '--dir', `${dir}/${i}`, ...(i < 2 ? ['--mysql', `127.0.0.1:${P + 6 + i}`] : [])].map(String),
      { env: { ...process.env, NADB_CLUSTER: cluster }, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] });
  };
  const stop = async (i) => { const n = nodes[i]; if (n && n.exitCode == null && n.signalCode == null) { n.kill('SIGTERM'); await new Promise((r) => n.once('exit', r)); } };
  const status = () => { try { return execFileSync(NEW, ['status'], { env: { ...process.env, NADB_CLUSTER: ALL }, timeout: 6000 }).toString(); } catch (e) { return String(e.stdout || ''); } };
  const lead = async (want) => {
    for (let i = 0; i < 400; i++) { const l = status().split('\n').find((x) => x.includes('peacekeeper')); if (l && +l.trim().split(/\s+/)[0] === want) return; await wait(300); }
    throw new Error(`node ${want} did not lead:\n${status()}`);
  };
  const connect = async (i, database) => {
    for (let k = 0; ; k++) try { return await mysql.createConnection({ host: '127.0.0.1', port: P + 6 + i, user: 'root', database, dateStrings: true, connectTimeout: 5000 }); } catch (e) { if (k > 60) throw e; await wait(300); }
  };
  try {
    await fresh.before(bins[1], `${dir}/1`, () => { start(1, bins[1]); return nodes[1]; });
    start(0, bins[0]); start(2, bins[2]); await lead(0); start(1, bins[1]);
    // Both ports; what one refuses (a CHECK, a duplicate) is counted.
    let sent = 0, refused = [];
    const go = async (list, ports, sql_mode = '') => {
      const cs = [];
      for (const p of ports) { const c = await connect(p, 'x'); await c.query('SET sql_mode = ?', [sql_mode]); cs.push(c); }
      for (const q of list) { sent++; try { await cs[sent % cs.length].query(q); } catch (e) { refused.push(`${e.message} (${q.slice(0, 60)})`); } }
      for (const c of cs) await c.end();
    };
    const c = await connect(0); await c.query('CREATE DATABASE x'); await c.end();
    await go([...TABLES, ...writes(1)], [0, 1]);
    await stop(0); await lead(1);
    await go([...writes(2), ...later], [1]);
    start(0, bins[0]);
    // (Together again: writes that both must have, then a stop.)
    await go(writes(3), [1]);
    for (let i = 0; i < 100 && /DOWN|behind/.test(status()); i++) await wait(300);
    await go(['ALTER TABLE b ADD COLUMN z INT DEFAULT 5'], [1]);
    await wait(3000);
    await stop(0); await stop(1); await stop(2);
    const seen = [];
    for (const i of [0, 1]) {
      start(i, NEW, node(i));
      const q = await connect(i, 'x');
      if (process.env.SPOIL && i === 1) await q.query('UPDATE b SET z = 6 WHERE id = 100');
      const names = (await q.query('SHOW TABLES'))[0].map((r) => Object.values(r)[0]).sort(), all = {};
      for (const t of names) all[t] = [(await q.query(`SELECT * FROM ${t} ORDER BY id`))[0].map((r) => JSON.stringify(r)), (await q.query(`CHECK TABLE ${t}`))[0].map((r) => r.Msg_text)];
      seen.push(all);
      await q.end(); await stop(i);
    }
    const rows = Object.values(seen[0]).reduce((n, [r]) => n + r.length, 0);
    const other = Object.keys(seen[0]).flatMap((t) => seen[0][t][0].filter((r, k) => r !== seen[1][t]?.[0][k]).map((r) => `${t}: ${r}`));
    say(rows > 60 && JSON.stringify(seen[0]) === JSON.stringify(seen[1]), `${name}: ${sent} statements, ${rows} rows in ${Object.keys(seen[0]).length} tables: ${other.length} differ between the two copies${other.length ? ': ' + other.slice(0, 3).join(' / ') : ''}`);
    // (Beside what the old version worked out otherwise, which must be told.)
    const OTHER = /works out otherwise than the one that wrote them|may hold duplicates, and FORCE is refused|refuses rows that are there/;
    const told = seen.flatMap((all) => Object.entries(all).map(([t, [, l]]) => [t, l]));
    const rest = told.flatMap(([t, l]) => l.filter((m) => m !== 'OK' && !OTHER.test(m)).map((m) => `${t}: ${m}`));
    say(!rest.length && told.every(([, l]) => l.includes('OK')), `${name}: CHECK TABLE of both copies finds no damage ${rest.join('; ')}`);
    say(seen.every((all) => all.a[1].some((m) => OTHER.test(m))), `${name}: and tells of the old version's values: ${seen[0].a[1][0]}`);
    // (Without both answers in the tables the test shows nothing.)
    const five = seen[0].a[0].map((r) => JSON.parse(r)).filter((r) => r.tm === '00:05:00' && r.n !== 77).map((r) => r.g);
    say(five.includes(0) && five.includes(1), `${name}: IF(tm, 1, 0) of 00:05:00 is stored as ${[...new Set(five)].sort().join(' and ')}, by which version wrote the row`);
    console.log(`      refused: ${refused.length ? refused.join('; ') : 'none'}`);
  } finally {
    for (const n of nodes) if (n) n.kill('SIGKILL');
    await wait(300);
    if (bad === 0) fs.rmSync(dir, { recursive: true, force: true }); else console.log(`      kept in ${dir}`);
  }
}

(async () => {
  await run('old Peacekeeper, new node', [OLD, NEW, OLD]);
  await run('new Peacekeeper, old node', [NEW, OLD, OLD]);
  process.exit(bad ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(1); });
