// Triggers on nadb and on MySQL 9.7.4 (docs/14-triggers.md section 7): a fixed list of ordinary uses, each a few tables,
// their triggers and the writes that set them off. After each write its answer (rows changed, id, or error number and
// text), its warnings and every table are compared.
//   node compat/triggers.js NADB_PORT MYSQL_PORT
// (An id that a failed statement took is used again by nadb and lost in MySQL: the list goes round it.)
// Makes and drops the database nadb_triggers on both. Ends with 1 at any difference.
'use strict';
const mysql = require('mysql2/promise');
const DB = 'nadb_triggers';
const list = [
  ['a child marks its parent', [
    'CREATE TABLE parent (id INT PRIMARY KEY, name VARCHAR(20), n INT NOT NULL DEFAULT 0, tag CHAR(36), touched DATETIME(6))',
    'CREATE TABLE child (id INT AUTO_INCREMENT PRIMARY KEY, parent_id INT, v VARCHAR(20), due DATETIME, price DECIMAL(10,2), FOREIGN KEY (parent_id) REFERENCES parent (id) ON DELETE CASCADE)',
    "INSERT INTO parent (id, name) VALUES (1,'a'),(2,'b'),(3,'c')",
    'CREATE TRIGGER child_i AFTER INSERT ON child FOR EACH ROW UPDATE parent SET n = n + 1, tag = UUID(), touched = NOW(6) WHERE id = NEW.parent_id',
    'CREATE TRIGGER child_d AFTER DELETE ON child FOR EACH ROW UPDATE parent SET n = n - 1 WHERE id = OLD.parent_id',
    `CREATE TRIGGER child_u AFTER UPDATE ON child FOR EACH ROW BEGIN
       IF NOT (OLD.v <=> NEW.v) OR NOT (OLD.due <=> NEW.due) OR NOT (OLD.price <=> NEW.price) OR NOT (OLD.parent_id <=> NEW.parent_id) THEN
         UPDATE parent SET n = n + 100 WHERE id = NEW.parent_id;
         IF NOT (OLD.parent_id <=> NEW.parent_id) THEN UPDATE parent SET n = n + 1000 WHERE id = OLD.parent_id; END IF;
       END IF; END`], [
    "INSERT INTO child (parent_id, v, price) VALUES (1,'x',1.5),(1,'y',2),(2,'z',NULL)", "INSERT INTO child (v) VALUES ('nobody')",
    "UPDATE child SET v = 'x'", "UPDATE child SET v = 'X'", "UPDATE child SET price = 1.50 WHERE id = 1", "UPDATE child SET parent_id = 2 WHERE id = 1",
    "UPDATE child SET due = '2026-01-02 03:04:05' ORDER BY id DESC LIMIT 2", 'UPDATE child c JOIN parent p ON p.id = c.parent_id SET c.price = 9 WHERE p.id = 3',
    'UPDATE child c JOIN parent p ON p.id = c.parent_id SET c.price = 9', 'INSERT INTO child (id, parent_id, v) SELECT id + 50, id, name FROM parent', "INSERT INTO child (id, parent_id, v) VALUES (60,9,'none')",
    'DELETE FROM child WHERE parent_id = 1', 'DELETE FROM parent WHERE id = 2', 'DELETE c FROM child c WHERE c.id > 3',
    'BEGIN', "INSERT INTO child (id, parent_id, v) VALUES (70,1,'t')", 'SAVEPOINT s', "INSERT INTO child (id, parent_id, v) VALUES (71,3,'t')", 'ROLLBACK TO s', "UPDATE child SET v = 'u'", 'COMMIT',
    'BEGIN', "INSERT INTO child (id, parent_id, v) VALUES (72,1,'gone')", 'ROLLBACK']],
  // (First of those that ask who writes: from then on the connection says it at once.)
  ['who writes, asked through a view', [
    'CREATE TABLE t (id INT PRIMARY KEY, v INT)', 'CREATE TABLE l (n INT AUTO_INCREMENT PRIMARY KEY, u VARCHAR(80), c INT)', 'CREATE VIEW me AS SELECT USER() u, CONNECTION_ID() c',
    "CREATE TRIGGER a AFTER INSERT ON t FOR EACH ROW INSERT INTO l (u, c) SELECT SUBSTRING_INDEX(u, '@', 1), c > 0 FROM me"], [
    'INSERT INTO t VALUES (1,1)', 'INSERT INTO t VALUES (2,1),(3,1)']],
  ...[['', ''], ['IGNORE ', ''], ['', 'NO_ENGINE_SUBSTITUTION']].map(([ig, mode]) => [`NULL for a NOT NULL column (${ig || mode || 'strict'})`, [
    'CREATE TABLE a (id INT PRIMARY KEY, x INT NOT NULL, s VARCHAR(20))', 'CREATE TABLE b (id INT PRIMARY KEY, x INT NOT NULL, y VARCHAR(5) NOT NULL, s VARCHAR(20))',
    ...['INSERT', 'UPDATE'].flatMap(e => [
      `CREATE TRIGGER a${e} BEFORE ${e} ON a FOR EACH ROW BEGIN SET NEW.s = IFNULL(NEW.x, 'null'); IF NEW.x IS NULL THEN SET NEW.x = 7; END IF; END`,
      `CREATE TRIGGER b${e} BEFORE ${e} ON b FOR EACH ROW SET NEW.s = CONCAT(IFNULL(NEW.x, 'null'), IFNULL(NEW.y, 'null'))`]),
    ...(mode ? [`SET SESSION sql_mode = '${mode}'`] : [])], ['a', 'b'].flatMap(t => [
    `INSERT ${ig}INTO ${t} (id) VALUES (1)`, `INSERT ${ig}INTO ${t} (id) VALUES (2),(3)`, `REPLACE INTO ${t} (id) VALUES (3),(4)`, `INSERT ${ig}INTO ${t} (id) SELECT id + 10 FROM ${t}`,
    `INSERT ${ig}INTO ${t} (id, x) VALUES (5,NULL)`, `INSERT ${ig}INTO ${t} (id, x) VALUES (6,1),(7,NULL),(8,1)`, `INSERT ${ig}INTO ${t} (id, x) SELECT id + 100, NULL FROM ${t}`,
    `UPDATE ${ig}${t} SET x = NULL WHERE id < 4`, `UPDATE ${ig}${t} JOIN (SELECT 5 AS i) j ON j.i = id SET x = NULL`, `UPDATE ${t} SET x = 9`, `INSERT ${ig}INTO ${t} (id, x) VALUES (1,3),(2,3) ON DUPLICATE KEY UPDATE x = NULL`, `UPDATE ${t} SET x = 9`, `INSERT ${ig}INTO ${t} (id, x) VALUES (1,3) ON DUPLICATE KEY UPDATE x = NULL`])]),
  ...['ANSI', 'PIPES_AS_CONCAT'].map(mode => [`written in ${mode}`, [
    'CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(60))', `SET SESSION sql_mode = '${mode}'`,
    `/*!50003 CREATE*/ /*!50017 DEFINER=\`root\`@\`%\`*/ /*!50003 TRIGGER p BEFORE INSERT ON t FOR EACH ROW BEGIN DECLARE r Real DEFAULT 0.5; SET NEW.v = NEW.v || 'q|| "'/* || " */||r; END */`,
    `CREATE TRIGGER p2 BEFORE INSERT ON t FOR EACH ROW SET NEW.v = ${mode === 'ANSI' ? '"NEW"."v"||\'x"\'||NEW."v"' : 'NEW.v||"x\'"||`NEW`.`v`'}`], [
    "INSERT INTO t VALUES (1,'a')", 'INSERT INTO t VALUES (2,NULL)', 'SELECT TRIGGER_NAME AS n, ACTION_STATEMENT AS s, SQL_MODE AS m FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() ORDER BY 1',
    "SET SESSION sql_mode = ''", "INSERT INTO t VALUES (3,'b')"]]),
  ['refused as in MySQL', ['CREATE TABLE t (id INT PRIMARY KEY, v INT)'], ["SQLSTATE '00000'", "SQLSTATE '4500'", "SQLSTATE '4500a'", "SQLSTATE '45000' SET MESSAGE_TEXT = 'a', MESSAGE_TEXT = 'b'", "SQLSTATE '45000' SET MYSQL_ERRNO = 5, MESSAGE_TEXT = 'b', mysql_errno = 6"].map(x => `CREATE TRIGGER s BEFORE INSERT ON t FOR EACH ROW SIGNAL ${x}`).concat('CREATE TRIGGER s BEFORE INSERT ON t FOR EACH ROW SET NEW.v = OLD.v', 'CREATE TRIGGER s BEFORE INSERT ON t FOR EACH ROW COMMIT', 'CREATE TRIGGER s BEFORE INSERT ON t FOR EACH ROW SELECT 1')],
  ...['', 'NO_ENGINE_SUBSTITUTION'].map(mode => [`SIGNAL (${mode || 'strict'})`, [
    'CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(300), n INT)', 'CREATE TABLE l (n INT PRIMARY KEY, x INT)', "INSERT INTO t VALUES (100,'old',1),(101,'old',2)",
    ...(mode ? [`SET SESSION sql_mode = '${mode}'`] : []),
    `CREATE TRIGGER i BEFORE INSERT ON t FOR EACH ROW BEGIN DECLARE m VARCHAR(300) DEFAULT CONCAT('no: ', NEW.v); INSERT INTO l (n) VALUES (NEW.id);
       IF NEW.id = 1 THEN SIGNAL SQLSTATE '45000'; END IF; IF NEW.id = 2 THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = m; END IF;
       IF NEW.id = 3 THEN SIGNAL SQLSTATE VALUE '23000' SET MESSAGE_TEXT = NEW.v, MYSQL_ERRNO = 1062; END IF; IF NEW.id = 4 THEN SIGNAL SQLSTATE '01000' SET MESSAGE_TEXT = 'only a warning'; END IF;
       IF NEW.id = 5 THEN SIGNAL SQLSTATE '02000'; END IF; IF NEW.id = 6 THEN SIGNAL SQLSTATE '45000' SET MYSQL_ERRNO = NEW.n, MESSAGE_TEXT = 5; END IF; END`,
    "CREATE TRIGGER d AFTER DELETE ON t FOR EACH ROW IF OLD.id = 101 THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'stays'; END IF", "CREATE TRIGGER u AFTER UPDATE ON t FOR EACH ROW IF NEW.n > 5 THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'too many'; END IF"], [
    "INSERT INTO t VALUES (1,'a',1)", "INSERT INTO t VALUES (2,'ž \"x\" \\\\ y',1)", "INSERT INTO t VALUES (10,'a',1),(3,'Duplicate entry',1)", "INSERT IGNORE INTO t VALUES (10,'a',1),(3,'Duplicate entry',1)", "INSERT INTO t VALUES (3,'a trigger asks who writes, and that was not said',1)",
    "INSERT INTO t VALUES (4,'a',1)", "INSERT INTO t VALUES (5,'a',1)", ...['4000', '0', '-1', '65535', '65536', 'NULL'].map(n => `INSERT INTO t VALUES (6,'a',${n})`), "INSERT INTO t VALUES (2,'',1)", 'INSERT INTO t VALUES (2,NULL,1)', "REPLACE INTO t VALUES (3,'Deadlock found when trying to get lock',1)",
    "INSERT INTO t VALUES (3,REPEAT('é',128),1)", "INSERT INTO t VALUES (3,REPEAT('é',129),1)", 'INSERT INTO t SELECT id - 97, v, n FROM t WHERE id = 100', 'DELETE FROM t WHERE id > 50', 'DELETE IGNORE FROM t WHERE id > 50', 'UPDATE t SET n = n + 4', 'UPDATE IGNORE t SET n = n + 4',
    'BEGIN', "INSERT INTO t VALUES (20,'kept',1)", "INSERT INTO t VALUES (2,'undone',1)", "INSERT INTO t VALUES (21,'kept',1)", 'COMMIT']]),
  ['FOLLOWS and PRECEDES', [
    'CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(40))', ...[['a', ''], ['b', ''], ['c', 'PRECEDES a'], ['e', 'FOLLOWS A'], ['f', 'FOLLOWS b'], ['g', ''], ['h', 'PRECEDES c']].map(([n, p]) => `CREATE TRIGGER ${n} BEFORE INSERT ON t FOR EACH ROW ${p} SET NEW.v = CONCAT(NEW.v, '${n}')`)], [
    "INSERT INTO t VALUES (1,''),(2,'-')", "CREATE TRIGGER x BEFORE INSERT ON t FOR EACH ROW FOLLOWS nope SET NEW.v = ''", "CREATE TRIGGER x AFTER INSERT ON t FOR EACH ROW FOLLOWS a DELETE FROM t WHERE id = 9", 'DROP TRIGGER c', "CREATE TRIGGER c BEFORE INSERT ON t FOR EACH ROW PRECEDES g SET NEW.v = CONCAT(NEW.v, 'c')", "INSERT INTO t VALUES (3,'')"]],
  ['an ENUM and a SET left out', [
    "CREATE TABLE a (id INT PRIMARY KEY, e ENUM('new','old') NOT NULL, st SET('p','q') NOT NULL, e2 ENUM('new','old'), e3 ENUM('new','old') NOT NULL DEFAULT 'old', seen VARCHAR(60))", "CREATE TABLE b (id INT PRIMARY KEY, e ENUM('new','old') NOT NULL)",
    "CREATE TRIGGER a BEFORE INSERT ON a FOR EACH ROW SET NEW.seen = CONCAT_WS(',', IFNULL(NEW.e,'null'), IFNULL(NEW.st,'null'), IFNULL(NEW.e2,'null'), IFNULL(NEW.e3,'null'))", "CREATE TRIGGER b BEFORE INSERT ON b FOR EACH ROW SET NEW.e = IFNULL(NEW.e, 'old')"], [
    "INSERT INTO a (id, st) VALUES (1,'p')", 'INSERT INTO a (id) VALUES (2)', 'INSERT IGNORE INTO a (id) VALUES (3)', "INSERT INTO a (id, e, st) VALUES (4,DEFAULT,'q')", "INSERT INTO a (id, e, st) VALUES (5,NULL,'q')", 'INSERT IGNORE INTO a (id, e, st) VALUES (6,NULL,NULL)', "INSERT INTO a (id, st) SELECT id + 10, 'q' FROM a", "REPLACE INTO a (id, st) VALUES (1,'q'),(7,'p')",
    'INSERT INTO b (id) VALUES (1)', 'INSERT INTO b VALUES (2,DEFAULT)', "INSERT INTO b VALUES (3,'new')", 'INSERT INTO b (id) SELECT id + 10 FROM b']],
  ...['ON DELETE SET NULL', 'ON DELETE CASCADE', 'ON UPDATE CASCADE'].flatMap(action => [['BEFORE', 'INSERT'], ['AFTER', 'INSERT'], ['AFTER', 'UPDATE'], ['BEFORE', 'DELETE'], ['AFTER', 'DELETE']].map(([time, event]) => [`a cascade from ${time} ${event}, ${action}`, [
    'CREATE TABLE p (id INT PRIMARY KEY, v INT)', `CREATE TABLE c (id INT PRIMARY KEY, pid INT, v INT, FOREIGN KEY (pid) REFERENCES p (id) ${action})`, 'CREATE TABLE seen (n INT AUTO_INCREMENT PRIMARY KEY, id INT, pid INT, v INT)',
    'INSERT INTO p (id) VALUES (1),(2),(3),(4)', 'INSERT INTO c VALUES (1,1,0),(2,1,0),(3,2,0),(4,2,0),(5,3,0),(6,3,0),(7,NULL,0)',
    ((r = event === 'INSERT' ? 'NEW' : 'OLD') => `CREATE TRIGGER g ${time} ${event} ON c FOR EACH ROW BEGIN INSERT INTO seen (id, pid, v) VALUES (${r}.id, ${r}.pid, ${r}.v); ${action.startsWith('ON UPDATE') ? 'UPDATE p SET id = id + 10' : 'DELETE FROM p'} WHERE id = ${r}.pid; END`)()], {
    INSERT: ['INSERT INTO c VALUES (10,4,1)', 'INSERT INTO c VALUES (11,1,1),(12,NULL,1)', time === 'BEFORE' ? { refused: 'INSERT INTO c VALUES (3,2,5) ON DUPLICATE KEY UPDATE v = 5' } : 'INSERT INTO c VALUES (3,2,5) ON DUPLICATE KEY UPDATE v = 5', 'REPLACE INTO c VALUES (5,3,6)', 'INSERT INTO c SELECT id + 20, pid, v FROM c'],
    UPDATE: ['UPDATE c SET v = 1 WHERE id < 3', 'UPDATE c JOIN (SELECT 3 AS i UNION SELECT 4) j ON j.i = c.id SET v = 2', 'INSERT INTO c VALUES (5,3,0) ON DUPLICATE KEY UPDATE v = 5', 'UPDATE c SET v = 9 ORDER BY id DESC', 'UPDATE c SET pid = 4'],
    DELETE: ['DELETE FROM c WHERE id < 3', 'DELETE c FROM c JOIN (SELECT 3 AS i UNION SELECT 4) j ON j.i = c.id', 'REPLACE INTO c VALUES (5,4,6)', 'DELETE FROM c ORDER BY id DESC']}[event]])),
  // (nadb refuses what MySQL does here: docs/14 section 9, 6.)
  ...[['ON DELETE SET NULL', 'DELETE FROM p WHERE id = OLD.pid'], ['ON DELETE CASCADE', 'DELETE FROM p WHERE id = OLD.pid'], ['ON UPDATE CASCADE', 'UPDATE p SET id = id + 10 WHERE id = OLD.pid']].map(([action, body]) => [`a cascade back into the statement, ${action}`, [
    'CREATE TABLE p (id INT PRIMARY KEY, v INT)', `CREATE TABLE c (id INT PRIMARY KEY, pid INT, v INT, FOREIGN KEY (pid) REFERENCES p (id) ${action})`, 'INSERT INTO p (id) VALUES (1),(2)', 'INSERT INTO c VALUES (1,1,0),(2,NULL,0)',
    `CREATE TRIGGER u BEFORE UPDATE ON c FOR EACH ROW ${body}`], [
    { refused: 'UPDATE c SET v = 1' }, { refused: 'UPDATE c JOIN (SELECT 1 AS i) j ON j.i = c.id SET v = 1' }, { refused: 'INSERT INTO c VALUES (1,2,0) ON DUPLICATE KEY UPDATE v = 5' }, 'UPDATE c SET v = 3 WHERE id = 2']]),
  ['a log of every change', [
    'CREATE TABLE stock (id INT AUTO_INCREMENT PRIMARY KEY, sku VARCHAR(10) UNIQUE, qty INT NOT NULL DEFAULT 0, half INT AS (qty / 2), twice INT AS (qty * 2) STORED, changed TIMESTAMP DEFAULT \'2001-01-01\' ON UPDATE CURRENT_TIMESTAMP)',
    'CREATE TABLE log (n INT AUTO_INCREMENT PRIMARY KEY, what VARCHAR(10), id INT, before_qty INT, after_qty INT, twice INT, moved INT)',
    "CREATE TRIGGER a BEFORE INSERT ON stock FOR EACH ROW INSERT INTO log (what,id,after_qty,twice) VALUES ('bi',NEW.id,NEW.qty,NEW.twice)",
    "CREATE TRIGGER b AFTER INSERT ON stock FOR EACH ROW INSERT INTO log (what,id,after_qty,twice) VALUES ('ai',NEW.id,NEW.qty,NEW.twice)",
    "CREATE TRIGGER c BEFORE UPDATE ON stock FOR EACH ROW INSERT INTO log (what,id,before_qty,after_qty,twice,moved) VALUES ('bu',NEW.id,OLD.qty,NEW.qty,NEW.twice,NEW.changed<>OLD.changed)",
    "CREATE TRIGGER d AFTER UPDATE ON stock FOR EACH ROW INSERT INTO log (what,id,before_qty,after_qty,twice,moved) VALUES ('au',NEW.id,OLD.qty,NEW.qty,NEW.twice,NEW.changed<>OLD.changed)",
    "CREATE TRIGGER e BEFORE DELETE ON stock FOR EACH ROW INSERT INTO log (what,id,before_qty) VALUES ('bd',OLD.id,OLD.half)",
    "CREATE TRIGGER f AFTER DELETE ON stock FOR EACH ROW INSERT INTO log (what,id,before_qty) VALUES ('ad',OLD.id,OLD.half)"], [
    "INSERT INTO stock (sku, qty) VALUES ('a', 5), ('b', 6)", 'SELECT LAST_INSERT_ID()', "INSERT INTO stock (sku) VALUES ('c')", 'UPDATE stock SET qty = 5 WHERE id = 1', 'UPDATE stock SET qty = qty + 1',
    "INSERT IGNORE INTO stock (sku, qty) VALUES ('a', 9), ('d', 9)", "INSERT INTO stock (sku, qty) VALUES ('a', 3) ON DUPLICATE KEY UPDATE qty = qty + VALUES(qty)", "INSERT INTO stock (sku, qty) VALUES ('a', 3) ON DUPLICATE KEY UPDATE qty = qty",
    "REPLACE INTO stock (sku, qty) VALUES ('a', 1), ('e', 2)", 'UPDATE stock SET id = id + 100 WHERE qty > 5', 'DELETE FROM stock WHERE sku = \'b\'', 'DELETE FROM stock ORDER BY id LIMIT 1', "INSERT INTO stock (sku, qty) VALUES ('f', 1), ('e', 1)", 'SELECT LAST_INSERT_ID()']],
  ['values set before they are written', [
    "CREATE TABLE person (id INT PRIMARY KEY, first VARCHAR(10) NOT NULL, last VARCHAR(10), full VARCHAR(21), slug VARCHAR(8), age INT CHECK (age < 150), made DATETIME, state ENUM('new','old') NOT NULL DEFAULT 'new')",
    "CREATE TRIGGER pi BEFORE INSERT ON person FOR EACH ROW BEGIN DECLARE s VARCHAR(30) DEFAULT ''; SET s = CONCAT_WS(' ', NEW.first, NEW.last); SET NEW.full = s, NEW.slug = LOWER(NEW.first); IF NEW.made IS NULL THEN SET NEW.made = '2020-02-02'; END IF; IF NEW.first IS NULL THEN SET NEW.first = 'anon'; END IF; END",
    "CREATE TRIGGER pu BEFORE UPDATE ON person FOR EACH ROW BEGIN IF NEW.age < OLD.age THEN SET NEW.age = OLD.age; ELSEIF NEW.age > 100 THEN SET NEW.state = 'old'; ELSE SET NEW.full = CONCAT(NEW.full, '!'); END IF; END"], [
    "INSERT INTO person (id, first, last) VALUES (1,'Ann','Lee'),(2,'Bob',NULL)", "INSERT INTO person (id, last) VALUES (3,'Solo')", "INSERT INTO person (id, first) VALUES (4,NULL)", "INSERT INTO person (id, first) VALUES (5,'Maximilian')", "INSERT IGNORE INTO person (id, first) VALUES (5,'Maximilian')",
    'UPDATE person SET age = 20', 'UPDATE person SET age = 10', 'UPDATE person SET age = 101 WHERE id = 1', 'UPDATE person SET age = 200 WHERE id = 1', 'UPDATE IGNORE person SET age = 200 WHERE id < 3', "INSERT INTO person (id, first) VALUES (1,'x') ON DUPLICATE KEY UPDATE first = 'y', age = 102", "REPLACE INTO person (id, first) VALUES (1,'z')"]],
  ['variables and what is read', [
    'CREATE TABLE item (id INT PRIMARY KEY, price DECIMAL(8,2), name VARCHAR(10))', 'CREATE TABLE line (id INT AUTO_INCREMENT PRIMARY KEY, item INT, qty INT, total DECIMAL(10,2), note VARCHAR(40))', 'CREATE TABLE sums (item INT PRIMARY KEY, lines_ INT, total DECIMAL(12,2), best INT)',
    "INSERT INTO item VALUES (1,1.10,'one'),(2,2.20,'two'),(3,NULL,'two')",
    "CREATE TRIGGER li BEFORE INSERT ON line FOR EACH ROW BEGIN DECLARE p DECIMAL(8,2) DEFAULT 7; DECLARE name VARCHAR(10); SELECT price, item.name INTO p, name FROM item WHERE id = NEW.item; SET NEW.total = p * NEW.qty, NEW.note = CONCAT(IFNULL(name,'-'), ' of ', (SELECT COUNT(*) FROM item)); END",
    'CREATE TRIGGER la AFTER INSERT ON line FOR EACH ROW BEGIN DECLARE n INT; SELECT COUNT(*) INTO n FROM line WHERE item = NEW.item; INSERT INTO sums VALUES (NEW.item, n, NEW.total, NEW.id) ON DUPLICATE KEY UPDATE lines_ = n, total = total + NEW.total, best = GREATEST(best, NEW.qty); END',
    'CREATE TRIGGER ld AFTER DELETE ON line FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM line WHERE item = OLD.item) THEN UPDATE sums SET lines_ = lines_ - 1, total = total - OLD.total WHERE item = OLD.item; ELSE DELETE FROM sums WHERE item = OLD.item; END IF; END'], [
    'INSERT INTO line (item, qty) VALUES (1,2),(1,3),(2,1)', 'SELECT LAST_INSERT_ID()', 'INSERT INTO line (item, qty) VALUES (9,2)', 'INSERT INTO line (item, qty) VALUES (3,2)', 'DELETE FROM line WHERE item = 1 LIMIT 1', 'DELETE FROM line WHERE item = 1', 'DELETE FROM line']],
  ['what goes wrong leaves nothing', [
    'CREATE TABLE v (id INT PRIMARY KEY, a INT)', 'CREATE TABLE p (id INT PRIMARY KEY, a INT, b INT NOT NULL)', 'INSERT INTO p VALUES (1,1,1),(2,2,2)', 'INSERT INTO v VALUES (1,0),(2,0)',
    "CREATE TRIGGER vu AFTER UPDATE ON v FOR EACH ROW BEGIN DECLARE z INT; UPDATE p SET a = a + 1; IF NEW.a=1 THEN SELECT a INTO z FROM p; ELSEIF NEW.a=2 THEN UPDATE v SET a=1; ELSEIF NEW.a=3 THEN UPDATE p SET b='zz' WHERE id=1; ELSEIF NEW.a=4 THEN INSERT INTO p VALUES (1,1,1); ELSEIF NEW.a=5 THEN SELECT a,b INTO z FROM p WHERE id=1; ELSEIF NEW.a=6 THEN UPDATE p SET nope=1; ELSEIF NEW.a=7 THEN SET z='abc'; ELSEIF NEW.a=8 THEN SET z=1/0; ELSEIF NEW.a=9 THEN INSERT INTO nowhere VALUES (1); ELSEIF NEW.a=10 THEN UPDATE p SET b=NULL; ELSEIF NEW.a=11 THEN DELETE FROM v; ELSEIF NEW.a=12 THEN UPDATE p SET a=(SELECT MAX(id) FROM v); END IF; END"],
  [...[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12].flatMap(a => [`UPDATE v SET a=${a} WHERE id=2`, `UPDATE IGNORE v SET a=${a}`]), 'BEGIN', 'UPDATE v SET a=50', 'UPDATE v SET a=4', 'COMMIT', 'UPDATE v JOIN p ON p.id=v.id SET v.a=60', 'UPDATE v SET a=(SELECT MAX(a) FROM p)', 'ALTER TABLE p RENAME COLUMN b TO c', 'UPDATE v SET a=3', 'DROP TABLE p', 'UPDATE v SET a=70']],
  ['one sets off the next', [
    ...['one', 'two', 'three'].flatMap(t => [`CREATE TABLE ${t} (id INT PRIMARY KEY, a INT)`, `INSERT INTO ${t} VALUES (1,0),(2,0)`]), 'CREATE VIEW two_view AS SELECT * FROM two', 'CREATE VIEW one_view AS SELECT id, a FROM one WHERE a < 100 WITH CHECK OPTION',
    'CREATE TRIGGER o1 AFTER UPDATE ON one FOR EACH ROW UPDATE two SET a = NEW.a WHERE id = NEW.id', 'CREATE TRIGGER o2 AFTER UPDATE ON one FOR EACH ROW UPDATE two_view SET a = a + 1 WHERE id = NEW.id', 'CREATE TRIGGER t1 AFTER UPDATE ON two FOR EACH ROW UPDATE three SET a = a * 2 + NEW.a'], [
    'UPDATE one SET a = 5', 'UPDATE one_view SET a = 6 WHERE id = 1', 'UPDATE one_view SET a = 600 WHERE id = 1', 'UPDATE one SET a = (SELECT MAX(a) FROM three)', 'UPDATE one JOIN two USING (id) SET one.a = 1', 'UPDATE one SET a = (SELECT MAX(a) FROM two_view)',
    'CREATE TRIGGER t2 AFTER UPDATE ON three FOR EACH ROW UPDATE one SET a = 1', 'UPDATE one SET a = 9', 'UPDATE three SET a = 7', 'DROP TRIGGER t2', 'UPDATE one SET a = 9', 'DROP TRIGGER o1', 'RENAME TABLE one TO uno', 'UPDATE uno SET a = 10', 'TRUNCATE uno']],
  ['many rows of one parent', [
    'CREATE TABLE sum_ (id INT PRIMARY KEY, n INT, last_ INT)', 'CREATE TABLE part (id INT PRIMARY KEY, s INT, KEY (s))', 'INSERT INTO sum_ VALUES (1,0,NULL),(2,0,NULL)', 'CREATE TRIGGER pi AFTER INSERT ON part FOR EACH ROW UPDATE sum_ SET n = n + 1, last_ = NEW.id WHERE id = NEW.s', 'CREATE TRIGGER pd AFTER DELETE ON part FOR EACH ROW UPDATE sum_ SET n = n - 1 WHERE id = OLD.s'], [
    'INSERT INTO part VALUES ' + Array.from({ length: 1000 }, (_, i) => `(${i},${i % 3})`).join(','), 'INSERT INTO part SELECT id + 5000, s FROM part WHERE id < 700', 'DELETE FROM part WHERE s = 1', 'REPLACE INTO part SELECT id, 1 FROM (SELECT id FROM part WHERE id < 50) x', 'DELETE FROM part']],
  ['values of every kind', [
    "CREATE TABLE src (id INT PRIMARY KEY, i BIGINT UNSIGNED, d DECIMAL(20,6), f DOUBLE, s VARCHAR(20) COLLATE utf8mb4_bin, b VARBINARY(8), dt DATETIME(3), ts TIMESTAMP NULL, t TIME, y YEAR, e ENUM('x','y'), st SET('p','q','r'), j JSON, bi BIT(5), da DATE)",
    'CREATE TABLE dst LIKE src', 'CREATE TABLE cmp (id INT, what VARCHAR(80))', 'CREATE TRIGGER si AFTER INSERT ON src FOR EACH ROW BEGIN INSERT INTO dst VALUES (NEW.id,NEW.i,NEW.d,NEW.f,NEW.s,NEW.b,NEW.dt,NEW.ts,NEW.t,NEW.y,NEW.e,NEW.st,NEW.j,NEW.bi,NEW.da); INSERT INTO cmp VALUES (NEW.id, CONCAT_WS(\',\', NEW.i > 5, NEW.s = \'A\', NEW.e + 0, NEW.st + 0, NEW.dt < \'2026-01-01\', NEW.t > \'09:00:00\', NEW.da + INTERVAL 1 DAY, JSON_EXTRACT(NEW.j, \'$.a\'), HEX(NEW.b), NEW.bi + 0, YEAR(NEW.ts), NEW.f / 2, NEW.d * 2)); END'], [
    "INSERT INTO src VALUES (1,18446744073709551615,12345.678901,0.1,'a',x'00ff10','2025-05-05 01:02:03.456','2025-05-05 12:00:00','10:11:12',2024,'y','p,r','{\"a\": [1, \"z\"]}',b'10101','2024-02-28')", "INSERT INTO src (id) VALUES (2)", "INSERT INTO src VALUES (3,0,-1,1e300,'A','','1999-12-31','1999-12-31 23:59:59','-01:00:00',1999,'x','','null',0,'1999-12-31')", "SET time_zone = '+05:30'", "INSERT INTO src (id, ts, dt) VALUES (4,'2025-05-05 12:00:00','2025-05-05 12:00:00')", 'SELECT * FROM dst', "SET time_zone = '+00:00'"]],
];
const text = v => JSON.stringify(v, (k, x) => typeof x === 'bigint' ? String(x) : x && x.type === 'Buffer' ? Buffer.from(x.data).toString('hex') : x);
(async () => {
  const [nadb, my] = process.argv.slice(2, 4).map(Number);
  if (!nadb || !my) { console.error('node compat/triggers.js NADB_PORT MYSQL_PORT'); process.exit(2); }
  const con = await Promise.all([nadb, my].map(port => mysql.createConnection({ host: '127.0.0.1', port, user: 'root', dateStrings: true, supportBigNumbers: true, bigNumberStrings: true, multipleStatements: false })));
  const MODE = "SET SESSION time_zone='+00:00', sql_mode='ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION'";
  let asked = 0, bad = 0;
  // (mysql2 leaves the length before `info` standing where a server has no session tracking.)
  const run = async (c, sql, how) => {
    try {
      const [r] = await c[how](sql);
      if (Array.isArray(r)) return { rows: r };
      const [w] = await c.query('SHOW WARNINGS');
      return { affected: r.affectedRows, id: r.insertId, info: /^(CREATE|DROP|ALTER|RENAME)/.test(sql) ? '' : r.info.replace(/^.(?=Rows|Records)/, ''), warnings: w.map(x => `${x.Code} ${x.Message}`) };
    } catch (e) {
      return { error: `${e.errno} ${e.sqlState} ${e.sqlMessage}` };
    }
  };
  // (A UUID's own value differs, and so do clocks with parts of a second: whether it is there is compared.)
  const own = r => ({ ...r, ...('tag' in r && { tag: r.tag && r.tag.length }), ...('touched' in r && { touched: r.touched && r.touched.length }) });
  const state = async c => {
    const [t] = await c.query("SELECT table_name AS t FROM information_schema.tables WHERE table_schema = DATABASE() AND table_type = 'BASE TABLE' ORDER BY 1");
    const out = {};
    for (const { t: n } of t) out[n] = (await c.query(`SELECT * FROM ${n} ORDER BY 1, 2`))[0].map(own);
    return out;
  };
  for (const [name, setup, writes] of list) for (const how of ['query', 'execute']) {
    for (const c of con) { await c.query(MODE); await c.query(`DROP DATABASE IF EXISTS ${DB}`); await c.query(`CREATE DATABASE ${DB} CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci`); await c.query(`USE ${DB}`); for (const s of setup) await c.query(s); }
    let before = text(await state(con[0]));
    for (const w of writes) {
      if (w.refused) {
        asked++;
        const got = text(await run(con[0], w.refused, how)), now = text(await state(con[0]));
        if (!got.includes('"error":"1442 ') || now !== before) { bad++; console.log(`${name} (${how}): ${w.refused}\n  nadb  ${got}\n  not refused with 1442, or something is written: ${now}`); break; }
        continue;
      }
      const sql = w;
      const plain = /^(BEGIN|SAVEPOINT|ROLLBACK|COMMIT|CREATE|DROP|ALTER|RENAME|TRUNCATE|SET)/.test(sql);
      // (The same clock for both, a second on with every other write: whether a
      // time moved would else hang on who is over a second's end first.)
      for (const c of con) await c.query(`SET TIMESTAMP = ${1767225600 + (asked >> 1)}`);
      const got = await Promise.all(con.map(async c => [text(await run(c, sql, plain ? 'query' : how)), text(await state(c))]));
      asked++;
      const said = [];
      if (got[0][0] !== got[1][0]) said.push([got[0][0], got[1][0]]);
      const [a, b] = got.map(g => JSON.parse(g[1]));
      for (const t of new Set([...Object.keys(a), ...Object.keys(b)])) if (text(a[t]) !== text(b[t])) {
        const i = [...Array(1e4).keys()].find(i => text((a[t] || [])[i]) !== text((b[t] || [])[i]));
        said.push([`${t}, row ${i}: ${text((a[t] || [])[i])}`, `${t}, row ${i}: ${text((b[t] || [])[i])}`]);
      }
      before = got[0][1];
      if (!said.length) continue;
      bad++;
      console.log(`${name} (${how}): ${sql.slice(0, 160)}` + said.map(([x, y]) => `\n  nadb  ${x}\n  mysql ${y}`).join(''));
      // (What follows stands on other rows.)
      if (got[0][1] !== got[1][1]) break;
    }
  }
  for (const c of con) { await c.query(`DROP DATABASE ${DB}`); await c.end(); }
  console.log(`${asked} writes, ${bad} differences`);
  process.exit(bad ? 1 : 0);
})().catch(e => { console.error(e); process.exit(2); });
