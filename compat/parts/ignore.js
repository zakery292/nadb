// INSERT, UPDATE and DELETE with IGNORE: values out of a column's range, rows
// there twice, foreign keys; the warnings and the tables after each.
const V = {
  i: ["'abc'", "''", "'12x'", "'1.6x'", '300', '-300', '1e30', '1.5', 'NULL', '7', "'-9'"],
  de: ["'abc'", "'1.6x'", '99999.9', '-1e9', '1.005', '1.5', 'NULL', "'.5'"],
  vc: ["'abcdef'", "'abcd  '", "'ok'", 'NULL', '12345', "'abñ€z'"],
  d: ["'abc'", "''", "'2020-02-31'", "'2020-13-01'", "'2020-01-01x'", "'2020-01-01 10:11:12'", '20200101', '0', 'NULL', "'2020-1-1'"],
  t: ["'x'", "'999:00:00'", "'10:99:00'", "'10:11'", '99999999', '-1', 'NULL', "'2020-01-01 10:11:12'"],
  e: ["'z'", "'X'", '1', '9', 'NULL', "''"], st: ["'p,z'", "'q,p'", '9', '-1', 'NULL'],
};
const G = require('../generated-kinds');
module.exports = {
  name: 'ignore', about: 'INSERT, UPDATE and DELETE with IGNORE', perRound: 6, tables: ['ig', 'ic', 'ip', 'lgi'],
  setup(r) {
    const P = [], C = [], I = [];
    for (let i = 1; i < 9; i++) {
      P.push(`(${i},${10 * i})`);
      if (i % 2) C.push(`(${i},${1 + r.below(8)})`);
      I.push(`(${i},${i},'${r.pick(['a', 'b'])}')`);
    }
    return [
      'CREATE TABLE ip (id INT PRIMARY KEY, u INT NOT NULL, UNIQUE KEY (u), CHECK (u < 1000))',
      'CREATE TABLE ic (id INT PRIMARY KEY, pid INT, FOREIGN KEY (pid) REFERENCES ip (id))',
      "CREATE TABLE ig (id INT PRIMARY KEY, i TINYINT NOT NULL, vc VARCHAR(4) NOT NULL DEFAULT 'q', de DECIMAL(5,2), d DATE, t TIME, e ENUM('x','y'), st SET('p','q'))",
      `INSERT INTO ip VALUES ${P}`, `INSERT INTO ic VALUES ${C}`, `INSERT INTO ig (id, i, vc) VALUES ${I}`,
      G.table('lgi'), G.rows('lgi'),
    ];
  },
  next(r) {
    const id = () => 1 + r.below(14), look = (t) => ['SHOW WARNINGS', `SELECT * FROM ${t} ORDER BY id`];
    const c = r.pick(Object.keys(V)), b = r.pick(Object.keys(V).filter((x) => x !== c));
    return r.one(
      // Generated columns of every kind: strictly, and with IGNORE.
      () => G.next('lgi', r, r.below(3) > 0, id),
      () => ({ sql: `INSERT IGNORE INTO ig (id,${c},${b}) VALUES (${id()},${r.pick(V[c])},${r.pick(V[b])}),(${id()},${r.pick(V[c])},${r.pick(V[b])})`, after: look('ig') }),
      () => ({ sql: `UPDATE IGNORE ig SET ${c}=${r.pick(V[c])}${r.pick(['', `, ${b}=${r.pick(V[b])}`])} WHERE id<${id()} ORDER BY id`, after: look('ig') }),
      () => ({ sql: `UPDATE IGNORE ip SET u=${r.pick(['u+10', '30', 'NULL', '1000', 'IF(id=3,2000,u+1)', 'id*20'])} ORDER BY id`, after: look('ip') }),
      () => ({ sql: `UPDATE IGNORE ip SET id=id+${1 + r.below(3)} ORDER BY id`, after: look('ip') }),
      () => ({ sql: `UPDATE IGNORE ic SET pid=${r.pick(['id+1', '99', 'pid+1', 'NULL'])} ORDER BY id`, after: look('ic') }),
      () => ({ sql: `INSERT IGNORE INTO ic VALUES (${id()},${id()}),(${id()},${id()}),(${id()},NULL)`, after: look('ic') }),
      () => ({ sql: `INSERT IGNORE INTO ip SELECT id+${r.below(5)}, ${r.pick(['u+5', 'NULL', 'u*20', 'id'])} FROM ip ORDER BY id`, after: look('ip') }),
      () => ({ sql: `INSERT IGNORE INTO ip VALUES (${id()},${10 * id()}),(${id()},5) AS n ON DUPLICATE KEY UPDATE u=${r.pick(['n.u', '20', 'NULL', '5000'])}`, after: look('ip') }),
      () => ({ sql: `DELETE IGNORE FROM ip${r.pick(['', ` WHERE id<${id()}`])} ORDER BY id`, after: look('ip') }));
  },
};
