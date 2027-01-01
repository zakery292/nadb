// Tests of the tools themselves, without a server: node --test test.js
const test = require('node:test');
const assert = require('node:assert');
const { compare, reason } = require('./lib/compare');
const { random } = require('./lib/random');
const { Tally } = require('./lib/run');
const known = require('./known');
const fs = require('fs'), path = require('path');
const cases = require('./receipts/cases');
const { faults } = require('./receipts');

const rows = (r, types = r[0] ? r[0].map(() => 'int') : ['int']) => ({ rows: r, types, names: types.map((_, i) => 'c' + i) });
const kind = (a, b, how) => (compare(a, b, how) || {}).kind;

test('the same answer is the same', () => {
  assert.equal(compare(rows([[1, 'a'], [2, null]]), rows([[1, 'a'], [2, null]])), null);
  assert.equal(compare({ done: 'ok 1 changed 0' }, { done: 'ok 1 changed 0' }), null);
  assert.equal(compare({ error: 1062, message: 'x' }, { error: 1062, message: 'y' }), null);
  assert.equal(compare(rows([[0.1 + 0.2]], ['double']), rows([[0.3]], ['double'])), null);
  assert.equal(compare(rows([[Buffer.from('a')]]), rows([[Buffer.from('a')]])), null);
});

for (const [label, type, left, right] of [
  ['INT +1 at one billion', 'int', 1000000000, 1000000001],
  ['COUNT(*) +1 at one billion', 'int unsigned', 1000000000, 1000000001],
  ['BIGINT +1 at 2^60', 'int', '1152921504606846976', '1152921504606846977'],
  ['DECIMAL last digit', 'decimal(8)', '1000000000.12345678', '1000000000.12345679'],
  ['numeric DECIMAL last digit', 'decimal(2)', 1000000000.01, 1000000000.02],
  ['numeric text', 'text', '1000000000', '1000000001'],
]) {
  test('exact comparison catches ' + label, () => {
    const answer = v => ({ rows: [[v]], types: [type], names: [label] });
    assert.equal(kind(answer(left), answer(right), { tol: { abs: 10 } }), 'wrong');
  });
}

test('tolerance belongs to the individual floating column on both sides', () => {
  const x = rows([[1e9, 1e9]], ['double', 'int']);
  const y = rows([[1e9 + 1, 1e9 + 1]], ['double', 'int']);
  assert.deepEqual(compare(x, y).cells.map(c => c.column), ['c1']);
  assert.equal(kind(rows([[1e9]], ['double']), rows([[1e9 + 1]])), 'wrong');
  assert.equal(kind(rows([[1e9]]), rows([[1e9 + 1]], ['double'])), 'wrong');
});

test('stored doubles within tolerance are counted without failing', async () => {
  const t = new Tally({ name: 'sample' }, {});
  const a = rows([[1e9], [0], [1]], ['double']), b = rows([[1e9 + 1], [-0], [1]], ['double']);
  assert.equal(await t.read('UPDATE t SET c=1', 'SELECT * FROM t', a, b, '7.2'), true);
  assert.equal(t.fresh.length, 0);
  assert.equal(t.closeFloats.length, 1);
  assert.deepEqual(t.closeFloats[0].cells.map(c => c.row), [0, 1]);
  assert.notEqual(t.closeFloats[0].cells[1].nadb, t.closeFloats[0].cells[1].mysql);
  assert.equal(await t.judge('SELECT 1+2', a, b, '7.3'), true);
  assert.equal(t.closeFloats.length, 1);
});

test('only distinct stored FLOAT bits are reported, including a direct table read', async () => {
  const t = new Tally({ name: 'sample' }, {});
  const column = (v, stored) => ({ ...rows([[v]], ['double']), real: [{ bytes: 4, stored }] });
  assert.ok(await t.judge('SELECT f FROM r', column(1e9, true), column(1e9 + 1, true), '0.1'));
  assert.ok(await t.judge('SELECT 0.0', column(-0, false), column(0, false), '0.2'));
  assert.deepEqual(t.closeFloats, []);
  assert.ok(await t.judge('SELECT f FROM r', column(-0, true), column(0, true), '0.3'));
  assert.deepEqual(t.closeFloats[0].cells, [{ row: 0, column: 'c0', nadb: '80000000', mysql: '00000000' }]);
});

test('release cases and stored rows keep all BIGINT and DECIMAL digits', () => {
  const { same } = require('./absolute');
  const { deleted } = require('./lib/after');
  for (const [x, y] of [['1152921504606846976', '1152921504606846977'], ['1000000000.01', '1000000000.02']]) {
    assert.equal(same(x, y), false);
    assert.notEqual(deleted([[1, x]], [[1, y]]), deleted([[1, x]], [[1, x]]));
  }
});

test('the prepared release check keeps adjacent large integer parameters distinct', () => {
  const { parameters } = require('./not-worse');
  const [sql, args] = parameters('i IN (1152921504606846976, 1152921504606846977, 5, 1e30)');
  assert.equal(sql, 'i IN (?, ?, ?, ?)');
  assert.deepStrictEqual(args, ['1152921504606846976', '1152921504606846977', 5, 1e30]);
});

test('one altered answer is noticed, whatever was altered', () => {
  const right = rows([[1, 'a'], [2, 'b']]);
  assert.equal(kind(rows([[1, 'a'], [2, 'B']]), right), 'wrong');
  assert.equal(kind(rows([[1, 'a'], [2, null]]), right), 'wrong');
  assert.equal(kind(rows([[1, 'a']]), right), 'wrong');
  assert.equal(kind(rows([[2, 'b'], [1, 'a']]), right), 'wrong');
  assert.equal(kind(rows([[1, 'a'], [2, 'b'], [3, 'c']]), right), 'wrong');
  assert.equal(kind(rows([[0]]), rows([[null]])), 'wrong');
  assert.equal(kind(rows([[1.0001]]), rows([[1]])), 'wrong');
  assert.equal(kind({ error: 1235, message: '' }, right), 'refused');
  assert.equal(kind(right, { error: 1093, message: '' }), 'accepted');
  assert.equal(kind({ error: 1064, message: '' }, { error: 1093, message: '' }), 'code');
  assert.equal(kind({ done: 'ok 2 changed 0' }, { done: 'ok 1 changed 0' }), 'wrong');
  assert.equal(kind({ error: 'no answer', message: '' }, { error: 'no answer', message: '' }), 'code');
});

test('digits, types and names are kinds of their own', () => {
  assert.equal(kind(rows([['1.50']]), rows([['1.5']])), 'digits');
  assert.equal(kind(rows([['100']]), rows([['1']])), 'wrong');
  assert.equal(kind(rows([['2026-01-01 00:00:10']]), rows([['2026-01-01 00:00:10.000000']])), 'digits');
  assert.equal(kind(rows([['1']], ['text']), rows([[1]])), 'type');
  assert.equal(kind({ ...rows([[1]]), names: ['x'] }, rows([[1]]), { names: true }), 'name');
});

test('a known difference is excused only as it is described', () => {
  const minusZero = compare(rows([['0']], ['text']), rows([['-0']], ['text'])), sql = 'SELECT id, CONCAT(-s) v FROM nf ORDER BY id';
  assert.ok(reason('numbers', sql, minusZero));
  assert.equal(reason('joins', sql, minusZero), undefined);
  assert.equal(reason('numbers', sql, compare(rows([['7']], ['text']), rows([['-7']], ['text']))), undefined);
  // MySQL gives the first outer row's value in every row, so that row agrees (P204).
  const nested = 'SELECT (WITH w AS (SELECT p.id) SELECT (SELECT id FROM w)) FROM p ORDER BY p.id', ones = rows([[1], [1], [1]]);
  assert.ok(reason('joins', nested, compare(rows([[1], [2], [4]]), ones)));
  assert.equal(reason('joins', nested, compare(rows([[911], [922], [933]]), ones)), undefined);
  assert.equal(reason('joins', nested, compare(rows([[1], [2], [4]]), rows([[1], [1], [3]]))), undefined);
  // Another order of the same rows; never another row, nor one more.
  const minus = 'SELECT -tb.id, ta.n x FROM ta LEFT JOIN tb USING (id,v) ORDER BY -id, 1,2', mysql = rows([[null, 5], [null, 1], ['-4', 0]]);
  assert.equal(reason('titles', minus, compare(rows([[null, 1], [null, 5], ['-4', 0]]), mysql))?.id, 'order-by-minus-a-using-column');
  for (const other of [[[null, 1], [null, 6], ['-4', 0]], [[null, 1], [null, 1], ['-4', 0]], [[null, 1], [null, 5]]]) assert.equal(reason('titles', minus, compare(rows(other), mysql)), undefined);
  assert.equal(new Set(known.map((k) => k.id)).size, known.length, 'two entries with one name');
  for (const k of known) assert.ok(k.kind && k.reason && (k.part || k.nadb || k.mysql || k.when), `${k.id} is too wide`);
});

test('a date or a parameter alone cannot excuse a different set of rows', () => {
  const wrong = compare(rows([[1]]), rows([[2]]));
  for (const sql of [
    "strict: SELECT id FROM oo WHERE IFNULL(oo.t, 0) = 'x' ORDER BY id",
    'lax: SELECT id FROM oo ORDER BY IFNULL(oo.d, oo.d), id',
    'strict: SELECT id FROM oo WHERE IF(g = 1, ?, oo.i) = 7 ORDER BY id   -- with [7]',
    'lax: SELECT COUNT(*) FROM (SELECT IFNULL(oo.i, 0) v FROM oo UNION SELECT t FROM oo) z',
    'strict: SELECT id, CASE oo.i WHEN 1 THEN 1 WHEN 2 THEN 2 ELSE 3 END k FROM oo ORDER BY id',
  ]) assert.equal(reason('oneof', sql, wrong), undefined, sql);
  const order = 'strict: SELECT id FROM oo ORDER BY IF(g = 1, oo.d, oo.n), id';
  const ids = (v) => ({ rows: v.map(n => [n]), names: ['id'], types: ['int'] });
  const right = ids([1, 2, 3, 4, 5, 6]);
  assert.equal(reason('oneof', order, compare(ids([2, 1, 3, 4, 5, 6]), right)).id, 'oneof-date-order');
  for (const bad of [[1, 2, 3, 4, 5], [-1, 2, 3, 4, 5, 6]]) assert.equal(reason('oneof', order, compare(ids(bad), right)), undefined);
  const nested = 'strict: SELECT id, CASE CASE WHEN g = 1 THEN oo.i WHEN id > 4 THEN oo.t ELSE ? END WHEN oo.t THEN 1 WHEN 0.50 THEN 2 ELSE 3 END k FROM oo ORDER BY id   -- with ["x"]';
  const branches = v => ({ rows: [1, 2, 3, 4, 5, 6].map(id => [id, id === 2 ? v : '3']), types: ['int', 'int'], names: ['id', 'k'] });
  assert.equal(reason('oneof', nested, compare(branches('1'), branches('3'))).id, 'oneof-nested-case-parameter');
  assert.equal(reason('oneof', nested, compare(branches('2'), branches('3'))), undefined);
  const sql = 'strict: DELETE FROM oo WHERE IFNULL(oo.t, 0) = 0';
  const accepted = (error) => compare({ done: 'ok 1 changed 0 id 0' }, { error, message: "Truncated incorrect DOUBLE value: 'x'" });
  assert.equal(reason('oneof', sql, accepted(1292)).id, 'oneof-strict-write');
  assert.equal(reason('oneof', sql, accepted(1105)), undefined);
});

test('a kept parameter difference must have the observed type or value', () => {
  const type = 'SELECT id, IF(g = 1, ?, i) v FROM ya WHERE i IN (?, ?) ORDER BY id   -- with ["7.5","5",0]';
  const mismatch = { kind: 'type', nadb: 'v double', mysql: 'v decimal(30)' };
  assert.equal(reason('params', type, mismatch).id, 'parameter-if-after-number');
  assert.equal(reason('params', type, { ...mismatch, mysql: 'v decimal(2)' }), undefined);
  const diff = 'SELECT id, TIMEDIFF(c, ?) v FROM ya WHERE t < ? ORDER BY id   -- with ["10:20:30.5","2024-07-11"]';
  const clock = v => ({ rows: [[14, v]], names: ['id', 'v'], types: ['int', 'time'] });
  const gap = clock('-02:05:30.500000');
  assert.equal(reason('params', diff, compare(gap, clock(null))).id, 'parameter-timediff-after-datetime');
  assert.equal(reason('params', diff, compare(clock('-02:05:31.500000'), clock(null))), undefined);
  assert.equal(reason('params', diff, compare(gap, clock('00:00:00'))), undefined);
  assert.equal(reason('params', diff, compare(gap, rows([]))), undefined);
  const sql = 'SELECT id, JSON_ARRAY(?) v FROM ya WHERE i = ? ORDER BY id   -- with ["2024-05-11",1]';
  const result = (value) => ({ rows: [[1, value]], names: ['id', 'v'], types: ['int', 'json'] });
  const expected = result('JSON ["base64:type15:MjAyNC0wNS0xMQ=="]');
  const actual = result('JSON [2024.0]');
  assert.equal(reason('params', sql, compare(actual, expected)).id, 'parameter-json-date-after-number');
  assert.equal(reason('params', sql, compare(result('JSON [2025.0]'), expected)), undefined);
  assert.equal(reason('params', sql.replace('-11', '-12'), compare(actual, expected)), undefined);
  assert.equal(reason('params', sql, compare(result('JSON [2024.0]'), result('JSON [0]'))), undefined);
});

test('a new, an open and a known difference are counted apart', async () => {
  const t = new Tally({ name: 'joinwrites' }, {});
  await t.judge('UPDATE wa SET x = 1', { done: 'ok 1 changed 1' }, { done: 'ok 2 changed 2' }, '0.0');
  await t.judge('UPDATE wa SET x = 1', { done: 'ok 1 changed 1' }, { error: 1093, message: '' }, '0.1');
  await t.judge('SELECT 1 x FROM wa WHERE 0', rows([], ['text']), rows([], ['bigint']), '0.2');
  assert.deepEqual([t.fresh.length, Object.keys(t.known), Object.keys(t.open)], [1, [], ['write-reads-its-own-table', 'type-without-values']]);
  assert.equal(t.fresh[0].where, '0.0');
});

test('a seed makes the same statements again', () => {
  for (const part of [require('./parts/nesting'), require('./parts/dates'), require('./parts/json')]) {
    const make = (seed) => Array.from({ length: 50 }, (_, i) => part.next(random(seed, part.name, 3, i), i));
    assert.deepEqual(make(1), make(1));
    assert.notDeepEqual(make(1), make(2));
  }
});

test('what is excused has a receipt that says so', () => {
  const onFile = JSON.parse(fs.readFileSync(path.join(__dirname, 'receipts', 'answers.json'))), steps = fs.readFileSync(path.join(__dirname, 'receipts', 'steps.md'), 'utf8');
  for (const k of known) {
    const one = cases[k.receipt];
    if (k.receipt) assert.ok(one && onFile[k.receipt] && steps.includes(`<a id="${k.receipt}"></a>`), `${k.id}: no receipt ${k.receipt}`);
    if (k.open) assert.ok(!one || (one.claim === 'differs' && !one.wrong), `${k.id} is a fault, its receipt says otherwise`);
    else assert.ok(one && one.claim === 'differs' && one.wrong && one.itself.length, `${k.id} is excused without a receipt where MySQL itself gives nadb's answer`);
  }
  assert.deepEqual(Object.keys(onFile), Object.keys(cases));
  const target = require('./mysql-versions.json')[0].version;
  for (const [n, was] of Object.entries(onFile)) {
    assert.equal(was.mysql_version, target, n);
    assert.deepEqual(faults(cases[n], was).out, [], n); assert.deepEqual(was.steps, JSON.parse(JSON.stringify(cases[n].steps)), n);
  }
});

// Our own version is written down once, in Cargo.toml (-rc.1 and the like left out). The pages that name the newest release follow it.
const pageOf = f => fs.readFileSync(path.join(__dirname, '..', f), 'utf8');
const ours = pageOf('Cargo.toml').match(/^version = "(\d+\.\d+\.\d+)/m)[1];
const newer = (a, b) => a.localeCompare(b, 'en', { numeric: true }) > 0;

function otherReleases(read, version) {
  const places = [
    ['README.md', /Version (\d+\.\d+\.\d+), experimental/g],
    ['docs/ROADMAP.md', /newest release is (\d+\.\d+\.\d+)/g],
    ['docs/known-faults.md', /newest release is (\d+\.\d+\.\d+)/g],
    ['docs/18-repeat-the-tests.md', /(?:git checkout v|releases\/download\/v|nadb-)(\d+\.\d+\.\d+)(?!-linux-x86_64 nadb )/g], // (not the program of the DELETE comparison: its result is on file)
  ];
  return places.flatMap(([page, named]) => {
    const all = [...read(page).matchAll(named)].map(m => m[1]);
    return all.length ? all.filter(v => v !== version).map(v => `${page}: ${v}, Cargo.toml says ${version}`) : [`${page}: names no version where it should`];
  });
}

test('README, roadmap, known faults and doc 18 name the version of Cargo.toml', () => {
  assert.deepEqual(otherReleases(pageOf, ours), []);
  for (const page of ['README.md', 'docs/ROADMAP.md', 'docs/known-faults.md', 'docs/18-repeat-the-tests.md']) {
    assert.ok(otherReleases(f => f === page ? pageOf(f).replaceAll(ours, '0.0.9') : pageOf(f), ours).length, `${page}: a wrong version is not noticed`);
  }
});

// A promise for a version that is out, or whose repairs are listed as "Fixed in", is out of date. It does not see a promise in other words
// ("planned: 0.1.4", "until 0.1.4"), one without a version, nor whether a thing said to be in a version is in it.
function stalePromises(text, version) {
  const promise = /\b(?:being \w+|planned|due|meant|comes?|coming|will \w+|to be \w+)\s+(?:for|with|in|from)\s+(?:version\s+)?v?(\d+\.\d+\.\d+)/gi;
  return [...text.matchAll(promise)].filter(m => !newer(m[1], version)).map(m => `${text.slice(0, m.index).split('\n').length}: "${m[0].replace(/\s+/g, ' ')}"`);
}

test('no page promises something for a version that is done', () => {
  const done = [...pageOf('docs/known-faults.md').matchAll(/^## Fixed in (\d+\.\d+\.\d+)$/gm)].map(m => m[1]).concat(ours).reduce((a, b) => newer(b, a) ? b : a);
  const history = ['docs/ROADMAP.md']; // says which version a thing was decided for
  const inside = d => fs.readdirSync(path.join(__dirname, '..', d)).filter(f => f.endsWith('.md')).map(f => `${d}/${f}`);
  const pages = ['README.md', 'ui/README.md', 'monitoring/README.md', ...inside('compat'), ...inside('docs')].filter(p => !history.includes(p));
  assert.deepEqual(pages.flatMap(p => stalePromises(pageOf(p), done).map(w => `${p}:${w}, and ${done} is done`)), []);
  // What docs/14 said when triggers had moved to 0.1.5, and a promise broken over two lines.
  assert.equal(stalePromises('Status: being built for 0.1.4, in the steps of section 8.', '0.1.4').length, 1);
  assert.equal(stalePromises('Repaired, comes\n  with 0.1.4.', '0.1.10').length, 1);
  assert.deepEqual(stalePromises('Status: being built for 0.1.5. In 0.1.4 it is refused.', '0.1.4'), []);
});

test('the greeting and SQL server version follow the MySQL target', () => {
  const target = require('./mysql-versions.json').find(v => v.role === 'target');
  const declared = pageOf('crates/nadb-sql/src/query.rs').match(/pub const SERVER_VERSION: &str = "([^"]+)";/);
  assert.equal(declared[1], target.version + '-nadb');
});

// The version we are measured by is written down once, in mysql-versions.json. A page that names another
// one is out of date, unless it is here with the reason. What was measured keeps the version it was measured on.
test('README and docs name no other MySQL than the target', () => {
  const root = path.join(__dirname, '..'), target = require('./mysql-versions.json')[0].version;
  const older = {
    'README.md': ['MySQL 5.6.51, the oldest one tried', 'MySQL 5.7.44, 8.0.46, 8.4.13 | Yes', 'to 11:50 UTC | MySQL 8.0.46 |'], // dumps that load, and the measurement beside it
    'compat/README.md': ['MySQL 8.4.13 and 8.0.46 on ports'], // the comparison with older versions
    'docs/06-access-control.md': ['on MySQL 8.0.45, `crates/nadb/src/hosts.rs`'], // measured
    'docs/10-mysql-protocol.md': ['MySQL 8.4 beside it'], // measured
    'docs/11-backup.md': ['mysqldump 8.0.46 dumps nothing'], // a fault of that version
    'docs/known-faults.md': ['nadb answers as MySQL 8.0.46 did'], // measured
  };
  const named = /(?:MySQL|mysqldump)(?:'s)?\s+(\d+\.\d+(?:\.\d+)?)(?! s\b)|(?<!TiDB )\b([89]\.\d+\.\d+)\b/g;
  const pages = ['README.md', 'compat/README.md', ...fs.readdirSync(path.join(root, 'docs')).filter(f => f.endsWith('.md')).map(f => 'docs/' + f)];
  const wrong = [];
  let seen = 0;
  for (const page of pages) {
    let text = fs.readFileSync(path.join(root, page), 'utf8');
    for (const known of older[page] || []) {
      if (!text.includes(known)) wrong.push(`${page}: "${known}" is no longer there, take it out of this list`);
      text = text.replace(known, known.replace(/\d/g, '_'));
    }
    for (const m of text.matchAll(named)) {
      if ((m[1] || m[2]) === target) seen++;
      else wrong.push(`${page}:${text.slice(0, m.index).split('\n').length}: ${m[0]}, the target is ${target}`);
    }
  }
  assert.deepEqual(wrong, []);
  assert.ok(seen, 'no page names the target');
});

test('a claim that the answers do not bear out is noticed', () => {
  const says = (one, nadb, mysql) => faults(one, { nadb, mysql }).out.length > 0;
  assert.equal(says({ claim: 'same' }, ['1', '2'], ['1', '2']), false);
  assert.equal(says({ claim: 'same' }, ['1', '2'], ['1', '3']), true);
  assert.equal(says({ claim: 'differs' }, ['1'], ['1']), true);
  assert.equal(says({ claim: 'differs' }, ['ERROR 1264: a'], ['ERROR 1265: a']), false);
  const theirs = (itself, nadb, mysql, wrong = 'mysql') => says({ claim: 'differs', wrong, itself }, nadb, mysql);
  assert.equal(theirs([[1, 2]], ['a', 'a'], ['b', 'a']), false);
  assert.equal(theirs([[1, 2]], ['a', 'a'], ['b', 'a'], 'neither'), false);
  assert.equal(theirs([[1, 2]], ['a', 'c'], ['b', 'c']), true); // MySQL never says a
  assert.equal(theirs([], ['a', 'a'], ['b', 'a']), true); // no step named
  assert.equal(theirs([[1, 2]], ['a', 'a', 'x'], ['b', 'a', 'y']), true); // step 3 is not explained
  assert.equal(theirs([[1, 1]], ['a'], ['b']), true);
  assert.equal(theirs([[1, 2]], ['a', 'a'], ['b', 'a'], 'us'), true);
});

test('the release check leaves existing directories and links alone', t => {
  const dir = fs.mkdtempSync(path.join(require('os').tmpdir(), 'not-worse-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const check = out => {
    const result = require('child_process').spawnSync('bash',
      [path.join(__dirname, '../scripts/not-worse.sh'), process.execPath, process.execPath, '24099'],
      { env: { ...process.env, OUT: out }, encoding: 'utf8' });
    assert.equal(result.status, 2, result.stderr);
    assert.match(result.stderr, /not-worse: OUT must/);
  };
  const out = path.join(dir, 'results'), sentinel = path.join(out, 'data-sentinel', 'keep');
  fs.mkdirSync(path.dirname(sentinel), { recursive: true });
  fs.writeFileSync(sentinel, 'untouched');
  check(out);
  assert.equal(fs.readFileSync(sentinel, 'utf8'), 'untouched');
  assert.deepEqual(fs.readdirSync(out), ['data-sentinel']);
  const file = path.join(dir, 'outside');
  fs.writeFileSync(file, 'keep');
  fs.symlinkSync(file, path.join(out, 'old'));
  check(out);
  assert.equal(fs.readFileSync(file, 'utf8'), 'keep');
  const link = path.join(dir, 'link');
  fs.symlinkSync(out, link);
  check(link);
  check(path.join(link, 'new-output'));
  assert.ok(!fs.existsSync(path.join(out, 'new-output')));
  const dangling = path.join(dir, 'dangling');
  fs.symlinkSync(path.join(dir, 'missing'), dangling);
  check(dangling);
  assert.ok(!fs.existsSync(path.join(dir, 'missing')));
});

test('a meant refusal of a bound date is allowed by its exact history and all three answers', () => {
  const { verdict } = require('./value-order'), allow = require('./value-order-bound.json');
  const run = (k, p, n, m, a = allow) => verdict([{ [k]: p }, { [k]: n }, { [k]: m }], a, () => {});
  assert.equal(new Set(allow.cases).size, 28);
  const name = 'strict | m < ? | one | own | day';
  assert.equal(run(name, '2367', 'E1292', '367'), 0);
  assert.equal(run(name, '2367', 'E1292', '367', null), 1);
  assert.equal(run(name.replace('own', 'none'), '2367', 'E1292', '367'), 1);
  assert.equal(run(name.replace('m <', 'a <'), '2367', 'E1292', '367'), 1);
  assert.equal(run(name, '367', 'E1292', '367'), 1);
  assert.equal(run(name, '2367', 'E1366', '367'), 1);
  assert.equal(run(name, '2367', '67', '367'), 1);
});

test('the public suite: records, answers and sorting', () => {
  const { records, differs } = require('./public-suite');
  const r = records('hash-threshold 8\n\nstatement ok\nCREATE TABLE t(a INT)\n\nstatement error\nSELECT\n\nskipif mysql # not here\nquery I nosort\nSELECT 1\n----\n1\n\n'
    + 'onlyif mysql\nquery IT rowsort x-1\nSELECT a,\n  b FROM t\n----\n1\na\n2\n(empty)\n\nonlyif sqlite\nhalt\n\nquery I valuesort\nSELECT 3\n----\n3 values hashing to d6fe8fa29dc5e4efc06f1e3e8a5e4a52\n\nhalt\n\nquery I nosort\nSELECT 9\n----\n9\n');
  assert.deepEqual(r.map(x => [x.sql, x.fails, x.types]), [['CREATE TABLE t(a INT)', false, undefined], ['SELECT', true, undefined], ['SELECT a,\n  b FROM t', undefined, 'IT'], ['SELECT 3', undefined, 'I']]);
  assert.equal(differs(r[2], [['2', ''], [1, 'a']], {}), null);
  assert.match(differs(r[2], [[1, 'a']], {}), /right is/);
  assert.match(differs(r[2], [], {}), /answered nothing/);
  assert.match(differs(r[2], [['2', ''], [1, 'a']], { 'x-1': 'other' }), /same question/);
  const q = { types: 'RI', sort: 'nosort', want: ['1.500', '0', 'NULL', '7'] };
  assert.equal(differs(q, [[1.5, 'text'], [null, '7x']], {}), null);
  assert.ok(differs(r[3], [[3]], {}), 'a wrong hash');
});

test('the made-up queries give one number beside the one on file', () => {
  const { line } = require('./made-up'), held = { queries: 10, wrong: 3 }, r = (cases, differ) => ({ 'strict d': { NEW: { cases, differ } } });
  assert.match(line([r(4, 1), r(6, 2)], held), /3 of 10 unlike MySQL, the same as/);
  assert.match(line([r(10, 5)], held), /2 WORSE than/);
  assert.match(line([r(10, 1)], held), /2 better than/);
  assert.match(line([r(9, 1)], held), /not measured/);
});

test('a kept DELETE fails for fewer rows, and allows only a named refusal with both answers', () => {
  const { verdict } = require('./value-order');
  const allow = require('./value-order-0.1.0.json');
  const name = 'strict | y = ? | d15 | own | empty', lines = [];
  const run = (key, old, next, mysql, list) =>
    verdict([old, next, mysql].map(r => ({ [key]: r })), list, line => lines.push(line));
  assert.equal(new Set(allow.cases).size, 19);
  assert.equal(run(name, '234567', 'E1292', '234567'), 1);
  assert.equal(run(name, '234567', 'E1292', '234567', allow), 0);
  assert.ok(lines.some(line => line.includes(allow.reason)));
  assert.ok(lines.some(line => line.startsWith('ALLOWED') && line.includes(name)));
  assert.equal(run(name.replace('own', 'other'), '234567', 'E1292', '234567', allow), 1);
  assert.equal(run(name, '1234567', 'E1292', '1234567', allow), 1);
  assert.equal(run(name, '234567', 'E1293', '234567', allow), 1);
  assert.equal(run(name, '234567', '1234567', '234567', allow), 1);
  assert.equal(run(name, '234567', '34567', '1234567', allow), 1);
  assert.equal(run(name, '234567', '234567', '234567'), 0);
  assert.throws(() => verdict([{}, {}, {}]), /nothing was measured/);
});

test('value-order counts a repeated expression once and fails when only the new program refuses', () => {
  // Run the CLI with a stand-in driver. No socket or database is needed.
  const result = require('child_process').spawnSync(process.execPath, ['-e', `
    require('mysql2/promise').createConnection = async ({ port }) => ({
      query: async () => [${JSON.stringify(require('./value-order').ROWS)}],
      prepare: async () => ({
        execute: async () => { if (port === 24001) throw { errno: 1292 }; },
        close: async () => {},
      }),
      end: async () => {},
    });
    process.argv.splice(1, 0, require.resolve('./value-order'), '24000', '24001', '24002');
    require('module').runMain();
  `], { cwd: __dirname, env: { ...process.env, EXPR: 'NOT (? BETWEEN d AND 5)', VALUE_ORDER_ALLOW: '' }, encoding: 'utf8' });
  assert.equal(result.status, 1, result.stderr);
  const counts = JSON.parse(result.stdout.split('\n')[0]);
  assert.equal(counts.newTooMany, 0);
  assert.equal(counts.newWorse, 1260);
});

test('TIME comparisons repeat both values across the change', () => {
  const { histories } = require('./value-order');
  const [before, after, values] = histories('NULLIF(m, ?) IS NULL').find(([a]) => a.join() === 'overflow,stamp');
  assert.deepEqual(before, after);
  assert.deepEqual(before.map(k => values[k]), [8400000, '2024-01-01 10:00:00']);
});

// Exercise the CLI with a stand-in connection. It refuses the 1024th
// statement and checks that repeated executions keep their connection.
function gate(t, fault, list = ['d + 1']) {
  const dir = fs.mkdtempSync(path.join(require('os').tmpdir(), 'comparisons-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const file = path.join(dir, 'list');
  if (list) fs.writeFileSync(file, list.join('\n'));
  const driver = [
    "const owner = new Map(), fault = process.env.FAULT;",
    "require('mysql2/promise').createConnection = async ({port}) => {",
    "  const seen = new Set();",
    "  const base = Array.from({length:7}, (_, i) => [i+1]); let table, left;",
    "  const query = async ({sql}) => {",
    "    if (sql.startsWith('CREATE TABLE t')) table = [];",
    "    if (sql.startsWith('INSERT INTO t')) {",
    "      const id = table.length + 1, row = [port === 24001 && id === 1 ? 9 : id];",
    "      if (fault === 'g') row.push('value'); table.push(row);",
    "    }",
    "    if (sql.startsWith('DELETE')) left = base.filter(([id]) => id !== (port === 24001 ? 1 : 2));",
    "    if (sql.startsWith('DELETE') && fault === 'growingDelete') left = base.slice(port === 24002 ? 1 : port === 24000 ? 2 : 3);",
    "    if (sql === 'ROLLBACK') left = null;",
    "    return [sql.startsWith('SELECT * FROM t') ? table : left || base];",
    "  };",
    "  return { query, end: async () => {}, execute: async ({sql}, args) => {",
    "    const key = port + sql;",
    "    if (owner.has(key) && owner.get(key) !== seen) throw Error('lost statement');",
    "    owner.set(key, seen); seen.add(sql);",
    "    if (seen.size >= 1024 || fault === 'limit') throw { errno: 1461 };",
    "    if (fault === 'disconnect') throw Error('lost connection');",
    "    if (fault === 'busy') throw { errno: 1105, message: 'server busy' };",
    "    if (fault === 'refusal' && port !== 24002) throw { errno: 1292 };",
    "    if (fault === 'sameWrong') return [[[port === 24002 ? 1 : 0]]];",
    "    return [[args]];",
    "  } };",
    "};",
    "process.argv.splice(1, 0, require.resolve('./not-worse'), '24000', '24001', '24002', process.env.FILE, fault === 'growingDelete' ? 'd' : ['g','k','c','d'].includes(fault) ? fault : 'p');",
    "require('module').runMain();",
  ].join('\n');
  return require('child_process').spawnSync(process.execPath, ['-e', driver], {
    cwd: __dirname, encoding: 'utf8', env: { ...process.env, FAULT: fault, FILE: file, GATE_FRESH: '', GATE_PART: '0/1', GATE_KEEP: '' },
  });
}

test('the release script rejects an explicit missing or empty list before starting servers', t => {
  const dir = fs.mkdtempSync(path.join(require('os').tmpdir(), 'comparison-list-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const file = path.join(dir, 'empty');
  fs.writeFileSync(file, '  \n');
  for (const LIST of ['', file, path.join(dir, 'missing')]) {
    const r = require('child_process').spawnSync('bash',
      [path.join(__dirname, '../scripts/not-worse.sh'), process.execPath, process.execPath, '24099'],
      { env: { ...process.env, LIST }, encoding: 'utf8' });
    assert.equal(r.status, 2);
    assert.match(r.stderr, /LIST must/);
  }
});

test('an absent or empty list cannot pass', t => {
  for (const list of [null, [], [' ', '  ']]) {
    const r = gate(t, '', list);
    assert.equal(r.status, 2, r.stderr);
    assert.match(r.stderr, /NOT MEASURED/);
  }
});
test('kept statement groups preserve histories on both sides of a table change', t => {
  const list = Array.from({length: 1601}, (_, i) => 'col' + i + ' + 1');
  list.push('col0 + 2');
  const r = gate(t, '', list);
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /Measured 3204 of 3204 cases/);
});
test('a lost connection, busy server or statement limit is no measurement', t => {
  for (const fault of ['disconnect', 'busy', 'limit']) {
    const r = gate(t, fault);
    assert.equal(r.status, 2, r.stderr);
    assert.match(r.stderr, /NOT MEASURED/);
    assert.match(r.stderr, /Measured 0 of 2/);
  }
});
test('the same refusal from both versions still counts when MySQL accepts', t => {
  const r = gate(t, 'refusal');
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /2 both wrong/);
  const lines = [];
  require('./value-order').verdict([{q: 'E1292'}, {q: 'E1292'}, {q: '123'}], null, x => lines.push(x));
  assert.equal(JSON.parse(lines[0]).bothWrong, 1);
  assert.equal(JSON.parse(lines[0]).same, 0);
});

test('two equal wrong values count against MySQL on the final line', t => {
  const r = gate(t, 'sameWrong');
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /2 both wrong/);
  const last = r.stdout.trim().split('\n').at(-1);
  for (const mode of ['strict', 'loose']) {
    const part = last.split(' | ').find(p => p.startsWith(mode + ' p '));
    assert.match(part, /OLD differs from MySQL: 1 of 1 cases/);
    assert.match(part, /NEW differs from MySQL: 1 of 1 cases/);
  }
});

test('DELETE differences are classified by the rows lost and by refusals', () => {
  const { record, describe } = require('./absolute'), report = {};
  for (const side of ['OLD', 'NEW']) {
    for (const [got, expected] of [['left 2,3','left 1,3'], ['left 1,2','left 2'], ['E1292','left 1'], ['left 1','E1292'], ['left 1','left 1']])
      record(report, 'strict d', side, [got], [expected], true);
  }
  assert.match(describe(report), /NEW differs from MySQL: 4 of 5 cases .*too many 1, too few 1, refuses 1, runs where refused 1/);
});

test('nested ranges and lists exercise every ordered pair in every position, positive and negative', () => {
  const { nested } = require('./parts/oneof');
  const seen = new Set(), literals = new Set();
  for (let n = 0; n < 21000; n++) {
    const { form, place, pair, neg, sql } = nested(random('1234', 'oneof', n), n);
    assert.match(sql, / BETWEEN | IN /);
    if (!form) literals.add(sql);
    else {
      assert.ok(sql.includes(form === 'case' ? 'CASE g' : form.toUpperCase() + '('));
      seen.add([form, place, pair, neg].join('/'));
    }
  }
  assert.equal(literals.size, 144);
  assert.ok(literals.has("SELECT (GREATEST(DATE'2020-01-01',CAST('[1]' AS JSON)) BETWEEN 9.5 AND 'abc') AS hit"));
  for (const a of 'tiunfdmhjbeysvrza') for (const b of 'tiunfdmhjbeysvrza')
    for (const f of ['greatest', 'least', 'coalesce', 'if', 'case', 'concat'])
      for (const slot of ['value', 'lower', 'upper', 'needle', 'first', 'last'])
        for (const neg of ['', 'NOT ']) assert.ok(seen.has([f, slot, a + ' ' + b, neg].join('/')));
});

// A reply saying one row changed is compatible with changing the wrong row.
// Drive the real runner, including the path where the first replies differ.
test('generated writes compare every table even after a different reply', async () => {
  const { Server } = require('./lib/server');
  const { runPart } = require('./lib/run');
  const save = { open: Server.prototype.open, ask: Server.prototype.ask };
  try {
    Server.prototype.open = async function () { return this; };
    for (const verb of ['INSERT INTO', 'UPDATE', 'DELETE FROM', 'REPLACE INTO']) for (const error of [false, true]) {
      Server.prototype.ask = async function (sql) {
        if (/^SELECT \* FROM t\b/.test(sql)) return rows(this.name === 'nadb' ? [[1, 0], [2, 1]] : [[1, 1], [2, 0]]);
        if (sql.startsWith(verb) && error && this.name === 'nadb') return { error: 1292, message: 'test' };
        return { done: 'ok 1 changed 1 id 0' };
      };
      const part = { name: 'planted', tables: ['t'], setup: () => [], perRound: 1, next: () => verb + ' t' };
      const got = await runPart(part, { at: [0, 0], seed: '1', log() {} });
      assert.ok(got.fresh.some(x => /SELECT \* FROM t/.test(x.sql)), verb + ' ' + error);
    }
  } finally { Object.assign(Server.prototype, save); }
});

test('the release check replays the changed statement and its table separately', async () => {
  const { sample, regressions } = require('./oneof-check');
  const part = {
    async run({ tally, open }) {
      const c = await open('nadb');
      await tally.judge('DELETE', c.packet, { done: 'ok 1' }, '0.0');
      await tally.judge('DELETE; SELECT *', c.answer, rows([[1]]), '0.1');
      await tally.judge('SELECT 2', rows([[3]]), rows([[2]]), '1.0');
    },
  };
  const run = (packet, answer) => sample(part, '1234', async () => ({ packet, answer, close() {} }));
  const a = await run({ done: 'ok 1' }, rows([[1]]));
  const b = await run({ done: 'ok 2' }, rows([[2]]));
  const calls = [];
  const wrong = await regressions(a, b, 2, async id => { calls.push(id); return a.get(id); });
  assert.deepStrictEqual(calls, ['0.0', '0.1']);
  assert.deepStrictEqual(wrong.map(x => x.where), calls);
  assert.deepStrictEqual(await regressions(a, a, 2, () => assert.fail()), []);
  await assert.rejects(regressions(a, b, 2, async () => undefined), /confirm/);
  await assert.rejects(regressions(a, b, 2, async id => b.get(id)), /confirm/);
  await assert.rejects(regressions(a, b, 2, async id => ({ ...a.get(id), mysql: { done: 'ok 3' } })), /confirm/);
  await assert.rejects(regressions(a, b, 3), /missing round/);
  await assert.rejects(run({ error: 'no answer' }, rows([[1]])), /interrupted/);
  await assert.rejects(run({ error: 1205 }, rows([[1]])), /interrupted/);
  await assert.rejects(run({ error: 1105, message: 'server busy' }, rows([[1]])), /interrupted/);
  b.delete('0.1');
  await assert.rejects(regressions(a, b, 2), /different numbers/);
});

test('where the answer of MySQL depends on how it is asked: nothing passes but the exact case, unchanged', () => {
  const { cases, judge, listed } = require('./inconsistent');
  const page = fs.readFileSync(path.join(__dirname, 'inconsistent.md'), 'utf8');
  for (const one of cases) {
    const ways = Object.keys(one.mysql.rows), v = one.mysql.versions[0], all = (x) => Object.fromEntries(ways.map((w) => [w, x]));
    assert.ok(page.includes('## ' + one.id));
    const mysql = { out: { ...one.mysql.rows } }, refuses = { out: all('E1235'), touched: [] }, right = { out: all(one.expected), touched: [] };
    const counts = (...x) => { const r = judge(one, ...x); return [r.review.length, r.wrong.length, r.refused.length]; };
    assert.deepStrictEqual(counts(v, '', mysql, right), [0, 0, 0]);
    assert.deepStrictEqual(counts(v, '', mysql, refuses), [0, 0, ways.length]);
    assert.deepStrictEqual(counts('8.0.99', '', mysql, right), [1, 0, 0]); // a version nobody measured
    for (const fixed of one.mysql.right) {
      assert.deepStrictEqual(counts(fixed, '', { out: all(one.expected) }, right), [0, 0, 0]);
      assert.ok(counts(fixed, '', mysql, right)[0] > 0); // the old answers on a version that was right
    }
    for (const w of ways) {
      assert.deepStrictEqual(counts(v, '', { out: { ...mysql.out, [w]: '6' } }, right), [1, 0, 0]); // MySQL changed
      assert.deepStrictEqual(counts(v, '', { out: { ...mysql.out, [w]: undefined } }, right), [1, 0, 0]);
      for (const x of ['1,2', '', 'E1292', undefined]) assert.deepStrictEqual(counts(v, '', mysql, { out: { ...right.out, [w]: x }, touched: [] }), [0, 1, 0]); // MySQL's rows are wrong for nadb too
    }
    assert.strictEqual(counts(v, '', mysql, { out: all('E1235'), touched: ['UPDATE: 1'] })[1], 1); // refused, and wrote
    const { seed, where, sql } = one.oneof;
    assert.ok(listed(seed, where, sql, { error: 1235 }));
    for (const x of [['1234', where, sql, { error: 1235 }], [seed, '16369.0', sql, { error: 1235 }], [seed, where, sql + ' ', { error: 1235 }], [seed, where, sql, { done: 'ok 4' }], [seed, where, sql, { error: 1292 }], [seed, where, sql, undefined]]) assert.ok(!listed(...x));
  }
});

test('the release check rejects duplicate IDs and statement drift', async () => {
  const { sample, regressions } = require('./oneof-check');
  const part = { async run({ tally }) {
    for (let n = 0; n < 2; n++) await tally.judge('SELECT 1', rows([[1]]), rows([[1]]), '0.0');
  } };
  await assert.rejects(sample(part, '1234'), /duplicate/);
  await assert.rejects(regressions(new Map([['0.0', { sql: 'a' }]]), new Map([['0.0', { sql: 'b' }]]), 1), /different statements/);
});

test('oneof checks unprojected columns after a write and before rollback', async () => {
  const part = require('./parts/oneof');
  const at = [0, 0];
  while (!part.next(random('1234', 'oneof', at[0])).write) at[0]++;
  for (const error of [false, true]) {
    const tally = new Tally(part, {});
    const open = async (name) => ({
      ask: async q => {
        if (/^SELECT \* FROM oo/.test(q)) return rows([[1, 0, name === 'mysql' ? 1 : 2]]);
        if (/^(DELETE|UPDATE)/.test(q) && error && name === 'nadb') return { error: 1292 };
        return { done: 'ok 1 changed 1 id 0' };
      }, close() {},
    });
    await part.run({ tally, opt: { seed: '1234', at, log() {} }, random, open });
    assert.ok(tally.fresh.some(x => /SELECT \* FROM oo/.test(x.sql)));
  }
});

test('gate inserts and deletes reveal an unexpected id, changed value or partial write', () => {
  const { inserted, deleted } = require('./lib/after');
  const base = [[1, 'a'], [2, 'b']];
  assert.equal(inserted(base.slice(0, 1), [[1, 'a']]), 'ok');
  assert.notEqual(inserted(base.slice(0, 1), [[2, 'b']]), 'ok');
  assert.notEqual(inserted(base.slice(0, 1), [[1, 'b']]), 'ok');
  assert.notEqual(deleted(base, [[1, 'a']]), deleted(base, [[2, 'b']]));
  assert.notEqual(deleted(base, [[1, 'a']]), deleted(base, [[1, 'c']]));
  assert.notEqual(deleted(base, [[1, 'a']], 'E1292'), deleted(base, base, 'E1292'));
});

// Exercise the real parts and their transaction order. A packet alone
// gives no indication which of two rows a server chose.
test('a wrong row is seen by every ordinary write generator', async () => {
  const { Server } = require('./lib/server');
  const { runPart } = require('./lib/run');
  const { write } = require('./lib/after');
  const save = { open: Server.prototype.open, ask: Server.prototype.ask };
  const tested = [];
  try {
    Server.prototype.open = async function () { return this; };
    Server.prototype.ask = async function (sql) {
      if (/^SELECT \* FROM /.test(sql)) return rows([[1, this.name === 'nadb' ? 0 : 1], [2, this.name === 'nadb' ? 1 : 0]]);
      return { done: 'ok 1 changed 1 id 0' };
    };
    for (const part of fs.readdirSync(path.join(__dirname, 'parts')).sort().flatMap(f => require('./parts/' + f))) {
      if (part.run || !part.next) continue;
      let made;
      for (let n = 0; n < 6 && !made; n++) {
        part.setup(random(1234, part.name, n, 'setup'));
        for (let i = 0; i < Math.min(part.perRound, 100); i++) {
          const q = part.next(random(1234, part.name, n, i), i);
          if (write(q.sql || q)) { made = q; break; }
        }
      }
      if (!made) continue;
      tested.push(part.name);
      const p = { ...part, second: false, setup: () => [], next: () => made };
      const t = await runPart(p, { db: 'sample', at: [0, 0], seed: '1234', log() {} });
      assert.ok(t.after.length, part.name);
    }
    assert.deepEqual(tested, ['alters', 'chars', 'collations', 'ignore', 'insertids', 'joinwrites', 'jsondocs', 'lax',
      'marks', 'members', 'names', 'params', 'upserts', 'variables', 'warnings', 'zones']);
  } finally { Object.assign(Server.prototype, save); }
});

test('all four write forms of not-worse see a wrong row with unchanged count', t => {
  for (const form of ['d', 'g', 'k', 'c']) {
    const r = gate(t, form);
    assert.equal(r.status, 1, form + ': ' + r.stderr + r.stdout.slice(0, 200));
    assert.match(r.stdout, /2 worse/);
  }
});

test('value-order notices a different survivor on the first execution only', () => {
  const r = require('child_process').spawnSync(process.execPath, ['-e', `
    const original = ${JSON.stringify(require('./value-order').ROWS)};
    require('mysql2/promise').createConnection = async ({port}) => {
      let data, run;
      return {
        query: async q => {
          if (q.startsWith('INSERT')) { data = structuredClone(original); run = 0; }
          if (q.startsWith('ALTER')) for (const row of data) row.push(null);
          if (q === 'BEGIN') run++;
          return [run ? data.filter(([id]) => id !== (run === 1 && port === 24001 ? 1 : 2)) : structuredClone(data)];
        },
        prepare: async () => ({ execute: async () => {}, close: async () => {} }), end: async () => {},
      };
    };
    process.argv.splice(1, 0, require.resolve('./value-order'), '24000', '24001', '24002');
    require('module').runMain();
  `], { cwd: __dirname, env: { ...process.env, EXPR: 'y = ?', VALUE_ORDER_ALLOW: '' }, encoding: 'utf8' });
  assert.equal(r.status, 1, r.stderr);
  assert.equal(JSON.parse(r.stdout.split('\n')[0]).newTooMany, 84);
});

// Scripted parts use their own connections, outside runPart's loop.
// Only the added table read sees a fault. All write replies are equal.
test('scripted writes check the rows on an equal packet', async () => {
  const { Server } = require('./lib/server');
  const save = { open: Server.prototype.open, ask: Server.prototype.ask };
  try {
    Server.prototype.open = async function () { return this; };
    Server.prototype.ask = async function (q) {
      if (/^SELECT CONNECTION_ID/.test(q)) return rows([[1]]);
      if (/^SELECT \* FROM /.test(q)) return rows(this.name === 'nadb' ? [[1, 0], [2, 1]] : [[1, 1], [2, 0]]);
      return { done: 'ok 1 changed 1 id 0' };
    };
    const open = async name => {
      const c = new Server(name);
      c.conn = { prepare: async () => ({ close() {} }) };
      c.run = async () => ({ done: 'ok 1 changed 1 id 0' });
      c.close = () => {};
      return c;
    };
    for (const name of ['between', 'isolation', 'kept', 'modes', 'presets', 'locks']) {
      const part = require('./parts/' + name);
      const tally = new Tally(part, {});
      const limit = name === 'presets' ? 600 : 8;
      const seen = () => tally.fresh.some(x =>
        /(?:UPDATE |INSERT |DELETE |EXECUTE p3 ).*; (?:before, then |run [12], then )?SELECT \* FROM /s.test(x.sql));
      for (let n = 0; n < limit && !seen(); n++) {
        const opt = { db: 'sample', at: [n, 0], log() {}, seed: '1234' };
        await part.run({ tally, opt, random, open, named: q => q });
      }
      assert.ok(seen(), name);
    }
  } finally { Object.assign(Server.prototype, save); }
});

// A predicate rule cannot prove what any other column should contain.
const readBt = 'SELECT * FROM bt ORDER BY id';
const bt = o => ({ names: ['id', 'h', 'o'], types: ['int', 'time', 'text'], rows: [[1, '01:02:03', o]] });
for (const [condition, rule] of [
  ['h NOT BETWEEN ? AND ? -- with 5:00 and null', 'between-with-null'],
  ['h NOT BETWEEN ? AND ? -- with null and 5:00', 'between-with-null'],
]) {
  test(`a changed o after UPDATE ... ${condition} is independent of ${rule}`, async () => {
    const t = new Tally({ name: 'between' }, { json: true });
    const write = "UPDATE bt SET o='x' WHERE " + condition;
    await t.judge(write, { done: 'ok 0' }, { done: 'ok 1' }, '0.0');
    assert.equal(t.open[rule]?.count, 1);
    await t.judge(write + '; ' + readBt, bt('wrong'), bt('x'), '0.1');
    assert.equal(t.fresh.length, 1);
    assert.equal(t.open[rule].count, 1);
    assert.equal(t.fresh[0].read, readBt);
    assert.equal(t.fresh[0].formerly, rule);
  });
}
test('a planted post-write change cannot pass as a known fault even with --allow-open', async () => {
  const t = new Tally({ name: 'between' }, { plant: true });
  const sql = "UPDATE bt SET o='x' WHERE h IN (?, ?); " + readBt;
  const r = { chance: () => true, one: (...f) => f[2](), pick: a => a[0], below: () => 2 };
  await t.judge(sql, bt('x'), bt('x'), '0.1', r);
  assert.equal(t.planted, 1);
  assert.equal(t.excused.length, 0);
  assert.equal(t.missed.length, 0);
  // Exercise the independent exit guard even if a future rule is too wide.
  const { exitCode } = require('./compare');
  t.excused.push({ read: readBt, id: 'between-with-null', fault: true });
  assert.equal(exitCode([t], true), 1);
  assert.equal(exitCode([t], false), 1);
});

test('an explicit table check is independent of the label and type of failure', async () => {
  const t = new Tally({ name: 'between' }, { json: true });
  const label = "UPDATE bt SET o='x' WHERE h IN (?, ?) -- with 5 and 6";
  const after = 'SELECT id, o FROM bt ORDER BY id';
  for (const a of [bt('bad'), { ...bt('x'), rows: [] }, { error: 1105, message: 'lost' }]) {
    await t.read(label, after, a, bt('x'), '1.0');
  }
  assert.deepEqual(t.fresh.map(x => x.read), [after, after, after]);
  assert.deepEqual(t.fresh.map(x => x.kind), ['wrong', 'wrong', 'refused']);
  assert.deepEqual(t.open, {});
});

test('a planted ordinary answer reports the matching rule separately', async () => {
  const { exitCode } = require('./compare');
  const t = new Tally({ name: 'between' }, { plant: true });
  const r = { chance: () => true, one: (...f) => f[0]() };
  await t.judge('SELECT id FROM bt WHERE h NOT BETWEEN ? AND ? -- with null and 5:00', rows([[1]]), rows([[1]]), '0.0', r);
  assert.equal(t.excused[0].id, 'between-with-null');
  assert.ok(!t.excused[0].read);
  assert.equal(exitCode([t], true), 0);
  t.missed.push({ what: 'one cell' });
  assert.equal(exitCode([t], true), 1);
});

test('a SELECT after SET is an ordinary query, even when the label joins their text', async () => {
  const t = new Tally({ name: 'modes' }, { json: true });
  const q = "SET sql_mode = 'ANSI_QUOTES'; SELECT * FROM (SELECT 1 x) q";
  await t.judge(q, rows([[0]]), rows([[1]]), '0.0');
  assert.equal(t.fresh.length, 1);
  assert.ok(!t.fresh[0].read);
});

test('the schema-wide check runs alone while other parts can overlap', async () => {
  const { schedule } = require('./compare');
  const names = ['fixed-generated', 'fixed-checks', 'fixed-written'];
  const active = new Set(), seen = [];
  let peak = 0;
  await schedule(names.map(name => ({ name })), 3, async ({ name }) => {
    active.add(name);
    seen.push(name);
    if (active.has('fixed-checks')) assert.equal(active.size, 1);
    peak = Math.max(peak, active.size);
    await new Promise(resolve => setImmediate(resolve));
    active.delete(name);
  });
  assert.deepEqual(seen.sort(), names.sort());
  assert.equal(peak, 2);
});

test('release parameters preserve unsafe DECIMAL digits, including a trailing zero', () => {
  const { parameters } = require('./not-worse');
  const [sql, args] = parameters('i IN (9007199254740993.0, -9007199254740992.5, 1.0000000000000001, 9.50)');
  assert.equal(sql, 'i IN (?, -?, ?, ?)');
  assert.deepStrictEqual(args, ['9007199254740993.0', '9007199254740992.5', '1.0000000000000001', 9.5]);
});

test('matching prepared statement exhaustion is no answer', async () => {
  const t = new Tally({ name: 'oneof' }, {});
  const exhausted = { error: 1461 };
  await assert.rejects(t.judge('SELECT ?', exhausted, exhausted, '1.0'), /1461/);
  assert.equal(t.refusedByBoth, 0);
  assert.throws(() => require('./absolute').same('E1461', 'E1461'), /1461/);
});

test('kept parameter batches keep equal SQL together below the server limit', () => {
  const { groups, parameters } = require('./not-worse');
  const a = Array.from({ length: 1701 }, (_, i) => 'x' + i + ' = 1');
  const b = groups([...a, 'x0 = 2', 'x800 = 3']);
  assert.deepStrictEqual(b.map(g => new Set(g.map(e => parameters(e)[0])).size), [800, 800, 101]);
  assert.equal(b[0].at(-1), 'x0 = 2');
  assert.equal(b[1].at(-1), 'x800 = 3');
});

test('a predicate pattern cannot excuse oneof row loss or a wrong DELETE count', async ctx => {
  // Exercise the older conditional-expression rules even on a branch without them.
  const original = known.length;
  known.push({ id: 'oneof-date-list', part: 'oneof', open: true, kind: 'wrong', sql: / IN \(/ },
    { id: 'oneof-date-comparison', part: 'oneof', open: true, kind: 'wrong', sql: / > / });
  ctx.after(() => known.splice(original));
  const t = new Tally({ name: 'oneof' }, { plant: true });
  const r = { chance: () => true, one: f => f() };
  const read = 'lax: SELECT id FROM oo WHERE IFNULL(oo.m, oo.n) > oo.t ORDER BY id';
  const del = "lax: DELETE FROM oo WHERE COALESCE(oo.m, TIMESTAMP'2024-05-06 00:00:00', oo.m) NOT IN (oo.t, oo.t)";
  const a = rows([[1], [2]]), b = { done: 'ok 1 changed 0 id 0' };
  await t.judge(read, a, a, '0.0', r);
  await t.judge(del, b, b, '1.0', r);
  await t.judge(read, rows([[1]]), a, '0.0', r);
  await t.judge(del, { done: 'ok 2 changed 0 id 0' }, b, '1.0', r);
  assert.equal(t.planted, 2);
  assert.deepStrictEqual(t.excused, []);
  assert.equal(t.fresh.length, 2);
  t.fresh.length = 0;
  t.excused.push({ id: 'oneof-date-list', fault: true });
  assert.equal(require('./compare').exitCode([t], true), 1);
});

test('only abandoned release schemas for this prefix may be dropped', async () => {
  const { clean, schema } = require('./lib/gate-db');
  const tag = 'test_', suffix = '_0011223344556677';
  assert.match(schema('gate', tag), /^test_gate_\d+_[a-f0-9]{16}$/);
  assert.throws(() => schema('gate', 'bad-name'));
  const stale = 'test_gate_987654321' + suffix;
  const names = [stale, 'other_gate_987654321' + suffix, 'test_ord_987654321_0' + suffix,
    'test_gate_' + process.pid + suffix, 'test_oneof_987654321' + suffix,
    stale + 'x', 'test_gate_0' + suffix, 'test_gate_999', stale + '\n', 'test_anything'];
  const dropped = [];
  await clean({ query: async (sql, args) => {
    if (sql === 'SHOW DATABASES') return [names.map(x => [x])];
    if (sql.includes('PROCESSLIST')) return [args[0].includes('oneof') ? [[1]] : []];
    if (sql.startsWith('DROP DATABASE ')) dropped.push(sql);
    else assert.fail(sql);
  } }, tag);
  assert.deepStrictEqual(dropped, ['DROP DATABASE ' + stale, 'DROP DATABASE ' + names[2]]);
});

test('a different changed count needs the two measured MySQL join orders', async () => {
  const { joinOrders } = require('./parts/joinwrites');
  const sql = 'UPDATE wa JOIN wb ON wb.id=wa.x SET wa.y=COALESCE(wb.v,-1), wb.v=wb.v+1';
  const packet = n => ({ done: 'ok 16 changed ' + n + ' id 0' });
  const queries = [];
  const mysql = { ask: async q => {
    queries.push(q);
    return q.includes('STRAIGHT_JOIN') ? packet(q.startsWith('UPDATE wa') ? 15 : 14) : { done: 'ok' };
  } };
  const measured = await joinOrders(mysql, sql);
  assert.deepStrictEqual(queries, ['BEGIN', sql.replace(' JOIN ', ' STRAIGHT_JOIN '), 'ROLLBACK',
    'BEGIN', sql.replace('wa JOIN wb', 'wb STRAIGHT_JOIN wa'), 'ROLLBACK']);
  for (const [n, m, answers, pass] of [
    [15, 14, measured, true], [14, 15, measured, true], [13, 14, measured, false],
    [15, 14, [], false], [15, 14, [packet(15)], false], [15, 14, [packet(15), packet(15)], false],
    [15, 14, [packet(15), { error: 1105 }], false],
  ]) {
    const t = new Tally({ name: 'joinwrites' }, {});
    await t.judge(sql, packet(n), packet(m), '204.1', null, undefined, undefined, answers);
    assert.equal(t.known['joined-update-count']?.count || 0, +pass);
    assert.equal(t.fresh.length, pass ? 0 : 1);
  }
  assert.deepEqual(await joinOrders(mysql, sql + ' WHERE wa.id=2'), []);
  await assert.rejects(joinOrders({ ask: async q => q === 'ROLLBACK' ? { error: 1 } : packet(15) }, sql), /ROLLBACK/);
});

test('release comparison includes the mixed DATE and JSON writes around ALTER', async () => {
  const { sample, fixed } = require('./oneof-check');
  const sql = [];
  const answers = await sample(fixed, 'mixed', async name => ({
    ask: async (q, p) => {
      if (name === 'mysql') sql.push([q, p]);
      return q.startsWith('SELECT') ? rows([[3]]) : { done: 'ok 0 changed 0 id 0' };
    },
    close() {},
  }));
  assert.ok(answers.get('0.0').sql.includes('GREATEST(d,j) BETWEEN n AND e'));
  for (const n of [1, 2, 3, 4]) assert.match(answers.get(n + '.1').sql, /SELECT \* FROM/);
  const kept = sql.filter(([q]) => q.includes('BETWEEN ? AND ?'));
  assert.deepStrictEqual(kept.map(x => x[1]), [[9.5, 'abc'], [9.5, 'abc']]);
  const alter = sql.findIndex(([q]) => q.startsWith('ALTER'));
  assert.ok(sql.indexOf(kept[0]) < alter && alter < sql.indexOf(kept[1]));
});

test('a release replay cannot pass a missing table read or a changing reference', async () => {
  const { regressions } = require('./oneof-check');
  const change = { sql: 'lax: DELETE FROM t WHERE x', mysql: { done: 'ok 1' } };
  const a = new Map([['0.0', change]]);
  await assert.rejects(regressions(a, a, 1), /missing read/);
  a.set('0.1', { sql: change.sql + '; SELECT * FROM t', mysql: rows([[1]]) });
  const b = new Map(a);
  b.set('0.0', { ...change, mysql: { done: 'ok 2' } });
  await assert.rejects(regressions(a, b, 1), /different MySQL answers/);
});

test('all three release stages reject statement exhaustion', async () => {
  const { sample } = require('./oneof-check');
  const error = { error: 1461 };
  const part = { run: async ({ tally }) => tally.judge('SELECT ?', error, error, '0.0') };
  await assert.rejects(sample(part, '1234'), /1461/);
  const { verdict } = require('./value-order');
  assert.throws(() => verdict([{ q: 'E1461' }, { q: 'E1461' }, { q: 'E1461' }], null, () => {}), /1461/);
});

async function ranked(old, candidate, mysql, sql = 'SELECT v FROM t', repeat = old) {
  const { regressions } = require('./oneof-check');
  const item = answer => ({ sql, answer, mysql, difference: compare(answer, mysql) });
  const map = answer => {
    if (!sql.includes('; SELECT *')) return new Map([['0.0', item(answer)]]);
    const packet = { done: 'ok 1 changed 1 id 0' };
    return new Map([['0.0', { sql: sql.split(';')[0], answer: packet, mysql: packet }],
      ['0.1', item(answer)]]);
  };
  return regressions(map(old), map(candidate), 1, async () => item(repeat));
}

test('a type mismatch on OLD must not hide a wrong value on NEW', async () => {
  const [failure] = await ranked(rows([[1]], ['text']), rows([[2]]), rows([[1]]));
  assert.ok(failure);
  assert.equal(failure.before.level, 1);
  assert.equal(failure.after.wrong, 1);
});

test('missing two of two rows is worse than missing one', async () => {
  const [failure] = await ranked(rows([[2]]), rows([]), rows([[1], [2]]));
  assert.ok(failure);
  assert.equal(failure.before.missing, 1);
  assert.equal(failure.before.wrong, 0);
  assert.equal(failure.after.missing, 2);
  assert.deepEqual(await ranked(rows([]), rows([[2]]), rows([[1], [2]])), []);
});

test('writes cannot trade damage to one row or column for another', async () => {
  const sql = 'lax: UPDATE oo SET o=o+1; SELECT * FROM oo ORDER BY id';
  const table = a => ({ ...rows(a), names: ['id', 'o', 'v'], types: ['int', 'int', 'int'] });
  const wanted = table([[1,1,0],[2,1,0]]), old = table([[1,0,0],[2,1,0]]);
  for (const next of [[[1,1,0],[2,0,0]], [[1,1,1],[2,1,0]], [[1,1,0]], [[1,0,0],[2,1,0],[3,0,0]]]) {
    assert.equal((await ranked(old, table(next), wanted, sql)).length, 1);
  }
  assert.deepEqual(await ranked(old, old, wanted, sql), []);
  const removed = table([[2,1,0]]);
  assert.equal((await ranked(removed, table([[1,1,0]]), wanted, sql)).length, 1);
});

test('a regression requires the same old answer on replay, including a previously wrong answer', async () => {
  await assert.rejects(ranked(rows([[1]]), rows([]), rows([[1],[2]]), 'SELECT v FROM t', rows([[2]])), /confirm/);
});

test('a refusal ranks above only digits and below a wrong result', async () => {
  const decimal = v => rows([[v]], ['decimal(2)']);
  const refusal = { error: 1292 }, mysql = decimal('1.00');
  assert.equal((await ranked(decimal('1.0'), refusal, mysql)).length, 1);
  assert.equal((await ranked(refusal, decimal('2.00'), mysql)).length, 1);
  assert.deepEqual(await ranked(decimal('2.00'), refusal, mysql), []);
  assert.deepEqual(await ranked(refusal, decimal('1.0'), mysql), []);
});

test('a growing write count error and a growing extra row count are worse', async () => {
  const packet = n => ({ done: 'ok ' + n + ' changed 0 id 0' });
  assert.equal((await ranked(packet(2), packet(3), packet(1), 'DELETE FROM t')).length, 1);
  assert.equal((await ranked(rows([[1],[1]]), rows([[1],[1],[1]]), rows([[1]]))).length, 1);
});

test('keyed comparisons count order separately from missing IDs', async () => {
  const ids = list => ({ ...rows(list.map(x => [x])), names: ['id'] });
  const mysql = ids([1,2,3,4]);
  const [r] = await ranked(ids([2,3,4]), ids([3,2,4]), mysql);
  assert.equal(r.before.missing, 1);
  assert.equal(r.before.outOfOrder, 0);
  assert.equal(r.after.missing, 1);
  assert.equal(r.after.outOfOrder, 2);
  const pair = list => ({ ...rows(list), names: ['id', 'id'] });
  const joined = pair([[1,1],[1,2],[2,1]]);
  const [j] = await ranked(pair([[1,1],[2,1]]), pair([[1,1]]), joined);
  assert.equal(j.before.missing, 1);
  assert.equal(j.after.missing, 2);
});

test('a write count cannot hide a growing error in the other count', async () => {
  const packet = (n, k) => ({ done: 'ok ' + n + ' changed ' + k + ' id 0' });
  assert.equal((await ranked(packet(5, 2), packet(5, 3), packet(3, 2), 'UPDATE t SET o=1')).length, 1);
  assert.deepEqual(await ranked(packet(5, 3), packet(5, 2), packet(3, 2), 'UPDATE t SET o=1'), []);
});

test('the four-part DELETE gate fails a second lost row when both programs are wrong', t => {
  const r = gate(t, 'growingDelete');
  assert.equal(r.status, 1, r.stdout + r.stderr);
  assert.match(r.stdout, /2 both wrong, but worse/);
});

test('a second missed deletion is worse and swapping missed IDs is also worse', () => {
  const { verdict } = require('./value-order');
  for (const newer of ['123', '13']) {
    const log = [];
    assert.equal(verdict([{q:'23'}, {q:newer}, {q:'3'}], null, x => log.push(x)), 1);
    assert.equal(JSON.parse(log[0]).bothWrongWorse, 1);
  }
  assert.equal(verdict([{q:'123'}, {q:'23'}, {q:'3'}], null, () => {}), 0);
});

test('compact answers retain refusal severity, row keys and damaged cells', () => {
  const { compact } = require('./lib/severity');
  const base = [[1, 0], [2, 0], [3, 0]];
  const check = (a,b,m,kind) => compact(a,b,m,kind,base).worse;
  assert.ok(check('E1292', '0', '1', 's'));
  assert.ok(check('1.0', '2.0', '1.00', 'g'));
  assert.ok(check('left 2,3', 'left 3', 'left 1,2,3', 'd'));
  assert.ok(check('left 2,3', 'left 1,3', 'left 1,2,3', 'd'));
  assert.ok(check('23', '13', '3', 'd'));
  assert.ok(check('23|[null,[[2,8],[3,0]]]', '23|[null,[[2,0],[3,9]]]', '23', 'd'));
  assert.ok(check('rows 2,3', 'rows 3', 'rows 1,2,3', 'k'));
  assert.ok(check('rows [[1,0],[2,1],[3,0]]', 'rows [[1,0],[2,0],[3,1]]', 'ok', 'c'));
  assert.ok(!check('E1292', '1.00', '1.0', 's'));
  assert.ok(!check('23', '123', '123', 'd'));
});

test('a SELECT cannot trade a correct ID, a join pair or a cell for a repair', async () => {
  const table = (r,names) => ({ ...rows(r), names });
  const run = async (a,b,m,names = ['id','v']) => {
    const [r] = await ranked(table(a,names), table(b,names), table(m,names), 'SELECT id,v FROM t ORDER BY id');
    assert.ok(r);
  };
  const m = [[1,0],[2,0]];
  await run([[1,1],[2,0]], [[1,0],[2,1]], m);
  await run([[1,0]], [[2,0]], m);
  await run([...m,[3,0]], [...m,[4,0]], m);
  await run([[1,1]], [[1,2]], [[1,1],[1,2]], ['id','id']);
  await run([[1,1,0]], [[1,0,1]], [[1,0,0]], ['id','v','v']);
});

test('an anonymous SELECT protects individual rows and duplicate multiplicity', async () => {
  const m = rows([[1],[1],[2]]);
  assert.equal((await ranked(rows([[1],[2]]), rows([[1],[1]]), m)).length,1);
  assert.equal((await ranked(rows([[1],[1],[2],[1]]), rows([[1],[1],[2],[2]]), m)).length,1);
  assert.deepEqual(await ranked(m, rows([[2],[1],[1]]), m), []);
  assert.deepEqual(await ranked(rows([[1],[2]]), rows([[2],[1],[1]]), m), []);
  assert.equal((await ranked(rows([[1,2]]), rows([[0,3]]), rows([[0,2]]))).length,1);
});

test('ordered SELECT keeps each correct position as well as each correct value', async () => {
  for (const keyed of [false,true]) {
    const data = a => ({ ...rows(a.map(x => [x])), names: [keyed ? 'id' : 'v'] });
    const m = data([1,2,3,4]);
    const q = 'SELECT v FROM t ORDER BY v';
    assert.equal((await ranked(data([2,1,3,4]), data([1,2,4,3]), m, q)).length,1);
    assert.equal((await ranked(data([2,1,3,4]), data([1,2,3,4]), m, q)).length,0);
  }
});

test('a lower overall severity cannot conceal newly wrong digits or column types', async () => {
  const data = (a,types) => ({ ...rows([a], types), names:['id','a','b'] });
  const m = data([1,'1.00','2.00']);
  assert.equal((await ranked(data([1,'3.00','2.00']), data([1,'1.00','2.0']), m)).length,1);
  assert.equal((await ranked(data([1,'1.00','2.00'], ['int','text','int']),
    data([1,'1.00','2.00'], ['int','int','text']), m)).length,1);
  assert.deepEqual(await ranked(data([1,'3.00','2.00']), data([1,'1.0','2.00']), m), []);
});

test('indexed expression reads protect IDs even when counts stay the same', () => {
  const { compact } = require('./lib/severity');
  assert.equal(compact('rows 1','rows 2','rows 1,2','k',[]).worse,true);
});

test('all ordered subsets preserve every recovered row without charging a missing position twice', () => {
  for (const name of ['id','v']) {
    const answer = mask => ({ ...rows([1,2,3,4].filter(v => mask & (1 << (v-1))).map(v => [v])), names:[name] });
    for (let a = 0; a < 16; a++) for (let b = 0; b < 16; b++) {
      const r = require('./lib/severity').assess(answer(a), answer(b), answer(15), 'SELECT v FROM t ORDER BY v');
      assert.equal(r.worse, (a & b) !== a, name + ' ' + a + ' -> ' + b);
    }
  }
});

test('a second newly wrong cell in the same SELECT row fails replay', async () => {
  const packet = values => ({ ...rows([values]), names: ['id','v','w'] });
  const old = packet([1,1,0]), next = packet([1,1,1]), mysql = packet([1,0,0]);
  const sql = 'SELECT id,v,w FROM t ORDER BY id';
  assert.equal(require('./lib/severity').assess(old, next, mysql, sql).worse, true);
  assert.equal((await ranked(old, next, mysql, sql)).length, 1);
  assert.deepStrictEqual(await ranked(next, old, mysql, sql), []);
});

test('restoring deleted rows may shift intact neighbours but cannot hide a lost ID or inversion', async () => {
  const data = ids => ({ ...rows(ids.map(id => [id, 1 + (id - 1) % 2, 0])), names:['id','g','o'] });
  const sql = 'lax: DELETE FROM oo WHERE g=1; SELECT * FROM oo ORDER BY id';
  const m = data([1,2,3,4,5,6]);
  const worse = async (a,b) => (await ranked(data(a), data(b), m, sql)).length;
  assert.equal(await worse([3,4], [2,3,4,6]), 0);
  assert.equal(await worse([1,2,3], [2,1,3]), 1);
  assert.equal(await worse([4], [1,3,5]), 1);
  assert.equal(await worse([1,4,5], [1,2,4,5]), 0);
  assert.equal(await worse([1,3], [2,1,3]), 0);
});

test('a newly reversed common pair fails even when every position was wrong', async () => {
  const data = ids => ({ ...rows(ids.map(id => [id])), names:['id'] });
  const m = data([1,2,3,4]);
  const run = async (a,b) => (await ranked(data(a),data(b),m,'SELECT id FROM t ORDER BY id')).length;
  assert.equal(await run([4,3,2,1],[3,4,1,2]),0);
  assert.equal(await run([3,4,1,2],[4,3,2,1]),1);
});

test('order without keys protects every shared pair, including duplicate occurrences', async () => {
  const data = ids => rows(ids.map(id => [id, id%2]));
  const run = async (a,b,m) => (await ranked(data(a),data(b),data(m),'SELECT x,g FROM t ORDER BY x')).length;
  assert.equal(await run([3,4],[2,3,4,6],[1,2,3,4,5,6]),0);
  assert.equal(await run([2,3],[1,3,2],[1,2,3,4]),1);
  assert.equal(await run([2,1,3],[1,3,2],[1,2,3,4]),1);
  assert.equal(await run([1,2,1],[1,1,2],[1,2,1,3]),1);
  assert.equal(await run([1,2],[2,1,2],[1,2,2,3]),1);
  assert.equal(await run([2,1,3,4],[1,2,4,3],[1,2,3,4]),1);
});

test('keyed order checks only new pair reversals across all four-ID permutations', () => {
  const { assess } = require('./lib/severity');
  const data = ids => ({ ...rows(ids.map(id => [id])), names:['id'] });
  const permutations = ids => ids.length ? ids.flatMap(id =>
    permutations(ids.filter(k => k !== id)).map(rest => [id,...rest])) : [[]];
  const ids = [1,2,3,4], orders = permutations(ids);
  for (const old of orders) for (const next of orders) {
    const expected = old.some((i,p) => old.slice(p+1).some(j => i < j && next.indexOf(i) > next.indexOf(j)));
    assert.equal(assess(data(old),data(next),data(ids),'SELECT id FROM t ORDER BY id').worse, expected);
  }
});

test('group order retains each good pair despite missing, extra or duplicate rows', async () => {
  const sql = 'SELECT COUNT(*), MIN(id) FROM oo GROUP BY g ORDER BY 2';
  const packet = (ids,key) => ({ ...rows(ids.map(id => [1,id])), names: key ? ['id','id'] : ['COUNT(*)','MIN(id)'] });
  for (const [a,b,m,key] of [
    [[2,1,3,4],[1,2,4,3],[1,2,3,4,5],false],
    [[2,1,3,4,9],[1,2,4,3,9],[1,2,3,4],false],
    [[2,1,3,4],[1,2,4,3],[1,2,3,4,5],true],
    [[1,1,2,3],[1,2,1,3],[1,1,2,3,4],false],
  ]) {
    const args = [packet(a,key),packet(b,key),packet(m,key),sql];
    assert.equal(require('./lib/severity').assess(...args).worse,true);
    assert.equal((await ranked(...args)).length,1);
  }
});

test('the scoreboard measures by the target; older versions are shown, not mixed in', () => {
  const { judge, combine, describe } = require('./scorecard');
  const three = (a, b, c) => new Map([['9.7.4', [a]], ['8.4.13', [b]], ['8.0.46', [c]]]), score = {};
  assert.strictEqual(judge(score, 'writes', ['x'], ['x'], three('x', 'x', 'x')), false);
  judge(score, 'writes', ['x'], ['y'], three('x', 'y', 'y')); // as the older ones now: no longer right
  assert.strictEqual(judge(score, 'writes', ['y'], ['x'], three('x', 'y', 'y')), true); // as the target now, red on the older ones
  judge(score, 'writes', ['E1292'], ['E1292'], three('E1366', 'E1292', 'E1292')); // refused by all
  const t = combine([score, score]);
  assert.deepStrictEqual(t['9.7.4'].writes, { cases: 8, same: 6, different: 2 });
  assert.deepStrictEqual(t['8.0.46'].writes, { cases: 8, same: 6, different: 2 });
  assert.deepStrictEqual(t.regression.writes, { cases: 8, lost: 2, gained: 2 });
  assert.match(describe(t), /^RED   MySQL 9.7.4 \(the target\): writes 2 of 8 different$/m);
  assert.throws(() => combine([]), /missing/);
});

test('timestamp and BIT sort discrepancies require the exact queries and both full answers', () => {
  const { sorts, listed } = require('./inconsistent');
  assert.deepStrictEqual(sorts.map(x => [x.seed, x.where]), [['1235', '3473.0'], ['1235', '10832.0']]);
  for (const s of sorts) {
    const { seed, where, sql, expected, mysql, version } = s;
    const args = [seed, where, sql, expected, mysql, version];
    assert.strictEqual(listed(...args), s);
    for (const [index, value] of [
      [0, '1234'], [1, '3473.1'], [2, sql + ' '], [3, { error: 1235 }], [3, mysql], [4, expected], [5, '9.7.5'],
    ]) {
      const changed = [...args];
      changed[index] = value;
      assert.ok(!listed(...changed));
    }
    for (const i of [3, 4]) for (const field of ['types', 'names', 'rows']) {
      const changed = [...args];
      changed[i] = { ...args[i], [field]: args[i][field].slice(1) };
      assert.ok(!listed(...changed));
    }
    // Derive the expected order and ranks from the unsorted HEX keys.
    const keys = s.bytes.map(h => h ?? '');
    const order = keys.map((_, i) => i + 1).sort((a, b) => {
      const x = keys[a - 1], y = keys[b - 1];
      return x === y ? a - b : x < y ? -1 : 1;
    });
    const distinct = [...new Set(keys)].sort();
    const ranks = keys.map((h, i) => [i + 1, String(distinct.indexOf(h) + 1)]);
    assert.deepStrictEqual(expected.rows, expected.names.length === 1 ? order.map(id => [id]) : ranks);
  }
});

test('column lists cover both orders and retain the same statements across ALTER', () => {
  const { cases } = require('./column-lists');
  assert.strictEqual(cases.filter(c => c.group === 'pairs').length, 9072);
  for (const mode of ['', 'STRICT_TRANS_TABLES']) {
    for (const op of ['S', 'D', 'U']) {
      const group = cases.filter(c => c.mode === mode && c.op === op);
      for (const expr of ["a IN (a3,'nope')", "a IN ('nope',a3)", "a NOT IN (a3,'nope')",
        "a IN (a3,b,'nope')", "a IN (ADDTIME(a3,0),'nope')", "a IN (IF(1,a3,a),'nope')"]) {
        assert(group.some(c => c.expr === expr), expr);
      }
      const bindings = phase => group.filter(c => c.group === phase).map(c => [c.expr, c.value]);
      assert(bindings('prepared').length > 0);
      assert.deepStrictEqual(bindings('prepared'), bindings('altered'));
    }
  }
});

test('column lists count a new wrong row even when the affected count is unchanged', () => {
  const { cases, score } = require('./column-lists');
  const expected = cases.map(c => c.op === 'S' ? ['5'] : [1, '3,4,6']);
  const next = expected.slice();
  const i = cases.findIndex(c => c.op === 'D');
  next[i] = [1, '3,5,6'];
  assert.strictEqual(score([expected, next, expected], () => {}), 1);
  assert.strictEqual(score([next, expected, expected], () => {}), 0);
  assert.throws(() => score([[], [], []]), /incomplete/);
});

test('strict writes cover computed clocks and mixed calendar extrema', () => {
  const { cases } = require('./column-lists');
  for (const op of ['S', 'D', 'U']) {
    const exprs = new Set(cases.filter(c => c.op === op && c.mode === 'STRICT_TRANS_TABLES').map(c => c.expr));
    for (const expr of ["NULLIF(a3,CONCAT('no','pe')) = b", "a <=> NULLIF(b,CONCAT('no','pe'))",
      "d < GREATEST(d2,'')", 'LEAST(dt,0x05) >= e', 'dt <= GREATEST(d2,n)']) assert(exprs.has(expr), expr);
  }
});

test('a previously wrong write cannot change any additional protected row', () => {
  const { cases, score } = require('./column-lists');
  const ref = cases.map(c => c.op === 'S' ? ['5'] : ['E1292', c.op === 'D' ? '3,4,5,6' : '']);
  for (const op of ['D', 'U']) {
    const old = ref.slice(), next = ref.slice(), i = cases.findIndex(c => c.op === op);
    old[i] = [1, op === 'D' ? '3,4,6' : '5'];
    next[i] = [1, op === 'D' ? '3,5,6' : '4'];
    const log = [];
    assert.strictEqual(score([old, next, ref], s => log.push(s)), 1);
    assert(log.some(s => s.startsWith('MORE ') && s.includes('"4"')));
  }
});

test('computed temporal constants check both precisions and extra keys on wrong writes', () => {
  const { cases, score } = require('./constant-functions');
  for (const [group, count] of [['equal', 640], ['precision', 1440], ['nested', 208]]) {
    assert.strictEqual(cases.filter(c => c.group === group).length, count);
  }
  const ref = cases.map(() => [1292, [1, 2, 3, 4]]);
  for (const op of ['D', 'U']) {
    const i = cases.findIndex(c => c.a === 'TIME' && c.b === 'TIME(3)' && c.op === op && c.expr === "a = NULLIF(b,LOWER('NOPE'))");
    assert(i >= 0);
    const before = ref.slice(), after = ref.slice();
    before[i] = [0, [1, 2, 3, 4]];
    after[i] = [0, op === 'D' ? [2, 3, 4] : [2, 3, 4, 101]];
    assert.strictEqual(score([before, after, ref], () => {}), 1);
    assert.strictEqual(score([after, ref, ref], () => {}), 0);
  }
});

test('the headline is whole or says that it was not measured', () => {
  const { headline, svg } = require('./headline.js'), of = (part, wrong) => 'x\npublic suite ' + JSON.stringify({ part, queries: 1000, wrong }) + '\n';
  assert.deepEqual(headline([of('0/2', 0), of('1/2', 0)], 2, 'abcdef0123', 'D'), { good: true, text: '2,000 queries, 0 wrong · D · abcdef0' });
  assert.deepEqual(headline([of('0/2', 0), of('1/2', 3)], 2, 'abcdef0123', 'D'), { good: false, text: '2,000 queries, 3 wrong · D · abcdef0' });
  for (const some of [[of('0/2', 0)], [of('0/2', 0), of('0/2', 0)], []]) assert.match(JSON.stringify(headline(some, 2, 'abc', 'D')), /false.*not measured/);
  assert.match(svg({ good: false, text: 'x' }), /#b42318/);
});

test('same answers counts allowed results and rounds down even one short of perfect', () => {
  const { counts, badge } = require('./same-answers');
  const report = { parts: [{ part: 'a', statements: 500, new: 1 }, { part: 'b', statements: 501, new: 0 }],
    new: [{}], open: { fault: { count: 8 } }, known: { allowed: { count: 10 } } };
  const measured = counts(report, ['b', 'a']);
  assert.deepEqual(measured, { same: 992, total: 1001 });
  assert.match(badge(measured), /99\.1 % of 1,001 random statements/);
  assert.match(badge({ same: 99999, total: 100000 }), /99\.9 %/);
  assert.match(badge({ same: 1, total: 1 }), /100\.0 %/);
  for (const [same, color] of [[89, '#b42318'], [90, '#bc4c00'], [95, '#b78900'], [99, '#1a7f37']])
    assert.ok(badge({ same, total: 100 }).includes(color));
});

test('an unfinished comparison or a missing or repeated part gives no figure', () => {
  const { counts, badge } = require('./same-answers');
  const a = { part: 'a', statements: 100, new: 0 }, b = { ...a, part: 'b' };
  const full = { parts: [a, b], new: [], open: {} };
  for (const patch of [{ incomplete: true }, { parts: [a] }, { parts: [a, a] }, { parts: [a, { ...b, statements: 0 }] },
    { parts: [a, { ...b, part: 'c' }] }, { new: [{}] }, { open: { missing: {} } }, { open: null }])
    assert.match(badge(counts({ ...full, ...patch }, ['a', 'b'])), /not measured/);
  assert.match(badge(), /not measured/);
});

test('a part that stops during setup is incomplete even when it counted statements', async t => {
  const { Server } = require('./lib/server');
  t.mock.method(Server.prototype, 'open', async function () { return this; });
  t.mock.method(Server.prototype, 'ask', async function () {
    return this.name === 'nadb' ? { error: 1105 } : { done: 'ok' };
  });
  const tally = await require('./lib/run').runPart(require('./parts/dates'), { db: 'sample', seed: '1', seconds: 1 });
  assert.ok(tally.statements > 0);
  assert.strictEqual(tally.incomplete, true);
});
