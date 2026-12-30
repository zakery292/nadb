// Runs sqllogictest, the public SQL test suite of the SQLite project, on
// nadb or MySQL. Its queries and its answers were made by others, long before
// nadb. scripts/public-suite.sh fetches it (one fixed commit).
//
//   node compat/public-suite.js PORT DIR [PART/OF]
//
// PORT: 127.0.0.1, root without a password: throwaway servers only. DIR: the
// folder test/ of the suite. PART/OF (0/4 .. 3/4): only that part of the files.
// SUITE_EVERY=20: only every 20th file. SUITE_WORKERS: connections (4).
// SUITE_KEEP=FILE: every failure goes there. A database public_suite_<pid>_<n> each.
//
// Of the lines for one engine alone (skipif, onlyif) those of "mysql" hold.
// The suite groups by less than it selects, so ONLY_FULL_GROUP_BY is off.
// public-suite-known.json names what MySQL itself does not take, by record.
// Exit code: 0 all as expected, 1 something else, 2 not measured.
const fs = require('fs'), path = require('path'), crypto = require('crypto');

/// The records of a file that hold for MySQL.
function records(text) {
  const out = [];
  for (const [i, part] of text.replace(/\r/g, '').split(/\n[ \t]*\n/).entries()) {
    const lines = part.split('\n').map(l => /^(skipif|onlyif|halt|hash-threshold|statement|query)\b/.test(l) ? l.replace(/\s*#.*$/, '') : l).filter(l => l !== '' && !l.startsWith('#'));
    let skip = false;
    while (/^(skipif|onlyif)\s/.test(lines[0] ?? '')) { const [how, engine] = lines.shift().split(/\s+/); skip ||= (how === 'skipif') === (engine === 'mysql'); }
    if (!lines.length || skip) continue;
    const [what, ...rest] = lines.shift().split(/\s+/);
    if (what === 'halt') break;
    if (what === 'hash-threshold') continue;
    if (what === 'statement') out.push({ n: i + 1, sql: lines.join('\n'), fails: rest[0] === 'error' });
    else if (what === 'query') {
      const at = lines.indexOf('----');
      out.push({ n: i + 1, sql: (at < 0 ? lines : lines.slice(0, at)).join('\n'), types: rest[0], sort: rest[1] ?? 'nosort', label: rest[2], want: at < 0 ? [] : lines.slice(at + 1) });
    } else throw new Error('unknown record: ' + what);
  }
  return out;
}

// (A text asked for as a number is what it begins with, or 0.)
const shown = (v, type) => v === null ? 'NULL' : type === 'I' ? String(Math.trunc(Number(v)) || parseInt(v, 10) || 0) : type === 'R' ? Number(v).toFixed(3)
  : String(v) === '' ? '(empty)' : String(v).replace(/[^\x20-\x7e]/g, '@');
const order = (a, b) => a < b ? -1 : a > b ? 1 : 0;

/// Is it the answer? null, or what is wrong. `labels`: the answers of queries that have to agree.
function differs(record, rows, labels) {
  const r = rows.map(row => row.map((v, i) => shown(v, record.types[i])));
  if (record.sort === 'rowsort') r.sort((a, b) => a.reduce((d, v, i) => d || order(v, b[i]), 0));
  const values = r.flat();
  if (record.sort === 'valuesort') values.sort(order);
  const hash = `${values.length} values hashing to ${crypto.createHash('md5').update(values.map(v => v + '\n').join('')).digest('hex')}`;
  const right = /^\d+ values hashing to /.test(record.want[0] ?? '') ? record.want.length === 1 && record.want[0] === hash : record.want.join('\n') === values.join('\n');
  if (!right) return `answered ${values.slice(0, 8).join(', ') || 'nothing'}; right is ${record.want.slice(0, 8).join(', ') || 'nothing'}`;
  if (record.label) {
    labels[record.label] ??= hash;
    if (labels[record.label] !== hash) return 'another answer than the same question had before';
  }
  return null;
}

async function run(connection, file, name, count, failed) {
  const labels = {};
  for (const record of records(fs.readFileSync(file, 'utf8'))) {
    let why = null, rows;
    try { [rows] = await connection.query(record.sql); } catch (e) {
      if (e.fatal || !(e.errno > 0)) throw e;
      why = `refused: ${e.errno} ${e.message}`;
    }
    if (record.types) { count.queries++; why ??= differs(record, rows, labels); }
    else { count.statements++; why = record.fails ? (why ? null : 'ran, and has to fail') : why; }
    if (why) failed.push({ id: `${name}#${record.n}`, why: why.slice(0, 300), sql: record.sql.replace(/\s+/g, ' ').slice(0, 400) });
  }
  count.files++;
}

function files(dir) {
  return fs.readdirSync(dir, { recursive: true, withFileTypes: true }).filter(f => f.isFile() && f.name.endsWith('.test')).map(f => path.relative(dir, path.join(f.parentPath, f.name))).sort();
}

module.exports = { records, differs };
if (require.main === module) (async () => {
  const [port, dir, part = '0/1'] = process.argv.slice(2), [k, of] = part.split('/').map(Number), every = Number(process.env.SUITE_EVERY || 1);
  if (!(port > 0) || !dir || !(k < of) || !(every >= 1)) throw new Error('public-suite.js PORT DIR [PART/OF]');
  const list = files(dir).filter((_, i) => i % every === 0).filter((_, i) => i % of === k), all = list.length;
  if (!all) throw new Error('no files in ' + dir);
  const known = new Map(require('./public-suite-known.json').flatMap(g => g.records.map(id => [id, g.reason])));
  const count = { files: 0, queries: 0, statements: 0 }, failed = [], mysql = require('mysql2/promise');
  await Promise.all([...Array(Math.min(all, Number(process.env.SUITE_WORKERS || 4))).keys()].map(async w => {
    const db = `public_suite_${process.pid}_${w}`, c = await mysql.createConnection({ host: '127.0.0.1', port: Number(port), user: 'root', rowsAsArray: true, dateStrings: true, supportBigNumbers: true, bigNumberStrings: true });
    await c.query("SET sql_mode = REPLACE(@@sql_mode, 'ONLY_FULL_GROUP_BY', '')");
    await c.query('SET max_execution_time = 60000'); // (A query that never ends is a wrong one, by name: once a join of 25 tables hung here.)
    for (let f; (f = list.shift());) {
      await c.query(`DROP DATABASE IF EXISTS ${db}`); await c.query(`CREATE DATABASE ${db}`); await c.query(`USE ${db}`);
      await run(c, path.join(dir, f), f, count, failed);
    }
    await c.query(`DROP DATABASE IF EXISTS ${db}`); await c.end();
  }));
  if (count.files !== all || !count.queries) throw new Error(`${count.files} of ${all} files, ${count.queries} queries`);
  if (process.env.SUITE_KEEP) fs.writeFileSync(process.env.SUITE_KEEP, JSON.stringify(failed, null, 1));
  const bad = failed.filter(f => !known.has(f.id));
  for (const f of bad.slice(0, 200)) console.log(`${f.id}\n  ${f.sql}\n  ${f.why}`);
  console.log('public suite ' + JSON.stringify({ part, ...count, wrong: bad.length, knownInMySQL: failed.length - bad.length }));
  process.exitCode = bad.length ? 1 : 0;
})().catch(e => { console.error('NOT MEASURED:', e.message); process.exit(2); });
