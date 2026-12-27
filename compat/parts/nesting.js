// Queries inside queries: derived tables, IN, EXISTS, values, with a column
// of the query around them, grouping and LIMIT at every level.
module.exports = {
  name: 'nesting', about: 'subqueries and derived tables inside each other', perRound: 300,
  tables: ['ns0', 'ns1', 'ns2'],
  setup: (r) => [0, 1, 2].flatMap((t) => [
    `CREATE TABLE ns${t} (id INT PRIMARY KEY, x INT, y INT, s VARCHAR(8)${['', ', KEY (x)', ', KEY (y, x)'][t]})`,
    `INSERT INTO ns${t} VALUES ${r.times(8 + t, (i) => `(${i + 1},${r.below(6) ? r.below(6) : 'NULL'},${r.below(4)},${r.pick(['NULL', "'a'", "'B'", "'b'", "'c'"])})`)}`,
  ]),
  next(r) {
    let n = 0;
    const table = () => `ns${r.below(3)}`, num = () => r.pick(['id', 'x', 'y']);
    // `outer`: aliases of the query directly around, whose columns may be used
    const cond = (a, outer, depth) => r.one(
      () => `${a}.${num()} ${r.pick(['=', '<', '>', '<>', '<=>'])} ${r.below(6)}`,
      () => `${a}.x IS ${r.pick(['', 'NOT '])}NULL`,
      () => `${a}.s ${r.pick(['=', '<', 'LIKE'])} ${r.pick(["'b'", "'a'"])}`,
      ...(outer ? [() => `${a}.${num()} = ${outer}.${num()}`, () => `${a}.${num()} ${r.pick(['<', '>='])} ${outer}.${num()}`] : []),
      ...(depth > 0 ? [
        () => `${a}.${num()} ${r.pick(['', 'NOT '])}IN (${column(a, depth - 1)})`,
        () => `${r.pick(['', 'NOT '])}EXISTS (SELECT 1 ${body(a, depth - 1)[0]})`,
        () => `${a}.${num()} ${r.pick(['=', '<', '>'])} (${value(a, depth - 1)})`,
      ] : []));
    const where = (a, outer, depth) => {
      const list = r.times(r.below(3), () => cond(a, outer, depth));
      return list.length ? ` WHERE ${list.join(r.pick([' AND ', ' AND ', ' OR ']))}` : '';
    };
    const body = (outer, depth) => { const a = `q${n++}`; return [`FROM ${source(depth)} ${a}${where(a, outer, depth)}`, a]; };
    const source = (depth) => {
      if (depth <= 0 || r.below(3)) return table();
      return r.one(
        () => { const [b, a] = body(null, depth - 1); return `(SELECT ${a}.id, ${a}.x, ${a}.y, ${a}.s ${b})`; },
        () => { const [b, a] = body(null, depth - 1); return `(SELECT ${a}.y id, SUM(${a}.x) x, COUNT(*) y, MIN(${a}.s) s ${b} GROUP BY ${a}.y)`; },
        () => { const [b, a] = body(null, depth - 1); return `(SELECT ${a}.id, ${a}.x, ${a}.y, ${a}.s ${b} ORDER BY ${a}.id DESC LIMIT ${1 + r.below(5)})`; });
    };
    const column = (outer, depth) => { const [b, a] = body(outer, depth); return `SELECT ${r.pick(['', 'DISTINCT '])}${a}.${num()} ${b}`; };
    const value = (outer, depth) => { const [b, a] = body(outer, depth); return `SELECT ${r.pick(['MAX', 'MIN', 'SUM', 'COUNT', 'AVG'])}(${a}.${num()}) ${b}`; };
    const [b, a] = body(null, 2);
    return r.one(
      () => `SELECT ${a}.id, ${a}.x ${b} ORDER BY 1, 2`,
      () => `SELECT ${a}.id, (${value(a, 1)}) v ${b} ORDER BY 1, 2`,
      () => `SELECT ${a}.y, COUNT(*) c, SUM(${a}.x) t ${b} GROUP BY ${a}.y HAVING c > ${r.below(3)} ORDER BY 1`,
      () => `SELECT DISTINCT ${a}.y, ${a}.x ${b} ORDER BY 1, 2`);
  },
};
