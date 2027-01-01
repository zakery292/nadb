// Random texts written into columns of every number type, by INSERT and UPDATE,
// with and without IGNORE, strict and not, in the statement and as the
// parameter of a prepared one, on MySQL 9.7.4 and on nadb: the value, the
// warnings and the error are to be the same.
//   node compat/number-texts-random.js MYSQL_PORT NADB_PORT [--before PORT] [--seed N] [--cases N] [--kept] [-v]
// Each case runs in both forms, the prepared one made anew (--kept: once for
// all its values, and then a text past any DOUBLE has more differences). --before: an nadb of an earlier build; what
// was right there and is wrong now is a fault, known or not. All on this
// machine, root without a password. Makes the database w_number_texts and
// drops it. A seed gives the same cases again.
'use strict';
const mysql = require('mysql2/promise');

const arg = (n, d) => { const i = process.argv.indexOf(n); return i < 0 ? d : process.argv[i + 1]; };
const [MY, NADB] = process.argv.slice(2, 4).map(Number);
const SEED = Number(arg('--seed', 1)), CASES = Number(arg('--cases', 1000)), BEFORE = Number(arg('--before', 0));
const DB = 'w_number_texts', ALL = process.argv.includes('-v'), KEPT = process.argv.includes('--kept');
if (!MY || !NADB) throw Error('expected MYSQL_PORT NADB_PORT');

let state = SEED >>> 0 || 1;
const random = () => { // mulberry32
  state = (state + 0x6d2b79f5) >>> 0;
  let t = state;
  t = Math.imul(t ^ (t >>> 15), t | 1);
  t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const upTo = (n) => Math.floor(random() * n);
const one = (l) => l[upTo(l.length)];

const TYPES = ['TINYINT', 'TINYINT UNSIGNED', 'SMALLINT', 'MEDIUMINT', 'INT', 'INT UNSIGNED', 'BIGINT', 'BIGINT UNSIGNED', 'DECIMAL(5,2)', 'DECIMAL(5,2) UNSIGNED', 'DECIMAL(20,0)', 'DECIMAL(30,10)', 'DOUBLE', 'DOUBLE UNSIGNED', 'FLOAT', 'YEAR', 'BIT(8)'];
const SPACE = [' ', '  ', '\t', '\n', '\r', '\r\n', '\v', '\f', ' \n', '\n '];
const NUMBER = [() => `${upTo(10)}`, () => `${upTo(300)}`, () => `${1900 + upTo(300)}`, () => `${upTo(1e6)}.${upTo(1000)}`, () => `${upTo(40)}.5`, () => `0${upTo(100)}`, () => `.${upTo(100)}`, () => `${upTo(100)}.`,
  () => `${upTo(20)}e${upTo(4)}`, () => `${upTo(20)}.${upTo(100)}E-${upTo(4)}`, () => `1e${one([20, 39, 60, 400])}`, () => one(['127', '128', '255', '256', '32768', '8388608', '2147483647', '2147483648', '4294967296', '9223372036854775808', '18446744073709551616', '99999999999999999999', '999.995', '1000']), () => '0'];
const NONE = ['', 'x', '-', '+', '.', 'abc', 'e5', 'NULL', 'true', '0x1F', '1e', '5e+', '--1', '1,5', '1 2', '2024-02-03', '12:10:11', '\0', '\u00e9'];
const AFTER = ['x', ' x', 'abc', '.', '..1', 'e', '-', ',', '%', '\0', '\u00e9', '\nx', ' 7'];

function make() {
  let text = random() < 0.15 ? one(NONE) : one(['', '', '', '-', '-', '+']) + one(NUMBER)();
  if (random() < 0.25) text += one(AFTER);
  if (random() < 0.3) text = one(SPACE) + text;
  if (random() < 0.25) text += one(SPACE);
  const k = upTo(TYPES.length);
  const ignore = one(['', '', 'IGNORE ']), update = random() < 0.4;
  return { k, text, update, mode: one(['STRICT_TRANS_TABLES', '']), sql: update ? `UPDATE ${ignore}t${k} SET v = ? WHERE id = 1` : `INSERT ${ignore}INTO t${k} (id, v) VALUES (1, ?)` };
}

// Of warnings told twice in a row, one.
const once = (told) => JSON.stringify(told?.filter((w, i) => !i || w[2] !== told[i - 1][2]));
const codes = (r) => r.error ? [r.error[0]] : r.told.map((w) => w[1]);
const within = (r, l) => codes(r).every((c) => l.includes(c));
const at = (x, t) => TYPES[x.k].includes(t);
// What nadb does otherwise and says so in docs/known-faults.md.
const KNOWN = [
  { name: 'a date or time into a number column is refused (1235) where it would be cut', is: (x, want, got) => got.error?.[0] === 1235 && /\d[-:]\d/.test(x.text) },
  { name: 'the same warning twice', is: (x, want, got) => want.told && got.told && want.value === got.value && once(want.told) === once(got.told) },
  { name: 'a BIT column tells of a text with another code', is: (x, want, got) => at(x, 'BIT') && within(want, [1264, 1265, 1406]) && within(got, [1264, 1265, 1406]) },
  { name: '5e, with no digits after the e, is 5 without a warning in MySQL', is: (x, want, got) => at(x, 'INT') && /\de[+-]?\s*$/i.test(x.text.replace(/\.e/i, '0e')) && want.told?.length === 0 && within(got, [1265]) },
  { name: '0x1F is read as a number, MySQL stops at the x', is: (x) => /^\s*0x1F/.test(x.text) },
  { name: 'a bound fraction below zero for an UNSIGNED', is: (x, want, got, bound) => bound && at(x, 'INT UNSIGNED') && /^\s*-/.test(x.text) && within(want, [1264]) && got.told?.length === 0 && Number(got.value) === 0 },
  { name: 'a number past 1e81 for a DECIMAL: 1366, not 1264', is: (x, want, got) => at(x, 'DECIMAL') && /e[3-9]\d\d/i.test(x.text) && want.error?.[0] === 1366 && got.error?.[0] === 1264 },
  { name: 'a kept statement whose last texts were below zero or past 2^64', is: (x, want, got, bound) => bound && KEPT && (at(x, 'YEAR') ? /^(0+|\s.*)$/.test(x.text) : at(x, 'INT') && /^\s+-?1e400/.test(x.text)) },
  { name: 'a YEAR from a text with a sign, a fraction, an exponent or space around it', is: (x, want, got) => at(x, 'YEAR') && /[-+.e]|^\s|\s$/i.test(x.text) && within(want, [1264, 1265, 1366]) && within(got, [1264, 1265, 1366]) },
  { name: '1e 7, bound, is 10000000 in MySQL', is: (x, want, got, bound) => bound && /\de[+-]?\s+\d+\s*$/i.test(x.text) && want.told && within(got, [1265, 1366]) },
];
// (A value in a message: MySQL stops at a zero byte, nadb shows it.)
const plain = (t) => t.replace(/^(Incorrect \w+ value: ')([^]*)(' for column)/, (_, a, v, b) => a + v.split(/\\x[0-9A-F]{2}|[^ ->@-~]/)[0] + b);

async function open(port) {
  const c = await mysql.createConnection({ host: '127.0.0.1', port, user: 'root', rowsAsArray: true, supportBigNumbers: true, bigNumberStrings: true });
  await c.query(`DROP DATABASE IF EXISTS ${DB}`);
  await c.query(`CREATE DATABASE ${DB}`);
  await c.query(`USE ${DB}`);
  for (const [k, t] of TYPES.entries()) await c.query(`CREATE TABLE t${k} (id INT PRIMARY KEY, v ${t})`);
  return c;
}

async function write(c, x, bound) {
  await c.query(`SET sql_mode='${x.mode}'`);
  await c.query(`DELETE FROM t${x.k}`);
  if (x.update) await c.query(`INSERT INTO t${x.k} VALUES (1, NULL)`);
  const r = {};
  // (What a kept one has been given before decides in MySQL how it reads the next.)
  if (bound && !KEPT) c.unprepare(x.sql);
  try {
    await (bound ? c.execute(x.sql, [x.text]) : c.query(x.sql, [x.text]));
    r.told = (await c.query('SHOW WARNINGS'))[0].map(([a, b, t]) => [a, b, plain(t)]);
  } catch (e) {
    if (!e.errno || e.fatal) throw e;
    r.error = [e.errno, plain(e.sqlMessage)];
  }
  r.value = (await c.query(`SELECT v + 0 FROM t${x.k}`))[0][0]?.[0];
  return r;
}

(async () => {
  const all = [await open(MY), await open(NADB), ...(BEFORE ? [await open(BEFORE)] : [])];
  const known = new Map();
  let wrong = 0, worse = 0, same = 0;
  for (let i = 0; i < CASES; i++) {
    const x = make();
    for (const bound of [false, true]) {
      const [want, got, was] = await Promise.all(all.map((c) => write(c, x, bound)));
      const [a, b, o] = [want, got, was].map((r) => JSON.stringify(r));
      if (a === b) { same++; continue; }
      const why = KNOWN.find((k) => k.is(x, want, got, bound));
      const lost = BEFORE && a === o;
      if (lost) worse++;
      if (why) known.set(why.name, (known.get(why.name) || 0) + 1);
      else wrong++;
      if (!why || lost || ALL) console.log(`${lost ? 'WORSE ' : ''}${why ? `known (${why.name})` : 'DIFFERENT'} case ${i} ${bound ? 'prepared' : 'plain'} ${TYPES[x.k]} ${JSON.stringify(x.text)} mode '${x.mode}': ${x.sql}\n  MySQL  ${a}\n  nadb   ${b}${o && o !== b ? `\n  before ${o}` : ''}`);
    }
  }
  for (const c of all) { await c.query(`DROP DATABASE ${DB}`); await c.end(); }
  for (const [n, k] of known) console.log(`known: ${n}: ${k}`);
  console.log(`seed ${SEED}: ${same} of ${2 * CASES} the same, ${wrong} different and not known${BEFORE ? `, ${worse} right before and wrong now` : ''}`);
  process.exit(wrong || worse ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
