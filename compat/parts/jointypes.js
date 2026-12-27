// Joins on two columns of every pair of types, with and without an index.
const TYPES = {
  i: ['INT', (r) => r.below(6)],
  u: ['BIGINT UNSIGNED', (r) => r.pick([1, 2, 3, '18446744073709551615', '9007199254740993'])],
  n: ['DECIMAL(20,2)', (r) => r.pick(['1.00', '2', '2.50', '9007199254740992.00', '9007199254740993', '0'])],
  f: ['DOUBLE', (r) => r.pick(['1', '2.5', '9007199254740992', '0', '-0.0', '0.1'])],
  s: ['VARCHAR(20) COLLATE utf8mb4_0900_ai_ci', (r) => r.pick(["'a'", "'A'", "'1'", "'2.5'", "'á'", "'a '", "'2026-01-05'", "'01'", "''"])],
  k: ['VARCHAR(20) COLLATE utf8mb4_bin', (r) => r.pick(["'a'", "'A'", "'1'", "'a '", "'b'"])],
  g: ['VARCHAR(20) COLLATE utf8mb4_unicode_ci', (r) => r.pick(["'a'", "'A '", "'á'", "'ss'", "'ß'"])],
  d: ['DATE', (r) => r.pick(["'2026-01-05'", "'2026-01-06'"])],
  t: ['DATETIME', (r) => r.pick(["'2026-01-05 00:00:00'", "'2026-01-05 10:00:00'", "'2026-01-06 00:00:00'"])],
  m: ['DATETIME(3)', (r) => r.pick(["'2026-01-05 10:00:00.000'", "'2026-01-06 00:00:00.500'"])],
  j: ['JSON', (r) => r.pick(["'1'", "'\"a\"'", "'2.5'", "'[1]'"])],
  e: ["ENUM('a','B','1')", (r) => r.pick(["'a'", "'B'", "'1'"])],
  c: ['TIME', (r) => r.pick(["'10:00:00'", "'00:00:01'"])],
};
const cols = Object.keys(TYPES);
module.exports = {
  name: 'jointypes', about: 'joins on columns of every pair of types', perRound: 300,
  tables: ['jtp', 'jtq', 'jtr'],
  setup: (r) => ['p', 'q', 'r'].flatMap((t) => [
    `CREATE TABLE jt${t} (id INT PRIMARY KEY, ${cols.map((c) => `${c} ${TYPES[c][0]}`)}${t === 'r' ? ', KEY (i), KEY (s)' : ''})`,
    `INSERT INTO jt${t} VALUES ${r.times(9, (i) => `(${i},${cols.map((c) => (r.below(6) ? TYPES[c][1](r) : 'NULL'))})`)}`,
  ]),
  next(r) {
    const side = (t) => { const c = r.pick(cols), x = `${t}.${c}`; return [c, r.pick([x, x, x, c === 'i' || c === 'n' ? x + '+1' : x, c === 's' ? `UPPER(${x})` : x])]; };
    const equal = (a, b) => { const [c, x] = side(a), [, y] = side(b); return [c, r.pick([`${x}=${y}`, `${y}=${x}`]), x]; };
    const J = () => r.pick(['JOIN', 'LEFT JOIN']);
    const [col, one, expr] = equal('p', 'q'), two = equal(r.pick(['p', 'q']), 'r')[1];
    return r.one(
      () => `SELECT p.id a, q.id b FROM jtp p ${J()} jtq q ON ${one}${r.pick(['', ` AND q.i>${r.below(4)}`, ' AND p.i=q.i', ' AND q.id<p.id'])}${r.pick(['', ' WHERE p.id<7', ' WHERE q.id IS NULL', ' WHERE q.i=2'])} ORDER BY 1,2`,
      () => `SELECT p.id a, q.id b, r.id c FROM jtp p ${J()} jtq q ON ${one} ${J()} jtr r ON ${two} ORDER BY 1,2,3`,
      () => `SELECT p.id a, q.id b, r.id c FROM jtp p ${J()} (jtq q JOIN jtr r ON q.i=r.i) ON ${one} ORDER BY 1,2,3`,
      () => `SELECT p.id a, d.c FROM jtp p ${J()} (SELECT ${expr.replace(/\bp\./g, 'q.')} x, COUNT(*) c FROM jtq q GROUP BY 1) d ON d.x=p.${col} ORDER BY 1,2`,
      () => `SELECT p.id, (SELECT COUNT(*) FROM jtq q JOIN jtr r ON ${two.replace(/\bp\./g, 'q.')} WHERE q.i=p.i) n FROM jtp p ORDER BY 1`);
  },
};
