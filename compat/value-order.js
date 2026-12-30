// Which rows does a kept DELETE take, when it is given values of different
// kinds in turn, and a table is changed in between? Every pair of values,
// on two versions of nadb and on MySQL:
//   node compat/value-order.js OLD_PORT NEW_PORT MYSQL_PORT[,PORT,PORT]
// (Several of MySQL: the first decides, scorecard.js counts all of them.)
// (127.0.0.1, root without a password: throwaway servers only.) newTooMany has
// to be 0: rows that the new version deletes, and the old one and MySQL keep.
// newWorse also counts refusals and under-deletes where public matched MySQL.
// Exit code: 0 no unlisted regression, 1 worse, 2 not measured.
// VALUE_ORDER_ALLOW=0.1.0 or =bound opts in to the named refusals in
// value-order-0.1.0.json or value-order-bound.json, one of them.
// EXPR='y = ?' runs one condition, every regression is printed.
let mysql;
const V = { x: 'x', one: '1', neg: '-1.5', empty: '', day: '2024-01-01', bx: Buffer.from('x'), b1: Buffer.from('1'), b15: Buffer.from('1.5'), bday: Buffer.from('2024-01-01'), i1: 1, d15: 1.5, date: new Date(Date.UTC(2024, 0, 1)), nul: null, big: 9007199254740993n };
const COLS = { y: 'INT', n: 'DECIMAL(8,2)', f: 'DOUBLE', d: 'VARCHAR(20)', a: 'DATE', m: 'TIME' };
// DECIMAL comes back with its scale, even for an integral value.
const ROWS = [[1, 0, '0.00', 0, '0', '2024-01-01', '00:00:01'], [2, -1, '-1.50', -1.5, '1', '2024-05-01', '10:00:00'], [3, 1, '1.50', 1.5, '2', null, null], [4, 10, '10.00', 1e3, '20', '2023-01-01', '-01:00:00'], [5, null, null, null, 'x', '2024-01-02', '00:00:00'], [6, 5, '5.00', 5, null, '1999-12-31', '23:59:59'], [7, 2024, '2024.00', 20240101, '2024-01-01', '2024-01-01', '20:24:00']];
// An error of a server in trouble (a lock timeout, a full disk) is no answer.
const TROUBLE = new Set([1021, 1030, 1037, 1038, 1040, 1041, 1053, 1114, 1158, 1159, 1160, 1161, 1180, 1203, 1205, 1213, 1226, 1290, 1317, 1461, 1792, 1836, 3024, 3572]);
const E = [];
for (const c of ['y', 'n', 'f', 'd']) E.push(`${c} = ?`, `${c} < ?`, `${c} <=> ?`, `${c} IN (?, 5)`, `NOT (? BETWEEN ${c} AND 5)`);
for (const [p, q] of [['y', 'd'], ['n', 'd'], ['f', 'd'], ['y', 'n'], ['d', 'y'], ['y', 'a'], ['a', 'd'], ['d', 'n'], ['d', 'f'], ['d', 'd'], ['d', '5'], ['5', 'd'], ["'a'", 'y'], ['d', 'a']]) E.push(`? BETWEEN ${p} AND ${q}`, `NOT (? BETWEEN ${p} AND ${q})`, `${p} BETWEEN ? AND ${q}`, `NOT (${p} BETWEEN ? AND ${q})`, `${p} BETWEEN ${q} AND ?`, `NOT (${p} BETWEEN ${q} AND ?)`);
for (const c of ['a', 'm']) E.push(`${c} = ?`, `${c} < ?`, `NOT (${c} >= ?)`);
// Repeating a pair across ALTER can change a comparison that a single
// preceding value leaves untouched. Preserve the order on one statement.
const T = { overflow: 8400000, stamp: '2024-01-01 10:00:00', clock: '10:00:00', zero: 0, nil: null, bad: 'x', day: '2024-01-01' };
const time = ['NULLIF(m, ?) IS NULL', 'IF(NULLIF(m, ?) IS NULL,1,0)=1', 'CASE WHEN NULLIF(m, ?) IS NULL THEN 1 ELSE 0 END=1',
  "COALESCE(NULLIF(m, ?),'00:00:00')='00:00:00'", 'IFNULL(NULLIF(m, ?),0)=0'];
const only = [...new Set([...E, ...time])].filter(e => !process.env.EXPR || e === process.env.EXPR);
function histories(e) {
  if (!time.includes(e)) return Object.keys(V).map(a => [[a], Object.keys(V), V]);
  return Object.keys(T).flatMap(a => Object.keys(T).map(b => [[a, b], [a, b], T]));
}
const { deleted } = require('./lib/after');
const { compact } = require('./lib/severity');
async function one([n, port], part, of) {
  const c = await mysql.createConnection({ host: '127.0.0.1', port, user: 'root', timezone: 'Z', dateStrings: true, supportBigNumbers: true, bigNumberStrings: true, decimalNumbers: false, rowsAsArray: true }), q = async (s) => (await c.query(s))[0], db = require('./lib/gate-db').schema('ord'), out = {};
  await q(`CREATE DATABASE ${db}`); await q(`USE ${db}`);
  for (const mode of ['STRICT_TRANS_TABLES', '']) for (const [ei, e] of only.entries()) for (const [ai, [before, after, values]] of histories(e).entries()) {
    if ((ei + ai) % of !== part) continue;
    for (const ch of ['none', 'own', 'other']) {
    await q(`SET sql_mode='${mode}'`); await q('DROP TABLE IF EXISTS t'); await q('DROP TABLE IF EXISTS o');
    await q('CREATE TABLE t (id INT PRIMARY KEY, ' + Object.entries(COLS).map((x) => x.join(' ')).join(', ') + ')');
    await q('INSERT INTO t VALUES ' + ROWS.map((r) => '(' + r.map((v) => (v === null ? 'NULL' : typeof v === 'string' ? `'${v}'` : v)).join(',') + ')').join(','));
    const read = () => q('SELECT * FROM t ORDER BY id');
    const base = await read();
    if (JSON.stringify(base) !== JSON.stringify(ROWS)) throw new Error('different input rows on ' + port);
    const st = await c.prepare(`DELETE FROM t WHERE ${e}`);
    const run = async v => {
      await q('BEGIN');
      try {
        let error;
        try { await st.execute([v]); }
        catch (x) {
          if (!(x.errno > 0) || x.fatal || TROUBLE.has(x.errno) || /\bbusy\b/i.test(x.message)) throw x;
          error = 'E' + x.errno;
        }
        return deleted(base, await read(), error);
      } finally { await q('ROLLBACK'); }
    };
    const key = label => [mode ? 'strict' : 'loose', e, before.join('>'), ch, label].join(' | ');
    for (const [i, a] of before.entries()) out[key('before ' + (i + 1))] = await run(values[a]);
    if (ch === 'own') { await q('ALTER TABLE t ADD COLUMN zz INT'); for (const row of base) row.push(null); } if (ch === 'other') await q('CREATE TABLE o (i INT)');
    for (const [i, b] of after.entries()) out[key(before.length === 1 ? b : (i + 1) + ':' + b)] = await run(values[b]);
    await st.close(); } }
  await q(`DROP DATABASE ${db}`); await c.end(); return out;
}
// Match the complete history and both answers. No exception can allow a new deletion.
function verdict([p, n, m], allow, log = console.log) {
  const gone = r => r.startsWith('E') ? [] : [...'1234567'].filter(i => !r.split('|')[0].includes(i));
  const c = { cases: 0, same: 0, bothWrong: 0, newTooMany: 0, publicTooMany: 0, bothTooMany: 0, newWorse: 0, bothWrongWorse: 0, newBetter: 0, allowed: 0 };
  const worse = [], by = {}, report = {};
  const { record, publish } = require('./absolute');
  const altered = ROWS.map(row => [...row, null]);
  for (const k of Object.keys(m)) {
    c.cases++;
    const group = k.split(' | ')[0] + ' kept DELETE';
    if (!(k in p) || !(k in n)) throw new Error('missing answer ' + k);
    record(report, group, 'OLD', [p[k]], [m[k]], true);
    record(report, group, 'NEW', [n[k]], [m[k]], true);
    if (p[k] === n[k] && p[k] !== m[k]) c.bothWrong++;
    else if (p[k] === n[k]) c.same++;
    const expected = gone(m[k]), extra = r => gone(r).filter(i => !expected.includes(i));
    const en = extra(n[k]), ep = extra(p[k]);
    if (en.length && ep.length) c.bothTooMany++;
    if (en.some(i => !ep.includes(i))) {
      c.newTooMany++;
      const [mode, expr, a, change, b] = k.split(' | ');
      (by[expr + ' | ' + change] ??= []).push(`${mode} ${a}>${b} public ${p[k]} new ${n[k]} mysql ${m[k]}`);
    }
    if (ep.some(i => !en.includes(i))) c.publicTooMany++;
    if (p[k] === n[k]) continue;
    const change = compact(p[k], n[k], m[k], 'd', k.includes(' | own | ') && !k.includes(' | before ') ? altered : ROWS);
    if (change.worse || (p[k] === m[k] && n[k] !== m[k])) {
      c.newWorse++;
      if (p[k] !== m[k]) c.bothWrongWorse++;
      const line = p[k] === m[k] ? `${k}: public and mysql ${m[k]}, new ${n[k]}` :
        `${k}: public ${p[k]}, mysql ${m[k]}, new ${n[k]} ${JSON.stringify(change)}`;
      // (Without the details of the change, which follow the three answers.)
      const named = p[k] === m[k] ? line : `${k}: public ${p[k]}, mysql ${m[k]}, new ${n[k]}`;
      if (allow && n[k] === 'E1292' && allow.cases.includes(named)) {
        c.allowed++;
        worse.push('ALLOWED: ' + line);
      } else worse.push(line);
    }
    if (p[k] !== m[k] && n[k] === m[k]) c.newBetter++;
  }
  if (Object.keys(p).length !== c.cases || Object.keys(n).length !== c.cases) throw new Error('incomplete comparison');
  if (!c.cases) throw new Error('nothing was measured');
  log(JSON.stringify(c));
  if (allow) log('VALUE_ORDER_ALLOW: ' + allow.reason);
  for (const line of worse) log(line);
  for (const [k, v] of Object.entries(by)) log(`${v.length} x ${k} | ${v.slice(0, 3).join(' ; ')}`);
  log('Measured ' + c.cases + ' of ' + c.cases + ' cases');
  publish(report, log);
  return c.newTooMany || c.newWorse > c.allowed ? 1 : 0;
}

module.exports = { verdict, histories, ROWS };
if (require.main === module) (async () => {
  mysql = require('mysql2/promise');
  const list = process.env.VALUE_ORDER_ALLOW;
  if (list && !['0.1.0', 'bound'].includes(list)) throw new Error('unknown VALUE_ORDER_ALLOW');
  const allow = list && require(`./value-order-${list}.json`);
  if (allow && !allow.reason.trim()) throw new Error('missing reason for VALUE_ORDER_ALLOW');
  const [P, N] = process.argv.slice(2).map((x) => ['', Number(x)]), of = 4, all = [];
  const { versions, publish: score } = require('./scorecard'), servers = await versions(process.argv[4]);
  for (const s of [P, N, ...[...servers.values()].map(port => ['', port])]) all.push(Object.assign({}, ...await Promise.all([...Array(of).keys()].map((k) => one(s, k, of)))));
  const total = only.reduce((sum, e) => sum + histories(e).reduce((n, [before, after]) => n + 6 * (before.length + after.length), 0), 0);
  if (all.some(out => Object.keys(out).length !== total)) throw new Error('incomplete kept DELETE history');
  score(Object.keys(all[2]).map(k => [k, 'writes', [all[0][k]], [all[1][k]], new Map([...servers.keys()].map((v, i) => [v, [all[2 + i][k]]]))]));
  process.exitCode = verdict(all.slice(0, 3), allow);
})().catch((e) => { console.error('NOT MEASURED:', e); process.exit(2); });
