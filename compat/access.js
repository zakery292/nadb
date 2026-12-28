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
const plain = (s) => String(s).replace(/'(\w*)'@'[\d.]+'/g, "'$1'@'%'").replace(/ {2,}/g, ' ').trim();

async function run(at, lines) {
  const conns = {}, out = [];
  // (MySQL's login without TLS needs its key. Only the script's own accounts
  // log in like this, with a password that is in the script anyway.)
  const open = (user, password, database, own) => mysql.createConnection({ host: at.host, port: at.port, user, password: password || '', database, dateStrings: true, allowPublicKeyRetrieval: own });
  conns.root = await open(at.user, at.password);
  const names = [...new Set(lines.join(' ').match(/\bw_\w+/g))].filter((n) => n !== DB);
  const clean = async () => {
    await conns.root.query(`DROP DATABASE IF EXISTS ${DB}`);
    for (const n of names) await conns.root.query(`DROP USER IF EXISTS ${n}`);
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
      const [r, f] = await conns[who].query({ sql: rest, rowsAsArray: true });
      if (!Array.isArray(r)) out.push(`ok ${r.affectedRows}`);
      else out.push([f.map((x) => plain(x.name)).join(' | '), ...r.map((x) => x.map(plain).join(' | '))].join('\n'));
    } catch (e) {
      out.push(`ERROR ${e.errno} (${e.sqlState}): ${plain(e.sqlMessage || e.message)}`);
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
  if (rnd() < 0.1) grants.push(`${pick(['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'CREATE', 'ALTER'])} ON ${DB}.*`);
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
  const clean = (s) => ['DROP DATABASE IF EXISTS w_rows', 'DROP USER IF EXISTS w_x', 'DROP ROLE IF EXISTS w_y'].reduce((p, q) => p.then(() => s.root.query(q)), Promise.resolve());
  await each(async (s) => {
    s.root = await open(s, s.at.user, s.at.password);
    await clean(s);
    for (const q of [`CREATE DATABASE ${DB}`, `CREATE TABLE ${DB}.t (a INT PRIMARY KEY, b INT, c INT)`, `CREATE TABLE ${DB}.u (a INT PRIMARY KEY, x INT)`, `CREATE VIEW ${DB}.v AS SELECT a, b FROM ${DB}.t`, `CREATE SQL SECURITY INVOKER VIEW ${DB}.i AS SELECT a, b, c AS k FROM ${DB}.t WHERE b > 0`, `INSERT INTO ${DB}.t VALUES (1, 2, 3), (2, 3, 4)`, `INSERT INTO ${DB}.u VALUES (1, 5)`]) await s.root.query(q);
  });
  let n = 0, refused = 0;
  const kinds = { 'nadb allows what MySQL refuses': 0, 'nadb refuses what MySQL allows': 0, 'both refuse, another number': 0 };
  // Errors of rights; any other (what nadb or MySQL does not run) comes after those.
  const right = (r) => /^ERROR (1044|1142|1143|1227|1345|1356|1370) /.test(r);
  for (let i = 0; i < Number(opt.random); i++) {
    const { grants, statements } = round(rnd);
    const viaRole = grants.map(() => rnd() < 0.3);
    await each(async (s) => {
      for (const q of ['DROP USER IF EXISTS w_x', 'DROP ROLE IF EXISTS w_y', "CREATE USER w_x IDENTIFIED BY 'Pw_1x'", 'CREATE ROLE w_y', 'GRANT w_y TO w_x', 'SET DEFAULT ROLE w_y TO w_x', ...grants.map((g, j) => `GRANT ${g} TO ${viaRole[j] ? 'w_y' : 'w_x'}`)]) await s.root.query(q);
      s.c = await open(s, 'w_x', 'Pw_1x', undefined, true);
      s.c.on('error', () => {});
      await s.c.query(`USE ${DB}`).catch(() => {});
    });
    const own = new Set();
    for (const q of statements) {
      const [a, b] = await each((s) => s.c.query({ sql: q, rowsAsArray: true }).then(([r]) => (/^(SHOW (COL|TAB)|SELECT TABLE_NAME)/.test(q) ? JSON.stringify(r).toLowerCase() : 'ok'), (e) => `ERROR ${e.errno} ${plain(e.sqlMessage || e.message)}`));
      // Whose columns SHOW lists of a temporary table: access.txt.
      const temp = q.match(/^(CREATE|DROP) TEMPORARY TABLE (?:IF EXISTS )?(\w+)/);
      if (temp && b === 'ok') own[temp[1] === 'DROP' ? 'delete' : 'add'](temp[2]);
      if (own.has(q.replace('SHOW COLUMNS FROM ', ''))) continue;
      const short = (r) => (right(r) ? r.slice(0, 10) : /^ERROR/.test(r) ? 'ok' : r);
      n++;
      refused += right(b);
      if (short(a) === short(b)) continue;
      // (Lists of what is seen that differ: more, or less.)
      const kind = Object.keys(kinds)[right(a) && right(b) ? 2 : right(a) || (!right(b) && a.length < b.length) ? 1 : 0];
      kinds[kind]++;
      console.log(`${kind}: ${q}\n  nadb   ${a}\n  mysql  ${b}\n  with   ${grants.join('; ')}`);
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
