#!/usr/bin/env node
// Accounts, roles and grants on nadb and on MySQL, side by side: a script
// (fixed/access.txt) that several accounts run in turn, every answer and
// every error compared, with its text. See usage below.
const fs = require('fs');
const path = require('path');
const mysql = require('mysql2/promise');
const { parse, address } = require('./lib/args');

const usage = `node access.js [NADB_HOST:PORT] [MYSQL_HOST:PORT] [options]

  --file F     another script (default fixed/access.txt)
  --only one   run it on the first server alone, and print every answer
  --random N   instead of the script: N random sets of grants, each with 60
               random statements, of which the error's number is compared
  --seed S     of --random (default: from the clock)
  --all        print the answers that are the same too

Accounts come from NADB_USER, NADB_PWD, MYSQL_USER, MYSQL_PWD (root without
them). The script works in the database w_rows and with accounts named w_*,
on both servers, and drops them. A line is

  NAME> statement          run it on the connection NAME ("root" is there)
  NAME+ user password [db]  open the connection NAME
  NAME~ statement          run it, but accept another text of the error
  NAME= statement          both answers are printed, not compared: a known one
  # ...                    a remark`;

const DB = 'w_rows';

const { words, opt, stop } = parse(process.argv.slice(2), { values: ['file', 'only', 'random', 'seed'], flags: ['all'], usage });

// Where the client connects from is not the account's host.
const plain = (s) => String(s).replace(/'(\w*)'@'([\d.]+|localhost)'/g, "'$1'@'%'").replace(/ {2,}/g, ' ').trim();
/** Where a server says that the client is: HERE in access.txt. */
const seenAt = async (root) => (await root.query('SELECT USER() AS u'))[0][0].u.split('@')[1];

async function run(at, lines) {
  const conns = {}, out = [];
  // (MySQL's login without TLS needs its key. Only the script's own accounts
  // log in like this, with a password that is in the script anyway.)
  const open = (user, password, database, own) => mysql.createConnection({ host: at.host, port: at.port, user, password: password || '', database, dateStrings: true, allowPublicKeyRetrieval: own });
  conns.root = await open(at.user, at.password);
  const here = await seenAt(conns.root);
  const there = (s) => plain(plain(s).split('@`' + here).join('@`HERE').replace(/(\w)@(\S+)/g, (m, w, h) => (h === here ? w + '@HERE' : m)));
  const more = [...new Set(lines.join('\n').match(/\bw_\w+@'[^']*'/g) || [])].map((a) => a.replace('HERE', here));
  const names = [...new Set(lines.join(' ').match(/\bw_\w+/g))].filter((n) => n !== DB);
  const clean = async () => {
    await conns.root.query(`DROP DATABASE IF EXISTS ${DB}`);
    for (const n of names) await conns.root.query(`DROP USER IF EXISTS ${n}`);
    for (const a of more) await conns.root.query(`DROP USER IF EXISTS ${a}`);
  };
  await clean();
  for (const l of lines) {
    const m = l.match(/^(\w+)([>+~=]) ?(.*)$/);
    if (!m) { out.push(null); continue; }
    const [, who, op, rest] = m;
    try {
      if (op === '+') {
        if (conns[who]) conns[who].destroy();
        const [u, p, db] = rest.split(' ');
        conns[who] = await open(u, p, db, true);
        conns[who].on('error', () => {});
        out.push('connected');
        continue;
      }
      const [r, f] = await conns[who].query({ sql: rest.replace(/'HERE'/g, `'${here}'`), rowsAsArray: true });
      if (!Array.isArray(r)) out.push(`ok ${r.affectedRows}`);
      else out.push([f.map((x) => there(x.name)).join(' | '), ...r.map((x) => x.map(there).join(' | '))].join('\n'));
    } catch (e) {
      out.push(`ERROR ${e.errno} (${e.sqlState}): ${there(e.sqlMessage || e.message)}`);
    }
  }
  await clean();
  for (const c of Object.values(conns)) c.destroy();
  return out;
}

// ---------- random grants and statements ----------

/** Rights that decide by name: grants on a database, a table, a view and on
 * columns, given to the account or to its role. */
function round(rnd) {
  const pick = (l) => l[Math.floor(rnd() * l.length)];
  const some = (l, p) => l.filter(() => rnd() < p);
  const cols = { t: ['a', 'b', 'c'], u: ['a', 'x'], v: ['a', 'b'], i: ['a', 'b', 'k'] };
  const grants = [];
  for (const [on, list] of Object.entries(cols)) {
    for (const what of ['SELECT', 'INSERT', 'UPDATE']) {
      const names = some(list, 0.45);
      if (rnd() < 0.2) grants.push(`${what} ON ${DB}.${on}`);
      else if (names.length && rnd() < 0.75) grants.push(`${what} (${names.join(', ')}) ON ${DB}.${on}`);
    }
    if (rnd() < 0.3) grants.push(`DELETE ON ${DB}.${on}`);
  }
  if (rnd() < 0.4) grants.push(`${some(['SELECT', 'INSERT', 'UPDATE', 'UPDATE', 'DELETE', 'CREATE', 'ALTER'], 0.35).join(', ') || 'DELETE'} ON ${pick([DB + '.*', DB + '.*', '*.*'])}`);
  if (rnd() < 0.5) grants.push(`CREATE TEMPORARY TABLES ON ${pick([DB + '.*', DB + '.*', '*.*'])}`);
  const statements = [];
  for (let i = 0; i < 60; i++) {
    const T = pick(['t', 't', 'u', 'v', 'i']), O = pick(['t', 'u']);
    const c = () => pick(cols[T]), o = () => pick(cols[O]);
    const where = () => pick(['', ` WHERE ${c()} = -1`, ` WHERE ${c()} = -1 AND ${c()} > 0`, ` WHERE a IN (SELECT ${o()} FROM ${O} WHERE ${o()} = -1)`, ` WHERE EXISTS (SELECT 1 FROM ${O} z WHERE z.${o()} = ${T}.${c()} AND 1 = 0)`]);
    const none = () => where() || ' WHERE 1 = 0';
    statements.push(pick([
      () => `SELECT ${c()} FROM ${T}${where()}`,
      () => `SELECT * FROM ${T}${where()}`,
      () => `SELECT COUNT(*) FROM ${T}${where()}`,
      () => `SELECT 1 FROM ${T}${where()} ORDER BY ${c()}`,
      () => `SELECT ${c()}, COUNT(*) FROM ${T} GROUP BY 1`,
      () => `SELECT MAX(${c()}) AS m FROM ${T} HAVING m > 0`,
      () => `SELECT x.${c()}, y.${o()} FROM ${T} x JOIN ${O} y ON x.${c()} = y.${o()}`,
      () => `SELECT ${c()} FROM ${T} UNION SELECT ${o()} FROM ${O}`,
      () => `SELECT (SELECT MAX(z.${o()}) FROM ${O} z WHERE z.a = ${T}.${c()}) FROM ${T}`,
      () => { const n = c(); return `SELECT q.${n} FROM (SELECT ${n} FROM ${T}) q`; },
      () => `UPDATE ${T} SET ${c()} = 1${none()}`,
      () => `UPDATE ${T} SET ${c()} = ${c()}${none()}`,
      () => `UPDATE ${T} x JOIN ${O} y ON x.${c()} = y.${o()} SET x.${c()} = 1 WHERE 1 = 0`,
      () => `DELETE FROM ${T}${none()}`,
      () => `DELETE x FROM ${T} x JOIN ${O} y ON x.${c()} = y.${o()} WHERE 1 = 0`,
      () => `UPDATE ${T} x JOIN (SELECT ${o()} AS q FROM ${O}) y ON y.q = 1 SET x.${c()} = 1 WHERE 1 = 0`,
      () => `UPDATE ${T} x JOIN ${O} y ON 1 = 0 SET x.${c()} = 1 WHERE EXISTS (SELECT ${pick(['*', o()])} FROM ${O})`,
      () => `DELETE x FROM ${T} x JOIN ${O} y USING (a) WHERE y.${o()} = -1`,
      () => `DELETE x, y FROM ${T} x JOIN ${O} y WHERE y.${o()} = x.${c()} AND 1 = 0`,
      () => `INSERT IGNORE INTO ${T} SET a = 1, ${pick(cols[T].slice(1))} = ${c()}`,
      () => `INSERT INTO ${T} (a) VALUES (1) AS n ON DUPLICATE KEY UPDATE ${c()} = n.a`,
      () => `INSERT INTO ${T} (a) VALUES (1) ON DUPLICATE KEY UPDATE ${c()} = VALUES(${c()})`,
      () => `REPLACE INTO ${T} SET a = 1, ${pick(cols[T].slice(1))} = a`,
      () => `UPDATE ${T} SET ${c()} = DEFAULT WHERE 1 = 0`,
      () => `SHOW INDEX FROM ${O}`,
      () => `DESCRIBE ${T}`,
      () => `INSERT INTO ${T} (${c()}) SELECT ${o()} FROM ${O} WHERE 1 = 0`,
      () => `INSERT INTO ${T} SELECT * FROM ${T} WHERE 1 = 0`,
      () => `INSERT INTO ${T} (${c()}) SELECT a FROM ${O} WHERE 1 = 0 ON DUPLICATE KEY UPDATE ${c()} = 3`,
      () => `REPLACE INTO ${T} (a) SELECT a FROM ${O} WHERE 1 = 0`,
      () => `INSERT INTO ${T} (a) SELECT y.a FROM ${O} y WHERE 1 = 0 ON DUPLICATE KEY UPDATE ${c()} = y.${o()}`,
      () => `INSERT INTO ${T} (a) SELECT a FROM ${O} q WHERE 1 = 0 ON DUPLICATE KEY UPDATE ${c()} = ${DB}.${T}.${c()}`,
      () => `INSERT IGNORE INTO ${T} (${c()}) SELECT ${o()} FROM ${O} WHERE 1 = 0`,
      () => `INSERT INTO ${T} (a) VALUES (1) ON DUPLICATE KEY UPDATE ${c()} = (SELECT MAX(z.${o()}) FROM ${O} z WHERE 1 = 0 AND z.a = ${T}.${c()})`,
      () => `INSERT IGNORE INTO ${T} (a) VALUES ((SELECT MIN(${o()}) FROM ${O}))`,
      () => `UPDATE IGNORE ${T} SET ${c()} = ${c()}${none()}`,
      () => `DELETE IGNORE FROM ${T}${none()}`,
      () => `SELECT ${c()} FROM ${T} FOR UPDATE`,
      () => `SHOW COLUMNS FROM ${T}`,
      () => `SHOW CREATE TABLE ${O}`,
      () => 'SHOW TABLES',
      () => `SELECT TABLE_NAME, COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = '${DB}' ORDER BY 1, 2`,
      () => `ALTER TABLE ${O} DROP COLUMN nosuch`,
      () => `CREATE TEMPORARY TABLE ${T} (${cols[T].map((n) => `${n} INT`).join(', ')}, KEY (a))`,
      () => `CREATE TEMPORARY TABLE ${T} AS SELECT ${c()} AS a FROM ${O} WHERE 1 = 0`,
      () => `DROP TEMPORARY TABLE IF EXISTS ${T}`,
      () => `ALTER TABLE ${T} ADD COLUMN extra INT`,
    ])());
  }
  return { grants, statements };
}

async function random(nadb, my) {
  const seed = Number(opt.seed) || Date.now() % 1e6;
  let x = seed;
  const rnd = () => { x = (Math.imul(x, 1103515245) + 12345) >>> 0; return ((x >>> 8) & 0xffff) / 0x10000; };
  const servers = [nadb, my].map((at) => ({ at }));
  const open = (s, user, password, database, own) => mysql.createConnection({ host: s.at.host, port: s.at.port, user, password: password || '', database, dateStrings: true, allowPublicKeyRetrieval: own });
  const each = (f) => Promise.all(servers.map(f));
  // Accounts of one name: the first of these hosts that is there counts, with
  // all it has or has not. The last one is somewhere else, and may all.
  const HOSTS = ['HERE', '%.%.%.%', '%', '192.0.2.%'];
  const no = (s) => HOSTS.map((h) => `DROP USER IF EXISTS w_x@'${h.replace('HERE', s.here)}'`);
  const clean = (s) => ['DROP DATABASE IF EXISTS w_rows', ...no(s), 'DROP ROLE IF EXISTS w_y'].reduce((p, q) => p.then(() => s.root.query(q)), Promise.resolve());
  await each(async (s) => {
    s.root = await open(s, s.at.user, s.at.password);
    s.here = await seenAt(s.root);
    await clean(s);
    for (const q of [`CREATE DATABASE ${DB}`, `CREATE TABLE ${DB}.t (a INT PRIMARY KEY, b INT, c INT)`, `CREATE TABLE ${DB}.u (a INT PRIMARY KEY, x INT)`, `CREATE VIEW ${DB}.v AS SELECT a, b FROM ${DB}.t`, `CREATE SQL SECURITY INVOKER VIEW ${DB}.i AS SELECT a, b, c AS k FROM ${DB}.t WHERE b > 0`, `INSERT INTO ${DB}.t VALUES (1, 2, 3), (2, 3, 4)`, `INSERT INTO ${DB}.u VALUES (1, 5)`]) await s.root.query(q);
  });
  let n = 0, refused = 0;
  const kinds = { 'nadb allows what MySQL refuses': 0, 'nadb refuses what MySQL allows': 0, 'both refuse, another number': 0 };
  // Errors of rights; any other (what nadb or MySQL does not run) comes after those.
  const right = (r) => /^ERROR (1044|1142|1143|1227|1345|1356|1370) /.test(r);
  // MySQL marks a view broken for everybody, for good, when an account that
  // may not read it alters its table: made anew, that is no matter of rights.
  const VIEW = `CREATE OR REPLACE SQL SECURITY INVOKER VIEW ${DB}.i AS SELECT a, b, c AS k FROM ${DB}.t WHERE b > 0`;
  for (let i = 0; i < Number(opt.random); i++) {
    const { grants, statements } = round(rnd);
    const hosts = HOSTS.slice(0, 3).filter(() => rnd() < 0.5);
    if (!hosts.length) hosts.push('%');
    // Most to the one that counts, or to its role.
    const to = grants.map(() => (rnd() < 0.3 ? 'w_y' : `w_x@'${hosts[rnd() < 0.75 ? 0 : Math.floor(rnd() * hosts.length)]}'`));
    const roleTo = hosts[rnd() < 0.8 ? 0 : hosts.length - 1];
    await each(async (s) => {
      for (const q of [...no(s), 'DROP ROLE IF EXISTS w_y', ...[...hosts, HOSTS[3]].map((h) => `CREATE USER w_x@'${h}' IDENTIFIED BY 'Pw_${HOSTS.indexOf(h)}x'`), 'CREATE ROLE w_y', `GRANT w_y TO w_x@'${roleTo}'`, `SET DEFAULT ROLE w_y TO w_x@'${roleTo}'`, `GRANT ALL ON *.* TO w_x@'${HOSTS[3]}'`, ...grants.map((g, j) => `GRANT ${g} TO ${to[j]}`)]) await s.root.query(q.replace("'HERE'", `'${s.here}'`));
      s.in = [];
      for (let h = 0; h < 4; h++) {
        const c = await open(s, 'w_x', `Pw_${h}x`, undefined, true).catch(() => null);
        if (!c) continue;
        s.in.push(HOSTS[h]);
        if (HOSTS[h] === hosts[0]) s.c = c; else await c.end();
      }
      if (String(s.in) !== hosts[0]) throw new Error(`port ${s.at.port}: of w_x at ${hosts} these got in: ${s.in}`);
      s.c.on('error', () => {});
      await s.c.query(`USE ${DB}`).catch(() => {});
    });
    const own = new Set();
    for (const q of statements) {
      const [a, b] = await each((s) => s.c.query({ sql: q, rowsAsArray: true }).then(([r]) => (/^(SHOW (COL|TAB)|DESC|SELECT TABLE_NAME)/.test(q) ? JSON.stringify(r).toLowerCase() : 'ok'), (e) => `ERROR ${e.errno} ${plain(e.sqlMessage || e.message)}`));
      // Whose columns SHOW lists of a temporary table: access.txt.
      const temp = q.match(/^(CREATE|DROP) TEMPORARY TABLE (?:IF EXISTS )?(\w+)/);
      if (/^ALTER TABLE t /.test(q)) await each((s) => s.root.query(VIEW));
      if (temp && b === 'ok') own[temp[1] === 'DROP' ? 'delete' : 'add'](temp[2]);
      if (own.has(q.replace(/^(SHOW COLUMNS FROM|DESCRIBE) /, ''))) continue;
      const short = (r) => (right(r) ? r.slice(0, 10) : /^ERROR/.test(r) ? 'ok' : r);
      n++;
      refused += right(b);
      if (short(a) === short(b)) continue;
      // (Lists of what is seen that differ: more, or less.)
      // (No such column in a temporary table of its own: MySQL says 1143.)
      const none = /^ERROR 1054 /.test(a) && /^ERROR 1143 /.test(b) && [...own].some((t) => new RegExp(`\\b${t}\\b`).test(q));
      const kind = Object.keys(kinds)[(right(a) || none) && right(b) ? 2 : right(a) || (!right(b) && a.length < b.length) ? 1 : 0];
      kinds[kind]++;
      console.log(`${kind}: ${q}\n  nadb   ${a}\n  mysql  ${b}\n  with   ${grants.map((g, j) => `${g} TO ${to[j]}`).join('; ')}; w_y to ${roleTo}; it is ${hosts[0]}`);
    }
    await each((s) => s.c.end());
  }
  await each(clean);
  console.log(`seed ${seed}: ${n} statements, ${refused} refused by MySQL; ${Object.entries(kinds).map(([k, v]) => `${k}: ${v}`).join('; ')}`);
  return Object.values(kinds).some(Boolean) ? 1 : 0;
}

async function main() {
  const lines = fs.readFileSync(opt.file || path.join(__dirname, 'fixed', 'access.txt'), 'utf8').split('\n');
  const nadb = address(words[0] || process.env.NADB || stop('An address is needed.'), process.env.NADB_USER, process.env.NADB_PWD);
  const show = (s) => s.split('\n').map((x) => '    ' + x).join('\n');
  if (opt.only) {
    const at = opt.only === 'mysql' ? address(words[0], process.env.MYSQL_USER, process.env.MYSQL_PWD) : nadb;
    (await run(at, lines)).forEach((a, i) => { if (a !== null) console.log(`${lines[i]}\n${show(a)}`); });
    return 0;
  }
  const my = address(words[1] || process.env.MYSQL || stop('Two addresses are needed: nadb and MySQL.'), process.env.MYSQL_USER, process.env.MYSQL_PWD);
  if (opt.random) return random(nadb, my);
  const [a, b] = await Promise.all([run(nadb, lines), run(my, lines)]);
  let same = 0, known = 0, other = 0;
  lines.forEach((l, i) => {
    if (a[i] === null) return;
    const op = l.match(/^\w+(.)/)[1];
    const short = (s) => (op === '~' ? s.replace(/^(ERROR \d+).*$/s, '$1') : s);
    if (short(a[i]) === short(b[i])) { same++; if (!opt.all) return; } else if (op === '=') known++; else other++;
    console.log(`${i + 1}: ${l}\n  nadb\n${show(a[i])}\n  mysql\n${show(b[i])}`);
  });
  console.log(`${same + known + other} statements: ${same} the same, ${known} known to differ, ${other} different`);
  return other ? 1 : 0;
}

main().then((c) => process.exit(c), (e) => { console.error(e.message); process.exit(2); });
