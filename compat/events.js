// Scheduled events on nadb and on MySQL 9.7.4 (docs/22-events.md section 7): a fixed list of ordinary uses. Each statement
// is sent to both; the answer (rows with their titles, warnings, or the error's number, state and text) is compared. Times
// of today are compared as the word NOW. At the end some events run on both, and the rows they wrote are compared.
//   node compat/events.js NADB_PORT MYSQL_PORT
// Makes and drops the database nadb_events on both (or the one named in DB). Ends with 1 at any difference.
'use strict';
const mysql = require('mysql2/promise');
const DB = process.env.DB || 'nadb_events';
const SHOWN = `SELECT EVENT_CATALOG, EVENT_SCHEMA, EVENT_NAME, TIME_ZONE, EVENT_BODY, EVENT_DEFINITION, EVENT_TYPE, EXECUTE_AT, INTERVAL_VALUE, INTERVAL_FIELD, SQL_MODE, STARTS, ENDS, STATUS, ON_COMPLETION, CREATED, LAST_ALTERED, LAST_EXECUTED, EVENT_COMMENT, ORIGINATOR FROM information_schema.EVENTS WHERE EVENT_SCHEMA = '${DB}' ORDER BY EVENT_NAME`;
const list = [
  'CREATE TABLE log (id INT AUTO_INCREMENT PRIMARY KEY, what VARCHAR(60))',
  'CREATE EVENT a ON SCHEDULE EVERY 1 DAY DISABLE DO DELETE FROM log WHERE id < 5', 'SHOW CREATE EVENT a', 'SHOW EVENTS', SHOWN,
  "CREATE EVENT b ON SCHEDULE EVERY '1:30' HOUR_MINUTE STARTS '2040-01-02 03:04:05' ENDS '2041-01-01' ON COMPLETION PRESERVE COMMENT 'it''s' DO BEGIN\n  -- a remark\n  DECLARE n INT DEFAULT 1;\n  INSERT INTO log (what) VALUES (n); /* and */\nEND", 'SHOW CREATE EVENT b',
  "CREATE DEFINER = CURRENT_USER EVENT IF NOT EXISTS `c d` ON SCHEDULE AT '2040-01-31 10:00:00' + INTERVAL 1 MONTH DISABLE ON REPLICA DO INSERT INTO log (what) VALUES ('c')", 'SHOW CREATE EVENT `c d`', "SHOW EVENTS LIKE 'b%'", `SHOW EVENTS FROM ${DB} WHERE Name = 'a'`, SHOWN,
  'CREATE EVENT A ON SCHEDULE EVERY 1 DAY DO DO 1', 'CREATE EVENT IF NOT EXISTS a ON SCHEDULE EVERY 1 DAY DO DO 1',
  'ALTER EVENT a COMMENT \'new\'', 'ALTER EVENT a ON SCHEDULE EVERY 2 WEEK STARTS \'2040-01-01\'', 'ALTER EVENT a ON COMPLETION PRESERVE RENAME TO z', 'SHOW CREATE EVENT a', 'SHOW CREATE EVENT z', 'ALTER EVENT z DO DO 2', 'ALTER EVENT z RENAME TO b', 'ALTER EVENT z RENAME TO z', 'ALTER EVENT z ENABLE', 'ALTER EVENT z DISABLE', 'ALTER EVENT nope DISABLE', SHOWN,
  'DROP EVENT z', 'DROP EVENT z', 'DROP EVENT IF EXISTS z', 'SHOW WARNINGS',
  'CREATE EVENT x ON SCHEDULE EVERY 0 DAY DO DO 1', 'CREATE EVENT x ON SCHEDULE EVERY -1 DAY DO DO 1', 'CREATE EVENT x ON SCHEDULE EVERY NULL DAY DO DO 1', "CREATE EVENT x ON SCHEDULE AT 'abc' DO DO 1", 'CREATE EVENT x ON SCHEDULE AT NULL DO DO 1', "CREATE EVENT x ON SCHEDULE EVERY 1 DAY STARTS 'abc' DO DO 1", "CREATE EVENT x ON SCHEDULE EVERY 1 DAY STARTS '2040-01-02' ENDS '2040-01-01' DO DO 1", 'CREATE EVENT x ON SCHEDULE EVERY 1 DAY DO RETURN 1', 'CREATE EVENT x ON SCHEDULE EVERY 1 DAY DO CREATE EVENT y ON SCHEDULE EVERY 1 DAY DO DO 1', 'CREATE EVENT nowhere_.x ON SCHEDULE EVERY 1 DAY DO DO 1',
  "CREATE EVENT x ON SCHEDULE AT '2020-01-02' DO DO 1", SHOWN, "CREATE EVENT x ON SCHEDULE AT '2020-01-02' ON COMPLETION PRESERVE DO DO 1", 'SHOW CREATE EVENT x', "ALTER EVENT x ON SCHEDULE AT '2020-01-03'", 'ALTER EVENT x ON COMPLETION NOT PRESERVE', "ALTER EVENT x ON SCHEDULE AT '2020-01-03' ENABLE", "ALTER EVENT x ON SCHEDULE AT '2040-01-03' ENABLE", 'SHOW CREATE EVENT x', 'DROP EVENT x',
  'CREATE EVENT x ON SCHEDULE EVERY 1.5 HOUR DISABLE DO DO 1', 'SHOW CREATE EVENT x', "ALTER EVENT x ON SCHEDULE EVERY '3' QUARTER", 'SHOW CREATE EVENT x', "ALTER EVENT x ON SCHEDULE EVERY '1-2' YEAR_MONTH", 'SHOW CREATE EVENT x', 'DROP EVENT x',
  "SET time_zone = '+05:30'", "CREATE EVENT x ON SCHEDULE EVERY 1 DAY STARTS '2040-01-01 00:00:00' DISABLE DO DO 1", 'SHOW CREATE EVENT x', "SET time_zone = '+00:00'", 'SHOW CREATE EVENT x', SHOWN, 'DROP EVENT x',
  "SET SESSION sql_mode = 'ANSI_QUOTES'", 'CREATE EVENT "x" ON SCHEDULE EVERY 1 DAY DISABLE DO INSERT INTO "log" (what) VALUES (\'q\')', "SET SESSION sql_mode = 'STRICT_TRANS_TABLES'", 'SHOW CREATE EVENT x', 'DROP EVENT x', 'DROP EVENT b', 'DROP EVENT `c d`', 'SHOW CREATE EVENT nope', 'SHOW EVENTS', 'SELECT @@event_scheduler', 'SET event_scheduler = ON', "SET GLOBAL event_scheduler = 'x'", `SELECT EVENT_NAME FROM information_schema.events WHERE EVENT_SCHEMA = '${DB}'`,
];
// (Each once, two seconds from now: what they wrote is compared, whatever its order.)
const IN2 = 'ON SCHEDULE AT CURRENT_TIMESTAMP + INTERVAL 2 SECOND';
const runs = [
  `CREATE EVENT r1 ${IN2} DO INSERT INTO log (what) VALUES ('one')`,
  `CREATE EVENT r2 ${IN2} ON COMPLETION PRESERVE DO BEGIN DECLARE n INT DEFAULT 0; WHILE n < 3 DO SET n = n + 1; INSERT INTO log (what) VALUES (CONCAT('loop', n)); END WHILE; SELECT * FROM log; INSERT INTO log (what) VALUES ('after a SELECT'); END`,
  `CREATE EVENT r3 ${IN2} DO INSERT INTO log (what) VALUES (CONCAT(SUBSTRING_INDEX(CURRENT_USER(), '@', 1), '/', DATABASE()))`,
  `CREATE EVENT r4 ${IN2} DO BEGIN START TRANSACTION; INSERT INTO log (what) VALUES ('never'); END`,
  `CREATE EVENT r5 ${IN2} DO BEGIN INSERT INTO log (what) VALUES ('before an error'); INSERT INTO nowhere VALUES (1); INSERT INTO log (what) VALUES ('never'); END`,
  `CREATE EVENT r6 ${IN2} DISABLE DO INSERT INTO log (what) VALUES ('never')`,
  'CREATE PROCEDURE p(k INT) INSERT INTO log (what) VALUES (CONCAT(\'p\', k))', `CREATE EVENT r7 ${IN2} DO CALL p(7)`,
  `CREATE EVENT r8 ${IN2} DO BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION INSERT INTO log (what) VALUES ('handled'); INSERT INTO nowhere VALUES (1); END`,
  'CREATE EVENT r9 ON SCHEDULE EVERY 1 HOUR DO INSERT INTO log (what) VALUES (\'at once\')',
  "CREATE EVENT r10 ON SCHEDULE EVERY 1 SECOND STARTS CURRENT_TIMESTAMP + INTERVAL 1 SECOND ENDS CURRENT_TIMESTAMP + INTERVAL 3 SECOND DO INSERT INTO log (what) VALUES ('each second')",
];
const after = ['SELECT what, COUNT(*) AS n FROM log GROUP BY what ORDER BY what', `SELECT EVENT_NAME, STATUS, LAST_EXECUTED IS NULL AS never FROM information_schema.EVENTS WHERE EVENT_SCHEMA = '${DB}' ORDER BY EVENT_NAME`, 'DROP PROCEDURE p'];
const today = v => typeof v === 'string' ? v.replace(/20(2|3[0-7])\d?-\d\d-\d\d \d\d:\d\d:\d\d/g, t => t.startsWith('2020') ? t : 'NOW').replace(/root@localhost|`root`@`localhost`/g, m => m.replace('localhost', '%')) : v;
const text = v => JSON.stringify(v, (k, x) => ['bigint', 'number'].includes(typeof x) ? String(x) : today(x));
(async () => {
  const [nadb, my] = process.argv.slice(2, 4).map(Number);
  if (!nadb || !my) { console.error('node compat/events.js NADB_PORT MYSQL_PORT'); process.exit(2); }
  const con = await Promise.all([nadb, my].map(port => mysql.createConnection({ host: '127.0.0.1', port, user: 'root', password: port === my ? process.env.MYSQL_PWD || '' : '', dateStrings: true })));
  const run = async (c, sql) => {
    try {
      const [r, f] = await c.query(sql);
      const [w] = await c.query('SHOW WARNINGS');
      return text({ out: Array.isArray(r) ? { rows: r, titles: f.map(x => x.name) } : r.affectedRows, warnings: w.map(x => `${x.Level} ${x.Code} ${x.Message}`) });
    } catch (e) { return `${e.errno} ${e.sqlState} ${e.errno === 1064 ? '' : e.sqlMessage}`; }
  };
  let asked = 0, bad = 0;
  const both = async sql => {
    const [a, b] = await Promise.all(con.map(c => run(c, sql)));
    asked++;
    if (a !== b) { bad++; console.log(`${sql.slice(0, 300)}\n  nadb  ${a.slice(0, 2500)}\n  mysql ${b.slice(0, 2500)}`); }
  };
  for (const c of con) for (const q of ["SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci", "SET SESSION time_zone = '+00:00', sql_mode = 'STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION'", `DROP DATABASE IF EXISTS ${DB}`, `CREATE DATABASE ${DB} CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci`, `USE ${DB}`]) await c.query(q);
  for (const q of list) await both(q);
  for (const q of runs) await both(q);
  await new Promise(f => setTimeout(f, 6000));
  for (const q of after) await both(q);
  // Changed just after a moment: what ran does not run again; one that is made anew does (docs/22-events.md section 2).
  const at = new Date(Math.ceil(Date.now() / 1000) * 1000 + 2000), when = `'${at.toISOString().slice(0, 19).replace('T', ' ')}'`;
  await both('TRUNCATE log');
  for (const n of ['s1', 's2', 's3', 's4', 's5']) await both(`CREATE EVENT ${n} ON SCHEDULE EVERY 1 HOUR STARTS ${when} DO INSERT INTO log (what) VALUES ('${n}')`);
  await new Promise(f => setTimeout(f, at - Date.now() + 400));
  for (const q of ["ALTER EVENT s1 COMMENT 'x'", 'ALTER EVENT s2 RENAME TO s2b', `ALTER EVENT s3 ON SCHEDULE EVERY 2 HOUR STARTS ${when}`, 'ALTER EVENT s4 DISABLE', 'ALTER EVENT s4 ENABLE', 'DROP EVENT s5', `CREATE EVENT s5 ON SCHEDULE EVERY 1 HOUR STARTS ${when} DO INSERT INTO log (what) VALUES ('s5')`]) await both(q);
  await new Promise(f => setTimeout(f, 2500));
  await both('SELECT what, COUNT(*) AS n FROM log GROUP BY what ORDER BY what');
  for (const c of con) { await c.query(`DROP DATABASE ${DB}`); await c.end(); }
  console.log(`${asked} statements, ${bad} differences`);
  process.exit(bad ? 1 : 0);
})().catch(e => { console.error(e); process.exit(2); });
