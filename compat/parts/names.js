// Columns by database.table.column, with two tables of one name in two
// databases beside each other: joins, USING, `*`, subqueries, writes.
const COL = ['id', 'v', 'k'];
module.exports = {
  name: 'names', about: 'database.table.column, one table name in two databases', perRound: 10, tables: ['s', 'u'], written: ['s', '{db}_two.s'], second: true,
  setup(r) {
    const rows = (n) => { const out = []; for (let i = 1; i <= 6; i++) if (r.below(4)) out.push(`(${[i, ...Array.from({ length: n }, () => r.below(5))]})`); return out.length ? out : [`(1${',1'.repeat(n)})`]; };
    return [
      'DROP TABLE IF EXISTS {db}_two.s', 'CREATE TABLE s (id INT PRIMARY KEY, v INT, k INT, KEY (k))', 'CREATE TABLE u (id INT PRIMARY KEY, y INT)',
      'CREATE TABLE {db}_two.s (id INT PRIMARY KEY, v INT, w INT, k INT, KEY (v))',
      `INSERT INTO s VALUES ${rows(2)}`, `INSERT INTO u VALUES ${rows(1)}`, `INSERT INTO {db}_two.s VALUES ${rows(3)}`,
    ];
  },
  next(r) {
    const A = '{db}.s', B = '{db}_two.s', c = () => r.pick(COL), n = () => r.below(6), op = () => r.pick(['=', '<', '>', '<=', '<>']);
    // A name: right, of either table, plain, or of no table.
    const full = () => r.pick([`${A}.${c()}`, `${A}.${c()}`, `${B}.${c()}`, `${B}.${c()}`, `${B}.w`]);
    const any = () => r.pick([full(), full(), full(), 's.w', `s.${c()}`, c(), 'w', 'u.y', `zz.s.${c()}`, `{db}.u.y`]);
    const on = () => r.pick([`ON ${A}.id=${B}.id`, `ON ${A}.${c()}=${B}.${c()}`, 'USING (id)', 'USING (id,k)', `ON ${full()}${op()}${full()}`]);
    const two = () => r.pick([`s ${r.pick(['JOIN', 'LEFT JOIN', 'RIGHT JOIN'])} ${B} ${on()}`, `${B} ${r.pick(['JOIN', 'LEFT JOIN', 'RIGHT JOIN'])} s ${on()}`, `s NATURAL JOIN ${B}`]);
    const three = () => r.pick([`u JOIN ${two()}`, `${two()} JOIN u ON ${full()}=u.id`]);
    const from = () => r.pick([two(), two(), two(), three(), 's', B]);
    const items = () => r.pick(['*', 's.*', `${A}.*, ${B}.*`, `${B}.*`, `${any()} a, ${any()} b`, `${full()} a, ${full()}+1 b, ${any()} c`]);
    const back = ['SELECT * FROM s ORDER BY id', `SELECT * FROM ${B} ORDER BY id`];
    return r.one(
      () => ({ sql: `SELECT COUNT(*) n, SUM(${full()}) a, MAX(${any()}) b, MIN(${any()}) c FROM ${from()}` }),
      () => ({ sql: `SELECT ${any()} a, COUNT(*) n FROM ${from()} GROUP BY a ORDER BY a` }),
      () => ({ sql: `SELECT ${full()} a, ${full()} b FROM ${from()} WHERE ${any()}${op()}${n()} ORDER BY a, b` }),
      () => ({ sql: `SELECT ${items()} FROM ${two()} WHERE ${A}.id=${n()} AND ${B}.id=${n()}` }),
      () => ({ sql: `SELECT ${items()} FROM ${two()} WHERE ${A}.id=${n()} AND ${any()}=${n()} ORDER BY ${B}.id, ${any()}` }),
      () => ({ sql: `SELECT ${A}.id, (SELECT MAX(${B}.v) FROM ${B} WHERE ${B}.k${op()}${A}.k) m FROM s ORDER BY 1` }),
      () => ({ sql: `SELECT id FROM s WHERE ${A}.v IN (SELECT ${B}.${c()} FROM ${B} WHERE ${r.pick([`${A}.id`, 's.id', `${B}.id`])}${op()}${n()}) ORDER BY id` }),
      () => ({ sql: `SELECT id FROM ${B} WHERE EXISTS (SELECT 1 FROM s WHERE ${B}.v=${A}.${c()} AND s.id>${n()}) ORDER BY id` }),
      () => ({ sql: `SELECT ${r.pick(['s.v', `${A}.v`, 'v'])} k FROM s HAVING ${r.pick(['s.v', `${A}.v`, 'v', 'k'])}>${n()} ORDER BY k` }),
      () => ({ sql: `UPDATE ${two()} SET ${r.pick([`${A}.v`, `${B}.v`, `${B}.w`, 's.w', 'w'])}=${n()} WHERE ${full()}=${n()}`, after: back }),
      () => ({ sql: `UPDATE s SET ${r.pick([`${A}.v`, `${B}.v`, 's.v'])}=${r.pick([`${A}.v+1`, `${B}.v`, n()])} WHERE ${r.pick([`${A}.id`, `${A}.id`, 'zz.s.id'])}=${n()}`, after: back }),
      () => ({ sql: `DELETE ${r.pick([A, B, 's', `${A}, ${B}`])} FROM ${two()} WHERE ${full()}=${n()} AND ${full()}=${n()}`, after: back }),
      () => ({ sql: `INSERT INTO ${B} (${r.pick([`${B}.id`, 's.id', `${A}.id`])}, w) VALUES (${n()},${n()}) ON DUPLICATE KEY UPDATE ${r.pick([`${B}.v`, 's.v', 'v'])}=${r.pick([`${B}.v+1`, `${A}.v`, 's.w'])}`, after: back }),
      () => ({ sql: `INSERT INTO s SELECT ${B}.id, ${B}.v, ${B}.w FROM ${B} WHERE ${B}.id>${n()} ON DUPLICATE KEY UPDATE v=${r.pick([`${B}.w`, `${A}.v+${B}.w`, 's.w', 's.v'])}`, after: back }));
  },
};
