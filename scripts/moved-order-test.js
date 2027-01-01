// A transaction that reads an earlier moment sees a value of a unique key in
// two rows, if another transaction gave it up since and this one took it. Is
// ORDER BY right then, whichever way the rows are found?
//
//   node scripts/moved-order-test.js [host:port] [--statements N] [--seed N]
//
// Makes the database w_moved and the account w_moved_v, and drops them at the
// end. NADB_USER / NADB_PWD: an administrator (row policies need accounts).
// Every statement is asked twice: as it stands, and with `+ 0` at each column
// of a key, so that no key can be used; the second is sorted for certain.
'use strict';
const mysql = require('../compat/node_modules/mysql2/promise');
const arg = (n, d) => { const i = process.argv.indexOf(`--${n}`); return i < 0 ? d : Number(process.argv[i + 1]); };
const [host, port] = (process.argv[2]?.includes(':') ? process.argv[2] : '127.0.0.1:3306').split(':');
let seed = arg('seed', 1);
const most = arg('statements', 3000);
const rnd = (n) => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return Math.floor((seed / 2 ** 32) * n); };
const pick = (a) => a[rnd(a.length)];
const open = (user, password) => mysql.createConnection({ host, port: +port, user, password });
const DB = 'w_moved';
const text = (rows) => JSON.stringify(rows.map((r) => Object.values(r)));

// `k` puts a column in the statement: as a key can use it, or not.
function statement() {
  const dir = pick(['', ' DESC']), lim = pick(['', '', ' LIMIT 1', ' LIMIT 2', ' LIMIT 1 OFFSET 1']);
  const v = rnd(12), w = v + rnd(6), g = rnd(3);
  const conds = pick([
    (k) => `${k('u')} = ${v}`, (k) => `${k('u')} = ${v}`, (k) => `${k('u')} IN (${v}, ${w})`, (k) => `${k('u')} >= ${v} AND ${k('u')} <= ${w}`, (k) => `${k('u')} > ${v}`,
    (k) => `${k('g')} = ${g} AND ${k('h')} = ${v % 4}`, (k) => `${k('g')} = ${g}`, (k) => `${k('n')} = ${g}`, (k) => `(${k('u')} = ${v} OR ${k('n')} = ${g})`, () => '1 = 1',
    (k) => `${k('u')} >= ${g} AND ${k('id')} <= (SELECT 3 + COUNT(*) FROM free WHERE id < ${v})`, (k) => `${k('g')} = ${g} AND ${k('id')} >= (SELECT COUNT(*) FROM free WHERE id < 4)`,
  ]);
  return pick([
    (k, t) => `SELECT id FROM ${t} WHERE ${conds(k)} ORDER BY ${k('id')}${dir}${lim}`,
    (k, t) => `SELECT id FROM ${t} WHERE ${conds(k)} ORDER BY ${k('id')}${dir}${lim}`,
    (k, t) => `SELECT u, id FROM ${t} WHERE ${conds(k)} ORDER BY ${k('u')}${dir}, ${k('id')}${dir}${lim}`,
    (k, t) => `SELECT g, h, id FROM ${t} WHERE ${conds(k)} ORDER BY ${k('g')}${dir}, ${k('h')}${dir}, ${k('id')}${dir}${lim}`,
    (k, t) => `SELECT n, id FROM ${t} WHERE ${conds(k)} ORDER BY ${k('n')}${dir}, ${k('id')}${dir}${lim}`,
    (k, t) => `SELECT u FROM ${t} WHERE ${conds(k)} ORDER BY ${k('u')}${dir}${lim}`,
    (k, t) => `SELECT (SELECT id FROM ${t} WHERE ${conds(k)} ORDER BY ${k('id')}${dir} LIMIT 1) AS a`,
    (k, t) => `SELECT * FROM (SELECT id, u FROM ${t} WHERE ${conds(k)} ORDER BY ${k('id')}${dir} LIMIT 2) d ORDER BY id`,
    (k, t) => `SELECT a.id, b.id AS o FROM ${t} a JOIN ${t} b ON ${k('b.u')} = ${k('a.u')} ORDER BY ${k('a.id')}${dir}, ${k('b.id')}${dir}${lim}`,
    (k, t) => `SELECT MIN(${k('u')}) AS a, MAX(${k('u')}) AS b, COUNT(*) AS c FROM ${t} WHERE ${conds(k)}`,
    (k, t) => `SELECT MIN(${k('id')}) AS a, MAX(${k('id')}) AS b FROM ${t} WHERE ${conds(k)}`,
    (k, t) => `SELECT ${k('u')} AS a, MIN(${k('id')}) AS b, COUNT(*) AS c FROM ${t} WHERE ${conds(k)} GROUP BY ${k('u')} ORDER BY 1${dir}${lim}`,
    (k, t) => `SELECT ${k('g')} AS a, MIN(${k('h')}) AS b, MAX(${k('h')}) AS c FROM ${t} GROUP BY ${k('g')} ORDER BY 1${dir}${lim}`,
    (k, t) => `SELECT ${k('u')} AS a, COUNT(*) AS c FROM ${t} WHERE ${k('u')} IN (${v}, ${w}) GROUP BY ${k('u')} ORDER BY 1`,
    (k, t) => `SELECT DISTINCT ${k('u')} AS a FROM ${t} WHERE ${conds(k)} ORDER BY 1${dir}${lim}`,
    (k, t) => `SELECT DISTINCT ${k('g')} AS a, ${k('h')} AS b FROM ${t} ORDER BY 1${dir}, 2${dir}${lim}`,
  ]);
}

(async () => {
  const root = await open(process.env.NADB_USER || 'root', process.env.NADB_PWD || '');
  for (const s of [`DROP DATABASE IF EXISTS ${DB}`, `CREATE DATABASE ${DB}`, 'DROP USER IF EXISTS w_moved_v', "CREATE USER w_moved_v IDENTIFIED BY 'p'", `USE ${DB}`]) await root.query(s);
  const cols = '(id INT PRIMARY KEY, owner VARCHAR(9), u INT, g INT, h INT, n INT, UNIQUE KEY u (u), UNIQUE KEY gh (g, h), KEY n (n))';
  for (const t of ['free', 'held']) await root.query(`CREATE TABLE ${t} ${cols}`);
  await root.query("CREATE POLICY own ON held USING (owner = 'ann')");
  await root.query('ALTER TABLE held ENABLE ROW SECURITY');
  for (const t of ['free', 'held']) { await root.query(`CREATE SQL SECURITY INVOKER VIEW v_${t} AS SELECT * FROM ${t}`); for (const x of [t, `v_${t}`]) await root.query(`GRANT SELECT, UPDATE, DELETE ON ${x} TO w_moved_v`); }
  const me = await open('w_moved_v', 'p'); await me.query(`USE ${DB}`);
  for (const c of [root, me]) await c.query('SET innodb_lock_wait_timeout = 3');
  let asked = 0, doubled = 0, wrong = 0; const kinds = {};
  while (asked < most) {
    for (const t of ['free', 'held']) {
      await root.query(`DELETE FROM ${t}`);
      const rows = []; for (let i = 1; i <= 9; i++) rows.push(`(${i}, '${t === 'held' && i % 5 === 0 ? 'bob' : 'ann'}', ${rnd(8) ? i : 'NULL'}, ${i % 3}, ${Math.floor(i / 3)}, ${rnd(3)})`);
      await root.query(`INSERT INTO ${t} VALUES ${rows}`);
      await me.query('SET TRANSACTION ISOLATION LEVEL REPEATABLE READ'); await me.query('BEGIN'); await me.query(`SELECT id FROM ${t}`);
      // The other one gives values up first, then this one takes them.
      const ids = [1, 2, 3, 4, 5, 6, 7, 8, 9].sort(() => rnd(3) - 1), n = rnd(4) + 1, given = [];
      for (const a of ids.slice(0, n)) {
        given.push((await root.query(`SELECT u, g, h FROM ${t} WHERE id = ${a}`))[0][0]);
        await root.query(rnd(4) ? `UPDATE ${t} SET u = NULL, g = g + 10, n = ${rnd(3)} WHERE id = ${a}` : `DELETE FROM ${t} WHERE id = ${a}`);
      }
      for (const [i, o] of given.entries()) await me.query(`UPDATE ${t} SET u = ${o.u}, g = ${o.g}, h = ${o.h} WHERE id = ${ids[n + i]}`);
      const [d] = await me.query(`SELECT u + 0 AS u FROM ${t} WHERE u + 0 > 0 GROUP BY u + 0 HAVING COUNT(*) > 1`);
      for (let i = 0; i < 25 && asked < most; i++) {
        const make = statement(), from = pick([t, `v_${t}`]), fast = make((c) => c, from), slow = make((c) => `${c} + 0`, from);
        const run = async (q) => { try { if (rnd(2)) return text((await me.query(q))[0]); const [r] = await me.execute(q); me.unprepare(q); return text(r); } catch (e) { return `error ${e.errno} ${e.message}`; } };
        const [a, b] = [await run(fast), await run(slow)];
        asked++; if (d.length) doubled++;
        if (a !== b) { wrong++; const kind = `${t}: ${fast.replace(/\d+/g, '#').slice(0, 60)}`; kinds[kind] = (kinds[kind] || 0) + 1; if (wrong <= 12) console.log(`WRONG ${fast}\n  by the key ${a}\n  sorted     ${b}`); }
      }
      // What a write finds: the rows of the present, where each value is one row's.
      const q = `WHERE u >= 0 ORDER BY u, id LIMIT 1`;
      const [now] = await me.query(`SELECT id FROM ${t} WHERE u + 0 >= 0 ORDER BY u + 0, id + 0 LIMIT 1 FOR UPDATE`).catch((e) => [[{ id: e.errno }]]);
      const [by] = await me.query(`SELECT id FROM ${t} ${q} FOR UPDATE`).catch((e) => [[{ id: e.errno }]]);
      asked++; if (text(now) !== text(by)) { wrong++; console.log(`WRONG FOR UPDATE ${text(by)}, sorted ${text(now)}`); }
      if (now.length && now[0].id < 1000) {
        await me.query(pick([`UPDATE ${t} SET n = 77 ${q}`, `DELETE FROM ${t} ${q}`]));
        const [left] = await me.query(`SELECT id FROM ${t} WHERE id = ${now[0].id} AND n <> 77 FOR UPDATE`);
        asked++; if (left.length) { wrong++; console.log(`WRONG a write with ORDER BY u LIMIT 1 took another row than ${now[0].id}`); }
      }
      await me.query('ROLLBACK');
    }
  }
  console.log(`${asked} statements, ${doubled} where a value was two rows', ${wrong} wrong`); for (const k in kinds) console.log(`  ${kinds[k]}  ${k}`);
  await root.query(`DROP DATABASE ${DB}`); await root.query('DROP USER w_moved_v');
  process.exit(wrong ? 1 : 0);
})().catch((e) => { console.log(e); process.exit(2); });
