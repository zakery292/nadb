// MIN, MAX and DISTINCT by a key: both servers go from one group to the next
// in the index instead of reading all rows, with conditions, NULLs, texts
// that are equal but for case, and descending keys.
const KEYS = [['g'], ['s'], ['g', 's'], ['s', 'g'], ['d'], ['b'], ['g', 'd'], ['g', 'h'], ['h', 'g']];
// (Which of equal texts a group shows is a matter of luck.)
const SHOW = { s: "REPLACE(LOWER(s), 'é', 'e')" };
module.exports = {
  name: 'ends', about: 'MIN, MAX and DISTINCT by a key, group by group', perRound: 200,
  tables: ['en'],
  setup: (r) => {
    const few = 2 + r.below(12), rows = 300 + r.below(500);
    return [
      `CREATE TABLE en (id INT PRIMARY KEY, g INT, h INT NOT NULL, s VARCHAR(12), b VARCHAR(8) COLLATE utf8mb4_bin, d DATE, v ${r.pick(['INT', 'DECIMAL(8,2)', 'DATETIME', 'BIGINT UNSIGNED'].slice(0, 2))}, w INT,`
        + ` KEY gv (g${r.pick(['', ' DESC'])}, v${r.pick(['', ' DESC'])}), KEY sv (s, v), KEY gsv (g, s, v), KEY dv (d, v${r.pick(['', ' DESC'])}), KEY bv (b, v), KEY ghv (g, h, v), KEY sd (s DESC, id), KEY dd (h, d DESC), KEY bd (b DESC), ${r.pick(['KEY gd (g, d)', 'UNIQUE KEY gd (g, d, id)'])})`,
      `INSERT INTO en VALUES ${r.times(rows, (i) => `(${i},${[r.below(few), r.below(4), r.pick(["'dev'", "'DEV'", "'dév'", "'dev1'", "'a'", "'a b'", "'B'"]), r.pick(["'x'", "'X'", "'y'", "''"]), `'2026-01-0${1 + r.below(9)}'`, r.below(200) - 60, r.below(9)].map((x, k) => (k !== 1 && !r.below(12) ? 'NULL' : x))})`)}`,
    ];
  },
  next(r) {
    const by = r.pick(KEYS), shown = by.map((c, i) => `${SHOW[c] || c} k${i}`);
    const cond = () => r.pick([() => `v < ${r.below(200) - 60}`, () => `v BETWEEN ${r.below(60) - 60} AND ${r.below(140)}`, () => `v IN (${r.below(100)}, ${r.below(100)}, -5)`, () => `v > ${r.below(200) - 60}`, () => `v >= ${r.below(200) - 60}`, () => `v > ${r.below(60) - 60} AND v <= ${r.below(140)}`, () => `v <=> ${r.below(140)}`, () => `v <> ${r.below(140)}`, () => `NOT v < ${r.below(140)}`, () => `${r.below(140)} <= v`, () => `v > 9999`, () => 'v IS NULL', () => 'v IS NOT NULL',
      () => `g = ${r.below(8)}`, () => `g IN (${r.below(14)}, ${r.below(14)}, 1)`, () => `g > ${r.below(8)}`, () => `g <= ${r.below(8)}`, () => `g <> ${r.below(8)}`, () => `g BETWEEN ${r.below(4)} AND ${r.below(9)}`, () => `s > 'b'`, () => `s <= 'dev'`, () => 'g IS NULL', () => `s = '${r.pick(['DEV', 'dev', 'a', 'zz'])}'`, () => "s LIKE 'd%'",
      () => `w <> ${r.below(9)}`, () => `w = ${r.below(9)}`, () => `d >= '2026-01-0${1 + r.below(9)}'`, () => "b = 'X'", () => `h = ${r.below(5)}`, () => `id < ${r.below(700)}`])();
    const where = r.pick(['', '', () => ` WHERE ${cond()}`, () => ` WHERE ${cond()} AND ${cond()}`, () => ` WHERE (${cond()} OR ${cond()})`]);
    const w = typeof where === 'string' ? where : where();
    const aggs = r.pick([['MAX(v)'], ['MIN(v)'], ['MIN(v)', 'MAX(v)'], ['MAX(v)', 'MAX(v) + 1'], [], ['COUNT(DISTINCT v)'], ['COUNT(DISTINCT s)'], ['COUNT(DISTINCT g)', 'SUM(DISTINCT g)'], ['MAX(v)', 'COUNT(*)']]);
    const items = [...shown, ...aggs.map((a, i) => `${a} a${i}`)], order = `ORDER BY ${shown.map((_, i) => `k${i}${r.pick(['', ' DESC'])}`)}`;
    const grouped = `SELECT ${items} FROM en${w} GROUP BY ${by}`;
    const like = r.pick(['s', 'd', 'b', 'b', 'h', 'v']);
    const val = () => ({ s: r.pick(["'dev'", "'DEV1'", "'a'", "'a b'", "'zz'", "''"]), d: `'2026-01-${r.pick(['0' + (1 + r.below(9)), '11'])}'`, b: r.pick(["'x'", "'X'", "''"]), h: r.below(5), v: r.below(180) - 60 })[like];
    return r.one(
      () => `SELECT id FROM en WHERE ${r.pick(['', `h = ${r.below(4)} AND `])}${r.pick([() => `${like} ${r.pick(['=', '<', '<=', '>', '>=', '<=>'])} ${val()}`, () => `${like} BETWEEN ${val()} AND ${val()}`, () => `${like} IN (${val()}, ${val()})`, () => `b LIKE '${r.pick(['x%', 'X%', '_', '%x', 'x ', 'x'])}'`, () => `s LIKE '${r.pick(['dev%', 'D%', 'a%', 'a %', 'dé_%', 'a_b', 'dev', 'dev ', '%v', 'zz%', 'e%'])}'`])()} ORDER BY id`,
      () => { const c = r.pick(['v', 'd']), at = () => (c === 'v' ? r.below(200) - 60 : `'2026-01-0${1 + r.below(9)}'`); return `SELECT ${c} FROM en WHERE ${c === 'v' ? r.pick([`g = ${r.below(5)}`, `s = 'dev1'`]) : `h = ${r.below(4)}`} AND ${c} ${r.pick(['<', '<=', '>', '>='])} ${at()}${r.pick(['', ` AND ${c} ${r.pick(['<', '>'])} ${at()}`])} ORDER BY ${c}${r.pick(['', ' DESC'])} LIMIT ${1 + r.below(9)}`; },
      () => `SELECT d, id FROM en WHERE h = ${r.below(4)}${r.pick(['', ` AND d ${r.pick(['<', '>='])} '2026-01-0${1 + r.below(9)}'`])} ORDER BY d DESC, id LIMIT ${1 + r.below(20)}`,
      () => `SELECT COUNT(*) n, SUM(e.id * f.id) t FROM en e JOIN en f ON ${r.pick(['f.h = e.h AND f.d = e.d', 'f.s = e.s', 'f.b = e.b', 'f.s = e.s AND f.id = e.id'])} WHERE e.id < ${1 + r.below(40)}`,
      () => `${grouped} ${order}${r.pick(['', ` LIMIT ${1 + r.below(5)}`])}`,
      () => `${grouped}${aggs.length ? r.pick([' HAVING a0 > 3', ' HAVING MAX(v) > 50', '']) : ''} ${order}`,
      () => `SELECT DISTINCT ${shown.filter((x) => !/LOWER/.test(x)).concat(by.includes('s') ? `${SHOW.s} t` : [])} FROM en${w} ORDER BY 1, ${by.length}`,
      () => `SELECT COUNT(*) n FROM (SELECT DISTINCT ${by} FROM en${w}) q`,
      () => `SELECT COUNT(DISTINCT ${by}) n, COUNT(DISTINCT ${by}) m FROM en${w}`,
      () => `SELECT e.id, e.v FROM en e JOIN (SELECT ${by.map((c) => `${c} k_${c}`)}, ${r.pick(['MIN', 'MAX'])}(v) m FROM en${w} GROUP BY ${by}) q ON ${by.map((c) => `q.k_${c} = e.${c}`).join(' AND ')} AND q.m = e.v ORDER BY 1`,
    );
  },
};
