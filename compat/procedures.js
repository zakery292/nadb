// Stored procedures on nadb and on MySQL 9.7.4 (docs/20-procedures.md section 7): a fixed list of ordinary uses. Each
// statement is sent to both; the answer (every result set with its titles, rows changed, warnings, or the error's
// number, state and text) and then every table are compared. A CALL is sent as a query and prepared.
//   node compat/procedures.js NADB_PORT MYSQL_PORT [part of a name]
// Makes and drops the databases nadb_procs and nadb_procs2 on both. Ends with 1 at any difference.
'use strict';
const mysql = require('mysql2/promise');
const DB = 'nadb_procs';
const T = ['CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, x INT, s VARCHAR(20), UNIQUE KEY (x))', "INSERT INTO t (x, s) VALUES (1,'a'),(2,'b'),(3,'c')"];
const P = (body, params = '', more = '') => `CREATE PROCEDURE p(${params}) ${more} ${body}`;
/** One procedure p, and how it is called. */
const one = (name, body, calls = ['CALL p()'], params = '', setup = []) => [name, [...T, ...setup, P(body, params)], calls];
const list = [
  one('one statement, answers', 'SELECT * FROM t ORDER BY id'),
  one('several answers', "BEGIN SELECT 1 AS a; SELECT id, s FROM t WHERE x > 1 ORDER BY id; INSERT INTO t (x, s) VALUES (9, 'z'); SELECT COUNT(*) FROM t; END", ['CALL p', 'CALL p()']),
  one('titles', 'BEGIN DECLARE v INT DEFAULT 5; DECLARE `Odd name` VARCHAR(9) DEFAULT \'q\'; SELECT v, v AS w, v + 1, `Odd name`, x + v FROM t ORDER BY id LIMIT 1; END'),
  one('IN, OUT, INOUT', 'BEGIN SET b = a * 2; SET c = CONCAT(c, a, b); SET a = 0; END', ['SET @b = 7, @c = \'x\', @a = 4', 'CALL p(@a, @b, @c)', 'SELECT @a, @b, @c', 'CALL p(1 + 2, @new, @c)', 'SELECT @new, @c', "CALL p('7', @b, @c)", 'SELECT @b, @c', 'CALL p(NULL, @b, @c)', 'SELECT @b, @c', 'CALL p(1, 2, @c)', 'CALL p(1, @b)', 'CALL p(1, @b, @c, 4)', "CALL p('abc', @b, @c)", 'SELECT @b, @c', 'CALL p((SELECT MAX(x) FROM t), @b, @c)', 'SELECT @b, @c'], 'a INT, OUT b INT, INOUT c VARCHAR(30)'),
  one('types of OUT', "BEGIN SET a = '2026-02-03'; SET b = '2026-02-03 04:05:06.5'; SET c = 1.255; SET d = '{\"a\": [1, 2]}'; SET e = x'00ff'; SET f = 0.1; SET g = '01:02:03'; SET h = 18446744073709551615; SET i = 'b'; END",
    ['CALL p(@a,@b,@c,@d,@e,@f,@g,@h,@i)', 'SELECT @a,@b,@c,@d,HEX(@e),@f,@g,@h,@i', 'SELECT @a + INTERVAL 1 DAY, @h - 1, @f + 1'], "OUT a DATE, OUT b DATETIME(3), OUT c DECIMAL(5,2), OUT d JSON, OUT e VARBINARY(4), OUT f DOUBLE, OUT g TIME, OUT h BIGINT UNSIGNED, OUT i ENUM('a','b')"),
  one('a variable keeps its type', "BEGIN DECLARE d DATE DEFAULT '2026-01-31'; DECLARE n DECIMAL(6,3) DEFAULT 1.23456; DECLARE m INT DEFAULT -5; DECLARE f DOUBLE DEFAULT 1e3; DECLARE s CHAR(4) DEFAULT 'A'; DECLARE b BOOL DEFAULT TRUE; DECLARE y YEAR DEFAULT 2024; SELECT d + INTERVAL 1 MONTH AS r1, d + 0 AS r2, n AS r3, 3 - m AS r4, f / 3 AS r5, s = 'a' AS r6, NOT b AS r7, y + 1 AS r8, d = '2026-01-31' AS r9, n * 2 AS r10, -m AS r11; END"),
  one('collations', "BEGIN DECLARE a VARCHAR(9) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin DEFAULT 'A'; DECLARE b VARCHAR(9) DEFAULT 'A'; SELECT a = 'a' AS x1, b = 'a' AS x2, COLLATION(a) AS x3, COLLATION(b) AS x4, (SELECT COUNT(*) FROM t WHERE s = b) AS x5, (SELECT COUNT(*) FROM t WHERE s = a) AS x6; END"),
  one('what does not fit', "BEGIN DECLARE v TINYINT; DECLARE s VARCHAR(2); IF k = 1 THEN SET v = 1000; END IF; IF k = 2 THEN SET s = 'abc'; END IF; IF k = 3 THEN SET v = 'x'; END IF; IF k = 4 THEN SELECT 300 INTO v; END IF; SELECT v, s; END", [1, 2, 3, 4, 5].map(k => `CALL p(${k})`), 'k INT'),
  ['what does not fit, sql_mode of then', ["SET SESSION sql_mode = ''", P("BEGIN DECLARE v TINYINT; DECLARE s VARCHAR(2); SET v = 1000; SET s = 'abc'; SELECT v, s, @@sql_mode; END"), "SET SESSION sql_mode = 'STRICT_TRANS_TABLES'"], ['CALL p()', 'SELECT @@sql_mode']],
  one('a variable before a column', "BEGIN DECLARE x INT DEFAULT 2; DECLARE s VARCHAR(9) DEFAULT 'v'; SELECT id, x, s, t.x, t.s FROM t WHERE t.x = x ORDER BY id; UPDATE t SET s = s WHERE t.x = x; INSERT INTO t (x, s) VALUES (x + 10, s); INSERT INTO t (x, s) VALUES (x + 10, 'k') ON DUPLICATE KEY UPDATE s = CONCAT(VALUES(s), x); DELETE FROM t WHERE t.x = x - 1; END"),
  one('in subqueries, joins, LIMIT', "BEGIN DECLARE n INT DEFAULT 2; DECLARE o INT DEFAULT 1; SELECT id FROM t ORDER BY id LIMIT n; SELECT id FROM t ORDER BY id LIMIT n OFFSET o; SELECT id FROM t ORDER BY id LIMIT o, n; SELECT a.id FROM t a JOIN t b ON b.id = a.id + o WHERE EXISTS (SELECT 1 FROM t c WHERE c.id = a.id AND c.x < n + 1) ORDER BY a.id; SELECT id FROM t WHERE id IN (n, o) ORDER BY id; WITH q AS (SELECT id + n AS m FROM t) SELECT MAX(m) FROM q; SELECT GROUP_CONCAT(id ORDER BY id) FROM t GROUP BY id > n; SELECT CASE n WHEN 2 THEN 'two' ELSE o END AS c; END"),
  one('names that are words of SQL', "BEGIN DECLARE date DATE DEFAULT '2026-01-02'; DECLARE count INT DEFAULT 1; DECLARE status INT DEFAULT 3; DECLARE name VARCHAR(5) DEFAULT 'n'; SET count = count + status; SELECT date, count, status, name, DATE('2026-02-02') AS f, COUNT(*) AS g FROM t; END"),
  one('SELECT INTO', "BEGIN DECLARE a INT DEFAULT 50; DECLARE b VARCHAR(20); SELECT x, s INTO a, b FROM t WHERE id = k; SELECT a, b; SELECT x INTO @u FROM t WHERE id = k; SELECT COUNT(*) FROM t INTO a; SELECT a; END", ['SET @u = 5', 'CALL p(2)', 'SELECT @u', 'CALL p(77)', 'SELECT @u'], 'k INT'),
  one('SELECT INTO ends it', 'SELECT x INTO r FROM t WHERE id >= k', ['CALL p(3, @r)', 'SELECT @r', 'CALL p(4, @r)', 'SELECT @r', 'CALL p(1, @r)', 'SELECT @r'], 'k INT, OUT r INT'),
  one('IF, CASE', "BEGIN IF k < 1 THEN SELECT 'low'; ELSEIF k = 1 THEN SELECT 'one'; ELSE SELECT 'more'; END IF; CASE k WHEN 1 THEN SELECT 'c1'; WHEN '2' THEN SELECT 'c2'; ELSE BEGIN END; END CASE; CASE WHEN k > 2 THEN SELECT 'big'; WHEN k IS NULL THEN SELECT 'null'; WHEN k < 3 THEN SELECT 'small'; END CASE; END", ['CALL p(0)', 'CALL p(1)', 'CALL p(2)', 'CALL p(3)', 'CALL p(NULL)'], 'k INT'),
  one('CASE that finds none', "BEGIN CASE k WHEN 1 THEN SELECT 'one'; END CASE; SELECT 'after'; END", ['CALL p(1)', 'CALL p(2)'], 'k INT'),
  one('loops', `BEGIN DECLARE i INT DEFAULT 0; DECLARE r VARCHAR(200) DEFAULT '';
     WHILE i < 3 DO SET i = i + 1; SET r = CONCAT(r, 'w', i); END WHILE;
     REPEAT SET i = i - 1; SET r = CONCAT(r, 'r', i); UNTIL i = 0 END REPEAT;
     a: LOOP SET i = i + 1; IF i = 2 THEN ITERATE a; END IF; IF i > 4 THEN LEAVE a; END IF; b: WHILE TRUE DO SET r = CONCAT(r, 'l', i); IF i = 3 THEN LEAVE b; END IF; ITERATE a; END WHILE b; END LOOP a;
     c: REPEAT SET i = i + 1; IF i < 8 THEN ITERATE c; END IF; SET r = CONCAT(r, 'c', i); UNTIL TRUE END REPEAT c;
     d: BEGIN SET r = CONCAT(r, 'd'); LEAVE d; SET r = 'never'; END d; WHILE FALSE DO SET r = 'never'; END WHILE; SELECT i, r; END`),
  one('writes in a loop', 'BEGIN DECLARE i INT DEFAULT 10; WHILE i < 15 DO INSERT INTO t (x, s) VALUES (i, CONCAT(\'n\', i)); SET i = i + 1; END WHILE; SELECT LAST_INSERT_ID() > 0 AS got, ROW_COUNT() AS n; END'),
  one('rows changed', "BEGIN IF k = 1 THEN UPDATE t SET s = 'q'; END IF; IF k = 2 THEN INSERT INTO t (x) VALUES (20),(21); END IF; IF k = 3 THEN DELETE FROM t WHERE id > 2; SET @z = 1; END IF; IF k = 4 THEN DELETE FROM t WHERE id = 1; BEGIN DECLARE v INT; END; END IF; IF k = 5 THEN INSERT INTO t (x) VALUES (30); COMMIT; END IF; END", [1, 2, 3, 4, 5, 6].map(k => `CALL p(${k})`).concat('SELECT ROW_COUNT()'), 'k INT'),
  one('ROW_COUNT and LAST_INSERT_ID', "BEGIN DECLARE a, b, c INT; UPDATE t SET s = 'q' WHERE id > 1; SET a = ROW_COUNT(); INSERT INTO t (x) VALUES (40); SET b = LAST_INSERT_ID(); SELECT ROW_COUNT() INTO c; SELECT a, b > 3 AS b, c; END"),
  one('cursor', "BEGIN DECLARE done INT DEFAULT 0; DECLARE i INT; DECLARE n VARCHAR(20); DECLARE c CURSOR FOR SELECT x, s FROM t WHERE x >= k ORDER BY id; DECLARE CONTINUE HANDLER FOR NOT FOUND SET done = 1; OPEN c; r: LOOP FETCH c INTO i, n; IF done THEN LEAVE r; END IF; INSERT INTO t (x, s) VALUES (i + 100, CONCAT(n, n)); END LOOP; CLOSE c; SELECT done, i, n; END", ['CALL p(2)', 'CALL p(1)', 'CALL p(5000)'], 'k INT'),
  one('two cursors, one in the other', "BEGIN DECLARE a, b INT; DECLARE r VARCHAR(100) DEFAULT ''; DECLARE d BOOL DEFAULT FALSE; DECLARE c1 CURSOR FOR SELECT id FROM t ORDER BY id; DECLARE CONTINUE HANDLER FOR NOT FOUND SET d = TRUE; OPEN c1; o: LOOP FETCH FROM c1 INTO a; IF d THEN LEAVE o; END IF; BEGIN DECLARE c2 CURSOR FOR SELECT x FROM t WHERE id < a ORDER BY id; OPEN c2; n: LOOP FETCH NEXT FROM c2 INTO b; IF d THEN SET d = FALSE; LEAVE n; END IF; SET r = CONCAT(r, a, b, ' '); END LOOP; CLOSE c2; END; END LOOP; CLOSE c1; SELECT r; END"),
  one('cursor misused', "BEGIN DECLARE a, b INT; DECLARE c CURSOR FOR SELECT id FROM t ORDER BY id; IF k = 1 THEN FETCH c INTO a; END IF; IF k = 2 THEN CLOSE c; END IF; IF k = 3 THEN OPEN c; OPEN c; END IF; IF k = 4 THEN OPEN c; FETCH c INTO a, b; END IF; IF k = 5 THEN OPEN c; CLOSE c; FETCH c INTO a; END IF; IF k = 6 THEN OPEN c; FETCH c INTO a; FETCH c INTO a; FETCH c INTO a; FETCH c INTO a; END IF; SELECT a; END", [1, 2, 3, 4, 5, 6, 7].map(k => `CALL p(${k})`), 'k INT'),
  one('handlers', `BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION SELECT 'outer';
     BEGIN DECLARE CONTINUE HANDLER FOR 1062 SELECT 'duplicate'; INSERT INTO t (x) VALUES (1); SELECT 'goes on'; IF k = 1 THEN SELECT * FROM nothing_here; END IF; SELECT 'not for 1'; END;
     BEGIN DECLARE EXIT HANDLER FOR SQLSTATE '23000' SELECT 'state'; INSERT INTO t (x) VALUES (2); SELECT 'never'; END; SELECT 'end'; END`, ['CALL p(1)', 'CALL p(2)'], 'k INT'),
  one('which handler', "BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SELECT 'class'; DECLARE CONTINUE HANDLER FOR SQLSTATE '23000' SELECT 'state'; DECLARE CONTINUE HANDLER FOR 1062 SELECT 'number'; INSERT INTO t (x) VALUES (1); INSERT INTO t (id, x) VALUES (NULL, 'abc'); INSERT INTO t (nope) VALUES (1); SIGNAL SQLSTATE '23000'; END"),
  one('an error in a handler', "BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION SELECT 'outer'; BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN SELECT 'inner'; INSERT INTO t (x) VALUES (1); END; SELECT * FROM nothing_here; END; SELECT 'never'; END"),
  one('an error in a handler ends it', "BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN SELECT 'inner'; INSERT INTO t (x) VALUES (1); END; SELECT * FROM nothing_here; END"),
  one('an error in a condition goes past the IF', "BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SELECT 'h'; IF (SELECT x FROM t) THEN SELECT 'yes'; ELSE SELECT 'no'; END IF; SELECT 'after'; END"),
  one('warnings', "BEGIN DECLARE w INT DEFAULT 0; DECLARE v INT; DECLARE CONTINUE HANDLER FOR SQLWARNING SET w = w + 1; INSERT IGNORE INTO t (x) VALUES (2); INSERT IGNORE INTO t (x) VALUES (1); SIGNAL SQLSTATE '01000' SET MESSAGE_TEXT = 'mind'; SELECT w, v; END"),
  one('NOT FOUND of SELECT INTO', "BEGIN DECLARE v INT DEFAULT 3; DECLARE CONTINUE HANDLER FOR NOT FOUND SET v = -1; SELECT x INTO v FROM t WHERE id = 999; SELECT v; END"),
  one('no handler: the rest is not run', "BEGIN INSERT INTO t (x) VALUES (50); INSERT INTO t (x) VALUES (1); INSERT INTO t (x) VALUES (51); END"),
  one('SIGNAL', `BEGIN DECLARE no CONDITION FOR SQLSTATE '45000'; DECLARE m VARCHAR(50) DEFAULT 'own text'; IF k = 1 THEN SIGNAL no; END IF; IF k = 2 THEN SIGNAL no SET MESSAGE_TEXT = m, MYSQL_ERRNO = 5000; END IF; IF k = 3 THEN SIGNAL SQLSTATE '01000' SET MESSAGE_TEXT = 'only a warning'; END IF; IF k = 4 THEN SIGNAL SQLSTATE '02000'; END IF; SELECT 'end'; END`, [1, 2, 3, 4, 5].map(k => `CALL p(${k})`), 'k INT'),
  one('RESIGNAL', "BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN SELECT 'seen'; IF k = 1 THEN RESIGNAL; END IF; IF k = 2 THEN RESIGNAL SET MESSAGE_TEXT = 'mine'; END IF; IF k = 3 THEN RESIGNAL SQLSTATE '45001' SET MESSAGE_TEXT = 'other', MYSQL_ERRNO = 77; END IF; END; IF k = 5 THEN RESIGNAL; END IF; INSERT INTO t (x) VALUES (1); END", [1, 2, 3, 4, 5].map(k => `CALL p(${k})`), 'k INT'),
  one('GET DIAGNOSTICS', "BEGIN DECLARE s CHAR(5); DECLARE n, c INT; DECLARE m TEXT; DECLARE CONTINUE HANDLER FOR SQLEXCEPTION BEGIN GET DIAGNOSTICS CONDITION 1 s = RETURNED_SQLSTATE, n = MYSQL_ERRNO, m = MESSAGE_TEXT; SELECT s, n, m; END; INSERT INTO t (x) VALUES (1); SELECT * FROM nothing_here; SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'x'; UPDATE t SET s = 'r'; GET DIAGNOSTICS c = ROW_COUNT; SELECT c; END"),
  one('a transaction of its own', "BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN ROLLBACK; SELECT 'rolled back'; END; START TRANSACTION; INSERT INTO t (id, x) VALUES (60, 60); IF k THEN INSERT INTO t (id, x) VALUES (61, 1); END IF; COMMIT; SELECT 'done'; END", ['CALL p(1)', 'CALL p(0)'], 'k INT'),
  one('in a transaction of the client', 'BEGIN INSERT INTO t (x) VALUES (k); SAVEPOINT a; INSERT INTO t (x) VALUES (k + 1); ROLLBACK TO a; END', ['BEGIN', 'CALL p(70)', 'SELECT COUNT(*) FROM t', 'ROLLBACK', 'SELECT COUNT(*) FROM t', 'BEGIN', 'CALL p(70)', 'COMMIT', 'SET autocommit = 0', 'CALL p(80)', 'ROLLBACK', 'SET autocommit = 1', 'SELECT COUNT(*) FROM t'], 'k INT'),
  one('tables made and dropped', "BEGIN DROP TABLE IF EXISTS made; CREATE TABLE made (id INT PRIMARY KEY, v INT); INSERT INTO made SELECT id, x FROM t; ALTER TABLE made ADD w INT DEFAULT 4; SELECT * FROM made ORDER BY id; TRUNCATE TABLE made; CREATE TEMPORARY TABLE tmp (a INT); INSERT INTO tmp VALUES (1),(2); SELECT SUM(a) FROM tmp; DROP TEMPORARY TABLE tmp; END", ['CALL p()', 'CALL p()']),
  one('PREPARE in it', "BEGIN SET @q = CONCAT('SELECT id, ', c, ' FROM t WHERE id > ? ORDER BY id'); PREPARE s FROM @q; SET @k = 1; EXECUTE s USING @k; DEALLOCATE PREPARE s; END", ["CALL p('x')", "CALL p('s')", "CALL p('nope')"], 'c VARCHAR(20)'),
  one('user variables', 'BEGIN SET @a = k, @b = @a + 1; SET k = @b, @c = k; SELECT @a, @b, @c, k; END', ['SET @a = 1, @b = 1, @c = 1', 'CALL p(5)', 'SELECT @a, @b, @c'], 'k INT'),
  one('named locks', "BEGIN DECLARE v INT; SET v = GET_LOCK('nadb_p', 1); SELECT v, IS_USED_LOCK('nadb_p') = CONNECTION_ID() AS mine; DO RELEASE_LOCK('nadb_p'); SELECT IS_FREE_LOCK('nadb_p') AS free; END"),
  one('scopes', "BEGIN DECLARE v INT DEFAULT 1; BEGIN DECLARE v INT DEFAULT 2; DECLARE w INT DEFAULT v; SET v = 3; SELECT v, w; END; SELECT v; BEGIN DECLARE v INT; SELECT v; END; END"),
  one('a block again is new', 'BEGIN DECLARE i INT DEFAULT 0; WHILE i < 2 DO BEGIN DECLARE v INT; SELECT v; SET v = 5; END; SET i = i + 1; END WHILE; END'),
  ['one calls another', [...T, "CREATE PROCEDURE inner_(IN a INT, INOUT b INT, OUT c VARCHAR(9)) BEGIN DECLARE v INT DEFAULT 100; SET b = b + a + v; SET c = 'set'; SELECT a, b, c; END", "CREATE PROCEDURE outer_() BEGIN DECLARE v INT DEFAULT 1; DECLARE s VARCHAR(5); CALL inner_(v + 1, v, s); SELECT v, s; CALL inner_(1, v, @u); SELECT v, @u; END",
    "CREATE PROCEDURE bad() BEGIN INSERT INTO t (x) VALUES (1); END", "CREATE PROCEDURE catches() BEGIN DECLARE EXIT HANDLER FOR 1062 SELECT 'from inside'; CALL bad(); END", 'CREATE PROCEDURE self() CALL self()', 'CREATE PROCEDURE ping() CALL pong()', 'CREATE PROCEDURE pong() CALL ping()', 'CREATE PROCEDURE long_() BEGIN DECLARE s VARCHAR(1); CALL inner_(1, s, s); END'],
  ['CALL outer_()', 'CALL bad()', 'CALL catches()', 'CALL self()', 'CALL ping()', 'CALL nope()', 'CALL nadb_nowhere.p()', 'CALL OUTER_()']],
  ['names, and another database', [...T, 'CREATE PROCEDURE `Mixed Case`() SELECT 1', `CREATE PROCEDURE ${DB}2.other() SELECT DATABASE() AS d, COUNT(*) AS n FROM u`, `CREATE TABLE ${DB}2.u (a INT)`], ['CALL `mixed case`()', `CALL ${DB}2.other()`, 'SELECT DATABASE()', `CREATE PROCEDURE ${DB}2.OTHER() SELECT 1`, 'CREATE PROCEDURE IF NOT EXISTS `MIXED CASE`() SELECT 2', 'DROP PROCEDURE `MIXED case`', 'CALL `mixed case`()', 'DROP PROCEDURE `Mixed Case`', 'DROP PROCEDURE IF EXISTS `Mixed Case`', `DROP DATABASE ${DB}2`, `CREATE DATABASE ${DB}2`, `CALL ${DB}2.other()`]],
  ['refused as in MySQL', T, ['BEGIN SET v = 1; END', 'BEGIN DECLARE a INT; DECLARE a INT; END', 'BEGIN DECLARE c CURSOR FOR SELECT 1; DECLARE v INT; END', 'BEGIN DECLARE CONTINUE HANDLER FOR NOT FOUND BEGIN END; DECLARE c CURSOR FOR SELECT 1; END', 'BEGIN LEAVE nowhere; END', 'a: BEGIN ITERATE a; END', 'a: LOOP LEAVE a; END LOOP b', 'a: LOOP a: LOOP LEAVE a; END LOOP; END LOOP', 'BEGIN FETCH c INTO a; END', 'BEGIN DECLARE c CURSOR FOR SELECT 1; OPEN c; FETCH c INTO nov; END', 'BEGIN SELECT 1 INTO nov; END',
    'RETURN 1', 'USE mysql', 'LOCK TABLES t READ', 'CREATE PROCEDURE q() SELECT 1', "BEGIN DECLARE EXIT HANDLER FOR SQLSTATE '00000' BEGIN END; END", 'BEGIN DECLARE EXIT HANDLER FOR nocond BEGIN END; END', 'BEGIN DECLARE c CONDITION FOR 1062; SIGNAL c; END', "BEGIN DECLARE EXIT HANDLER FOR 1062, 1062 BEGIN END; END", 'BEGIN DECLARE c CURSOR FOR SELECT 1; DECLARE c CURSOR FOR SELECT 2; END'].map(b => P(b)).concat(P('SELECT 1', 'a INT, A INT'))],
  ...['ANSI', 'PIPES_AS_CONCAT'].map(mode => [`written in ${mode}`, [...T, `SET SESSION sql_mode = '${mode}'`, mode === 'ANSI' ? 'CREATE PROCEDURE "p"("a b" INT) BEGIN DECLARE "q q" INT DEFAULT 2; SELECT "a b" || "q q" || s AS v FROM t ORDER BY id; END' : 'CREATE PROCEDURE p(`a b` INT) SELECT `a b` || "x" || s AS v FROM t ORDER BY id', "SET SESSION sql_mode = ''"], ['CALL p(1)', 'SHOW CREATE PROCEDURE p']]),
  ['titles in ANSI', [...T, "SET SESSION sql_mode = 'ANSI'", `CREATE PROCEDURE p("a b" INT) SELECT "a b" || '|\u0001', "a b" + 1, '|\u0001', '/*\u000161*/' FROM t ORDER BY id`, "SET SESSION sql_mode = ''"], ['CALL p(1)']],
  ['as it is shown', [...T, "CREATE DEFINER=`root`@`%` PROCEDURE p(IN a INT, out `b c` varchar(10), INOUT d DECIMAL(10,2))\n  COMMENT 'it''s' READS SQL DATA SQL SECURITY INVOKER DETERMINISTIC\nBEGIN\n  -- a remark\n  SELECT a; /* and */ SET d = 1;\nEND", 'CREATE PROCEDURE q() SELECT 1'],
    ['SHOW CREATE PROCEDURE p', 'SHOW CREATE PROCEDURE q', `SELECT SPECIFIC_NAME, ROUTINE_CATALOG, ROUTINE_SCHEMA, ROUTINE_NAME, ROUTINE_TYPE, DATA_TYPE, CHARACTER_MAXIMUM_LENGTH, DTD_IDENTIFIER, ROUTINE_BODY, ROUTINE_DEFINITION, EXTERNAL_NAME, EXTERNAL_LANGUAGE, PARAMETER_STYLE, IS_DETERMINISTIC, SQL_DATA_ACCESS, SQL_PATH, SECURITY_TYPE, SQL_MODE, ROUTINE_COMMENT, CHARACTER_SET_CLIENT, COLLATION_CONNECTION, DATABASE_COLLATION FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = '${DB}' ORDER BY ROUTINE_NAME`,
      `SELECT * FROM information_schema.PARAMETERS WHERE SPECIFIC_SCHEMA = '${DB}' ORDER BY SPECIFIC_NAME, ORDINAL_POSITION`, `SHOW PROCEDURE STATUS WHERE Db = '${DB}'`, "SHOW PROCEDURE STATUS LIKE 'q'", 'SHOW CREATE PROCEDURE nope', 'DROP PROCEDURE nope', 'DROP PROCEDURE p', `SHOW PROCEDURE STATUS WHERE Db = '${DB}'`]],
  ['parameters that come back, sent as ?', [...T, "CREATE PROCEDURE o(IN a INT, OUT b INT, INOUT c VARCHAR(20), OUT d DECIMAL(10,2), OUT e DATETIME) BEGIN SELECT a AS a; SET b = a * 2, c = CONCAT(c, '!'), d = 1.5; END", 'CREATE PROCEDURE one_(OUT b BIGINT) SET b = 7'],
    [['CALL o(?, ?, ?, ?, ?)', [3, 0, 'x', 0, 0]], ['CALL o(?, @b, ?, @d, ?)', [3, 'x', 0]], 'SELECT @b, @d', ['CALL one_(?)', [null]], ['CALL one_(? + 1)', [1]]]],
  ['sent with values', [...T, P('BEGIN SELECT a, b; SELECT id FROM t WHERE x = a; INSERT INTO t (x, s) VALUES (a + 200, b); END', 'a INT, b VARCHAR(20)')], [['CALL p(?, ?)', [2, 'two']], ['CALL p(?, ?)', [3, null]], ['CALL p(?, ?)', ['7', 'é']]]],
];
// (An INT variable is a BIGINT in nadb's answers: a number is compared as its text.)
const text = v => JSON.stringify(v, (k, x) => ['bigint', 'number'].includes(typeof x) ? String(x) : x && x.type === 'Buffer' ? Buffer.from(x.data).toString('hex') : x);
(async () => {
  const [nadb, my] = process.argv.slice(2, 4).map(Number);
  if (!nadb || !my) { console.error('node compat/procedures.js NADB_PORT MYSQL_PORT'); process.exit(2); }
  const open = port => mysql.createConnection({ host: '127.0.0.1', port, user: 'root', password: port === my ? process.env.MYSQL_PWD || '' : '', dateStrings: true, supportBigNumbers: true, bigNumberStrings: true, multipleStatements: true });
  const con = await Promise.all([nadb, my].map(open));
  const MODE = "SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci; SET SESSION autocommit=1, time_zone='+00:00', sql_mode='ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION'";
  // (When it was made differs, and so does the host that the tests come from.)
  const plain = r => Object.fromEntries(Object.entries(r).map(([k, v]) => [k, ['Modified', 'Created'].includes(k) ? !!v : typeof v === 'string' ? v.replace(/root@localhost|`root`@`localhost`/g, m => m.replace('localhost', '%')) : v]));
  const run = async (c, sql, how) => {
    const [q, vals] = Array.isArray(sql) ? sql : [sql];
    try {
      const [r, f] = await c[how](q, vals);
      const sets = Array.isArray(r) ? (Array.isArray(f && f[0]) || f && f.some(x => x === undefined) ? r : [r]) : [r];
      const out = sets.map((s, i) => Array.isArray(s) ? { rows: s.map(plain), titles: ((sets.length > 1 || Array.isArray(f[0]) ? f[i] : f) || []).map(x => x.name) } : { affected: s.affectedRows });
      const [w] = await c.query('SHOW WARNINGS');
      return { out, warnings: w.map(x => `${x.Level} ${x.Code} ${x.Message}`) };
    } catch (e) {
      return { error: `${e.errno} ${e.sqlState} ${e.errno === 1064 ? '' : e.sqlMessage}` };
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
    for (const c of con) { await c.query('ROLLBACK'); await c.query(MODE); for (const d of [`${DB}2`, DB]) { await c.query(`DROP DATABASE IF EXISTS ${d}`); await c.query(`CREATE DATABASE ${d} CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci`); } await c.query(`USE ${DB}`); }
    for (const s of [...setup, ...calls]) {
      const first = Array.isArray(s) ? s[0] : s;
      const by = /^CALL/.test(first) ? how : 'query';
      const got = await Promise.all(con.map(async c => [text(await run(c, s, by)), text(await state(c))]));
      asked++;
      const said = [0, 1].filter(i => got[0][i] !== got[1][i]);
      if (!said.length) continue;
      bad++;
      console.log(`${name} (${how}): ${text(s).slice(0, 300)}` + said.map(i => `\n  nadb  ${got[0][i].slice(0, 1500)}\n  mysql ${got[1][i].slice(0, 1500)}`).join(''));
      if (said.includes(1)) break;
    }
  }
  // The row of the OUT parameters, for a client that asks for it. (Only nadb: mysql2 loses MySQL's connection there, since
  // MySQL does not say in that row's last status that an OK follows. nadb says it, and the C client reads both.)
  const c = await mysql.createConnection({ host: '127.0.0.1', port: nadb, user: 'root', flags: ['PS_MULTI_RESULTS'] });
  await con[0].query(`CREATE PROCEDURE ${DB}.o(IN a INT, OUT b INT, INOUT c VARCHAR(9)) BEGIN SELECT a; SET b = a * 2, c = CONCAT(c, '!'); END`);
  const [r] = await c.execute(`CALL ${DB}.o(?, ?, ?)`, [3, 0, 'x']);
  asked++;
  if (text(r.slice(0, 2)) !== text([[{ a: 3 }], [{ b: 6, c: 'x!' }]])) { bad++; console.log(`OUT parameters as a row: ${text(r)}`); }
  await c.end();
  for (const c of con) { await c.query(`DROP DATABASE ${DB}`); await c.query(`DROP DATABASE IF EXISTS ${DB}2`); await c.end(); }
  console.log(`${asked} statements, ${bad} differences`);
  process.exit(bad ? 1 : 0);
})().catch(e => { console.error(e); process.exit(2); });
