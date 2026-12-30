// Faults that Jepsen found in another new database (https://jepsen.io/analyses/particledb-1.1.4), those that
// one client meets without any node failing, in MySQL's language: nadb and MySQL must answer the same.
// The number is the issue in that report. Its faults under concurrency and with damaged files are not here:
// Jepsen's own workloads, compat/bank.js and compat/parts/isolation.js look for the first kind; the second
// kind nadb HAS (README, known faults).
//
//   node compat/particledb.js NADB_HOST:PORT MYSQL_HOST:PORT     drops the database nadb_particle on both
//   NADB_USER, NADB_PWD, MYSQL_USER, MYSQL_PWD (default root, none). Exits 1 on a new difference.
const m = require('mysql2/promise');
const KNOWN = { 'UPDATE t SET a = c': 'a date set into a number: refused here, stored by MySQL 9.7.4 (receipts/steps.md#date-into-bigint-refused)',
  '7 wrong types assigned/SELECT * FROM t': 'the same: the number was not stored',
  '32 real and double/SELECT * FROM t': 'FLOAT: nadb shows 413491800, MySQL rounds to six digits, 413492000' };
const C={
'20 aggregate in CASE':['CREATE TABLE t (a INT)','INSERT INTO t VALUES (1),(2)',"SELECT CASE WHEN COUNT(*) = 2 THEN 'ok' ELSE 'bad' END v FROM t"],
'2 prepared, many times':['CREATE TABLE t (a INT)','INSERT INTO t VALUES (1),(2)',...Array(8).fill(['SELECT a FROM t WHERE a = ?',[2]])],
'40 SELECT 5 WHERE FALSE':['SELECT 5 WHERE FALSE','SELECT 5 FROM DUAL WHERE FALSE'],
'47 float arithmetic in WHERE, in a transaction':['CREATE TABLE t (a FLOAT)','INSERT INTO t VALUES (3)','BEGIN','SELECT * FROM t WHERE 1 < (a + 2)','SELECT * FROM t WHERE (a * 2) IS NOT NULL','SELECT * FROM t WHERE 1 < (5.0 % 3)','UPDATE t SET a = 4 WHERE (a * 2) > 5','SELECT * FROM t','COMMIT','SELECT * FROM t'],
'18 WHERE 4 = 5':['CREATE TABLE t (a INT PRIMARY KEY, b INT)','INSERT INTO t VALUES (4,5),(5,6)','SELECT * FROM t WHERE b = 4','SELECT * FROM t WHERE b = 5','SELECT * FROM t WHERE nocol = 4','SELECT * FROM t WHERE 4 = 5','UPDATE t SET b = 9 WHERE 4 = 5','DELETE FROM t WHERE 4 = 5','SELECT * FROM t ORDER BY a'],
'35 selects in a transaction':['CREATE TABLE t (a INT UNIQUE)','INSERT INTO t VALUES (1),(2)','BEGIN','SELECT * FROM t ORDER BY a','SELECT * FROM t WHERE a = 1','SELECT * FROM t WHERE a = 3','SELECT * FROM t WHERE a IN (1,2) ORDER BY a','SELECT * FROM t WHERE FALSE','SELECT * FROM t WHERE TRUE ORDER BY a','SELECT * FROM t WHERE 3 = 3 ORDER BY a','COMMIT'],
'8 NOT NULL':['CREATE TABLE t (a BOOLEAN NOT NULL)','INSERT INTO t (a) VALUES (NULL)','SELECT * FROM t','SELECT COUNT(*) FROM t','INSERT INTO t VALUES (1)','UPDATE t SET a = NULL','SELECT * FROM t'],
'9 UNIQUE':['CREATE TABLE t (a BOOLEAN UNIQUE)','INSERT INTO t VALUES (TRUE)','INSERT INTO t VALUES (TRUE)','SELECT * FROM t','INSERT INTO t VALUES (NULL),(NULL)','SELECT COUNT(*) FROM t'],
'29 duplicate primary keys':['CREATE TABLE t (id VARCHAR(20) PRIMARY KEY, d TEXT)',"INSERT INTO t VALUES ('a','a'),('b','b')","UPDATE t SET id = 'c'",'SELECT * FROM t ORDER BY id',"SELECT * FROM t WHERE id LIKE 'c'"],
'57 null primary keys':['CREATE TABLE t (a INT PRIMARY KEY)','INSERT INTO t VALUES (3),(4)','UPDATE t SET a = NULL','SELECT * FROM t ORDER BY a','INSERT INTO t VALUES (NULL)'],
'82 delete then insert the same key':['CREATE TABLE t (a INT PRIMARY KEY)','INSERT INTO t VALUES (7)','BEGIN','DELETE FROM t','INSERT INTO t VALUES (7)','COMMIT','SELECT * FROM t'],
'58 join int to float':['CREATE TABLE t (a INT)','CREATE TABLE u (a FLOAT)','INSERT INTO t VALUES (2),(3)','INSERT INTO u VALUES (2),(3.2)','SELECT * FROM t JOIN u ON t.a = u.a'],
'54 names in joins':['CREATE TABLE t (a INT)','CREATE TABLE u (a INT)','INSERT INTO t VALUES (1)','INSERT INTO u VALUES (1)','SELECT * FROM t JOIN u ON t.a = u.a','SELECT t.a, u.a x FROM t JOIN u ON t.a = u.a JOIN t v ON v.a = t.a'],
'76 joins keep types':['CREATE TABLE t (a INT)','CREATE TABLE u (a FLOAT)','INSERT INTO u VALUES (3.2)','INSERT INTO t VALUES (5)','SELECT * FROM t CROSS JOIN u'],
'59 outer join to an empty table':['CREATE TABLE t (a INT)','CREATE TABLE u (a INT)','INSERT INTO t VALUES (1),(2)','SELECT t.a t, u.a u FROM t LEFT JOIN u ON t.a = u.a ORDER BY 1','SELECT t.a t, u.a u FROM u RIGHT JOIN t ON TRUE ORDER BY 1'],
'77 same names in a join':['CREATE TABLE t (a TEXT)','CREATE TABLE u (a TEXT)',"INSERT INTO t VALUES ('t1'),('x')","INSERT INTO u VALUES ('u1'),('x')","SELECT t.a, u.a FROM t JOIN u ON t.a <> u.a WHERE t.a = 't1' ORDER BY 1,2","SELECT u.a, t.a FROM t JOIN u ON t.a = u.a"],
'26 45 delete in a transaction':['CREATE TABLE t (a BOOLEAN)','INSERT INTO t VALUES (TRUE),(FALSE)','BEGIN','DELETE FROM t','SELECT * FROM t','SELECT COUNT(*), MAX(a) FROM t','SELECT COUNT(*) FROM t WHERE a IS NOT NULL','COMMIT','SELECT COUNT(*) FROM t'],
'23 int set to 1.5, then deleted':['CREATE TABLE t (i INT)','INSERT INTO t VALUES (0)','UPDATE t SET i = 1.5','SELECT * FROM t','DELETE FROM t','SELECT * FROM t'],
'84 double as key':['CREATE TABLE t (a DOUBLE PRIMARY KEY)','INSERT INTO t VALUES (1.0)','UPDATE t SET a = 2','SELECT * FROM t','DELETE FROM t WHERE a = 2','SELECT COUNT(*) FROM t'],
'74 55 64 52 CHAR(n)':['CREATE TABLE t (a CHAR(3))',"INSERT INTO t VALUES ('hi')","SELECT a, LENGTH(a) FROM t WHERE a = 'hi'","UPDATE t SET a = 'yo'","INSERT INTO t VALUES ('large language model')",'DELETE FROM t',"UPDATE t SET a = 'far too long'",'SELECT COUNT(*) FROM t'],
'46 dropped tables come back':['CREATE TABLE t (a VARCHAR(9), b FLOAT)','BEGIN',"INSERT INTO t VALUES ('boo', 18.83)",'COMMIT','DROP TABLE t','CREATE TABLE t (a VARCHAR(9), b FLOAT)','SELECT * FROM t','SELECT COUNT(*) FROM t','DROP TABLE t','CREATE TABLE t (b INT)','SELECT * FROM t'],
'7 wrong types assigned':['CREATE TABLE t (a INT, b BOOLEAN, c DATE)',"INSERT INTO t VALUES (2, FALSE, '2024-01-01')",'SELECT * FROM t WHERE a = b','UPDATE t SET a = c',"UPDATE t SET a = 'x'",'UPDATE t SET c = 5','SELECT * FROM t'],
'16 column order of INSERT':['CREATE TABLE t (name VARCHAR(20), age INT)',"INSERT INTO t (name, age) VALUES ('ann', 15)","INSERT INTO t (age, name) VALUES (16, 'bob')",'SELECT * FROM t ORDER BY age'],
'24 25 update of no row':['CREATE TABLE t (id INT NOT NULL PRIMARY KEY, val INT)','UPDATE t SET val = 1 WHERE id = 5','SELECT * FROM t','INSERT INTO t VALUES (5, 2)','BEGIN','UPDATE t SET val = 3 WHERE id = 6','UPDATE t SET val = val WHERE id = 5','COMMIT','SELECT * FROM t'],
'44 BEGIN in a transaction':['CREATE TABLE t (a INT)','BEGIN','INSERT INTO t VALUES (1)','BEGIN','INSERT INTO t VALUES (2)','ROLLBACK','SELECT * FROM t'],
'43 a failed statement in a transaction':['CREATE TABLE t (a INT)','BEGIN','INSERT INTO t VALUES (3)','THIS IS NOT VALID SQL','ROLLBACK','SELECT * FROM t','BEGIN','INSERT INTO t VALUES (4)','SELECT nocol FROM t','COMMIT','SELECT * FROM t'],
'48 aggregates see the transaction':['CREATE TABLE t (a INT)','INSERT INTO t VALUES (2)','BEGIN','INSERT INTO t VALUES (3),(4)','SELECT COUNT(*) FROM t','SELECT COUNT(*) FROM t WHERE a > 2','SELECT * FROM t WHERE a > 1 ORDER BY a','SELECT SUM(a) FROM t','ROLLBACK','SELECT COUNT(*) FROM t'],
'91 zero values':['CREATE TABLE t (a INT, b DOUBLE, c VARCHAR(9))',"INSERT INTO t VALUES (0,0.0,''),(1,1,'x'),(0,0.0,'')",'BEGIN',"UPDATE t SET a = 5, b = 6, c = 'y'",'SELECT * FROM t','COMMIT','SELECT * FROM t'],
'41 a text as key':['CREATE TABLE t (a VARCHAR(50) PRIMARY KEY)',"INSERT INTO t VALUES ('mood')",'BEGIN','SELECT * FROM t',"SELECT * FROM t WHERE a = 'mood'",'SELECT COUNT(*) FROM t',"UPDATE t SET a = 'Mood2'",'SELECT * FROM t','COMMIT'],
'33 order by an unused column':['CREATE TABLE t (a BOOLEAN)','SELECT COUNT(*) FROM t WHERE (a >= a) ORDER BY a LIMIT 0'],
'6 text against number':['CREATE TABLE t (a VARCHAR(9), b SMALLINT)','DELETE FROM t WHERE a = b',"INSERT INTO t VALUES ('1',1),('x',0),('x',2)",'SELECT * FROM t WHERE a = b ORDER BY b'],
'94 decimal against float':['CREATE TABLE t (a DOUBLE)','INSERT INTO t VALUES (1.0)','SELECT * FROM t WHERE ((0 / 1.2002480805601245E26) >= t.a)','SELECT * FROM t WHERE 0.99999999999999999999999999999999999 < a'],
'12 13 NULL':['CREATE TABLE t (a INT)','INSERT INTO t VALUES (2),(NULL)','SELECT * FROM t WHERE NULL','UPDATE t SET a = 5 WHERE a = NULL','SELECT * FROM t ORDER BY a','SELECT 1 = NULL, NULL IS NULL, NULL <=> NULL'],
'30 50 logic on numbers':['SELECT TRUE AND 5, 5 AND TRUE, 5 AND FALSE, 5 OR TRUE, 1 AND 2','CREATE TABLE t (a INT)','INSERT INTO t VALUES (0),(3)','UPDATE t SET a = NOT a','SELECT * FROM t ORDER BY a',"SELECT 'cat' OR FALSE"],
'5 a column set twice':['CREATE TABLE t (a INT, b INT)','INSERT INTO t VALUES (0,0)','UPDATE t SET a = 1, a = 2','SELECT * FROM t','INSERT INTO t (a, a) VALUES (1,2)'],
'10 unknown columns':['CREATE TABLE t (a INT)','SELECT * FROM t WHERE b = 1','UPDATE t SET a = 1 WHERE b = 1','DELETE FROM t WHERE b = 1'],
'14 11 large integers':['SELECT 9223372036854775808, 18446744073709551615, 18446744073709551616','CREATE TABLE t (a SMALLINT, b INT, c BIGINT)','INSERT INTO t (a) VALUES (32768)','INSERT INTO t (a) VALUES (9223372036854775808)','INSERT INTO t (b) VALUES (2147483648)','INSERT INTO t (c) VALUES (9223372036854775808)','INSERT INTO t (a) VALUES (1.234E40)','INSERT INTO t VALUES (32767,-2147483648,9223372036854775807)','UPDATE t SET a = a + 1','SELECT * FROM t'],
'49 61 34 51 arithmetic':['SELECT POW(-1,0), POW(200,-200), 1.0/0, 1 DIV 0, 3.0 % 2, 5.5 % -2, -5 % 3','SELECT POW(200,200)','SELECT EXP(1000)'],
'88 56 literals':['SELECT 1.0 + 1E-39 = 1.0','SELECT -4.56E500','SELECT 1e308*10','SELECT 81938.0 / 81937.82012987136848'],
'60 87 updates that count':['CREATE TABLE t (a FLOAT, b BIGINT, d DECIMAL(20,3))','INSERT INTO t VALUES (1.2, 58950791971326900, 1.005)','UPDATE t SET a = a + 1, b = b + 1E-1, d = d * 1.1','SELECT * FROM t','UPDATE t SET b = b + 0.1','SELECT b FROM t'],
'32 real and double':['CREATE TABLE t (a FLOAT, b DOUBLE)','INSERT INTO t VALUES (4.134917993754883E8, 4.134917993754883E8)','SELECT * FROM t'],
'19 63 80 numbers that are equal':["SELECT 0.0 = '0.0', 0.0 = 0, 0e0 = 0, 1 = 0.9999999999999999999999999",'CREATE TABLE t (a INT)','INSERT INTO t VALUES (-1),(0),(5)','SELECT * FROM t WHERE a != POW(0.1,25) ORDER BY a','SELECT * FROM t WHERE a != 0.90000000000000000000000000000000000000 ORDER BY a','SELECT * FROM t WHERE a != -0.34656654456890453890613489540952456545 ORDER BY a'],
'22 42 93 order of texts':['CREATE TABLE t (a VARCHAR(20))',"INSERT INTO t VALUES ('_aa'),('a'),('aa'),('aaa'),('B'),('b'),('Z'),(' x'),('-x'),('é'),('e'),('f'),('')",'SELECT * FROM t ORDER BY a, HEX(a)','SELECT * FROM t ORDER BY a, HEX(a) LIMIT 5',"SELECT 'a' < 'B', 'a' = 'A', 'e' = 'é'"],
'unique swapped in one UPDATE':['CREATE TABLE t (a INT UNIQUE)','INSERT INTO t VALUES (0),(1)','UPDATE t SET a = NOT a','SELECT * FROM t ORDER BY a','UPDATE t SET a = a + 1','UPDATE t SET a = a + 1 ORDER BY a DESC','SELECT * FROM t ORDER BY a'],
'isolation levels are taken or refused':['SET TRANSACTION ISOLATION LEVEL SERIALIZABLE','SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED','SELECT @@transaction_isolation','SET SESSION TRANSACTION ISOLATION LEVEL BANANA','SELECT @@transaction_isolation'],
};
const show=async(c,q)=>{try{const [r,f]=Array.isArray(q)?await c.execute({sql:q[0],rowsAsArray:true},q[1]):await c.query({sql:q,rowsAsArray:true});if(!Array.isArray(r))return `ok ${r.affectedRows}`;return JSON.stringify([f.map(x=>x.name),f.map(x=>x.columnType),r])}catch(e){return `ERR ${e.errno}`}};
(async()=>{const at=(a,user,password)=>{const [host,port]=(a||'').split(':');return {host,port:Number(port),user:user||'root',password:password||''}};
const N=at(process.argv[2],process.env.NADB_USER,process.env.NADB_PWD),M=at(process.argv[3],process.env.MYSQL_USER,process.env.MYSQL_PWD);let known=0;
if(!N.port||!M.port){console.error('particledb.js NADB_HOST:PORT MYSQL_HOST:PORT');process.exit(2)}
let n=0,bad=0,cases=0;
for(const [name,qs] of Object.entries(C)){cases++;const cs=[];for(const o of [N,M]){const c=await m.createConnection({...o,supportBigNumbers:true,bigNumberStrings:true,dateStrings:true});await c.query('DROP DATABASE IF EXISTS nadb_particle');await c.query('CREATE DATABASE nadb_particle');await c.query('USE nadb_particle');cs.push(c)}
for(const q of qs){n++;const [a,b]=await Promise.all(cs.map(c=>show(c,q)));if(a!==b){if(KNOWN[q]||KNOWN[name+'/'+q]){known++;continue}bad++;console.log(`DIFF ${name}\n   ${Array.isArray(q)?q[0]:q}\n   nadb  ${a.slice(0,300)}\n   mysql ${b.slice(0,300)}`)}}cs.forEach(c=>c.destroy())}
console.log(`${cases} cases, ${n} statements, ${bad} differ, ${known} known`);process.exit(bad||n<280?1:0)})().catch(e=>{console.error(e.message);process.exit(2)});
