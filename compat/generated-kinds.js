// Generated columns of every kind for the parts lax and ignore: each takes
// its value from s (a text) or n (a number), so one random pair gives
// values out of range, too long, no date, no member... A generated value
// goes as a value given to the column in the same statement (P361, P362,
// P366); a BIT from a DOUBLE is cut, from a DECIMAL rounded, STORED or
// VIRTUAL (P389). (Outside parts/: every file there is a part.)
const table = (t) => `CREATE TABLE ${t} (` + 'id INT PRIMARY KEY, s VARCHAR(30), n DOUBLE, '
  + 'gb BIT(3) AS (n) STORED, gv VARCHAR(3) AS (s) STORED, gc CHAR(2) AS (s) STORED, gx BINARY(2) AS (s) STORED, '
  + 'gd DATE AS (IF(LOCATE(\':\', s) AND NOT LOCATE(\'-\', s), NULL, s)) STORED, gt TIME AS (s) STORED, gdt DATETIME AS (IF(LOCATE(\':\', s) AND NOT LOCATE(\'-\', s), NULL, s)) STORED, ge ENUM(\'a\',\'b\') AS (s) STORED, '
  + 'gs SET(\'p\',\'q\') AS (s) STORED, gde DECIMAL(5,2) AS (n) STORED, gds DECIMAL(5,2) AS (IF(LOCATE(\'-\', s) OR LOCATE(\':\', s), 1, s)) STORED, '
  + 'gy YEAR AS (n) STORED, gi TINYINT AS (IF(LOCATE(\'-\', s) OR LOCATE(\':\', s), 1, s)) STORED, gf FLOAT AS (n) STORED, '
  + 'gbv BIT(3) AS (n) VIRTUAL, gbd BIT(3) AS (gde) STORED, CHECK (gbv IS NULL OR gbv < 7 OR n > 7.5))';
// (No '1.005' and no time like '10:11' into the dates: MySQL reads them as
// dates, BUG-; and a
// text like a date goes to no number column: nadb refuses it with IGNORE
// (1235), not knowing a DATE from a text that looks like one.)
const S = ["'a'", "'b'", "'ab'", "'abcdef'", "'a  '", "'p,z'", "'q'", "''", "'x'", "'12x'", "'1.5x'", "'300'", "'7'",
  "'2020-02-30'", "'2020-01-01'", "'2020-01-01 10:11:12'", "'0000-00-00'", "'99:99:99'", "'900:00:00'", "'10:11'", 'NULL'];
const N = ['-1', '0', '2', '7', '8', '6.9', '7.9', '6.5', '255', '-2.5', '-0.4', '1000', '99', '1800', '2.5', '1.005', '1e10', 'NULL']; // (not 1e40: a FLOAT is shown to 6 digits by MySQL)
const look = (t) => ['SHOW WARNINGS', `SELECT id, s, n, gb+0, gv, gc, HEX(gx), gd, gt, gdt, ge, ge+0, gs, gde, gds, gy, gi, gf, gbv+0, gbd+0 FROM ${t} ORDER BY id`];

// A statement on table `t`, with IGNORE or not, for random generator `r`
// and ids from `id`.
function next(t, r, ignore, id) {
  const LOOK = look(t);
  const pair = () => `(${id()},${r.pick(S)},${r.pick(N)})`;
  const ig = ignore ? ' IGNORE' : '';
  return r.one(
    () => ({ sql: `INSERT${ig} INTO ${t} (id, s, n) VALUES ${pair()}`, after: LOOK }),
    () => ({ sql: `INSERT${ig} INTO ${t} (id, s, n) VALUES ${pair()},${pair()}`, after: LOOK }),
    () => ({ sql: `UPDATE${ig} ${t} SET ${r.pick([`s=${r.pick(S)}`, `n=${r.pick(N)}`, `s=${r.pick(S)}, n=${r.pick(N)}`])} WHERE id<${id()} ORDER BY id`, after: LOOK }),
    () => ({ sql: `INSERT${ig} INTO ${t} (id, s, n) VALUES ${pair()} ON DUPLICATE KEY UPDATE s=${r.pick(S)}`, after: LOOK }));
}

// Rows to begin with, which every mode takes.
const rows = (t) => `INSERT INTO ${t} (id, s, n) VALUES (1,'a',1),(2,'b',2),(3,'q',3),(4,'7',4)`;

module.exports = { table, rows, next };
