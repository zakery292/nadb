// Texts, parameters and names that hold what nadb itself could write to mark
// something: control characters at the front, `?` and a number, its comments
// around a parameter or a variable, the byte in the middle of a time. MySQL
// sees only texts in them (P443: one was taken for a parameter, whose type
// then changed which rows were found and written).
module.exports = {
  name: 'marks', about: 'texts, parameters and names that look like marks of nadb\'s own', perRound: 50, names: true,
  tables: ['ma'],
  setup: (r) => [
    'CREATE TABLE ma (id INT PRIMARY KEY, s VARCHAR(40), v INT, d DATE, m DECIMAL(8,2), KEY ks (s), KEY kv (v))',
    `INSERT INTO ma VALUES ${r.times(12, (n) => `(${n},${lit(r.pick(['a', 'b', 'A', '7', ...MARKS]))},${r.below(4)},'2024-10-2${r.below(9)}',${r.below(400) / 4})`)}`,
    'SET @q = ' + lit(r.pick([...MARKS, 'a'])),
  ],
  next(r) {
    const p = [];
    const text = () => r.pick([...MARKS, 'a', 'b']);
    const mark = () => lit(text());
    const given = () => (p.push(r.pick([text(), text(), 'a', '7'])), '?');
    const number = () => (p.push(r.pick(['1', '2.5', 3])), '?');
    const cmp = () => r.pick(['=', '<>', '<', '>=']);
    // One that is always true, or never, beside a parameter that decides.
    const beside = () => r.one(() => `(1 = 1 OR v = ${mark()})`, () => `(d IS NOT NULL OR m > ${mark()})`, () => `NOT (1 = 0 AND v = ${mark()})`, () => `s <> ${mark()}`, () => `${mark()} = ${mark()}`, () => `COALESCE(s, ${mark()}) <> 'zz'`, () => `s NOT IN (${mark()}, 'zz')`);
    const test = () => r.one(() => `s ${cmp()} ${given()}`, () => `v ${cmp()} ${number()}`, () => `m > ${number()}`, () => `s IN (${given()}, ${given()})`, () => `d > DATE_ADD('2024-10-20', INTERVAL ${number()} DAY)`, () => `s = @q`);
    const both = () => (r.chance(0.5) ? `${beside()} AND ${test()}` : `${test()} AND ${beside()}`);
    const note = () => r.pick(NOTES);
    const item = () => r.one(() => `${note()}${r.below(9)}${note()}`, () => `${note()} CONCAT(${note()}${given()}${note()}, ${note()}${mark()})${note()}`, () => `UPPER(${note()}@q${note()})`, () => `${note()}${given()}${note()}`, () => mark(), given, () => `CONCAT(${mark()}, ${given()})`, () => `CONCAT(@q, ${mark()})`, () => `IF(v = ${number()}, ${mark()}, s)`, () => `UPPER(${given()})`, () => `m + ${number()}`, () => `HEX(CONCAT(s, ${mark()}))`, () => `/* ${r.pick(['c', '?', 'x /*?'])} */ LENGTH(${mark()})`,
      () => `1 AS ${lit(text())}`, () => `ADDTIME('10:00:00', ${lit('\x01' + '2024-10-2' + r.below(9))})`);
    return r.one(
      // (A name as MySQL gives it, outside a derived table.)
      () => { const n = r.below(9); return { sql: `SELECT q.\`${n}\` FROM (SELECT ${note()}${n}${note()}, id FROM ma WHERE ${both()}) q ORDER BY id`, params: p }; },
      () => ({ sql: `PREPARE pm FROM ${lit(`SELECT id, ${note()}?${note()}, ${note()} ${r.below(9)} FROM ma WHERE ${beside()} AND s = ? ORDER BY id`)}`, after: ['EXECUTE pm USING @q, @q'] }),
      () => ({ sql: `CREATE OR REPLACE VIEW mv AS SELECT id, ${note()}${r.below(9)}${note()}, CONCAT(${note()}s, ${mark()}${note()}) FROM ma WHERE ${beside()}`, after: ['SELECT * FROM mv ORDER BY id', 'DROP VIEW mv'] }),
      () => ({ sql: `SELECT id FROM ma WHERE ${both()} ORDER BY id`, params: p }),
      // (Not in a derived table: a column called @q is read as the variable, docs/10.)
      () => ({ sql: `SELECT id, ${note()}@q${note()}, ${item()} FROM ma WHERE ${both()} ORDER BY id`, params: p }),
      () => ({ sql: `SELECT id, ${item()}, ${item()} FROM ma WHERE ${both()} ORDER BY id`, params: p }),
      () => ({ sql: `SELECT q.* FROM (SELECT id, ${item()}, s FROM ma WHERE ${both()}) q ORDER BY id`, params: p }),
      () => ({ sql: `SELECT ${mark()} x, COUNT(*) FROM ma WHERE ${both()} GROUP BY x HAVING COUNT(*) > 0`, params: p }),
      () => ({ sql: `UPDATE IGNORE ma SET v = v + 1 WHERE ${both()}`, params: p, after: ['SELECT * FROM ma ORDER BY id'] }),
      () => ({ sql: `UPDATE IGNORE ma SET s = ${r.one(mark, given)} WHERE id = ${number()} AND ${beside()}`, params: p, after: ['SELECT id, HEX(s) FROM ma ORDER BY id'] }),
      () => ({ sql: `DELETE IGNORE FROM ma WHERE ${both()} AND id > 8`, params: p, after: ['SELECT id FROM ma ORDER BY id'] }));
  },
};
const MARKS = ['\x01?0', '\x01?1', '?0', '?', '\x01', '\x02', "'?'", '/*?*/a/*;*/', '/*;*/', '/*nadb @q*/a/*nadb*/', '/*nadb ', '*/', '|\x01', '\x01agg', '\x01w0', '\x01c0', '\x00row', '\x00fx', '\x01 a', ' a', '2024-10-27\x1f01:30:00'];
const NOTES = ['', '', '/*?*/', '/*;*/', '/*nadb @q*/', '/*nadb*/', '/*nadb x*/', '/* c */', '/*nadb:fk*/', '/*?0*/'];
const lit = (t) => `'${t.replace(/\\/g, '\\\\').replace(/'/g, "''").replace(/\0/g, '\\0')}'`;
