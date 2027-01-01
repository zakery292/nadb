// node scripts/load-data-test.js MYSQL_PORT
// Only on a disposable local server with local_infile OFF. Needs mysql2 from compat.
'use strict';
const assert = require('node:assert/strict');
const { Readable } = require('node:stream');
const mysql = require(require.resolve('mysql2/promise', { paths: [__dirname + '/../compat'] }));
const host = Object.values(require('node:os').networkInterfaces()).flat().find(a => a.internal && a.family === 'IPv4').address;
const port = Number(process.argv[2]);
const db = 'infile_' + process.pid;
async function run() {
  let file, requests = 0;
  const open = (flags = []) => mysql.createConnection({
    host, port, user: 'root', flags, infileStreamFactory(name) {
      assert.equal(name, 'rows.tsv');
      requests++;
      return Readable.from(file.map(b => Buffer.from(b)));
    }
  });
  const c = await open();
  const q = async sql => (await c.query(sql))[0];
  const load = "LOAD DATA LOCAL INFILE 'rows.tsv' ";
  const into = 'INTO TABLE t';
  const info = (r, n, d, s, w) => {
    assert.equal(r.info, 'Records: ' + n + '  Deleted: ' + d + '  Skipped: ' + s + '  Warnings: ' + w);
    assert.equal(r.affectedRows, n + d - s);
    assert.equal(r.warningStatus, w);
  };
  try {
    await q('CREATE DATABASE ' + db);
    await q('USE ' + db);
    await q('CREATE TABLE t (i INT PRIMARY KEY, s VARCHAR(10))');
    assert.equal(Number((await q('SELECT @@global.local_infile AS v'))[0].v), 0);
    await assert.rejects(q('SET local_infile=1'), { errno: 1229 });
    await assert.rejects(q(load + into), { errno: 3948 });
    await q('SET GLOBAL local_infile = ON');
    assert.equal((await q("SHOW VARIABLES LIKE 'local_infile'"))[0].Value, 'ON');
    await assert.rejects(c.prepare(load + into), { errno: 1295 });
    await assert.rejects(q("PREPARE p FROM \"LOAD DATA LOCAL INFILE 'rows.tsv' INTO TABLE t\""), { errno: 1295 });
    await assert.rejects(q(load + 'INTO TABLE missing'), { errno: 1146 });
    const no = await open(['-LOCAL_FILES']);
    try {
      await assert.rejects(no.query(load + 'INTO TABLE ' + db + '.t'), { errno: 3948 });
    } finally { await no.end(); }
    assert.equal(requests, 0);

    file = ['1\talpha\n2\tbeta\n1\tdup\n3\t\\N\n4\ttail'];
    info(await q(load + into), 5, 0, 1, 1);
    assert.equal((await q('SHOW WARNINGS'))[0].Code, 1062);
    file = ['1\tnew\n5\tother\n'];
    info(await q(load + 'REPLACE ' + into), 2, 1, 0, 0);
    file = Array.from(Buffer.from('header\r\n>6,"a,b"\r\n>7,"a""b"\r\n>8,"é\nz"\r\n'), x => Buffer.from([x]));
    info(await q(load + 'IGNORE ' + into + " CHARACTER SET utf8mb4 FIELDS TERMINATED BY ',' OPTIONALLY ENCLOSED BY '\"' LINES STARTING BY '>' TERMINATED BY '\\r\\n' IGNORE 1 LINES (@n,@txt) SET i=@n, s=UPPER(@txt)"), 3, 0, 0, 0);
    assert.deepEqual((await q('SELECT i,s FROM t ORDER BY i')).map(r => [Number(r.i),r.s]), [[1,'new'],[2,'beta'],[3,null],[4,'tail'],[5,'other'],[6,'A,B'],[7,'A"B'],[8,'É\nZ']]);
    assert.equal((await q('SELECT @txt AS v'))[0].v, 'é\nz');
    file = [Buffer.from('9\tcaf\xe9\n', 'latin1')];
    info(await q(load + into + ' CHARACTER SET latin1'), 1, 0, 0, 0);
    assert.equal((await q('SELECT s FROM t WHERE i=9'))[0].s, 'café');
    await q('BEGIN');
    await q("INSERT INTO t VALUES (10,'kept')");
    await q('SAVEPOINT user_point');
    file = ['11\tgood\n12\ttoo_long_for_column\n'];
    await assert.rejects(q(load + 'REPLACE ' + into), { errno: 1406 });
    assert.deepEqual(await q('SELECT i FROM t WHERE i>=10'), [{i:10}]);
    file = ['13\tok\n'];
    info(await q(load + into), 1, 0, 0, 0);
    await q('ROLLBACK TO user_point');
    await q('COMMIT');
    file = [Buffer.from('14\tgood\n15\t\xff\n', 'latin1')];
    await assert.rejects(q(load + into + ' CHARACTER SET utf8mb4'), { errno: 1300 });
    assert.deepEqual(await q('SELECT i FROM t WHERE i>=10'), [{i:10}]);
    file = ["16\ttext\n17\t@var\n18\tBob's\n"];
    info(await q(load + into + ' (i,s) SET s=UPPER(s)'), 3, 0, 0, 0);
    assert.deepEqual((await q('SELECT s FROM t WHERE i>=16 ORDER BY i')).map(r => r.s), ['TEXT','@VAR',"BOB'S"]);
    file = ["19\t20\tabc\n21\tok\n22\n"];
    info(await q(load + into), 3, 0, 0, 2);
    assert.deepEqual((await q('SHOW WARNINGS')).map(r => Number(r.Code)), [1262,1261]);
    file = ['23\n'];
    await assert.rejects(q(load + 'REPLACE ' + into), { errno: 1261 });
    file = ['23\tok\ttoo much\n'];
    await assert.rejects(q(load + 'REPLACE ' + into), { errno: 1262 });
    assert.deepEqual(await q('SELECT * FROM t WHERE i=23'), []);
    file = ['00000000023fixed\n'];
    info(await q(load + into + " FIELDS TERMINATED BY ''"), 1, 0, 0, 0);
    assert.equal((await q('SELECT s FROM t WHERE i=23'))[0].s, 'fixed');
    file = ['24|a=|b^^25|x=nz^^'];
    info(await q(load + into + " FIELDS TERMINATED BY '|' ESCAPED BY '=' LINES TERMINATED BY '^^'"), 2, 0, 0, 0);
    assert.deepEqual((await q('SELECT s FROM t WHERE i>=24 ORDER BY i')).map(r => r.s), ['a|b','x\nz']);
    file = ['26\t27\n'];
    info(await q(load + into + ' (i,i)'), 1, 0, 0, 0);
    assert.deepEqual(await q('SELECT * FROM t WHERE i>=26'), [{i:27,s:null}]);
    await assert.rejects(q('SELECT @@session.local_infile'), { errno: 1238 });
    await q('SET @@GLOBAL.local_infile=ON');
    // A quote that also serves as the escape only escapes another quote.
    // Split every pair across packets, including the field and line endings.
    await q("CREATE TABLE csv (id INT PRIMARY KEY, s VARCHAR(12) DEFAULT 'fallback', n INT DEFAULT 42, z INT)");
    const csv = load + 'INTO TABLE csv';
    file = Array.from(Buffer.from('1,5"x,8\n2,5",8\n3,5""x,8\n4,"5""x",8\n5,5"n,8\n6,5"\n7\n'), x => Buffer.from([x]));
    info(await q(csv + " FIELDS TERMINATED BY ',' ENCLOSED BY '\"' ESCAPED BY '\"' (id,s,n)"), 7, 0, 0, 3);
    assert.deepEqual((await q('SELECT id,s,n FROM csv ORDER BY id')).map(r => [r.id,r.s,r.n]),
      [[1,'5"x',8],[2,'5"',8],[3,'5"x',8],[4,'5"x',8],[5,'5"n',8],[6,'5"',0],[7,'',0]]);
    file = ['8\n'];
    info(await q(csv), 1, 0, 0, 3);
    assert.deepEqual(await q('SELECT s,n,z FROM csv WHERE id=8'), [{s:'',n:0,z:null}]);
    file = ['9\n'];
    info(await q(load + 'REPLACE INTO TABLE csv (id,@txt) SET s=@txt'), 1, 0, 0, 0);
    assert.deepEqual(await q('SELECT s,n,@txt AS v FROM csv WHERE id=9'), [{s:null,n:42,v:null}]);

    // Found with random files (compat/load-data-random.js), as MySQL 9.7.4.
    await q("CREATE TABLE two (a VARCHAR(20), b VARCHAR(20))");
    await q("CREATE TABLE need (a INT NOT NULL, d DATE NOT NULL, e ENUM('x','y') NOT NULL)");
    const told = async () => (await q('SHOW WARNINGS')).map(r => [Number(r.Code), r.Message]);
    const short = n => [1261, 'Row ' + n + " doesn't contain data for all columns"];
    const rows = async t => (await c.query({ sql: 'SELECT * FROM ' + t, rowsAsArray: true, dateStrings: true }))[0];
    const two = async (text, options, how = '') => {
      await q('DELETE FROM two');
      file = [text];
      return q(load + how + 'INTO TABLE two FIELDS ' + options);
    };
    const comma = "TERMINATED BY ','", quoted = comma + " ENCLOSED BY '\"'";
    // A separator at the end of a line is no further field.
    info(await two('1,a,\n2,b,\n', comma, 'REPLACE '), 2, 0, 0, 0);
    assert.deepEqual(await rows('two'), [['1','a'],['2','b']]);
    info(await two('1,a,,\n', comma), 1, 0, 0, 1);
    // At the end of the file no field begins after it.
    info(await two('1,', comma), 1, 0, 0, 1);
    assert.deepEqual(await told(), [short(1)]);
    assert.deepEqual(await rows('two'), [['1',null]]);
    info(await two('1,\n', comma), 1, 0, 0, 0);
    assert.deepEqual(await rows('two'), [['1','']]);
    // A quote without an end is part of the value.
    info(await two('1,"open\n2,x\n', quoted), 1, 0, 0, 0);
    assert.deepEqual(await rows('two'), [['1','"open\n2,x\n']]);
    info(await two('1,"abc"', quoted), 1, 0, 0, 0);
    assert.deepEqual(await rows('two'), [['1','abc']]);
    info(await two('1,"abc"', quoted + " ESCAPED BY '\"'"), 1, 0, 0, 0);
    assert.deepEqual(await rows('two'), [['1','"abc"']]);
    // Values set back are not warned of, NULLs are, and all in order.
    file = ['1\nx\n\\N\t2024-02-03\t\\N\n'];
    info(await q(load + 'INTO TABLE need'), 3, 0, 0, 7);
    assert.deepEqual(await told(), [short(1), short(1), [1366, "Incorrect integer value: 'x' for column 'a' at row 2"], short(2), short(2),
      ...['a','e'].map(n => [1263, "Column set to default value; NULL supplied to NOT NULL column '" + n + "' at row 3"])]);
    assert.deepEqual(await rows('need'), [[1,'0000-00-00',''],[0,'0000-00-00',''],[0,'2024-02-03','']]);
    // Strictly, what the rows before it say comes first.
    file = ['x\t2024-02-03\tx\n1\n'];
    await assert.rejects(q(load + 'REPLACE INTO TABLE need'), { errno: 1366 });
    // More warnings than are kept: the number still counts all.
    await q('DELETE FROM need');
    file = ['1\n'.repeat(3000)];
    info(await q(load + 'INTO TABLE need'), 3000, 0, 0, 6000);
    assert.equal((await told()).length, 1024);

    await q('CREATE TABLE computed (a INT, b INT AS (a+1) STORED, c INT)');
    file = ['10\t999\t12\n'];
    info(await q(load + 'INTO TABLE computed'), 1, 0, 0, 0);
    assert.deepEqual(await q('SELECT * FROM computed'), [{a:10,b:11,c:12}]);
    await q('CREATE VIEW named AS SELECT id, s AS label FROM csv');
    file = ['11\tthrough\n'];
    info(await q(load + 'INTO TABLE named'), 1, 0, 0, 0);
    assert.deepEqual(await q('SELECT s,n FROM csv WHERE id=11'), [{s:'through',n:42}]);
    await q('CREATE TABLE b (id INT AUTO_INCREMENT PRIMARY KEY, s VARBINARY(80))');
    await q('SET autocommit=0');
    file = [Buffer.from("'single'\n\\0\\Z\\\\\n\xff\x80\n\\N\n", 'latin1')];
    const binary = load + 'INTO TABLE b CHARACTER SET binary (s)';
    const r = await q(binary);
    info(r, 4, 0, 0, 0);
    assert.equal(r.insertId, 0);
    assert.equal(Number((await q('SELECT LAST_INSERT_ID() AS id'))[0].id), 1);
    assert.deepEqual((await q('SELECT HEX(s) AS h FROM b ORDER BY id')).map(x => x.h), ['2773696E676C6527','001A5C','FF80',null]);
    await q('ROLLBACK');
    assert.deepEqual(await q('SELECT * FROM b'), []);
    await q('SET autocommit=1');
    await q('START TRANSACTION READ ONLY');
    await assert.rejects(q(binary), { errno: 1792 });
    await q('ROLLBACK');
    // One statement has one time, in every page of a long file and for \N too.
    await q('CREATE TABLE times (id INT PRIMARY KEY, ts TIMESTAMP(6) NOT NULL, d DATETIME(6) DEFAULT CURRENT_TIMESTAMP(6), e DATETIME(6))');
    file = Array.from({length: 20}, (_, p) => Buffer.from(Array.from({length: 500}, (_, i) => `${p * 500 + i}\t\\N\n`).join('')));
    info(await q(load + 'INTO TABLE times (id, ts) SET e=NOW(6)'), 10000, 0, 0, 0);
    const [times] = await q('SELECT COUNT(DISTINCT ts) a, COUNT(DISTINCT d) b, COUNT(DISTINCT e) c, NOW(6) > MAX(e) later FROM times');
    assert.deepEqual(Object.values(times).map(Number), [1, 1, 1, 1]);
    file = [];
    info(await q(load + into), 0, 0, 0, 0);
    await assert.rejects(q("LOAD DATA LOCAL INFILE @filename INTO TABLE t"), { errno: 1064 });
    const before = requests;
    await assert.rejects(q("CREATE PROCEDURE p() " + load + into));
    await assert.rejects(q("CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW " + load + into));
    assert.equal(requests, before);
    console.log('ok LOCAL capabilities, file name, framing, info, warnings, charsets, SET, transaction and recovery');
  } finally {
    await q('SET GLOBAL local_infile=OFF').finally(() => c.end());
  }
}
run().catch(e => { console.error(e); process.exitCode = 1; });
