-- ONEOF=all, seed 1234. Each number is the round before the .0 answer.
-- BIT as binary in DISTINCT or UNION
-- 106 366 3694 5871 8397 8796 9391 10605 11318 13696 18680
-- JSON text collation in ORDER BY and MIN or MAX
-- 264 457 683 3380 3818 4831 5526 9379 9566 9759 11841 13392 14782 15560 17946 18390
-- YEAR, JSON and temporal NULLIF comparisons
-- 1592 4539 12152 16454 16495
-- Common temporal type in UNION
-- 15263 15547
-- Native values of mixed branches in ranges, CASE and JSON comparisons
-- 609 972 1226 3912 4282 6303 7967 9585 12397 13519 13562 13894 14932 18067
-- Distinct numeric and text branches, empty dates and binary values.
CREATE TABLE mix_a (id INT PRIMARY KEY, g INT, o INT, t VARCHAR(20), i INT, u BIGINT UNSIGNED, n DECIMAL(8,2), f DOUBLE, d DATE, m DATETIME, h TIME, j JSON, b BIT(8), e ENUM('x','0','abc'), y YEAR);
INSERT INTO mix_a VALUES
(1,1,0,'x',7,0,0,0,'2024-05-06','2024-05-06','00:00:00','0',0,'0',2024),
(2,2,0,'0',0,18446744073709551615,7,7,NULL,'2024-05-06 10:11:12','10:11:12','"x"',55,'x',2020),
(3,1,0,NULL,10,7,9.50,0.5,'2020-01-01',NULL,'-01:00:00','[1]',7,'abc',NULL),
(4,2,0,'7',NULL,10,NULL,1e20,'2024-05-06','2020-01-01',NULL,'7',120,NULL,1999),
(5,1,0,'abc',-3,NULL,-3.25,NULL,'1999-12-31','1999-12-31 23:59:59','100:00:00',NULL,10,'0',0),
(6,2,0,'10',0,9,10,-3.25,'2024-05-07','2024-05-07 01:02:03','00:00:07','"7"',NULL,'x',2007);
CREATE TABLE mix_b LIKE mix_a;
INSERT INTO mix_b SELECT * FROM mix_a;

-- Writes and the rows left behind.
SET sql_mode='';
BEGIN;
DELETE FROM mix_a WHERE IFNULL(y, e) NOT BETWEEN t AND 0;
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE GREATEST(d, j) BETWEEN COALESCE(n, t, t) AND e;
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;

-- Test both the driver and server default collations explicitly.
SET sql_mode='';
SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci;
SELECT id FROM mix_a WHERE GREATEST(d, j) BETWEEN n AND e ORDER BY id;
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE GREATEST(d, j) BETWEEN COALESCE(n, t, t) AND e;
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
CREATE TABLE mix_range (id INT PRIMARY KEY, o INT, d DATE, j JSON, n DECIMAL(8,2), e ENUM('x','0','abc'));
INSERT INTO mix_range VALUES (3,0,'2020-01-01','[1]',9.50,'abc');
BEGIN;
DELETE FROM mix_range WHERE GREATEST(d,j) BETWEEN n AND e;
SELECT id, o FROM mix_range;
ROLLBACK;
PREPARE hit FROM 'UPDATE mix_range SET o=o+1 WHERE GREATEST(d,j) BETWEEN ? AND ?';
SET @lo=9.5, @hi='abc';
BEGIN;
EXECUTE hit USING @lo,@hi;
SELECT id, o FROM mix_range;
ROLLBACK;
ALTER TABLE mix_range ADD COLUMN extra INT;
BEGIN;
EXECUTE hit USING @lo,@hi;
SELECT id, o FROM mix_range;
ROLLBACK;
DEALLOCATE PREPARE hit;
SET NAMES utf8mb4 COLLATE utf8mb4_general_ci;
BEGIN;
DELETE FROM mix_range WHERE GREATEST(d,j) BETWEEN 9.5 AND 'abc';
SELECT id, o FROM mix_range;
ROLLBACK;

-- Types of all three operands of a range.
SELECT id FROM mix_a WHERE CASE WHEN g = 1 THEN d WHEN id > 4 THEN d ELSE u END NOT BETWEEN m AND 18446744073709551615 ORDER BY id;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_a WHERE IF(g = 1, t, f) NOT BETWEEN 7.00 AND '7.0' ORDER BY id;
SET sql_mode='';
SELECT id FROM mix_a WHERE CASE WHEN g = 1 THEN i WHEN id > 4 THEN m ELSE m END BETWEEN d AND t ORDER BY id;
SELECT id FROM mix_a WHERE CASE WHEN g = 1 THEN y WHEN id > 4 THEN y ELSE TIMESTAMP'2024-05-06 00:00:00' END NOT BETWEEN t AND 7.00 ORDER BY id;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_a WHERE IFNULL(i, e) NOT BETWEEN u AND m ORDER BY id;
SELECT id FROM mix_a WHERE IF(g = 1, t, f) BETWEEN 5e-1 AND t ORDER BY id;
SELECT id FROM mix_a WHERE CASE g WHEN 1 THEN d WHEN 2 THEN i END NOT BETWEEN 'x' AND 0.50 ORDER BY id;
SELECT id FROM mix_a WHERE CASE g WHEN 1 THEN u WHEN 2 THEN TIME'10:11:12' END BETWEEN 'x' AND 0.50 ORDER BY id;
SET sql_mode='';
SELECT id FROM mix_a WHERE IF(g = 1, u, e) BETWEEN n AND j ORDER BY id;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_a WHERE IF(g = 1, y, h) BETWEEN y AND '0' ORDER BY id;

-- Comparison in simple CASE.
SELECT id, CASE CASE WHEN g = 1 THEN i WHEN id > 4 THEN h ELSE TIME'10:11:12' END WHEN '0' THEN 1 WHEN CAST('7' AS JSON) THEN 2 ELSE 3 END k FROM mix_a ORDER BY id;
SET sql_mode='';
SELECT id, CASE IF(g = 1, 7, e) WHEN 'x' THEN 1 WHEN CAST('7' AS JSON) THEN 2 ELSE 3 END k FROM mix_a ORDER BY id;

-- YEAR as a number and as text.
SET sql_mode='STRICT_TRANS_TABLES';
SELECT mix_a.id, mix_b.id FROM mix_a JOIN mix_b ON NULLIF(mix_a.y, mix_a.e) = mix_b.j ORDER BY 1, 2;
SET sql_mode='';
SELECT id FROM mix_a WHERE NULLIF(y, TIMESTAMP'2024-05-06 00:00:00') ORDER BY id;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_a ORDER BY NULLIF(y, TIMESTAMP'2024-05-06 00:00:00'), id;
SELECT COUNT(*) FROM (SELECT NULLIF(y, TIMESTAMP'2024-05-06 00:00:00') v FROM mix_a UNION SELECT m FROM mix_a) z;

-- Binary digits and grouping.
SELECT COUNT(DISTINCT IF(g = 1, b, t)) FROM mix_a;
SELECT COUNT(*) FROM (SELECT IFNULL(b, e) v FROM mix_a UNION SELECT y FROM mix_a) z;
SELECT COUNT(*), MIN(id) FROM mix_a GROUP BY COALESCE(b, t, t) ORDER BY 2;
SET sql_mode='';
SELECT COUNT(DISTINCT IF(g = 1, b, e)) FROM mix_a;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT COUNT(DISTINCT CASE WHEN g = 1 THEN b WHEN id > 4 THEN b ELSE t END) FROM mix_a;
SELECT COUNT(*), MIN(id) FROM mix_a GROUP BY CASE WHEN g = 1 THEN b WHEN id > 4 THEN b ELSE e END ORDER BY 2;
SELECT COUNT(*), MIN(id) FROM mix_a GROUP BY CASE WHEN g = 1 THEN b WHEN id > 4 THEN t ELSE t END ORDER BY 2;
SET sql_mode='';
SELECT COUNT(*), MIN(id) FROM mix_a GROUP BY IF(g = 1, b, e) ORDER BY 2;
SELECT COUNT(DISTINCT COALESCE(b, t, '0')) FROM mix_a;

-- JSON mixed with text.
SELECT id FROM mix_a ORDER BY CASE WHEN g = 1 THEN j WHEN id > 4 THEN e ELSE e END DESC, id;
SELECT id FROM mix_a ORDER BY IF(g = 1, j, e) DESC, id;
SELECT MIN(CASE WHEN g = 1 THEN j WHEN id > 4 THEN j ELSE t END), MAX(CASE WHEN g = 1 THEN j WHEN id > 4 THEN j ELSE t END) FROM mix_a;
SELECT MIN(IFNULL(j, e)), MAX(IFNULL(j, e)) FROM mix_a;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT MIN(COALESCE(t, j, t)), MAX(COALESCE(t, j, t)) FROM mix_a;
SET sql_mode='';
SELECT COUNT(*) FROM (SELECT CASE g WHEN 1 THEN y WHEN 2 THEN CAST('7' AS JSON) END v FROM mix_a UNION SELECT y FROM mix_a) z;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT MIN(COALESCE(t, j, ?)), MAX(COALESCE(t, j, ?)) FROM mix_a -- with ["",""];
SET sql_mode='';
SELECT id FROM mix_a ORDER BY IFNULL(j, e), id;
SELECT MIN(CASE WHEN g = 1 THEN j WHEN id > 4 THEN e ELSE e END), MAX(CASE WHEN g = 1 THEN j WHEN id > 4 THEN e ELSE e END) FROM mix_a;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_a ORDER BY IF(g = 1, j, t) DESC, id;
SELECT id FROM mix_a ORDER BY COALESCE(j, t, CAST('7' AS JSON)) DESC, id;
SELECT id FROM mix_a ORDER BY CASE WHEN g = 1 THEN j WHEN id > 4 THEN t ELSE t END, id;
SELECT id FROM mix_a ORDER BY IFNULL(j, e) DESC, id;
SET sql_mode='';
SELECT id FROM mix_a ORDER BY IFNULL(t, j) DESC, id;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_a ORDER BY CASE g WHEN 1 THEN j WHEN 2 THEN e END, id;

-- Union of temporal values.
SET sql_mode='';
SELECT COUNT(*) FROM (SELECT COALESCE(DATE'2024-05-06', h, DATE'2024-05-06') v FROM mix_a UNION SELECT d FROM mix_a) z;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT COUNT(*) FROM (SELECT CASE g WHEN 1 THEN h WHEN 2 THEN m END v FROM mix_a UNION SELECT h FROM mix_a) z;

-- Further mixed comparisons, including the rows after writes.
SET sql_mode = '';
SELECT id, CASE y WHEN GREATEST(CAST('7' AS JSON), m) THEN 1 WHEN i THEN 2 ELSE 3 END k FROM mix_a ORDER BY id;
SET sql_mode = 'STRICT_TRANS_TABLES';
BEGIN;
DELETE FROM mix_a WHERE GREATEST(j, d);
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SELECT id, DENSE_RANK() OVER (ORDER BY CASE g WHEN 1 THEN f WHEN 2 THEN ? END) k FROM mix_a ORDER BY id -- with [""];
BEGIN;
DELETE FROM mix_a WHERE IFNULL(b, e);
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = '';
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE CASE WHEN g = 1 THEN d WHEN id > 4 THEN f ELSE f END IN (u, CAST('7' AS JSON));
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SELECT COUNT(*) FROM (SELECT COALESCE(b, j, j) v FROM mix_a UNION SELECT e FROM mix_a) z;
SET sql_mode = 'STRICT_TRANS_TABLES';
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE CASE WHEN g = 1 THEN e WHEN id > 4 THEN e ELSE j END;
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = '';
BEGIN;
DELETE FROM mix_a WHERE CASE g WHEN 1 THEN i WHEN 2 THEN h END IN (CASE WHEN g = 1 THEN d WHEN id > 4 THEN d ELSE e END, CAST('7' AS JSON));
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = 'STRICT_TRANS_TABLES';
BEGIN;
DELETE FROM mix_a WHERE NULLIF(TIMESTAMP'2024-05-06 00:00:00', u) NOT IN ('', IF(g = 1, d, h));
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE CASE g WHEN 1 THEN ? WHEN 2 THEN j END = 7e0 -- with ["0"];
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
DELETE FROM mix_a WHERE NULLIF(f, e) BETWEEN '0' AND t;
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = '';
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE CASE WHEN g = 1 THEN m WHEN id > 4 THEN j ELSE CAST('7' AS JSON) END IN (5e-1, DATE'2024-05-06');
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE IF(g = 1, b, m) NOT BETWEEN '0' AND f;
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
DELETE FROM mix_a WHERE NULLIF(DATE'2024-05-06', '0') < IF(g = 1, i, t);
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = 'STRICT_TRANS_TABLES';
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE CASE g WHEN 1 THEN e WHEN 2 THEN j END;
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = '';
SELECT id FROM mix_a WHERE COALESCE(b, j, b) NOT IN (t, CASE WHEN g = 1 THEN h WHEN id > 4 THEN h ELSE n END) ORDER BY id;
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE CASE g WHEN 1 THEN y WHEN 2 THEN d END NOT BETWEEN t AND 7.00;
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
DELETE FROM mix_a WHERE CASE WHEN g = 1 THEN 0.50 WHEN id > 4 THEN d ELSE d END NOT BETWEEN t AND m;
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = 'STRICT_TRANS_TABLES';
SELECT id FROM mix_a WHERE IF(g = 1, y, t) IN (COALESCE(d, h, d), t) ORDER BY id;
BEGIN;
DELETE FROM mix_a WHERE NULLIF(?, 18446744073709551615) LIKE '2024%' -- with ["x"];
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = '';
BEGIN;
DELETE FROM mix_a WHERE CASE WHEN g = 1 THEN 7e0 WHEN id > 4 THEN f ELSE TIME'10:11:12' END NOT BETWEEN 5e-1 AND TIME'10:11:12';
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = 'STRICT_TRANS_TABLES';
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE NULLIF(TIME'10:11:12', b) NOT BETWEEN DATE'2024-05-06' AND LEAST(t, h);
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = '';
SELECT id FROM mix_a WHERE ? IN (IF(g = 1, b, m), e) ORDER BY id -- with [""];
SET sql_mode = 'STRICT_TRANS_TABLES';
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE IF(g = 1, b, d) < '';
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = '';
BEGIN;
DELETE FROM mix_a WHERE IF(g = 1, e, y) BETWEEN 7e0 AND 'x';
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE IFNULL(t, b);
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
DELETE FROM mix_a WHERE COALESCE(h, b, b);
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
DELETE FROM mix_a WHERE IFNULL(7.00, j) NOT BETWEEN COALESCE(y, e, e) AND t;
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode = 'STRICT_TRANS_TABLES';
BEGIN;
DELETE FROM mix_a WHERE NULLIF(0, e) NOT BETWEEN j AND m;
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE IF(g = 1, y, e) BETWEEN i AND '';
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;

-- A numeric WHEN must not turn another WHEN into a numeric comparison.
SET sql_mode='';
SELECT id, CASE IFNULL(f, e) WHEN '' THEN 1 WHEN IF(g = 1, u, f) THEN 2 ELSE 3 END k FROM mix_a ORDER BY id;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id, CASE IF(g = 1, u, '0') WHEN 0 THEN 1 WHEN '7.0' THEN 2 ELSE 3 END k FROM mix_a ORDER BY id;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id, CASE IF(g = 1, t, n) WHEN t THEN 1 WHEN u THEN 2 ELSE 3 END k FROM mix_a ORDER BY id;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_a WHERE IFNULL(i, f) NOT IN (t, e) ORDER BY id;
-- A marker can take its type from another WHEN.
SELECT id, CASE IF(g = 1, 7.00, e) WHEN 5e-1 THEN 1 WHEN ? THEN 2 ELSE 3 END k FROM mix_a ORDER BY id -- with ["7.0"];
SELECT id, CASE IF(g = 1, 7.00, e) WHEN 5e-1 THEN 1 WHEN '7.0' THEN 2 ELSE 3 END k FROM mix_a ORDER BY id;

-- Compare a numeric column to the index of an ENUM in a mixed list.
SELECT id, u IN (IFNULL(i,t), e) AS listed, u = e AS same FROM mix_a ORDER BY id;
BEGIN;
DELETE FROM mix_a WHERE u IN (IFNULL(i,t), e);
SELECT id FROM mix_a ORDER BY id;
ROLLBACK;

-- Numeric LEAST, a BIT in CONCAT, and members of mixed lists.
SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci;
SELECT id FROM mix_a WHERE b IN (LEAST(i, d), e) ORDER BY id;
SELECT id FROM mix_a WHERE f NOT IN (e, LEAST(y, t)) ORDER BY id;
SELECT id FROM mix_a WHERE n NOT IN (CONCAT(b, i), e) ORDER BY id;
SELECT id FROM mix_a WHERE IF(g = 1, d, e) IN (7, m) ORDER BY id;
SELECT id FROM mix_a WHERE m NOT IN (b, IF(g = 1, e, n)) ORDER BY id;
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE 0 NOT IN (CASE g WHEN 1 THEN t WHEN 2 THEN e END, e);
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE ? NOT IN (j, CASE g WHEN 1 THEN n WHEN 2 THEN m END) -- with ["0"];
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE ? NOT BETWEEN t AND CASE g WHEN 1 THEN e WHEN 2 THEN n END -- with ["2020-01-01"];
SELECT id, o FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode='';
BEGIN;
DELETE FROM mix_a WHERE CASE g WHEN 1 THEN e WHEN 2 THEN f END NOT IN (f, j);
SELECT id FROM mix_a ORDER BY id;
ROLLBACK;

-- A DOUBLE probe reads blank markers of numeric CASE and IF as zero.
-- A nonnumeric word and an exact-number probe still reject the write.
SET sql_mode='STRICT_TRANS_TABLES';
BEGIN;
DELETE FROM mix_a WHERE 5e-1 IN (CASE g WHEN 1 THEN n WHEN 2 THEN ? END, i) -- with [""];
SELECT id FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
DELETE FROM mix_a WHERE 0e0 IN (IF(g = 1, n, ?), i) -- with [" "];
SELECT id FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
DELETE FROM mix_a WHERE 5e-1 IN (CASE g WHEN 1 THEN n WHEN 2 THEN ? END, i) -- with ["x"];
SELECT id FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
DELETE FROM mix_a WHERE 0.5 IN (CASE g WHEN 1 THEN n WHEN 2 THEN ? END, i) -- with [""];
SELECT id FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
DELETE FROM mix_a WHERE 0e0 IN (IF(g = 1, n, ?), i) -- with ["\u000b"];
SELECT id FROM mix_a ORDER BY id;
ROLLBACK;
BEGIN;
DELETE FROM mix_a WHERE 0e0 IN (IF(g = 1, n, ?), i) -- with ["\u00a0"];
SELECT id FROM mix_a ORDER BY id;
ROLLBACK;

-- A wrong answer can still lose another previously correct row.
-- 1234/4054.0
SET sql_mode='STRICT_TRANS_TABLES';
BEGIN;
UPDATE mix_a SET o = o + 1 WHERE mix_a.y BETWEEN CAST('7' AS JSON) AND mix_a.h;
SELECT id,o FROM mix_a ORDER BY id;
ROLLBACK;
-- 1234/12874.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_a WHERE IF(g = 1, mix_a.i, mix_a.t) IN ('', DATE'2024-05-06') ORDER BY id;
-- 1235/3163.0
SET sql_mode='';
SELECT id FROM mix_a WHERE GREATEST(mix_a.d, mix_a.j) NOT BETWEEN mix_a.y AND 'x' ORDER BY id;
-- 1236/4174.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_a WHERE IF(g = 1, 18446744073709551615, mix_a.t) <> DATE'2024-05-06' ORDER BY id;
-- 1236/6946.0
SET sql_mode='';
SELECT id FROM mix_a WHERE IF(g = 1, mix_a.n, mix_a.e) IN ('', DATE'2024-05-06') ORDER BY id;
-- 1236/10487.0
SET sql_mode='';
SELECT id FROM mix_a WHERE IF(g = 1, mix_a.t, mix_a.f) IN (DATE'2024-05-06', mix_a.e) ORDER BY id;

-- A wrong answer can still lose another previously correct row.
-- 1234/6307.0
SET sql_mode='';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.y = CASE WHEN g = 1 THEN mix_a.d WHEN id > 4 THEN mix_a.d ELSE mix_a.n END) k FROM mix_a ORDER BY id;
-- 1234/11228.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.n = IF(g = 1, mix_a.u, TIME'10:11:12')) k FROM mix_a ORDER BY id;
-- 1234/13217.0
SET sql_mode='';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.y = COALESCE(mix_a.h, mix_a.m, TIMESTAMP'2024-05-06 00:00:00')) k FROM mix_a ORDER BY id;
-- 1234/16029.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.d = GREATEST(DATE'2024-05-06', mix_a.j)) k FROM mix_a ORDER BY id;
-- 1234/20035.0
SET sql_mode='';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.y = CASE WHEN g = 1 THEN TIMESTAMP'2024-05-06 00:00:00' WHEN id > 4 THEN mix_a.i ELSE mix_a.i END) k FROM mix_a ORDER BY id;
-- 1235/3862.0
SET sql_mode='';
SELECT id FROM mix_a WHERE NULLIF(mix_a.h, mix_a.i) IN (GREATEST(mix_a.t, mix_a.t), mix_a.m) ORDER BY id;
-- 1235/5824.0
SET sql_mode='';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.d = NULLIF(DATE'2024-05-06', mix_a.h)) k FROM mix_a ORDER BY id;
-- 1235/7998.0
SET sql_mode='';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.y = CASE g WHEN 1 THEN mix_a.t WHEN 2 THEN mix_a.d END) k FROM mix_a ORDER BY id;
-- 1235/8110.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.b = CASE g WHEN 1 THEN TIME'10:11:12' WHEN 2 THEN mix_a.e END) k FROM mix_a ORDER BY id;
-- 1235/8279.0
SET sql_mode='';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.y = CASE g WHEN 1 THEN mix_a.u WHEN 2 THEN mix_a.m END) k FROM mix_a ORDER BY id;
-- 1235/9143.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.y = CASE WHEN g = 1 THEN mix_a.d WHEN id > 4 THEN mix_a.e ELSE mix_a.e END) k FROM mix_a ORDER BY id;
-- 1235/12320.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_a WHERE GREATEST(mix_a.j, DATE'2024-05-06') BETWEEN mix_a.f AND b'110111' ORDER BY id;
-- 1235/14814.0
SET sql_mode='';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.n = IF(g = 1, mix_a.t, TIME'10:11:12')) k FROM mix_a ORDER BY id;
-- 1235/15255.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.y = CASE WHEN g = 1 THEN mix_a.d WHEN id > 4 THEN mix_a.e ELSE mix_a.e END) k FROM mix_a ORDER BY id;
-- 1235/20149.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_a WHERE NULLIF(mix_a.h, mix_a.b) NOT BETWEEN mix_a.t AND TIMESTAMP'2024-05-06 00:00:00' ORDER BY id;
-- 1236/4392.0
SET sql_mode='';
SELECT id FROM mix_a ORDER BY COALESCE(mix_a.b, ?, mix_a.t), id -- with [""];
-- 1236/6155.0
SET sql_mode='';
SELECT id FROM mix_a ORDER BY COALESCE(mix_a.n, ?, mix_a.t) DESC, id -- with ["x"];
-- 1236/7730.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.t = NULLIF(TIMESTAMP'2024-05-06 00:00:00', mix_a.h)) k FROM mix_a ORDER BY id;
-- 1236/10277.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.m = GREATEST(mix_a.d, mix_a.e)) k FROM mix_a ORDER BY id;
-- 1236/15478.0
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id, (SELECT COUNT(*) FROM mix_b WHERE mix_b.m = GREATEST(TIMESTAMP'2024-05-06 00:00:00', mix_a.e)) k FROM mix_a ORDER BY id;

-- Nested comparisons with SET and TIMESTAMP. Check every row after
-- each write, including a strict write which must fail atomically.
CREATE TABLE mix_nested (id INT PRIMARY KEY, g INT, i INT, o INT, n DECIMAL(8,2), f DOUBLE, z TIMESTAMP NULL, j JSON, e ENUM('x','0','abc'), s SET('x','0','abc'), d DATE, y YEAR, h TIME);
INSERT INTO mix_nested SELECT id,g,i,o,n,f,m,j,e,CASE id WHEN 1 THEN '0' WHEN 2 THEN 'x' WHEN 3 THEN 'abc' WHEN 5 THEN 'x,abc' WHEN 6 THEN '' END,d,y,h FROM mix_a;
SET sql_mode='STRICT_TRANS_TABLES';
SELECT id FROM mix_nested WHERE s IN (d, IF(g=1,y,h)) ORDER BY id;
SELECT id FROM mix_a WHERE m NOT BETWEEN j AND GREATEST(m,j) ORDER BY id;
BEGIN;
DELETE FROM mix_nested WHERE i NOT IN (CASE g WHEN 1 THEN j WHEN 2 THEN z END, e);
SELECT id,o FROM mix_nested ORDER BY id;
ROLLBACK;
BEGIN;
DELETE FROM mix_nested WHERE n NOT BETWEEN IF(g=1,s,j) AND z;
SELECT id,o FROM mix_nested ORDER BY id;
ROLLBACK;
SET sql_mode='';
BEGIN;
UPDATE mix_nested SET o=o+1 WHERE GREATEST(j,z) NOT IN (f,z);
SELECT id,o FROM mix_nested ORDER BY id;
ROLLBACK;

-- A DATE returned by COALESCE keeps its eight digits in numeric
-- comparisons, even beside a DATETIME branch.
SET sql_mode='STRICT_TRANS_TABLES';
BEGIN;
DELETE FROM mix_a WHERE COALESCE(d,m) <> 20240506;
SELECT id FROM mix_a ORDER BY id;
ROLLBACK;
SET sql_mode='';
BEGIN;
UPDATE mix_a SET o=o+1 WHERE 20240506 < COALESCE(d,m);
SELECT id,o FROM mix_a ORDER BY id;
ROLLBACK;

-- In a UNION with text, a truncated DECIMAL marker keeps the
-- digits read before the warning. Extra zeroes change DISTINCT.
SELECT COUNT(*) FROM (SELECT CASE g WHEN 1 THEN n WHEN 2 THEN ? END v FROM mix_a UNION SELECT t FROM mix_a) z -- with ["x"];
SELECT CASE g WHEN 1 THEN n WHEN 2 THEN ? END v FROM mix_a UNION SELECT t FROM mix_a ORDER BY v -- with ["2.50x"];
