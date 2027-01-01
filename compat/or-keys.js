// Conditions with OR, made at random: a table with keys on nadb against the same rows without any key on nadb, and
// against MySQL 9.7.4 (crates/nadb-sql/src/anyof.rs). SELECT, UPDATE and DELETE; literal and prepared; NULLs, folded
// texts, prefix, descending and several-column keys, a table without a primary key, rows of the own transaction. Three
// quarters of them in zones with another time, two of which put their clocks forward and back: rows and values lie
// around those hours, also in primary keys. Then joins and subqueries with an OR, one for each 10 conditions. nadb must know the zones (nadb zones, or mysql_tzinfo_to_sql).
//   node compat/or-keys.js NADB_PORT MYSQL_PORT [CONDITIONS=20000] [SEED=1]
// Ends with 1 if any answer is wrong, or if fewer than a third of the conditions were read by keys.
'use strict';
const mysql = require('mysql2/promise');
const { schema } = require('./lib/gate-db');
const [port, reference, count = 20000, seed = 1] = process.argv.slice(2).map(Number);
const ZONES = ['+00:00', 'Europe/London', 'America/New_York', '+05:30'], PARTS = ZONES.length;
const COLS = 'a INT NULL, b INT NULL, c INT NULL, s VARCHAR(20) NULL, p VARCHAR(20) NULL, d DATETIME NULL, m DECIMAL(6,2) NULL, z BIGINT UNSIGNED NULL, y TIMESTAMP NULL, mark INT DEFAULT 0';
const GIVEN = COLS.replace(/(s VARCHAR\(20\)|d DATETIME) NULL/g, '$1 NOT NULL');
const STAMPED = GIVEN.replace('y TIMESTAMP NULL', 'y TIMESTAMP NOT NULL');
const KEYS = 'KEY ka (a), KEY kb (b DESC), KEY ks (s), KEY kp (p(2)), KEY kd (d), KEY kab (c, a), KEY km (m), UNIQUE KEY kz (z), KEY ky (y)';
// Without a key: `n` counts the rows, so it names one in all tables.
const TABLES = { tk: `n INT, id INT PRIMARY KEY, ${COLS}, ${KEYS}`, tn: `n INT, id INT PRIMARY KEY, ${COLS}`, hk: `n INT, id INT, ${COLS}, ${KEYS}, KEY ki (id)`, hn: `n INT, id INT, ${COLS}`, mk: `n INT, id INT, ${GIVEN}, ${KEYS}, PRIMARY KEY (s, d, id)`, mn: `n INT, id INT, ${GIVEN}`,
  yk: `n INT, id INT, ${STAMPED}, ${KEYS}, PRIMARY KEY (y, id)`, yn: `n INT, id INT, ${STAMPED}`, xk: `n INT, id INT, ${STAMPED}, ${KEYS}, KEY kby (b, y DESC), PRIMARY KEY (s, y DESC, id)`, xn: `n INT, id INT, ${STAMPED}` };
const TEXTS = ['a', 'A', 'á', 'ab', 'abc', 'ABD', 'b', 'b ', 'ba', '', 'zz', '7', 'ab_c', 'ß', 'ss'], DAYS = ['2024-01-01 00:00:00', '2024-01-01 12:00:00', '2024-01-02 00:00:00', '2024-02-29 23:59:59', '2024-03-10 01:30:00', '2025-01-01 00:00:00'];

// Around the hours that are left out and that come twice, in the zone and (rows) in UTC.
const HOURS = ['2024-03-31 00:30:00', '2024-03-31 00:59:59', '2024-03-31 02:00:00', '2024-03-31 02:30:00', '2024-10-27 00:30:00', '2024-10-27 01:00:00', '2024-10-27 01:20:00', '2024-10-27 01:50:00', '2024-10-27 02:00:00', '2024-10-27 05:00:00',
  '2024-03-10 01:30:00', '2024-03-10 03:00:00', '2024-03-10 03:30:00', '2024-11-03 00:30:00', '2024-11-03 01:00:00', '2024-11-03 01:20:00', '2024-11-03 01:50:00', '2024-11-03 02:10:00'];
const moment = r => new Date(r.pick(['2024-03-31T00:00Z', '2024-10-26T23:00Z', '2024-10-27T00:00Z', '2024-10-27T01:00Z', '2024-03-10T06:00Z', '2024-11-03T05:00Z', '2024-11-03T06:00Z'].map(Date.parse)) + r.below(12) * 600000).toISOString().slice(0, 19).replace('T', ' ');

const UNFIT = ['2024-13-01', 'x', '2024-02-30'];

function random(n) {
  let s = (n * 2654435761 + 12345) >>> 0;
  const next = () => { s = (s + 0x6D2B79F5) | 0; let t = Math.imul(s ^ (s >>> 15), 1 | s); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
  const below = n => Math.floor(next() * n);
  return { below, pick: l => l[below(l.length)], odds: (a, b) => below(b) < a };
}
const VALUE = { a: r => r.below(12), b: r => r.below(12) - 3, c: r => r.below(6), id: r => r.below(330), z: r => r.below(700), m: r => r.pick([0, 0.5, 1, 1.25, 2, 3.75, 9]), s: r => r.pick(TEXTS), p: r => r.pick(TEXTS), d: r => r.pick(DAYS), y: r => r.pick(HOURS) };
const show = v => (v === null ? 'NULL' : typeof v === 'number' ? String(v) : `'${v}'`);

/// One condition: its text with ? and its values.
function leaf(r, stamps) {
  if (stamps && r.odds(1, 2)) {
    const v = () => VALUE.y(r), own = r.pick(['y = ?', 'y > ?', 'y >= ?', 'y < ?', 'y <= ?', 'y BETWEEN ? AND ?', '(y >= ? AND y < ?)', 'y IN (?, ?)']), q = own.replace(/\?/g, '\0');
    const more = r.pick(['', '', 's = ? AND ', 'b = ? AND ']);
    return [`(${more}${own})`, [...(more ? [more[0] === 's' ? VALUE.s(r) : VALUE.b(r)] : []), ...[...q].filter(x => x === '\0').map(v)]];
  }
  if (r.odds(1, 150)) return [`${r.pick(['d', 'y', 'a'])} ${r.pick(['=', '<', '>'])} ?`, [r.pick(UNFIT)]];
  const c = r.pick(['a', 'a', 'b', 'b', 'c', 's', 's', 'p', 'd', 'd', 'm', 'z', 'y', 'id', 'id']), v = () => (r.odds(1, 25) ? null : VALUE[c](r));
  switch (r.below(16)) {
    case 0: return [`${c} IN (?, ?, ?)`, [v(), v(), v()]];
    case 1: return [`${c} BETWEEN ? AND ?`, [v(), v()]];
    case 2: return r.odds(1, 2) ? [`${c} IS NULL`, []] : [`${c} IS NOT NULL`, []];
    case 3: return [`? ${r.pick(['=', '<', '>='])} ${c}`, [v()]];
    case 4: return (c === 's' || c === 'p') ? [`${c} LIKE ?`, [r.pick(['a%', 'ab%', 'A_', '%b', 'z%'])]] : [`${c} <> ?`, [v()]];
    case 5: return [`NOT (${c} = ?)`, [v()]];
    case 6: return [`${c} <=> ?`, [v()]];
    case 7: return r.odds(1, 3) ? [r.pick(['1 = 0', 'NULL', '1 = 1', '? IS NULL'].slice(0, 3)), []] : [`${c} > ?`, [v()]];
    case 8: return [`${c} < ?`, [v()]];
    case 9: return [`(${c} >= ? AND ${c} < ?)`, [v(), v()]];
    case 10: return ['(a = ? AND b > ?)', [VALUE.a(r), VALUE.b(r)]];
    case 11: return ['(s = ? AND d >= ? AND d < ?)', [VALUE.s(r), VALUE.d(r), VALUE.d(r)]];
    default: return [`${c} = ?`, [v()]];
  }
}
function tree(r, depth, stamps) {
  const n = 2 + r.below(depth ? 3 : 2), arms = Array.from({ length: n }, () => {
    if (depth && r.odds(1, 4)) { const [q, v] = tree(r, depth - 1, stamps); return [`(${q})`, v]; }
    if (r.odds(1, 3)) { const [q, v] = leaf(r, stamps), [q2, v2] = leaf(r); return [`(${q} AND ${q2})`, [...v, ...v2]]; }
    return leaf(r, stamps);
  });
  return [arms.map(a => a[0]).join(' OR '), arms.flatMap(a => a[1])];
}
function condition(r, stamps) {
  if (stamps && r.odds(1, 3)) {
    const x = VALUE.y(r), o = r.pick(['<', '>']), first = r.odds(1, 2) ? [] : [VALUE.s(r)];
    return [`${first.length ? 's = ? AND ' : ''}(y ${o} ? OR (y = ? AND id ${o} ?))`, [...first, x, x, r.pick([0, VALUE.id(r), 400])], 'cursor ' + o];
  }
  if (r.odds(1, 8)) { const x = VALUE.d(r), at = VALUE.id(r); return ['(d < ? OR (d = ? AND id < ?))', [x, x, at], 'cursor']; }
  let [q, v] = tree(r, 2, stamps);
  if (r.odds(1, 3)) { const [q2, v2] = leaf(r); [q, v] = [`(${q}) AND ${q2}`, [...v, ...v2]]; }
  if (r.odds(1, 12)) { const [q2, v2] = tree(r, 0); [q, v] = [`(${q}) AND (${q2})`, [...v, ...v2]]; }
  return [q, v, 'tree'];
}

/// `limit` rows of all, in whichever order? Then as good as all.
function some(x, all, limit) {
  if (x.startsWith('error') || all.startsWith('error')) return x;
  const rows = JSON.parse(x).map(String), of = new Set(JSON.parse(all).map(String));
  return rows.length === Math.min(limit, of.size) && new Set(rows).size === rows.length && rows.every(r => of.has(r)) ? all : 'not such rows: ' + x;
}

/// (Without an ORDER BY each may give them in an order of its own.)
const sorted = x => (x.startsWith('[') ? JSON.stringify(JSON.parse(x).map(row => JSON.stringify(row)).sort()) : x);

async function part(k) {
  const open = (p) => mysql.createConnection({ host: '127.0.0.1', port: p, user: 'root', timezone: 'Z', dateStrings: true, rowsAsArray: true });
  const [mine, theirs] = await Promise.all([open(port), open(reference)]);
  const [[[a]], [[b]]] = await Promise.all([mine, theirs].map(async c => (await c.query('SELECT VERSION()'))[0]).map(async x => [await x]));
  if (!/nadb/i.test(a[0]) || b[0] !== '9.7.4') throw Error(`unexpected versions ${a[0]}, ${b[0]}`);
  const db = schema('orkeys') + '_' + k, both = q => Promise.all([mine, theirs].map(c => c.query(q)));
  const t = { asked: 0, keyed: 0, wrong: [], errors: 0, unfit: [] }, fill = random(seed * 1000 + 7);
  const row = n => { const o = f => (fill.odds(1, 9) ? null : VALUE[f](fill)); return [n, n, o('a'), o('b'), o('c'), VALUE.s(fill), o('p'), VALUE.d(fill), o('m'), fill.odds(1, 9) ? null : n * 2, moment(fill), 0].map(show).join(); };
  await both("SET time_zone = '+00:00'");
  await both(`CREATE DATABASE ${db}`);
  await both(`USE ${db}`);
  try {
    const rows = Array.from({ length: 300 }, (_, i) => `(${row(i + 1)})`).join();
    const more = Array.from({ length: 12 }, (_, i) => `(${row(i + 301)})`).join();
    for (const [name, def] of Object.entries(TABLES)) { await both(`CREATE TABLE ${name} (${def})`); await both(`INSERT INTO ${name} VALUES ${rows}`); }
    await both(`SET time_zone = '${ZONES[k]}'`);
    for (let i = k; i < count; i += PARTS) {
      const r = random(seed * 1e6 + i), kind = r.pick(['t', 'h', 'm', 'y', 'y', 'x', 'x']), [where, values, form] = condition(r, kind === 'y' || kind === 'x'), prepared = r.odds(1, 2);
      const text = q => { let n = 0; return q.replace(/\?/g, () => show(values[n++])); };
      const ask = async (c, q) => { try { return JSON.stringify((prepared ? await c.execute(q, values) : await c.query(text(q)))[0]); } catch (e) { if (e.fatal) throw e; return 'error ' + e.errno; } finally { if (prepared) c.unprepare(q); } };
      const own = r.odds(1, 3), verb = r.pick(['SELECT', 'SELECT', 'UPDATE', 'DELETE']);
      const order = form.startsWith('cursor ') && r.odds(3, 4) ? (form.endsWith('<') ? ' ORDER BY y DESC, id DESC LIMIT 20' : ' ORDER BY y, id LIMIT 20') : form === 'cursor' && r.odds(3, 4) ? ' ORDER BY d DESC, id DESC LIMIT 20' : r.odds(1, 4) ? ` ORDER BY ${r.pick(['a, n', 'n', 'id DESC', 'd, n'])} LIMIT ${1 + r.below(30)}` : '';
      const free = verb === 'SELECT' && !order && r.odds(1, 6) ? ` LIMIT ${1 + r.below(9)}` : '';
      const q = { SELECT: x => r2 => `SELECT ${r2} FROM ${x} WHERE ${where}${order || free || ' ORDER BY n'}`, UPDATE: x => () => `UPDATE ${x} SET mark = 1, a = a + 1 WHERE ${where}${order}`, DELETE: x => () => `DELETE FROM ${x} WHERE ${where}${order}` }[verb];
      const what = verb === 'SELECT' && !order && !free && r.odds(1, 4) ? 'COUNT(*), SUM(n), MIN(id)' : '*';
      const get = async (c, x, cut = true) => {
        const said = await ask(c, q(x)(what).replace(cut ? '\0' : free || '\0', '').replace(what === '*' ? '\0' : ' ORDER BY n', ''));
        return verb === 'SELECT' ? said : (said.startsWith('error') ? said : '') + JSON.stringify((await c.query(`SELECT n, a, mark FROM ${x} ORDER BY n`))[0]);
      };
      if (own || verb !== 'SELECT') await both('BEGIN');
      if (own) for (const x of [kind + 'k', kind + 'n']) { await both("SET time_zone = '+00:00'"); await both(`INSERT INTO ${x} VALUES ${more}`); await both(`SET time_zone = '${ZONES[k]}'`); await both(`DELETE FROM ${x} WHERE n IN (5, 50, 150)`); await both(`UPDATE ${x} SET b = 4, c = 2 WHERE n IN (6, 60, 160)`); }
      const [x, y, z] = await Promise.all([get(mine, kind + 'k').then(async x => [x, await get(mine, kind + 'n', !free)]), get(theirs, kind + 'n', !free)]).then(([[x, y], z]) => (free ? [some(x, y, +free.slice(7)), y, z].map(sorted) : [x, y, z]));
      const [plan] = await mine.query('EXPLAIN FORMAT=TRADITIONAL ' + text(`SELECT * FROM ${kind}k WHERE ${where}`)).catch(() => [[]]);
      if (own || verb !== 'SELECT') await both('ROLLBACK');
      // (Such values are read otherwise than by MySQL in some places, with a key or without: compat/refusals.js.)
      const unfit = values.some(v => UNFIT.includes(v));
      t.asked++;
      t.keyed += plan.some(l => l[6] != null) ? 1 : 0;
      const error = [x, y, z].map(s => /^error \d+/.exec(s)?.[0] ?? '');
      if (error[2] || error[0]) t.errors++;
      if ((x !== y || x !== z) && !unfit) t.wrong.push(`${i} ${ZONES[k]} ${prepared ? 'prepared ' : ''}${own ? 'own rows ' : ''}${text(q(kind + 'k')(what))}\n   keys   ${x.slice(0, 160)}\n   no key ${y.slice(0, 160)}\n   MySQL  ${z.slice(0, 160)}`);
      else if (x !== y || x !== z) t.unfit.push(`${i} with keys ${error[0] || 'ok'}, without ${error[1] || 'ok'}, MySQL ${error[2] || 'ok'}: ${text(q(kind + 'k')(what))}`);
    }
  } finally { await both('ROLLBACK').catch(() => {}); await both(`DROP DATABASE ${db}`).catch(() => {}); await Promise.all([mine.end(), theirs.end()]); }
  return t;
}
/// Joins, LEFT JOINs, subqueries of an outer row and writes by them, ON x OR y with a TIMESTAMP against one of the other
/// table: also around the hours that come twice or not at all.
async function joins(k) {
  const open = p => mysql.createConnection({ host: '127.0.0.1', port: p, user: 'root', timezone: 'Z', dateStrings: true, rowsAsArray: true });
  const [mine, theirs] = await Promise.all([open(port), open(reference)]), both = q => Promise.all([mine, theirs].map(c => c.query(q)));
  const db = schema('orkeys') + '_j' + k, t = { asked: 0, keyed: 0, wrong: [] }, fill = random(seed * 1000 + 77 + k), hex = () => Array.from({ length: 12 }, () => fill.below(2 ** 32).toString(16)).join('');
  await both("SET time_zone = '+00:00'");
  await both(`CREATE DATABASE ${db}`);
  await both(`USE ${db}`);
  try {
    const rows = Array.from({ length: 4000 }, (_, i) => `(${i}, '${moment(fill)}', '${moment(fill)}', ${fill.below(900)}, ${fill.below(12)}, '${hex()}', 0)`).join();
    for (const [name, keys] of [['k', ', PRIMARY KEY (id), KEY (y), KEY (a), KEY (b, y DESC)'], ['q', ', PRIMARY KEY (y, id), KEY (id), KEY (a), KEY (w)'], ['n', '']]) {
      await both(`CREATE TABLE ${name} (id INT NOT NULL, y TIMESTAMP NOT NULL, w TIMESTAMP NOT NULL, a INT, b INT, pad VARCHAR(120), mark INT${keys})`);
      await both(`INSERT INTO ${name} VALUES ${rows}`);
    }
    await both('CREATE TABLE f (fid INT PRIMARY KEY, x TIMESTAMP NULL, v TIMESTAMP NULL, z INT, b INT)');
    await both(`INSERT INTO f VALUES ${Array.from({ length: 12 }, (_, i) => `(${i}, ${i === 11 ? 'NULL' : `'${moment(fill)}'`}, '${moment(fill)}', ${fill.below(900)}, ${fill.below(12)})`)}`);
    await both(`SET time_zone = '${ZONES[k]}'`);
    for (let i = 0; i < count / 40; i++) {
      const r = random(seed * 1e6 + 5e5 + i * PARTS + k), x = r.pick(['k', 'q']);
      const two = () => r.pick(['t.y = f.x', 't.y = f.x', 'f.x = t.y', 't.y <=> f.x', 't.y IN (f.x, f.v)', 't.w = f.x', 't.y < f.x', 't.y <= f.x', 't.y > f.x', 't.y >= f.x', 't.y BETWEEN f.x AND f.v', `t.y = '${VALUE.y(r)}'`]);
      const arm = () => r.pick([two, two, () => `(t.b = f.b AND ${two()})`, () => `(${two()} AND (t.a = f.z OR t.b = ${r.below(12)}))`, () => 't.a = f.z', () => `t.id = ${r.below(4000)}`])();
      const on = Array.from({ length: 2 + r.below(2) }, arm).join(' OR ') + (r.odds(1, 2) ? ' OR t.a = f.z' : ''), not = r.pick(['', 'NOT ']), some = `EXISTS (SELECT 1 FROM \0 t WHERE t.id < ${r.pick([40, 400, 4000])} AND (${on}))`;
      const [q, after] = r.pick([
        [`SELECT f.fid, t.id FROM f JOIN \0 t ON ${on} ORDER BY 1, 2`], [`SELECT f.fid, t.id FROM f LEFT JOIN \0 t ON ${on} ORDER BY 1, 2`],
        [`SELECT f.fid, (SELECT COUNT(*) FROM \0 t WHERE ${on}) FROM f ORDER BY 1`], [`SELECT f.fid FROM f WHERE ${not}${some} ORDER BY 1`],
        [`DELETE FROM f WHERE ${not}${some}`, 'SELECT fid FROM f ORDER BY 1'], [`DELETE t FROM f JOIN \0 t ON ${on} WHERE f.fid < 6`, 'SELECT id FROM \0 ORDER BY 1'],
        [`UPDATE f JOIN \0 t ON ${on} SET t.mark = 1`, 'SELECT id FROM \0 WHERE mark = 1 ORDER BY 1']]);
      const get = async (c, name) => { const of = s => s.replace('\0', name); try { const [a] = await c.query(of(q)); return JSON.stringify(after ? (await c.query(of(after)))[0] : a); } catch (e) { if (e.fatal) throw e; return 'error ' + e.errno; } };
      const run = async (c, name) => { if (after) await c.query('BEGIN'); const a = await get(c, name); if (after) await c.query('ROLLBACK'); return a; };
      const [[a, b], z] = await Promise.all([run(mine, x).then(async a => [a, await run(mine, 'n')]), run(theirs, 'n')]);
      const [plan] = await mine.query('EXPLAIN FORMAT=TRADITIONAL ' + (after ? `SELECT 1 FROM f JOIN ${x} t ON ${on}` : q.replace('\0', x))).catch(() => [[]]);
      t.asked++;
      t.keyed += plan.some(l => l[2] === 't' && l[6] != null) ? 1 : 0;
      if (a !== b || a !== z || a.startsWith('error')) t.wrong.push(`${ZONES[k]} ${q.replace('\0', x)}\n   keys   ${a.slice(0, 160)}\n   no key ${b.slice(0, 160)}\n   MySQL  ${z.slice(0, 160)}`);
    }
  } finally { await both('ROLLBACK').catch(() => {}); await both(`DROP DATABASE ${db}`).catch(() => {}); await Promise.all([mine.end(), theirs.end()]); }
  return t;
}
/// What an UPDATE by an OR keeps from another connection: the rows of each arm, new ones there, and no more.
async function locks(p) {
  const db = schema('orkeys') + '_l', open = () => mysql.createConnection({ host: '127.0.0.1', port: p, user: 'root' }), [a, b] = [await open(), await open()], out = [];
  try {
    for (const q of [`CREATE DATABASE ${db}`, `CREATE TABLE ${db}.t (id INT PRIMARY KEY, a INT, b INT, c INT, KEY (a), KEY (b))`, `INSERT INTO ${db}.t VALUES ${Array.from({ length: 2000 }, (_, i) => `(${i}, ${(i % 500) * 10}, ${(i % 400) * 10}, 0)`)}`]) await a.query(q);
    await b.query('SET innodb_lock_wait_timeout = 1');
    for (const w of ['c = 9 WHERE id = 7', 'c = 9 WHERE id = 99', 'a = 70 WHERE id = 300', 'b = 990 WHERE id = 300', 'c = 9 WHERE id = 300', 'a = 2005 WHERE id = 301']) {
      await a.query('BEGIN'); await b.query('BEGIN');
      await a.query(`UPDATE ${db}.t SET c = c + 1 WHERE a = 70 OR b = 990`);
      out.push(await b.query(`UPDATE ${db}.t SET ${w}`).then(() => 'free', e => (e.errno === 1205 ? 'waits' : e.message)));
      await a.query('ROLLBACK'); await b.query('ROLLBACK');
    }
  } finally { await a.query(`DROP DATABASE ${db}`); await a.end(); await b.end(); }
  return out.join();
}
(async () => {
  const [held, wanted] = await Promise.all([locks(port), locks(reference)]);
  console.log(`locks of an UPDATE by an OR: ${held}${held === wanted ? '' : ', MySQL: ' + wanted}`);
  const all = await Promise.all(Array.from({ length: PARTS }, (_, k) => part(k))), sum = f => all.reduce((n, t) => n + t[f], 0), list = f => all.flatMap(t => t[f]);
  list('wrong').slice(0, 10).forEach(w => console.log('WRONG ' + w));
  if (process.env.UNFIT) list('unfit').forEach(w => console.log('UNFIT ' + w));
  console.log(`${sum('asked')} conditions, ${sum('keyed')} read by keys, ${list('wrong').length} wrong, ${sum('errors')} errors, ${list('unfit').length} not all the same with a value that does not fit its column`);
  const joined = await Promise.all(ZONES.map((_, k) => joins(k))), total = f => joined.reduce((n, t) => n + t[f], 0), bad = joined.flatMap(t => t.wrong);
  bad.slice(0, 10).forEach(w => console.log('WRONG ' + w));
  console.log(`${total('asked')} joins and subqueries, ${total('keyed')} read by keys, ${bad.length} wrong`);
  process.exit(bad.length || total('keyed') * 5 < total('asked') || held !== wanted || list('wrong').length || sum('keyed') * 3 < sum('asked') ? 1 : 0);
})().catch(e => { console.error(e); process.exit(2); });
