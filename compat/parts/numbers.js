// Arithmetic over INT, DECIMAL, DOUBLE and texts that hold numbers.
module.exports = {
  name: 'numbers', about: 'arithmetic, rounding, casts and SUM / AVG over mixed number types', perRound: 500,
  tables: ['nf'],
  setup: (r) => [
    'CREATE TABLE nf (id INT PRIMARY KEY, i INT, m DECIMAL(10,2), k DECIMAL(12,4), f DOUBLE, s VARCHAR(10), g INT)',
    `INSERT INTO nf VALUES ${r.times(25, (n) => `(${n},${[
      r.pick(['NULL', r.below(200) - 100, r.below(9) - 4, 0]),
      r.pick(['NULL', (r.below(20000) - 10000) / 100, (r.below(300) - 150) / 100, 0]),
      r.pick([(r.below(2000000) - 1000000) / 10000, 'NULL', 1.5, 0.0005]),
      r.pick(['NULL', (r.below(1000) - 500) / 8, r.below(50)]),
      r.pick(["'12'", "'3.5x'", "'abc'", 'NULL', "''", "'-7'"]), r.below(3)]})`)}`,
  ],
  next(r) {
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
};
