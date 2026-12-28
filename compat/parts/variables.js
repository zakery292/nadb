// The collation of a user variable: what it was given, a column's strength,
// and what it does beside columns, texts and other variables.
const C = { a: 'utf8mb4_0900_ai_ci', c: 'utf8mb4_0900_as_cs', u: 'utf8mb4_unicode_ci', b: 'utf8mb4_bin', l: 'latin1_swedish_ci', m: 'utf8mb3_general_ci' };
const cols = Object.keys(C), names = ['@v1', '@v2', '@v3', '@v4'];
// (No blank at the end: MySQL finds 'a' = 'a ' of utf8mb4_bin by comparing, but
// not by a key of a collation that does not pad.)
const T = ['a', 'A', 'b', 'B', 'ab', ' a', 'é', 'É', '', '5', '2026-01-02'];
module.exports = {
  name: 'variables', about: 'the collation of user variables beside columns, texts and each other', perRound: 80, tables: ['va', 'vq'],
  setup(r) {
    return [
      `SET NAMES utf8mb4 COLLATE ${r.pick([C.a, C.a, C.u, C.b])}`,
      `CREATE TABLE va (id INT PRIMARY KEY, ${cols.map((c) => `${c} VARCHAR(12) CHARACTER SET ${C[c].split('_')[0]} COLLATE ${C[c]}`)}, i INT, d DATE${cols.filter(() => r.below(2)).map((c) => `, KEY (${c})`).join('')})`,
      'CREATE TABLE vq (id INT PRIMARY KEY, u VARCHAR(12) COLLATE utf8mb4_unicode_ci, UNIQUE (u))',
      `INSERT INTO va VALUES ${r.times(12, (i) => `(${i},${cols.map(() => (r.below(12) ? `'${r.pick(T)}'` : 'NULL'))},${r.below(9)},'2026-01-0${1 + r.below(5)}')`)}`,
      ...names.map((n) => `SET ${n} = '${r.pick(T)}'${r.pick(['', ` COLLATE ${r.pick([C.a, C.u, C.b, C.c])}`])}`),
    ];
  },
  next(r) {
    const v = () => r.pick(names), c = () => r.pick(cols), t = () => `'${r.pick(T)}'`, op = () => r.pick(['=', '=', '=', '<', '>', '<>', '<=>', 'LIKE']);
    const e = () => r.pick([v(), v(), v(), `CONCAT(${v()}, ${t()})`, `UPPER(${v()})`, `IFNULL(${v()}, ${t()})`, `CONCAT(${v()}, ${v()})`]);
    // (An é in a latin1 variable is in fixed-text: MySQL does not find it by a key.)
    const ascii = (c) => (c === 'l' ? " AND l NOT IN ('é', 'É')" : '');
    const about = (n) => ({ after: [`SELECT ${n}, COLLATION(${n}), CHARSET(${n}), COERCIBILITY(${n})`] });
    const n = v();
    return r.one(
      () => ({ sql: `SET ${n} = ${r.pick([t(), t(), `${t()} COLLATE ${r.pick([C.a, C.c, C.u, C.b])}`, `_latin1'${r.pick(['a', 'A', 'b'])}'`, e(), 'NULL', `DATE'2026-01-02'`])}`, ...about(n) }),
      // (A number has one of its own: beside texts it is not as strong as in MySQL, docs/10.)
      () => ({ sql: `SET @n = ${r.pick(['5', '1.5', "x'61'"])}`, ...about('@n') }),
      () => ({ sql: `SELECT id FROM va WHERE ${r.pick(['i', 'id'])} ${r.pick(['=', '<', '>='])} @n ORDER BY id` }),
      () => { const x = c(); return { sql: `SET ${n} = (SELECT ${x} FROM va WHERE id = ${1 + r.below(12)}${ascii(x)})`, ...about(n) }; },
      () => { const x = r.pick([c(), c(), 'd', `CONCAT(${r.pick(['a', 'c', 'u', 'b'])}, 'x')`]); return { sql: `SELECT ${x} INTO ${n} FROM va WHERE id = ${1 + r.below(12)}${ascii(x)}`, ...about(n) }; },
      () => ({ sql: `SELECT id FROM va WHERE ${c()} ${op()} ${e()} ORDER BY id` }),
      () => ({ sql: `SELECT id FROM va WHERE ${c()} ${op()} ${v()} ORDER BY id` }),
      () => ({ sql: `SELECT id FROM va WHERE ${r.pick(['i', 'id'])} ${r.pick(['=', '<', '>='])} ${v()} ORDER BY id` }),
      () => ({ sql: `SELECT id FROM va WHERE ${c()} IN (${v()}, ${r.pick([t(), v()])}) ORDER BY id` }),
      () => ({ sql: `SELECT id FROM va WHERE ${c()} BETWEEN ${v()} AND ${r.pick([t(), v()])} ORDER BY id` }),
      () => ({ sql: `SELECT ${t()} ${op()} ${v()} a, ${v()} ${op()} ${e()} b` }),
      () => ({ sql: `SELECT COLLATION(${e()}) a, COERCIBILITY(${e()}) b, CHARSET(${v()}) c` }),
      () => ({ sql: `SELECT COUNT(DISTINCT IF(id < 6, ${v()}, ${r.pick([t(), v()])})) x FROM va` }),
      () => ({ sql: `SELECT id, CASE ${c()} WHEN ${v()} THEN 1 WHEN ${t()} THEN 2 ELSE 3 END x FROM va ORDER BY id` }),
      () => ({ sql: `SELECT id, STRCMP(${c()}, ${v()}) x, NULLIF(${c()}, ${v()}) y FROM va ORDER BY id` }),
      () => ({ sql: `SELECT x.id FROM va x JOIN va y ON x.${c()} = ${v()} AND x.id = y.id ORDER BY 1` }),
      () => ({ sql: `REPLACE INTO vq VALUES (${1 + r.below(9)}, ${e()})`, after: ['SELECT id, HEX(u) FROM vq ORDER BY id'] }),
      () => ({ sql: `UPDATE va SET i = IF(${c()} = ${v()}, 1, 2) WHERE ${c()} = ${v()}`, after: ['SELECT id, i FROM va ORDER BY id'] }),
      () => ({ sql: `DELETE FROM vq WHERE u = ${v()}`, after: ['SELECT id, HEX(u) FROM vq ORDER BY id'] }));
  },
};
