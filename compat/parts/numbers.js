// Arithmetic over INT, DECIMAL, DOUBLE and texts that hold numbers.
// A decimal with up to `i` digits before the point and `f` behind it.
const wide = (r, i, f) => {
  const digits = (n) => Array.from({ length: n }, () => (r.below(3) ? r.below(10) : r.pick([0, 9]))).join('');
  return `${r.pick(['', '-'])}${digits(i).replace(/^0+(?=.)/, '')}${f ? `.${digits(f)}` : ''}`;
};

module.exports = {
  name: 'numbers', about: 'arithmetic, rounding, casts and SUM / AVG over mixed number types', perRound: 500,
  tables: ['nf', 'nw'],
  setup: (r) => [
    'CREATE TABLE nf (id INT PRIMARY KEY, i INT, m DECIMAL(10,2), k DECIMAL(12,4), f DOUBLE, s VARCHAR(10), g INT)',
    `INSERT INTO nf VALUES ${r.times(25, (n) => `(${n},${[
      r.pick(['NULL', r.below(200) - 100, r.below(9) - 4, 0]),
      r.pick(['NULL', (r.below(20000) - 10000) / 100, (r.below(300) - 150) / 100, 0]),
      r.pick([(r.below(2000000) - 1000000) / 10000, 'NULL', 1.5, 0.0005]),
      r.pick(['NULL', (r.below(1000) - 500) / 8, r.below(50)]),
      r.pick(["'12'", "'3.5x'", "'abc'", 'NULL', "''", "'-7'"]), r.below(3)]})`)}`,
    // Decimals of up to 65 digits, some equal ones in other columns. (No key
    // covers a SUM by g: MySQL would add in its order, and round after each
    // row. Only z
    // has more than 35 before the point: next to 30 behind it MySQL makes
    // such a number the largest of a DECIMAL(65,30).)
    'CREATE TABLE nw (id INT PRIMARY KEY, w DECIMAL(65,30), b DECIMAL(65,0), x DECIMAL(45,10), y DECIMAL(38,8), z DECIMAL(65,0), n INT, g INT, KEY kw (w), KEY kb (b DESC), UNIQUE KEY kx (x, id))',
    `INSERT INTO nw VALUES ${r.times(25, (n) => `(${n},${[[34, 30], [34, 0], [34, 10], [30, 8], [65, 0]].map(([i, f]) => r.pick(['NULL', wide(r, i, f), wide(r, i, f), wide(r, i, f), wide(r, r.below(i) + 1, r.below(f + 1)), wide(r, 3, 0), '170141183460469231731687303715.884105727'.slice(0, i), '1', '0']))},${r.below(200) - 100},${r.below(3)})`)}`,
  ],
  next(r) {
    if (r.below(3) === 0) return this.large(r);
    const leaf = () => r.pick(['i', 'm', 'k', 'f', 's', 'id', 'i', 'm', 'k', String(r.below(20)), (r.below(1000) / 100).toFixed(2), '1.5', '0', '100', '2.5e0', "'4.5'"]);
    const until = (make, bad) => { let e; do e = make(); while (bad.test(e)); return e; };
    const numeric = (d) => until(() => expr(d), /^'|^s$/);
    const expr = (d) => (d <= 0 || r.below(4) === 0 ? leaf() : r.one(
      () => `(${expr(d - 1)} ${r.pick(['+', '-', '*', '/', '/', '%', 'DIV'])} ${expr(d - 1)})`,
      () => `(${expr(d - 1)} ${r.pick(['+', '-', '*', '/'])} ${expr(d - 1)})`,
      () => `ROUND(${expr(d - 1)}${r.pick(['', ',1', ',2', ',0', ',3', ',-1'])})`,
      () => `COALESCE(${numeric(d - 1)},${numeric(d - 1)})`,
      () => `IF(i>0,${numeric(d - 1)},${numeric(d - 1)})`,
      () => `CAST(${expr(d - 1)} AS ${r.pick(['DECIMAL(10,2)', 'SIGNED', 'DECIMAL(12,5)', 'DOUBLE'])})`,
      () => `-${leaf()}`,
      () => `CASE WHEN g=1 THEN ${numeric(d - 1)} ELSE ${numeric(d - 1)} END`));
    const k = r.below(10);
    if (k < 5) return `SELECT id, ${expr(2)} v FROM nf ORDER BY id`;
    if (k < 8) return `SELECT g, ${r.pick(['SUM', 'AVG', 'MIN', 'MAX'])}(${r.below(2) ? numeric(2) : until(leaf, /'|^s$/)}) v FROM nf GROUP BY g ORDER BY g`;
    if (k < 9) return `SELECT id, CONCAT(${expr(1)}) v FROM nf ORDER BY id`;
    return `SELECT id, id v FROM nf WHERE ${expr(1)} ${r.pick(['=', '<', '>', '<='])} ${expr(1)} ORDER BY id`;
  },
  // Values and answers of 39 to 65 digits, and what is too large.
  large(r) {
    const col = () => r.pick(['w', 'b', 'x', 'y', 'w', 'b', 'x', 'n']);
    const lit = () => r.pick([() => wide(r, 34, 30), () => wide(r, 34, 0), () => wide(r, 12, 12), () => wide(r, 1 + r.below(34), r.below(16)), () => String(1 + r.below(99)), () => '1.5', () => `'${wide(r, 30, 5)}'`])();
    const expr = (d) => (d <= 0 ? (r.below(3) ? col() : lit()) : r.one(
      () => `(${expr(d - 1)} ${r.pick(['+', '-', '*', '/', '%'])} ${expr(d - 1)})`,
      () => `(${expr(d - 1)} ${r.pick(['+', '-', '*', '/'])} ${lit()})`,
      () => `${r.pick(['ROUND', 'TRUNCATE'])}(${col()}, ${r.pick(['0', '2', '-3', '10', '29', '-40'])})`,
      () => `${r.pick(['FLOOR', 'CEIL', 'ABS', 'SIGN', '-'])}(${col()})`,
      () => `CAST(${expr(d - 1)} AS ${r.pick(['DECIMAL(65,30)', 'DECIMAL(65,0)', 'DECIMAL(45,10)', 'DECIMAL(39,2)'])})`,
      () => `IF(g = 1, ${col()}, ${col()})`));
    const cmp = () => `${col()} ${r.pick(['=', '<', '>', '<=', '>=', '<>'])} ${r.below(2) ? col() : lit()}`;
    return r.one(
      () => `SELECT id, ${expr(2)} v FROM nw ORDER BY id`,
      () => `SELECT id, ${expr(1)} v FROM nw ORDER BY id`,
      () => `SELECT id, (z ${r.pick(['+', '-', '*', '/', '%', 'DIV'])} ${r.pick([() => wide(r, 1 + r.below(18), r.below(4)), () => wide(r, 65, 0), () => 'z', () => 'n'])()}) v FROM nw ${r.below(3) ? `WHERE id = ${r.below(25)}` : ''} ORDER BY id`,
      () => `SELECT id, ${r.pick(['ROUND(z, -3)', 'TRUNCATE(z, -40)', 'FLOOR(z)', 'ABS(z)', '-z', 'z', 'CAST(z AS CHAR)', 'CAST(z AS SIGNED)', 'CAST(z AS UNSIGNED)', 'z + 0e0', 'JSON_ARRAY(z)', 'CAST(z AS DECIMAL(65,0))', 'CAST(z AS DECIMAL(65,5))'])} v FROM nw WHERE z ${r.pick(['>', '<', '<>', '<='])} ${wide(r, r.below(2) ? 65 : 40, 0)} ORDER BY z ${r.pick(['', 'DESC'])}, id`,
      () => `SELECT g, ${r.pick(['SUM', 'AVG', 'MIN', 'MAX', 'COUNT'])}(${r.below(2) ? 'DISTINCT ' : ''}${r.one(col, () => `${r.pick(['ROUND', 'TRUNCATE'])}(${col()}, 2)`, () => `(${col()} ${r.pick(['+', '-'])} ${col()})`, () => `(${col()} / ${1 + r.below(50)})`, () => `(${col()} * 0.${r.below(9999)})`)}) v FROM nw GROUP BY g ORDER BY g`,
      () => `SELECT id, id v FROM nw WHERE ${cmp()} ORDER BY id`,
      () => { const c = r.pick(['w', 'b', 'x', 'y']); return `SELECT id, ${c} v FROM nw WHERE ${c} ${r.pick([`BETWEEN ${lit()} AND ${lit()}`, `IN (${lit()}, ${lit()}, 1)`, 'IS NOT NULL'])} ORDER BY ${c} ${r.pick(['', 'DESC'])}, id LIMIT 9`; },
      () => { const c = r.pick(['w', 'b', 'x']); return `SELECT p.id, q.id v FROM nw p JOIN nw q ON p.${c} = q.${r.pick(['w', 'b', 'x', 'y'])} ORDER BY p.id, q.id`; },
      () => { const c = r.pick(['w', 'b', 'x']); return `SELECT ${c} v, COUNT(*) FROM nw GROUP BY ${c} ORDER BY ${c}`; },
      () => `SELECT id, ${r.pick(['JSON_ARRAY', 'CONCAT', 'HEX'])}(${col()}) v FROM nw ORDER BY id`,
      () => `SELECT ${col()} v FROM nw UNION SELECT ${col()} FROM nw ORDER BY 1`,
      () => `SELECT id, ${r.pick(['COALESCE', 'GREATEST', 'LEAST'])}(${col()}, ${col()}) v FROM nw ORDER BY id`,
      () => `SELECT id, FORMAT(${col()}, ${r.below(12)}) v FROM nw ORDER BY id`);
  },
};
