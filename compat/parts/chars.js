// CHAR(n) and its spaces next to VARCHAR and BINARY, in padding and other
// collations, in keys and joins; ENUM, SET and YEAR as they are written.
const T = ["''", "' '", "'a'", "'a '", "'A  '", "' a'", "'ab'", "'ab '", "'a b'", "'a b  '", "'b'", "'abcd'", "'abcd  '", "'abcde'", 'NULL', '12', "'é '"];
const Y = ['0', "'0'", "'00'", "'0000'", '5', "'5'", '69', '70', "'99'", '100', '1.6', "'1.6'", '2005', "'1999'", '1900', '-1', "''", "'5a'", 'NULL'];
const E = ["'x'", "'x '", "' x'", "''", "' '", "'0'", '0', '1', "'2 '", "'z'", "'y'", 'NULL'];
const S = ["'p'", "'p '", "'q,p'", "'p,q '", "'p ,q'", "''", "' '", "'0'", '3', '4', 'NULL'];
const C = ['c', 'b', 'g', 'z', 'v', 'n'];
module.exports = {
  name: 'chars', about: 'CHAR and trailing spaces, ENUM, SET and YEAR', perRound: 8, tables: ['ch', 'cu', 'ey'],
  setup(r) {
    const v = () => r.pick(T.filter((x) => x !== "'abcde'"));
    const rows = [];
    for (let i = 1; i < 12; i++) rows.push(`(${i},${v()},${v()},${v()},${v()},${v()},${r.pick(["'a'", "'a '", "''", "'ab'", 'NULL'])})`);
    // (No key on z: MySQL's own answers to z BETWEEN 'A' AND 'a ' differ by it.)
    return [
      'CREATE TABLE ch (id INT PRIMARY KEY, c CHAR(4), b CHAR(4) COLLATE utf8mb4_bin, g CHAR(4) COLLATE utf8mb4_general_ci, z CHAR(4) COLLATE utf8mb4_0900_bin, v VARCHAR(4), n BINARY(4), KEY (c), KEY (b, id), KEY (g))',
      'CREATE TABLE cu (id INT PRIMARY KEY, c CHAR(4), v VARCHAR(6), UNIQUE KEY (c), UNIQUE KEY (v))',
      "CREATE TABLE ey (id INT PRIMARY KEY, e ENUM('x','y '), s SET('p','q'), y YEAR, KEY (y))",
      `INSERT INTO ch VALUES ${rows}`, "INSERT INTO cu VALUES (1,'a','a '),(2,'ab ','ab'),(3,NULL,'')", "INSERT INTO ey VALUES (1,'x','p',2005),(2,'y','',2000),(3,NULL,NULL,1999),(4,'x','p,q',2002)",
    ];
  },
  next(r) {
    // (Next to a number each text is one, or an error: another matter.)
    const w = () => r.pick(T.filter((x) => x !== '12'));
    const id = () => 1 + r.below(12), c = r.pick(C), t = () => r.pick(T), op = () => r.pick(['=', '=', '<', '<=', '>', '>=', '<>', '<=>']);
    const look = (x) => [`SELECT * FROM ${x} ORDER BY id`];
    return r.one(
      () => ({ sql: `SELECT id FROM ch WHERE ${c} ${op()} ${w()} ORDER BY id` }),
      () => ({ sql: `SELECT id FROM ch WHERE ${c} IN (${w()},${w()}) AND id>${r.below(5)} ORDER BY id` }),
      () => ({ sql: `SELECT id FROM ch WHERE ${c} BETWEEN ${w()} AND ${w()} ORDER BY id` }),
      () => ({ sql: `SELECT id FROM ch WHERE ${r.pick(C.slice(0, 5))} LIKE ${r.pick(["'a '", "'a'", "'a%'", "'a_'", "'% '", "'ab__'"])} ORDER BY id` }),
      () => ({ sql: `SELECT id, LENGTH(${c}), HEX(${c}), CONCAT(${c},'|'), CONCAT('|',${r.pick(C.slice(0, 5))},' ') FROM ch ORDER BY id` }),
      () => ({ sql: `SELECT ${c}, COUNT(*) k FROM ch GROUP BY ${c} ORDER BY k, HEX(LOWER(${c})), HEX(${c})` }),
      () => ({ sql: `SELECT COUNT(DISTINCT ${c}), LENGTH(MAX(${c})), LENGTH(MIN(${c})) FROM ch` }),
      () => ({ sql: `SELECT x.id a, y.id b FROM ch x JOIN ch y ON x.c=${r.pick(['y.v', "CONCAT(y.c,' ')", 'y.c', 'y.n'])} ORDER BY 1,2` }),
      () => ({ sql: `UPDATE ch SET ${c}=${t()} WHERE id=${id()}`, after: look('ch') }),
      () => ({ sql: `UPDATE ch SET ${c}=${r.pick(C.slice(0, 5))} WHERE id<${id()}`, after: look('ch') }),
      () => ({ sql: `INSERT INTO cu VALUES (${id()},${t()},${t()})${r.pick(['', " ON DUPLICATE KEY UPDATE c='up ', v=CONCAT(c,'  ')"])}`, after: look('cu') }),
      () => ({ sql: `DELETE FROM cu WHERE c=${w()} OR id>8`, after: look('cu') }),
      () => ({ sql: `INSERT INTO ey VALUES (${id()},${r.pick(E)},${r.pick(S)},${r.pick(Y)})`, after: look('ey') }),
      () => ({ sql: `UPDATE ey SET ${r.one(() => `e=${r.pick(E)}`, () => `s=${r.pick(S)}`, () => `y=${r.pick(Y)}`)} WHERE id<${id()}`, after: look('ey') }),
      () => ({ sql: `SELECT id, y FROM ey WHERE y ${op()} ${r.pick(Y)} ORDER BY id` }),
      () => ({ sql: `SELECT id, y FROM ey WHERE y BETWEEN ${r.pick(Y)} AND ${r.pick(Y)} ORDER BY id` }),
      () => ({ sql: `SELECT id FROM ey WHERE ${r.pick(['e', 's'])} ${op()} ${r.pick([...E, ...S])} ORDER BY id` }));
  },
};
