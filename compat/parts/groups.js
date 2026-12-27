// GROUP BY with MIN / MAX, which an index can answer without reading rows:
// random keys, directions and column types.
const TYPES = {
  INT: (r) => r.below(9) - 4,
  'BIGINT UNSIGNED': (r) => r.pick(['0', '1', '18446744073709551615', '9223372036854775808', r.below(5)]),
  TINYINT: (r) => r.below(5) - 2,
  'DECIMAL(10,2)': (r) => (r.below(400) - 200) / 100,
  DATE: (r) => `'2026-0${1 + r.below(9)}-1${r.below(9)}'`,
  'DATETIME(3)': (r) => `'2026-01-0${1 + r.below(9)} 10:00:0${r.below(9)}.${100 + r.below(899)}'`,
  DOUBLE: (r) => r.pick([0, '-0.0', 1.5, -2.25, 3e10]),
  TIME: (r) => `'0${r.below(9)}:10:00'`,
  YEAR: (r) => 2000 + r.below(6),
  'VARCHAR(8) COLLATE utf8mb4_bin': (r) => r.pick(["'a'", "'A'", "'b'", "'é'", "''", "'ab'"]),
};
module.exports = {
  name: 'groups', about: 'GROUP BY with MIN / MAX over random indexes', perRound: 25,
  tables: ['gm'],
  setup(r) {
    const [g, h, v] = r.times(3, () => r.pick(Object.keys(TYPES))), d = () => r.pick(['', ' DESC']);
    const keys = r.pick([`KEY k1 (g${d()},v${d()})`, `KEY k1 (g${d()},h${d()},v${d()})`, 'KEY k1 (g,v,h)', `UNIQUE KEY k1 (g${d()},v${d()},id)`, 'KEY k1 (h,v), KEY k2 (g,v)']);
    const value = (t) => (r.chance(0.15) ? 'NULL' : TYPES[t](r)), rows = r.pick([0, 3, 30, 300]);
    return [`CREATE TABLE gm (id INT PRIMARY KEY, g ${g}, h ${h}, v ${v}, ${keys})`,
      ...(rows ? [`INSERT INTO gm VALUES ${r.times(rows, (i) => `(${i},${value(g)},${value(h)},${value(v)})`)}`] : [])];
  },
  next(r) {
    const by = r.pick([['g'], ['g'], ['h'], ['g', 'h'], ['h', 'g']]);
    const what = r.pick([['MIN(v)'], ['MAX(v)'], ['MIN(v)', 'MAX(v)'], ['MAX(v)', 'COUNT(*)'], ['MAX(v)', 'MIN(v)', 'MAX(v)']]);
    const order = r.shuffle(by).map((c) => c + r.pick(['', ' DESC']));
    if (r.chance(0.2)) order.unshift('MAX(v)');
    return `SELECT ${[...by.slice(0, 1 + r.below(by.length)), ...what].join(', ')} FROM gm${r.chance(0.15) ? ' WHERE id > 1' : ''} GROUP BY ${by.join(', ')}${r.chance(0.1) ? ' HAVING MAX(v) IS NOT NULL' : ''} ORDER BY ${order.join(', ')}${r.chance(0.2) ? ` LIMIT ${r.below(5)}` : ''}`;
  },
};
