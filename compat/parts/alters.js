// ALTER TABLE, several changes at once: names, new columns with and without a
// default, at the end or between others, columns that go and come again, keys.
// The rows are written and read back after each (what changes no row must
// still show every row under the new columns).
const KEYS = "SELECT INDEX_NAME, SEQ_IN_INDEX, COLUMN_NAME, CONCAT_WS(' ', SUB_PART, NON_UNIQUE, COLLATION) FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'al' ORDER BY 1, 2";
const COLS = ['a', 'b', 'c', 'd', 'e', 'f'];
module.exports = {
  name: 'alters', about: 'ALTER TABLE with several changes, over rows written before and after', perRound: 14,
  tables: ['al'],
  setup(r) {
    const n = (m) => (r.below(6) ? r.below(m) : 'NULL');
    const rows = [];
    for (let i = 1; i < 9; i++) rows.push(`(${i},${n(20)},${n(9)},'${r.pick(['x', 'Y', ''])}${i}')`);
    return [
      `CREATE TABLE al (id INT ${r.pick(['PRIMARY KEY', 'PRIMARY KEY', 'NOT NULL'])}, a INT, b INT DEFAULT 5, c VARCHAR(20), KEY ka (a)${r.pick(['', ', KEY kab (b, a DESC)', ', CHECK (b IS NULL OR b < 100)', ', UNIQUE KEY uab (a, b, id)', ', UNIQUE KEY uc (c)', ', KEY kc (c(4), a)'])})`,
      `INSERT INTO al VALUES ${rows}`,
    ];
  },
  next(r) {
    const col = () => r.pick(COLS);
    const type = () => r.pick(['INT', 'INT NULL', 'DOUBLE NULL', 'VARCHAR(20)', 'VARCHAR(20) DEFAULT NULL', 'DECIMAL(8,2)', 'DATETIME NULL', 'INT DEFAULT 7', 'INT NOT NULL', "VARCHAR(20) NOT NULL DEFAULT 'q'"]);
    const act = () => r.one(
      () => { const x = col(); return `RENAME COLUMN ${x} TO ${x}_old, ADD COLUMN ${x} ${type()}`; },
      () => `RENAME COLUMN ${col()} TO ${col()}`,
      () => { const x = col(); return `RENAME COLUMN ${x}_old TO ${x}`; },
      () => `ADD COLUMN ${col()} ${type()}`,
      () => `ADD COLUMN ${col()} ${type()}`,
      () => `ADD COLUMN ${col()} ${type()} ${r.pick(['FIRST', `AFTER ${col()}`])}`,
      () => `DROP COLUMN ${col()}`,
      () => { const x = col(); return `DROP COLUMN ${x}, ADD COLUMN ${x} ${type()}${r.pick(['', ' FIRST', ` AFTER ${col()}`])}`; },
      () => { const [x, y] = [col(), col()]; return `RENAME COLUMN ${x} TO ${y}, RENAME COLUMN ${y} TO ${x}`; },
      () => `ADD UNIQUE KEY u${r.below(4)} (${col()}, id)`,
      () => `DROP KEY ${r.pick(['ka', 'kab', 'uab', 'uc', 'kc', 'u1'])}`,
      () => `DROP COLUMN ${col()}_old`,
      () => `CHANGE ${col()} ${col()} ${type()}`,
      () => `MODIFY ${col()} ${type()}`,
      () => `ADD KEY k${r.below(9)} (${col()})`,
      () => `ALTER COLUMN ${col()} SET DEFAULT ${r.pick([r.below(9), r.below(9), "'x'", '99999999999', "'2024-01-02'", "'a text that is too long for it'"])}`,
    );
    const n = 1 + r.below(3);
    const id = 10 + r.below(90);
    const sql = r.below(4) ? `ALTER TABLE al ${Array.from({ length: n }, act).join(', ')}`
      : r.pick([`INSERT INTO al (id, ${col()}) VALUES (${id}, ${r.below(9)})`, `UPDATE al SET ${col()} = ${r.below(9)} WHERE id < ${id}`, `DELETE FROM al WHERE id = ${1 + r.below(12)}`]);
    const x = col();
    return { sql, after: ['SHOW COLUMNS FROM al', KEYS, 'SELECT * FROM al ORDER BY id', `SELECT id, ${x} FROM al WHERE ${x} IS NULL ORDER BY id`, `SELECT COUNT(*), COUNT(${x}), MIN(${x}) FROM al`, `SELECT id FROM al WHERE ${x} >= 3 ORDER BY id`] };
  },
};
