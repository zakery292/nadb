// Columns that foreign keys refer to get other names, or other types, or go:
// the keys of the other tables follow, or the change is refused.
// (Not beside ADD COLUMN or RENAME TO: MySQL 8.0.45 may then answer 1146 to what it has
// done. And no column takes the old name of another: see fixed/keynames.sql,
// it can stop that server.)
const COLS = ['id', 'a', 'b', 'c'];
module.exports = {
  name: 'parents', about: 'ALTER TABLE of a table that foreign keys refer to, foreign_key_checks on and off', perRound: 7,
  tables: ['pa', 'pb', 'kid', 'tree'],
  setup(r) {
    const act = () => r.pick(['', ' ON DELETE CASCADE', ' ON UPDATE CASCADE', ' ON DELETE SET NULL ON UPDATE SET NULL']);
    return ['SET foreign_key_checks = 1',
      'CREATE TABLE pa (id INT PRIMARY KEY, a INT, b INT, c INT, UNIQUE KEY ab (a, b))',
      `CREATE TABLE kid (id INT PRIMARY KEY, pid INT, x INT, y INT, CONSTRAINT k1 FOREIGN KEY (pid) REFERENCES pa (id)${act()}${r.pick(['', `, CONSTRAINT k2 FOREIGN KEY (x, y) REFERENCES pa (a, b)${act()}`])})`,
      `CREATE TABLE tree (id INT PRIMARY KEY, a INT, b INT, c INT, CONSTRAINT t1 FOREIGN KEY (a) REFERENCES tree (id)${act()}, CONSTRAINT t2 FOREIGN KEY (b) REFERENCES pa (id))`,
      'INSERT INTO pa VALUES (1,1,1,1),(2,2,2,2),(3,3,3,NULL)', 'INSERT INTO kid VALUES (1,1,1,1),(2,2,2,2),(3,NULL,3,3)', 'INSERT INTO tree VALUES (1,NULL,1,1),(2,1,2,2),(3,2,NULL,3)',
    ];
  },
  next(r) {
    const n = r.below(100);
    const col = () => r.pick(COLS), t = () => r.pick(['pa', 'pa', 'pa', 'pb', 'tree', 'tree', 'kid']);
    // (A name of its own each: several changes with one are `alters`.)
    const rename = (c, i) => r.pick([`RENAME COLUMN ${c} TO ${c}${n}${i}`, `CHANGE ${c} ${c}${n}${i} ${r.pick(['INT', 'INT', 'INT', 'BIGINT'])}`]);
    const some = () => { const c = col(), d = r.pick(COLS.filter((x) => x !== c)); return r.pick([rename(c, 1), rename(c, 1), `${rename(c, 1)}, ${rename(d, 2)}`]); };
    const sql = r.one(
      () => `ALTER TABLE ${t()} ${some()}`,
      () => `ALTER TABLE ${t()} ${some()}`,
      () => r.pick(['ALTER TABLE pa RENAME TO pb', 'ALTER TABLE pb RENAME TO pa', 'RENAME TABLE pa TO pb']),
      () => `ALTER TABLE ${r.pick(['pa', 'pa', 'pb', 'tree'])} ${r.pick([`DROP COLUMN ${r.pick(['a', 'b', 'c'])}`, 'DROP COLUMN id', 'DROP PRIMARY KEY', 'DROP KEY ab', `MODIFY ${col()} BIGINT`, `${rename(col(), 1)}, ALGORITHM=COPY`])}`,
      () => `SET foreign_key_checks = ${r.below(2)}`);
    return { sql, after: ['SHOW CREATE TABLE kid', 'SHOW CREATE TABLE tree', 'SHOW CREATE TABLE pa', 'SHOW CREATE TABLE pb', 'DELETE FROM pa LIMIT 1', 'SELECT * FROM kid ORDER BY 1', 'SELECT * FROM tree ORDER BY 1', 'SELECT * FROM pa ORDER BY 1'] };
  },
};
