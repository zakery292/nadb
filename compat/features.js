// The features of MySQL that check.js measures: one small set of statements
// each, run on nadb and on MySQL. A feature is
//   [name, roadmap id or '', statement, statement, ...]
// and starts with the tables below as FIXTURE makes them. A statement is SQL,
// or { sql, see } where answers cannot be the same word for word:
//   see: 'columns'  only the titles of the columns are compared
//   see: 'works'    only that it is answered, as MySQL does
// ({db} in a statement is the database.)
// What stands here is measured, nothing else: a feature not on the list is
// not covered, and one small example is not the whole of a feature.

const FIXTURE = [
  'DROP VIEW IF EXISTS fv',
  'DROP TABLE IF EXISTS fnew, fchild, fp, fq',
  'CREATE TABLE fp (id INT PRIMARY KEY, g INT, n DECIMAL(8,2), f DOUBLE, t VARCHAR(20), d DATE, dt DATETIME, tm TIME, j JSON, KEY k_g (g))',
  `INSERT INTO fp VALUES (1,1,1.50,0.5,'a','2026-01-05','2026-01-05 10:00:00','10:00:00','{"a":1,"b":["x","y"],"s":"hi"}'),(2,1,2.25,2,'B','2026-02-28','2026-02-28 23:59:59','-01:30:00','{"a":2}'),(3,2,3.00,NULL,'c',NULL,NULL,NULL,NULL),(4,NULL,NULL,4.25,'a b','2024-02-29','2024-02-29 00:00:00','100:00:00','[1,2]')`,
  'CREATE TABLE fq (id INT PRIMARY KEY AUTO_INCREMENT, g INT, t VARCHAR(20))',
  "INSERT INTO fq VALUES (1,1,'x'),(2,2,'y'),(5,9,'z')",
];
const p = 'SELECT * FROM fp ORDER BY id', q = 'SELECT * FROM fq ORDER BY id';
// A function, operator or type each: what it is called, and what is selected of
// it from every row of fp (whose last rows have NULLs).
const each = (of, tail = 'FROM fp ORDER BY id') => Object.entries(of).map(([name, what]) => [name, '', ...[what].flat().map((w) => `SELECT ${w.replace(/\{db\}/g, '{db}')} ${tail}`)]);
const once = (of) => each(of, '').map((f) => f.map((x) => x.trimEnd()));
// Statements whose answer is one line each: [name, statement, ...].
const plain = (list) => list.map(([name, ...st]) => [name, '', ...st]);
// Not asked of the MySQL beside: it would change all of that server.
const alone = (sql) => ({ sql, see: 'alone' });
const columns = (sql) => ({ sql, see: 'columns' }), works = (sql) => ({ sql, see: 'works' });

const FEATURES = {
  Queries: [
    ...plain([
      ['DUAL', 'SELECT 1 x FROM DUAL', 'SELECT 1 x FROM DUAL WHERE 1 = 0'], ['ALL, STRAIGHT_JOIN, SQL_NO_CACHE and others', 'SELECT ALL SQL_NO_CACHE id FROM fp ORDER BY id', 'SELECT STRAIGHT_JOIN HIGH_PRIORITY SQL_SMALL_RESULT SQL_BIG_RESULT SQL_BUFFER_RESULT id FROM fp ORDER BY id'], ['GROUP BY an expression, an alias, a place', 'SELECT id % 2 x, COUNT(*) c FROM fp GROUP BY id % 2 ORDER BY x', 'SELECT id % 2 x, COUNT(*) c FROM fp GROUP BY x ORDER BY x', 'SELECT id % 2 x, COUNT(*) c FROM fp GROUP BY 1 ORDER BY 1'], ['ORDER BY an expression', 'SELECT id FROM fp ORDER BY -id', 'SELECT id FROM fp ORDER BY FIELD(id, 3, 1, 2, 4)'], ['LIMIT a, b', 'SELECT id FROM fp ORDER BY id LIMIT 1, 2'], ['ONLY_FULL_GROUP_BY', 'SELECT g, t FROM fp GROUP BY g'],
      ['TABLE ... ORDER BY, LIMIT', 'TABLE fq ORDER BY id LIMIT 2'], ['VALUES ROW(...)', 'VALUES ROW(1,2), ROW(3,4) ORDER BY column_0 DESC'], ['SELECT ... INTO @v', 'SELECT id, t INTO @a, @b FROM fp WHERE id = 1', 'SELECT @a x, @b y'], ['SELECT ... INTO OUTFILE', "SELECT 1 INTO OUTFILE '/nonexistent/x'"], ['PROCEDURE ANALYSE is gone', 'SELECT id FROM fp PROCEDURE ANALYSE()'], ['Names in backticks, reserved words', 'SELECT `id` `select`, fp.`g` FROM `fp` ORDER BY `select`'], ['Comments: -- , #, /* */, /*!80000 */', 'SELECT 1 /* x */ + 1 a -- y', 'SELECT /*!80000 5 + */ 1 a # z'], ['AS OF a JSON path in ORDER BY', "SELECT id FROM fp ORDER BY j->'$.a', id"], ['PARTITION (p) of a table', 'SELECT id FROM fp PARTITION (p0)'],
      ['IGNORE INDEX, USE INDEX FOR ORDER BY', 'SELECT id FROM fp IGNORE INDEX (k_g) WHERE g = 1 ORDER BY id', 'SELECT id FROM fp USE INDEX FOR ORDER BY (k_g) ORDER BY id'], ['HANDLER', 'HANDLER fp OPEN', 'HANDLER fp READ FIRST', 'HANDLER fp CLOSE'], ['DO', 'DO SLEEP(0)', 'DO 1 + 1, 2'],
    ]),
    ['WHERE, ORDER BY, LIMIT ... OFFSET', '', 'SELECT id, t FROM fp WHERE g = 1 OR n > 2 ORDER BY t DESC, id LIMIT 2 OFFSET 1'],
    ['DISTINCT', '', 'SELECT DISTINCT g FROM fp ORDER BY g'],
    ['GROUP BY, HAVING, aggregates', '', 'SELECT g, COUNT(*) c, SUM(n) s, AVG(n) a, MIN(t) x, MAX(d) y FROM fp GROUP BY g HAVING c > 0 ORDER BY g'],
    ['HAVING without GROUP BY', 'M1.1', 'SELECT id k FROM fp HAVING k > 2 ORDER BY k'],
    ['GROUP_CONCAT', '', "SELECT GROUP_CONCAT(t ORDER BY id DESC SEPARATOR '/') x, GROUP_CONCAT(DISTINCT g ORDER BY g) y FROM fp"],
    ['COUNT(DISTINCT a, b)', '', 'SELECT COUNT(DISTINCT g, id) x FROM fp'],
    ['GROUPING', '', 'SELECT GROUPING(g) x, COUNT(*) c FROM fp WHERE g > 0 GROUP BY g WITH ROLLUP'],
    ['BIT_XOR as window function', '', 'SELECT id, BIT_XOR(id) OVER (ORDER BY id) x FROM fp ORDER BY id'],
    ['WITH ROLLUP', 'M3.3', 'SELECT g, COUNT(*) c FROM fp WHERE g > 0 GROUP BY g WITH ROLLUP'],
    ['LIKE with ESCAPE', '', "SELECT 'a%b' LIKE 'a|%b' ESCAPE '|' x, 'axb' LIKE 'a|%b' ESCAPE '|' y"],
    ['REGEXP', 'M3.3', "SELECT id FROM fp WHERE t REGEXP '^[a-c]$' ORDER BY id"],
    ['Row values: (a, b) = (1, 2), IN', '', 'SELECT id FROM fp WHERE (id, g) IN ((1,1),(3,2)) ORDER BY id'],
    ['COLLATE in a query', 'M1.3', "SELECT id FROM fp WHERE t COLLATE utf8mb4_bin = 'b'"],
    ['Index hints', '', 'SELECT id FROM fp USE INDEX (k_g) WHERE g = 1 ORDER BY id', 'SELECT id FROM fp FORCE INDEX (k_g) WHERE g = 1 ORDER BY id'],
    ['Optimizer hints in a comment', '', 'SELECT /*+ MAX_EXECUTION_TIME(5000) */ id FROM fp WHERE id = 1'],
    ['SQL_CALC_FOUND_ROWS, FOUND_ROWS()', '', 'SELECT SQL_CALC_FOUND_ROWS id FROM fp ORDER BY id LIMIT 1', 'SELECT FOUND_ROWS() x'],
    ['Full-text search', '', 'CREATE TABLE fnew (id INT PRIMARY KEY, body TEXT, FULLTEXT KEY (body))', "INSERT INTO fnew VALUES (1,'red apples'),(2,'green pears')", "SELECT id FROM fnew WHERE MATCH(body) AGAINST ('apples')"],
  ],
  Joins: [
    ...plain([['JOIN, JOIN ... ON', 'SELECT p.id a, q.id b FROM fp p JOIN fq q ON q.g = p.g ORDER BY 1, 2'], ['STRAIGHT_JOIN', 'SELECT p.id a, q.id b FROM fp p STRAIGHT_JOIN fq q ON q.g = p.g ORDER BY 1, 2'], ['A list of tables', 'SELECT p.id a, q.id b FROM fp p, fq q WHERE q.g = p.g ORDER BY 1, 2'], ['LEFT OUTER JOIN ... ON several conditions', 'SELECT p.id a, q.id b FROM fp p LEFT OUTER JOIN fq q ON q.g = p.g AND q.id > 1 ORDER BY 1, 2'], ['{ OJ ... }', 'SELECT p.id a FROM { OJ fp p LEFT OUTER JOIN fq q ON q.g = p.g } ORDER BY 1']]),
    ['INNER, LEFT, CROSS JOIN', '', 'SELECT p.id a, q.id b FROM fp p LEFT JOIN fq q ON q.g = p.g ORDER BY 1, 2', 'SELECT COUNT(*) x FROM fp CROSS JOIN fq'],
    ['RIGHT JOIN', 'M3.3', 'SELECT p.id a, q.id b FROM fp p RIGHT JOIN fq q ON q.g = p.g ORDER BY 1, 2'],
    ['database.table.column', '', 'SELECT {db}.fp.id, {db}.q.t FROM fp JOIN fq q ON {db}.fp.id = {db}.q.id ORDER BY {db}.fp.id'],
    ['USING', '', 'SELECT id, fp.t a, fq.t b FROM fp JOIN fq USING (id) ORDER BY id'],
    ['SELECT * over USING', '', 'SELECT * FROM (SELECT id, g FROM fp) a JOIN (SELECT id, t FROM fq) b USING (id) ORDER BY id'],
    ['NATURAL JOIN', '', 'SELECT COUNT(*) x FROM fp NATURAL JOIN (SELECT id, g FROM fq) z'],
    ['Joins in brackets', '', 'SELECT p.id a, q.id b, r.id c FROM fp p LEFT JOIN (fq q JOIN fq r ON r.id = q.id) ON q.g = p.g ORDER BY 1, 2, 3'],
    ['NATURAL LEFT and RIGHT JOIN', '', 'SELECT * FROM fp NATURAL LEFT JOIN (SELECT id, 5 z FROM fq WHERE id = 1) y ORDER BY id', 'SELECT * FROM (SELECT id, 5 z FROM fq WHERE id = 1) y NATURAL RIGHT JOIN fp ORDER BY id'],
    ['LEFT JOIN LATERAL', '', 'SELECT p.id, z.m FROM fp p LEFT JOIN LATERAL (SELECT q.id m FROM fq q WHERE q.g = p.g ORDER BY q.id DESC LIMIT 1) z ON TRUE ORDER BY 1'],
    ['LATERAL', '', 'SELECT p.id, z.m FROM fp p, LATERAL (SELECT MAX(q.id) m FROM fq q WHERE q.g = p.g) z ORDER BY 1'],
  ],
  'Subqueries and sets': [
    ...plain([['SOME', 'SELECT id FROM fp WHERE id = SOME (SELECT g FROM fq) ORDER BY id'], ['UNION DISTINCT; brackets and LIMIT (PARENTHESIZED QUERY EXPRESSIONS)', '(SELECT id FROM fp ORDER BY id LIMIT 2) UNION DISTINCT (SELECT id FROM fq ORDER BY id DESC LIMIT 1) ORDER BY id'], ['EXCEPT ALL, INTERSECT ALL', 'SELECT g FROM fp EXCEPT ALL SELECT g FROM fq ORDER BY g', 'SELECT g FROM fp INTERSECT ALL SELECT g FROM fq ORDER BY g'], ['A derived table with column names', 'SELECT z.a FROM (SELECT id, g FROM fp) z (a, b) ORDER BY z.a'], ['WITH before UPDATE and DELETE', 'WITH c AS (SELECT 1 i) UPDATE fq SET g = 0 WHERE id IN (SELECT i FROM c)', 'WITH c AS (SELECT 2 i) DELETE FROM fq WHERE id IN (SELECT i FROM c)', q], ['Several WITH, with column names', 'WITH a (x) AS (SELECT 1), b AS (SELECT x + 1 y FROM a) SELECT * FROM a, b'], ['A subquery in FROM of UPDATE', 'UPDATE fp JOIN (SELECT g, COUNT(*) c FROM fq GROUP BY g) z ON z.g = fp.g SET fp.n = z.c', p]]),
    ['A value, IN, EXISTS', '', 'SELECT id, (SELECT MAX(q.id) FROM fq q WHERE q.g = fp.g) m FROM fp WHERE id IN (SELECT id FROM fq) OR EXISTS (SELECT 1 FROM fq q WHERE q.g = fp.g) ORDER BY id'],
    ['ANY, ALL with NULL and with no rows', '', 'SELECT 1 = ANY (SELECT NULL) a, 1 <> ALL (SELECT NULL) b, 1 > ALL (SELECT 1 WHERE 0) c, 1 > ANY (SELECT 1 WHERE 0) d'],
    ['Rows compared: a row of a subquery', '', 'SELECT id FROM fp WHERE (id, g) = (SELECT id, g FROM fp WHERE id = 1)', 'SELECT id FROM fp WHERE (id, g) IN (SELECT id, g FROM fp) ORDER BY id'],
    ['Rows compared with < and >', '', 'SELECT (1, 2) < (1, 3) a, (1, NULL) < (2, 0) b, (1, NULL) = (1, 2) c'],
    ['ANY, ALL', '', 'SELECT id FROM fp WHERE id > ALL (SELECT g FROM fq WHERE g < 3) ORDER BY id', 'SELECT id FROM fp WHERE id = ANY (SELECT g FROM fq) ORDER BY id'],
    ['A row of a subquery', '', 'SELECT id FROM fp WHERE (id, g) IN (SELECT id, g FROM fq) ORDER BY id'],
    ['A column from two levels out', '', 'SELECT id, (SELECT COUNT(*) FROM fq q WHERE EXISTS (SELECT 1 FROM fq r WHERE r.id = q.id AND r.g = fp.g)) x FROM fp ORDER BY id'],
    ['Derived tables', '', 'SELECT z.g, z.c FROM (SELECT g, COUNT(*) c FROM fp GROUP BY g) z WHERE z.c > 1'],
    ['UNION, UNION ALL', '', '(SELECT id FROM fp) UNION (SELECT id FROM fq) ORDER BY id', 'SELECT id FROM fp UNION ALL SELECT id FROM fq ORDER BY id LIMIT 3'],
    ['EXCEPT, INTERSECT', 'M3.3', 'SELECT id FROM fp EXCEPT SELECT id FROM fq ORDER BY id', 'SELECT id FROM fp INTERSECT SELECT id FROM fq ORDER BY id'],
    ['WITH', 'M3.2', 'WITH c AS (SELECT g FROM fp WHERE g > 0) SELECT COUNT(*) x FROM c'],
    ['WITH RECURSIVE', 'M3.2', 'WITH RECURSIVE c AS (SELECT 1 n UNION ALL SELECT n + 1 FROM c WHERE n < 4) SELECT n FROM c'],
  ],
  'Window functions': [
    ...each({
      'CUME_DIST()': 'id, CUME_DIST() OVER (ORDER BY g) a', 'DENSE_RANK()': 'id, DENSE_RANK() OVER (ORDER BY g) a', 'FIRST_VALUE()': 'id, FIRST_VALUE(t) OVER (ORDER BY id) a', 'LAG()': 'id, LAG(t) OVER (ORDER BY id) a, LAG(n, 2, 0) OVER (ORDER BY id) b', 'LAST_VALUE()': 'id, LAST_VALUE(t) OVER (ORDER BY id) a', 'LEAD()': 'id, LEAD(t) OVER (ORDER BY id) a, LEAD(id, 1, 9) OVER (ORDER BY id) b', 'NTH_VALUE()': 'id, NTH_VALUE(t, 2) OVER (ORDER BY id) a', 'NTILE()': 'id, NTILE(2) OVER (ORDER BY id) a', 'PERCENT_RANK()': 'id, PERCENT_RANK() OVER (ORDER BY g) a', 'RANK()': 'id, RANK() OVER (ORDER BY g) a', 'ROW_NUMBER()': 'id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY id) a',
      'An aggregate OVER ()': 'id, SUM(id) OVER () a, COUNT(*) OVER (PARTITION BY g) b, AVG(n) OVER (ORDER BY id) c', 'STDDEV(), VARIANCE() OVER': 'id, STDDEV(id) OVER (ORDER BY id) a, VAR_SAMP(id) OVER (ORDER BY id) b', 'JSON_ARRAYAGG(), JSON_OBJECTAGG() OVER': 'id, JSON_ARRAYAGG(id) OVER (ORDER BY id) a, JSON_OBJECTAGG(id, g) OVER (ORDER BY id) b', 'BIT_AND(), BIT_OR() OVER': 'id, BIT_AND(id) OVER (ORDER BY id) a, BIT_OR(id) OVER (ORDER BY id) b',
      'ROWS BETWEEN': 'id, SUM(id) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) a, SUM(id) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) b', 'RANGE BETWEEN': 'id, SUM(id) OVER (ORDER BY id RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) a',
    }),
    ['WINDOW w AS (...)', '', 'SELECT id, SUM(id) OVER w a, RANK() OVER (w ORDER BY id) b FROM fp WINDOW w AS (PARTITION BY g) ORDER BY id'],
    ['Aggregates with frames', 'M2.3', 'SELECT id, SUM(n) OVER (ORDER BY id ROWS 1 PRECEDING) a, COUNT(*) OVER (ORDER BY d RANGE BETWEEN INTERVAL 1 YEAR PRECEDING AND CURRENT ROW) b FROM fp ORDER BY id'],
  ],
  JSON: [
    ...each({
      'JSON_ARRAY()': "JSON_ARRAY(1, 'x', NULL, n, d) a", 'JSON_ARRAY_APPEND()': "JSON_ARRAY_APPEND(j, '$.b', 1) a", 'JSON_ARRAY_INSERT()': "JSON_ARRAY_INSERT('[1,2]', '$[1]', id) a", 'JSON_CONTAINS()': "JSON_CONTAINS(j, '1', '$.a') a", 'JSON_CONTAINS_PATH()': "JSON_CONTAINS_PATH(j, 'one', '$.b', '$.z') a, JSON_CONTAINS_PATH(j, 'all', '$.b', '$.z') b", 'JSON_DEPTH()': 'JSON_DEPTH(j) a', 'JSON_EXTRACT()': "JSON_EXTRACT(j, '$.b[1]') a, JSON_EXTRACT(j, '$.a', '$.s') b", 'JSON_EXTRACT() with *, ** and last': "JSON_EXTRACT(j, '$.*') a, JSON_EXTRACT(j, '$**.b') b, JSON_EXTRACT(j, '$.b[last]') c, JSON_EXTRACT(j, '$[0 to 1]') d", 'JSON_INSERT()': "JSON_INSERT(j, '$.a', 9, '$.z', 1) a", 'JSON_KEYS()': 'JSON_KEYS(j) a', 'JSON_LENGTH()': "JSON_LENGTH(j) a, JSON_LENGTH(j, '$.b') b", 'JSON_MERGE()': "JSON_MERGE(j, '{\"a\":9}') a", 'JSON_MERGE_PATCH()': "JSON_MERGE_PATCH(j, '{\"a\":null}') a", 'JSON_MERGE_PRESERVE()': "JSON_MERGE_PRESERVE(j, '{\"a\":9}') a", 'JSON_OBJECT()': "JSON_OBJECT('a', id, 'b', t) a", 'JSON_OVERLAPS()': "JSON_OVERLAPS(j, '[2]') a", 'JSON_PRETTY()': 'JSON_PRETTY(j) a', 'JSON_QUOTE()': "JSON_QUOTE(t) a, JSON_QUOTE('\"') b", 'JSON_REMOVE()': "JSON_REMOVE(j, '$.a') a", 'JSON_REPLACE()': "JSON_REPLACE(j, '$.a', 9) a", 'JSON_SCHEMA_VALID()': "JSON_SCHEMA_VALID('{\"type\":\"object\"}', j) a", 'JSON_SCHEMA_VALIDATION_REPORT()': "JSON_SCHEMA_VALIDATION_REPORT('{\"type\":\"object\"}', j) a", 'JSON_SEARCH()': "JSON_SEARCH(j, 'one', 'y') a, JSON_SEARCH(j, 'all', '%') b", 'JSON_SET()': "JSON_SET(j, '$.z', 5) a", 'JSON_STORAGE_FREE()': 'JSON_STORAGE_FREE(j) a', 'JSON_STORAGE_SIZE()': 'JSON_STORAGE_SIZE(j) a', 'JSON_TYPE()': "JSON_TYPE(j) a, JSON_TYPE(j->'$.a') b", 'JSON_UNQUOTE()': "JSON_UNQUOTE(j->'$.s') a", 'JSON_VALID()': "JSON_VALID('{') a, JSON_VALID(j) b, JSON_VALID(t) c", 'JSON_VALUE()': "JSON_VALUE(j, '$.a' RETURNING SIGNED) a, JSON_VALUE(j, '$.s') b", 'MEMBER OF()': "'x' MEMBER OF (j->'$.b') a, id MEMBER OF (j) b", 'CAST AS JSON': "CAST('{\"a\":1}' AS JSON) a, CAST(id AS JSON) b",
    }),
    ['->, ->>, JSON_EXTRACT, JSON_UNQUOTE', 'M2.1', "SELECT j->'$.s' a, j->>'$.s' b, JSON_EXTRACT(j, '$.b[1]') c, JSON_UNQUOTE(j->'$.s') d FROM fp ORDER BY id"],
    ['JSON_VALUE ... DEFAULT ... ON EMPTY', '', "SELECT JSON_VALUE('{}', '$.a' DEFAULT '0' ON EMPTY) x"],
    ['JSON_VALUE ... ERROR ON EMPTY, ON ERROR', '', "SELECT JSON_VALUE(j, '$.b' RETURNING SIGNED DEFAULT -1 ON EMPTY DEFAULT -2 ON ERROR) x FROM fp ORDER BY id"],
    ['JSON_TABLE', 'M3.7', "SELECT * FROM JSON_TABLE('[1,2]', '$[*]' COLUMNS (v INT PATH '$')) z"],
    ['An index over the members of an array', '', "CREATE TABLE fnew (id INT PRIMARY KEY, j JSON, KEY k ((CAST(j->'$.ids' AS UNSIGNED ARRAY))))"],
  ],
  Numbers: [
    ...each({
      'ABS()': 'ABS(-3) a, ABS(n) b, ABS(f) c', 'ACOS()': 'ACOS(0.5) a, ACOS(2) b, ACOS(f) c', 'ASIN()': 'ASIN(0.5) a, ASIN(f) b', 'ATAN()': 'ATAN(1) a, ATAN(n) b, ATAN(1, 2) c', 'ATAN2()': 'ATAN2(1, 2) a, ATAN2(n, f) b',
      'CEIL()': 'CEIL(1.2) a, CEIL(n) b, CEIL(f) c', 'CEILING()': 'CEILING(-1.2) a, CEILING(n) b', 'CONV()': "CONV('ff', 16, 10) a, CONV(id, 10, 2) b, CONV(-17, 10, -18) c", 'COS()': 'COS(1) a, COS(n) b', 'COT()': 'COT(1) a, COT(n) b', 'CRC32()': "CRC32('a') a, CRC32(t) b",
      'DEGREES()': 'DEGREES(1) a, DEGREES(n) b', 'EXP()': 'EXP(1) a, EXP(n) b', 'FLOOR()': 'FLOOR(-1.2) a, FLOOR(n) b, FLOOR(f) c', 'FORMAT()': "FORMAT(1234567.891, 2) a, FORMAT(n, 1) b", 'FORMAT() with a locale': "FORMAT(1234567.891, 2, 'de_DE') a", 'LN()': 'LN(2) a, LN(0) b, LN(n) c', 'LOG()': 'LOG(2) a, LOG(2, 65536) b, LOG(n) c', 'LOG10()': 'LOG10(100) a, LOG10(n) b', 'LOG2()': 'LOG2(8) a, LOG2(n) b',
      'MOD()': 'MOD(7, 3) a, MOD(n, 2) b, MOD(id, 0) c', 'POW()': 'POW(2, 3) a, POW(n, 2) b', 'POWER()': 'POWER(2, -1) a, POWER(f, 2) b', 'RADIANS()': 'RADIANS(90) a, RADIANS(n) b', 'RAND()': 'RAND() < 1 x', 'ROUND()': 'ROUND(2.5) a, ROUND(n, 1) b, ROUND(f) c, ROUND(155, -1) d', 'SIGN()': 'SIGN(-3) a, SIGN(n) b', 'SIN()': 'SIN(1) a, SIN(n) b', 'SQRT()': 'SQRT(16) a, SQRT(-1) b, SQRT(n) c', 'TAN()': 'TAN(1) a, TAN(n) b', 'TRUNCATE()': 'TRUNCATE(1.55, 1) a, TRUNCATE(n, 1) b, TRUNCATE(155, -2) c',
      '+': 'id + 1 a, n + 1.25 b, f + 1 c', '- between two': 'id - 5 a, n - f b', '- before one': '-id a, -n b, -f c', '*': 'id * n a, n * f b', '/': 'id / 3 a, n / 3 b, 1 / 0 c', DIV: 'id DIV 2 a, n DIV 1 b, 5 DIV 0 c', '%, MOD as an operator': '7 % id a, n MOD 2 b',
      '&': '5 & id a', '|': '5 | id a', '^': '5 ^ id a', '~': '~id a', '<<': '1 << id a', '>>': '256 >> id a', 'BIT_COUNT()': 'BIT_COUNT(7) a, BIT_COUNT(id) b, BIT_COUNT(-1) c',
      'CAST AS SIGNED': "CAST('12' AS SIGNED) a, CAST(n AS SIGNED) b, CAST(f AS SIGNED INTEGER) c", 'CAST AS UNSIGNED': 'CAST(id AS UNSIGNED) a, CAST(-1 AS UNSIGNED) b', 'CAST AS DECIMAL': 'CAST(f AS DECIMAL(6,1)) a, CAST(t AS DECIMAL) b', 'CAST AS FLOAT': 'CAST(n AS FLOAT) a', 'CAST AS DOUBLE': 'CAST(n AS DOUBLE) a', 'CAST AS REAL': 'CAST(n AS REAL) a', 'CAST AS YEAR': "CAST(2026 AS YEAR) a, CAST('26' AS YEAR) b",
    }),
    ...once({ 'Numbers: 0x41, x\'41\', 0b11, b\'11\'': "0x41 + 0 a, x'41' + 0 b, 0b11 + 0 c, b'11' + 0 d", 'Numbers: 1e3, .5, 5.': '1e3 a, .5 b, 5. c' }),
    ['Exact decimals, /, DIV, %', 'M1.4', 'SELECT 7 / 2 a, 7 DIV 2 b, 7 % 3 c, 0.1 + 0.2 d, n * 1.10 e, AVG(n) OVER () f FROM fp ORDER BY id'],
    ['PI', 'M3.4', 'SELECT PI() x', 'SELECT PI() + 0.000000000000000000 x'],
    ['Bit operators on binary strings', '', "SELECT HEX(UNHEX('0F0F') & UNHEX('00FF')) a, HEX(~UNHEX('0F')) b"],
    ['CAST and CONVERT of numbers', '', "SELECT CAST('12' AS SIGNED) a, CAST(1.555 AS DECIMAL(6,2)) b, CONVERT('3.7', DOUBLE) c, CAST(-1 AS UNSIGNED) d"],
    ['RAND(seed)', 'M3.4', 'SELECT RAND(1) x'],
    ['RAND(seed) over rows', '', 'SELECT id, RAND(3) a, RAND(id) b FROM fp ORDER BY id'],
    ['Decimals of 39 to 65 digits', '', 'SELECT 99999999999999999999999999999999999999999 x'],
  ],
  Text: [
    ...each({
      'ASCII()': "ASCII('a') a, ASCII(t) b, ASCII('') c", 'BIN()': 'BIN(5) a, BIN(id) b', 'BIT_LENGTH()': "BIT_LENGTH('é') a, BIT_LENGTH(t) b", 'CHAR()': 'HEX(CHAR(77, 121, id)) a', 'CHAR(... USING ...)': 'CHAR(77, 121 USING utf8mb4) a', 'CHAR_LENGTH()': "CHAR_LENGTH('é') a, CHAR_LENGTH(t) b", 'CHARACTER_LENGTH()': 'CHARACTER_LENGTH(t) a', 'CONCAT()': "CONCAT('a', 1, 'b') a, CONCAT(t, n, d) b", 'CONCAT_WS()': "CONCAT_WS('-', 'a', NULL, t) a", 'ELT()': "ELT(2, 'x', 'y') a, ELT(id, 'x', t) b", 'EXPORT_SET()': "EXPORT_SET(5, 'Y', 'N', ',', 4) a, EXPORT_SET(id, 'Y', 'N', '', 3) b", 'FIELD()': "FIELD('b', 'a', 'b') a, FIELD(t, 'c', 'B') b", 'FIND_IN_SET()': "FIND_IN_SET('b', 'a,b') a, FIND_IN_SET(t, 'c,b,a') b", 'FROM_BASE64()': "CAST(FROM_BASE64('YWJj') AS CHAR) a, FROM_BASE64('?') b", 'HEX()': 'HEX(255) a, HEX(t) b, HEX(id) c, HEX(n) d',
      'INSERT()': "INSERT('Quadratic', 3, 4, 'What') a, INSERT(t, 1, 1, 'zz') b", 'INSTR()': "INSTR('foobar', 'BAR') a, INSTR(t, 'b') b", 'LCASE()': 'LCASE(t) a', 'LEFT()': "LEFT('hello', 2) a, LEFT(t, 1) b", 'LENGTH()': "LENGTH('é') a, LENGTH(t) b, LENGTH(n) c", 'LOCATE()': "LOCATE('l', 'hello') a, LOCATE('l', 'hello', 4) b, LOCATE('b', t) c", 'LOWER()': "LOWER('É') a, LOWER(t) b", 'LPAD()': "LPAD('5', 3, '0') a, LPAD(t, 3, 'xy') b", 'LTRIM()': "LTRIM('  a ') a", 'MAKE_SET()': "MAKE_SET(5, 'a', 'b', 'c') a, MAKE_SET(id, t, 'b') b", 'MID()': "MID('hello', 2, 3) a, MID(t, 1, 1) b", 'OCT()': 'OCT(8) a, OCT(id) b', 'OCTET_LENGTH()': 'OCTET_LENGTH(t) a', 'ORD()': "ORD('é') a, ORD(t) b", 'POSITION()': "POSITION('l' IN 'hello') a, POSITION('b' IN t) b", 'QUOTE()': "QUOTE('it''s') a, QUOTE(t) b, QUOTE(NULL) c",
      'REPEAT()': "REPEAT('ab', 2) a, REPEAT(t, id) b", 'REPLACE()': "REPLACE('aXa', 'X', '-') a, REPLACE(t, 'a', 'zz') b", 'REVERSE()': "REVERSE('abc') a, REVERSE(t) b", 'RIGHT()': "RIGHT('hello', 2) a, RIGHT(t, 1) b", 'RPAD()': "RPAD('5', 3, '0') a, RPAD(t, 4, '-') b", 'RTRIM()': "CONCAT(RTRIM(' a  '), '|') a", 'SOUNDEX()': "SOUNDEX('Robert') a, SOUNDEX(t) b", 'SPACE()': "CONCAT(SPACE(3), '|') a", 'SUBSTR()': "SUBSTR('hello', -3, 2) a, SUBSTR(t, 2) b", 'SUBSTRING()': "SUBSTRING('hello', 2, 3) a, SUBSTRING('hello' FROM 2 FOR 2) b, SUBSTRING(t FROM 1) c", 'SUBSTRING_INDEX()': "SUBSTRING_INDEX('a.b.c', '.', 2) a, SUBSTRING_INDEX(t, ' ', -1) b", 'TO_BASE64()': "TO_BASE64('abc') a, TO_BASE64(t) b", 'TRIM()': "TRIM(' a ') a, TRIM(BOTH 'x' FROM 'xax') b, TRIM(LEADING 'a' FROM t) c, TRIM(TRAILING 'b' FROM t) d", 'UCASE()': 'UCASE(t) a', 'UNHEX()': "UNHEX('61') a, CAST(UNHEX(HEX(t)) AS CHAR) b, UNHEX('zz') c", 'UPPER()': "UPPER('é') a, UPPER(t) b", 'WEIGHT_STRING()': "HEX(WEIGHT_STRING('a')) a, HEX(WEIGHT_STRING('ab' AS CHAR(4))) b",
      'CHARSET()': "CHARSET('a') a, CHARSET(t) b, CHARSET(id) c", 'COLLATION()': "COLLATION('a') a, COLLATION(t) b", 'COERCIBILITY()': "COERCIBILITY('a') a, COERCIBILITY(t) b, COERCIBILITY(id) c",
      'CAST AS CHAR': "CAST(n AS CHAR) a, CAST('hello' AS CHAR(2)) b", 'CAST ... CHARACTER SET': "CAST(t AS CHAR CHARACTER SET latin1) a", 'CAST AS NCHAR': 'CAST(t AS NCHAR) a', 'CAST AS BINARY': 'HEX(CAST(t AS BINARY(3))) a', 'CONVERT(x, type)': "CONVERT('12', SIGNED) a, CONVERT(n, CHAR) b",
      'MD5()': "MD5('a') a, MD5(t) b", 'SHA(), SHA1()': "SHA('a') a, SHA1(t) b", 'SHA2()': "SHA2('a', 256) a, SHA2(t, 512) b", 'COMPRESS()': "HEX(COMPRESS('a')) a", 'UNCOMPRESS()': "UNCOMPRESS(UNHEX('02000000789C4B4C0200012600C4')) a", 'UNCOMPRESSED_LENGTH()': "UNCOMPRESSED_LENGTH(UNHEX('02000000789C4B4C0200012600C4')) a", 'AES_ENCRYPT()': "HEX(AES_ENCRYPT('a', 'key')) a, HEX(AES_ENCRYPT(t, 'key')) b", 'AES_DECRYPT()': "CAST(AES_DECRYPT(AES_ENCRYPT(t, 'key'), 'key') AS CHAR) a", 'RANDOM_BYTES()': 'LENGTH(RANDOM_BYTES(16)) a', 'STATEMENT_DIGEST()': "STATEMENT_DIGEST('SELECT 1') a", 'STATEMENT_DIGEST_TEXT()': "STATEMENT_DIGEST_TEXT('SELECT 1, 2 FROM t') a", 'VALIDATE_PASSWORD_STRENGTH()': "VALIDATE_PASSWORD_STRENGTH('abc') a",
      'EXTRACTVALUE()': "EXTRACTVALUE('<a>1</a>', '/a') a", 'UPDATEXML()': "UPDATEXML('<a>1</a>', '/a', '<b/>') a", 'LOAD_FILE()': "LOAD_FILE('/nonexistent') a",
      "N'text'": "N'a' a", "_charset'text'": "_latin1'a' a, _binary'a' b", 'COLLATION and = of a text with a character set': "COLLATION(N'a') a, COLLATION(_latin1 x'E9') b, N'a' = 'A' c, _latin1 x'E9' = 'É' d", 'HEX and LENGTH of a latin1 text': "HEX(CONVERT('é' USING latin1)) a, LENGTH(CONVERT('é' USING latin1)) b", 'Texts one behind the other': "'a' 'b' a", 'A text in double quotes': '"a" a',
    }),
    ['SET NAMES ... COLLATE decides how texts of the statement compare', '', 'SET NAMES utf8mb4 COLLATE utf8mb4_bin', "SELECT 'a' = 'A' x", 'SET NAMES utf8mb4'],
    ['An illegal mix of collations is 1267', '', "SELECT N'😀' = '😀' x"], ['COLLATE of another character set is 1253', '', "SELECT _latin1'a' COLLATE utf8mb4_bin x"],
    ['block_encryption_mode', '', "SET SESSION block_encryption_mode = 'aes-256-cbc'", "SELECT HEX(AES_ENCRYPT('a', 'key', '1234567890123456')) x", 'SET SESSION block_encryption_mode = DEFAULT'],
    ['AES_ENCRYPT with a key derivation function', '', "SELECT HEX(AES_ENCRYPT('a', 'key', '', 'hkdf')) x"],
    ['CONVERT ... USING, introducers', '', "SELECT CONVERT('a' USING utf8mb4) a, _utf8mb4'b' b"],
  ],
  'Dates and times': [
    ...each({
      '+ INTERVAL, - INTERVAL': 'd + INTERVAL 1 MONTH a, dt - INTERVAL 90 MINUTE b, INTERVAL 1 DAY + d c', 'INTERVAL of two units': "dt + INTERVAL '1:30' HOUR_MINUTE a, d + INTERVAL '1-2' YEAR_MONTH b, dt + INTERVAL '1 2:3:4.5' DAY_MICROSECOND c", 'INTERVAL ... QUARTER, WEEK': 'd + INTERVAL 1 QUARTER a, d + INTERVAL 2 WEEK b',
      'ADDDATE()': 'ADDDATE(d, 31) a, ADDDATE(dt, INTERVAL 1 HOUR) b', 'ADDTIME()': "ADDTIME(tm, '00:30:00') a, ADDTIME(dt, '1 1:1:1') b", 'CONVERT_TZ()': "CONVERT_TZ(dt, '+00:00', '+05:30') a", 'DATE()': "DATE(dt) a, DATE('2026-01-05 10:00:00') b", 'DATE_ADD()': 'DATE_ADD(d, INTERVAL 1 YEAR) a, DATE_ADD(d, INTERVAL 1 SECOND) b', 'DATE_FORMAT()': "DATE_FORMAT(dt, '%W %d %M %Y %H:%i') a, DATE_FORMAT(d, '%a %b %c %D %e %f %h %I %j %k %l %m %p %r %S %T %U %u %V %v %w %X %x %y') b", 'DATE_SUB()': 'DATE_SUB(dt, INTERVAL 90 MINUTE) a', 'DATEDIFF()': "DATEDIFF(d, '2026-01-01') a", 'DAY()': 'DAY(d) a', 'DAYNAME()': 'DAYNAME(d) a', 'DAYOFMONTH()': 'DAYOFMONTH(dt) a', 'DAYOFWEEK()': 'DAYOFWEEK(d) a', 'DAYOFYEAR()': 'DAYOFYEAR(d) a',
      'EXTRACT()': 'EXTRACT(YEAR FROM d) a, EXTRACT(YEAR_MONTH FROM d) b, EXTRACT(DAY_MINUTE FROM dt) c, EXTRACT(HOUR FROM tm) d', 'FROM_DAYS()': 'FROM_DAYS(740000 + id) a', 'FROM_UNIXTIME()': "FROM_UNIXTIME(86400) a, FROM_UNIXTIME(id * 1.5) b, FROM_UNIXTIME(86400, '%Y') c", 'GET_FORMAT()': "GET_FORMAT(DATE, 'EUR') a, GET_FORMAT(DATETIME, 'ISO') b, GET_FORMAT(TIME, 'USA') c", 'HOUR()': 'HOUR(tm) a, HOUR(dt) b', 'LAST_DAY()': 'LAST_DAY(d) a', 'MAKEDATE()': 'MAKEDATE(2026, 32) a, MAKEDATE(2026, id - 1) b', 'MAKETIME()': 'MAKETIME(12, 15, 30) a, MAKETIME(id, 1, 2.5) b', 'MICROSECOND()': "MICROSECOND('12:00:00.123456') a, MICROSECOND(dt) b", 'MINUTE()': 'MINUTE(tm) a', 'MONTH()': 'MONTH(d) a', 'MONTHNAME()': 'MONTHNAME(d) a', 'PERIOD_ADD()': 'PERIOD_ADD(202601, 2) a', 'PERIOD_DIFF()': 'PERIOD_DIFF(202601, 202511) a', 'QUARTER()': 'QUARTER(d) a', 'SEC_TO_TIME()': 'SEC_TO_TIME(2378) a, SEC_TO_TIME(id * 1.5) b', 'SECOND()': 'SECOND(dt) a', 'STR_TO_DATE()': "STR_TO_DATE('05/01/2026', '%d/%m/%Y') a, STR_TO_DATE('10:11', '%H:%i') b, STR_TO_DATE('x', '%d') c",
      'SUBDATE()': 'SUBDATE(d, 31) a, SUBDATE(d, INTERVAL 1 DAY) b', 'SUBTIME()': "SUBTIME(tm, '1:0:0') a, SUBTIME(dt, '0:0:1.5') b", 'TIME()': "TIME(dt) a, TIME('2026-01-05 10:00:00.5') b", 'TIME_FORMAT()': "TIME_FORMAT(tm, '%H %k %h %i %p') a", 'TIME_TO_SEC()': 'TIME_TO_SEC(tm) a', 'TIMEDIFF()': "TIMEDIFF(tm, '01:00:00') a, TIMEDIFF(dt, '2026-01-01 00:00:00') b", 'TIMESTAMP()': "TIMESTAMP(d) a, TIMESTAMP(d, '12:00:00') b", 'TIMESTAMPADD()': 'TIMESTAMPADD(MINUTE, 1, dt) a, TIMESTAMPADD(WEEK, 1, d) b', 'TIMESTAMPDIFF()': "TIMESTAMPDIFF(HOUR, dt, '2026-03-01') a, TIMESTAMPDIFF(MONTH, d, '2027-01-01') b", 'TO_DAYS()': 'TO_DAYS(d) a', 'TO_SECONDS()': 'TO_SECONDS(dt) a', 'UNIX_TIMESTAMP()': "UNIX_TIMESTAMP(dt) a, UNIX_TIMESTAMP(d) b, UNIX_TIMESTAMP() > 0 c", 'WEEK()': 'WEEK(d) a, WEEK(d, 3) b', 'WEEKDAY()': 'WEEKDAY(d) a', 'WEEKOFYEAR()': 'WEEKOFYEAR(d) a', 'YEAR()': 'YEAR(d) a', 'YEARWEEK()': 'YEARWEEK(d) a, YEARWEEK(d, 1) b',
      "DATE'...', TIME'...', TIMESTAMP'...'": "DATE'2026-01-05' a, TIME'10:00:00' b, TIMESTAMP'2026-01-05 10:00:00' c, {d '2026-01-05'} e, {ts '2026-01-05 10:00:00'} f", 'AT TIME ZONE': "CAST(TIMESTAMP'2026-01-05 10:00:00' AT TIME ZONE '+00:00' AS DATETIME) a",
    }),
    ...once({
      'CURDATE()': "CURDATE() > '2020-01-01' a, CURDATE() + 0 > 20200101 b", 'CURRENT_DATE': "CURRENT_DATE > '2020-01-01' a, CURRENT_DATE() > '2020-01-01' b", 'CURTIME()': "CURTIME() >= '00:00:00' a, LENGTH(CURTIME(3)) b", 'CURRENT_TIME': "CURRENT_TIME >= '00:00:00' a, CURRENT_TIME() >= '00:00:00' b", 'NOW()': "NOW() > '2020-01-01' a, LENGTH(NOW(6)) b", 'CURRENT_TIMESTAMP': "CURRENT_TIMESTAMP > '2020-01-01' a, LENGTH(CURRENT_TIMESTAMP(3)) b", 'LOCALTIME': "LOCALTIME > '2020-01-01' a, LOCALTIME() > '2020-01-01' b", 'LOCALTIMESTAMP': "LOCALTIMESTAMP > '2020-01-01' a, LOCALTIMESTAMP() > '2020-01-01' b", 'SYSDATE()': "SYSDATE() > '2020-01-01' a", 'UTC_DATE': "UTC_DATE > '2020-01-01' a, UTC_DATE() > '2020-01-01' b", 'UTC_TIME': "UTC_TIME >= '00:00:00' a, UTC_TIME() >= '00:00:00' b", 'UTC_TIMESTAMP': "UTC_TIMESTAMP > '2020-01-01' a, UTC_TIMESTAMP(3) > '2020-01-01' b",
    }),
    ['Named time zones', '', "SELECT CONVERT_TZ('2026-07-01 12:00:00', 'UTC', 'Europe/Paris') x"],
    ['SET time_zone to a name', '', "SET time_zone = 'Europe/London'", "SELECT UNIX_TIMESTAMP('2026-07-01 12:00:00') x", "SET time_zone = '+00:00'"],
    ['SET time_zone', '', "SET time_zone = '+02:00'", 'SELECT FROM_UNIXTIME(0) x', "SET time_zone = '+00:00'"],
    ['TIME columns: compare, sort, TIMEDIFF, ADDTIME', 'M1.2', "SELECT id FROM fp WHERE tm > '9:30' ORDER BY tm", "SELECT TIMEDIFF(tm, '01:00:00') a, ADDTIME(tm, '00:30:00') b, TIME_TO_SEC(tm) c FROM fp ORDER BY id"],
    ['CAST AS DATE, DATETIME, TIME', 'M1.5', "SELECT CAST('2026-1-5' AS DATE) a, CAST('2026-01-05' AS DATETIME) b, CAST('9:5' AS TIME) c"],
  ],
  Writes: [
    ...plain([
      ['INSERT LOW_PRIORITY, HIGH_PRIORITY, DELAYED', "INSERT LOW_PRIORITY INTO fq VALUES (10, 1, 'a')", "INSERT HIGH_PRIORITY INTO fq VALUES (11, 1, 'a')", "INSERT DELAYED INTO fq VALUES (12, 1, 'a')", q], ['INSERT ... VALUES ROW()', "INSERT INTO fq VALUES ROW(10, 1, 'a')", q], ['INSERT ... TABLE', 'CREATE TABLE fnew LIKE fq', 'INSERT INTO fnew TABLE fq', 'SELECT COUNT(*) x FROM fnew'], ['INSERT ... DEFAULT(column), expressions', 'INSERT INTO fq (id, g, t) VALUES (3 * 7, id + 1, DEFAULT(t))', q], ['INSERT ... WITH ... SELECT', "INSERT INTO fq (id, t) WITH c AS (SELECT 30 i) SELECT i, 'c' FROM c", q],
      ['REPLACE ... SET, REPLACE ... SELECT', 'REPLACE INTO fq SET id = 1, g = 7', 'REPLACE INTO fq (id, g) SELECT id, 9 FROM fp WHERE id = 2', q], ['UPDATE LOW_PRIORITY, DEFAULT', 'UPDATE LOW_PRIORITY fq SET g = DEFAULT WHERE id = 1', q], ['UPDATE of several tables', 'UPDATE fp, fq SET fp.t = fq.t, fq.g = 0 WHERE fp.id = fq.id', p, q], ['DELETE LOW_PRIORITY, QUICK', 'DELETE LOW_PRIORITY QUICK FROM fq WHERE id = 1', q], ['DELETE FROM a, b USING', 'DELETE FROM a, b USING fp a JOIN fq b ON a.id = b.id WHERE a.id = 1', p, q], ['DELETE with an alias', 'DELETE FROM fq AS z WHERE z.id = 1', q],
      ['LOAD DATA LOCAL', "LOAD DATA LOCAL INFILE '/nonexistent' INTO TABLE fq"], ['LOAD XML', "LOAD XML INFILE '/nonexistent' INTO TABLE fq"], ['IMPORT TABLE', "IMPORT TABLE FROM '/nonexistent.sdi'"], ['Foreign keys: RESTRICT, NO ACTION, ON UPDATE', 'CREATE TABLE fnew (id INT PRIMARY KEY)', 'INSERT INTO fnew VALUES (1),(2)', 'CREATE TABLE fchild (id INT PRIMARY KEY, a INT, FOREIGN KEY (a) REFERENCES fnew (id) ON DELETE RESTRICT ON UPDATE CASCADE)', 'INSERT INTO fchild VALUES (1, 1)', 'UPDATE fnew SET id = 5 WHERE id = 1', 'SELECT * FROM fchild', 'DELETE FROM fnew WHERE id = 5'],
    ]),
    ['INSERT, several rows, DEFAULT', '', "INSERT INTO fq (id, t) VALUES (10, 'a'), (11, DEFAULT)", q],
    ['INSERT INTO t VALUES ()', 'M3.7', 'INSERT INTO fq VALUES ()', q],
    ['INSERT ... SET', '', "INSERT INTO fq SET g = 3, t = 's'", q],
    ['INSERT IGNORE', '', "INSERT IGNORE INTO fq VALUES (1, 1, 'dup'), (7, 1, 'new')", q],
    ['ON DUPLICATE KEY UPDATE with VALUES()', '', "INSERT INTO fq VALUES (1, 4, 'new') ON DUPLICATE KEY UPDATE g = VALUES(g), t = CONCAT(t, '!')", q],
    ['ON DUPLICATE KEY UPDATE with a column of the SELECT', '', 'INSERT INTO fq (id, g) SELECT p.id, 8 FROM fp p WHERE p.id = 1 ON DUPLICATE KEY UPDATE g = p.id + 40', q],
    ['ON DUPLICATE KEY UPDATE with a row alias', 'M3.1', "INSERT INTO fq VALUES (1, 4, 'new') AS n ON DUPLICATE KEY UPDATE g = n.g", q],
    ['ON DUPLICATE KEY UPDATE with a subquery', '', 'INSERT INTO fq VALUES (1, 4, NULL) AS n ON DUPLICATE KEY UPDATE g = (SELECT COUNT(*) FROM fp WHERE fp.id >= n.id)', q],
    ['Subquery in VALUES', '', 'INSERT INTO fq (id, g) VALUES (12, (SELECT COUNT(*) FROM fp))', q],
    ['INSERT IGNORE that adjusts a value', '', "INSERT IGNORE INTO fq (id, g) VALUES (13, '7x')", 'SHOW WARNINGS', q],
    ['UPDATE IGNORE', '', 'UPDATE IGNORE fp SET id = id + 1 ORDER BY id', 'SHOW WARNINGS', p],
    ['DELETE IGNORE', '', 'DELETE IGNORE FROM fp WHERE id = 1', p],
    ['REPLACE', '', "REPLACE INTO fq VALUES (1, 4, 'new')", q],
    ['INSERT ... SELECT', 'M3.1', 'INSERT INTO fq SELECT id + 10, g, t FROM fp', q],
    ['UPDATE and DELETE with ORDER BY, LIMIT', '', "UPDATE fp SET t = 'z' WHERE g = 1 ORDER BY id DESC LIMIT 1", 'DELETE FROM fp ORDER BY id DESC LIMIT 1', p],
    ['UPDATE ... JOIN', 'M2.2', 'UPDATE fp JOIN fq ON fp.id = fq.id SET fp.t = fq.t', p],
    ['DELETE ... JOIN', 'M2.2', 'DELETE fp FROM fp JOIN fq ON fp.id = fq.id WHERE fq.id = 2', p],
    ['AUTO_INCREMENT after a refused insert', 'CREATE TABLE fnew (id INT AUTO_INCREMENT PRIMARY KEY, u INT UNIQUE)', 'INSERT INTO fnew (u) VALUES (1)', 'INSERT INTO fnew (u) VALUES (1)', 'INSERT INTO fnew (u) VALUES (2)', 'SELECT * FROM fnew'], ['LAST_INSERT_ID', '', "INSERT INTO fq (t) VALUES ('n')", 'SELECT LAST_INSERT_ID() x', 'SELECT MAX(id) x FROM fq'],
    ['ROW_COUNT()', '', 'DELETE FROM fq WHERE id < 3', 'SELECT ROW_COUNT() x'],
    ['Foreign keys with CASCADE and SET NULL', '', 'CREATE TABLE fnew (id INT PRIMARY KEY)', 'INSERT INTO fnew VALUES (1),(2)', 'CREATE TABLE fchild (id INT PRIMARY KEY, a INT, b INT, FOREIGN KEY (a) REFERENCES fnew (id) ON DELETE CASCADE, FOREIGN KEY (b) REFERENCES fnew (id) ON DELETE SET NULL)', 'INSERT INTO fchild VALUES (1,1,NULL),(2,2,1)', 'DELETE FROM fnew WHERE id = 1', 'SELECT * FROM fchild ORDER BY id'],
    ['CHECK as a line of the table', '', 'CREATE TABLE fnew (id INT PRIMARY KEY, n INT, CONSTRAINT c CHECK (n > 0))', 'INSERT INTO fnew VALUES (1, -1)'],
    ['CHECK behind a column', '', 'CREATE TABLE fnew (id INT PRIMARY KEY, n INT CHECK (n > 0))', 'INSERT INTO fnew VALUES (1, -1)'],
    ['LOAD DATA', '', "LOAD DATA INFILE '/nonexistent' INTO TABLE fq"],
  ],
  'Transactions and locks': [
    ...plain([
      ['BEGIN WORK, COMMIT AND CHAIN, RELEASE SAVEPOINT', 'BEGIN WORK', 'SAVEPOINT a', 'RELEASE SAVEPOINT a', 'DELETE FROM fq WHERE id = 1', 'COMMIT AND CHAIN', 'DELETE FROM fq', 'ROLLBACK AND NO CHAIN', q], ['START TRANSACTION WITH CONSISTENT SNAPSHOT, READ WRITE', 'START TRANSACTION WITH CONSISTENT SNAPSHOT', 'COMMIT', 'START TRANSACTION READ WRITE', 'COMMIT'], ['SET autocommit', 'SET autocommit = 0', 'DELETE FROM fq', 'ROLLBACK', q, 'SET autocommit = 1'], ['DDL ends a transaction', 'BEGIN', 'DELETE FROM fq WHERE id = 1', 'CREATE TABLE fnew (id INT PRIMARY KEY)', 'ROLLBACK', q],
      ['READ UNCOMMITTED, SERIALIZABLE', 'SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE', 'SELECT COUNT(*) x FROM fp', 'SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED', 'SELECT COUNT(*) x FROM fp'], ['LOCK IN SHARE MODE', 'SELECT id FROM fp WHERE id = 1 LOCK IN SHARE MODE'], ['LOCK TABLES ... READ, WRITE', 'LOCK TABLES fp READ, fq AS z WRITE', 'SELECT COUNT(*) x FROM fp', 'UNLOCK TABLES'], ['LOCK TABLES keeps to its tables', 'LOCK TABLES fp READ', 'SELECT COUNT(*) x FROM fq'], ['LOCK INSTANCE FOR BACKUP', alone('LOCK INSTANCE FOR BACKUP'), alone('UNLOCK INSTANCE')],
    ]),
    ['BEGIN, COMMIT, ROLLBACK, SAVEPOINT, ROLLBACK TO SAVEPOINT', '', 'BEGIN', 'DELETE FROM fq WHERE id = 1', 'SAVEPOINT s', 'DELETE FROM fq', 'ROLLBACK TO s', q, 'ROLLBACK', q],
    ['START TRANSACTION READ ONLY', '', 'START TRANSACTION READ ONLY', 'SELECT COUNT(*) x FROM fq', 'DELETE FROM fq', 'COMMIT'],
    ['SET TRANSACTION ISOLATION LEVEL', '', 'SET TRANSACTION ISOLATION LEVEL READ COMMITTED', 'SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ'],
    ['FOR UPDATE, FOR SHARE, NOWAIT', 'M2.6', 'SELECT id FROM fp WHERE id = 1 FOR UPDATE', 'SELECT id FROM fp WHERE id = 1 FOR SHARE', 'SELECT id FROM fp WHERE id = 1 FOR UPDATE NOWAIT'],
    ['FOR UPDATE SKIP LOCKED', 'M2.6', 'SELECT id FROM fp WHERE id = 1 FOR UPDATE SKIP LOCKED'],
    ['FOR UPDATE NOWAIT, FOR SHARE OF', 'M5.7', 'SELECT id FROM fp WHERE id = 1 FOR UPDATE NOWAIT', 'SELECT p.id FROM fp p JOIN fp q ON q.id = p.id WHERE p.id = 1 FOR SHARE OF p, q SKIP LOCKED'],
  ],
  Schema: [
    ...plain([
      ['CREATE TABLE IF NOT EXISTS', 'CREATE TABLE IF NOT EXISTS fp (id INT)', 'SHOW WARNINGS'], ['DROP TABLE of several, IF EXISTS, CASCADE', 'DROP TABLE IF EXISTS fq, no_such_table_here RESTRICT', 'SHOW WARNINGS'], ['Constraint names, UNIQUE, KEY behind a column', 'CREATE TABLE fnew (id INT KEY, a INT UNIQUE, b INT, CONSTRAINT u UNIQUE KEY (b), CONSTRAINT z CHECK (b > 0))', 'SHOW CREATE TABLE fnew'], ['COMMENT of a table, a column, a key', "CREATE TABLE fnew (id INT PRIMARY KEY COMMENT 'c', b INT, KEY k (b) COMMENT 'k') COMMENT = 't'", 'SHOW CREATE TABLE fnew'], ['Invisible columns', 'CREATE TABLE fnew (id INT PRIMARY KEY, b INT INVISIBLE)', 'INSERT INTO fnew VALUES (1)', 'SELECT * FROM fnew', 'SELECT id, b FROM fnew'], ['USING BTREE, USING HASH', 'CREATE TABLE fnew (id INT, b INT, PRIMARY KEY USING BTREE (id), KEY k (b) USING HASH)'], ['CHECK ... NOT ENFORCED', 'CREATE TABLE fnew (id INT PRIMARY KEY, n INT, CONSTRAINT c CHECK (n > 0) NOT ENFORCED)', 'INSERT INTO fnew VALUES (1, -1)', 'SELECT * FROM fnew'], ['Column format, STORAGE, ENGINE_ATTRIBUTE', 'CREATE TABLE fnew (id INT PRIMARY KEY COLUMN_FORMAT DYNAMIC STORAGE DISK)'], ['SRID of a column', 'CREATE TABLE fnew (id INT PRIMARY KEY, p GEOMETRY NOT NULL SRID 0)'],
      ['ENGINE, AUTO_INCREMENT, CHARSET, COLLATE', 'CREATE TABLE fnew (id INT AUTO_INCREMENT PRIMARY KEY) ENGINE=InnoDB AUTO_INCREMENT=100 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci', 'INSERT INTO fnew VALUES ()', 'SELECT * FROM fnew', 'SHOW CREATE TABLE fnew'], ['ROW_FORMAT, KEY_BLOCK_SIZE, STATS_..., MAX_ROWS', 'CREATE TABLE fnew (id INT PRIMARY KEY) ROW_FORMAT=DYNAMIC STATS_PERSISTENT=1 STATS_AUTO_RECALC=0 STATS_SAMPLE_PAGES=20 MAX_ROWS=5 MIN_ROWS=1 AVG_ROW_LENGTH=9'], ['ENGINE=MEMORY', 'CREATE TABLE fnew (id INT PRIMARY KEY) ENGINE=MEMORY', 'INSERT INTO fnew VALUES (1)', 'SELECT ENGINE x FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = \'fnew\''], ['ENGINE=MyISAM', 'CREATE TABLE fnew (id INT PRIMARY KEY) ENGINE=MyISAM', 'BEGIN', 'INSERT INTO fnew VALUES (1)', 'ROLLBACK', 'SELECT COUNT(*) x FROM fnew'], ['ENGINE=MERGE, UNION', 'CREATE TABLE fnew (id INT) ENGINE=MyISAM', 'CREATE TABLE fchild (id INT) ENGINE=MERGE UNION=(fnew)'], ['ENGINE=CSV, ARCHIVE, BLACKHOLE', 'CREATE TABLE fnew (id INT NOT NULL) ENGINE=BLACKHOLE', 'INSERT INTO fnew VALUES (1)', 'SELECT COUNT(*) x FROM fnew'], ['COMPRESSION, ENCRYPTION, TABLESPACE', "CREATE TABLE fnew (id INT PRIMARY KEY) COMPRESSION='ZLIB'", "ALTER TABLE fnew COMPRESSION='NONE'"], ['DATA DIRECTORY', "CREATE TABLE fnew (id INT PRIMARY KEY) DATA DIRECTORY='/nonexistent'"],
      ['CREATE TABLE ... SELECT with IGNORE, REPLACE', 'CREATE TABLE fnew (g INT PRIMARY KEY) REPLACE AS SELECT 1 g, id FROM fp ORDER BY id', 'SELECT * FROM fnew'], ['ALTER ... ADD COLUMN (a, b), FIRST', 'ALTER TABLE fq ADD COLUMN (a INT, b INT DEFAULT 2), ADD z INT FIRST', q], ['ALTER ... RENAME COLUMN, INDEX, TO', 'ALTER TABLE fp RENAME COLUMN g TO gg, RENAME INDEX k_g TO k_h', 'SHOW CREATE TABLE fp', 'ALTER TABLE fp RENAME TO fnew', 'SELECT COUNT(gg) x FROM fnew'], ['ALTER ... RENAME COLUMN that a foreign key of another table refers to', 'CREATE TABLE fnew (id INT PRIMARY KEY)', 'CREATE TABLE fchild (id INT PRIMARY KEY, a INT, CONSTRAINT x FOREIGN KEY (a) REFERENCES fnew (id))', 'ALTER TABLE fnew RENAME COLUMN id TO nid', 'SHOW CREATE TABLE fchild'], ['ALTER ... DROP and ADD PRIMARY KEY', 'ALTER TABLE fp DROP PRIMARY KEY, ADD PRIMARY KEY (id, t)'], ['ALTER ... ADD and DROP FOREIGN KEY', 'CREATE TABLE fnew (id INT PRIMARY KEY)', 'CREATE TABLE fchild (id INT PRIMARY KEY, a INT)', 'ALTER TABLE fchild ADD CONSTRAINT x FOREIGN KEY (a) REFERENCES fnew (id)', 'INSERT INTO fchild VALUES (1, 5)', 'ALTER TABLE fchild DROP FOREIGN KEY x', 'INSERT INTO fchild VALUES (1, 5)'], ['ALTER ... ADD, DROP, ALTER CHECK', 'ALTER TABLE fq ADD CONSTRAINT c CHECK (g < 100)', 'INSERT INTO fq VALUES (8, 200, NULL)', 'ALTER TABLE fq ALTER CHECK c NOT ENFORCED', 'INSERT INTO fq VALUES (8, 200, NULL)', 'ALTER TABLE fq DROP CHECK c'], ['ALTER ... ALTER INDEX VISIBLE, ALTER COLUMN VISIBLE', 'ALTER TABLE fp ALTER INDEX k_g INVISIBLE', 'ALTER TABLE fp ALTER INDEX k_g VISIBLE', 'ALTER TABLE fq ALTER COLUMN t SET INVISIBLE', q], ['ALTER ... AUTO_INCREMENT, ENGINE, FORCE', 'ALTER TABLE fq AUTO_INCREMENT = 50', "INSERT INTO fq (t) VALUES ('n')", q, 'ALTER TABLE fq ENGINE=InnoDB', 'ALTER TABLE fq FORCE'], ['ALTER ... ORDER BY', 'ALTER TABLE fq ORDER BY g'], ['ALTER ... DISABLE KEYS, ENABLE KEYS', 'ALTER TABLE fq DISABLE KEYS', 'ALTER TABLE fq ENABLE KEYS'], ['ALTER ... DISCARD TABLESPACE', 'ALTER TABLE fq DISCARD TABLESPACE'], ['ALTER ... MODIFY a type with rows', 'ALTER TABLE fp MODIFY g VARCHAR(5), MODIFY n INT', p],
      ['CREATE UNIQUE INDEX, with options', "CREATE UNIQUE INDEX u ON fq (t) COMMENT 'x' ALGORITHM=INPLACE LOCK=NONE", "INSERT INTO fq (t) VALUES ('x')"], ['CREATE FULLTEXT INDEX', 'CREATE FULLTEXT INDEX ft ON fp (t)'], ['CREATE SPATIAL INDEX', 'CREATE TABLE fnew (id INT PRIMARY KEY, p GEOMETRY NOT NULL SRID 0)', 'CREATE SPATIAL INDEX s ON fnew (p)'], ['CREATE DATABASE, SCHEMA', 'CREATE DATABASE {db}_probe CHARACTER SET utf8mb4 COLLATE utf8mb4_bin', 'SHOW CREATE DATABASE {db}_probe', 'DROP SCHEMA {db}_probe'], ['ALTER DATABASE, ALTER SCHEMA', 'CREATE SCHEMA {db}_probe', 'ALTER DATABASE {db}_probe COLLATE utf8mb4_bin', 'SHOW CREATE SCHEMA {db}_probe', 'DROP DATABASE {db}_probe'], ['CREATE OR REPLACE VIEW, column names, ALTER VIEW', 'CREATE OR REPLACE VIEW fv (a) AS SELECT id FROM fp', 'CREATE OR REPLACE ALGORITHM=MERGE SQL SECURITY INVOKER VIEW fv AS SELECT g FROM fp WHERE id = 1', 'SELECT * FROM fv', 'ALTER VIEW fv AS SELECT 5 x', 'SELECT * FROM fv'], ['View WITH CHECK OPTION', 'CREATE VIEW fv AS SELECT id, g FROM fq WHERE g < 5 WITH CASCADED CHECK OPTION', 'INSERT INTO fv VALUES (20, 9)'], ['SQL modes: ANSI_QUOTES, PIPES_AS_CONCAT', "SET SESSION sql_mode = 'ANSI_QUOTES,PIPES_AS_CONCAT'", 'SELECT "id" || \'x\' a FROM fp ORDER BY id'],
      ['CREATE TABLESPACE', alone("CREATE TABLESPACE compat_probe ADD DATAFILE 'compat_probe.ibd'")], ['ALTER TABLESPACE, DROP TABLESPACE', alone("ALTER TABLESPACE compat_probe RENAME TO compat_probe2"), alone('DROP TABLESPACE compat_probe2')], ['CREATE LOGFILE GROUP, ALTER LOGFILE GROUP', alone("CREATE LOGFILE GROUP compat_probe ADD UNDOFILE 'x' ENGINE=NDB")], ['CREATE SERVER', alone("CREATE SERVER compat_probe FOREIGN DATA WRAPPER mysql OPTIONS (USER 'x')")], ['ALTER SERVER, DROP SERVER', alone("ALTER SERVER compat_probe OPTIONS (USER 'y')"), alone('DROP SERVER compat_probe')], ['ALTER INSTANCE', alone('ALTER INSTANCE ROTATE INNODB MASTER KEY')],
      ['ALTER EVENT', 'ALTER EVENT fev DISABLE'], ['ALTER PROCEDURE, ALTER FUNCTION', "ALTER PROCEDURE fproc COMMENT 'x'"], ['CALL', 'CALL no_such_procedure_here()'], ['DROP PROCEDURE, FUNCTION, TRIGGER, EVENT IF EXISTS', 'DROP PROCEDURE IF EXISTS fproc', 'DROP FUNCTION IF EXISTS ffun', 'DROP TRIGGER IF EXISTS ftr', 'DROP EVENT IF EXISTS fev'], ['CREATE FUNCTION ... SONAME (a LOADABLE FUNCTION)', alone("CREATE FUNCTION compat_probe RETURNS INTEGER SONAME 'x.so'")],
    ]),
    ['Column types', '', "CREATE TABLE fnew (id BIGINT UNSIGNED PRIMARY KEY, a TINYINT(1), b FLOAT, c CHAR(3), d ENUM('x','y'), e SET('p','q'), f BLOB, g TIMESTAMP NULL, h YEAR, k BINARY(2))", "INSERT INTO fnew VALUES (1, 1, 1.5, 'abc', 'y', 'p,q', 'zz', '2026-01-05 10:00:00', 2026, 'ab')", 'SELECT id, a, b, c, d, e, HEX(f) f, g, h, HEX(k) k FROM fnew'],
    ['CHAR drops trailing spaces', 'M5.7', 'CREATE TABLE fnew (id INT PRIMARY KEY, c CHAR(5), b BINARY(4), UNIQUE KEY (c))', "INSERT INTO fnew VALUES (1, 'ab  ', 'ab'), (2, 'abcde  ', '')", "SELECT id, CONCAT(c, '|') x, LENGTH(c) l, HEX(b) h FROM fnew WHERE c = 'ab' OR c = 'ab ' OR id = 2 ORDER BY id"],
    ['ENUM and YEAR as written', 'M5.7', "CREATE TABLE fnew (id INT PRIMARY KEY, e ENUM('x','y '), y YEAR)", "INSERT INTO fnew VALUES (1, 'y ', 5), (2, 'x', '0'), (3, NULL, 99)", 'SELECT * FROM fnew WHERE y <> 99 ORDER BY id'],
    ['BIT columns', '', 'CREATE TABLE fnew (id INT PRIMARY KEY, a BIT(4))', "INSERT INTO fnew VALUES (1, b'101'), (2, 3)", 'SELECT id, a + 0 x FROM fnew ORDER BY id'],
    ['Generated columns', '', 'CREATE TABLE fnew (id INT PRIMARY KEY, a INT, b INT AS (a * 2) STORED, c INT AS (a + 1) VIRTUAL)', 'INSERT INTO fnew (id, a) VALUES (1, 5)', 'SELECT * FROM fnew'],
    ['DEFAULT (expression), ON UPDATE CURRENT_TIMESTAMP', '', 'CREATE TABLE fnew (id INT PRIMARY KEY, a VARCHAR(40) DEFAULT (UPPER(\'x\')), b DATETIME DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP)', 'INSERT INTO fnew (id) VALUES (1)', "SELECT a, b > '2020-01-01' b FROM fnew"],
    ['Indexes: a prefix, DESC', '', 'CREATE TABLE fnew (id INT PRIMARY KEY, a VARCHAR(50), b INT, KEY k1 (a(5)), KEY k2 (b DESC))'],
    ['Indexes: INVISIBLE', '', 'CREATE TABLE fnew (id INT PRIMARY KEY, b INT, KEY k (b) INVISIBLE)'],
    ['ALTER INDEX ... INVISIBLE, VISIBLE', '', 'ALTER TABLE fp ALTER INDEX k_g INVISIBLE', "SELECT INDEX_NAME x, IS_VISIBLE y FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'fp' ORDER BY 1", 'SELECT id FROM fp WHERE g = 1 ORDER BY id', 'ALTER TABLE fp ALTER INDEX k_g VISIBLE'],
    ['A primary key INVISIBLE', '', 'CREATE TABLE fnew (id INT, PRIMARY KEY (id) INVISIBLE)'],
    ['Indexes on an expression', '', 'CREATE TABLE fnew (id INT PRIMARY KEY, b INT, KEY k ((b + 1)))'],
    ['CREATE INDEX, DROP INDEX', '', 'CREATE INDEX k_t ON fp (t)', 'DROP INDEX k_t ON fp'],
    ['A table without a primary key', '', 'CREATE TABLE fnew (a INT)', 'INSERT INTO fnew VALUES (1),(1)', 'SELECT * FROM fnew'],
    ['ALTER TABLE: columns and keys', '', 'ALTER TABLE fq ADD COLUMN c INT NOT NULL DEFAULT 7 AFTER id, ADD KEY k_t (t), MODIFY t VARCHAR(50)', 'ALTER TABLE fq CHANGE g h BIGINT, DROP COLUMN t', q],
    ['ALTER ... SET DEFAULT, DROP DEFAULT', 'M3.5', 'ALTER TABLE fp ALTER COLUMN g SET DEFAULT 3', 'INSERT INTO fp (id) VALUES (9)', 'SELECT g FROM fp WHERE id = 9', 'ALTER TABLE fp ALTER g DROP DEFAULT'],
    ['ALTER ... CONVERT TO CHARACTER SET, table options', '', 'ALTER TABLE fq CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_bin', "ALTER TABLE fq COMMENT = 'x'"],
    ['ALTER ... ALGORITHM=, LOCK=', '', 'ALTER TABLE fq ADD COLUMN c INT, ALGORITHM=INPLACE, LOCK=NONE'],
    ['CREATE TABLE ... LIKE', '', 'CREATE TABLE fnew LIKE fq', 'SELECT COUNT(*) x FROM fnew'],
    ['CREATE TABLE ... AS SELECT', 'M3.1', 'CREATE TABLE fnew (PRIMARY KEY (id)) AS SELECT id, t FROM fp', 'SELECT * FROM fnew ORDER BY id'],
    ['CREATE TEMPORARY TABLE', '', 'CREATE TEMPORARY TABLE fnew (id INT PRIMARY KEY)', 'INSERT INTO fnew VALUES (1)', 'SELECT * FROM fnew', 'DROP TEMPORARY TABLE fnew'],
    ['RENAME TABLE', 'M3.5', 'RENAME TABLE fq TO fnew', 'SELECT COUNT(*) x FROM fnew', 'RENAME TABLE fnew TO fq'],
    ['TRUNCATE', 'M3.5', 'TRUNCATE TABLE fq', "INSERT INTO fq (t) VALUES ('first')", q],
    ['DROP DATABASE', 'M3.5', 'DROP DATABASE IF EXISTS no_such_database_here'],
    ['PARTITION BY', 'M3.7', 'CREATE TABLE fnew (id INT PRIMARY KEY) PARTITION BY HASH (id) PARTITIONS 4'],
    ['Views', 'M2.5', 'CREATE VIEW fv AS SELECT g, COUNT(*) c FROM fp GROUP BY g', 'SELECT * FROM fv ORDER BY g', 'DROP VIEW fv'],
    ['Writing through a view', 'M2.5', 'CREATE VIEW fv AS SELECT id, t FROM fq', "UPDATE fv SET t = 'v' WHERE id = 1", q],
    ['Triggers', 'M3.7', 'CREATE TRIGGER ftr BEFORE INSERT ON fq FOR EACH ROW SET NEW.g = 42', "INSERT INTO fq (t) VALUES ('t')", q],
    ['Stored procedures', 'M3.7', 'CREATE PROCEDURE fproc() SELECT 1 x', { sql: 'DROP PROCEDURE fproc', see: 'works' }],
    ['Stored functions', 'M3.7', 'CREATE FUNCTION ffun() RETURNS INT DETERMINISTIC RETURN 5', 'DROP FUNCTION ffun'],
    ['Events', '', "CREATE EVENT fev ON SCHEDULE AT '2090-01-01 00:00:00' DO DELETE FROM fq", 'DROP EVENT fev'],
  ],
  'Session and information': [
    ...plain([
      ['USE', 'USE {db}', 'SELECT DATABASE() x'], ['SET NAMES, SET CHARACTER SET, SET CHARSET', 'SET NAMES latin1', 'SELECT @@character_set_client x', "SET NAMES utf8mb4 COLLATE 'utf8mb4_bin'", 'SELECT @@collation_connection x', 'SET CHARACTER SET utf8mb4', 'SET NAMES DEFAULT'], ['SET of a session variable', 'SET SESSION sort_buffer_size = 300000', 'SELECT @@SESSION.sort_buffer_size x', 'SET SESSION no_such_variable_here = 1'], ['SET sql_safe_updates', 'SET SESSION sql_safe_updates = 1', "DELETE FROM fq WHERE t = 'x'"], ['SET sql_select_limit', 'SET SESSION sql_select_limit = 1', q], ['SET innodb_lock_wait_timeout, lock_wait_timeout', 'SET innodb_lock_wait_timeout = 0, lock_wait_timeout = 7', "SHOW VARIABLES LIKE '%lock_wait_timeout'"], ['SET timestamp', 'SET timestamp = 1767225600', 'SELECT UNIX_TIMESTAMP() a, NOW() = FROM_UNIXTIME(1767225600) b', 'SET timestamp = DEFAULT'], ['SET insert_id, auto_increment_increment', 'SET insert_id = 77', "INSERT INTO fq (t) VALUES ('a')", 'SET auto_increment_increment = 10', "INSERT INTO fq (t) VALUES ('b')", q], ['SET lc_time_names', "SET lc_time_names = 'de_DE'", "SELECT DAYNAME('2026-01-05') x, DATE_FORMAT('2026-01-05', '%M') y"], ['SET default_week_format', 'SET default_week_format = 3', "SELECT WEEK('2026-01-05') x"], ['SET div_precision_increment', 'SET div_precision_increment = 2', 'SELECT 1 / 3 x'], ['SET max_execution_time', 'SET SESSION max_execution_time = 50', 'SELECT COUNT(*) x FROM fp a, fp b WHERE SLEEP(0.1) = 0'], ['SET explicit_defaults_for_timestamp, big_tables and others', 'SET SESSION big_tables = 1', 'SET SESSION max_heap_table_size = 20000000', 'SET SESSION tmp_table_size = 20000000'],
      ['SET GLOBAL', alone('SET GLOBAL max_connections = 100')], ['SET PERSIST, SET PERSIST_ONLY', alone('SET PERSIST max_connections = 100')], ['RESET PERSIST', alone('RESET PERSIST')], ['SET /*+ SET_VAR */', 'SELECT /*+ SET_VAR(sql_mode = \'\') */ 1 x'],
      ['A parameter in GREATEST is of the type of the others', "PREPARE s FROM 'SELECT GREATEST(id, ?) x FROM fp ORDER BY id'", "SET @a = '10'", 'EXECUTE s USING @a', 'DROP PREPARE s'],
      ['PREPARE FROM a variable', "SET @s = 'SELECT 5 x'", 'PREPARE s FROM @s', 'EXECUTE s', 'DROP PREPARE s'], ['PREPARE, EXECUTE ... USING, DEALLOCATE', "PREPARE s FROM 'SELECT id FROM fp WHERE id = ?'", 'SET @a = 2', 'EXECUTE s USING @a', 'DEALLOCATE PREPARE s'],
      ['DESC, DESCRIBE', 'DESCRIBE fq', 'DESC fq t'], ['EXPLAIN of a write', columns('EXPLAIN UPDATE fp SET t = 1 WHERE id = 1'), columns('EXPLAIN DELETE FROM fp WHERE id = 1')], ['EXPLAIN FORMAT=TREE', columns('EXPLAIN FORMAT=TREE SELECT * FROM fp WHERE id = 1')], ['EXPLAIN FOR CONNECTION', 'EXPLAIN FOR CONNECTION 4294967295'], ['HELP', columns("HELP 'SELECT'")],
      ...['SHOW TABLES', "SHOW TABLES LIKE 'fq'", 'SHOW FULL TABLES', 'SHOW COLUMNS FROM fq', 'SHOW FULL COLUMNS FROM fq', 'SHOW FIELDS FROM fq', 'SHOW INDEX FROM fp', 'SHOW KEYS FROM fp', 'SHOW EXTENDED INDEX FROM fq', 'SHOW CREATE TABLE fp', 'SHOW TRIGGERS', 'SHOW OPEN TABLES', 'SHOW EVENTS', 'SHOW ERRORS', 'SHOW COUNT(*) ERRORS'].map((x) => [x, x]),
      ['SHOW CREATE VIEW', 'CREATE VIEW fv AS SELECT 1 x', columns('SHOW CREATE VIEW fv')], ...['SHOW SCHEMAS', "SHOW VARIABLES LIKE 'version'", "SHOW GLOBAL VARIABLES WHERE Variable_name = 'port'", "SHOW STATUS LIKE 'Threads_connected'", 'SHOW GLOBAL STATUS', 'SHOW ENGINES', 'SHOW CHARACTER SET', 'SHOW PLUGINS', 'SHOW PRIVILEGES', 'SHOW FULL PROCESSLIST', 'SHOW GRANTS', "SHOW GRANTS FOR 'root'@'localhost'", 'SHOW PROCEDURE STATUS', 'SHOW FUNCTION STATUS', 'SHOW ENGINE INNODB STATUS', 'SHOW PROFILES', 'SHOW PROFILE'].map((x) => [x, columns(x)]),
      ['SHOW ... WHERE', "SHOW TABLES WHERE Tables_in_{db} = 'fq'", "SHOW COLUMNS FROM fq WHERE Field = 't'"], ['SHOW CREATE PROCEDURE, SHOW CREATE FUNCTION, SHOW CREATE TRIGGER, SHOW CREATE EVENT', 'SHOW CREATE PROCEDURE fproc'], ['SHOW PROCEDURE CODE, SHOW FUNCTION CODE', 'SHOW PROCEDURE CODE fproc'], ['SHOW CREATE USER', columns("SHOW CREATE USER 'root'@'localhost'")],
      ['ANALYZE TABLE', 'ANALYZE TABLE fp'], ['ANALYZE TABLE ... UPDATE HISTOGRAM', 'ANALYZE TABLE fp UPDATE HISTOGRAM ON g WITH 4 BUCKETS', 'ANALYZE TABLE fp DROP HISTOGRAM ON g'], ['OPTIMIZE TABLE', 'OPTIMIZE TABLE fp'], ['CHECK TABLE', 'CHECK TABLE fp', 'CHECK TABLE fp QUICK, EXTENDED', 'CHECK TABLE no_such_table_here'], ['CHECKSUM TABLE', columns('CHECKSUM TABLE fp'), 'CHECKSUM TABLE fp, no_such_table_here QUICK', columns('CHECKSUM TABLE fq EXTENDED')], ['REPAIR TABLE', 'REPAIR TABLE fp'], ['CACHE INDEX, LOAD INDEX', 'CACHE INDEX fp IN default', 'LOAD INDEX INTO CACHE fp'],
      ['FLUSH TABLES', alone('FLUSH TABLES fp')], ['FLUSH PRIVILEGES, STATUS, LOGS', alone('FLUSH PRIVILEGES'), alone('FLUSH STATUS'), alone('FLUSH LOGS')], ['FLUSH TABLES WITH READ LOCK', alone('FLUSH TABLES WITH READ LOCK'), alone('UNLOCK TABLES')], ['KILL CONNECTION', 'KILL 4294967295'], ['SHUTDOWN', alone('SHUTDOWN')], ['RESTART', alone('RESTART')], ['CLONE', alone("CLONE LOCAL DATA DIRECTORY = '/nonexistent/x'")], ['INSTALL PLUGIN, UNINSTALL PLUGIN', alone("INSTALL PLUGIN compat_probe SONAME 'x.so'")], ['INSTALL COMPONENT, UNINSTALL COMPONENT', alone("INSTALL COMPONENT 'file://x'")], ['CREATE RESOURCE GROUP, ALTER RESOURCE GROUP, DROP RESOURCE GROUP, SET RESOURCE GROUP', alone('CREATE RESOURCE GROUP compat_probe TYPE = USER')],
      ...['SCHEMATA', 'TABLES', 'COLUMNS', 'STATISTICS', 'KEY_COLUMN_USAGE', 'TABLE_CONSTRAINTS', 'REFERENTIAL_CONSTRAINTS', 'CHECK_CONSTRAINTS', 'VIEWS', 'VIEW_TABLE_USAGE', 'TRIGGERS', 'ROUTINES', 'PARAMETERS', 'EVENTS', 'PARTITIONS', 'ENGINES', 'CHARACTER_SETS', 'COLLATIONS', 'COLLATION_CHARACTER_SET_APPLICABILITY', 'KEYWORDS', 'PLUGINS', 'PROCESSLIST', 'FILES', 'OPTIMIZER_TRACE', 'PROFILING', 'USER_PRIVILEGES', 'SCHEMA_PRIVILEGES', 'TABLE_PRIVILEGES', 'COLUMN_PRIVILEGES', 'APPLICABLE_ROLES', 'INNODB_TABLES', 'INNODB_TRX', 'INNODB_METRICS'].map((x) => [`information_schema.${x}`, columns(`SELECT * FROM information_schema.${x} LIMIT 1`)]),
      ...['global_variables', 'global_status', 'threads', 'data_locks', 'events_statements_summary_by_digest'].map((x) => [`performance_schema.${x}`, columns(`SELECT * FROM performance_schema.${x} LIMIT 1`)]), ['sys.version', columns('SELECT * FROM sys.version')], ['mysql.user', columns('SELECT Host, User FROM mysql.user LIMIT 1')],
    ]),
    ['User variables', 'M1.6', 'SET @x = 5', 'SELECT @x y, @x + 1 z'],
    ['@v := ... in a query', '', 'SELECT @n := 7 x', 'SELECT @n y'],
    ['@v := ... counting rows', '', 'SELECT @n := @n + 1 x FROM fp, (SELECT @n := 0) z'],
    ['SHOW CREATE TABLE', '', 'SHOW CREATE TABLE fq'],
    ['SHOW DATABASES', '', columns('SHOW DATABASES')],
    ['SHOW TABLE STATUS', 'M3.6', columns("SHOW TABLE STATUS LIKE 'fp'")],
    ['SHOW PROCESSLIST', 'M3.6', columns('SHOW PROCESSLIST')],
    ['SHOW WARNINGS', '', 'SHOW WARNINGS'],
    ['SHOW WARNINGS after one, SHOW COUNT(*) WARNINGS', 'M5.7', 'DROP TABLE IF EXISTS no_such_table_here', 'SHOW WARNINGS', 'SHOW COUNT(*) WARNINGS', 'SELECT 1 / 0 x', 'SELECT @@warning_count x'],
    ['SET group_concat_max_len', 'M5.7', 'SET SESSION group_concat_max_len = 4', "SELECT GROUP_CONCAT(id ORDER BY id SEPARATOR '--') x FROM fp", 'SET SESSION group_concat_max_len = DEFAULT'],
    ['KILL QUERY', 'M5.7', 'KILL QUERY 4294967295', 'KILL QUERY CONNECTION_ID()'],
    ['SHOW COLLATION', '', columns('SHOW COLLATION')],
    ['EXPLAIN', 'M3.6', columns('EXPLAIN SELECT * FROM fp WHERE id = 1')],
    ['EXPLAIN FORMAT=JSON, EXPLAIN ANALYZE', '', columns('EXPLAIN FORMAT=JSON SELECT * FROM fp WHERE id = 1'), columns('EXPLAIN ANALYZE SELECT * FROM fp WHERE id = 1')],
    ['information_schema: tables, columns, keys', '', "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME IN ('fp', 'fq') ORDER BY 1", "SELECT COLUMN_NAME, DATA_TYPE, IS_NULLABLE, COLUMN_KEY FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'fp' ORDER BY ORDINAL_POSITION"],
    ['VERSION, DATABASE, CONNECTION_ID, @@variables', '', 'SELECT DATABASE() x', works('SELECT VERSION() a, CONNECTION_ID() b, @@version c, @@max_allowed_packet d')],
    ['SET sql_mode', '', "SET SESSION sql_mode = ''", 'SELECT @@SESSION.sql_mode x', 'SET SESSION sql_mode = DEFAULT'],
    ['LAST_INSERT_ID(n)', '', 'UPDATE fq SET g = LAST_INSERT_ID(g + 1) WHERE id = 1', 'SELECT CONCAT(LAST_INSERT_ID()) x'],
  ],
  'Comparing and deciding': [
    ...each({
      '=': "id = 1 a, t = 'A' b, n = '1.50' c", '<=>': 'g <=> NULL a, g <=> 1 b', '<>, !=': 'id <> 1 a, g != 1 b', '<': 'id < 2 a, t < \'b\' b', '<=': 'n <= 2.25 a', '>': 'f > 1 a, d > \'2026-01-31\' b', '>=': 'f >= 2 a',
      'BETWEEN ... AND': 'id BETWEEN 2 AND 3 a, n BETWEEN 1 AND 2 b', 'NOT BETWEEN': 'id NOT BETWEEN 2 AND 3 a', 'IN (...)': "id IN (1, 3) a, t IN ('A', 'c') b, g IN (1, NULL) c", 'NOT IN (...)': 'g NOT IN (1, 5) a, g NOT IN (1, NULL) b', 'IS NULL': 'g IS NULL a', 'IS NOT NULL': 'g IS NOT NULL a', 'IS TRUE, IS FALSE, IS UNKNOWN': 'g IS TRUE a, g IS FALSE b, g IS UNKNOWN c', 'IS NOT TRUE': 'g IS NOT TRUE a', 'ISNULL()': 'ISNULL(g) a',
      'COALESCE()': "COALESCE(g, 7) a, COALESCE(n, f, 0) b, COALESCE(d, dt) c", 'GREATEST()': "GREATEST(id, g) a, GREATEST('a', t) b, GREATEST(n, f) c", 'LEAST()': "LEAST(id, g) a, LEAST(n, 2) b, LEAST('b', t) c", 'INTERVAL()': 'INTERVAL(23, 1, 15, 30) a, INTERVAL(id, 1, 2, 3) b', 'STRCMP()': "STRCMP('a', 'b') a, STRCMP(t, 'B') b",
      'IF()': "IF(g = 1, 2, 3) a, IF(g, t, id) b", 'IFNULL()': 'IFNULL(g, 0) a, IFNULL(n, f) b', 'NULLIF()': 'NULLIF(g, 1) a, NULLIF(t, \'A\') b', 'CASE x WHEN': "CASE g WHEN 1 THEN 'one' ELSE 'other' END a", 'CASE WHEN': "CASE WHEN g = 1 THEN 1 WHEN g IS NULL THEN 2.5 END a",
      'AND, &&': 'g AND id a, g = 1 && id = 1 b', 'OR, ||': 'g OR 0 a, g = 1 || id = 3 b', 'NOT, !': 'NOT g a, !g b', XOR: 'g XOR 1 a, g XOR 0 b', 'TRUE, FALSE': 'TRUE a, FALSE b, id = TRUE c',
      LIKE: "t LIKE 'a%' a, t LIKE '_' b", 'NOT LIKE': "t NOT LIKE 'a%' a", 'REGEXP, RLIKE': "t REGEXP '^a' a, t RLIKE 'b$' b", 'NOT REGEXP': "t NOT REGEXP '^a' a", 'REGEXP_LIKE()': "REGEXP_LIKE(t, '^A') a, REGEXP_LIKE(t, '^A', 'c') b", 'REGEXP_REPLACE()': "REGEXP_REPLACE('a1b22', '[0-9]+', '#') a, REGEXP_REPLACE(t, 'a', 'x', 1, 1, 'i') b", 'REGEXP_SUBSTR()': "REGEXP_SUBSTR('a1b22', '[0-9]+', 1, 2) a, REGEXP_SUBSTR(t, '[a-b]') b", 'REGEXP_INSTR()': "REGEXP_INSTR('a1b22', '[0-9]+', 1, 2) a, REGEXP_INSTR(t, 'b') b", 'SOUNDS LIKE': "'hello' SOUNDS LIKE 'hallo' a, t SOUNDS LIKE 'a' b",
      'BINARY before a value': "BINARY t = 'A' a", 'EXISTS, NOT EXISTS': 'EXISTS (SELECT 1 FROM fq WHERE fq.id = fp.id) a, NOT EXISTS (SELECT 1 FROM fq WHERE fq.id = fp.id) b',
    }),
  ],
  Aggregates: [
    ...each({
      'AVG()': 'AVG(id) a, AVG(n) b, AVG(f) c, AVG(DISTINCT g) d', 'BIT_AND()': 'BIT_AND(id) a, BIT_AND(g) b', 'BIT_OR()': 'BIT_OR(id) a', 'BIT_XOR()': 'BIT_XOR(id) a', 'COUNT()': 'COUNT(*) a, COUNT(g) b, COUNT(DISTINCT g) c', 'GROUP_CONCAT()': "GROUP_CONCAT(id ORDER BY id) a, GROUP_CONCAT(DISTINCT t, '-' ORDER BY t SEPARATOR ';') b", 'JSON_OBJECTAGG()': 'JSON_OBJECTAGG(id, t) a', 'MAX()': 'MAX(id) a, MAX(n) b, MAX(t) c, MAX(d) d, MAX(tm) e', 'MIN()': 'MIN(id) a, MIN(n) b, MIN(t) c, MIN(dt) d', 'STD()': 'STD(id) a, STD(n) b', 'STDDEV()': 'STDDEV(f) a', 'STDDEV_POP()': 'STDDEV_POP(n) a', 'STDDEV_SAMP()': 'STDDEV_SAMP(n) a', 'SUM()': 'SUM(id) a, SUM(n) b, SUM(f) c, SUM(DISTINCT g) d', 'VAR_POP()': 'VAR_POP(n) a', 'VAR_SAMP()': 'VAR_SAMP(f) a', 'VARIANCE()': 'VARIANCE(n) a', 'ANY_VALUE()': 'ANY_VALUE(1) a',
    }, 'FROM fp'),
    ...each({ 'JSON_ARRAYAGG()': 'JSON_ARRAYAGG(z.g) a' }, 'FROM (SELECT g FROM fp ORDER BY id LIMIT 99) z'),
  ],
  'Information and others': [
    ...once({
      'BENCHMARK()': 'BENCHMARK(10, 1 + 1) a', 'CONNECTION_ID()': 'CONNECTION_ID() > 0 a', 'CURRENT_USER': 'CURRENT_USER = CURRENT_USER() a', 'CURRENT_ROLE()': 'CURRENT_ROLE() a', 'DATABASE()': 'DATABASE() a', 'SCHEMA()': 'SCHEMA() a', 'USER()': "USER() LIKE 'root@%' a", 'SESSION_USER()': 'SESSION_USER() = USER() a', 'SYSTEM_USER()': 'SYSTEM_USER() = USER() a', 'VERSION()': "SUBSTRING_INDEX(VERSION(), '-', 1) a", 'ICU_VERSION()': "ICU_VERSION() > '' a", 'ROLES_GRAPHML()': "ROLES_GRAPHML() > '' a",
      'FOUND_ROWS()': 'FOUND_ROWS() a', 'ROW_COUNT()': 'ROW_COUNT() a', 'LAST_INSERT_ID()': 'LAST_INSERT_ID() a, LAST_INSERT_ID(5) b',
      'BIN_TO_UUID()': "BIN_TO_UUID(UNHEX('6CCD780CBABA102695645B8C656024DB')) a, BIN_TO_UUID(UNHEX('6CCD780CBABA102695645B8C656024DB'), 1) b", 'UUID_TO_BIN()': "HEX(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db')) a, HEX(UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', 1)) b", 'IS_UUID()': "IS_UUID('6ccd780c-baba-1026-9564-5b8c656024db') a, IS_UUID('x') b", 'UUID()': 'LENGTH(UUID()) a', 'UUID_SHORT()': 'UUID_SHORT() > 0 a',
      'INET_ATON()': "INET_ATON('10.0.0.1') a, INET_ATON('x') b", 'INET_NTOA()': 'INET_NTOA(167772161) a', 'INET6_ATON()': "HEX(INET6_ATON('::1')) a, HEX(INET6_ATON('1.2.3.4')) b", 'INET6_NTOA()': "INET6_NTOA(INET6_ATON('1:0:0:2::3')) a", 'IS_IPV4()': "IS_IPV4('1.2.3.4') a, IS_IPV4('1.2.3') b", 'IS_IPV4_COMPAT()': "IS_IPV4_COMPAT(INET6_ATON('::1.2.3.4')) a", 'IS_IPV4_MAPPED()': "IS_IPV4_MAPPED(INET6_ATON('::ffff:1.2.3.4')) a", 'IS_IPV6()': "IS_IPV6('::1') a",
      'NAME_CONST()': "NAME_CONST('x', 14)", 'SLEEP()': 'SLEEP(0.01) a', 'FORMAT_BYTES()': 'FORMAT_BYTES(1048576) a', 'FORMAT_PICO_TIME()': 'FORMAT_PICO_TIME(3501) a', 'PS_CURRENT_THREAD_ID()': 'PS_CURRENT_THREAD_ID() > 0 a', 'PS_THREAD_ID()': 'PS_THREAD_ID(CONNECTION_ID()) > 0 a',
      'GET_LOCK()': "GET_LOCK('compat_probe', 1) a", 'RELEASE_LOCK()': "RELEASE_LOCK('compat_none') a", 'RELEASE_ALL_LOCKS()': 'RELEASE_ALL_LOCKS() a', 'IS_FREE_LOCK()': "IS_FREE_LOCK('compat_none') a", 'IS_USED_LOCK()': "IS_USED_LOCK('compat_none') a",
    }),
    ['SELECT ... INTO @a, @b', '', 'SELECT id, g INTO @fa, @fb FROM fp WHERE id = 2', 'SELECT @fa a, @fb b', 'SELECT id INTO @fa FROM fp', 'SELECT id INTO @fa FROM fp WHERE id = 99', 'SHOW WARNINGS'],
    ['lc_time_names', '', "SET lc_time_names = 'fr_FR'", "SELECT DATE_FORMAT('2026-02-03', '%W %a %M %b') a, DAYNAME('2026-02-03') b, FORMAT(12345.6, 2) c", "SET lc_time_names = 'en_US'"],
    ['default_week_format', '', 'SET default_week_format = 1', "SELECT WEEK('2026-01-04') a, WEEK('2026-01-04', 0) b", 'SET default_week_format = 0'],
    ['div_precision_increment', '', 'SET div_precision_increment = 8', 'SELECT 1/3 a, AVG(g) b FROM fp', 'SET div_precision_increment = 4'],
    ['cte_max_recursion_depth', '', 'SET cte_max_recursion_depth = 5', 'WITH RECURSIVE r AS (SELECT 1 n UNION ALL SELECT n + 1 FROM r WHERE n < 9) SELECT COUNT(*) x FROM r', 'SET cte_max_recursion_depth = 1000'],
    ['SET insert_id', '', 'CREATE TABLE fnew (id INT AUTO_INCREMENT PRIMARY KEY, g INT)', 'SET insert_id = 40', 'INSERT INTO fnew (g) VALUES (1), (2)', 'INSERT INTO fnew (g) VALUES (3)', 'SELECT * FROM fnew ORDER BY id'],
    ['information_schema.KEYWORDS', '', "SELECT WORD, RESERVED FROM information_schema.KEYWORDS WHERE WORD LIKE 'RO%' ORDER BY 1"],
    ['SHOW ... WHERE with full names', '', "SHOW COLUMNS FROM fp WHERE information_schema.COLUMNS.Field = 'g'", "SHOW COLUMNS FROM fp WHERE fp.Field = 'g'"],
    ...each({ 'DEFAULT(column)': 'DEFAULT(g) a', 'VALUES() outside of an upsert': 'VALUES(g) a' }),
  ],
  Types: [
    ...[
      ['TINYINT, UNSIGNED', "TINYINT, b TINYINT UNSIGNED", "-128, 255"], ['SMALLINT', 'SMALLINT, b SMALLINT UNSIGNED', '-32768, 65535'], ['MEDIUMINT', 'MEDIUMINT, b MEDIUMINT UNSIGNED', '-8388608, 16777215'], ['INT, INTEGER', 'INT, b INTEGER UNSIGNED', '-2147483648, 4294967295'], ['BIGINT', 'BIGINT, b BIGINT UNSIGNED', '-9223372036854775808, 18446744073709551615'], ['INT1 ... INT8, MIDDLEINT', 'INT1, b INT8', '1, 2'], ['BOOL, BOOLEAN', 'BOOL, b BOOLEAN', 'TRUE, FALSE'], ['INT(5) ZEROFILL', 'INT(5) ZEROFILL, b INT(3)', '42, 7'],
      ['DECIMAL, NUMERIC', 'DECIMAL(10,2), b NUMERIC(5)', "1.555, '7'"], ['DEC, FIXED', 'DEC(5,1), b FIXED(4,2)', '1.25, 1'], ['DECIMAL UNSIGNED', 'DECIMAL(6,2) UNSIGNED, b INT', '5.5, 1'], ['DECIMAL(65,30)', 'DECIMAL(65,30), b DECIMAL(65,0)', "1.5, 2"], ['FLOAT', 'FLOAT, b FLOAT UNSIGNED', '1.1, 2.5'], ['FLOAT(p), FLOAT(m,d)', 'FLOAT(30), b FLOAT(7,3)', '1.1, 999.0009'], ['DOUBLE, REAL', 'DOUBLE, b REAL', '1.1, 2.5'], ['DOUBLE PRECISION, FLOAT8', 'DOUBLE PRECISION, b FLOAT8', '1.1, 2.5'], ['BIT', 'BIT(4), b BIT', "b'101', 1"],
      ['CHAR, NCHAR', 'CHAR(4), b NCHAR(4)', "'ab ', 'é'"], ['VARCHAR', 'VARCHAR(20), b VARCHAR(5) CHARACTER SET latin1', "'ab ', 'é'"], ['NVARCHAR, CHARACTER VARYING', 'NVARCHAR(5), b CHARACTER VARYING(5)', "'a', 'b'"], ['BINARY, CHAR BYTE', 'BINARY(3), b CHAR(2) BYTE', "'a', 'b'"], ['VARBINARY', 'VARBINARY(5), b INT', "'a', 1"], ['TINYTEXT, TEXT', 'TINYTEXT, b TEXT', "'a', 'b'"], ['MEDIUMTEXT, LONGTEXT', 'MEDIUMTEXT, b LONGTEXT', "'a', 'b'"], ['LONG, LONG VARCHAR', 'LONG, b LONG VARCHAR', "'a', 'b'"], ['TINYBLOB, BLOB', 'TINYBLOB, b BLOB', "'a', 'b'"], ['MEDIUMBLOB, LONGBLOB', 'MEDIUMBLOB, b LONGBLOB', "'a', 'b'"], ['TEXT(n), BLOB(n)', 'TEXT(300), b BLOB(10)', "'a', 'b'"], ['ENUM', "ENUM('x','y'), b INT", "'y', 1"], ['SET', "SET('p','q'), b INT", "'q,p', 1"], ['COLLATE and CHARACTER SET of a column', 'VARCHAR(5) COLLATE utf8mb4_bin, b VARCHAR(5) CHARACTER SET ascii', "'A', 'b'"], ['ASCII, UNICODE, BINARY behind CHAR', 'CHAR(3) BINARY, b CHAR(3) ASCII', "'A', 'b'"],
      ['DATE', 'DATE, b INT', "'2026-1-5', 1"], ['DATETIME, DATETIME(6)', 'DATETIME, b DATETIME(6)', "'2026-01-05 10:00:00.6', '2026-01-05 10:00:00.123456'"], ['TIMESTAMP, TIMESTAMP(3)', 'TIMESTAMP NULL, b TIMESTAMP(3) NULL', "'2026-01-05 10:00:00', '2026-01-05 10:00:00.1234'"], ['TIME, TIME(3)', 'TIME, b TIME(3)', "'-838:59:59', '1:2:3.4567'"], ['YEAR', 'YEAR, b YEAR(4)', '2026, 5'], ['JSON', 'JSON, b JSON', "'{\"b\":1,\"a\":[1, 2]}', NULL"], ['SERIAL', 'INT, b SERIAL', '5, 1'],
    ].map(([name, cols, vals]) => [name, '', `CREATE TABLE fnew (a ${cols})`, `INSERT INTO fnew VALUES (${vals})`, 'SELECT * FROM fnew', 'SHOW CREATE TABLE fnew']),
    ['Not all fits: a number out of range', '', 'CREATE TABLE fnew (a TINYINT, b INT)', 'INSERT INTO fnew VALUES (300, 1)'],
  ],
  Partitions: [
    ...plain([['BY RANGE', 'CREATE TABLE fnew (id INT PRIMARY KEY) PARTITION BY RANGE (id) (PARTITION p0 VALUES LESS THAN (10), PARTITION p1 VALUES LESS THAN MAXVALUE)'], ['BY RANGE COLUMNS', "CREATE TABLE fnew (d DATE PRIMARY KEY) PARTITION BY RANGE COLUMNS (d) (PARTITION p0 VALUES LESS THAN ('2026-01-01'))"], ['BY LIST', 'CREATE TABLE fnew (id INT PRIMARY KEY) PARTITION BY LIST (id) (PARTITION p0 VALUES IN (1, 2))'], ['BY KEY', 'CREATE TABLE fnew (id INT PRIMARY KEY) PARTITION BY KEY () PARTITIONS 2'], ['ALTER ... ADD, DROP, REORGANIZE PARTITION', 'ALTER TABLE fp PARTITION BY HASH (id) PARTITIONS 2', 'ALTER TABLE fp REMOVE PARTITIONING']]),
  ],
  'Programs in the server': [
    ...plain([['BEGIN ... END, DECLARE, SET', 'CREATE PROCEDURE fproc() BEGIN DECLARE a INT DEFAULT 1; SET a = a + 1; SELECT a; END'], ['IF, CASE, LOOP, WHILE, REPEAT LOOP, LEAVE, ITERATE, LABELS', 'CREATE PROCEDURE fproc() BEGIN DECLARE i INT DEFAULT 0; l: LOOP SET i = i + 1; IF i > 3 THEN LEAVE l; END IF; END LOOP; WHILE i > 0 DO SET i = i - 1; END WHILE; END'], ['Cursors: OPEN, FETCH, CLOSE', 'CREATE PROCEDURE fproc() BEGIN DECLARE x INT; DECLARE c CURSOR FOR SELECT id FROM fp; OPEN c; FETCH c INTO x; CLOSE c; END'], ['DECLARE ... HANDLER, CONDITION', "CREATE PROCEDURE fproc() BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION ROLLBACK; SELECT 1; END"], ['SIGNAL, RESIGNAL', "SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'x'"], ['GET DIAGNOSTICS', 'DROP TABLE IF EXISTS no_such_table_here', 'GET DIAGNOSTICS CONDITION 1 @m = MESSAGE_TEXT', 'SELECT @m IS NOT NULL x'], ['RETURN', 'CREATE FUNCTION ffun(a INT) RETURNS INT DETERMINISTIC RETURN a + 1', 'SELECT ffun(2) x'], ['Triggers: AFTER, OLD, FOLLOWS', 'CREATE TRIGGER ftr AFTER UPDATE ON fq FOR EACH ROW INSERT INTO fp (id) VALUES (OLD.id + 100)']]),
  ],
  Accounts: [
    ...plain([
      ['CREATE USER', alone("CREATE USER compat_probe IDENTIFIED BY 'Compat-Probe-1'"), alone('DROP USER compat_probe')], ['ALTER USER', alone("CREATE USER compat_probe IDENTIFIED BY 'Compat-Probe-1'"), alone("ALTER USER compat_probe IDENTIFIED BY 'Compat-Probe-2'"), alone('DROP USER compat_probe')], ['ALTER USER ... ACCOUNT LOCK, PASSWORD EXPIRE', alone("CREATE USER compat_probe IDENTIFIED BY 'Compat-Probe-1'"), alone('ALTER USER compat_probe ACCOUNT LOCK'), alone('ALTER USER compat_probe PASSWORD EXPIRE'), alone('DROP USER compat_probe')], ['DROP USER IF EXISTS', alone('DROP USER IF EXISTS compat_nobody')], ['RENAME USER', alone("CREATE USER compat_probe IDENTIFIED BY 'Compat-Probe-1'"), alone('RENAME USER compat_probe TO compat_probe2'), alone('DROP USER compat_probe2')], ['SET PASSWORD', alone('DROP USER IF EXISTS compat_probe, compat_probe2'), alone("CREATE USER compat_probe IDENTIFIED BY 'Compat-Probe-1'"), alone("SET PASSWORD FOR compat_probe = 'Compat-Probe-2'"), alone('DROP USER compat_probe')],
      ['GRANT, REVOKE on a database', alone("CREATE USER compat_probe IDENTIFIED BY 'Compat-Probe-1'"), alone('GRANT SELECT, INSERT ON {db}.* TO compat_probe'), alone('REVOKE INSERT ON {db}.* FROM compat_probe'), alone('DROP USER compat_probe')], ['GRANT on a table, on columns', alone("CREATE USER compat_probe IDENTIFIED BY 'Compat-Probe-1'"), alone('GRANT SELECT ON {db}.fp TO compat_probe'), alone('GRANT SELECT (id) ON {db}.fq TO compat_probe'), alone('DROP USER compat_probe')], ['CREATE ROLE, DROP ROLE', alone('CREATE ROLE compat_probe'), alone('DROP ROLE compat_probe')], ['SET ROLE, SET DEFAULT ROLE', alone('SET ROLE NONE')],
    ]),
  ],
  Never: [
    ['Spatial', '', "SELECT ST_AsText(ST_GeomFromText('POINT(1 2)')) x"],
    ['XA', '', "XA START 'compat_probe'", "XA END 'compat_probe'", "XA ROLLBACK 'compat_probe'"],
    ['Replication', '', columns('SHOW REPLICA STATUS')],
  ],
};

// What nadb is not going to have: refused, and meant so.
const NEVER = {
  Spatial: 'a database of its own kind; keep latitude and longitude as two columns',
  XA: 'a transaction over several servers; nadb is one database on several machines',
  Replication: 'nadb copies itself through its log; it is no source and no replica of a MySQL',
};

// Names of MySQL (its own help, `node check.js --coverage`) without a line above,
// and why not.
const NOT_MEASURED = [
  [/^(ST_|MBR|GEOM|LINESTRING|POINT|POLYGON|MULTI(LINESTRING|POINT|POLYGON)|SPATIAL|WKT|.*SPATIAL REFERENCE)/, 'Never: spatial'],
  [/^(CHANGE (MASTER|REPLICATION)|(START|STOP|RESET) (SLAVE|REPLICA|MASTER)|SHOW (MASTER|SLAVE|REPLICA|BINARY LOGS|BINLOG|RELAYLOG)|PURGE|BINLOG|SET SQL_LOG_BIN|GTID_|WAIT_|MASTER_POS|SOURCE_POS|RESET$)/, 'Never: replication'],
  [/^(ASYMMETRIC_|CREATE_)/, "MySQL's Enterprise edition only"],
  [/^(INTERNAL_|CAN_ACCESS|GET_DD|IS_VISIBLE_DD)/, "for MySQL's own views; a user cannot call them"],
  [/^HELP_/, "of MySQL's help tables themselves"],
];

module.exports = { FIXTURE, FEATURES, NEVER, NOT_MEASURED };

