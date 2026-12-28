// What is looked up in the answer of a subquery: IN, NOT IN, rows, ANY and
// ALL over columns of every type, with NULLs and with no rows; and EXISTS, IN
// and values of a subquery that reads the row outside by equality. More rows
// than the few after which nadb reads such a subquery's table once.
const COLS = ['i', 'u', 'd', 'f', 's', 'b', 'dt', 'tm', 'v'], NUMBERS = ['i', 'u', 'd', 'f', 'id'], TEXTS = ['s', 'b'];
const OPS = ['=', '<>', '<', '<=', '>', '>='];
const TABLE = '(id INT PRIMARY KEY, i INT, u BIGINT UNSIGNED, d DECIMAL(8,2), f DOUBLE, s VARCHAR(10), b VARCHAR(10) COLLATE utf8mb4_bin, dt DATE, tm DATETIME, v VARBINARY(10), KEY ki (i))';
module.exports = {
  name: 'members', about: 'IN, ANY, ALL and EXISTS looked up in the answers of subqueries', perRound: 250,
  tables: ['mma', 'mmb'],
  setup: (r) => {
    const row = (n) => `(${n + 1},${[r.below(6), r.pick([0, 1, 2, '18446744073709551615']), r.pick(['1', '1.50', '2', '0.25']), r.pick(['1', '1.5', '2', '0.1']),
      r.pick(["'a'", "'A'", "'b'", "'1'", "'1.5'", "'é'", "'a '"]), r.pick(["'a'", "'A'", "'b'", "'2'", "'a '"]), r.pick(["'2026-01-01'", "'2026-01-02'"]), r.pick(["'2026-01-01'", "'2026-01-02 03:04:05'"]), r.pick(["'a'", "'A'", "'1'", "x'ff'"])]
      .map((x) => (r.below(7) ? x : 'NULL'))})`;
    return ['DROP VIEW IF EXISTS mmw', `CREATE TABLE mma ${TABLE}`, `CREATE TABLE mmb ${TABLE}`,
      `INSERT INTO mma VALUES ${r.times(45, row)}`, `INSERT INTO mmb VALUES ${r.times(1 + r.below(30), row)}`, 'CREATE VIEW mmw AS SELECT * FROM mmb WHERE id > 2'];
  },
  next(r) {
    // Two columns that are compared: mostly of one type.
    // (In a write MySQL refuses a text compared with a number: 1292.)
    const writes = r.below(5) === 0;
    const two = () => writes ? same2() : r.one(() => { const c = r.pick(COLS); return [c, c]; }, () => { const c = r.pick(COLS); return [c, c]; }, () => [r.pick(NUMBERS), r.pick(NUMBERS)], () => [r.pick(['s', 'i', 'd']), r.pick(['i', 'd', 's'])], () => [r.pick(TEXTS), 's']);
    const same2 = () => { const c = r.pick(COLS.filter((x) => x !== 'u')); return [c, c]; };
    const from = () => r.pick(['mmb', 'mmb', 'mmb', 'mmw', '(SELECT * FROM mmb WHERE id <> 3)']);
    const own = () => r.pick(['', '', ' WHERE q.id < 4', ' WHERE q.id > 99', ' WHERE q.i IS NOT NULL', ' WHERE q.s IS NOT NULL AND q.d IS NOT NULL']);
    const more = () => r.pick(['', '', ' AND q.id < 9', ' AND q.d > 1', " AND q.s <> 'b'"]);
    const inn = () => r.pick([' IN ', ' NOT IN ']);
    const same = () => { const c = r.pick(['i', 'i', 's', 'b', 'u', 'id', 'd', 'dt']); return `${r.one(() => `q.${c} = a.${c}`, () => `a.${c} = q.${c}`)}${r.below(4) ? '' : ' AND q.id = a.id'}`; };
    // (Of two types only in the SELECT list: in WHERE, MySQL turns < ALL into
    // one MIN or MAX, and gives another answer than its own SELECT list:
    // 5 <= ALL (1, 18446744073709551615) is true there, for a BIGINT
    // UNSIGNED too.)
    const test = (listed) => r.one(
      () => { const [x, y] = two(); return `a.${x}${inn()}(SELECT q.${y} FROM ${from()} q${own()})`; },
      () => { const [x, y] = two(), [z, w] = two(); return `(a.${x}, a.${z})${inn()}(SELECT q.${y}, q.${w} FROM ${from()} q${own()})`; },
      () => { const [x, y] = two(), [z, w] = two(); return `(a.${x}, a.${z}, 1)${inn()}(SELECT q.${y}, q.${w}, ${r.pick(['1', 'q.i'])} FROM mmb q${own()})`; },
      () => { const [x, y] = listed ? two() : same2(); return `a.${x} ${r.pick(OPS)} ${r.pick(['ANY', 'ALL'])} (SELECT q.${y} FROM ${from()} q${own()})`; },
      () => `${r.pick(['', 'NOT '])}EXISTS (SELECT ${r.pick(['1', '*', 'q.i'])} FROM ${from()} q WHERE ${same()}${more()})`,
      () => { const [x, y] = two(); return `a.${x}${inn()}(SELECT q.${y} FROM mmb q WHERE ${same()}${more()})`; },
      () => { const [x, y] = listed ? two() : same2(); return `a.${x} ${r.pick(OPS)} ${r.pick(['ANY', 'ALL'])} (SELECT q.${y} FROM mmb q WHERE ${same()})`; },
      () => `a.i + 1${inn()}(SELECT q.i * 2 FROM mmb q${own()})`,
      () => `a.i ${r.pick(OPS)} (SELECT m FROM (SELECT ${r.pick(['MIN', 'MAX'])}(q.i) m FROM mmb q${own()}) z)`,
    );
    const w = () => ` WHERE a.id ${r.pick(['<', '>'])} ${r.below(46)}`;
    if (writes) return r.one(
      () => `UPDATE mma a SET a.i = a.i + 1${w()} AND ${test()}`,
      () => `DELETE a FROM mma a WHERE a.id = ${1 + r.below(45)} AND ${test()}`,
    );
    return r.one(
      () => `SELECT a.id FROM mma a WHERE ${test()} ORDER BY a.id`,
      () => `SELECT a.id FROM mma a WHERE ${test()} ${r.pick(['AND', 'OR'])} ${test()} ORDER BY a.id`,
      () => `SELECT a.id, ${test(true)} t FROM mma a ORDER BY a.id`,
      () => `SELECT a.id, (SELECT q.${r.pick(['i', 's', 'b'])} FROM mmb q WHERE q.id = a.id${more()}) t FROM mma a ORDER BY a.id`,
      () => `SELECT a.i, COUNT(*) n FROM mma a GROUP BY a.i HAVING a.i${inn()}(SELECT q.i FROM mmb q${own()}) ORDER BY a.i`,
      () => `SELECT a.i, MAX(a.d) n FROM mma a GROUP BY a.i HAVING MAX(a.d) ${r.pick(OPS)} ${r.pick(['ANY', 'ALL'])} (SELECT q.d FROM mmb q${own()}) ORDER BY a.i`,
      () => `SELECT COUNT(*) n FROM mma a LEFT JOIN mmb z ON z.id = a.id AND ${test()}`,
    );
  },
};
