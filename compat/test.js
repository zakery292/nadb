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
  assert.equal(compare(rows([[0.1 + 0.2]]), rows([[0.3]])), null);
  assert.equal(compare(rows([[Buffer.from('a')]]), rows([[Buffer.from('a')]])), null);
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
  const file = (n, e) => path.join(__dirname, 'receipts', n + e);
  for (const k of known) {
    const one = cases[k.receipt];
    if (k.receipt) assert.ok(one && fs.existsSync(file(k.receipt, '.json')) && fs.existsSync(file(k.receipt, '.md')), `${k.id}: no receipt ${k.receipt}`);
    if (k.open) assert.ok(!one || (one.claim === 'differs' && !one.wrong), `${k.id} is a fault, its receipt says otherwise`);
    else assert.ok(one && one.claim === 'differs' && one.wrong && one.itself.length, `${k.id} is excused without a receipt where MySQL itself gives nadb's answer`);
  }
  const onFile = fs.readdirSync(path.join(__dirname, 'receipts')).filter((f) => f.endsWith('.json')).map((f) => f.slice(0, -5));
  assert.deepEqual(onFile.sort(), Object.keys(cases).sort());
  for (const n of onFile) { const was = JSON.parse(fs.readFileSync(file(n, '.json'))); assert.deepEqual(faults(cases[n], was).out, [], n); assert.deepEqual(was.steps, JSON.parse(JSON.stringify(cases[n].steps)), n); }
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
      query: async () => [[{ id: 1 }]],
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
  assert.equal(counts.newWorse, 1176);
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
    "  return { query: async () => [[]], end: async () => {}, execute: async ({sql}, args) => {",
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
    "process.argv.splice(1, 0, require.resolve('./not-worse'), '24000', '24001', '24002', process.env.FILE, 'p');",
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
