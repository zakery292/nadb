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
