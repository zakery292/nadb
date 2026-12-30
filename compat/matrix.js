// Every column type against every thing one does with a value: how often does nadb answer what MySQL answers?
//
//   node compat/matrix.js NADB_HOST:PORT MYSQL_HOST:PORT [--write "what nadb was built from"] [--types A,B] [--jobs 3] [--json FILE] [--plant] [--db NAME]
//
// Nothing here is picked by hand but the types, a few values of each and the list of operations: the statements are all
// combinations. It is a count, not a gate: it ends with 0 when it ran, whatever it found, and with 2 when it could not
// run (or, with --plant, 1 when a spoiled answer was not noticed). known.js is not consulted, nothing is excused.
// --write makes receipts/matrix.md; nobody types it. DROPS the database nadb_matrix (--db) on both.
// NADB_USER, NADB_PWD, MYSQL_USER, MYSQL_PWD (default root, none).
const fs = require('fs'), path = require('path'), mysql = require('mysql2/promise');
const args = process.argv.slice(2), opt = (n) => { const i = args.indexOf(n); return i < 0 ? null : args[i + 1]; };
const DB = opt('--db') || 'nadb_matrix', plant = args.includes('--plant');
const at = (a, user, password) => { const [host, port] = (a || '').split(':'); return { host, port: Number(port), user: user || 'root', password: password || '', charset: 'utf8mb4', dateStrings: true, supportBigNumbers: true, bigNumberStrings: true, jsonStrings: true }; };
const servers = { nadb: at(args[0], process.env.NADB_USER, process.env.NADB_PWD), mysql: at(args[1], process.env.MYSQL_USER, process.env.MYSQL_PWD) };
if (!servers.nadb.port || !servers.mysql.port || !/^\w+$/.test(DB)) { console.error('matrix.js NADB_HOST:PORT MYSQL_HOST:PORT [--write BUILD] [--types A,B] [--jobs N] [--json FILE] [--plant] [--db NAME]'); process.exit(2); }

// ---- the types and their values (as they are written in an INSERT)
const texts = ["'12'", "'-3.7abc'", "'2024-02-29'", "'10:11:12.5'", "''", "'\u00c9a '", "'b'"];
const ints = (lo, hi) => ['0', '1', '12', lo, hi];
const times = (f) => ["'10:11:12.5'", "'-01:02:03'", "'838:59:59'", "'00:00:00'"].concat(f ? ["'23:59:59.999999'"] : []);
const moments = (f) => ["'2024-02-29 10:11:12'", "'2000-01-01 00:00:00'", "'2037-12-31 23:59:59'"].concat(f ? ["'2024-02-29 23:59:59.123456'", "'2024-02-29 10:11:12.5'"] : []);
const TYPES = {
  'TINYINT': ints('-128', '127'), 'TINYINT UNSIGNED': ints('2', '255'), 'SMALLINT': ints('-32768', '32767'), 'SMALLINT UNSIGNED': ints('2', '65535'),
  'MEDIUMINT': ints('-8388608', '8388607'), 'MEDIUMINT UNSIGNED': ints('2', '16777215'), 'INT': ints('-2147483648', '2147483647'), 'INT UNSIGNED': ints('20240229', '4294967295'),
  'INT(5) ZEROFILL': ints('7', '123456'), 'BIGINT': ints('-9223372036854775808', '9223372036854775807'), 'BIGINT UNSIGNED': ints('20240229101112', '18446744073709551615'),
  'DECIMAL(10,0)': ints('-9999999999', '9999999999'), 'DECIMAL(10,2)': ['0', '1.50', '-1.05', '20240229', '99999999.99'], 'DECIMAL(10,2) UNSIGNED': ['0', '1.50', '1.05', '99999999.99'],
  'DECIMAL(65,30)': ['0', '1.5', '-0.000000000000000000000000000001', '99999999999999999999999999999999999.999999999999999999999999999999'],
  'FLOAT': ['0', '1.5', '0.1', '-3.4e38', '1.17e-38', '16777216', '413491799.4'], 'FLOAT UNSIGNED': ['0', '0.1', '3.4e38'], 'FLOAT(7,3)': ['0', '1.5', '-0.1', '9999.999', '1234.5678'],
  'DOUBLE': ['0', '1.5', '0.1', '-1.7976931348623157e308', '2.2250738585072014e-308', '1e15', '123456789.12345678'], 'DOUBLE UNSIGNED': ['0', '0.1', '1e20'], 'DOUBLE(10,3)': ['0', '1.5', '-0.1', '1234567.891'],
  'BIT(1)': ["b'0'", "b'1'"], 'BIT(10)': ["b'0'", "b'110001'", "b'1111111111'"], 'BIT(64)': ['0', '49', '18446744073709551615'],
  'YEAR': ['0', '1901', '2024', '2155'], 'DATE': ["'1000-01-01'", "'2024-02-29'", "'2000-01-01'", "'9999-12-31'"],
  'TIME': times(), 'TIME(3)': times(1), 'TIME(6)': times(1),
  'DATETIME': [...moments(), "'1000-01-01 00:00:00'", "'9999-12-31 23:59:59'"], 'DATETIME(3)': moments(1), 'DATETIME(6)': [...moments(1), "'9999-12-31 23:59:59.999999'"],
  'TIMESTAMP': [...moments(), "'1970-01-01 00:00:01'"], 'TIMESTAMP(3)': moments(1), 'TIMESTAMP(6)': moments(1),
};
const CHARS = { ai_ci: 'CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci', bin: 'CHARACTER SET utf8mb4 COLLATE utf8mb4_bin', latin1: 'CHARACTER SET latin1 COLLATE latin1_swedish_ci' };
const SQL = {}; // the short name of a type, and how it is written
for (const t of Object.keys(TYPES)) SQL[t] = t;
for (const [k, c] of Object.entries(CHARS)) for (const t of ['CHAR(10)', 'VARCHAR(30)', 'TEXT']) { TYPES[`${t} ${k}`] = texts; SQL[`${t} ${k}`] = `${t} ${c}`; }
Object.assign(TYPES, {
  'BINARY(6)': ["'12'", "x'00ff'", "''", "'b'"], 'VARBINARY(30)': [...texts, "x'00ff'"], 'BLOB': [...texts, "x'00ff'"],
  'ENUM': ["'b'", "'a'", "'12'", "'2024-02-29'", "''"], 'SET': ["'a,b'", "'b'", "''", "'12'"],
  'JSON': ["'1'", "'-1.5'", "'\"12\"'", "'\"2024-02-29\"'", "'true'", "'null'", "'[1, \"a\"]'", "'{\"b\": 1, \"a\": 0.1}'"],
});
for (const t of ['BINARY(6)', 'VARBINARY(30)', 'BLOB', 'JSON']) SQL[t] = t;
SQL.ENUM = `ENUM('b','a','12','2024-02-29','') ${CHARS.ai_ci}`; SQL.SET = `SET('b','a','12','2024-02-29') ${CHARS.ai_ci}`;
const all = Object.keys(TYPES), picked = opt('--types') ? opt('--types').split(',') : all;
for (const t of picked) if (!TYPES[t]) { console.error(`no such type: ${t}; there are ${all.join(', ')}`); process.exit(2); }

// ---- the operations. A list of [operation, expression] is asked for each row; the rest once for each table.
const CASTS = ['CHAR', 'CHAR(3)', 'BINARY', 'SIGNED', 'UNSIGNED', 'DECIMAL(20,4)', 'FLOAT', 'DOUBLE', 'DATE', 'TIME', 'TIME(6)', 'DATETIME', 'DATETIME(6)', 'YEAR', 'JSON'];
const CONSTANTS = { 'a whole number': ['0', '1', '12', '-1', '20240229'], 'a decimal': ['1.5', '0.1'], 'a double': ['1.5e0', '1e-1'], 'a text': ["'12'", "'b'", "''", "'0.1'", "'2024-02-29'", "'10:11:12.5'"],
  'a date': ["DATE'2024-02-29'"], 'a time': ["TIME'10:11:12.5'"], 'a datetime': ["TIMESTAMP'2024-02-29 10:11:12'"], 'bytes': ["x'3132'", "b'1'"], 'a JSON value': ["CAST('1' AS JSON)", "CAST('\"12\"' AS JSON)"] };
const EACH = [['shown', 'v'], ['CONCAT', "CONCAT(v, '')"], ['CONCAT', "CONCAT('[', v, ']')"], ['HEX', 'HEX(v)'], ['JSON_ARRAY', 'JSON_ARRAY(v)'], ['arithmetic', 'v + 0'], ['arithmetic', '-v'], ['arithmetic', 'v / 3'],
  ...CASTS.map((c) => [`CAST AS ${c}`, `CAST(v AS ${c})`]),
  ...Object.entries(CONSTANTS).flatMap(([k, list]) => list.flatMap((x) => ['=', '<', '>'].map((o) => [`compared with ${k}`, `v ${o} ${x}`])))];
const ONCE = [['ORDER BY', (t) => `SELECT id FROM ${t} ORDER BY v, id`], ['ORDER BY', (t) => `SELECT id FROM ${t} ORDER BY v DESC, id`], ['GROUP BY', (t) => `SELECT MIN(id) i, COUNT(*) FROM ${t} GROUP BY v ORDER BY i`],
  ['DISTINCT', (t) => `SELECT COUNT(DISTINCT v) FROM ${t}`], ['DISTINCT', (t) => `SELECT DISTINCT v FROM ${t} ORDER BY v`],
  ['MIN/MAX', (t) => `SELECT MIN(v) FROM ${t}`], ['MIN/MAX', (t) => `SELECT MAX(v) FROM ${t}`], ['SUM/AVG', (t) => `SELECT SUM(v) FROM ${t}`], ['SUM/AVG', (t) => `SELECT AVG(v) FROM ${t}`]];
const HOW = ['UPDATE', 'INSERT ... SELECT', 'ALTER MODIFY'], MODES = { strict: 'STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION', "''": '' };

// ---- one connection to each server, asked the same
const show = (v) => (v === null ? 'NULL' : Buffer.isBuffer(v) ? '0x' + v.toString('hex') : String(v));
const raw = (field) => { const b = field.buffer(); if (b === null) return null; const s = b.toString('utf8'); return !/[\0-\x08\ufffd]/.test(s) && Buffer.from(s).equals(b) ? s : b; };
// What a program goes by: the type, unsigned, ENUM or SET, the character set. The rest is counted apart.
const kind = (f) => `type ${f.columnType}${f.flags & 32 ? ' unsigned' : ''}${f.flags & 256 ? ' enum' : ''}${f.flags & 2048 ? ' set' : ''}, charset ${f.characterSet}`;
const rest = (f) => `length ${f.columnLength}, digits ${f.decimals}, flags ${f.flags & (1 | 64 | 128)}`; // (not null, zerofill, binary)
// Answers that say the run itself is broken, not that the two differ: too many statements or connections, a key taken twice.
const BROKEN = [1040, 1041, 1062, 1114, 1153, 1203, 1461];
class One {
  static async open(server) {
    const o = new One(); o.c = await mysql.createConnection(servers[server]); o.c.on('error', () => {});
    await o.c.query(`USE ${DB}`);
    // (A TIME becomes a DATETIME of today: the same day and hour on both.)
    for (const s of ["SET time_zone = '+00:00'", 'SET timestamp = 1709200000', 'SET NAMES utf8mb4']) await o.c.query(s);
    return o;
  }
  async ask(sql, how) {
    try {
      const [r, f] = how === 'binary' ? await this.c.execute({ sql, rowsAsArray: true }).finally(() => this.c.unprepare({ sql, rowsAsArray: true })) : await this.c.query({ sql, rowsAsArray: true, typeCast: raw });
      return Array.isArray(r) ? { rows: r.map((x) => x.map(show).join(', ')), types: f.map(kind).join(), rest: f.map(rest).join() } : { rows: [], done: true };
    } catch (e) { if (!(e.errno > 0) || BROKEN.includes(e.errno)) throw e; return { error: e.errno, message: e.sqlMessage }; }
  }
  async must(sql) { const r = await this.ask(sql); if (r.error) throw new Error(`${sql.slice(0, 300)}: ${r.error} ${r.message}`); return r; }
}

// ---- the counts
const KEYS = ['asked', 'equal', 'differ', 'refused', 'accepted', 'stored'];
const NAMES = { asked: 'asked', equal: 'equal', differ: 'differ', refused: 'nadb refuses, MySQL answers', accepted: 'nadb answers, MySQL refuses', stored: 'WRONG VALUE STORED' };
const counts = {}, left = {}, examples = {}; let statements = 0, planted = 0, unseen = 0, turn = 0;
function count(type, op, what, sql, a, b) {
  const c = ((counts[type] ??= {})[op] ??= Object.fromEntries(KEYS.map((k) => [k, 0])));
  c.asked++; c[what]++;
  if (what !== 'equal') (examples[`${type}\t${op}`] ??= []).push({ what, sql, nadb: a, mysql: b });
}
/** Counts one answer: x and y are { value } or { error, message }. Two refusals count as equal; codes are for compare.js. */
function judge(type, op, sql, x, y, stored) {
  const verdict = (p, q) => (p.error && q.error ? 'equal' : p.error ? 'refused' : q.error ? 'accepted' : p.value === q.value ? 'equal' : stored ? 'stored' : 'differ');
  const v = verdict(x, y);
  if (plant && v === 'equal' && turn++ % 10 === 0) { planted++; if (verdict(x.error ? { value: 'planted' } : { value: x.value + '~' }, y) === 'equal') unseen++; }
  const t = (p) => (p.error ? `ERROR ${p.error}: ${p.message}` : p.value);
  count(type, op, v, sql, t(x), t(y));
  if (x.error && y.error && x.error !== y.error) (left[type] ??= { codes: 0 }).codes++;
}
const wrap = (r, i) => (r.error ? r : { value: i === undefined ? r.rows.join(' / ') : r.rows[i] ?? '(no row)' });

/** What the answer says of its columns, when both answer. */
function typed(name, sql, [x, y]) {
  if (x.error || y.error) return;
  judge(name, 'type of the answer', sql, { value: x.types }, { value: y.types });
  judge(name, 'length, digits, flags of the answer', sql, { value: x.rest }, { value: y.rest });
}

async function type(two, name, index) {
  const both = async (sql, how) => { statements += 2; return Promise.all(two.map((o) => o.ask(sql, how))); };
  const must = async (sql) => { statements += 2; return Promise.all(two.map((o) => o.must(sql))); };
  const mode = (m) => must(`SET sql_mode = '${MODES[m]}'`);
  const t = `t${index}`, op = 'stored as written';
  // The values, each by itself: what one server refuses, or stores otherwise, is counted, and not used further.
  await mode('strict'); await must(`CREATE TABLE ${t} (id INT PRIMARY KEY, v ${SQL[name]} NULL)`);
  let ids = [];
  for (const [i, x] of [...TYPES[name], 'NULL'].entries()) {
    const sql = `INSERT INTO ${t} VALUES (${i + 1}, ${x})`, w = await both(sql);
    if (w.some((r) => r.error)) { judge(name, op, sql, wrap(w[0]), wrap(w[1])); await must(`DELETE FROM ${t} WHERE id = ${i + 1}`); continue; }
    const g = await both(`SELECT v FROM ${t} WHERE id = ${i + 1}`, 'binary'); judge(name, op, sql, wrap(g[0]), wrap(g[1]), true); ids.push(i + 1);
    if (wrap(g[0]).value !== wrap(g[1]).value) { ids.pop(); await must(`DELETE FROM ${t} WHERE id = ${i + 1}`); }
  }
  // For each row: all at once, and one by one when a server refuses.
  const each = async (o, sql, how) => {
    const whole = await both(`${sql} ORDER BY id`, how);
    if (whole.every((r) => !r.error)) ids.forEach((id, i) => judge(name, o, `${sql} WHERE id = ${id}`, wrap(whole[0], i), wrap(whole[1], i)));
    else for (const id of ids) { const r = await both(`${sql} WHERE id = ${id}`, how); judge(name, o, `${sql} WHERE id = ${id}`, wrap(r[0]), wrap(r[1])); }
    if (!how) typed(name, sql, whole);
  };
  for (const [o, x] of EACH) await each(o, `SELECT ${x} FROM ${t}`);
  await each('shown, prepared', `SELECT v FROM ${t}`, 'binary');
  for (const [o, f] of ONCE) { const r = await both(f(t)); judge(name, o, f(t), wrap(r[0]), wrap(r[1])); typed(name, f(t), r); }
  for (const [j, other] of all.entries()) {
    if (other === name) continue;
    const sql = `SELECT v FROM ${t} UNION ALL SELECT v FROM o${j}`, r = await both(sql); // (o: one row of the other type)
    for (const q of r) if (q.rows) q.rows.sort();
    judge(name, 'UNION with another type', sql, wrap(r[0]), wrap(r[1]));
    typed(name, sql, r);
  }

  // Assigned to every other type. One table has a column of each, so that a pair needs no table of its own.
  const columns = (f) => all.map((x, j) => `w${j} ${f(x)} NULL`).join(', '), to = all.map((x, j) => [x, j]).filter(([x]) => x !== name);
  const rows = (list) => list.join(', ');
  for (const m of Object.keys(MODES)) {
    await mode(m);
    const u = `u${index}`, i = `i${index}`, a = `a${index}`;
    for (const x of [u, i, a]) await must(`DROP TABLE IF EXISTS ${x}`);
    await must(`CREATE TABLE ${u} (id INT PRIMARY KEY, v ${SQL[name]} NULL, ${columns((x) => SQL[x])})`); await must(`INSERT INTO ${u} (id, v) SELECT id, v FROM ${t}`);
    await must(`CREATE TABLE ${i} (id INT PRIMARY KEY, ${columns((x) => SQL[x])})`);
    // The same column 47 times over, each of them changed once.
    const made = async (x, where) => { await must(`DROP TABLE IF EXISTS ${x}`); await must(`CREATE TABLE ${x} (id INT PRIMARY KEY, ${columns(() => SQL[name])})`); await must(`INSERT INTO ${x} SELECT id, ${rows(all.map(() => 'v'))} FROM ${t}${where}`); };
    await made(a, '');
    const alone = new Set();
    for (const [other, j] of to) {
      const read = async (table, id, plus = 0) => both(`SELECT w${j} FROM ${table} WHERE id ${id === null ? `IN (${rows(ids.map((k) => k + plus))}) ORDER BY id` : `= ${id + plus}`}`, 'binary');
      const pair = async (how, sql, one, table, plus) => {
        const label = `${how} ${m === 'strict' ? 'strict' : "sql_mode ''"}`, note = (id) => `${one(id)} [${name} to ${other}, ${TYPES[name][id - 1] ?? 'NULL'}]`;
        const w = await both(sql);
        if (w.every((r) => !r.error)) { const g = await read(table, null, plus); ids.forEach((id, k) => judge(name, label, note(id), wrap(g[0], k), wrap(g[1], k), true)); return; }
        // (One of the two has taken all rows at once. They must go before each is asked for by itself.)
        if (how === HOW[1]) await must(`DELETE FROM ${table} WHERE id > ${plus} AND id < ${plus + 100}`);
        if (how === HOW[0]) await must(`UPDATE ${table} SET w${j} = NULL`);
        for (const id of ids) {
          let from = table, r;
          if (how === 'ALTER MODIFY') { from = `r${index}_${id}`; if (!alone.has(id)) { await made(from, ` WHERE id = ${id}`); alone.add(id); } r = await both(sql.replace(table, from)); } else r = await both(one(id));
          if (r.some((q) => q.error)) { judge(name, label, note(id), wrap(r[0]), wrap(r[1])); continue; }
          const g = await read(from, id, plus); judge(name, label, note(id), wrap(g[0]), wrap(g[1]), true);
        }
      };
      await pair(HOW[0], `UPDATE ${u} SET w${j} = v`, (id) => `UPDATE ${u} SET w${j} = v WHERE id = ${id}`, u, 0);
      const plus = (j + 1) * 100, ins = `INSERT INTO ${i} (id, w${j}) SELECT id + ${plus}, v FROM ${t}`;
      await pair(HOW[1], ins, (id) => `${ins} WHERE id = ${id}`, i, plus);
      const alter = `ALTER TABLE ${a} MODIFY w${j} ${SQL[other]} NULL`;
      await pair(HOW[2], alter, () => alter, a, 0);
    }
    for (const x of [u, i, a, ...[...alone].map((id) => `r${index}_${id}`)]) await must(`DROP TABLE ${x}`);
  }
  await must(`DROP TABLE ${t}`);
}

// ---- the page
const sum = (list) => list.reduce((x, c) => { for (const k of KEYS) x[k] += c[k]; return x; }, Object.fromEntries(KEYS.map((k) => [k, 0])));
const apart = (c) => c.asked - c.equal, cell = (s) => String(s).replace(/\|/g, '\\|').replace(/\s+/g, ' ').slice(0, 220);
const worth = { stored: 0, accepted: 1, differ: 2, refused: 3 };
const line = (first, c) => `| ${first} | ${KEYS.map((k) => c[k]).join(' | ')} |`, head = (first) => `| ${first} | ${KEYS.map((k) => NAMES[k]).join(' | ')} |\n|---|${'---:|'.repeat(KEYS.length)}`;
const pairs = () => Object.entries(counts).flatMap(([t, o]) => Object.entries(o).map(([op, c]) => ({ t, op, c })));
const worst = (list, n) => list.filter((p) => apart(p.c)).sort((p, q) => q.c.stored - p.c.stored || apart(q.c) - apart(p.c)).slice(0, n);
function page(build, version, seconds) {
  const list = pairs(), types = Object.keys(counts), ops = [...new Set(list.map((p) => p.op))], total = sum(list.map((p) => p.c));
  const example = (p) => { const e = [...examples[`${p.t}\t${p.op}`]].sort((x, y) => worth[x.what] - worth[y.what] || x.sql.length - y.sql.length)[0]; return `| ${p.t} | ${p.op} | ${apart(p.c)} of ${p.c.asked} | \`${cell(e.sql)}\` | ${cell(e.nadb)} | ${cell(e.mysql)} |`; };
  return `# Every type, every operation

Made by \`node compat/matrix.js\`, not by hand: ${new Date().toISOString().slice(0, 16)}Z, nadb built from ${build}, MySQL ${version}.
${types.length} column types, ${statements} statements on the two servers together, ${seconds} s.

Every number is counted from the answers. A row of an answer counts as one; so does a statement about the whole table (ORDER BY, MIN, a UNION).
Nothing is excused here: what \`known.js\` calls allowed is counted as different too, and who is right is not said.
Both refusing counts as equal; ${Object.values(left).reduce((n, x) => n + x.codes, 0)} of those had different error numbers.
"WRONG VALUE STORED" is: both took the value, and a table holds another one in nadb than in MySQL.

${head('All')}
${line('all', total)}

## By operation

${head('Operation')}
${ops.map((o) => line(o, sum(list.filter((p) => p.op === o).map((p) => p.c)))).join('\n')}

## By type

${head('Type')}
${types.map((t) => line(t, sum(Object.values(counts[t])))).join('\n')}

## Types and operations: how many are not equal, of how many

${[ops.filter((o) => !/^CAST|^compared|strict|sql_mode/.test(o)), ops.filter((o) => /^CAST/.test(o)), ops.filter((o) => /^compared/.test(o)), ops.filter((o) => /strict|sql_mode/.test(o))].filter((g) => g.length).map((g) => `| Type | ${g.join(' | ')} |\n|---|${'---:|'.repeat(g.length)}\n${types.map((t) => `| ${t} | ${g.map((o) => { const c = counts[t][o]; return c ? (apart(c) ? `**${apart(c)}** / ${c.asked}` : `0 / ${c.asked}`) : '-'; }).join(' | ')} |`).join('\n')}`).join('\n\n')}

## The worst forty, with an example each

Most wrong values stored first, then most not equal. The example is a wrong value stored if there is one.

| Type | Operation | Not equal | For example | nadb | MySQL |
|---|---|---|---|---|---|
${worst(list, 40).map(example).join('\n')}

## Not covered

Spatial types, the other TEXT and BLOB sizes, other collations and character sets, indexes on the column, zero dates, functions other than those
above, two columns compared with each other, parameters, generated columns, defaults, warnings (their number and text), and any value not in
the list at the top of \`matrix.js\`. A value that the two store differently when it is written is counted once, under "stored as written", and not used further.
`;
}

(async () => {
  const start = Date.now(), root = {}, version = {};
  for (const s of ['nadb', 'mysql']) { root[s] = await mysql.createConnection(servers[s]); version[s] = (await root[s].query('SELECT VERSION() v'))[0][0].v; }
  if (/nadb/i.test(version.mysql) || !/^[89]\./.test(version.mysql)) throw new Error('the second server is no MySQL 8 or 9: ' + version.mysql);
  for (const c of Object.values(root)) { await c.query(`DROP DATABASE IF EXISTS ${DB}`); await c.query(`CREATE DATABASE ${DB}`); }
  try {
    const first = [await One.open('nadb'), await One.open('mysql')];
    for (const o of first) for (const [j, x] of all.entries()) { await o.must(`CREATE TABLE o${j} (id INT PRIMARY KEY, v ${SQL[x]} NULL)`); await o.must(`INSERT INTO o${j} VALUES (1, ${TYPES[x][1]})`); }
    for (const o of first) o.c.destroy();
    const queue = picked.map((t) => [t, all.indexOf(t)]);
    await Promise.all(Array.from({ length: Number(opt('--jobs') || 3) }, async () => {
      const two = [await One.open('nadb'), await One.open('mysql')];
      for (let x; (x = queue.shift());) { await type(two, ...x); const c = sum(Object.values(counts[x[0]])); console.log(`${x[0]}: ${c.asked} asked, ${apart(c)} not equal, ${c.stored} wrong values stored (${Math.round((Date.now() - start) / 1000)} s)`); }
      for (const o of two) o.c.destroy();
    }));
  } finally { for (const c of Object.values(root)) await c.query(`DROP DATABASE IF EXISTS ${DB}`).catch(() => {}); }
  const total = sum(pairs().map((p) => p.c)), seconds = Math.round((Date.now() - start) / 1000);
  console.log(`\n${statements} statements in ${seconds} s. ${KEYS.map((k) => `${NAMES[k]}: ${total[k]}`).join(', ')}`);
  for (const p of worst(pairs(), 10)) console.log(`  ${p.t}, ${p.op}: ${apart(p.c)} of ${p.c.asked} not equal, ${p.c.stored} wrong values stored`);
  if (opt('--json')) fs.writeFileSync(opt('--json'), JSON.stringify({ counts, examples }, null, 1));
  if (opt('--write')) {
    if (picked.length !== all.length || plant) throw new Error('--write needs all types, and no --plant');
    counts_in_order(); fs.writeFileSync(path.join(__dirname, 'receipts', 'matrix.md'), page(opt('--write'), version.mysql, seconds));
  }
  if (plant) console.log(`planted: ${planted} answers spoiled, ${unseen} not noticed`);
  process.exit(plant && (unseen || !planted) ? 1 : 0);
})().catch((e) => { console.error(e.message); process.exit(2); });
function counts_in_order() { for (const t of all) { const c = counts[t]; delete counts[t]; counts[t] = c; } }
