// Compare generated index range reads with MySQL 9.7.4. Use two disposable
// local servers. A fresh schema is left on each for inspection.
// node compat/index-ranges.js NADB_PORT MYSQL_PORT [statements] [seed] [lossless]
// The full run includes collation ties and prefix indexes. It reports even
// a different choice of spelling in a tie. Use lossless to test reversible keys alone.
'use strict';
const mysql = require('mysql2/promise');
const lossless = process.argv[6] === 'lossless';
const {schema} = require('./lib/gate-db');
const [port, reference, total = 6000, seed = 1] = process.argv.slice(2).map(Number);
let state = seed;
function below(n) {
  state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
  return Math.floor(state * n / 4294967296);
}
const pad = x => String(x).padStart(2, '0');
const date = n => '2024-' + pad(1 + Math.floor(n / 28)) + '-' + pad(1 + n % 28);
const text = n => "'k" + pad(n) + "'";
const fields = [
  ['INT', n => n - 30, true],
  ['BIGINT UNSIGNED', n => String(18446744073709551500n + BigInt(n)), true],
  ['DECIMAL(14,2)', n => (n - 30) + '.25', true],
  ['DOUBLE', n => (n - 30) + '.5'],
  ['YEAR', n => 1960 + n],
  ['BIT(8)', n => n],
  ['DATE', n => "'" + date(n) + "'"],
  ['DATETIME', n => "'" + date(n) + " 01:02:03'"],
  ['TIME', n => "'01:" + pad(n % 50) + ":03'"],
  ['TIMESTAMP', n => "'" + date(n) + " 02:00:00'"],
  ['VARCHAR(10) COLLATE utf8mb4_0900_bin', text],
  ['VARBINARY(8)', n => "x'00" + (n + 16).toString(16) + "00'"],
  ['VARCHAR(10)', n => "'" + (n % 2 ? 'Ä' : 'a') + pad(n >> 1) + "'"],
  ['VARCHAR(10)', text, false, '(2)'],
  ['DECIMAL(60,2)', n => '1234567890123456789012345678901234567890' + pad(n) + '.25'],
  ['INT UNSIGNED', n => n, true],
];

async function main() {
  const open = port => mysql.createConnection({host: '127.0.0.1', port, user: 'root', rowsAsArray: true,
    supportBigNumbers: true, bigNumberStrings: true, dateStrings: true});
  const db = schema('ranges'), a = await open(port), b = await open(reference);
  const query = async (c, q) => (await c.query(q))[0];
  const both = q => Promise.all([query(a, q), query(b, q)]);
  let wrong = 0, plans = 0, covers = 0;
  const counts = {};
  try {
    const [mine, theirs] = await both('SELECT VERSION()');
    if (!/nadb/i.test(mine[0][0]) || theirs[0][0] !== '9.7.4') throw Error('unexpected database versions');
    await both('CREATE DATABASE ' + db);
    await both('USE ' + db);
    await both("SET time_zone = '+00:00'");
    await both('CREATE TABLE target (id INT PRIMARY KEY, v INT DEFAULT 0)');
    await both('INSERT INTO target(id) VALUES ' + Array.from({length: 64}, (_, i) => '(' + i + ')'));
    const tables = [];
    for (const [type, value, numeric, prefix = ''] of fields) {
      if (lossless && (prefix || type === 'VARCHAR(10)' || type === 'DECIMAL(60,2)')) continue;
      for (const composite of [false, true]) {
        const table = 'r' + tables.length, desc = below(2) ? ' DESC' : '';
        const unique = !composite && !prefix && (numeric || type === 'DATE');
        const parts = (composite ? 'b, ' : '') + 'k' + prefix + desc;
        await both('CREATE TABLE ' + table + ' (id INT, b INT, k ' + type + ' NULL, payload INT, PRIMARY KEY (id' +
          (composite ? ' DESC, b' : '') + '), ' + (unique ? 'UNIQUE ' : '') + 'KEY probe (' + parts + '))');
        const rows = Array.from({length: unique ? 64 : 192}, (_, i) =>
          '(' + [i, below(4), below(8) === 0 ? 'NULL' : value(unique ? i : below(64)), below(9000)] + ')');
        await both('INSERT INTO ' + table + ' VALUES ' + rows);
        tables.push({table, composite, value, numeric});
      }
    }
    // The transaction tracks the rows a SELECT reads. EXPLAIN itself is
    // a SHOW and must still describe the SELECT in this transaction.
    const plan = 'EXPLAIN FORMAT=TRADITIONAL SELECT SUM(k) FROM ' + tables[0].table +
      ' FORCE INDEX (probe) WHERE k BETWEEN -10 AND 10';
    const covered = async () => (await query(a, plan)).some(row => /Using index(?:;|$)/.test(row[11]));
    const ordinary = await covered();
    await query(a, "SET SESSION transaction_isolation='SERIALIZABLE'");
    await query(a, 'BEGIN');
    try {
      if (await covered()) throw Error('SERIALIZABLE read advertised as covered');
    } finally {
      await query(a, 'ROLLBACK');
      await query(a, "SET SESSION transaction_isolation='REPEATABLE-READ'");
    }
    if (await covered() !== ordinary) throw Error('plan did not recover after ROLLBACK');
    function canonical(rows, ordered) {
      const values = rows.map(row => JSON.stringify(row.map(x =>
        x == null ? null : Buffer.isBuffer(x) ? 'bytes:' + x.toString('hex') : String(x))));
      return JSON.stringify(ordered ? values : values.sort());
    }
    for (let i = 0; i < total; ++i) {
      const {table, composite, value, numeric} = tables[below(tables.length)];
      function term() {
        const x = below(56), lo = value(x), hi = value(x + 1 + below(7));
        switch (below(6)) {
          case 0: return 'k IN (' + [lo, hi, lo, 'NULL', value(below(64))] + ')';
          case 1: return 'k IS NULL';
          case 2: return 'k = ' + lo;
          case 3: return '(k > ' + lo + ' AND k <= ' + hi + ')';
          default: return 'k BETWEEN ' + lo + ' AND ' + hi;
        }
      }
      const cond = Array.from({length: below(2) ? 1 : 2 + below(5)}, term).join(' OR ');
      const from = ' FROM ' + table + ' FORCE INDEX (probe) WHERE ' + (composite ? 'b=' + below(4) + ' AND ' : '') + '(' + cond + ')';
      const key = composite ? 'b,k' : 'k';
      const sum = numeric ? 'k' : 'id';
      const group = below(4) === 0;
      const kind = below(15);
      let stmt, tx = false, write = false;
      if (kind < 8) {
        const fn = ['COUNT(k)', 'COUNT(*)', 'SUM(' + sum + ')', 'AVG(' + sum + ')', 'MIN(k)', 'MAX(k)', 'COUNT(DISTINCT k)', 'MIN(id),MAX(id)'][kind];
        stmt = 'SELECT ' + (group ? key + ',' : '') + fn + from + (group ? ' GROUP BY ' + key : '');
      } else if (kind === 8) {
        stmt = 'SELECT EXISTS(SELECT 1' + from + ')';
      } else if (kind < 13) {
        tx = kind === 12;
        stmt = 'SELECT id,' + key + (kind === 11 ? ',payload' : '') + from +
          (kind === 10 ? ' ORDER BY k DESC,id LIMIT ' + (1 + below(10)) : '') + (tx ? ' FOR UPDATE' : '');
      } else {
        tx = write = true;
        stmt = (kind === 13 ? 'UPDATE target SET v=v+1' : 'DELETE FROM target') + ' WHERE id IN (SELECT id' + from + ')';
      }
      counts[kind] = (counts[kind] || 0) + 1;
      if (i % 7 === 0) {
        const plan = await query(a, 'EXPLAIN FORMAT=TRADITIONAL ' + stmt);
        if (tx && plan.some(row => /Using index(?:;|$| )/.test(row[11]))) {
          throw Error('locking read or write advertised as covered: ' + stmt);
        }
        if (!tx) plans++;
        if (plan.some(row => /Using index(?:;|$)/.test(row[11]))) covers++;
      }
      if (tx) await both('BEGIN');
      let got = await both(stmt);
      if (write) got = await both('SELECT * FROM target');
      if (tx) await both('ROLLBACK');
      const answers = got.map(rows => canonical(rows, kind === 10));
      if (answers[0] !== answers[1]) {
        if (++wrong <= 10) console.log(JSON.stringify({i, stmt, got: answers}));
      }
    }
    console.log({db, seed, total, lossless, counts, plans, covers, wrong});
    if (wrong) process.exitCode = 1;
  } finally {
    await Promise.all([a.end(), b.end()]);
  }
}
main().catch(e => { console.error(e.sql, e.message); process.exit(1); });
