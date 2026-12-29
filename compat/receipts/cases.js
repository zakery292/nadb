// The cases of compat/receipts.js. claim: 'same' = nadb and MySQL answer alike; 'differs' = they do not, by a fault of nadb, or with
// wrong: 'mysql' by one of MySQL.
const kept = (change) => [
  ['A', 'CREATE TABLE t (id INT PRIMARY KEY, v INT, hit INT)'], ['A', 'INSERT INTO t VALUES (1, 7, 0), (2, 8, 0)'],
  ['A', 'prepare find', 'SELECT id FROM t WHERE v = ? ORDER BY id'], ['A', 'prepare mark', 'UPDATE t SET hit = hit + 1 WHERE v = ?'],
  ['A', 'execute find', ['007']], ['A', 'execute mark', ['007']], ['B', 'UPDATE t SET hit = 0'], ...change,
  ['A', 'execute find', ['007']], ['A', "SELECT id FROM t WHERE v = '007' ORDER BY id"],
  ['A', 'execute mark', ['007']], ['A', 'SELECT id, v, hit FROM t ORDER BY id'],
];
const lost = (level) => [
  ...(level ? ['A', 'B'].map((s) => [s, `SET SESSION TRANSACTION ISOLATION LEVEL ${level}`]) : []),
  ['A', 'CREATE TABLE t (id INT PRIMARY KEY, n INT)'], ['A', 'INSERT INTO t VALUES (1, 100), (2, 100), (3, 100)'],
  ['A', 'BEGIN'], ['A', 'SELECT * FROM t ORDER BY id'], ['B', 'BEGIN'], ['B', 'SELECT * FROM t ORDER BY id'],
];
module.exports = {
  'kept-statement-alter': { claim: 'same', title: 'A prepared statement keeps the type its value had, also after ALTER TABLE',
    why: 'Prepared against an INT column, `v = ?` with the text 007 goes on comparing as a number when the column has become text: it finds and CHANGES the row with 7 as well as the one with 007. The same text sent as a plain statement finds only 007. A reviewer reported this as silent corruption by nadb.',
    steps: kept([['B', 'ALTER TABLE t MODIFY v VARCHAR(16)'], ['B', "UPDATE t SET v = '007' WHERE id = 2"]]) },
  'kept-statement-new-table': { claim: 'same', title: 'The same after the table was dropped and made again', why: 'As kept-statement-alter, with another table under the old name.',
    steps: kept([['B', 'DROP TABLE t'], ['B', 'CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(16), hit INT)'], ['B', "INSERT INTO t VALUES (1, '7', 0), (2, '007', 0)"]]) },
  'kept-statement-rename': { claim: 'same', title: 'The same after the table was renamed away', why: 'As kept-statement-alter, with the old table renamed and a new one in its place.',
    steps: kept([['B', 'RENAME TABLE t TO away'], ['B', 'CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(16), hit INT)'], ['B', "INSERT INTO t VALUES (1, '7', 0), (2, '007', 0)"]]) },
  'lost-update-default-level': { claim: 'same', title: 'Two transfers at the default isolation level lose an update',
    why: 'Both sessions read the balances, work out new ones and write them. At REPEATABLE READ, the default, the second overwrites the first and money appears from nowhere (300 becomes 310). An outside review found it with our bank test.',
    docs: 'https://dev.mysql.com/doc/refman/8.0/en/innodb-consistent-read.html (the snapshot holds for SELECT, not for what UPDATE meets); FOR UPDATE: https://dev.mysql.com/doc/refman/8.0/en/innodb-locking-reads.html',
    steps: [...lost(), ['A', 'UPDATE t SET n = 90 WHERE id = 1'], ['A', 'UPDATE t SET n = 110 WHERE id = 2'], ['A', 'COMMIT'], ['B', 'UPDATE t SET n = 80 WHERE id = 1'], ['B', 'UPDATE t SET n = 120 WHERE id = 3'], ['B', 'COMMIT'], ['A', 'SELECT * FROM t ORDER BY id'], ['A', 'SELECT SUM(n) FROM t']] },
  'date-into-int-error-number': { claim: 'differs', title: 'A date set into a TINYINT: both refuse it, nadb with another error number', why: 'Both refuse and change nothing. nadb says 1265, MySQL 1264, so a program that looks at the number behaves differently.',
    steps: [['A', 'CREATE TABLE t (a INT, c DATE)'], ['A', "INSERT INTO t VALUES (2, '2024-01-01')"], ['A', 'ALTER TABLE t MODIFY a TINYINT'], ['A', 'UPDATE t SET a = c'], ['A', 'SELECT * FROM t']] },
  'date-into-bigint-refused': { claim: 'differs', title: 'A date or time set into a BIGINT, DOUBLE or DECIMAL: MySQL stores it as a number, nadb refuses', why: 'MySQL writes 2024-01-01 10:11:12 as 20240101101112. nadb gives an error and changes nothing.',
    steps: [['A', 'CREATE TABLE t (a BIGINT, b DOUBLE, d DECIMAL(20,2), c DATETIME)'], ['A', "INSERT INTO t VALUES (1, 1, 1, '2024-01-01 10:11:12')"], ['A', 'UPDATE t SET a = c'], ['A', 'UPDATE t SET b = c'], ['A', 'UPDATE t SET d = c'], ['A', 'SELECT * FROM t']] },
  'float-shown-with-more-digits': { claim: 'differs', title: 'FLOAT: both store the same number, nadb shows more of its digits', why: 'MySQL shows a FLOAT with six digits, nadb with as many as tell it apart from its neighbours. The last step shows that the stored number is the same. A prepared statement gets the same on both.',
    steps: [['A', 'CREATE TABLE t (id INT PRIMARY KEY, a FLOAT)'], ['A', 'INSERT INTO t VALUES (1, 4.134917993754883E8), (2, 1234.5678)'], ['A', 'SELECT a FROM t ORDER BY id'], ['A', 'prepare all', 'SELECT a FROM t ORDER BY id'], ['A', 'execute all', []], ['A', 'SELECT a + 0e0 FROM t ORDER BY id']] },
  'float-as-text': { claim: 'differs', title: 'FLOAT made into text: 0.1 becomes 0.10000000149011612', why: 'CONCAT, CAST AS CHAR and GROUP_CONCAT show the digits of the stored number as a DOUBLE. MySQL gives 0.1.',
    steps: [['A', 'CREATE TABLE t (a FLOAT)'], ['A', 'INSERT INTO t VALUES (0.1)'], ['A', 'SELECT CONCAT(a) FROM t'], ['A', 'SELECT CAST(a AS CHAR) FROM t'], ['A', 'SELECT GROUP_CONCAT(a) FROM t'], ['A', "SELECT a = 0.1, CONCAT(a) = '0.1' FROM t"]] },
  'float-with-decimals-not-rounded': { claim: 'differs', title: 'FLOAT(10,3): nadb stores the number without rounding it to three decimals', why: 'MySQL rounds when it stores. nadb keeps more than the column was made for, so sums and comparisons can differ.',
    steps: [['A', 'CREATE TABLE t (a FLOAT(10,3))'], ['A', 'INSERT INTO t VALUES (1234.56789)'], ['A', 'SELECT a FROM t'], ['A', 'SELECT a + 0e0 FROM t'], ['A', 'SELECT COUNT(*) FROM t WHERE a + 0e0 > 1234.5679']] },
};
