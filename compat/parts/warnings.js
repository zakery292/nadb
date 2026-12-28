// What SHOW WARNINGS says after a statement, and how many there were.
// The odd texts are in a column: MySQL works a constant out once, or never.
// (Left out, as docs/10 says: warnings of comparisons of a text with a
// number, and the exact count where rows are sorted or left out.)
const TEXTS = ["'1'", "' 12 '", "'5x'", "'x'", "''", "'1.5'", "'1e2'", "'2026-01-02'", "'2026-13-01'", "'2026-02-30'", 'NULL', "'2026-01-02 03:04:05'"];
module.exports = {
  name: 'warnings', about: 'SHOW WARNINGS after statements that warn', perRound: 100, tables: ['wna', 'wnb'],
  setup: () => ['CREATE TABLE wna (id INT PRIMARY KEY, v VARCHAR(20), n INT)', `INSERT INTO wna VALUES ${TEXTS.map((t, i) => `(${i + 1}, ${t}, ${i % 3})`)}`, 'CREATE TABLE wnb (id INT PRIMARY KEY, n INT)'],
  next(r, i) {
    const t = () => 'v', n = () => r.pick(['n', 'id', '3', '1.5', 'v']);
    const e = () => r.one(
      () => `CAST(${t()} AS ${r.pick(['SIGNED', 'UNSIGNED', 'DECIMAL(8,2)', 'DOUBLE', 'CHAR(2)', 'BINARY(3)', 'DATE', 'DATETIME'])})`,
      () => `${n()} ${r.pick(['+', '-', '*'])} ${n()}`,
      () => `${r.pick(['n', 'id', '7'])} ${r.pick(['/', '%', 'DIV'])} ${r.pick(['n', '0', 'id'])}`,
      () => `IF(n = 0, ${n()}, id / n)`, () => `IFNULL(id / n, ${n()})`, () => `COALESCE(v, id / n)`,
      () => `${r.pick(['YEAR', 'DATE', 'MONTH', 'LAST_DAY', 'TO_DAYS'])}(${t()})`,
      () => `${r.pick(['ABS', 'ROUND', 'SQRT', 'FLOOR'])}(${r.pick(['v', 'n'])})`,
      () => `${r.pick(['LN', 'LOG10', 'LOG2'])}(${r.pick(['n', 'n - 1'])})`);
    const after = ['SHOW WARNINGS', 'SHOW COUNT(*) WARNINGS'];
    return r.one(
      () => ({ sql: `SELECT LENGTH(${e()}) >= 0 a FROM wna`, after }),
      () => ({ sql: `SELECT LENGTH(${e()}) >= 0 a, LENGTH(${e()}) >= 0 b FROM wna`, after }),
      () => ({ sql: `SELECT id FROM wna WHERE n = 0 ${r.pick(['&&', '||', 'AND', 'OR'])} ${r.pick(['!id', 'id > 2', 'NOT id'])}`, after }),
      () => ({ sql: `SET group_concat_max_len = ${r.pick([4, 5, 7, 12, 1024])}`, after: [`SELECT GROUP_CONCAT(${r.pick(['v', 'n', 'id * 1000', "CONCAT(v, 'é')"])} ORDER BY id SEPARATOR ${r.pick(["','", "'é'", "''"])}) x FROM wna${r.pick(['', ' GROUP BY id', ' WHERE id = 1'])}`, 'SHOW WARNINGS'] }),
      () => ({ sql: `INSERT IGNORE INTO wnb VALUES ${r.times(r.below(3) + 1, () => `(${r.below(40)}, ${i})`)}`, after: ['SHOW COUNT(*) WARNINGS', 'SELECT COUNT(*) c FROM wnb'] }),
      () => ({ sql: `DROP TABLE IF EXISTS wnone${r.below(3)}, wnever`, after: r.pick([after, ['SHOW ERRORS'], ['SHOW WARNINGS LIMIT 1'], ['SHOW WARNINGS LIMIT 1, 1'], ['SELECT @@warning_count > 1 x', 'SHOW WARNINGS']]) }),
      () => ({ sql: 'CREATE TABLE IF NOT EXISTS wnb (id INT(4))', after }),
      () => ({ sql: `UPDATE wna SET n = ${r.pick(['n / 0', 'IF(id = 9, 1 / 0, n)', 'n'])} WHERE id = 1`, after: ['SHOW COUNT(*) ERRORS', 'SHOW COUNT(*) WARNINGS'] }));
  },
};
