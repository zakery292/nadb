// What a server says of a statement's columns in its answer to COM_STMT_PREPARE, beside MySQL.
// A program of the C client library fetches rows only if that answer names columns; told 0, its next command finds
// them in its way (2014, "Commands out of sync"). Run only against throwaway servers: it makes a database of its own.
//   node prepare-columns.js NADB_HOST:PORT MYSQL_HOST:PORT [--all]
// Ends with 1 if a number or a name of columns differs from MySQL, if an execute sends another number than its prepare
// said, or if an error at the prepare is another one. Types, lengths and flags that differ are counted, and listed with --all.
'use strict';
const mysql = require('mysql2/promise');
const { parse, address } = require('./lib/args');

const USAGE = 'node prepare-columns.js NADB_HOST:PORT MYSQL_HOST:PORT [--all]';
const DB = 'prepare_columns';
const SETUP = [
  `DROP DATABASE IF EXISTS ${DB}`, `CREATE DATABASE ${DB}`, `USE ${DB}`,
  `CREATE TABLE t (id INT NOT NULL AUTO_INCREMENT PRIMARY KEY, k INT UNSIGNED NOT NULL DEFAULT 0, big BIGINT, tiny TINYINT(1), de DECIMAL(10,2), f FLOAT, d DOUBLE, c CHAR(120) NOT NULL DEFAULT '', v VARCHAR(40), tx TEXT, lt LONGTEXT,
    bl BLOB, vb VARBINARY(16), e ENUM('a','b'), s SET('x','y'), j JSON, da DATE, ti TIME(3), dt DATETIME(6), ts TIMESTAMP NULL, y YEAR, b BIT(5), KEY k (k), UNIQUE KEY v (v))`,
  'CREATE TABLE u (id INT PRIMARY KEY, t_id INT, name VARCHAR(20) NOT NULL, at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP)',
  'CREATE TABLE empty_one (a INT, b VARCHAR(5))',
  "INSERT INTO t (k, big, tiny, de, f, d, c, v, tx, lt, bl, vb, e, s, j, da, ti, dt, ts, y, b) VALUES (1, 2, 1, 1.5, 1.5, 2.5, 'c', 'v', 'tx', 'lt', 'bl', 'vb', 'a', 'x', '{\"a\":1}', '2024-01-02', '01:02:03.5', '2024-01-02 03:04:05.6', '2024-01-02 03:04:05', 2024, 3), (2, 3, 0, 2.5, 2.5, 3.5, 'd', 'w', NULL, NULL, NULL, NULL, 'b', 'x,y', '[1]', NULL, NULL, NULL, NULL, NULL, NULL)",
  "INSERT INTO u (id, t_id, name) VALUES (1, 1, 'one'), (2, 1, 'two')",
  'CREATE VIEW w AS SELECT id, v AS other, k + 1 AS more FROM t',
  "SET @a = 5, @b = 'text'",
];
// [statement, values of an execute] (no values: none is needed)
const LIST = [
  // A table's columns
  ['SELECT c FROM t WHERE id = ?', [1]], ['SELECT c FROM t WHERE id BETWEEN ? AND ?', [1, 2]], ['SELECT SUM(k) FROM t WHERE id BETWEEN ? AND ?', [1, 2]],
  ['SELECT c FROM t WHERE id BETWEEN ? AND ? ORDER BY c', [1, 2]], ['SELECT DISTINCT c FROM t WHERE id BETWEEN ? AND ? ORDER BY c', [1, 2]],
  ['SELECT id, k, c FROM t WHERE k IN (?, ?, ?)', [1, 2, 3]], ['SELECT * FROM t'], ['SELECT * FROM t WHERE id = ?', [1]], ['SELECT t.*, u.name FROM t JOIN u ON u.t_id = t.id WHERE u.id > ?', [0]],
  ['SELECT * FROM t LEFT JOIN u ON u.t_id = t.id'], ['SELECT * FROM t NATURAL JOIN u'], ['SELECT * FROM t JOIN u USING (id)'], ['SELECT * FROM w'], ['SELECT other x, more FROM w WHERE id = ?', [1]], ['SELECT * FROM empty_one'],
  ['TABLE u'], ['TABLE u ORDER BY id LIMIT 1'], ['SELECT id FROM t LIMIT ?', [1]], ['SELECT id FROM t LIMIT ? OFFSET ?', [1, 1]], ['SELECT id FROM t FOR UPDATE'], ['SELECT SQL_CALC_FOUND_ROWS id FROM t LIMIT 1'], ['(SELECT id FROM t)'], ['/* a */ SELECT id FROM t'],
  ['SELECT id AS `the id`, v AS "v v" FROM t'], ['SELECT t.id, prepare_columns.t.v FROM prepare_columns.t'], ['SELECT id FROM t PARTITION (p0)'],
  // Computed
  ['SELECT 1'], ["SELECT 'a'"], ['SELECT 1.5, 1e3, NULL, TRUE, -1, 18446744073709551615'], ['SELECT ?', [1]], ['SELECT ? AS x, ? + 1, CONCAT(?, 1)', [1, 2, 'a']], ['SELECT id + ?, de * ?, d / ? FROM t', [1, 2, 3]], ['SELECT COALESCE(v, ?), IFNULL(k, ?), IF(?, 1, 2) FROM t', ['a', 1, 1]],
  ['SELECT COUNT(*) FROM t'], ['SELECT COUNT(*) n, MIN(id), MAX(v), AVG(de), AVG(k), SUM(f), SUM(de), GROUP_CONCAT(v), BIT_OR(k), STD(k) FROM t'], ['SELECT e, COUNT(*) FROM t GROUP BY e HAVING COUNT(*) > ?', [0]], ['SELECT e, SUM(k) FROM t GROUP BY e WITH ROLLUP'],
  ['SELECT NOW(), CURDATE(), CURTIME(), UTC_TIMESTAMP(3), UNIX_TIMESTAMP()'], ['SELECT DATE_ADD(da, INTERVAL ? DAY), DATE(dt), YEAR(da), DATE_FORMAT(dt, ?), DATEDIFF(da, ?) FROM t', [1, '%Y', '2024-01-01']],
  ['SELECT UPPER(v), LENGTH(c), SUBSTRING(c, ?, ?), LEFT(v, 2), HEX(bl), CRC32(v), REPLACE(c, ?, ?) FROM t', [1, 2, 'a', 'b']], ["SELECT j->'$.a', j->>'$.a', JSON_EXTRACT(j, ?), JSON_OBJECT('a', k), JSON_ARRAY(1, ?), JSON_LENGTH(j) FROM t", ['$.a', 1]],
  ['SELECT CAST(? AS SIGNED), CAST(? AS DECIMAL(10,3)), CAST(? AS CHAR(5)), CAST(? AS DATE), CAST(? AS DATETIME(2)), CAST(? AS BINARY(3)), CAST(? AS JSON)', [1, 1, 'a', '2024-01-01', '2024-01-01', 'a', '1']],
  ['SELECT CASE WHEN k > ? THEN v ELSE ? END, CASE k WHEN 1 THEN 1.5 ELSE 2 END FROM t', [1, 'z']], ['SELECT k > ?, v LIKE ?, v IS NULL, NOT k, k & 1, k << 2, -k, ~k, k DIV 2, k % 2, k / 2 FROM t', [1, 'v%']], ['SELECT GREATEST(k, ?), LEAST(de, ?), NULLIF(v, ?), ROUND(de, 1), FLOOR(d), ABS(k) FROM t', [1, 1, 'a']],
  ['SELECT RAND(), UUID(), PI(), VERSION(), DATABASE(), USER(), CONNECTION_ID(), LAST_INSERT_ID(), ROW_COUNT(), FOUND_ROWS()'], ['SELECT @a, @b, @none'], ['SELECT @x := 1, @y := ?', [3]], ['SELECT @@version, @@autocommit, @@sql_mode, @@session.time_zone, @@max_allowed_packet'], ['SELECT @@explain_format, @@local_infile'],
  ['SELECT SLEEP(0), BENCHMARK(1, 1)'], ["SELECT GET_LOCK('prepcols', 0), IS_FREE_LOCK('prepcols'), RELEASE_LOCK('prepcols')"], ['SELECT 1/0, LOG(0), SQRT(-1)'], ['SELECT 1 FROM DUAL WHERE ?', [1]],
  // Subqueries, derived tables, WITH, UNION, VALUES, windows
  ['SELECT (SELECT MAX(id) FROM u), EXISTS (SELECT 1 FROM u WHERE id = ?) FROM t', [1]], ['SELECT * FROM (SELECT id, v FROM t WHERE id > ?) x', [0]], ['SELECT * FROM (SELECT 1 a, ? b) x', ['q']], ['SELECT x.n FROM (SELECT COUNT(*) n FROM t GROUP BY e) x'], ['SELECT id FROM t WHERE id IN (SELECT t_id FROM u WHERE name = ?)', ['one']],
  ['SELECT * FROM t x JOIN LATERAL (SELECT name FROM u WHERE u.t_id = x.id LIMIT 1) y ON TRUE'],
  ['WITH q AS (SELECT id, v FROM t) SELECT * FROM q WHERE id = ?', [1]], ['WITH q (a, b) AS (SELECT id, v FROM t) SELECT b, a FROM q'], ['WITH RECURSIVE n AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n WHERE i < ?) SELECT i FROM n', [5]], ['WITH RECURSIVE n AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n WHERE i < 900) SELECT COUNT(*) FROM n'],
  ['SELECT id FROM t UNION SELECT id FROM u'], ['SELECT id, v FROM t UNION ALL SELECT ?, ?', [1, 'a']], ['SELECT 1 UNION SELECT 2.5'], ["SELECT 1 a UNION SELECT 'b'"], ['(SELECT v FROM t) UNION (SELECT name FROM u) ORDER BY 1 LIMIT 2'], ['SELECT id FROM t INTERSECT SELECT id FROM u'], ['SELECT id FROM t EXCEPT SELECT id FROM u'],
  ["VALUES ROW(1, 'a'), ROW(2, 'b')"], ['VALUES ROW(?, ?)', [1, 2]], ['SELECT id, ROW_NUMBER() OVER (ORDER BY id) r, SUM(k) OVER w, LAG(v, ?) OVER w, RANK() OVER w FROM t WINDOW w AS (PARTITION BY e ORDER BY id)', [1]], ["SELECT * FROM JSON_TABLE('[1,2]', '$[*]' COLUMNS (a INT PATH '$')) x"],
  // No rows
  ['INSERT INTO u (id, name) VALUES (?, ?)', [10, 'x']], ['INSERT INTO empty_one SELECT id, LEFT(v, 5) FROM t'], ['REPLACE INTO u (id, name) VALUES (10, ?)', ['y']], ['UPDATE u SET name = ? WHERE id = 10', ['z']], ['DELETE FROM u WHERE id = ?', [10]], ['WITH q AS (SELECT 10 a) DELETE FROM u WHERE id IN (SELECT a FROM q)'],
  ['CREATE TABLE made (a INT)'], ['CREATE TABLE made2 AS SELECT * FROM u'], ['ALTER TABLE made ADD b INT'], ['TRUNCATE TABLE made'], ['DROP TABLE made, made2'], ['SET @c = ?', [1]], ['DO 1'], ['COMMIT'], ['ROLLBACK'], ['SELECT id INTO @i FROM t WHERE id = ?', [1]], ['SELECT 1, 2 INTO @p, @q'],
  // SHOW, EXPLAIN and the like
  ['SHOW TABLES'], ['SHOW FULL TABLES'], ["SHOW TABLES LIKE 't%'"], ['SHOW DATABASES'], ['SHOW COLUMNS FROM t'], ['SHOW FULL COLUMNS FROM t'], ['DESCRIBE t'], ['SHOW INDEX FROM t'], ['SHOW CREATE TABLE t'], ['SHOW CREATE VIEW w'], ['SHOW CREATE DATABASE prepare_columns'],
  ["SHOW VARIABLES LIKE 'version'"], ["SHOW GLOBAL VARIABLES LIKE 'version'"], ["SHOW STATUS LIKE 'Threads_connected'"], ['SHOW PROCESSLIST'], ['SHOW FULL PROCESSLIST'], ['SHOW TABLE STATUS'], ["SHOW TABLE STATUS LIKE 't'"], ['SHOW TRIGGERS'], ['SHOW PROCEDURE STATUS'], ['SHOW ENGINES'], ['SHOW COLLATION'], ['SHOW CHARACTER SET'], ['SHOW PLUGINS'], ['SHOW PRIVILEGES'], ['SHOW GRANTS'], ['SHOW EVENTS'],
  ['EXPLAIN SELECT * FROM t'], ['EXPLAIN FORMAT=TRADITIONAL SELECT * FROM t WHERE id = ?', [1]], ['EXPLAIN FORMAT=JSON SELECT * FROM t'], ['EXPLAIN FORMAT=TREE SELECT 1'], ['EXPLAIN UPDATE u SET name = 1 WHERE id = 1'],
  ['ANALYZE TABLE t'], ['OPTIMIZE TABLE t'], ['CHECKSUM TABLE t'], ['REPAIR TABLE t'],
  ['SELECT TABLE_NAME, TABLE_ROWS FROM information_schema.TABLES WHERE TABLE_SCHEMA = ?', [DB]], ['SELECT COLUMN_NAME, DATA_TYPE, CHARACTER_MAXIMUM_LENGTH FROM information_schema.COLUMNS WHERE TABLE_NAME = ?', ['t']],
  ['CALL nothing_here()'], ['SHOW OPEN TABLES'], ['SHOW FUNCTION STATUS'], ['SHOW CREATE USER root@localhost'], ['SHOW BINARY LOGS'],
  // Errors that are of the statement
  ['SELECT nope'], ['SELECT nope FROM t'], ['SELECT id FROM t WHERE nope = ?', [1]], ['SELECT id FROM t ORDER BY nope'], ['SELECT x.id FROM t'], ['SELECT id FROM t, u'], ['SELECT 1 FROM t, t'], ['SELECT id FROM missing'], ['SELECT * FROM missing.t'], ['SELECT 1 UNION SELECT 1, 2'], ['SELECT * FROM (SELECT id, id FROM t) x'], ['SELECT (SELECT 1, 2)'], ['SELECT no_such_function(1)'],
];

// Different in another way, and why.
const KNOWN = {
  'SELECT @x := 1, @y := ?': 'the title of an assigned parameter is its value, also when it runs',
  'SELECT * FROM missing.t': '1146 for a table of a database that is not there, MySQL 1049',
};

const shape = (c) => ({ type: c.columnType, flags: typeof c.flags === 'number' ? c.flags : 0, length: c.columnLength, decimals: c.decimals, charset: c.characterSet });

async function open(at) {
  const conn = await mysql.createConnection({ ...at, dateStrings: true, multipleStatements: false });
  for (const q of SETUP) await conn.query(q);
  return conn;
}

/** The prepare's answer and how many columns an execute sends after it. */
async function look(conn, [sql, values]) {
  let st;
  try { st = await conn.prepare(sql); } catch (e) { return { error: e.errno, message: e.message }; }
  const columns = (st.statement.columns || []).map((c) => ({ name: c.name, ...shape(c) }));
  let ran, moved = [];
  try { const [rows, fields] = await st.execute(values || []); ran = Array.isArray(rows) ? (fields || []).length : 0; if (ran) moved = (fields || []).filter((f, i) => columns[i] && f.columnType !== columns[i].type).map((f) => f.name); } catch (e) { ran = `E${e.errno}`; }
  await st.close();
  return { columns, ran, moved };
}

(async () => {
  const { words, opt, stop } = parse(process.argv.slice(2), { flags: ['all'], usage: USAGE });
  if (words.length !== 2) stop('Two servers are needed.');
  const password = process.env.MYSQL_PWD;
  const nadb = await open(address(words[0], 'root', process.env.NADB_PASSWORD)), my = await open(address(words[1], 'root', password));
  let bad = 0, exact = 0, loose = 0, refused = 0;
  const known = [];
  for (const one of LIST) {
    const a = await look(nadb, one), b = await look(my, one);
    const say = (what) => { if (KNOWN[one[0]]) { known.push(`${one[0]}: ${KNOWN[one[0]]}`); refused++; return; } console.log(`DIFFERS ${one[0].slice(0, 150)}\n  ${what}`); bad++; };
    // An execute must send what its prepare said, unless MySQL names none there either (0: EXPLAIN, SHOW CREATE, ANALYZE).
    const later = (x) => x.columns && x.columns.length === 0 && x.ran > 0;
    if (a.columns && typeof a.ran === 'number' && a.ran !== a.columns.length && !(later(a) && later(b))) { say(`the prepare said ${a.columns.length} columns, the execute sent ${a.ran}`); continue; }
    if (a.error || b.error) {
      if (a.error === b.error) { exact++; continue; }
      // What nadb does not have is refused at one of the two, and told in docs/10: no wrong number of columns.
      if (a.error === 1235 || a.error === 1064 || String(a.ran).startsWith('E')) { known.push(`${one[0].slice(0, 110)}: nadb ${a.error || 'prepared, then ' + a.ran}, MySQL ${b.error || b.columns.length + ' columns'}`); refused++; continue; }
      say(`nadb ${a.error ? `${a.error} ${a.message}` : `${a.columns.length} columns, ran ${a.ran}`} | MySQL ${b.error ? `${b.error} ${b.message}` : `${b.columns.length} columns, ran ${b.ran}`}`);
      continue;
    }
    const names = (x) => x.columns.map((c) => c.name).join(', ');
    if (a.columns.length !== b.columns.length || names(a) !== names(b)) {
      if (String(a.ran).startsWith('E')) { known.push(`${one[0].slice(0, 110)}: nadb ${a.ran} when it runs, ${a.columns.length} columns; MySQL ${b.columns.length}`); refused++; continue; }
      say(`nadb ${a.columns.length} (${names(a)})\n  MySQL ${b.columns.length} (${names(b)})`);
      continue;
    }
    if (opt.all && a.moved.length) console.log(`execute ${one[0].slice(0, 110)}: nadb sends another type for ${a.moved.join(', ')}${b.moved.length ? `; MySQL for ${b.moved.join(', ')}` : ''}`);
    const off = a.columns.map((c, i) => [c, b.columns[i]]).filter(([x, y]) => JSON.stringify(x) !== JSON.stringify(y));
    if (!off.length) { exact++; continue; }
    loose++;
    if (opt.all) for (const [x, y] of off) console.log(`type ${one[0].slice(0, 70)} [${x.name.slice(0, 30)}] ${['type', 'flags', 'length', 'decimals', 'charset'].filter((k) => x[k] !== y[k]).map((k) => `${k} ${x[k]}/${y[k]}`).join(' ')}`);
  }
  if (opt.all) known.forEach((k) => console.log(`refused ${k}`));
  await nadb.query(`DROP DATABASE ${DB}`); await my.query(`DROP DATABASE ${DB}`);
  await nadb.end(); await my.end();
  console.log(`prepare columns: ${LIST.length} statements, ${exact} the same as MySQL in everything, ${loose} in number and names, ${refused} that nadb refuses or is known for, ${bad} different`);
  process.exit(bad ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
