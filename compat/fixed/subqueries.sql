-- Subqueries asked by many rows: their table is read once.
DROP TABLE IF EXISTS sp, sd;
CREATE TABLE sp (id INT PRIMARY KEY, k INT);
CREATE TABLE sd (id INT PRIMARY KEY, k INT, i INT, v DECIMAL(6,2), KEY (i));
INSERT INTO sp WITH RECURSIVE n (x) AS (SELECT 0 UNION ALL SELECT x + 1 FROM n WHERE x < 199) SELECT x, IF(x % 20 = 0, NULL, x) FROM n;
INSERT INTO sd SELECT id, id DIV 2 * 4, id DIV 2 * 4, id / 4 FROM sp;
SELECT COUNT(*) FROM sp WHERE EXISTS (SELECT COUNT(*) FROM sd WHERE sd.k = sp.k);
SELECT COUNT(*) FROM sp WHERE EXISTS (SELECT MAX(v) FROM sd WHERE sd.i = sp.k);
SELECT COUNT(*) FROM sp WHERE NOT EXISTS (SELECT 1 FROM sd WHERE sd.i = sp.k);
SELECT id, (SELECT SUM(v) FROM sd WHERE sd.i = sp.k) a, (SELECT COUNT(*) FROM sd WHERE sd.k = sp.k) b, (SELECT IFNULL(AVG(v), 7) FROM sd WHERE sd.i = sp.k AND v > 9) c FROM sp ORDER BY id;
SELECT id FROM sp WHERE 1 < (SELECT COUNT(*) FROM sd WHERE sd.i = sp.k) ORDER BY id;
SELECT id FROM sp WHERE 0 IN (SELECT COUNT(v) FROM sd WHERE sd.k = sp.k) ORDER BY id LIMIT 30;
-- EXISTS of an aggregate: one row, unless grouped, filtered or cut (P265).
SELECT id, EXISTS (SELECT COUNT(*) FROM sd WHERE sd.k = sp.k) a, NOT EXISTS (SELECT SUM(v) FROM sd WHERE sd.k = sp.k) b FROM sp ORDER BY id;
SELECT id, EXISTS (SELECT COUNT(*) FROM sd WHERE sd.k = sp.k GROUP BY sd.i) a, EXISTS (SELECT COUNT(*) c FROM sd WHERE sd.k = sp.k HAVING c > 1) b, EXISTS (SELECT COUNT(*) FROM sd WHERE sd.k = sp.k LIMIT 0) c, EXISTS (SELECT COUNT(*) FROM sd WHERE sd.k = sp.k LIMIT 1 OFFSET 1) d FROM sp ORDER BY id;
DROP TABLE sp, sd;
