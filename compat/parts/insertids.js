// The id a write reports: in its packet (what drivers call insertId) and as
// LAST_INSERT_ID(), which are not the same. Every statement goes on with the
// ids and the counter that the ones before it left; run.js asks for
// LAST_INSERT_ID() after each write.
const T = {
  iia: 'id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE, v INT',
  iib: 'k INT PRIMARY KEY, id BIGINT UNSIGNED AUTO_INCREMENT UNIQUE, v INT, CHECK (v < 90)',
  iic: 'id INT AUTO_INCREMENT PRIMARY KEY, k INT, v INT',
};
module.exports = {
  name: 'insertids', about: 'the insert id of a packet and LAST_INSERT_ID(), after every form of INSERT and REPLACE', perRound: 14,
  tables: ['iia', 'iib', 'iic', 'iio'],
  setup(r) {
    return [
      'SELECT LAST_INSERT_ID(0)',
      ...Object.entries(T).map(([t, c]) => `CREATE TABLE ${t} (${c})`), 'CREATE TABLE iio (n INT PRIMARY KEY, id INT, k INT, v INT)',
      'INSERT INTO iia VALUES (1,1,1),(2,2,1)', 'INSERT INTO iib VALUES (1,1,1),(2,2,1)', 'INSERT INTO iic VALUES (1,1,1),(2,2,1)',
      `INSERT INTO iio VALUES ${[1, 2, 3, 4, 5].map((n) => `(${n},${r.pick(['NULL', 'NULL', '0', r.below(12)])},${r.below(9)},${r.below(4)})`)}`,
    ];
  },
  next(r) {
    const t = r.pick(['iia', 'iia', 'iib', 'iic']), k = () => 1 + r.below(9), v = () => r.pick([1, 1, 2, 3, t === 'iib' ? 95 : 5]);
    const id = () => r.pick(['NULL', 'NULL', '0', 'DEFAULT', String(k()), String(k()), String(10 + r.below(9)), '-3'].slice(0, t === 'iib' ? 7 : 8));
    const rows = (f, most = 4) => Array.from({ length: r.pick([1, 1, 2, 3, most]) }, f).join(',');
    const kv = () => rows(() => `(${k()},${v()})`), ikv = () => rows(() => `(${id()},${k()},${v()})`);
    const said = () => r.pick(['LAST_INSERT_ID(id)', `LAST_INSERT_ID(${50 + k()})`, 'LAST_INSERT_ID(v)']);
    const dup = () => ` ON DUPLICATE KEY UPDATE ${r.pick(['v=VALUES(v)', 'v=VALUES(v)', 'v=v', 'v=v+1', `id=${said()}`, `id=LAST_INSERT_ID(id), v=VALUES(v)`, `v=${said()}`, `id=id+${k()}`, `k=k+${k()}`, 'id=VALUES(id)'])}`;
    const ig = r.pick(['', '', '', ' IGNORE']);
    const from = () => r.pick(['', ` WHERE n<${k()}`, ' WHERE n>9']) + ' ORDER BY n';
    const q = r.one(
      () => ({ sql: `INSERT${ig} INTO ${t} (k,v) VALUES ${kv()}${dup()}` }),
      () => ({ sql: `INSERT${ig} INTO ${t} (k,v) VALUES ${kv()}${dup()}` }),
      () => ({ sql: `INSERT${ig} INTO ${t} (id,k,v) VALUES ${ikv()}${dup()}` }),
      () => ({ sql: `INSERT${ig} INTO ${t} (k,v) VALUES ${kv()}` }),
      () => ({ sql: `INSERT IGNORE INTO ${t} (id,k,v) VALUES ${ikv()}` }),
      () => ({ sql: `REPLACE INTO ${t} (k,v) VALUES ${kv()}` }),
      () => ({ sql: `REPLACE INTO ${t} (id,k,v) VALUES ${ikv()}` }),
      () => ({ sql: `INSERT${ig} INTO ${t} (k,v) SELECT k,v FROM iio${from()}${r.pick(['', dup()])}` }),
      () => ({ sql: `${r.pick([`INSERT${ig}`, 'REPLACE'])} INTO ${t} (id,k,v) SELECT id,k,v FROM iio${from()}` }),
      () => ({ sql: `INSERT${ig} INTO ${t} (id,k,v) SELECT id,k,v FROM iio${from()}${dup()}` }),
      () => ({ sql: `INSERT INTO ${t} (k,v) VALUES (?,?)${dup()}`, params: [k(), r.pick([1, 2, 3])] }),
      () => ({ sql: `INSERT INTO ${t} (id,k,v) VALUES (?,?,?)${r.pick(['', dup()])}`, params: [r.pick([null, 0, k(), 12]), k(), 2] }),
      () => ({ sql: `INSERT INTO ${t} (k,v) VALUES (${k()},${said().replace(/\((id|v)\)/, '(7)')})` }),
      () => ({ sql: `UPDATE ${t} SET v=${r.pick([said(), 'v+1'])} WHERE k=${k()}` }),
      () => ({ sql: `DELETE FROM ${t} WHERE k=${k()}` }),
    );
    // (An error ends the round: MySQL's counter has moved then, nadb's has not.)
    return { ...q, ends: true, after: [`SELECT * FROM ${t} ORDER BY id`] };
  },
};
