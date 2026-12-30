// A constant made by an expression has to be read in the comparison's
// domain, also when the two columns have different precisions.
'use strict';
const { schema } = require('./lib/gate-db');
const values = ["LOWER('NOPE')", "CONCAT_WS('','no','pe')", "REPLACE('noXe','X','p')", "CONCAT('no','pe')",
  "UPPER('nope')", "TRIM(' nope ')", "LEFT('nopeX',4)", "'nope'", "REVERSE('epon')", "IF(1,'nope','x')"];
const filters = ['a = NULLIF(b,@)', 'a = GREATEST(b,@)', 'a = LEAST(b,@)', 'a >= NULLIF(b,@)',
  'a <> NULLIF(b,@)', 'a = COALESCE(b,@)', 'a IN (b,@)', 'a < GREATEST(b,@)'];
const equal = ['TIME', 'DATETIME', 'DATE', 'TIMESTAMP'].map(t => [t, t]);
const precision = [['TIME', 'TIME(3)'], ['TIME(3)', 'TIME'], ['DATETIME', 'DATETIME(3)'], ['DATETIME(3)', 'DATETIME'],
  ['DATE', 'DATETIME'], ['DATETIME', 'DATE'], ['TIMESTAMP', 'DATETIME'], ['DATE', 'DATE'], ['TIME(3)', 'TIME(3)']];
const cases = [];
for (const [group, pairs] of Object.entries({ equal, precision, nested: [...equal, ...precision] })) {
  for (const [a, b] of pairs) for (const f of filters) {
    for (const x of group === 'nested' ? ["CONCAT('no',CAST('pe' AS CHAR))"] : values) {
      for (const op of ['D', 'U']) cases.push({ group, a, b, expr: f.replace('@', x), op });
    }
  }
}
const times = t => t.split('(')[0] === 'TIME' ? ['09:30', '10:00']
  : t === 'DATE' ? ['2024-05-06', '2024-05-07'] : ['2024-05-06 09:30', '2024-05-07 10:00'];

async function measure(port, reference) {
  const db = schema('constants'), out = [];
  const c = await require('mysql2/promise').createConnection({ host: '127.0.0.1', port: +port, user: 'root', timezone: 'Z' });
  let created = false, previous;
  const ids = async () => (await c.query('SELECT id FROM t ORDER BY id'))[0].map(r => r.id);
  try {
    const version = (await c.query('SELECT VERSION() AS v'))[0][0].v;
    if (reference ? version !== '9.7.4' : !/nadb/i.test(version)) throw Error('unexpected database version ' + version);
    await c.query('CREATE DATABASE ' + db);
    created = true;
    await c.query('USE ' + db);
    await c.query("SET time_zone='+00:00'");
    await c.query("SET sql_mode='STRICT_TRANS_TABLES'");
    for (const { a, b, expr, op } of cases) {
      const pair = a + '/' + b;
      if (previous !== pair) {
        if (previous) await c.query('DROP TABLE t');
        await c.query(`CREATE TABLE t (id INT PRIMARY KEY, a ${a}, b ${b})`);
        const [p, q] = times(a), [u, v] = times(b);
        await c.query('INSERT INTO t VALUES ?', [[[1, p, u], [2, p, v], [3, null, u], [4, q, null]]]);
        previous = pair;
      }
      await c.beginTransaction();
      try {
        let error = 0;
        try { await c.query((op === 'D' ? 'DELETE FROM t' : 'UPDATE t SET id=id+100') + ' WHERE ' + expr); }
        catch (e) {
          if (e.fatal || ![1264, 1265, 1292, 1411, 1525, 1690].includes(e.errno)) throw e;
          error = e.errno;
        }
        out.push([error, await ids()]);
      } finally { await c.rollback(); }
    }
    if ((await ids()).join() !== '1,2,3,4') throw Error('rows changed across rollback');
    return out;
  } finally {
    try { if (created) await c.query('DROP DATABASE ' + db); } finally { await c.end(); }
  }
}

function score([old, next, mysql], log = console.log) {
  for (const a of [old, next, mysql]) if (a.length !== cases.length) throw Error('incomplete answers');
  const groups = {};
  let failed = false;
  for (const [i, entry] of cases.entries()) {
    const replies = [old[i], next[i], mysql[i]];
    const [o, n, m] = replies.map(JSON.stringify);
    const totals = groups[entry.group] ??= { cases: 0, oldWrong: 0, newWrong: 0, worse: 0, more: 0 };
    totals.cases++;
    totals.oldWrong += o !== m;
    totals.newWrong += n !== m;
    // Both DELETE and UPDATE remove the original key. Check after errors too.
    const more = mysql[i][1].filter(k => k <= 4 && old[i][1].includes(k) && !next[i][1].includes(k));
    if (more.length) totals.more++;
    if (n !== m && (o === m || more.length)) {
      failed = true;
      totals.worse++;
      log((more.length ? 'MORE ' : 'WORSE ') + JSON.stringify([entry, more, ...replies]));
    }
  }
  log('constant functions ' + JSON.stringify(groups));
  return failed ? 1 : 0;
}

module.exports = { cases, score, measure };
if (require.main === module) {
  const ports = process.argv.slice(2);
  if (ports.length !== 3 || ports.some(v => !/^\d+$/.test(v) || +v < 1 || +v > 65535)) throw Error('expected OLD_PORT NEW_PORT MYSQL_PORT');
  Promise.all(ports.map((p, i) => measure(p, i === 2))).then(a => { process.exitCode = score(a); })
    .catch(e => { console.error(e); process.exitCode = 2; });
}
