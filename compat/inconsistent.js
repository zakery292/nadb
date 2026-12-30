// Statements to which MySQL itself has more than one answer. Not passes, and not excuses:
//
//   node compat/inconsistent.js NADB_PORT MYSQL_PORT      (127.0.0.1, root without a password, or NADB_PWD, MYSQL_PWD)
//
// Asks MySQL and nadb the same thing in every way below. The run fails (1, REVIEW) if MySQL is a version not measured before, or
// answers in any way otherwise than on file; and if nadb gives, changes or deletes any rows but the expected ones. The expected rows
// come from MySQL's manual, not from a vote among its answers; how they were found is in inconsistent.md. nadb may refuse for now:
// then no row may have changed, and each refusal is printed as what it is, a fault of nadb.
const DAY = "CASE WHEN g = 1 THEN DATE'2024-05-06' WHEN id > 4 THEN oo.b ELSE oo.b END";
const cases = [{
  id: 'case-bit-date-constant',
  // The one line of oneof-check.js this belongs to: this seed, this place, this text.
  oneof: { seed: '1235', where: '16369.1', sql: `lax: UPDATE oo SET o = o + 1 WHERE ${DAY} <= '7.0'; SELECT * FROM oo ORDER BY id` },
  // The table of parts/oneof.js as it was then, written out: this case must not change with that file.
  setup: [
    "CREATE TABLE oo (id INT PRIMARY KEY, g INT, o INT, t VARCHAR(20), i INT, u BIGINT UNSIGNED, n DECIMAL(8,2), f DOUBLE, d DATE, m DATETIME, h TIME, j JSON, b BIT(8), e ENUM('x','0','abc'), y YEAR)",
    `INSERT INTO oo VALUES (1, 1, 0, 'x', 7, 0, 0, 0, '2024-05-06', '2024-05-06 00:00:00', '00:00:00', '0', 0, '0', 2024),
      (2, 2, 0, '0', 0, 18446744073709551615, 7.00, 7, NULL, '2024-05-06 10:11:12', '10:11:12', '"x"', 55, 'x', 2020),
      (3, 1, 0, NULL, 10, 7, 9.50, 0.5, '2020-01-01', NULL, '-01:00:00', '[1]', 7, 'abc', NULL),
      (4, 2, 0, '7', NULL, 10, NULL, 1e20, '2024-05-06', '2020-01-01 00:00:00', NULL, '7', 120, NULL, 1999),
      (5, 1, 0, 'abc', -3, NULL, -3.25, NULL, '1999-12-31', '1999-12-31 23:59:59', '100:00:00', NULL, 10, '0', 0),
      (6, 2, 0, '10', 0, 9, 10, -3.25, '2024-05-07', '2024-05-07 01:02:03', '00:00:07', '"7"', NULL, 'x', 2007)`,
    'ALTER TABLE oo ADD KEY kg (g)',
  ],
  value: DAY, test: "<= '7.0'", bound: '7.0', expected: '1,2,3,5',
  mysql: {
    versions: ['8.0.45', '8.0.46', '8.4.13'],
    right: ['9.7.4'], // MySQL has repaired it there: the expected rows in every way
    rows: {
      forward: '1,2', reverse: '2,5', 'one by one': '1,2,3,5', 'by a key': '1,2,3,5', 'derived table': '1,2,3,5', prepared: '1,2', 'prepared, bound': '1,2',
      'UPDATE': '1,2', 'UPDATE reverse': '1,2', 'UPDATE one by one': '1,2,3,5', 'UPDATE prepared': '1,2',
      'DELETE': '1,2', 'DELETE reverse': '1,2', 'DELETE one by one': '1,2,3,5', 'DELETE prepared': '1,2',
    },
  },
}];

const MODES = ['', 'STRICT_TRANS_TABLES'];
const IDS = [1, 2, 3, 4, 5, 6];

// How one server answers in every way: { way: '1,2' or 'E1235' }. `touched`: ways that failed and changed rows all the same.
async function measure(c, one) {
  const out = {}, touched = [], where = `${one.value} ${one.test}`;
  const ask = async (sql, values) => {
    try { return { rows: (await (values ? c.execute(sql, values) : c.query(sql)))[0] }; } catch (e) {
      if (!e.errno) throw e;
      return { error: 'E' + e.errno };
    }
  };
  const need = async (sql) => { const r = await ask(sql); if (r.error) throw new Error(sql + ': ' + r.error); return r.rows; };
  const list = (rows) => rows.map((r) => r.id).sort((a, b) => a - b).join(',');
  const said = (r) => r.error || list(r.rows);
  await need('DROP TABLE IF EXISTS oo');
  for (const sql of one.setup) await need(sql);
  out.forward = said(await ask(`SELECT id FROM oo WHERE ${where} ORDER BY id`));
  out.reverse = said(await ask(`SELECT id FROM oo WHERE ${where} ORDER BY id DESC`));
  const single = [];
  for (const id of IDS) single.push(await ask(`SELECT id FROM oo WHERE id = ${id} AND ${where}`));
  out['one by one'] = single.find((r) => r.error)?.error || list(single.flatMap((r) => r.rows));
  out['by a key'] = said(await ask(`SELECT id FROM oo FORCE INDEX (kg) WHERE g > 0 AND ${where}`));
  out['derived table'] = said(await ask(`SELECT id FROM (SELECT id, ${one.value} v FROM oo LIMIT 99) x WHERE v ${one.test}`));
  out.prepared = said(await ask(`SELECT id FROM oo WHERE ${where}`, []));
  out['prepared, bound'] = said(await ask(`SELECT id FROM oo WHERE ${one.value} ${one.test.replace(/'.*'/, '?')}`, [one.bound]));
  for (const [name, sql] of [['UPDATE', 'UPDATE oo SET o = o + 1'], ['DELETE', 'DELETE FROM oo']]) {
    const ways = {
      '': () => ask(`${sql} WHERE ${where}`), ' reverse': () => ask(`${sql} WHERE ${where} ORDER BY id DESC`), ' prepared': () => ask(`${sql} WHERE ${where}`, []),
      ' one by one': async () => { let bad; for (const id of IDS) { const r = await ask(`${sql} WHERE id = ${id} AND ${where}`); bad ||= r.error; } return { error: bad }; },
    };
    for (const [way, run] of Object.entries(ways)) {
      await need('BEGIN');
      const r = await run(), left = await need('SELECT id, o FROM oo');
      const changed = name === 'UPDATE' ? list(left.filter((x) => x.o !== 0)) : IDS.filter((id) => !left.some((x) => x.id === id)).join(',');
      await need('ROLLBACK');
      if (r.error && changed) touched.push(`${name}${way}: ${changed}`);
      out[name + way] = r.error || changed;
    }
  }
  await need('DROP TABLE oo');
  return { out, touched };
}

/// What is to be said of one case: { review: [...], wrong: [...], refused: [...] }.
function judge(one, version, mode, mysql, nadb) {
  const review = [], wrong = [], refused = [], at = (way) => `${one.id} (sql_mode '${mode}') ${way}`;
  const right = one.mysql.right.includes(version), file = (way) => (right && way in one.mysql.rows ? one.expected : one.mysql.rows[way]);
  if (!right && !one.mysql.versions.includes(version)) review.push(`${one.id}: MySQL ${version} was not measured before`);
  for (const way of new Set([...Object.keys(one.mysql.rows), ...Object.keys(mysql.out)])) {
    if (mysql.out[way] !== file(way)) review.push(`${at(way)}: MySQL has ${mysql.out[way]}, on file ${file(way)}`);
  }
  for (const way of Object.keys(one.mysql.rows)) {
    const is = nadb.out[way];
    if (is === 'E1235') refused.push(at(way)); else if (is !== one.expected) wrong.push(`${at(way)}: nadb has ${is}, expected ${one.expected}`);
  }
  nadb.touched.forEach((t) => wrong.push(`${at(t)} changed by a statement nadb refused`));
  return { review, wrong, refused };
}

// A timestamp arm has the same bytes on each row. On 9.7.4 sorting
// can change those bytes after the BIT arm has supplied a value.
const { isDeepStrictEqual } = require('node:util');
const stamp = "TIMESTAMP'2024-05-06 00:00:00'";
const hex = '323032342D30352D30362030303A30303A3030';
const stampFirst = `CASE g WHEN 1 THEN ${stamp} WHEN 2 THEN oo.b END`;
const bitFirst = `CASE g WHEN 1 THEN oo.b WHEN 2 THEN ${stamp} END`;
const ordered = ids => ({ rows: ids.map(id => [id]), types: ['int'], names: ['id'] });
const ranked = ranks => ({ rows: ranks.map((rank, i) => [i + 1, String(rank)]), types: ['int', 'int unsigned'], names: ['id', 'k'] });
const sorts = [
  {
    seed: '1235', where: '3473.0', version: '9.7.4', key: stampFirst,
    sql: `strict: SELECT id FROM oo ORDER BY ${stampFirst}, id`,
    bytes: [hex, '37', hex, '78', hex, null],
    mysql: ordered([6, 1, 2, 3, 4, 5]), expected: ordered([6, 1, 3, 5, 2, 4]),
  },
  {
    seed: '1235', where: '10832.0', version: '9.7.4', key: bitFirst,
    sql: `strict: SELECT id, DENSE_RANK() OVER (ORDER BY ${bitFirst}) k FROM oo ORDER BY id`,
    bytes: ['00', hex, '07', hex, '0A', hex],
    mysql: ranked([1, 5, 2, 3, 4, 5]), expected: ranked([1, 4, 2, 4, 3, 4]),
  },
];

// Use the original six rows without a secondary index. Verify the
// unsorted bytes independently of each engine's order and rank.
async function checkSorts(n, m, version) {
  const active = sorts.filter(s => s.version === version);
  if (!active.length) return 0;
  for (const c of [n, m]) {
    await c.query("SET sql_mode = 'STRICT_TRANS_TABLES'");
    await c.query('DROP TABLE IF EXISTS oo');
    for (const sql of cases[0].setup.slice(0, 2)) await c.query(sql);
  }
  let bad = 0;
  for (const s of active) {
    console.log(`MYSQL INCONSISTENT, not a pass: oneof/${s.seed}/${s.where}, MySQL ${version}`);
    for (const [name, c, want] of [['MySQL', m, s.mysql], ['nadb', n, s.expected]]) {
      const [plain] = await c.query(`SELECT id, HEX(${s.key}) AS h FROM oo`);
      const bytes = plain.sort((a, b) => a.id - b.id).map(r => r.h);
      const [result] = await c.query(s.sql.slice('strict: '.length));
      const rows = result.map(r => want.names.map(k => k === 'k' && r[k] != null ? String(r[k]) : r[k]));
      console.log(`  ${name} bytes ${JSON.stringify(bytes)}, sorted ${JSON.stringify(rows)}`);
      if (!isDeepStrictEqual(bytes, s.bytes) || !isDeepStrictEqual(rows, want.rows)) {
        console.log(`${c === m ? 'REVIEW' : 'WRONG'} ${name} expected bytes ${JSON.stringify(s.bytes)}, sorted ${JSON.stringify(want.rows)}`);
        bad++;
      }
    }
  }
  return bad;
}

// Match the original refusal only on the UPDATE. A sort requires
// both complete answers, including types and column names.
function listed(seed, where, sql, reply, mysql, version) {
  const same = s => s.seed === seed && s.where === where && s.sql === sql;
  return cases.find(c => same(c.oneof) && reply?.error === 1235)
    || sorts.find(s => same(s) && s.version === version && isDeepStrictEqual(reply, s.expected) && isDeepStrictEqual(mysql, s.mysql));
}

async function main([nadbPort, mysqlPort]) {
  const { createConnection } = require('mysql2/promise');
  const open = async (port, password) => createConnection({ host: '127.0.0.1', port: Number(port), user: 'root', password: password || '', dateStrings: true });
  const n = await open(nadbPort, process.env.NADB_PWD), m = await open(mysqlPort, process.env.MYSQL_PWD), db = 'nadb_inconsistent';
  let bad = 0;
  try {
    const [[{ v }]] = await m.query('SELECT VERSION() v'), version = v.split('-')[0];
    for (const c of [n, m]) for (const sql of [`DROP DATABASE IF EXISTS ${db}`, `CREATE DATABASE ${db}`, `USE ${db}`]) await c.query(sql);
    for (const one of cases) for (const mode of MODES) {
      for (const c of [n, m]) await c.query(`SET sql_mode = '${mode}'`);
      const mysql = await measure(m, one), nadb = await measure(n, one), r = judge(one, version, mode, mysql, nadb);
      const ways = Object.entries(mysql.out), answers = new Map();
      for (const [way, rows] of ways) answers.set(rows, [...(answers.get(rows) || []), way]);
      console.log(`${answers.size > 1 ? 'MYSQL INCONSISTENT' : 'MYSQL INCONSISTENT IN OTHER VERSIONS'}, not a pass: ${one.id}, MySQL ${version}, sql_mode '${mode}', expected ${one.expected}`);
      for (const [rows, by] of answers) console.log(`  MySQL ${rows}: ${by.join('; ')}`);
      console.log(`  nadb: ${ways.length - r.refused.length - r.wrong.length} of ${ways.length} ways as expected, ${r.refused.length} refused (a fault of nadb), ${r.wrong.length} WRONG`);
      r.wrong.forEach((x) => console.log('WRONG ' + x));
      r.review.forEach((x) => console.log('REVIEW ' + x));
      bad += r.wrong.length + r.review.length;
    }
    bad += await checkSorts(n, m, version);
    for (const c of [n, m]) await c.query(`DROP DATABASE ${db}`);
  } finally { await Promise.allSettled([n.end(), m.end()]); }
  return bad ? 1 : 0;
}

module.exports = { cases, judge, listed, sorts, checkSorts };
if (require.main === module) main(process.argv.slice(2)).then((code) => { process.exitCode = code; }).catch((e) => { console.error('NOT MEASURED:', e.message); process.exitCode = 2; });
