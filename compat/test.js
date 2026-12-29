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
    "process.argv.splice(1, 0, require.resolve('./not-worse'), '24000', '24001', '24002', process.env.FILE, ['g','k','c','d'].includes(fault) ? fault : 'p');",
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
  ['h IN (?, ?) -- with 10203 and 5:00', 'prepared-times-in-a-list'],
  ['h NOT BETWEEN ? AND ? -- with null and 5:00', 'between-with-null'],
]) {
  test('a changed o after UPDATE is independent of ' + rule, async () => {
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
  await t.judge('SELECT id FROM bt WHERE h IN (?, ?)', rows([[1]]), rows([[1]]), '0.0', r);
  assert.equal(t.excused[0].id, 'prepared-times-in-a-list');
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
