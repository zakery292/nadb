// Writes without STRICT, as a dump loads (mysqldump sets
// SQL_MODE='NO_AUTO_VALUE_ON_ZERO'): random values into every kind of column,
// with IGNORE's adjustments but a duplicate key still an error; then an ENUM
// that holds '' read, sorted, grouped and compared.
const V = {
  i: ["'abc'", "''", "'12x'", "'1.6x'", '300', '-300', '1e30', '1.5', 'NULL', '7', "'-9'"],
  u: ['-1', '256', "'7'", '3.5', 'NULL', '0'],
  de: ["'abc'", "'1.6x'", '99999.9', '-1e9', '1.005', '1.5', 'NULL', "'.5'"],
  f: ["'x'", "'2.5e3'", '-0.5', 'NULL'], // (not 1e300: MySQL shows a FLOAT to 6 digits, nadb all of them)
  vc: ["'abcdef'", "'abcd  '", "'ok'", 'NULL', '12345', "'abñ€z'"],
  ch: ["'abc'", "'a'", "'  '", 'NULL', '7'],
  d: ["'abc'", "''", "'2020-02-31'", "'2020-13-01'", "'2020-01-01x'", "'2020-01-01 10:11:12'", '20200101', '0', 'NULL', "'2020-1-1'", "'0000-00-00'", "'2020-00-05'"],
  dt: ["'abc'", "'2020-02-30 10:00:00'", "'0000-00-00 00:00:00'", "'2020-01-01 25:00:00'", "'2020-01-01'", 'NULL', '20200101101112'],
  t: ["'x'", "'999:00:00'", "'10:99:00'", "'10:11'", '99999999', '-1', 'NULL'],
  y: ["'abc'", '1800', '2200', '69', "'70'", '0', 'NULL'],
  e: ["'z'", "'X'", "''", '0', '1', '9', 'NULL', "'b '"],
  n: ["'z'", "''", '0', '2', 'NULL'],
  st: ["'p,z'", "'q,p'", '9', '-1', 'NULL', "''"],
};
const COLS = Object.keys(V);
const G = require('../generated-kinds');
const ID = (r) => 1 + r.below(12);
module.exports = {
  name: 'lax', about: "writes without STRICT (sql_mode '' and a dump's 'NO_AUTO_VALUE_ON_ZERO')", perRound: 8, tables: ['laxt', 'ly', 'lgl'],
  setup(r) {
    const rows = [];
    for (let i = 1; i < 7; i++) rows.push(`(${i},${i},'${r.pick(['a', 'b'])}','2020-01-0${i}')`);
    return [
      `SET SESSION sql_mode = '${r.pick(['', 'NO_AUTO_VALUE_ON_ZERO'])}'`,
      "CREATE TABLE laxt (id INT PRIMARY KEY, i TINYINT NOT NULL, u TINYINT UNSIGNED, de DECIMAL(5,2) NOT NULL DEFAULT 0, f FLOAT, vc VARCHAR(4) NOT NULL, ch CHAR(2), d DATE NOT NULL, dt DATETIME, t TIME, y YEAR, e ENUM('a','b') NOT NULL, n ENUM('a','b'), st SET('p','q') NOT NULL, KEY (e), KEY (d))",
      "CREATE TABLE ly (id INT PRIMARY KEY, e ENUM('a','b') NOT NULL, d DATE NOT NULL)",
      `INSERT INTO laxt (id, i, vc, d) VALUES ${rows}`,
      G.table('lgl'), G.rows('lgl'),
    ];
  },
  next(r) {
    const look = ['SHOW WARNINGS', 'SELECT * FROM laxt ORDER BY id'];
    const c = r.pick(COLS), b = r.pick(COLS.filter((x) => x !== c));
    const row = () => `(${ID(r)},${r.pick(V[c])},${r.pick(V[b])})`;
    return r.one(
      // Generated columns of every kind, with IGNORE or without.
      () => G.next('lgl', r, r.below(2) === 0, () => ID(r)),
      () => G.next('lgl', r, false, () => ID(r)),
      // One row: a NULL into NOT NULL is still 1048 there.
      () => ({ sql: `INSERT INTO laxt (id,${c},${b}) VALUES ${row()}`, after: look }),
      () => ({ sql: `INSERT INTO laxt (id,${c},${b}) VALUES ${row()},${row()}`, after: look }),
      // Left out: a NOT NULL column without a default.
      () => ({ sql: `INSERT INTO laxt (id,${c}) VALUES (${ID(r)},${r.pick(V[c])})`, after: look }),
      () => ({ sql: `REPLACE INTO laxt (id,i,vc,d,${c}) VALUES (${ID(r)},1,'r','2021-01-01',${r.pick(V[c])})`, after: look }),
      () => ({ sql: `INSERT INTO laxt (id,i,vc,d) VALUES (${ID(r)},1,'k','2021-01-01') ON DUPLICATE KEY UPDATE ${c}=${r.pick(V[c])}`, after: look }),
      () => ({ sql: `UPDATE laxt SET ${c}=${r.pick(V[c])}${r.pick(['', `, ${b}=${r.pick(V[b])}`])} WHERE id<${ID(r)}`, after: look }),
      () => ({ sql: `INSERT INTO ly SELECT id, e, d FROM laxt WHERE id < ${ID(r)} ORDER BY id`, after: ['SHOW WARNINGS', 'SELECT id, e, e+0, d FROM ly ORDER BY id'] }),
      () => r.pick([
        'SELECT id, e, e+0, n, n+0, st, st+0 FROM laxt ORDER BY id',
        'SELECT id FROM laxt ORDER BY e, id', 'SELECT e, COUNT(*) FROM laxt GROUP BY e ORDER BY e',
        "SELECT id FROM laxt WHERE e = '' ORDER BY id", 'SELECT id FROM laxt WHERE e = 0 ORDER BY id',
        "SELECT id FROM laxt WHERE d = '0000-00-00' ORDER BY id", 'SELECT MIN(e), MAX(e), MIN(d) FROM laxt',
      ]));
  },
};
