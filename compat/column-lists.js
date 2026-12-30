// A column in an IN list can change both its comparison and when a
// conversion is attempted. Run only against throwaway local servers.
// node compat/column-lists.js OLD_PORT NEW_PORT MYSQL_PORT
'use strict';
const { schema } = require('./lib/gate-db');
const { assess, compact } = require('./lib/severity');

const columns = ['a', 'b', 'a3', 'd', 'e', 'dt', 'd2'];
const strings = ['nope', 'x', '', '0', '10:00', '9:30', '2024-05-06', '2024-02-31'];
const literals = [...strings.map(s => "'" + s + "'"), '0', '7', '93000', '20240506', 'NULL', '1.5', '0x05', 's', 'n', "CONCAT('no','pe')"];
const bindings = [...strings, Buffer.from([5]), null];
const create = 'CREATE TABLE t (id INT PRIMARY KEY, a TIME, b TIME, a3 TIME(3), d DATE, e DATE, dt DATETIME, d2 DATETIME, s VARCHAR(20), n INT, hit INT DEFAULT 0)';
const insert = `INSERT INTO t (id,a,b,a3,d,e,dt,d2,s,n) VALUES
 (3,'100:00:00','00:00:00','00:00:00','2024-01-01',NULL,'2024-01-01 00:00:00','2024-01-01 10:00:00','x',0),
 (4,'00:00:00','09:00:00','09:00:00','2024-05-06','2024-05-07','2024-05-06 00:00:00','2024-05-07 00:00:00','10:00',7),
 (5,'09:30:00','09:30:00','09:30:00','2024-05-06','2024-05-06','2024-05-06 00:00:00','2024-05-06 00:00:00','2024-05-06',9),
 (6,NULL,'00:00:00','00:00:00',NULL,'2024-01-01',NULL,'2024-01-01 00:00:00','',1)`;

function* plans() {
  for (const mode of ['', 'STRICT_TRANS_TABLES']) {
    for (const left of columns) for (const right of columns) if (left !== right) {
      for (const v of literals) {
        for (const expr of [`${left} IN (${right},${v})`, `${left} IN (${v},${right})`, `${left} NOT IN (${right},${v})`]) {
          for (const op of ['S', 'D', 'U']) yield { mode, group: op === 'U' ? 'update' : 'pairs', expr, op };
        }
      }
    }
    // Exercise a third clock and functions returning a clock on each row.
    for (const [probe, first, second] of [['a', 'a3', 'b'], ['b', 'a', 'a3'], ['a3', 'b', 'a']]) {
      for (const member of [first + ',' + second, `ADDTIME(${first},0)`, `IF(1,${first},${probe})`]) {
        for (const v of literals) for (const list of [member + ',' + v, v + ',' + member]) {
          for (const test of ['IN', 'NOT IN']) for (const op of ['S', 'D', 'U']) {
            yield { mode, group: 'expressions', expr: `${probe} ${test} (${list})`, op };
          }
        }
      }
    }
    if (mode) {
      // Check the losing argument as well as the result of an extremum.
      // Reversing a comparison can change whether a NULL skips conversion.
      const compare = function* (group, field, value) {
        for (const cmp of ['=', '<>', '<', '<=', '>', '>=', '<=>']) {
          for (const expr of [field + ' ' + cmp + ' ' + value, value + ' ' + cmp + ' ' + field]) {
            for (const op of ['S', 'D', 'U']) yield { mode, group, expr, op };
          }
        }
      };
      const clocks = ['a', 'b', 'a3'], dates = ['d', 'e', 'dt', 'd2'];
      for (const field of clocks) for (const other of clocks) {
        yield* compare('clock', field, `NULLIF(${other},CONCAT('no','pe'))`);
      }
      for (const field of dates) for (const other of dates) {
        for (const name of ['LEAST', 'GREATEST']) for (const v of ["''", "'0'", "'10:00'", '1.5', '0x05', 'n']) {
          yield* compare('calendar', field, `${name}(${other},${v})`);
        }
      }
    }
    // Reuse the same handles across a change of this table.
    for (const group of ['prepared', 'altered']) {
      for (const left of columns) for (const right of columns) if (left !== right) {
        for (const list of [right + ',?', '?,' + right]) for (const test of ['IN', 'NOT IN']) {
          for (const op of ['S', 'D', 'U']) for (const value of bindings) {
            yield { mode, group, expr: `${left} ${test} (${list})`, op, value };
          }
        }
      }
    }
  }
}
const cases = [...plans()];
const read = 'SELECT id FROM t ORDER BY id';
const ids = rows => rows.map(r => r.id).join(',');
async function execute(c, statements, entry) {
  const { expr, op, value } = entry;
  const sql = op === 'S' ? `SELECT id FROM t WHERE ${expr} ORDER BY id`
    : op === 'D' ? 'DELETE FROM t WHERE ' + expr : 'UPDATE t SET hit=1 WHERE ' + expr;
  if (value !== undefined && !statements.has(sql)) statements.set(sql, await c.prepare(sql));
  const write = op !== 'S';
  if (write) await c.beginTransaction();
  try {
    let reply;
    try {
      const [answer] = value === undefined ? await c.query(sql) : await statements.get(sql).execute([value]);
      reply = write ? answer.affectedRows : ids(answer);
    } catch (e) {
      // A broken connection, exhausted statement quota or missing table
      // must stop the measurement, even if it happens on every server.
      if (e.fatal || ![1264, 1265, 1292, 1411, 1525, 1690].includes(e.errno)) throw e;
      reply = 'E' + e.errno;
    }
    if (!write) return [reply];
    const [rows] = await c.query(op === 'D' ? read : 'SELECT id FROM t WHERE hit=1 ORDER BY id');
    return [reply, ids(rows)];
  } finally {
    if (write) await c.rollback();
  }
}

async function measure(port, reference) {
  const c = await require('mysql2/promise').createConnection({ host: '127.0.0.1', port: +port, user: 'root', timezone: 'Z' });
  const db = schema('lists');
  let created = false;
  const statements = new Map();
  const answers = [];
  try {
    const [[{ version }]] = await c.query('SELECT VERSION() AS version');
    if (reference ? version !== '9.7.4' : !/nadb/i.test(version)) throw Error('unexpected database version ' + version);
    await c.query('CREATE DATABASE ' + db);
    created = true;
    await c.query('USE ' + db);
    await c.query("SET time_zone='+00:00'");
    await c.query(create);
    await c.query(insert);
    let mode, group;
    for (const entry of cases) {
      if (mode !== entry.mode) {
        for (const st of statements.values()) await st.close();
        statements.clear();
        mode = entry.mode;
        await c.query('SET sql_mode=?', [mode]);
      }
      if (entry.group !== group) {
        group = entry.group;
        if (group === 'altered') await c.query('ALTER TABLE t ADD COLUMN ' + (mode ? 'y' : 'z') + ' INT');
      }
      answers.push(await execute(c, statements, entry));
    }
    if (ids((await c.query(read))[0]) !== '3,4,5,6') throw Error('rows changed across rollback');
    return answers;
  } finally {
    try { if (created) await c.query('DROP DATABASE ' + db); } finally { await c.end(); }
  }
}

// Even if both servers should have refused, never allow a new row
// to be deleted or updated. For DELETE the reply lists surviving keys.
function additionalChanges(op, values) {
  if (op === 'S') return [];
  const [old, next, mysql] = values.map(([, ids]) => new Set(ids.split(',').filter(Boolean)));
  return op === 'D' ? [...mysql].filter(id => old.has(id) && !next.has(id))
    : [...next].filter(id => !mysql.has(id) && !old.has(id));
}

function score([before, after, expected], log = console.log) {
  for (const rows of [before, after, expected]) if (rows.length !== cases.length) throw Error('incomplete answers');
  const totals = {};
  let failed = false;
  for (const [i, entry] of cases.entries()) {
    const values = [before[i], after[i], expected[i]];
    const [old, next, mysql] = values.map(JSON.stringify);
    const counts = totals[entry.group] ??= { cases: 0, old: 0, next: 0, fixed: 0, worse: 0, more: 0 };
    counts.cases++;
    counts.old += old !== mysql;
    counts.next += next !== mysql;
    if (next === mysql) { counts.fixed += old !== mysql; continue; }
    if (old === next) continue;
    const rows = v => 'rows ' + v;
    const reads = values.map(([v]) => /^E/.test(v) ? v : rows(v));
    const packets = values.map(([v]) => /^E/.test(v) ? { error: +v.slice(1) } : { done: 'ok ' + v + ' changed 0 id 0' });
    const worse = entry.op === 'S' ? compact(...reads, 'k').worse
      : assess(...packets).worse || compact(...values.map(v => rows(v[1])), 'k').worse;
    const more = additionalChanges(entry.op, values);
    if (more.length) {
      counts.more++;
      log('MORE ' + JSON.stringify([i, entry, more, ...values]));
    }
    if (more.length || worse || old === mysql) {
      counts.worse++;
      failed = true;
      log('WORSE ' + JSON.stringify([i, entry, ...values]));
    }
  }
  log('column lists ' + JSON.stringify(totals));
  return failed ? 1 : 0;
}

async function main(ports) {
  if (ports.length !== 3 || ports.some(p => !/^\d+$/.test(p) || +p < 1 || +p > 65535)) throw Error('expected OLD_PORT NEW_PORT MYSQL_PORT');
  const answers = await Promise.all(ports.map((p, i) => measure(p, i === 2)));
  return score(answers);
}

module.exports = { cases, measure, score };
if (require.main === module) main(process.argv.slice(2)).then(code => { process.exitCode = code; })
  .catch(e => { console.error(e); process.exitCode = 2; });
