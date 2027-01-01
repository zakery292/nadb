// `c IS NULL OR c > 5` beside an equality, made at random: the same tables with the same keys on nadb and on MySQL 9.7.4
// (crates/nadb-sql/src/nullor.rs). Columns that may be NULL and that may not, numbers, texts, dates and moments, rising and
// falling keys; SELECT, JOIN, LEFT JOIN, UPDATE and DELETE; literal and prepared.
// Writes (also INSERT ... SELECT) have conditions beside them that some rows, or a constant, make an error.
//   node compat/null-or.js NADB_PORT MYSQL_PORT [STATEMENTS=6000] [SEED=1]      (WRITES=1: nothing but writes)
// Counted apart is also a constant that no row comes to: MySQL refuses it at once, nadb (with a key or without) does not.
// An error of nadb for a row that MySQL did not read is counted apart: whether MySQL reads it is a matter of its plan (none for `un < 0`).
// Ends with 1 if any answer is wrong, or if nadb read a whole table for more than one in fifty that MySQL reads by keys (with `g = ..`).
'use strict';
const mysql = require('mysql2/promise');
const { schema } = require('./lib/gate-db');
const [port, reference, count = 6000, seed = 1] = process.argv.slice(2).map(Number);
let state = seed >>> 0;
const next = () => { state = (state + 0x6D2B79F5) | 0; let t = Math.imul(state ^ (state >>> 15), 1 | state); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
const below = n => Math.floor(next() * n), pick = l => l[below(l.length)], odds = (a, b) => below(b) < a;
const day = () => `2024-0${1 + below(3)}-${String(1 + below(28)).padStart(2, '0')}`;
const KINDS = {
  v: ['INT', () => below(30) - 5], m: ['DECIMAL(6,2)', () => pick([-1.5, 0, 0.25, 1, 2, 7.75, 9])], s: ['VARCHAR(12)', () => pick(['', 'a', 'A', 'á', 'ab', 'b', 'b ', 'Ba', 'c', 'zz', '7'])],
  d: ['DATE', day], t: ['DATETIME', () => day() + pick([' 00:00:00', ' 12:30:00'])], y: ['TIMESTAMP', () => day() + pick([' 00:00:00', ' 12:30:00'])], b: ['VARBINARY(6)', () => pick(['', 'a', 'A', 'ab', 'z'])], u: ['BIGINT UNSIGNED', () => below(20)],
};
const COLS = Object.keys(KINDS).flatMap(k => [[k, k, true], [k + 'n', k, false]]), show = v => (v === null ? 'NULL' : typeof v === 'number' ? String(v) : `'${v}'`);
/// (Of `f` the last part of each key falls: its NULLs are the last.)
const table = desc => `id INT PRIMARY KEY, g INT NOT NULL, h INT NULL, mark INT DEFAULT 0, ${COLS.map(([n, k, free]) => `${n} ${KINDS[k][0]} ${free ? 'NULL' : 'NOT NULL'}`).join()}, ${COLS.map(([n], i) => `KEY k${n} (${i % 3 ? 'g' : 'g, h'}, ${n}${desc ? ' DESC' : ''})`).join()}, KEY single (v), KEY two (un)`;
function condition(of, values, other) {
  const [n, k] = pick(COLS), c = of + n, v = () => { if (other && odds(1, 4)) return other + pick(COLS.filter(x => x[1] === k))[0]; values.push(odds(1, 20) ? null : KINDS[k][1]()); return '?'; };
  const simple = () => pick([() => `${c} > ${v()}`, () => `${c} >= ${v()}`, () => `${c} < ${v()}`, () => `${c} <= ${v()}`, () => `${c} = ${v()}`, () => `${c} = ${v()}`, () => `${c} IN (${v()}, ${v()})`, () => `${c} BETWEEN ${v()} AND ${v()}`, () => `${v()} < ${c}`, () => `(${c} > ${v()} AND ${c} < ${v()})`, () => `${c} <=> ${v()}`])();
  const arm = () => (odds(1, 6) ? pick([() => `${of}id < ${below(200)}`, () => `(${simple()} AND ${of}id > ${below(200)})`, () => `${c} <> ${v()}`, () => '? IS NULL'.replace('?', v()), () => `${of}${pick(COLS)[0]} IS NULL`])() : simple());
  const empty = `${c} IS NULL`;
  return pick([
    () => `(${empty} OR ${arm()})`, () => `(${empty} OR ${arm()})`, () => `(${arm()} OR ${empty})`, () => `(${empty} OR ${arm()} OR ${arm()})`, () => `(${arm()} OR ${arm()})`, () => `NOT (${c} IS NOT NULL AND ${simple()})`, () => `NOT (${empty} OR ${simple()})`,
    () => `(${empty} OR ${simple()}) AND ${simple()}`, () => empty, () => `${c} IS NOT NULL`, () => `NOT (${empty})`, () => `(${c} IS NOT NULL OR ${arm()})`, () => `((${empty} OR ${arm()}) AND (${empty} OR ${arm()}))`, () => `(${of}h IS NULL OR ${of}h = ${below(4)}) AND (${empty} OR ${simple()})`,
  ])();
}
/// What is an error in a strict write: the constant, whatever is read, or the rows that reach it.
const FAILS = [() => `mark = 'x'`, () => `mark > 'x'`, () => `v <= 'x1'`, () => `un = 'x'`, () => `vn > 'x'`, () => `s = ${below(9)}`, () => `sn > 3`, () => `v / 0 > 1`, () => `un / mark > 1`];
/// The same condition with one of them in it or beside it.
function failing(values) {
  const c = pick(COLS)[0], k = KINDS[COLS.find(x => x[0] === c)[1]][1], bad = pick(FAILS)(), far = pick(['>', '<', '=', '>=']), v = () => { values.push(k()); return '?'; };
  const sure = c.length > 1 ? c : c + 'n', odd = () => pick([() => { values.push('x'); return `mark ${pick(['=', '>', '<='])} ?`; }, () => "mark = 'x'", () => 'mark > 1 / 0', () => bad])();
  return pick([
    () => `(${c} IS NULL OR (${bad} AND ${c} ${far} ${v()}))`, () => `(${c} IS NULL OR (${c} ${far} ${v()} AND ${bad}))`, () => `(${c} ${far} ${v()} OR ${c} IS NULL) AND ${bad}`, () => `${bad} AND (${c} IS NULL OR ${c} ${far} ${v()})`,
    // (No row comes to what follows `IS NOT NULL` of a column that has none.)
    () => `(${sure} IS NOT NULL OR ${odd()})`, () => `(${sure} IS NOT NULL OR ${odd()})`, () => `NOT (${sure} IS NULL AND ${odd()})`,
    () => `NOT (${c} IS NOT NULL AND (${c} ${far} ${v()} OR ${bad}))`, () => `NOT (${c} IS NOT NULL AND ${c} ${far} ${v()}) AND ${bad}`, () => `(${c} IS NULL OR ${c} ${far} ${v()} OR ${bad})`, () => `${bad} AND ${c.length > 1 ? c : c + 'n'} IS NULL`,
  ])();
}
const prefix = of => pick([`${of}g = ${below(6)} AND `, `${of}g = ${below(6)} AND `, `${of}g = ${below(6)} AND ${of}h = ${below(4)} AND `, `${of}g IN (${below(6)}, ${below(6)}) AND `, `${of}g = ${below(6)} AND ${of}h IS NULL AND `, '']);
function statement() {
  const t = pick(['r', 'f']), values = [], lit = () => `x.id < ${20 + below(60)}`;
  const kind = process.env.WRITES ? pick([4, 5, 10, 11]) : below(12), where = () => `${prefix('')}${odds(1, 3) ? failing(values) : condition('', values)}`;
  switch (kind) {
    case 0: case 1: { const on = `y.g = x.g AND ${condition('y.', values, 'x.')}`; return [`SELECT x.id, y.id FROM ${t} x JOIN ${pick(['r', 'f'])} y ON ${on} WHERE ${lit()} ORDER BY 1, 2`, values]; }
    case 2: { const on = `y.g = x.g AND ${condition('y.', values, 'x.')}`; return [`SELECT x.id, y.id FROM ${t} x LEFT JOIN ${pick(['r', 'f'])} y ON ${on} WHERE ${lit()} ORDER BY 1, 2`, values]; }
    case 3: { const on = pick(['y.id = x.id + 150', 'y.id = x.id + 150 AND y.h = x.h']); return [`SELECT x.id, y.id FROM ${t} x LEFT JOIN ${pick(['r', 'f'])} y ON ${on} WHERE ${prefix('x.')}${condition('y.', values)} ORDER BY 1, 2`, values]; }
    case 4: return [`UPDATE ${t} SET mark = mark + 1, h = 2 WHERE ${where()}`, values, t];
    case 5: return [`DELETE FROM ${t} WHERE ${where()}`, values, t];
    case 10: return [`INSERT INTO w (id, h, mark) SELECT id, h, mark FROM ${t} WHERE ${where()}`, values, 'w'];
    case 11: { const x = pick(['DELETE x FROM', 'UPDATE']); return [`${x} ${t} x JOIN ${pick(['r', 'f'])} y ON y.g = x.g AND ${condition('y.', values, 'x.')}${x === 'UPDATE' ? ' SET x.mark = 3' : ''} WHERE ${lit()}`, values, t]; }
    case 6: return [`SELECT COUNT(*), MIN(id), MAX(v), MIN(tn) FROM ${t} WHERE ${prefix('')}${condition('', values)}`, values];
    case 7: { const c = pick(COLS.filter(x => x[1] !== 's' && x[1] !== 'b'))[0], d = pick(['', ' DESC']); return [`SELECT id, ${c} FROM ${t} WHERE ${prefix('')}${condition('', values)} ORDER BY ${c}${d}, id${d}${odds(1, 2) ? ` LIMIT ${1 + below(20)}` : ''}`, values]; }
    default: return [`SELECT id FROM ${t} WHERE ${prefix('')}${condition('', values)} ORDER BY id`, values];
  }
}
(async () => {
  const open = p => mysql.createConnection({ host: '127.0.0.1', port: p, user: 'root', password: p === reference ? process.env.MYSQL_PWD : undefined, timezone: 'Z', dateStrings: true, rowsAsArray: true });
  const [mine, theirs] = await Promise.all([open(port), open(reference)]), both = q => Promise.all([mine, theirs].map(c => c.query(q)));
  const [[[[a]]], [[[b]]]] = await both('SELECT VERSION()');
  if (!/nadb/i.test(a) || b !== '9.7.4') throw Error(`unexpected versions ${a}, ${b}`);
  const db = schema('nullor'), t = { asked: 0, errors: 0, keyed: 0, whole: 0, more: 0, none: 0, wrong: [] };
  await both(`CREATE DATABASE ${db}`);
  try {
    await both(`USE ${db}`);
    const rows = Array.from({ length: 1500 }, (_, i) => `(${[i, below(6), odds(1, 4) ? null : below(4), 0, ...COLS.map(([, k, free]) => (free && odds(1, 5) ? null : KINDS[k][1]()))].map(show)})`).join();
    for (const x of ['r', 'f']) { await both(`CREATE TABLE ${x} (${table(x === 'f')})`); await both(`INSERT INTO ${x} VALUES ${rows}`); }
    for (const x of ['r', 'f']) { await mine.query(`CREATE TABLE ${x}0 (${table(false).replace(/, KEY.*/, '')})`); await mine.query(`INSERT INTO ${x}0 VALUES ${rows}`); }
    await both('CREATE TABLE w (id INT PRIMARY KEY, h INT, mark INT)');
    await theirs.query('ANALYZE TABLE r, f');
    for (let i = 0; i < count; i++) {
      if (i % 500 === 0) await both(`SET time_zone = '${pick(['+00:00', '+05:30'])}'`);
      const [q, values, written] = statement(), prepared = odds(1, 2);
      let n = 0;
      const text = q.replace(/\?/g, () => show(values[n++]));
      const ask = async c => {
        try { const [x] = prepared ? await c.execute(q, values) : await c.query(text); return written ? `${x.affectedRows} ` + JSON.stringify((await c.query(`SELECT id, h, mark FROM ${written} ORDER BY id`))[0]) : JSON.stringify(x); } catch (e) { if (e.fatal) throw e; return 'error ' + e.errno; } finally { if (prepared) c.unprepare(q); }
      };
      if (written) await both('BEGIN');
      const [x, y] = await Promise.all([ask(mine), ask(theirs)]);
      if (written) await both('ROLLBACK');
      // MySQL refuses a constant that does not fit before it reads a row, nadb at the first row that comes to it. Does one
      // come to it where no key is used?
      let none = false;
      if (written && y === 'error 1292' && !x.startsWith('error')) {
        await mine.query('BEGIN');
        none = await mine.query(text.replace(/\b(FROM|JOIN|UPDATE) (r|f)\b/g, '$1 $20')).then(() => true, () => false);
        await mine.query('ROLLBACK');
      }
      t.asked++;
      if (y.startsWith('error')) t.errors++;
      if (none) t.none++;
      else if (x !== y && /^error (1292|1365)$/.test(x) && !y.startsWith('error') && (/\bs = \d|\bsn > 3|\bv \/ 0|\/ mark/.test(text) || written && y.startsWith('0 '))) { t.more++; if (process.env.MORE) console.log('MORE ' + text); } else if (x !== y) t.wrong.push(`${prepared ? 'prepared ' : ''}${text}\n   nadb  ${x.slice(0, 200)}\n   MySQL ${y.slice(0, 200)}`);
      if (written || i % 4 || !/\bg (=|IN)/.test(text)) continue;
      const [[p], [o]] = await both('EXPLAIN FORMAT=TRADITIONAL ' + text), by = l => l.filter(r => r[6] != null).length;
      if (by(o) === o.length) { t.keyed++; if (by(p) < p.length && !p.some(r => /join buffer|Impossible|Range checked/.test(r[11]))) { t.whole++; if (process.env.WHOLE) console.log('WHOLE ' + text); } }
    }
  } finally { await both('ROLLBACK').catch(() => {}); await both(`DROP DATABASE ${db}`).catch(() => {}); await Promise.all([mine.end(), theirs.end()]); }
  t.wrong.slice(0, 15).forEach(w => console.log('WRONG ' + w));
  console.log(`${t.asked} statements, ${t.wrong.length} wrong, ${t.errors} errors, ${t.more} refused for a row that MySQL did not read, ${t.none} not refused as no row comes to the constant; of ${t.keyed} explained that MySQL reads by keys, nadb read ${t.whole} whole`);
  process.exit(t.wrong.length || t.whole * 50 > t.keyed ? 1 : 0);
})().catch(e => { console.error(e); process.exit(2); });
