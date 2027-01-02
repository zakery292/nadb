// Stored functions on nadb and on MySQL 9.7.4 (docs/21-functions.md section 7): a fixed list of ordinary uses. Each
// statement is sent to both; the answer (rows with their titles, rows changed, warnings, or the error's number, state
// and text) and then every table are compared. What can be prepared is sent prepared as well.
//   node compat/functions.js NADB_PORT MYSQL_PORT [part of a name]
// Makes and drops the database nadb_functions on both (or the one named in DB). Ends with 1 at any difference.
'use strict';
const mysql = require('mysql2/promise');
const DB = process.env.DB || 'nadb_functions';
const T = ['CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, x INT, s VARCHAR(20), d DATE, n DECIMAL(10,2), KEY (x), KEY (d))',
  "INSERT INTO t (x, s, d, n) VALUES (1,'a','2026-01-01',1.50),(2,'b','2026-02-01',2.25),(3,'C',NULL,NULL),(NULL,'é','2026-04-01',0.01)"];
const F = (params, returns, body, name = 'f') => `CREATE FUNCTION ${name}(${params}) RETURNS ${returns} ${body}`;
const one = (name, fn, calls, more = []) => [name, [...T, ...[].concat(fn), ...more], calls];
const PLUS = F('v INT', 'INT', 'DETERMINISTIC RETURN v + 1');
const COUNT = F('', 'INT', 'READS SQL DATA BEGIN DECLARE c INT; SELECT COUNT(*) INTO c FROM t; RETURN c; END', 'rows_');
const UP = F('v VARCHAR(20)', 'VARCHAR(30)', "NO SQL RETURN CONCAT(UPPER(v), '!')", 'up');
const list = [
  one('in a select list', [PLUS, UP], ['SELECT f(1), f (2), F(3), `f`(4), ' + DB + '.f(5)', 'SELECT f(x), up(s) FROM t ORDER BY id', 'SELECT f(x) AS y, f(x) + 1, f(f(x)) FROM t ORDER BY id', 'SELECT f(NULL), up(NULL)', 'SELECT f(1) FROM t WHERE id > 99', 'SELECT f(2) / 2, f(2) * 1.5, -f(2), f(2) = 3, NOT f(0)', "SELECT CONCAT(f(1), ':', up('q')), COALESCE(f(NULL), 7)", ['SELECT f(?), up(?)', [4, 'z']], ['SELECT id FROM t WHERE f(x) = ? ORDER BY id', [3]]]),
  one('in WHERE, ON, ORDER BY', [PLUS, UP], ['SELECT id FROM t WHERE f(x) = 3', 'SELECT id FROM t WHERE x = f(1)', 'SELECT id FROM t WHERE x BETWEEN f(0) AND f(1) ORDER BY id', 'SELECT id FROM t WHERE f(x) IS NULL', "SELECT id FROM t WHERE up(s) LIKE 'A%'", "SELECT id FROM t WHERE up(s) = 'c!'", 'SELECT id FROM t WHERE f(x) IN (2, 4) ORDER BY id', 'SELECT id FROM t ORDER BY f(x) DESC, id', 'SELECT a.id, b.id FROM t a JOIN t b ON b.x = f(a.x) ORDER BY 1', 'SELECT a.id, b.id FROM t a LEFT JOIN t b ON b.x = f(a.x) ORDER BY 1', 'SELECT id FROM t WHERE x = f(1) OR x = f(2) ORDER BY id', 'SELECT id FROM t WHERE f(1) = 2 AND x > 1 ORDER BY id', 'SELECT id FROM t ORDER BY id LIMIT 2']),
  one('with groups', PLUS, ['SELECT SUM(f(x)), f(SUM(x)), f(COUNT(*)) FROM t', 'SELECT f(x), COUNT(*) FROM t GROUP BY f(x) ORDER BY 1', 'SELECT x, f(x) FROM t GROUP BY x ORDER BY 1', 'SELECT x FROM t GROUP BY x HAVING f(x) > 2 ORDER BY 1', 'SELECT f(MAX(x)) m FROM t HAVING m > 1', 'SELECT DISTINCT f(x) > 2 FROM t ORDER BY 1', 'SELECT s, f(x) FROM t GROUP BY f(x)', 'SELECT SUM(f(x)) OVER (ORDER BY id) FROM t ORDER BY id']),
  one('in subqueries, WITH, UNION', PLUS, ['SELECT id FROM t WHERE x IN (SELECT f(x) FROM t) ORDER BY id', 'SELECT (SELECT MAX(f(b.x)) FROM t b WHERE b.id <= a.id) m FROM t a ORDER BY a.id', 'SELECT id FROM t a WHERE EXISTS (SELECT 1 FROM t b WHERE b.x = f(a.x)) ORDER BY id', 'WITH q AS (SELECT f(x) v FROM t) SELECT SUM(v), COUNT(*) FROM q', 'SELECT v FROM (SELECT f(x) v FROM t) q WHERE v > 2 ORDER BY v', 'SELECT f(1) UNION SELECT f(2) ORDER BY 1', 'SELECT f((SELECT MAX(x) FROM t))']),
  one('that reads tables', [COUNT, F('k INT', 'VARCHAR(20)', 'READS SQL DATA RETURN (SELECT s FROM t WHERE id = k)', 'name_of'), 'CREATE TABLE o (id INT PRIMARY KEY, t INT)', 'INSERT INTO o VALUES (1,1),(2,2),(3,77)'],
    ['SELECT rows_()', 'SELECT id, name_of(t) FROM o ORDER BY id', "SELECT id FROM o WHERE name_of(t) = 'B'", 'SELECT rows_(), (SELECT COUNT(*) FROM t), rows_() = (SELECT COUNT(*) FROM t)', 'BEGIN', "INSERT INTO t (s) VALUES ('new')", 'SELECT rows_()', 'UPDATE t SET s = \'chg\' WHERE id = 1', 'SELECT name_of(1)', 'SAVEPOINT a', 'DELETE FROM t WHERE id = 2', 'SELECT rows_(), name_of(2)', 'ROLLBACK TO a', 'SELECT rows_(), name_of(2)', 'ROLLBACK', 'SELECT rows_(), name_of(1)', 'INSERT INTO o SELECT id + 10, rows_() FROM t', 'UPDATE o SET t = rows_() + 1 WHERE id > 2', 'DELETE FROM o WHERE name_of(t) IS NULL', 'DROP TABLE o', 'ALTER TABLE t ADD z INT', 'SELECT rows_()', 'RENAME TABLE t TO t9', 'SELECT rows_()', 'RENAME TABLE t9 TO t', 'SELECT rows_()']),
  one('in writes', [PLUS, UP, COUNT], ["INSERT INTO t (x, s) VALUES (f(9), up('ins')), (f(10), up('two'))", 'INSERT INTO t (x) VALUES (rows_())', 'UPDATE t SET x = f(x), s = up(s) WHERE id <= 2', 'UPDATE t SET x = f(x) ORDER BY f(x) LIMIT 1', 'UPDATE t SET s = up(s) WHERE f(x) = 4', 'UPDATE t SET x = rows_() WHERE id = 1', 'INSERT INTO t (id, x) VALUES (1, 0) ON DUPLICATE KEY UPDATE x = f(x) + f(VALUES(x))', 'INSERT INTO t (x, s) SELECT f(x), up(s) FROM t WHERE id < 3', 'REPLACE INTO t (id, x) VALUES (2, f(41))', 'DELETE FROM t WHERE f(x) = 3', 'DELETE FROM t WHERE id = f(0)', "UPDATE t SET x = f('abc') WHERE id = 3", 'CREATE TABLE made AS SELECT id, f(x) fx, up(s) us FROM t', "SHOW COLUMNS FROM made WHERE Field <> 'id'", ['INSERT INTO t (x, s) VALUES (f(?), up(?))', [5, 'p']], ['UPDATE t SET x = f(?) WHERE id = ?', [5, 3]]]),
  one('in a trigger', [PLUS, COUNT, 'CREATE TABLE l (a INT, b INT)', 'CREATE TRIGGER g AFTER INSERT ON t FOR EACH ROW INSERT INTO l VALUES (f(NEW.x), rows_())', 'CREATE TRIGGER h BEFORE UPDATE ON t FOR EACH ROW BEGIN IF f(NEW.x) > 100 THEN SET NEW.x = f(0); END IF; END'], ['INSERT INTO t (x) VALUES (5), (6)', 'UPDATE t SET x = 100 WHERE id = 2', 'UPDATE t SET x = 50 WHERE id = 3']),
  one('in a procedure', [PLUS, COUNT, 'CREATE PROCEDURE p(k INT) BEGIN DECLARE v INT DEFAULT f(k); IF f(v) > 3 THEN SELECT \'big\', v, rows_(); ELSE SELECT \'small\', v; END IF; INSERT INTO t (x) VALUES (f(v)); SELECT f(x) INTO v FROM t ORDER BY id DESC LIMIT 1; SELECT v; END'], ['CALL p(1)', 'CALL p(5)', 'CALL p(f(3))']),
  one('in a view', [PLUS, UP, 'CREATE VIEW v AS SELECT id, f(x) fx, up(s) us FROM t'], ['SELECT * FROM v ORDER BY id', 'SELECT id FROM v WHERE fx = 3', 'SELECT SUM(fx) FROM v', "SHOW COLUMNS FROM v WHERE Field <> 'id'", 'DROP FUNCTION f', 'SELECT * FROM v']),
  one('steps', [F('k INT', 'BIGINT', 'BEGIN DECLARE r BIGINT DEFAULT 1; WHILE k > 1 DO SET r = r * k, k = k - 1; END WHILE; RETURN r; END'),
    F('', 'TEXT', "READS SQL DATA BEGIN DECLARE done INT DEFAULT 0; DECLARE v VARCHAR(20); DECLARE r TEXT DEFAULT ''; DECLARE c CURSOR FOR SELECT s FROM t ORDER BY id; DECLARE CONTINUE HANDLER FOR NOT FOUND SET done = 1; OPEN c; l: LOOP FETCH c INTO v; IF done THEN LEAVE l; END IF; SET r = CONCAT(r, v); END LOOP; CLOSE c; RETURN r; END", 'all_names'),
    F('k INT', 'CHAR(4)', "BEGIN CASE WHEN k > 9 THEN RETURN 'high'; WHEN k > 5 THEN RETURN 'mid'; ELSE RETURN 'low'; END CASE; END", 'grade'), F('k INT', 'VARCHAR(9)', "BEGIN CASE k WHEN 1 THEN RETURN 'one'; WHEN '2' THEN RETURN 'two'; END CASE; RETURN 'none'; END", 'word'),
    F('k INT, o INT', 'INT', 'READS SQL DATA BEGIN DECLARE r INT DEFAULT -5; SELECT id INTO r FROM t ORDER BY id LIMIT o, k; RETURN r; END', 'nth'), F('k INT', 'VARCHAR(99)', "BEGIN DECLARE i INT DEFAULT 0; DECLARE r VARCHAR(99) DEFAULT ''; a: REPEAT SET i = i + 1; IF i = 2 THEN ITERATE a; END IF; SET r = CONCAT(r, i); UNTIL i >= k END REPEAT; BEGIN DECLARE i INT DEFAULT 77; SET r = CONCAT(r, '/', i); END; RETURN CONCAT(r, '/', i); END", 'rep')],
  ['SELECT f(5), f(0), f(20), f(NULL)', 'SELECT f(20) + f(10)', 'SELECT all_names()', 'SELECT grade(10), grade(6), grade(NULL)', 'SELECT word(1), word(2)', 'SELECT word(3)', 'SELECT nth(1, 0), nth(1, 2), nth(1, 70)', 'SELECT nth(2, 0)', 'SELECT rep(1), rep(4)', 'SELECT id, f(id), grade(f(id)) FROM t ORDER BY id']),
  one('handlers and signals', [F('k INT', 'INT', "BEGIN DECLARE EXIT HANDLER FOR SQLSTATE '45000' RETURN -1; IF k < 0 THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'neg'; END IF; RETURN k; END"), F('', 'INT', "BEGIN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'no such thing', MYSQL_ERRNO = 5000; RETURN 1; END", 'sig'),
    F('v VARCHAR(9)', 'VARCHAR(200)', "BEGIN DECLARE n INT; DECLARE m TEXT; DECLARE s CHAR(5); DECLARE e INT; DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN GET DIAGNOSTICS CONDITION 1 s = RETURNED_SQLSTATE, e = MYSQL_ERRNO, m = MESSAGE_TEXT; RETURN CONCAT_WS('|', s, e, m); END; SET n = v; RETURN n; END", 'tries'),
    F('', 'INT', "READS SQL DATA BEGIN DECLARE v INT DEFAULT 3; DECLARE CONTINUE HANDLER FOR NOT FOUND SET v = -1; SELECT x INTO v FROM t WHERE id = 999; RETURN v; END", 'nf'), F('', 'INT', 'BEGIN DECLARE CONTINUE HANDLER FOR 1146 RETURN 5; RETURN (SELECT 1 FROM nothing_here); END', 'gone'),
    F('', 'INT', "BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION RESIGNAL SET MESSAGE_TEXT = 'mine'; SIGNAL SQLSTATE '45000'; RETURN 1; END", 're')],
  ['SELECT f(-3), f(3)', 'SELECT sig()', 'SELECT id FROM t WHERE sig() = 1', 'UPDATE t SET x = sig()', "INSERT INTO t (x) VALUES (sig())", "SELECT tries('5'), tries('abc')", 'SELECT nf()', 'SELECT gone()', 'SELECT re()']),
  one('types', [F('v VARCHAR(3)', 'TINYINT', 'RETURN v', 'tiny'), F('v VARCHAR(50)', 'VARCHAR(3)', 'RETURN v', 'short_'), F('v DECIMAL(10,2)', 'DECIMAL(10,2)', 'RETURN v * 2', 'dbl'), F('', 'DATETIME(3)', "RETURN '2026-01-02 03:04:05.6789'", 'dt'), F('v DATE', 'DATE', 'RETURN v + INTERVAL 1 MONTH', 'nextm'), F('', 'TIME', "RETURN '25:00:01'", 'ti'), F('k INT', 'JSON', "RETURN JSON_OBJECT('a', k)", 'js'), F('v DOUBLE', 'DOUBLE', 'RETURN v / 3', 'db'), F('', 'BIGINT UNSIGNED', 'RETURN 18446744073709551615', 'big'), F('', 'VARBINARY(4)', "RETURN x'00ff'", 'bytes_'), F('', 'YEAR', 'RETURN 2026', 'ye'), F('v CHAR(5)', 'CHAR(5)', 'RETURN v', 'ch'), F('', 'BOOL', 'RETURN TRUE', 'yes'),
    F('v VARCHAR(5) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin', 'VARCHAR(5) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin', 'RETURN v', 'exact')],
  ["SELECT tiny('12'), short_('abc'), dbl(1.25), dt(), nextm('2026-01-31'), ti(), js(3), db(1), big(), HEX(bytes_()), ye(), ch('a '), yes()", "SELECT tiny('999')", "SELECT tiny('abcd')", "SELECT short_('abcd')", "SELECT tiny('a')", 'SELECT dbl(99999999)', "SELECT dt() = '2026-1-2 3:4:5.679', nextm('2026-01-31') = '2026-2-28', nextm(d) > '2026-02-15' FROM t WHERE id = 1", "SELECT JSON_EXTRACT(js(5), '$.a')", "SELECT exact('a') = 'A', short_('a') = 'A', COLLATION(exact('a')), COLLATION(short_('a'))", 'SELECT big() - 1, big() = 18446744073709551615, dbl(1) + 1, dbl(1) / 3, ADDTIME(ti(), 1)', "SELECT MAX(nextm(d)), MIN(short_(s)), SUM(dbl(n)), AVG(tiny(x)) FROM t", "SELECT nextm('no date')", "SELECT id FROM t WHERE d = nextm('2026-01-01')", 'SELECT GREATEST(tiny(5), 3), IF(yes(), tiny(1), 0), LEAST(dbl(1), dbl(2))',
    "CREATE TABLE made AS SELECT short_('a') a, dbl(1) b, dt() c, nextm('2026-01-01') d, db(1) e, js(1) f, big() g", "SHOW COLUMNS FROM made WHERE Field <> 'id'"]),
  one('as MySQL refuses', [PLUS, F('k INT', 'INT', 'BEGIN IF k THEN RETURN 1; END IF; END', 'norett'), F('', 'INT', 'RETURN nowhere', 'nocol'), F('k INT', 'INT', 'RETURN IF(k = 0, 0, rec(k - 1))', 'rec'), F('k INT', 'INT', 'RETURN pb(k)', 'pa'), F('k INT', 'INT', 'RETURN IF(k = 0, 0, pa(k))', 'pb')],
    ['SELECT f()', 'SELECT f(1, 2)', "SELECT f('abc')", 'SELECT nix(1)', 'SELECT nix(1) FROM t WHERE id = 999', 'SELECT norett(1)', 'SELECT norett(0)', 'SELECT nocol()', 'SELECT rec(0)', 'SELECT rec(2)', 'SELECT pa(2)', 'SELECT pa(0)', 'SELECT f(nowhere) FROM t', 'SELECT f(1) FROM nothing_here',
      F('v INT', 'INT', 'RETURN 1'), F('', 'INT', 'BEGIN SET @a = 1; END', 'x'), F('', 'INT', 'BEGIN SELECT 1; RETURN 1; END', 'x'), F('', 'INT', 'BEGIN COMMIT; RETURN 1; END', 'x'), F('', 'INT', 'BEGIN DECLARE a INT; DECLARE a INT; RETURN 1; END', 'x'), F('', 'INT', 'BEGIN CREATE TABLE z (a INT); RETURN 1; END', 'x'), 'CREATE PROCEDURE x() RETURN 1',
      'DROP FUNCTION nix', 'DROP FUNCTION IF EXISTS nix', 'SHOW CREATE FUNCTION nix', 'CREATE TABLE g (a INT, b INT AS (f(a)))', 'CREATE TABLE g (a INT DEFAULT (f(1)))', 'CREATE TABLE g (a INT, CHECK (f(a) > 1))', 'SELECT f(DISTINCT 1)', 'SELECT f(*)', 'CREATE FUNCTION IF NOT EXISTS f() RETURNS INT RETURN 9', 'SELECT f(1)', 'DROP FUNCTION f', 'SELECT f(1)']),
  ['as it is shown', [...T, "CREATE DEFINER=`root`@`%` FUNCTION f(a INT, `b c` varchar(10), d DECIMAL(10,2)) RETURNS varchar(20) CHARSET latin1\n  COMMENT 'it''s' READS SQL DATA SQL SECURITY INVOKER DETERMINISTIC\nBEGIN\n  -- a remark\n  RETURN a; /* and */\nEND", F('', 'int unsigned', 'RETURN 1', 'g'), F('v DATETIME(3)', 'varchar(9) character set utf8mb4 collate utf8mb4_bin', 'RETURN 1', 'h'), F('', 'text', "RETURN 'x'", 'i'), 'CREATE PROCEDURE f() SELECT 1'],
    ['SHOW CREATE FUNCTION f', 'SHOW CREATE FUNCTION g', 'SHOW CREATE FUNCTION h', 'SHOW CREATE FUNCTION i', `SELECT SPECIFIC_NAME, ROUTINE_CATALOG, ROUTINE_SCHEMA, ROUTINE_NAME, ROUTINE_TYPE, DATA_TYPE, CHARACTER_MAXIMUM_LENGTH, CHARACTER_OCTET_LENGTH, NUMERIC_PRECISION, NUMERIC_SCALE, DATETIME_PRECISION, CHARACTER_SET_NAME, COLLATION_NAME, DTD_IDENTIFIER, ROUTINE_BODY, ROUTINE_DEFINITION, IS_DETERMINISTIC, SQL_DATA_ACCESS, SECURITY_TYPE, ROUTINE_COMMENT FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = '${DB}' ORDER BY ROUTINE_NAME, ROUTINE_TYPE`,
      `SELECT * FROM information_schema.PARAMETERS WHERE SPECIFIC_SCHEMA = '${DB}' ORDER BY SPECIFIC_NAME, ROUTINE_TYPE, ORDINAL_POSITION`, `SHOW FUNCTION STATUS WHERE Db = '${DB}'`, "SHOW FUNCTION STATUS LIKE 'g'", `SHOW PROCEDURE STATUS WHERE Db = '${DB}'`, 'DROP FUNCTION f', 'CALL f()', `SHOW FUNCTION STATUS WHERE Db = '${DB}'`]],
  one('once or for each row', [F('', 'DOUBLE', 'NO SQL RETURN RAND()', 'r'), F('', 'CHAR(36)', 'NO SQL RETURN UUID()', 'u')], ['SELECT (SELECT r()) = (SELECT r()) AS same', 'SELECT r() = r() AS same', 'SELECT SUM(v = w) AS n FROM (SELECT r() v, r() w FROM t LIMIT 3) q', 'UPDATE t SET x = r() < 2, s = CHAR_LENGTH(u())']),
  one('names of the statement', [F('', 'INT', 'READS SQL DATA RETURN (WITH q AS (SELECT x FROM t WHERE id = 2) SELECT x FROM q)', 'w'), F('id INT', 'INT', 'READS SQL DATA RETURN (SELECT MAX(t.id) FROM t WHERE t.id < id)', 'below'), F('', 'INT', 'READS SQL DATA RETURN (SELECT x FROM t a WHERE a.id = outside.id)', 'peek')], ['WITH q AS (SELECT id FROM t) SELECT q.id, w(), (SELECT COUNT(*) FROM q) n FROM q ORDER BY 1', 'SELECT id, below(id) FROM t ORDER BY id', 'SELECT peek() FROM t outside', 'WITH t AS (SELECT 5 id) SELECT id, w() FROM t']),
  one('who and when', [F('', 'VARCHAR(99)', "RETURN CONCAT(SUBSTRING_INDEX(CURRENT_USER(), '@', 1), '/', SUBSTRING_INDEX(USER(), '@', 1))", 'who'), F('', 'VARCHAR(64)', 'RETURN DATABASE()', 'dbname'), F('', 'INT', 'RETURN NOW() = CURRENT_TIMESTAMP AND CURDATE() = DATE(NOW())', 'now_'), F('', 'INT', 'RETURN CONNECTION_ID() > 0', 'cid')], ['SELECT who(), dbname(), now_(), cid()', "INSERT INTO t (s) VALUES (who())", 'UPDATE t SET s = who(), x = cid() WHERE id = 1']),
  one('a time zone', [F('v TIMESTAMP', 'DATETIME', 'RETURN v', 'same_'), F('', 'DATETIME', 'READS SQL DATA RETURN (SELECT MAX(at) FROM z)', 'last_')], ["SET time_zone = '+02:00'", "INSERT INTO z VALUES (1, '2026-01-01 12:00:00')", 'SELECT at, last_(), same_(at), last_() = at AS same FROM z', "SET time_zone = '-05:00'", 'SELECT at, last_(), same_(at), last_() = at AS same FROM z', 'INSERT INTO z SELECT 2, last_()', 'SELECT * FROM z ORDER BY id'], ['CREATE TABLE z (id INT PRIMARY KEY, at TIMESTAMP)']),
  ['sql_mode of then', [...T, "SET SESSION sql_mode = ''", F('v VARCHAR(9)', 'TINYINT', 'RETURN v', 'lax'), "SET SESSION sql_mode = 'STRICT_TRANS_TABLES'", F('v VARCHAR(9)', 'TINYINT', 'RETURN v', 'strict_')], ["SELECT strict_('999')", "SET SESSION sql_mode = ''", "SELECT strict_('999')", "SELECT strict_('7')"]],
];
// (An INT is a BIGINT in nadb's answers: a number is compared as its text.)
const text = v => JSON.stringify(v, (k, x) => ['bigint', 'number'].includes(typeof x) ? String(x) : x && x.type === 'Buffer' ? Buffer.from(x.data).toString('hex') : x);
(async () => {
  const [nadb, my] = process.argv.slice(2, 4).map(Number);
  if (!nadb || !my) { console.error('node compat/functions.js NADB_PORT MYSQL_PORT'); process.exit(2); }
  const open = port => mysql.createConnection({ host: '127.0.0.1', port, user: 'root', password: port === my ? process.env.MYSQL_PWD || '' : '', dateStrings: true, supportBigNumbers: true, bigNumberStrings: true });
  const con = await Promise.all([nadb, my].map(open));
  const MODE = ['SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci', "SET SESSION autocommit=1, time_zone='+00:00', sql_mode='ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION'"];
  const plain = r => Object.fromEntries(Object.entries(r).map(([k, v]) => [k, ['Modified', 'Created'].includes(k) ? !!v : typeof v === 'string' ? v.replace(/root@localhost|`root`@`localhost`/g, m => m.replace('localhost', '%')) : v]));
  // (Of a call in a select list MySQL says in an error what it was called with, elsewhere its name only, as nadb always.)
  const run = async (c, sql, how) => {
    const [q, vals] = Array.isArray(sql) ? sql : [sql];
    try {
      const [r, f] = await c[how](q, vals);
      const sets = Array.isArray(r) ? (Array.isArray(f && f[0]) || f && f.some(x => x === undefined) ? r : [r]) : [r];
      const out = sets.map((s, i) => Array.isArray(s) ? { rows: s.map(plain), titles: ((sets.length > 1 || Array.isArray(f[0]) ? f[i] : f) || []).map(x => x.name) } : { affected: s.affectedRows });
      const [w] = await c.query('SHOW WARNINGS');
      return { out, warnings: w.map(x => `${x.Level} ${x.Code} ${x.Message}`) };
    } catch (e) {
      return { error: `${e.errno} ${e.sqlState} ${e.errno === 1064 ? '' : e.sqlMessage.replace(/for column '(\w+)\(.*\)' at/, "for column '$1' at")}` };
    }
  };
  const state = async c => {
    const [t] = await c.query(`SELECT table_name AS t FROM information_schema.tables WHERE table_schema = '${DB}' AND table_type = 'BASE TABLE' ORDER BY 1`);
    const out = {};
    for (const { t: n } of t) out[n] = (await c.query(`SELECT * FROM ${DB}.${n} ORDER BY 1, 2`))[0];
    return out;
  };
  let asked = 0, bad = 0;
  for (const [name, setup, calls] of list.filter(l => l[0].includes(process.argv[4] || ''))) for (const how of ['query', 'execute']) {
    for (const c of con) { await c.query('ROLLBACK'); for (const m of MODE) await c.query(m); await c.query(`DROP DATABASE IF EXISTS ${DB}`); await c.query(`CREATE DATABASE ${DB} CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci`); await c.query(`USE ${DB}`); }
    for (const s of [...setup, ...calls]) {
      const first = Array.isArray(s) ? s[0] : s;
      const by = !setup.includes(s) && /^(CALL|SELECT|WITH|INSERT|UPDATE|DELETE|REPLACE)/.test(first) ? how : 'query';
            const got = await Promise.all(con.map(async c => [text(await run(c, s, by)), text(await state(c))]));
      asked++;
      const said = [0, 1].filter(i => got[0][i] !== got[1][i]);
      if (!said.length) continue;
      bad++;
      console.log(`${name} (${how}): ${text(s).slice(0, 300)}` + said.map(i => `\n  nadb  ${got[0][i].slice(0, 1500)}\n  mysql ${got[1][i].slice(0, 1500)}`).join(''));
      if (said.includes(1)) break;
    }
  }
  for (const c of con) { await c.query(`DROP DATABASE ${DB}`); await c.end(); }
  console.log(`${asked} statements, ${bad} differences`);
  process.exit(bad ? 1 : 0);
})().catch(e => { console.error(e); process.exit(2); });
