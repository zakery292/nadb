// LOAD DATA LOCAL INFILE with random small files and random options, on MySQL
// 9.7.4 and on nadb: the rows, the counts and info text, the warnings in
// their order and the errors are to be the same.
//   node compat/load-data-random.js MYSQL_PORT NADB_PORT [--seed N] [--files N] [--only KIND] [-v]
// Both on this machine, root without a password, local_infile ON. Makes the
// database w_load_random (--db NAME) and drops it. A seed gives the same files
// again.
//   ... --server MYSQL_FOLDER NADB_FOLDER [--copy COMMAND]
// LOAD DATA INFILE of the servers' own files: both with --secure-file-priv at
// that folder. The files are written to NADB_FOLDER; COMMAND brings them to
// MySQL if that is not the same one. It removes those of NADB_FOLDER.
'use strict';
const { Readable } = require('node:stream');
const fs = require('node:fs');
const mysql = require('mysql2/promise');

const arg = (n, d) => { const i = process.argv.indexOf(n); return i < 0 ? d : process.argv[i + 1]; };
const [MY, NADB] = process.argv.slice(2, 4).map(Number);
const SEED = Number(arg('--seed', 1)), FILES = Number(arg('--files', 400)), ONLY = arg('--only');
const DB = arg('--db', 'w_load_random'), ALL = process.argv.includes('-v');
const SERVER = process.argv.includes('--server') && process.argv.slice(process.argv.indexOf('--server') + 1).slice(0, 2);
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
const times = (n, f) => Array.from({ length: n }, f);

// name: [columns, how many fields, values it takes]
const TABLES = {
  text: ['a TEXT, b TEXT', 2, ['q', 'rr']],
  words: ["a VARCHAR(20) NOT NULL, b VARCHAR(20) NOT NULL DEFAULT 'zz', c VARCHAR(20)", 3, ['q', 'rr']],
  ints: ['a INT, b INT NOT NULL, c INT DEFAULT 7', 3, ['1', '-5', '42']],
  dates: ["a DATE, b DATE NOT NULL, c DATE DEFAULT '2020-01-01'", 3, ['2024-02-03', '2020-12-31']],
  enums: ["a ENUM('a','b'), b ENUM('a','b') NOT NULL, c ENUM('a','b') DEFAULT 'b'", 3, ['a', 'b']],
  mixed: ["a INT NOT NULL, b VARCHAR(3), c DATE NOT NULL, d ENUM('x','y') NOT NULL", 4, ['1', 'x', '2024-02-03']],
  numbers: ['a DECIMAL(5,2) NOT NULL, b DOUBLE, c DATETIME NOT NULL, d TINYINT UNSIGNED NOT NULL', 4, ['1.25', '7', '2024-02-03']],
  made: ['a INT NOT NULL, g INT AS (a + 1) STORED, b VARCHAR(5)', 3, ['1', '23']],
  keyed: ['a INT NOT NULL PRIMARY KEY, b VARCHAR(5)', 2, ['1', '2', '3']],
  checked: ['a INT CHECK (a > 1), b VARCHAR(5)', 2, ['1', '2', '5']],
  bytes: ['a VARBINARY(6) NOT NULL, b BLOB', 2, ['q', 'rr']],
  fixed: ["a INT, b CHAR(3) CHARACTER SET latin1 NOT NULL, c DATE, d INT DEFAULT 7", 4, []],
};
const VIEWS = { seen: ['words', 'SELECT a, c, b FROM words', 3], some: ['ints', 'SELECT b AS n, a FROM ints', 2] };
const ODD = ['', '\\N', 'NULL', '""', '"1"', 'abc', '2024-13-01', '999999999999', 'a', 'x', '1.5', ' 3', '12abc', '0', '0000-00-00', '2024-02-03', 'y', '"NULL"', '-', '\xe9', '2024-02-03 10:11:12'];

const quote = (s) => "'" + s.replace(/[\\'\n\r\t]/g, (c) => ({ '\n': '\\n', '\r': '\\r', '\t': '\\t' }[c] || '\\' + c)) + "'";

function make() {
  const kinds = [...Object.keys(TABLES), ...Object.keys(VIEWS)];
  const into = ONLY || one(kinds);
  const view = VIEWS[into], base = view ? view[0] : into;
  const width = view ? view[2] : TABLES[base][1], good = TABLES[base][2];
  const fixed = into === 'fixed';
  const field = fixed ? '' : one([',', ',', '\t', '||']), close = fixed ? '' : one(['"', '"', '']);
  const escape = one(['"', '\\', '', '\\']), line = one(['\n', '\n', '\r\n', '\n', '|\n']);
  const charset = one(['utf8mb4', 'utf8mb4', 'latin1', 'binary']);
  const how = one(['', 'IGNORE ', 'REPLACE ']), mode = one(['', 'STRICT_TRANS_TABLES', 'STRICT_TRANS_TABLES,NO_ZERO_DATE,NO_ZERO_IN_DATE']);
  const start = random() < 0.1 ? '>' : '';
  let sql = `LOAD DATA LOCAL INFILE 'rows' ${how}INTO TABLE ${into} CHARACTER SET ${charset} FIELDS TERMINATED BY ${quote(field)}`;
  if (close) sql += one([' OPTIONALLY', '', '']) + ' ENCLOSED BY ' + quote(close);
  sql += ` ESCAPED BY ${quote(escape)} LINES `;
  if (start) sql += `STARTING BY ${quote(start)} `;
  sql += `TERMINATED BY ${quote(line)}`;
  if (random() < 0.15) sql += ` IGNORE ${1 + upTo(2)} LINES`;
  let fields = width;
  if (!fixed && !view && random() < 0.2) {
    const names = TABLES[base][0].split(', ').map((c) => c.split(' ')[0]).filter((c) => c !== 'g');
    if (random() < 0.5) sql += ` (${names.join(',')},@v)`;
    else sql += ` (${[...names].reverse().join(',')})`;
    fields = names.length + (sql.endsWith('@v)') ? 1 : 0);
  }
  let data = '';
  if (fixed) {
    const cell = [11, 3, 10, 11];
    data = times(1 + upTo(4), () => cell.slice(0, one([4, 4, 4, 3, 2])).map((w, i) => one([['1', '-42', 'x', ''], ['abc', 'd', '\\N', 'e\\'], ['2024-02-03', '2024-13-01', ''], ['5', '', '12abc']][i]).padEnd(w)).join('').slice(0, one([99, 99, 99, 20, 12, 5, 0])) + one(['', '', '', 'zz'])).map((l) => start + l + line).join('');
  } else if (random() < 0.5) {
    const parts = ['"', '"', '\\', 'N', 'n', 'a', '5', 'x', field, field, line, line + start, '""', '\\N', 'NULL', '"NULL"', '\\"', '"' + field, '"' + line, '\xe9', '\\0', ' ', '\r', '|'];
    data = start + times(1 + upTo(14), () => one(parts)).join('') + one([line, '']);
  } else {
    data = times(1 + upTo(5), () => start + times(Math.max(1, fields + one([0, 0, 0, 0, -1, 1, -2])), () => {
      const v = random() < 0.5 ? one(good) : one(ODD);
      return close && !v.includes('"') && random() < 0.3 ? close + v + close : v;
    }).join(field) + one(['', '', '', '', field]) + line).join('');
    if (random() < 0.2) data = data.slice(0, -line.length);
  }
  return { into, base, sql, mode, data: Buffer.from(data, charset === 'utf8mb4' && random() < 0.9 ? 'utf8' : 'latin1') };
}

// The kind of the column a message names, and whether the warnings, rows and
// counts are the same but for what `but` changes or leaves out.
const kind = (x, text) => TABLES[x.base][0].split(', ').find((c) => c.startsWith(/column '(\w+)'/.exec(text)?.[1] + ' '))?.split(' ')[1] || '';
const sameBut = (want, got, but) => JSON.stringify(want.warnings.flatMap(but)) === JSON.stringify(got.warnings.flatMap(but));
const isEnum = (x, w) => w?.[w.length - 2] === 1265 && /^ENUM/.test(kind(x, w[w.length - 1]));
const isText = (x, w) => /CHAR|TEXT/.test(kind(x, w[w.length - 1]));
const strictReplace = (x) => x.mode && (x.sql.includes(' REPLACE ') || SERVER && !x.sql.includes(' IGNORE INTO '));

// (A zero date, or one of a year below 1000.)
const shortYear = (r) => JSON.stringify(r.rows.map((v) => v.replace(/"0\d{3}-\d\d-\d\d"/, '"0000-00-00"')).sort());

// What nadb does otherwise and says so in docs/10.
const KNOWN = [
  { name: 'value for a generated column', is: (x, want) => x.into === 'made' && want.warnings.some((w) => w[2].includes("column 'g'")) },
  { name: 'the number 0 for an ENUM in a strict REPLACE', is: (x, want, got) => strictReplace(x) && isEnum(x, got.error) && want.error?.[1] !== got.error[1] && /(^|[^\w.-])0([^\w.]|$)/.test(x.data) },
  { name: 'a date text that begins with three digits', is: (x, want, got) => x.into === 'fixed' && (want.ok && got.ok ? shortYear(want) === shortYear(got) && sameBut(want, got, (w) => w[2].includes("column 'c'") ? [] : [w]) : want.error?.[1].includes("column 'c'")) },
  { name: '4095 and 4096 for an odd delimiter in a date', is: (x, want) => want.warnings.some((w) => [4095, 4096].includes(w[1])) },
  { name: 'an ENUM text with a zero byte', is: (x, want, got) => /\\0|\0/.test(x.data) && (got.error ? isEnum(x, got.error) : want.ok && sameBut(want, got, (w) => isEnum(x, w) ? [] : [w])) },
  { name: 'line ends cut from a text: a warning, not a note', is: (x, want, got) => want.ok && got.ok && JSON.stringify([want.ok, want.rows, want.v]) === JSON.stringify([got.ok, got.rows, got.v]) && sameBut(want, got, (w) => w[1] === 1265 && isText(x, w) ? [['', ...w.slice(1)]] : [w]) },
  { name: 'the character set of an input variable', is: (x, want, got) => x.sql.includes(' latin1 ') && want.ok && want.v && JSON.stringify({ ...want, v: Buffer.from(Buffer.from(want.v, 'hex').toString('latin1')).toString('hex').toUpperCase() }) === JSON.stringify(got) },
  { name: 'line ends cut from a text in a strict REPLACE', is: (x, want, got) => strictReplace(x) && got.error?.[0] === 1406 && isText(x, got.error) && want.error?.[1] !== got.error[1] && /\s/.test(x.data) },
];
// (A value in a message: MySQL stops at a zero byte and writes \\xNN for a
// byte in binary, nadb shows it.)
const plain = (t) => t.replace(/^(Incorrect \w+ value: ')([^]*)(' for column)/, (_, a, v, b) => a + v.split(/\\x[0-9A-F]{2}|[^ ->@-~]/)[0].replace(/\.\.\.$/, '') + b);

async function open(port, folder) {
  const at = {};
  const c = await mysql.createConnection({ host: '127.0.0.1', port, user: 'root', rowsAsArray: true, dateStrings: true, infileStreamFactory: () => Readable.from(at.data.length ? [at.data] : []) });
  if (!SERVER && !Number((await c.query('SELECT @@global.local_infile'))[0][0][0])) throw Error(`local_infile is OFF on port ${port}`);
  await c.query(`DROP DATABASE IF EXISTS ${DB}`);
  await c.query(`CREATE DATABASE ${DB}`);
  await c.query(`USE ${DB}`);
  for (const [n, [cols]] of Object.entries(TABLES)) await c.query(`CREATE TABLE ${n} (${cols})`);
  for (const [n, [, as]] of Object.entries(VIEWS)) await c.query(`CREATE VIEW ${n} AS ${as}`);
  return { c, at, folder };
}

async function load({ c, at, folder }, x) {
  const r = {};
  await c.query(`SET sql_mode='${x.mode}'`);
  await c.query('SET @v=NULL');
  await c.query('BEGIN');
  at.data = x.data;
  try {
    const [ok] = await c.query(SERVER ? x.sql.replace("LOCAL INFILE 'rows'", `INFILE '${folder}/${x.file}'`) : x.sql);
    r.ok = [ok.affectedRows, ok.info, ok.warningStatus];
  } catch (e) {
    if (!e.errno || e.fatal) throw e;
    r.error = [e.errno, plain(e.sqlMessage)];
  }
  const told = (await c.query('SHOW WARNINGS'))[0].map(([a, b, t]) => [a, b, plain(t)]);
  // (After an error MySQL tells of every value of that row, nadb of the first.)
  r.warnings = r.ok ? told : told.filter((w) => w[0] === 'Error').slice(0, 1);
  r.rows = (await c.query(`SELECT * FROM ${x.base}`))[0].map((v) => JSON.stringify(v)).sort();
  // (After an error MySQL's variables have the values read so far.)
  if (r.ok) r.v = (await c.query('SELECT HEX(@v)'))[0][0][0];
  await c.query('ROLLBACK');
  return r;
}

(async () => {
  const both = [await open(MY, SERVER && SERVER[0]), await open(NADB, SERVER && SERVER[1])];
  const version = (await both[0].c.query('SELECT VERSION()'))[0][0][0];
  if (version !== '9.7.4') throw Error('the reference is MySQL 9.7.4, not ' + version);
  const found = new Map(), known = {}, all = times(FILES, (_, i) => ({ ...make(), file: `${DB}_${i}` }));
  if (SERVER) {
    for (const x of all) fs.writeFileSync(`${SERVER[1]}/${x.file}`, x.data);
    if (arg('--copy')) require('node:child_process').execSync(arg('--copy'), { stdio: 'inherit' });
  }
  for (const x of all) {
    const [want, got] = [await load(both[0], x), await load(both[1], x)];
    const what = ['ok', 'error', 'warnings', 'rows', 'v'].filter((k) => JSON.stringify(want[k]) !== JSON.stringify(got[k]));
    if (!what.length) continue;
    const why = KNOWN.find((k) => k.is(x, want, got));
    if (why) { known[why.name] = (known[why.name] || 0) + 1; continue; }
    const key = [x.into, what, want.error?.[0] || 'ok', got.error?.[0] || 'ok'].join(' ');
    const e = found.get(key) || { n: 0 };
    if (!e.x || x.data.length < e.x.data.length) Object.assign(e, { x, want, got, what });
    e.n++;
    found.set(key, e);
  }
  for (const [key, e] of [...found].sort((a, b) => b[1].n - a[1].n).slice(0, ALL ? 1e9 : 20)) {
    console.log(`DIFFERENT ${e.n}x ${key}\n  mode '${e.x.mode}' ${e.x.sql}\n  file ${JSON.stringify(e.x.data.toString('latin1'))}`);
    for (const k of e.what) console.log(`  ${k}\n    MySQL ${JSON.stringify(e.want[k])}\n    nadb  ${JSON.stringify(e.got[k])}`);
  }
  if (SERVER) for (const x of all) fs.rmSync(`${SERVER[1]}/${x.file}`);
  for (const { c } of both) { await c.query(`DROP DATABASE ${DB}`); await c.end(); }
  const n = [...found.values()].reduce((a, e) => a + e.n, 0);
  console.log(`${n ? 'FAILED' : 'ok'} ${FILES} files, seed ${SEED}: ${n} different, known differences ${JSON.stringify(known)}`);
  process.exitCode = n ? 1 : 0;
})().catch((e) => { console.error(e); process.exit(1); });
