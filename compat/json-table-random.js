// JSON_TABLE with random documents, columns and clauses, on MySQL 9.7.4 and
// on nadb: the rows, the types and the errors are to be the same.
//   node compat/json-table-random.js MYSQL_PORT NADB_PORT [--seed N] [--n N] [--db NAME] [-v]
// Both on this machine, root without a password. Makes the database NAME
// (w_json_random) and drops it. A seed gives the same statements again.
// Not asked, as nadb is known to do otherwise (docs/10, docs/known-faults.md):
// a DEFAULT or, with ERROR ON ERROR, a value that is no member of its ENUM, numbers of 20 digits as a TIME,
// and texts like '0.125' as a date.
'use strict';
const mysql = require('mysql2/promise');
const arg = (n, d) => { const i = process.argv.indexOf(n); return i < 0 ? d : process.argv[i + 1]; };
const [MY, NADB] = process.argv.slice(2, 4).map(Number);
const SEED = Number(arg('--seed', 1)), N = Number(arg('--n', 2000)), DB = arg('--db', 'w_json_random');
if (!MY || !NADB) throw Error('expected MYSQL_PORT NADB_PORT');
let state = SEED >>> 0 || 1;
const random = () => { // mulberry32
  state = (state + 0x6d2b79f5) >>> 0;
  let t = state;
  t = Math.imul(t ^ (t >>> 15), t | 1);
  t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const upTo = (n) => Math.floor(random() * n), one = (l) => l[upTo(l.length)], times = (n, f) => Array.from({ length: n }, f);
const str = (s) => "'" + s.replace(/[\\']/g, '\\$&') + "'";

const BIG = '99999999999999999999';
const VALUES = ['1', '0', '-7', '300', '2.5', '3.5', '-0.5', '1e3', '12345678901', 'true', 'false', 'null', '"1"', '"-3"', '"12 "', '" 12"', '"4.75"', '""', '"abc"', '"b"', '"a,b"', '"long text here"', '"é"',
  '"2024-02-29"', '"2023-02-29"', '"2024-02-29 10:11:12.6"', '"10:11:12"', '"25:00"', '"ab  "', '"q\\"x"', '0.25', BIG];
const TYPES = ['INT', 'TINYINT', 'BIGINT', 'BIGINT UNSIGNED', 'INT UNSIGNED', 'DECIMAL(5,2)', 'DECIMAL(10,0)', 'DOUBLE', 'FLOAT', 'VARCHAR(4)', 'VARCHAR(20)', 'CHAR(3)', 'TEXT', 'JSON', 'DATE', 'DATETIME', 'DATETIME(2)', 'TIME', 'YEAR', "ENUM('a','b')", "SET('a','b')", 'VARBINARY(4)', 'BOOLEAN'];
const NAMES = ['a', 'b', 'c', 'd'];
const value = (deep) => {
  const x = random();
  if (deep > 2 || x < 0.6) return one(VALUES);
  if (x < 0.8) return '[' + times(upTo(4), () => value(deep + 1)).join(', ') + ']';
  return '{' + NAMES.filter(() => random() < 0.6).map((n) => `"${n}": ${value(deep + 1)}`).join(', ') + '}';
};
const object = () => '{' + NAMES.filter(() => random() < 0.75).map((n) => `"${n}": ${value(1)}`).join(', ') + '}';
const path = () => '$' + one(['', '.a', '.b', '.c', '.d', '.a', '.b', '[0]', '[last]', '.a[*]', '.b[0]', '.*', '[1 to 2]', '.c.a', '**.a', '."d"', '[*]', '.b[last-1]']);
const columns = (deep, at) => times(1 + upTo(3), () => {
  const x = random(), name = 'k' + at.n++;
  if (x < 0.12) return `${name} FOR ORDINALITY`;
  if (x < 0.27 && deep < 2) return `NESTED PATH ${str(path())} COLUMNS (${columns(deep + 1, at)})`;
  if (x < 0.37) return `${name} ${one(['INT', 'VARCHAR(3)', 'DOUBLE'])} EXISTS PATH ${str(path())}`;
  const type = one(TYPES);
  const what = () => one(['NULL', 'NULL', ...(type.startsWith('ENUM') ? ["DEFAULT '1'"] : ['ERROR', "DEFAULT '5'", `DEFAULT '"2020-01-01"'`]), `DEFAULT '"b"'`]);
  return `${name} ${type} PATH ${str(path())}${random() < 0.25 ? ` ${what()} ON EMPTY` : ''}${random() < 0.2 ? ` ${what()} ON ERROR` : ''}`;
}).join(', ');

const open = async (port) => {
  const c = await mysql.createConnection({ host: '127.0.0.1', port, user: 'root', rowsAsArray: true, dateStrings: true, jsonStrings: true, supportBigNumbers: true, bigNumberStrings: true, charset: 'utf8mb4_0900_ai_ci' });
  for (const q of [`DROP DATABASE IF EXISTS ${DB}`, `CREATE DATABASE ${DB}`, `USE ${DB}`, 'CREATE TABLE t (id INT PRIMARY KEY, j JSON)']) await c.query(q);
  return c;
};
const ask = async (c, q) => {
  try {
    const [rows, fields] = await c.query(q);
    return { rows: rows.map((r) => JSON.stringify(r.map((v) => (Buffer.isBuffer(v) ? v.toString('hex') : v)))), types: fields.map((f) => `${f.name} ${f.columnType}`) };
  } catch (e) {
    if (!e.errno || e.fatal) throw e;
    return { error: [e.errno, e.sqlState] };
  }
};
(async () => {
  const both = [await open(MY), await open(NADB)];
  const docs = times(40, (_, i) => `(${i}, ${random() < 0.1 ? 'NULL' : str(random() < 0.7 ? '[' + times(upTo(5), object).join(', ') + ']' : value(0))})`);
  for (const c of both) await c.query('INSERT INTO t VALUES ' + docs.join(', ').replaceAll(BIG, '99'));
  let bad = 0, asked = 0, errors = 0;
  for (let i = 0; i < N; i++) {
    const table = (doc) => `JSON_TABLE(${doc}, ${str(one(['$[*]', '$[*]', '$', path()]))} COLUMNS (${columns(0, { n: 0 })})) k`;
    const q = random() < 0.5 ? `SELECT * FROM ${table(str(random() < 0.7 ? '[' + times(1 + upTo(4), object).join(', ') + ']' : value(0)))}`
      : `SELECT t.id, k.* FROM t ${one(['JOIN', 'LEFT JOIN'])} ${table('t.j')} ON TRUE WHERE t.id BETWEEN ${upTo(40)} AND ${upTo(40)} ORDER BY t.id`;
    if (/ TIME /.test(q) && q.includes(BIG)) continue;
    asked++;
    const [want, got] = await Promise.all(both.map((c) => ask(c, q)));
    errors += !!want.error;
    if (JSON.stringify(want) === JSON.stringify(got)) continue;
    if (++bad <= (process.argv.includes('-v') ? 1e9 : 15)) {
      const at = want.rows && got.rows ? want.rows.findIndex((r, n) => r !== got.rows[n]) : -1;
      console.log(`DIFFERENT ${q}\n  MySQL ${JSON.stringify(at < 0 ? want : want.rows[at]).slice(0, 300)}\n  nadb  ${JSON.stringify(at < 0 ? got : got.rows[at] ?? null).slice(0, 300)}`);
    }
  }
  for (const c of both) { await c.query(`DROP DATABASE ${DB}`); await c.end(); }
  console.log(`${bad ? 'FAILED' : 'ok'} ${asked} statements, seed ${SEED}: ${bad} different, ${errors} errors on MySQL`);
  process.exitCode = bad ? 1 : 0;
})().catch((e) => { console.error(e); process.exit(1); });
