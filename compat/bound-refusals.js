// Values bound beside a date or time column in a prepared UPDATE or DELETE, in WHERE and in the ON of a join, on nadb and on
// MySQL 9.7.4: which rows change (crates/nadb-sql/src/bound.rs). Each statement is prepared anew, on a table without indexes
// and on one with (ti). nadb refuses more than MySQL on purpose; that is counted.
//   node compat/bound-refusals.js NADB_PORT MYSQL_PORT [OLD_PORT]
// Ends with 1 if under STRICT nadb changes a row of a statement MySQL refuses, or one more than MySQL, or refuses or answers
// otherwise with values that are plain dates and times. OLD: an older nadb; no row may change that it keeps.
// A date and time in UTC (UTC below) is plain beside one value, and refused in a range, a list of several and an outer join.
'use strict';
const mysql = require('mysql2/promise');
const { schema } = require('./lib/gate-db');
const at = s => new Date(s + 'Z');
const UTC = ['2024-05-06T09:30:00.000Z', '2024-05-06 09:30:00Z', '2024-05-06 09:30:00.000Z', '2024-05-06t09:30:00z', '2024-05-06 09:30:00 UTC'];
const day = [...UTC, '2024-05-06 09:30 UTC', '2024-05-06Z', '2024-02-31T09:30:00Z', '2024-05-06', '2024-5-6', '24-5-6', '20240506', '2024-05-06 09:30', '2024-05-06 09:30:00.1234567', '2024-05-06T09:30:00Z', '2024-05-06 09:30:00+01:00', '2024-05-06x', '2024-05-06 09:30:00x',
  '2024-05-06;', '2024-05-06 25:00:00', '2024-02-30', '2024-02-31', '2024-02-32', '2024-13-01', '2024-00-10', '2024-05-00', '2024-05-00 12:00:00', '0000-00-00', '', 'abc', '09:30:00', '2024', '1969-01-01', '9999-12-31',
  0, 99, -1, 2024, 20240506, 20240506093000, 20240231, 20241301, at('2024-05-06T09:30:00'), at('2024-05-06T00:00:00'), null];
const clock = ['09:30:00', '9:30', '-01:00:00', '09:30:00.250', '100:00:00', '839:00:00', '25:61:00', '09:30:00x', 'noon', '', '93000', '2024-05-06', '2024-05-06 09:30:00', '2024-05-06T09:30:00', '20240506', 0, 5, 99, 6000, 93000,
  8400000, 20240506, at('2024-05-06T09:30:00'), null];
const columns = { d: ['DATE', day], dt: ['DATETIME', day], dt6: ['DATETIME(6)', day], ts: ['TIMESTAMP NULL', day], tm: ['TIME', clock], tm3: ['TIME(3)', clock] };
const rows = [[1, '2024-05-06', '2024-05-06 09:30:00', '2024-05-06 09:30:00.25', '2024-05-06 09:30:00', '09:30:00', '09:30:00.250'], [2, null, null, null, null, null, null],
  [3, '2023-01-02', '2023-01-02 10:00:00', '2023-01-02 10:00:00', '2023-01-02 10:00:00', '00:00:00', '00:00:00'], [4, '2024-02-29', '2024-02-29 23:59:59', '2024-02-29 23:59:59.999999', '2024-02-29 23:59:59', '-01:00:00', '-01:00:00'],
  [5, '2024-03-01', '2024-03-01 00:00:00', '2024-03-01 00:00:00', '2024-03-01 00:00:00', '100:00:00', '100:00:00']];
const cases = [];
for (const [c, [, values]] of Object.entries(columns)) values.forEach((v, i) => {
  const other = values[(i * 7 + 3) % values.length], good = values.find(v => !/[ZzC]$/.test(v));
  for (const op of ['=', '<=>', '<>', '<', '<=', '>', '>=']) cases.push([`${c} ${op} ?`, [v]]);
  cases.push([`? > ${c}`, [v]], [`NOT (${c} = ?)`, [v]], [`${c} IN (?)`, [v]], [`id = 99 AND ${c} > ?`, [v]], [`id > 2 AND ${c} < ?`, [v]]);
  for (const w of [good, other]) for (const n of ['', 'NOT ']) cases.push([`${c} ${n}IN (?, ?)`, [v, w]], [`${c} ${n}IN (?, ?)`, [w, v]], [`${c} ${n}BETWEEN ? AND ?`, [v, w]], [`${c} ${n}BETWEEN ? AND ?`, [w, v]]);
});
const tables = { t: '', ti: Object.keys(columns).map(c => `, KEY (${c})`).join('') };
// Beside a second table, in the ON.
for (const [cond, args] of cases.slice()) if (!/^id|^NOT|^\?/.test(cond)) cases.push(['JOIN y.' + cond, args], ['LEFT y.' + cond, args]);
const statement = (t, cond, update) => {
  const [, how, on] = /^(JOIN|LEFT) (.*)$/.exec(cond) || [];
  if (!how) return `${update ? `UPDATE ${t} SET mark=1` : `DELETE FROM ${t}`} WHERE ${cond}`;
  const from = `${t} x ${how === 'LEFT' ? 'LEFT ' : ''}JOIN b y ON x.id=y.id AND ${on}`, where = how === 'LEFT' ? ' WHERE y.id IS NULL' : '';
  return update ? `UPDATE ${from} SET x.mark=1${where}` : `DELETE x FROM ${from}${where}`;
};
// What every program may send: whole dates and times, NULL.
const plain = [new Set(['2024-05-06', '2024-5-6', '20240506', '2024-05-06 09:30', 20240506]), new Set(['09:30:00', '9:30', '-01:00:00', '09:30:00.250', '100:00:00'])];
const one = cond => !/^LEFT|\?.*\?/.test(cond);
const clean = (cond, args) => args.every(v => v === null || plain[/\btm/.test(cond) ? 1 : 0].has(v) || one(cond) && UTC.includes(v));
// Older faults with plain values: NOT BETWEEN with NULL on a TIME, and a fraction beside a TIME(0). In a WHERE they change
// too few rows, in the ON of a LEFT JOIN too many.
const KNOWN = /tm3? NOT BETWEEN .*(\[null|null\])|\btm (= \?|IN \(\?\)).*\["09:30:00\.250"\]/;
const modes = { strict: 'STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO', strictonly: 'STRICT_TRANS_TABLES', loose: '' };

async function part(port, reference, k, parts) {
  const c = await mysql.createConnection({ host: '127.0.0.1', port: +port, user: 'root', timezone: 'Z' });
  const q = async (...a) => (await c.query(...a))[0];
  const version = (await q('SELECT VERSION() v'))[0].v;
  if (reference ? version !== '9.7.4' : !/nadb/i.test(version)) throw Error('unexpected version ' + version);
  const db = schema('bound') + '_' + port + '_' + k, out = [];
  await q("SET time_zone='+00:00'");
  try {
    await q('CREATE DATABASE ' + db);
    await q('USE ' + db);
    for (const [t, keys] of Object.entries({ ...tables, b: '' })) {
      await q(`CREATE TABLE ${t} (id INT PRIMARY KEY, ${Object.entries(columns).map(([n, [ty]]) => n + ' ' + ty).join(', ')}, mark INT DEFAULT 0${keys})`);
      await q(`INSERT INTO ${t} (id, d, dt, dt6, ts, tm, tm3) VALUES ?`, [rows]);
    }
    for (const [mode, m] of Object.entries(modes)) for (const t of Object.keys(tables)) {
      await q('SET sql_mode=?', [m]);
      for (let i = k; i < cases.length; i += parts) {
        const sql = statement(t, cases[i][0], (i / parts | 0) % 2);
        let error = 0;
        await q('BEGIN');
        try { await c.execute(sql, cases[i][1]); } catch (e) { if (e.fatal) throw e; error = e.errno; }
        const left = (await q(`SELECT id FROM ${t} WHERE mark=0 ORDER BY id`)).map(r => r.id).join('');
        await q('ROLLBACK');
        c.unprepare(sql);
        out.push({ mode, sql: `${sql} ${JSON.stringify(cases[i][1])}`, error, left, clean: clean(cases[i][0], cases[i][1]), utc: !one(cases[i][0]) && cases[i][1].some(v => UTC.includes(v)) });
      }
    }
  } finally { await q('DROP DATABASE IF EXISTS ' + db); await c.end(); }
  return out;
}
// The warnings of a refused EXECUTE are its own error, not also those before it.
async function warnings(port) {
  const c = await mysql.createConnection({ host: '127.0.0.1', port: +port, user: 'root' }), db = schema('boundw') + '_' + port, out = [];
  const q = async s => (await c.query(s))[0], shown = async () => out.push((await q('SHOW WARNINGS')).map(w => w.Level + w.Code).join());
  try {
    await q('CREATE DATABASE ' + db);
    await q(`CREATE TABLE ${db}.t (id INT PRIMARY KEY, d DATE)`);
    await q(`INSERT INTO ${db}.t VALUES (1, '2024-05-06')`);
    const st = await c.prepare(`DELETE FROM ${db}.t WHERE d = ?`), refused = () => st.execute(['abc']).then(() => out.push('ran'), e => out.push(e.errno));
    await q("SELECT CAST('zz' AS SIGNED)");
    await refused();
    await shown();
    for (let i = 0; i < 3; i++) await refused();
    await shown();
    await st.execute(['2020-01-01']);
    await shown();
  } finally { await q('DROP DATABASE IF EXISTS ' + db); await c.end(); }
  return out.join(' ');
}
(async () => {
  const [nadb, ref, old] = process.argv.slice(2), parts = 8;
  const all = (p, r) => p ? Promise.all([...Array(parts).keys()].map(k => part(p, r, k, parts))).then(x => x.flat()) : [];
  const [a, b, o] = await Promise.all([all(nadb, false), all(ref, true), all(old, false)]);
  if (!a.length || a.length !== b.length || old && o.length !== b.length) throw Error('incomplete');
  const more = (x, y) => [...y.left].some(r => !x.left.includes(r)), total = {}, bad = []; let known = 0;
  b.forEach((my, i) => {
    for (const [who, x] of [['nadb', a[i]], ['old', o[i]]]) if (x) {
      const extra = more(x, my);
      const what = extra ? my.error ? 'changes rows, MySQL refuses' : 'changes too many rows' : x.error && !my.error ? 'refuses, MySQL runs' : more(my, x) ? 'changes too few rows' : !x.error !== !my.error ? 'other, rows the same' : 'same';
      const t = (total[`${my.mode} ${/JOIN/.test(my.sql) ? 'join' : 'where'} ${who}`] ??= { asked: 0 });
      t.asked++; t[what] = (t[what] || 0) + 1;
    }
    const x = a[i], say = why => bad.push(`${why}: [${my.mode}] ${my.sql}: MySQL ${my.error || 'leaves ' + my.left}, nadb ${x.error || 'leaves ' + x.left}${o[i] ? `, old ${o[i].error || 'leaves ' + o[i].left}` : ''}`);
    if (o[i] && more(x, o[i])) say('MORE THAN OLD');
    else if (my.mode !== 'loose' && KNOWN.test(my.sql) && x.left !== my.left && (/LEFT JOIN/.test(my.sql) || !more(x, my))) known++;
    else if (my.mode !== 'loose' && more(x, my)) say('TOO MANY ROWS');
    else if (my.mode !== 'loose' && x.utc && !x.error) say('TAKES UTC');
    else if (my.mode !== 'loose' && x.clean && (!x.error !== !my.error || x.left !== my.left) && !(o[i] && o[i].left === x.left && !o[i].error === !x.error)) say('PLAIN VALUES');
  });
  const [ours, theirs] = await Promise.all([warnings(nadb), warnings(ref)]);
  if (ours !== theirs) bad.push(`WARNINGS: MySQL ${theirs}, nadb ${ours}`);
  console.table(total);
  console.log(`${known} known faults, ${bad.length} bad\n` + bad.slice(0, 40).join('\n'));
  process.exitCode = bad.length ? 1 : 0;
})().catch(e => { console.error(e); process.exit(2); });
