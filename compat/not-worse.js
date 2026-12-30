// AI-GENERATED QUERIES, NOT A BENCHMARK: read AI-GENERATED-QUERIES.md first. Do not work on
// single ones, do not add any, do not make another list.
//
// Does a new version answer worse than an old one, by MySQL's measure?
// Compare both versions with MySQL even when both differ.
//
//   node compat/not-worse.js OLD NEW MYSQL [EXPRESSIONS] [FORMS] [MODES]
//
// (scripts/not-worse.sh runs all of it, and value-order.js with it.)
// OLD, NEW: a nadb program (a node of its own is started and stopped, on
// GATE_PORT, +8 and +9; 17710 if not set) or the port of a node that runs.
// MYSQL: the port of a MySQL (127.0.0.1, root without a password:
// throwaway servers only), or several with commas, the target first:
// "worse" is by the first, GATE_SCORE and GATE_VERSIONS get all of them
// (scorecard.js, scripts/mysql-refs.sh). EXPRESSIONS: a file with one in each line; without
// it not-worse.txt (26,214). FORMS: letters of
//   g  a STORED generated column      c  a CHECK
//   k  a key on the expression (CAST ... AS SIGNED: nadb asks for a type)
//   s  a plain SELECT
//   p  a SELECT with its constants as parameters
//   d  DELETE ... WHERE
// (all of them if left out). MODES: strict, loose or both ("strict,loose").
// GATE_PART=0/4 .. 3/4: only that part of the list, for runs side by side
// (each with a GATE_PORT of its own, 10 apart).
// GATE_KEEP=FILE: every answer of the three goes there.
//
// Form p keeps one statement for each SQL text through both modes.
// GATE_FRESH=1 prepares afresh. MySQL always receives the entire list.
//
// An isolated database w_gate_<pid>_<nonce> on all three, dropped at the end.
// Exit code: 0 none, 1 some, 2 it could not be measured.
//
// A refused row or statement is `E` and the number; the rank includes the
// number (also report how many differ only in that number). An error of a
// server in trouble (a lock timeout, a full disk) is no answer: exit code 2.
// Where MySQL refuses the table itself, compare CREATE alone.
const fs = require('fs'), os = require('os'), path = require('path'), { spawn } = require('child_process');
const [OLD, NEW, MY, LIST, FORMS = 'gckspd', MODES = 'strict,loose'] = process.argv.slice(2);
if (require.main === module && !MY) { console.error('not-worse.js OLD NEW MYSQL [EXPRESSIONS] [FORMS] [MODES]'); process.exit(2); }
/// (Lock timeout, deadlock, shutdown, no connection or memory left, disk full, read only, killed, too slow.)
const TROUBLE = new Set([1021, 1030, 1037, 1038, 1040, 1041, 1053, 1114, 1158, 1159, 1160, 1161, 1180, 1203, 1205, 1213, 1226, 1290, 1317, 1461, 1792, 1836, 3024, 3572]);
/// (Of its own for each run: several may ask one MySQL.)
const DB = require('./lib/gate-db').schema('gate');
const COLS = 'id INT PRIMARY KEY, ts TIMESTAMP NULL, d DATE, d3 DATETIME(3), tm TIME, s VARCHAR(20), m DECIMAL(9,2), i INT, y YEAR, e VARCHAR(9), f DOUBLE, big DOUBLE, j JSON';
const NAMES = 'id,ts,d,d3,tm,s,m,i,y,e,f,big,j';
const ROWS = [
  `(1,'2024-01-01 10:11:12','2024-01-01','2024-01-01 10:11:12.6','00:05:00','2x',9.5,7,2024,'',2.5,1234567890123456.25,'{"a": [1]}')`,
  `(2,'2024-05-13','2024-01-02','2024-01-01','10:00:00','2024-01-02',0,0,1999,'12',1,5,'[1]')`,
  `(3,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL)`,
  `(4,'2024-02-29','2023-05-06','2024-01-01 10:00:00','-01:00:00','abc',-3.25,20240101,2000,'x',0,0,'5')`,
  `(5,NULL,'0000-00-00','2024-05-13','838:59:59','',0,-5,0,'',0,0,'5')`, // (strict: refused by all)
  `(6,'2001-03-02','2024-05-00',NULL,'00:00:05','2024-05-00',5,5,2024,'',0,0,'5')`, // (strict: refused by all)
  `(7,'2024-03-01','2024-02-29','2001-03-02 10:00','00:00:00','x',1,1,2024,'',0,0,'5')`,
];
const text = v => v === null ? 'NULL' : Buffer.isBuffer(v) ? 'x' + v.toString('hex') : v instanceof Date ? v.toISOString() : String(v);

/// The constants of an expression as parameters.
function parameters(e) {
  const args = [];
  const sql = e.replace(/\b(?:TIME|DATE|TIMESTAMP) '[^']*'|'(?:[^']|'')*'|\b0x[0-9a-fA-F]+\b|(?<![\w'.])\d+(?:\.\d+)?(?:e\d+)?(?![\w'.])/g, (x, at) => {
    if (/^[A-Z0]./.test(x) && !/^0?\.?\d*$/.test(x) || /\$/.test(x)) return x;           // DATE '..', 0x05, a JSON path
    if (/INTERVAL $|\((?:[^()']*, )$/.test(e.slice(0, at)) && /ROUND|FORMAT|JSON/.test(e)) return x;
    // A DOUBLE must round-trip to the digits of a plain decimal. Keep
    // unsafe integral magnitudes as text even when they end in .0.
    const n = Number(x);
    const exactText = /^\d+(?:\.\d+)?$/.test(x) && (Math.abs(n) > Number.MAX_SAFE_INTEGER ||
      String(n) !== x.replace(/^(0+)(?=\d)/, '').replace(/(\.\d*?)0+$/, '$1').replace(/\.$/, ''));
    args.push(x[0] === "'" ? x.slice(1, -1).replace(/''/g, "'") : exactText ? x : n);
    return '?';
  });
  return args.length ? [sql, args] : null;
}

async function fresh1(c, s, a) { const st = await c.prepare(s); try { const [r] = await st.execute(a); return [r]; } finally { await st.close(); } }
/// All answers of one server: mode + form + expression -> a list.
// Each group gets its own connection. Executions of a statement stay
// together in input order across both table definitions.
function groups(expressions) {
  if (!FORMS.includes('p') || process.env.GATE_FRESH) return [expressions];
  const owner = new Map(), parts = [[]];
  for (const e of expressions) {
    const a = parameters(e);
    let part = 0;
    if (a) {
      if (!owner.has(a[0])) owner.set(a[0], Math.floor(owner.size / 800));
      part = owner.get(a[0]);
    }
    (parts[part] ??= []).push(e);
  }
  return parts;
}
async function measure(port, wanted, say) {
  const out = {};
  for (const expressions of groups(EX)) Object.assign(out, await batch(port, wanted, say, expressions));
  return out;
}
const { inserted, deleted } = require('./lib/after');
let fixture;
async function batch(port, wanted, say, expressions) {
  const c = await mysql.createConnection({ host: '127.0.0.1', port: +port, user: 'root', rowsAsArray: true, dateStrings: true, supportBigNumbers: true, bigNumberStrings: true, decimalNumbers: false });
  const out = {};
  const q = async (s, a) => {
    try { const [r] = await (a ? (process.env.GATE_FRESH ? fresh1(c, s, a) : c.execute({ sql: s, rowsAsArray: true }, a)) : c.query({ sql: s, rowsAsArray: true })); return r; }
    catch (e) { if (!e.errno || e.errno < 0 || e.fatal || TROUBLE.has(e.errno) || /\bbusy\b/i.test(e.message)) throw e; return 'E' + e.errno; }
  };
  const need = async s => { const r = await q(s); if (typeof r === 'string') throw new Error(r + ' ' + s); return r; };
  await need('CREATE DATABASE ' + DB); await need('USE ' + DB);
  let n = 0;
  for (const mode of MODES.split(',')) {
    await need(`SET sql_mode=''`);
    await need('DROP TABLE IF EXISTS p'); await need(`CREATE TABLE p (${COLS})`);
    await need(`INSERT INTO p VALUES ${ROWS.join(',')}`);
    const base = await need('SELECT * FROM p ORDER BY id');
    const data = JSON.stringify(base);
    fixture ??= data;
    if (data !== fixture || base.length !== ROWS.length) throw new Error('different input rows on ' + say);
    if (mode === 'strict') await need('SET sql_mode=DEFAULT');
    const one = async (key, create, after) => {
      if (!wanted(key)) return;
      const t = await q(create);
      if (typeof t === 'string') { out[key] = ['CREATE ' + t]; return; }
      const a = [], expected = [];
      for (const [i, r] of ROWS.entries()) {
        const x = await q(`INSERT INTO t (${NAMES}) VALUES ${r}`);
        const table = await need('SELECT * FROM t ORDER BY id');
        const error = typeof x === 'string', added = table.find(row => row[0] === i + 1);
        // g was measured when the row was added. Check that every later
        // write preserves it too, even when the later insert fails.
        if (!error) expected.push(after ? [...base[i], added?.at(-1)] : base[i]);
        const state = inserted(expected, table);
        a.push(state !== 'ok' ? state : error ? x : after ? text(added.at(-1)) : 'ok');
      }
      if (!after) a.push(...await last(key));
      out[key] = a;
      await need('DROP TABLE t');
    };
    let e;
    const ids = r => typeof r === 'string' ? r : 'rows ' + r.map(x => x[0]).join(',');
    const last = async key => !key.startsWith(mode + '\tk') ? [] : [ids(await q(`SELECT id FROM t WHERE CAST((${e}) AS SIGNED) = 1 ORDER BY id`)), ids(await q(`SELECT id FROM t WHERE CAST((${e}) AS SIGNED) = 0 ORDER BY id`))];
    for (e of expressions) {
      const key = f => `${mode}\t${f}\t${e}`;
      if (FORMS.includes('g')) await one(key('g'), `CREATE TABLE t (${COLS}, g VARCHAR(60) AS (${e}) STORED)`, true);
      if (FORMS.includes('c')) await one(key('c'), `CREATE TABLE t (${COLS}, CHECK (${e}))`);
      if (FORMS.includes('k')) await one(key('k'), `CREATE TABLE t (${COLS}, KEY kx ((CAST((${e}) AS SIGNED))))`);
      const list = r => typeof r === 'string' ? [r] : r.map(x => text(x[0]));
      if (FORMS.includes('s') && wanted(key('s'))) out[key('s')] = list(await q(`SELECT ${e} FROM p ORDER BY id`));
      const a = FORMS.includes('p') && parameters(e);
      if (a && wanted(key('p'))) out[key('p')] = list(await q(`SELECT ${a[0]} FROM p ORDER BY id`, a[1]));
      if (FORMS.includes('d') && wanted(key('d'))) {
        await need('BEGIN');
        const r = await q(`DELETE FROM p WHERE ${e}`);
        const left = deleted(base, await need('SELECT * FROM p ORDER BY id'), typeof r === 'string' ? r : undefined);
        const [ids, damage] = left.split(/\|(.+)/);
        out[key('d')] = [left.startsWith('E') ? left : 'left ' + [...ids].join(',') + (damage ? '|' + damage : '')];
        await need('ROLLBACK');
      }
      if (++n % 2000 === 0) console.error(`${say}: ${n} of ${expressions.length * MODES.split(',').length}`);
    }
  }
  await need('DROP DATABASE ' + DB);
  await c.end();
  return out;
}

/// A node of its own, for a program; a port as it is.
async function withNode(what, say) {
  if (/^\d+$/.test(what)) return measure(what, () => true, say);
  const newCluster = fresh(what);
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'gate-')), P = +(process.env.GATE_PORT || 17710);
  const log = fs.openSync(path.join(dir, 'log'), 'w');
  const node = spawn(what, ['serve', '--id', '0', '--dir', path.join(dir, 'data'), '--mysql', `127.0.0.1:${P}`, ...(newCluster ? ['--new-cluster'] : [])], { env: { ...process.env, NADB_CLUSTER: `0=D@127.0.0.1:${P + 8}:${P + 9}` }, stdio: ['ignore', log, log] });
  fs.closeSync(log);
  let ended = false;
  node.once('error', () => { ended = true; });
  node.on('exit', () => { ended = true; });
  // (Stopped itself, it leaves no node behind.)
  const stop = () => { node.kill('SIGKILL'); fs.rmSync(dir, { recursive: true, force: true }); process.exit(2); };
  process.on('SIGTERM', stop); process.on('SIGINT', stop);
  try {
    // (Until it says itself that it has the port: whatever else answers there is not what is to be measured.)
    for (let i = 0; !fs.readFileSync(path.join(dir, 'log'), 'utf8').includes(`MySQL protocol on 127.0.0.1:${P}`); i++) {
      if (ended || i > 150) throw new Error(`${what} did not start: ${fs.readFileSync(path.join(dir, 'log'), 'utf8').slice(-400)}`);
      await new Promise(r => setTimeout(r, 200));
    }
    for (let i = 0; ; i++) {
      if (ended || i > 150) throw new Error(`${what} does not answer: ${fs.readFileSync(path.join(dir, 'log'), 'utf8').slice(-400)}`);
      try { const c = await mysql.createConnection({ host: '127.0.0.1', port: P, user: 'root' }); await c.query('SELECT 1'); await c.end(); break; } catch { await new Promise(r => setTimeout(r, 200)); }
    }
    const all = await measure(P, () => true, say);
    if (ended) throw new Error(`${what} ended before the last answer`);
    return all;
  } finally {
    if (!ended) { node.kill('SIGTERM'); await new Promise(r => { if (ended) r(); else node.on('exit', r); }); }
    fs.rmSync(dir, { recursive: true, force: true });
    process.off('SIGTERM', stop); process.off('SIGINT', stop);
  }
}
/// Does this program ask for --new-cluster?
const fresh = what => fs.readFileSync(what).includes('--new-cluster');

const { same, record, publish } = require('./absolute');
const { compact } = require('./lib/severity');
const { versions, publish: score } = require('./scorecard');
let EX, mysql, total = 0;
module.exports = { parameters, groups };
if (require.main === module) (async () => {
  mysql = require('mysql2/promise');
  const part = process.env.GATE_PART || '0/1';
  const [index, count] = part.split('/').map(Number);
  if (!/^\d+\/\d+$/.test(part) || index >= count || !/^[gckspd]+$/.test(FORMS) || !/^(strict|loose)(,(strict|loose))?$/.test(MODES))
    throw new Error('invalid partition, forms or modes');
  const file = LIST === undefined ? path.join(__dirname, 'not-worse.txt') : LIST;
  EX = fs.readFileSync(file, 'utf8').split(/\r?\n/).filter(e => e.trim()).filter((_, i) => i % count === index);
  const expected = new Set();
  for (const e of EX) for (const mode of MODES.split(',')) for (const form of FORMS)
    if (form !== 'p' || parameters(e)) expected.add([mode,form,e].join('\t'));
  total = expected.size;
  if (!total) throw new Error('nothing was measured');
  const servers = await versions(MY);
  const [a, b] = [await withNode(OLD, 'old'), await withNode(NEW, 'new')];
  for (const k of expected) if (!a[k]?.length || !b[k]?.length) throw new Error('missing answer ' + k);
  const differ = new Set([...expected].filter(k => a[k].length !== b[k].length || a[k].some((x, i) => x !== b[k][i])));
  const number = Object.keys(a).filter(k => differ.has(k) && a[k].length === b[k].length && a[k].every((x, i) => same(x, b[k][i]))).length;
  const all = new Map(await Promise.all([...servers].map(async ([v, port]) => [v, await measure(port, () => true, 'MySQL ' + v)])));
  const m = all.values().next().value;
  const report = {};
  if (process.env.GATE_KEEP) fs.writeFileSync(process.env.GATE_KEEP, JSON.stringify([a, b, m]));
  const base = JSON.parse(fixture);
  for (const k of expected) for (const [v, answers] of all) if (!answers[k]?.length) throw new Error('missing MySQL answer ' + v + ' ' + k);
  score([...expected].map(k => [k, k.split('\t')[1] === 'd' ? 'writes' : 'reads', a[k], b[k], new Map([...all].map(([v, x]) => [v, x[k]]))]));
  let bothWrongWorse = 0, worse = 0, better = 0, neither = 0, none = 0; const exprs = new Set(), forms = {};
  for (const k of expected) {
    const [mode, form] = k.split('\t');
    record(report, mode + ' ' + form, 'OLD', a[k], m[k], form === 'd');
    record(report, mode + ' ' + form, 'NEW', b[k], m[k], form === 'd');
    const noTable = m[k][0].startsWith('CREATE ');
    if (noTable) none++;
    const n = noTable ? 1 : Math.max(a[k].length, b[k].length, m[k].length);
    const create = l => l[0].startsWith('CREATE ') ? l[0] : 'created';
    const at = (l, i) => {
      if (i < 0) return create(l);
      if (l.length === 1 && /^(?:CREATE )?E\d+$/.test(l[0])) return l[0].replace('CREATE ', '');
      if (l[i] === undefined) throw Error('incomplete answer ' + k);
      return l[i];
    };
    let bad = false, good = false, both = false;
    const hasRefusal = [a[k], b[k], m[k]].some(l => create(l) !== 'created');
    for (let i = hasRefusal ? -1 : 0; i < (noTable ? 0 : n); i++) {
      const [x, y, z] = [at(a[k], i), at(b[k], i), at(m[k], i)];
      if (x === y) {
        if (x !== z) both = true;
        continue;
      }
      const stored = ['c', 'k', 'g'].includes(form) && [x, y, z].some(s => s?.startsWith('rows ['));
      const expectedRows = stored ? base.slice(0, i + 1).flatMap((row, j) => {
        const v = m[k][j];
        return /^E\d+$/.test(v) ? [] : [form === 'g' ? [...row, v] : row];
      }) : base;
      const change = compact(x, y, z, form, expectedRows);
      if (!change.worse && !(x === z && y !== z)) {
        if (change.better) good = true;
        else both = true;
        continue;
      }
      const [mode, f, e] = k.split('\t');
      console.log([mode, f, e, i < 0 ? 'CREATE' : i + 1, 'old ' + x, 'NEW ' + y, 'MySQL ' + z, JSON.stringify(change)].join(' | '));
      bad = true; exprs.add(e); forms[f] = (forms[f] || 0) + 1;
    }
    if (bad) {
      worse++;
      if (a[k].length !== m[k].length || a[k].some((x, i) => x !== m[k][i])) bothWrongWorse++;
    } else if (both) neither++; else if (good) better++; else if (differ.has(k)) neither++;
  }
  console.log(`${EX.length} expressions, ${Object.keys(a).length} cases, ${differ.size} differ: ${worse} worse (${exprs.size} expressions; answers by form ${JSON.stringify(forms)}), ${better} only better, ${neither} both wrong, ${bothWrongWorse} both wrong, but worse, ${none} that MySQL does not take as a table, ${number} differ only in the number of the error`);
  console.log('Measured ' + total + ' of ' + total + ' cases, including ' + none + ' MySQL table refusals');
  publish(report);
  process.exitCode = worse ? 1 : 0;
})().catch(e => {
  console.error('NOT MEASURED:', e.message || e);
  console.error('Measured 0 of ' + total + ' cases to completion');
  process.exit(2);
});
