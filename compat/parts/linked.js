// Subqueries that read the row outside as `column = its column`, asked for
// many rows: by an index that leads there, or by all rows held at once.
const COLS = ['id', 'k', 'u', 's', 'b', 'd', 'f', 'ts', 'dt', 'e', 'c'];
const LINKS = ['x.k = o.k', 'o.k = x.k', 'x.u = o.u', 'x.s = o.s', 'x.b = o.b', 'x.id = o.k', 'x.k = o.k AND x.s = o.s', 'x.s = o.b', 'x.u = o.k', 'x.k = o.k AND x.b = o.b', 'x.s = o.s AND x.k = o.k AND x.u = o.u'];
const TEXTS = ["'a'", "'A'", "'b'", "'ab'", "'a '", "'é'", "'e'", "'zz'", "''"];
// (Which of two texts that are equal is the least is a matter of luck.)
const shown = (f, c) => (c === 's' || c === 'c' ? `REPLACE(LOWER(${f}(x.${c})), 'é', 'e')` : `${f}(x.${c})`);
module.exports = {
  name: 'linked', about: 'subqueries linked to the row outside, with and without an index', perRound: 120,
  tables: ['lo', 'lx'],
  setup: (r) => {
    const or = (v) => (r.below(9) ? v() : 'NULL');
    const time = () => `'2026-0${1 + r.below(9)}-1${r.below(9)} 0${r.below(9)}:30:00'`;
    const row = (i) => `(${i},${[() => r.below(60), () => r.below(60), () => r.pick(TEXTS), () => r.pick(TEXTS), () => r.below(5000) / 100, () => r.below(5000) / 64, time, time, () => r.pick(["'x'", "'y'", "'z'"]), () => r.pick(["'a'", "'A'", "'b'", "'é'"])].map(or)})`;
    const cols = "id INT PRIMARY KEY, k INT, u BIGINT, s VARCHAR(12), b VARCHAR(12) COLLATE utf8mb4_bin, d DECIMAL(9,2), f DOUBLE, ts TIMESTAMP NULL, dt DATETIME, e ENUM('x','y','z'), c CHAR(5)";
    return [
      `CREATE TABLE lo (${cols})`,
      `CREATE TABLE lx (${cols}${r.pick(['', ', KEY (k), KEY (s, k), KEY (b), KEY (u, d)', ', KEY (k, ts), KEY (s DESC), KEY (b DESC, d), KEY (u)', ', KEY (k DESC, u), KEY (k, s), KEY (s(2))'])})`,
      `INSERT INTO lo VALUES ${r.times(80, row).join()}`,
      `INSERT INTO lx VALUES ${r.times(500, row).join()}`,
    ];
  },
  next(r) {
    const cond = () => r.pick([`x.d > ${r.below(50)}`, `x.s LIKE '${r.pick(['a', 'e', 'z'])}%'`, `x.ts > '2026-0${1 + r.below(9)}-01'`, `x.dt < '2026-0${1 + r.below(9)}-11 05:30:00'`, "x.e = 'y'", `x.id % 3 = ${r.below(3)}`, "x.b IN ('a', 'é')", '(x.k < 30 OR x.f IS NULL)', "x.c = 'a'", 'x.k <> 7', "x.s = 'A'", 'COALESCE(x.d, 1) < 20', 'YEAR(x.ts) = 2026']);
    const where = [r.pick(LINKS), ...r.pick([[], [cond()], [cond(), cond()]])];
    if (r.below(2)) where.reverse();
    const w = where.join(' AND '), c = r.pick(COLS), not = r.pick(['', 'NOT ']);
    const agg = r.pick(['COUNT(*)', 'COUNT(x.d)', shown('MIN', c), shown('MAX', c), 'SUM(x.d)', 'AVG(x.d)', 'SUM(x.f)', 'AVG(x.k)', 'SUM(x.u)', 'COUNT(DISTINCT x.k)', 'SUM(DISTINCT x.d)', 'COALESCE(SUM(x.d), 0)']);
    const number = r.pick(['COUNT(*)', 'MIN(x.d)', 'MAX(x.k)', 'SUM(x.d)', 'AVG(x.u)']);
    return r.one(
      () => `SELECT o.id, (SELECT ${agg} FROM lx x WHERE ${w}) v FROM lo o ORDER BY o.id`,
      () => `SELECT o.id FROM lo o WHERE ${not}EXISTS (SELECT ${r.pick(['1', '*', 'x.id'])} FROM lx x WHERE ${w}) ORDER BY o.id`,
      () => `SELECT o.id FROM lo o WHERE o.${c} ${not}IN (SELECT x.${c} FROM lx x WHERE ${w}) ORDER BY o.id`,
      () => `SELECT o.id FROM lo o WHERE o.d >= (SELECT ${number} FROM lx x WHERE ${w}) ORDER BY o.id`,
      () => `SELECT o.id, (SELECT x.${c} FROM lx x WHERE x.id = o.k${r.pick(['', ' AND x.d > 9'])}) v FROM lo o ORDER BY o.id`,
      () => `SELECT o.id, (SELECT ${number} FROM lx x WHERE ${w}) + 1 > 5 v FROM lo o ORDER BY o.id`,
    );
  },
};
