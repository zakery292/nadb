const { target, write } = require('../lib/after');
// What a prepared statement keeps of the session it was prepared in, and what
// it takes from the one it runs in: sql_mode, the database, the character set
// and the time zone, each changed between two executes. Every pair has
// connections of its own: a driver keeps what it once prepared.
const { compare, text } = require('../lib/compare');
const MODES = ['', 'ANSI_QUOTES', 'PIPES_AS_CONCAT', 'REAL_AS_FLOAT', 'ANSI', 'STRICT_TRANS_TABLES,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO'];
const SQL = [
  ["SELECT ? || '2', 'a' || ?", ['1', 'b']], ["SELECT ? || 'it''s' x, 'a\\\\' || ?, '0' || ? || '1' FROM mod_d", ['1', '2', '3']],
  ['SELECT CONCAT(?, "dq")', ['1']], ['SELECT "k", ? FROM mod_d ORDER BY id', ['1']], ['SELECT id AS "a b", CONCAT("k", ?) FROM mod_d ORDER BY id', ['1']],
  ['SELECT id FROM mod_d WHERE k = "k" AND id > ?', [0]], ['SELECT id FROM mod_d WHERE k || ?', ['1']], ['SELECT * FROM (SELECT ? || "k", 2 FROM mod_d) q', ['1']],
  ['SELECT CAST(? AS REAL) x', ['1.1']], ['SELECT 1/0, ?', [1]], ['UPDATE mod_d SET n = 1/0 WHERE id = ?', [1]], ["UPDATE mod_d SET d = '0000-00-00' WHERE id = ?", [2]],
];
const SESSION = [
  ['USE {db}_two', 'USE {db}'], ["SET time_zone = '+05:00'", "SET time_zone = '+00:00'"], ['SET NAMES utf8mb4 COLLATE utf8mb4_bin', 'SET NAMES utf8mb4'],
  ["SET collation_connection = 'utf8mb4_unicode_ci'", 'SET NAMES utf8mb4'],
];
const OF_SESSION = [
  ['SELECT DATABASE(), ?', [1]], ['SELECT id, k FROM mod_d WHERE id > ? ORDER BY id', [0]], ['UPDATE mod_d SET n = n + 1 WHERE id = ?', [1]],
  ['SELECT HOUR(FROM_UNIXTIME(?)), @@time_zone', [86400]], ["SELECT id, t FROM mod_d WHERE t >= ? ORDER BY id", ['2024-01-01 00:00:00']],
  ["SELECT 'a' = 'A', ? = 'A', COLLATION('a'), COLLATION(?)", ['a', 'b']], ["SELECT CONCAT(?, 'x') = 'AX'", ['a']],
  ["SELECT id, 'a' = 'A', ? = 'K', k = ?, COLLATION(?) FROM mod_d ORDER BY id", ['k', 'K', 'x']], ["SELECT id FROM mod_d WHERE CONCAT(?, '') = 'K' ORDER BY id", ['k']],
  // (Only in one of the two: where MySQL refuses the prepare, the driver prepares again after the change.)
  ['SELECT * FROM mod_t WHERE id > ?', [0]], ['SELECT * FROM mod_o WHERE id > ?', [0]], ['INSERT INTO mod_t VALUES (?)', [1]], ['INSERT INTO mod_i (n) VALUES (?)', [1]], ['SELECT * FROM mod_i WHERE n = ? ORDER BY id', [1]],
];
// The same as text: PREPARE keeps the same things. (Not where MySQL refuses the PREPARE.)
const TEXT = ["PREPARE p1 FROM 'SELECT ? || ''2'', 0 || ''1'' FROM mod_d'", "PREPARE p2 FROM 'SELECT DATABASE(), k, ? = ''A'', COLLATION(''a'') FROM mod_d ORDER BY id'", "PREPARE p3 FROM 'UPDATE mod_d SET n = n + 1 WHERE id = ?'", "SET @p = 'a', @one = 1"];
const RUN = ['EXECUTE p1 USING @one', 'EXECUTE p2 USING @p', 'EXECUTE p3 USING @one'];
// A value of another kind, after a change of another table and of its own.
const V = "SELECT id, CASE n WHEN 1 THEN ? ELSE id END v FROM mod_d ORDER BY id", D = 'SELECT id, COALESCE(d, ?) v FROM mod_d ORDER BY id', L = 'SELECT id, LEAST(t, ?) v FROM mod_d ORDER BY id';
const OTHER = ['DROP TABLE IF EXISTS mod_o', 'CREATE TABLE mod_o (id INT PRIMARY KEY)'], OWN = ["ALTER TABLE mod_d COMMENT = 'x'"];
const KINDS = [...[V, D, L].flatMap((q) => [[1.5], ['2024-02-11'], ['2024-02-11 08:07:06'], ['x'], [3]].flatMap((a) => [['2024-02-11'], ['x']].flatMap((b) => [[q, a], ...OTHER, [q, b]])))];
const AFTER = 'SELECT id, k, n, d FROM {db}.mod_d UNION ALL SELECT id, k, n, d FROM {db}_two.mod_d';
const scenarios = [
  ...MODES.flatMap((a) => MODES.filter((b) => b !== a).map((b) => ({ list: SQL, from: `SET sql_mode = '${a}'`, to: `SET sql_mode = '${b}'` }))),
  { list: KINDS, from: 'SELECT 1', to: OWN[0] },
  ...SESSION.map(([to, from]) => ({ list: OF_SESSION, from, to })),
];
module.exports = {
  name: 'modes', about: 'prepared statements after a change of sql_mode, database, character set or time zone', second: true, tables: ['mod_d', 'mod_o', 'mod_i'],
  async run({ tally, opt, named, random, open }) {
    for (let s = opt.at ? opt.at[0] : 0; s < (opt.at ? opt.at[0] + 1 : scenarios.length); s++) {
      const { list, from, to } = scenarios[s];
      const steps = [from, ...TEXT, 'SET insert_id = 50', ...RUN, ...list, ...list, AFTER, to, 'SET insert_id = 70', ...RUN, ...list, ...list, AFTER, from, ...RUN, ...list, AFTER];
      const turn = steps.indexOf(to), back = steps.lastIndexOf(from);
      const [a, b] = await Promise.all(['nadb', 'mysql'].map((at) => play(steps, at, named, open)));
      for (const [i, step] of steps.entries()) {
        const sql = typeof step === 'string' ? step : step[0], at = i > back ? `${to} after the prepare, and back; ` : i > turn ? `${to} after the prepare; ` : '';
        if (opt.at) opt.log(`${sql}\n  -- nadb:  ${text(a[i])}\n  -- mysql: ${text(b[i])}`);
        await tally.judge(`${from}; ${at}${sql}`, a[i], b[i], `${s}.${i}`, random(opt.seed, 'modes', s, i));
        for (const [look, x] of a[i].tables || []) {
          await tally.read(`${from}; ${at}${sql}; ${look}`, look, x, b[i].tables.get(look), `${s}.${i}`, random(opt.seed, 'modes', s, i, look));
        }
      }
    }
  },
};
module.exports.names = true;

async function play(steps, at, named, open) {
  const c = await open(at), out = [];
  const ask = (sql, params) => c.ask(named(sql), params);
  try {
    for (const d of ['{db}', '{db}_two']) for (const sql of [`DROP TABLE IF EXISTS ${d}.mod_d`, `CREATE TABLE ${d}.mod_d (id INT PRIMARY KEY, k VARCHAR(10), n INT, d DATE, t TIMESTAMP NULL)`,
      `INSERT INTO ${d}.mod_d VALUES (1, 'k', 1, '2024-01-01', '2024-01-01 02:00:00'), (2, '${d === '{db}' ? 'one' : 'two'}', 2, NULL, '2024-05-01 02:00:00')`, `DROP TABLE IF EXISTS ${d}.mod_t, ${d}.mod_o, ${d}.mod_i`, `CREATE TABLE ${d}.mod_i (id INT PRIMARY KEY AUTO_INCREMENT, n INT)`]) await ask(sql);
    await ask('CREATE TABLE {db}.mod_o (id INT PRIMARY KEY)'); await ask('CREATE TABLE {db}_two.mod_t (id INT PRIMARY KEY)');
    for (const step of steps) {
      const [sql, params] = typeof step === 'string' ? [step] : step;
      const r = await ask(sql, params);
      out.push(r);
      // A prepare keeps its original database even after USE.
      const table = sql.startsWith('EXECUTE p3 ') ? 'mod_d' : write(sql) && target(sql);
      if (table) {
        r.tables = new Map();
        for (const db of ['{db}', '{db}_two']) {
          const look = `SELECT * FROM ${db}.${table} ORDER BY id`;
          r.tables.set(look, await ask(look));
        }
      }
    }
  } finally { c.close(); }
  return out;
}
