const { write } = require('../lib/after');
// What a prepared SET leaves in the session: each one named (PREPARE) and
// binary, run after the session has changed since the prepare, and again after
// it changed once more. Asked for afterwards: every setting that nadb has.
// And what was prepared while no database was chosen, or one that is gone.
const { Server } = require('../lib/server');

const VARS = ['autocommit', 'sql_mode', 'time_zone', 'collation_connection', 'character_set_client', 'character_set_connection', 'character_set_results', 'foreign_key_checks', 'transaction_isolation', 'transaction_read_only',
  'group_concat_max_len', 'sql_select_limit', 'sql_safe_updates', 'max_execution_time', 'sql_notes', 'max_error_count', 'lc_time_names', 'default_week_format', 'div_precision_increment', 'innodb_lock_wait_timeout', 'lock_wait_timeout',
  'cte_max_recursion_depth', 'insert_id', 'last_insert_id', 'unique_checks'];
const STATE = [`SELECT DATABASE() db, 'A' = 'a' same, COLLATION('a') coll, LAST_INSERT_ID() last, @a a, @b b, COLLATION(@a) ca, 1/3 third, MONTHNAME('2024-05-01') m, ${VARS.map((v) => `@@${v} ${v}`).join(', ')}`, "SELECT 'x' || 'y' p, LEFT(NOW(), 4) = '2024' then_"];
const SETS = [
  'NAMES utf8mb4 COLLATE utf8mb4_bin', 'NAMES utf8mb4', "NAMES 'utf8mb4'", 'NAMES DEFAULT', 'NAMES utf8mb4 COLLATE utf8mb4_general_ci', 'NAMES nope', 'NAMES latin1 COLLATE utf8mb4_bin', 'CHARACTER SET utf8mb4', 'CHARSET utf8mb4', 'CHARACTER SET DEFAULT',
  'collation_connection = utf8mb4_bin', '@@session.collation_connection = utf8mb4_bin', '@@collation_connection = "utf8mb4_general_ci"', 'collation_connection = DEFAULT', 'collation_connection = nope', 'collation_connection = @@collation_connection',
  'character_set_client = utf8mb4', 'character_set_results = utf8mb4', 'character_set_connection = utf8mb4',
  "NAMES utf8mb4 COLLATE utf8mb4_bin, @a = 'a' = 'A'", "@a = 'a' = 'A', NAMES utf8mb4 COLLATE utf8mb4_bin", "collation_connection = utf8mb4_bin, @a = 'a' = 'A', @b = COLLATION('a')", "@a = COLLATION('a'), collation_connection = utf8mb4_bin", "collation_connection = utf8mb4_bin, sql_mode = 'nope'", "sql_mode = '', collation_connection = nope",
  "@a = 'a', @b = 'a' = 'A'", '@a = @@collation_connection, @b = COLLATION(@@collation_connection)', '@a = DATABASE(), @b = (SELECT v FROM pre_t WHERE id = 1)', '@a = (SELECT v FROM nope)', '@a := @a + 1', '@a = 1, @b = @a', '@a = LAST_INSERT_ID(9)', '@a = 1 / 3', "@a = 'x' || 'y'",
  "sql_mode = ''", "sql_mode = 'ANSI'", 'sql_mode = DEFAULT', "sql_mode = CONCAT(@@sql_mode, ',PIPES_AS_CONCAT')", "SESSION sql_mode = 'NO_ZERO_DATE'", "sql_mode = 'nope'",
  'autocommit = 0', 'autocommit = 1', 'autocommit = 7', '@@autocommit = OFF', "time_zone = '+02:00'", 'time_zone = DEFAULT', "time_zone = 'nope'", 'timestamp = 1714521600', 'timestamp = DEFAULT', 'foreign_key_checks = 0', 'unique_checks = 0',
  'group_concat_max_len = 5', 'sql_select_limit = 1', 'sql_select_limit = DEFAULT', 'sql_safe_updates = 1', 'max_execution_time = 9000', 'sql_notes = 0', 'max_error_count = 3', "lc_time_names = 'de_DE'", 'default_week_format = 3', 'div_precision_increment = 7',
  'innodb_lock_wait_timeout = 7', 'lock_wait_timeout = 7', 'cte_max_recursion_depth = 7', 'insert_id = 77', 'last_insert_id = 77', 'nope = 1',
  'SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED', 'SESSION TRANSACTION READ ONLY', 'TRANSACTION READ ONLY', "transaction_isolation = 'READ-COMMITTED'", '@@transaction_read_only = 1',
].map((s) => 'SET ' + s);
// Others that change the session.
const OTHERS = ['USE {db}_pre', "INSERT INTO pre_t (v) VALUES ('n')", 'SELECT LAST_INSERT_ID(33)', "SELECT 'q', 'a' = 'A' INTO @a, @b", "SELECT @a := 'k'", "UPDATE pre_t SET v = 'z' WHERE id = LAST_INSERT_ID(1)", 'SELECT nope', 'START TRANSACTION', 'COMMIT', 'ROLLBACK',
  'CREATE TEMPORARY TABLE pre_x (id INT)', 'SELECT 1; SET @a = 1'];
// What reads the database that is chosen.
const READS = ['SELECT DATABASE() AS d', 'SELECT DATABASE() AS d, v FROM {db}.pre_t', 'SELECT SCHEMA() IS NULL AS d', 'SELECT v FROM pre_t', 'SELECT id FROM {db}.pre_t WHERE v = (SELECT MIN(v) FROM pre_t)', 'SELECT pre_t.v FROM {db}.pre_t', 'SELECT 1 AS one',
  'INSERT INTO pre_t (v) VALUES (DATABASE())', 'UPDATE pre_t SET v = DATABASE()', 'UPDATE {db}.pre_t SET v = IFNULL(DATABASE(), \'none\')', 'DELETE FROM pre_t', 'CREATE TABLE pre_y (id INT)', 'DROP TABLE IF EXISTS pre_y', 'ALTER TABLE pre_t ADD COLUMN w INT', 'TRUNCATE TABLE pre_t', 'CREATE VIEW pre_w AS SELECT 1 a',
  'SELECT @@collation_connection c, @@sql_mode m, @@character_set_connection s', 'SHOW TABLES', "SHOW TABLES LIKE 'pre%'", 'SHOW COLUMNS FROM pre_t', 'SHOW CREATE TABLE pre_t', 'DESCRIBE pre_t', "SELECT COUNT(*) AS n FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'pre_t'", 'WITH q AS (SELECT DATABASE() d) SELECT d FROM q', 'SET @a = DATABASE()', 'SET @b = (SELECT MIN(v) FROM pre_t)'];
// With a value of its own.
const GIVEN = [['SET @a = ?', ['a']], ["SET @a = ? = 'A', @b = COLLATION(?)", ['a', 'a']], ['SET NAMES ?', ['utf8mb4']], ['SET collation_connection = ?', ['utf8mb4_bin']], ['SET sql_mode = ?', ['ANSI']], ['SET time_zone = ?', ['+03:00']], ['SET autocommit = ?', [0]], ['SET sql_select_limit = ?', [1]]];
const GIVEN_READS = [['SELECT DATABASE() AS d, ? AS x', ['a']], ['SELECT id, DATABASE() AS d FROM {db}.pre_t WHERE v = ?', ['one']], ['SELECT id FROM pre_t WHERE v = ?', ['one']], ['SELECT id FROM {db}.pre_t WHERE id = ?', ['1']]];
// What the session is at the prepare, at the run, and at the second one.
const GENERAL = 'SET NAMES utf8mb4 COLLATE utf8mb4_general_ci', BIN = 'SET NAMES utf8mb4 COLLATE utf8mb4_bin', AI = 'SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci', NONE = 'SELECT 0';
const ALTER = 'ALTER TABLE {db}.pre_t MODIFY v VARCHAR(12)';
const TURNS = [[AI, AI, AI], [AI, GENERAL, BIN], [BIN, AI, AI], ['USE {db}', 'USE {db}_pre', 'USE {db}'], ["SET sql_mode = ''", "SET sql_mode = 'ANSI,STRICT_TRANS_TABLES'", 'SET sql_mode = DEFAULT']];
const PLACES = [[NONE, NONE, 'USE {db}'], [NONE, 'USE {db}', 'USE {db}_pre'], [NONE, 'USE {db}', ALTER], ['USE {db}', 'USE {db}_pre', ALTER], ['USE {db}_pre', 'DROP DATABASE {db}_pre', 'USE {db}'], ['USE {db}_pre', 'DROP DATABASE {db}_pre', 'CREATE DATABASE {db}_pre']];
// Its table, a column, or the database of the prepare goes, it is run in
// another database that has the table too, what is gone is put back, and it is
// run again: which database does it write?
const MADE = ["CREATE TABLE {d}.pre_t (id INT PRIMARY KEY AUTO_INCREMENT, v VARCHAR(20))", "INSERT INTO {d}.pre_t VALUES (1, 'anew')"];
const LOST = [[['DROP TABLE {d}.pre_t'], MADE], [['ALTER TABLE {d}.pre_t RENAME COLUMN v TO w'], ['ALTER TABLE {d}.pre_t RENAME COLUMN w TO v']], [['DROP DATABASE {d}'], ['CREATE DATABASE {d}', ...MADE]],
  [["SET sql_mode = 'ANSI'"], ['SET sql_mode = DEFAULT']], [['RENAME TABLE {d}.pre_t TO {d}.pre_y', 'CREATE TABLE {d}.pre_t (id INT PRIMARY KEY)'], ['DROP TABLE {d}.pre_t', 'RENAME TABLE {d}.pre_y TO {d}.pre_t']]];
const WRITES = [["UPDATE pre_t SET v = CONCAT(v, '+') WHERE id = 1", []], ["UPDATE pre_t SET v = CONCAT(v, ?) WHERE id = ?", ['+', 1]], ["INSERT INTO pre_t (v) VALUES ('new')", []], ['INSERT INTO pre_t (v) VALUES (?)', ['new']], ["DELETE FROM pre_t WHERE v LIKE '%n%'", []], ['DELETE FROM pre_t WHERE id = ?', [1]], ['SELECT v, DATABASE() d FROM pre_t', []],
  ['REPLACE INTO pre_t SELECT id, UPPER(v) FROM pre_t', []], ["INSERT INTO {db}.pre_t (v) SELECT MIN(v) FROM pre_t", []]];
const BOTH = ['SELECT * FROM {db}.pre_t ORDER BY id', 'SELECT * FROM {db}_pre.pre_t ORDER BY id', 'SELECT DATABASE() AS d'];
const swap = (list, d) => list.map((q) => q.replaceAll('{d}', d));
const lost = WRITES.flatMap((w) => LOST.flatMap(([gone, back]) => [['{db}', '{db}_pre'], ['{db}_pre', '{db}']].flatMap(([d, other]) => [false, true].map((before) => [w, [`USE ${d}`, [`USE ${other}`, ...swap(gone, d)], swap(back, d)], BOTH, before]))));
const rows = (list) => list.map((s) => (Array.isArray(s) ? s : [s, []]));
const ALL = [...rows([...SETS, ...OTHERS, ...GIVEN]).flatMap((s) => TURNS.map((t) => [s, t, STATE])), ...rows([...READS, ...GIVEN_READS]).flatMap((s) => PLACES.map((t) => [s, t, ['SELECT DATABASE() AS d, @a, @b', 'SELECT * FROM {db}.pre_t']])), ...lost];

module.exports = {
  name: 'presets', about: 'what a prepared SET leaves in the session; statements prepared with no database chosen', tables: ['pre_t', 'pre_y'],
  async run({ tally, opt, named: all, random }) {
    // (A database of its own: it drops it, and the parts that run beside it use {db}.)
    const named = (q) => all(q.replaceAll('{db}', '{db}_own'));
    for (const [n, [[sql, vals], turn, after, before]] of ALL.entries()) for (const [w, way] of ['named', 'binary'].entries()) {
      const place = `${n}.${w}`;
      if (opt.at && opt.at.join('.') !== place) continue;
      const [a, b] = await Promise.all(['nadb', 'mysql'].map((at) => play(sql, vals, turn, after, before, way, at, named, opt)));
      // (Refused by one of them at the prepare: then there is nothing to run.)
      const refused = (l) => !!l[0][1].error;
      for (let i = 0; i < (refused(a) || refused(b) ? 1 : b.length); i++) {
        const what = `${way}: ${turn[0]}; prepare ${sql}${vals.length ? ' with ' + JSON.stringify(vals) : ''}; ${[turn[1]].flat().join('; ')}; ${before ? 'run once before; ' : ''}${b[i][0]}`;
        if (opt.at) opt.log(`${what}\n  -- nadb:  ${text(a[i])}\n  -- mysql: ${text(b[i])}`);
        await tally.judge(what, a[i][1], b[i][1], place, random(opt.seed, 'presets', n, w, i), undefined, b[i][2]);
      }
    }
  },
};
module.exports.names = true;
const text = (x) => JSON.stringify(x[1]).slice(0, 1500);

async function play(sql, vals, turn, after, before, way, at, named, opt) {
  const c = await new Server(at, opt[at], undefined).open(), out = [];
  const ask = (q, v) => c.ask(named(q), v);
  try {
    for (const q of ['CREATE DATABASE IF NOT EXISTS {db}', 'CREATE DATABASE IF NOT EXISTS {db}_pre', 'DROP VIEW IF EXISTS {db}.pre_w, {db}_pre.pre_w', 'DROP TABLE IF EXISTS {db}.pre_t, {db}_pre.pre_t, {db}.pre_y, {db}_pre.pre_y', 'CREATE TABLE {db}.pre_t (id INT PRIMARY KEY AUTO_INCREMENT, v VARCHAR(20))', "INSERT INTO {db}.pre_t VALUES (1, 'one')", 'CREATE TABLE {db}_pre.pre_t LIKE {db}.pre_t', "INSERT INTO {db}_pre.pre_t VALUES (1, 'two')",
      ...(after === STATE ? ['USE {db}'] : []), 'SET sql_mode = DEFAULT, @a = 5, @b = NULL', turn[0]]) await ask(q);
    let run;
    if (way === 'named') {
      out.push(['PREPARE', await ask(`PREPARE p FROM '${sql.replaceAll("'", "''")}'`)]);
      if (vals.length) await ask(`SET ${vals.map((_, i) => `@p${i} = ?`)}`, vals);
      run = () => ask(`EXECUTE p${vals.length ? ' USING ' + vals.map((_, i) => `@p${i}`) : ''}`);
    } else {
      const st = await c.conn.prepare({ sql: named(sql), rowsAsArray: true }).catch((e) => e);
      out.push(['the prepare', st.errno ? { error: st.errno, message: st.message } : { done: 'ok' }]);
      run = () => (st.errno ? { done: 'was refused' } : c.run(st, vals));
    }
    const tables = write(sql) ? BOTH.slice(0, 2) : [];
    if (before) {
      out.push(['the run before', await run()]);
      for (const q of tables) out.push(['before, then ' + q, await ask(q), q]);
    }
    for (const [i, now] of [turn[1], turn[2]].entries()) {
      for (const q of [now].flat()) await ask(q);
      out.push([`run ${i + 1}`, await run()]);
      for (const q of new Set([...after, ...tables])) out.push([`run ${i + 1}, then ${q.length > 200 ? 'the session' : q}`, await ask(q), tables.includes(q) && q]);
    }
  } finally {
    await ask('DROP VIEW IF EXISTS {db}.pre_w');
    await ask('DROP DATABASE IF EXISTS {db}_pre');
    await ask('DROP DATABASE IF EXISTS {db}');
    c.close();
  }
  return out;
}
