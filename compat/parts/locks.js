const { target, write, ordered } = require('../lib/after');
// Row locks, step by step, with several connections on each server.
//
// A step is [connection, statement], or
//   ['?b']  what became of the statement b is waiting on: its answer or "waits"
//   ['!d']  the connection d is cut
//   ['d>b', 'KILL QUERY']  d ends what b runs
// Whether a statement waits is a matter of time, so a scenario that differs
// runs again, on both, with three times the patience, and only that counts.
const { compare, text } = require('../lib/compare');

const RR = 'SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ', RC = 'SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED';
const UNIQUE = [['a', 'SELECT id, u FROM ru WHERE u=10 ORDER BY id'], ['a', 'SELECT id FROM ru WHERE u IN (10,20,30) ORDER BY u, id'], ['a', 'SELECT id, u FROM ru ORDER BY id'], ['a', 'SELECT COUNT(*) FROM ru WHERE u>5'], ['a', 'SELECT x.id, y.id FROM ru x JOIN ru y ON y.u=x.u ORDER BY 1, 2']];
const SCENARIOS = {
  'wait, then see the new row': [['a', 'BEGIN'], ['b', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['b', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['a', 'UPDATE rl SET v=11 WHERE id=1'], ['?b'], ['a', 'COMMIT'], ['?b'], ['b', 'UPDATE rl SET v=v+1 WHERE id=1'], ['b', 'COMMIT'], ['a', 'SELECT v FROM rl WHERE id=1']],
  'rollback frees': [['a', 'BEGIN'], ['a', 'UPDATE rl SET v=99 WHERE id=1'], ['b', 'UPDATE rl SET v=v+5 WHERE id=1'], ['?b'], ['a', 'ROLLBACK'], ['?b'], ['a', 'SELECT v FROM rl WHERE id=1']],
  'another row is free, a plain read never waits': [['a', 'BEGIN'], ['a', 'SELECT * FROM rl WHERE id=1 FOR UPDATE'], ['b', 'UPDATE rl SET v=7 WHERE id=2'], ['?b'], ['b', 'SELECT v FROM rl WHERE id=1'], ['?b'], ['a', 'COMMIT']],
  'share': [['a', 'BEGIN'], ['b', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1 FOR SHARE'], ['b', 'SELECT v FROM rl WHERE id=1 LOCK IN SHARE MODE'], ['?b'], ['c', 'UPDATE rl SET v=3 WHERE id=1'], ['?c'], ['a', 'COMMIT'], ['?c'], ['b', 'COMMIT'], ['?c']],
  'NOWAIT': [['a', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['b', 'SELECT v FROM rl WHERE id=1 FOR UPDATE NOWAIT'], ['?b'], ['b', 'SELECT v FROM rl WHERE id=2 FOR UPDATE NOWAIT'], ['?b'], ['a', 'COMMIT']],
  'deadlock': [['a', 'BEGIN'], ['b', 'BEGIN'], ['a', 'UPDATE rl SET v=1 WHERE id=1'], ['b', 'UPDATE rl SET v=2 WHERE id=2'], ['a', 'UPDATE rl SET v=1 WHERE id=2'], ['?a'], ['b', 'UPDATE rl SET v=2 WHERE id=1'], ['?b'], ['?a'], ['a', 'COMMIT'], ['a', 'SELECT id,v FROM rl WHERE id<3']],
  'insert where a row is being deleted': [['a', 'BEGIN'], ['a', 'DELETE FROM rl WHERE id=3'], ['b', 'INSERT INTO rl VALUES (3,1,30)'], ['?b'], ['a', 'COMMIT'], ['?b'], ['a', 'SELECT * FROM rl WHERE id=3']],
  'the same key inserted twice': [['a', 'BEGIN'], ['a', 'INSERT INTO rl VALUES (50,1,1)'], ['b', 'INSERT INTO rl VALUES (50,1,2)'], ['?b'], ['a', 'COMMIT'], ['?b']],
  'the same key inserted twice, the first taken back': [['a', 'BEGIN'], ['a', 'INSERT INTO rl VALUES (51,1,1)'], ['b', 'INSERT INTO rl VALUES (51,1,2)'], ['?b'], ['a', 'ROLLBACK'], ['?b'], ['a', 'SELECT v FROM rl WHERE id=51']],
  'insert into a locked range': [['a', 'BEGIN'], ['a', 'SELECT id FROM rl WHERE g=2 FOR UPDATE'], ['b', 'INSERT INTO rl VALUES (60,2,1)'], ['?b'], ['c', 'UPDATE rl SET v=0 WHERE id=1'], ['?c'], ['a', 'COMMIT'], ['?b']],
  'a single locking read waits': [['a', 'BEGIN'], ['a', 'UPDATE rl SET v=42 WHERE id=1'], ['b', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['?b'], ['a', 'COMMIT'], ['?b']],
  'a lost connection frees': [['d', 'BEGIN'], ['d', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['b', 'UPDATE rl SET v=77 WHERE id=1'], ['?b'], ['!d'], ['?b']],
  // Keep the first queued writer's lock through its table check.
  // Otherwise the second can commit between the UPDATE and SELECT.
  'a queue, first come first served': [['a', 'BEGIN'], ['b', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['b', 'UPDATE rl SET v=v+1 WHERE id=1'], ['c', 'UPDATE rl SET v=v+1 WHERE id=1'], ['?c'], ['a', 'UPDATE rl SET v=100 WHERE id=1'], ['a', 'COMMIT'], ['?b'], ['b', 'COMMIT'], ['?c'], ['a', 'SELECT v FROM rl WHERE id=1']],
  'a plain read first, then a lock': [['a', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=2'], ['a', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['b', 'UPDATE rl SET v=5 WHERE id=1'], ['?b'], ['a', 'UPDATE rl SET v=6 WHERE id=1'], ['a', 'COMMIT'], ['?b'], ['a', 'SELECT v FROM rl WHERE id=1']],
  // What was read is old, what is written is not: no change is lost.
  'REPEATABLE READ: read, others write, add': [['a', RR], ['a', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'UPDATE rl SET v=v+5 WHERE id=1'], ['a', 'SELECT v FROM rl WHERE id=1'], ['a', 'UPDATE rl SET v=v+1 WHERE id=1'], ['a', 'SELECT v FROM rl WHERE id=1'], ['a', 'COMMIT'], ['b', 'SELECT v FROM rl WHERE id=1']],
  'REPEATABLE READ: a locking read sees the present': [['a', RR], ['a', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'UPDATE rl SET v=15 WHERE id=1'], ['a', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'UPDATE rl SET v=16 WHERE id=1'], ['?b'], ['a', 'COMMIT'], ['?b']],
  'REPEATABLE READ: an insert meets a row it does not see': [['a', RR], ['a', 'BEGIN'], ['a', 'SELECT COUNT(*) FROM rl'], ['b', 'INSERT INTO rl VALUES (70,1,1)'], ['a', 'SELECT COUNT(*) FROM rl WHERE id=70'], ['a', 'INSERT INTO rl VALUES (70,1,2)'], ['a', 'UPDATE rl SET v=9 WHERE id=70'], ['a', 'SELECT * FROM rl WHERE id=70'], ['a', 'COMMIT']],
  'REPEATABLE READ: write what was read (the last wins)': [['a', RR], ['b', RR], ['a', 'BEGIN'], ['b', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'SELECT v FROM rl WHERE id=1'], ['a', 'UPDATE rl SET v=11 WHERE id=1'], ['b', 'UPDATE rl SET v=12 WHERE id=1'], ['?b'], ['a', 'COMMIT'], ['?b'], ['b', 'COMMIT'], ['a', 'SELECT v FROM rl WHERE id=1']],
  'READ COMMITTED: each read is of the present': [['a', RC], ['a', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'BEGIN'], ['b', 'UPDATE rl SET v=33 WHERE id=1'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'COMMIT'], ['a', 'SELECT v FROM rl WHERE id=1'], ['a', 'UPDATE rl SET v=v+1 WHERE id=1'], ['a', 'COMMIT'], ['a', 'SELECT v FROM rl WHERE id=1']],
  'READ COMMITTED: two add to the same row': [['a', RC], ['b', RC], ['a', 'BEGIN'], ['b', 'BEGIN'], ['a', 'UPDATE rl SET v=v+1 WHERE id=1'], ['b', 'UPDATE rl SET v=v+1 WHERE id=1'], ['?b'], ['a', 'COMMIT'], ['?b'], ['b', 'COMMIT'], ['a', 'SELECT v FROM rl WHERE id=1']],
  // A value of a unique key that is two rows' at once, seen from the first moment (P245).
  'REPEATABLE READ: a unique value given up and taken': [['a', RR], ['a', 'BEGIN'], ['a', 'SELECT COUNT(*) FROM ru'], ['b', 'UPDATE ru SET u=11 WHERE id=1'], ['a', 'UPDATE ru SET u=10 WHERE id=2'], ...UNIQUE, ['a', 'SAVEPOINT s'], ['a', 'UPDATE ru SET v=9 WHERE id=1'], ...UNIQUE, ['a', 'ROLLBACK TO s'], ...UNIQUE, ['a', 'COMMIT'], ['a', 'SELECT id, u FROM ru ORDER BY id']],
  'REPEATABLE READ: a unique value of a row deleted, taken by a new one': [['a', RR], ['a', 'BEGIN'], ['a', 'SELECT COUNT(*) FROM ru'], ['b', 'DELETE FROM ru WHERE id=1'], ['a', 'INSERT INTO ru VALUES (9,10,9)'], ...UNIQUE, ['a', 'DELETE FROM ru WHERE id=9'], ...UNIQUE, ['a', 'COMMIT'], ['a', 'SELECT id, u FROM ru ORDER BY id']],
  'REPEATABLE READ: a unique value that others moved, then given up here': [['a', RR], ['a', 'BEGIN'], ['a', 'SELECT COUNT(*) FROM ru'], ['b', 'UPDATE ru SET u=11 WHERE id=1'], ['b', 'UPDATE ru SET u=10 WHERE id=2'], ['a', 'UPDATE ru SET v=5 WHERE id=2'], ...UNIQUE, ['a', 'UPDATE ru SET u=40 WHERE id=2'], ...UNIQUE, ['a', 'COMMIT'], ['a', 'SELECT id, u FROM ru ORDER BY id']],
  // Temporary tables: of one connection, made at once, their rows the transaction's.
  'a temporary table hides a table, for its connection': [['a', 'CREATE TEMPORARY TABLE rl (id INT PRIMARY KEY, w INT)'], ['a', 'INSERT INTO rl VALUES (1,5)'], ['a', 'SELECT * FROM rl'], ['b', 'SELECT * FROM rl ORDER BY id'], ['b', 'CREATE TEMPORARY TABLE rl (z INT)'], ['b', 'INSERT INTO rl VALUES (8)'], ['a', 'SELECT * FROM rl'], ['b', 'SELECT * FROM rl'], ['b', 'DROP TABLE rl'], ['b', 'SELECT * FROM rl ORDER BY id'], ['a', 'DROP TEMPORARY TABLE rl'], ['a', 'SELECT * FROM rl ORDER BY id'], ['a', 'DROP TEMPORARY TABLE rl']],
  'a temporary table in a transaction': [['a', RR], ['a', 'BEGIN'], ['a', 'UPDATE rl SET v=500 WHERE id=1'], ['a', 'CREATE TEMPORARY TABLE rt (id INT PRIMARY KEY AUTO_INCREMENT, n INT)'], ['b', 'SELECT v FROM rl WHERE id=1'], ['a', 'INSERT INTO rt (n) VALUES (1),(2)'], ['a', 'SELECT * FROM rt'], ['b', 'SELECT * FROM rt'], ['a', 'ROLLBACK'], ['a', 'SELECT * FROM rt'], ['a', 'SELECT v FROM rl WHERE id=1'], ['a', 'INSERT INTO rt (n) VALUES (3)'], ['a', 'SELECT n FROM rt']],
  'a temporary table of a select in a transaction': [['a', RR], ['a', 'BEGIN'], ['a', 'UPDATE rl SET v=500 WHERE id=1'], ['a', 'CREATE TEMPORARY TABLE rt AS SELECT id, v FROM rl'], ['a', 'SELECT * FROM rt ORDER BY id'], ['a', 'SAVEPOINT s'], ['a', 'DELETE FROM rt WHERE id<3'], ['a', 'SELECT COUNT(*) FROM rt'], ['a', 'ROLLBACK TO s'], ['a', 'SELECT COUNT(*) FROM rt'], ['a', 'COMMIT'], ['a', 'SELECT * FROM rt ORDER BY id'], ['b', 'SELECT v FROM rl WHERE id=1']],
  'a temporary table dropped in a transaction': [['a', 'CREATE TEMPORARY TABLE rt (id INT PRIMARY KEY)'], ['a', 'INSERT INTO rt VALUES (1)'], ['a', 'BEGIN'], ['a', 'SELECT * FROM rt'], ['a', 'INSERT INTO rt VALUES (2)'], ['a', 'UPDATE rl SET v=9 WHERE id=1'], ['a', 'DROP TEMPORARY TABLE rt'], ['a', 'SELECT * FROM rt'], ['a', 'COMMIT'], ['a', 'SELECT * FROM rt'], ['b', 'SELECT v FROM rl WHERE id=1']],
  'temporary tables of two transactions at once': [['a', 'BEGIN'], ['b', 'BEGIN'], ['a', 'CREATE TEMPORARY TABLE rt (id INT PRIMARY KEY)'], ['b', 'CREATE TEMPORARY TABLE rt (id INT PRIMARY KEY, x INT)'], ['a', 'INSERT INTO rt VALUES (1)'], ['b', 'INSERT INTO rt VALUES (1,7)'], ['a', 'COMMIT'], ['b', 'COMMIT'], ['a', 'SELECT * FROM rt'], ['b', 'SELECT * FROM rt'], ['a', 'CREATE TABLE rl2 (id INT PRIMARY KEY)'], ['b', 'SELECT * FROM rl2'], ['b', 'DROP TABLE rl2']],
  'NOWAIT, a gap and a share': [['a', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1 FOR SHARE'], ['b', 'SELECT v FROM rl WHERE id=1 FOR SHARE NOWAIT'], ['b', 'SELECT v FROM rl WHERE id=1 FOR UPDATE NOWAIT'], ['b', 'SELECT v FROM rl WHERE id<4 ORDER BY id FOR UPDATE NOWAIT'], ['a', 'COMMIT'], ['b', 'SELECT v FROM rl WHERE id<4 ORDER BY id FOR UPDATE NOWAIT']],
  'KILL frees no one but the one that waits': [['a', 'BEGIN'], ['a', 'UPDATE rl SET v=1 WHERE id=1'], ['b', 'BEGIN'], ['b', 'UPDATE rl SET v=2 WHERE id=2'], ['b', 'UPDATE rl SET v=2 WHERE id=1'], ['?b'], ['c', 'UPDATE rl SET v=3 WHERE id=2'], ['?c'], ['d>b', 'KILL QUERY'], ['?b'], ['?c'], ['b', 'COMMIT'], ['?c'], ['a', 'COMMIT'], ['a', 'SELECT * FROM rl ORDER BY id']],
};
// At every level: a queue of jobs, taken by several workers.
for (const level of ['READ UNCOMMITTED', 'READ COMMITTED', 'REPEATABLE READ', 'SERIALIZABLE']) {
  const at = ['a', 'b', 'c'].map((c) => [c, `SET SESSION TRANSACTION ISOLATION LEVEL ${level}`]), begin = [['a', 'BEGIN'], ['b', 'BEGIN']];
  const NEXT = 'SELECT id FROM rl WHERE v < 100 ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED';
  Object.assign(SCENARIOS, {
    [`${level}: jobs, one each`]: [...at, ...begin, ['a', NEXT], ['b', NEXT], ['c', 'BEGIN'], ['c', NEXT], ['a', 'UPDATE rl SET v=101 WHERE id=1'], ['b', 'UPDATE rl SET v=102 WHERE id=2'], ['a', 'COMMIT'], ['b', NEXT], ['c', NEXT], ['b', 'COMMIT'], ['c', 'ROLLBACK'], ['a', NEXT], ['a', 'SELECT * FROM rl ORDER BY id']],
    [`${level}: by an index, none left`]: [...at, ...begin, ['a', 'SELECT id FROM rl WHERE g=1 LIMIT 1 FOR UPDATE SKIP LOCKED'], ['b', 'SELECT id FROM rl WHERE g=1 LIMIT 1 FOR UPDATE SKIP LOCKED'], ['c', 'SELECT id FROM rl WHERE g=1 LIMIT 1 FOR UPDATE SKIP LOCKED'], ['b', 'COMMIT'], ['c', 'SELECT id FROM rl WHERE g=1 FOR UPDATE SKIP LOCKED'], ['a', 'COMMIT']],
    [`${level}: by its key`]: [...at, ...begin, ['a', 'SELECT v FROM rl WHERE id=2 FOR UPDATE'], ['b', 'SELECT v FROM rl WHERE id=2 FOR UPDATE SKIP LOCKED'], ['b', 'SELECT v FROM rl WHERE id IN (1,2,3) FOR UPDATE SKIP LOCKED'], ['a', 'COMMIT'], ['b', 'SELECT v FROM rl WHERE id=2 FOR UPDATE SKIP LOCKED'], ['b', 'COMMIT']],
    [`${level}: a changed row, and shares`]: [...at, ...begin, ['a', 'UPDATE rl SET v=11 WHERE id=1'], ['a', 'SELECT v FROM rl WHERE id=2 FOR SHARE'], ['b', 'SELECT id, v FROM rl ORDER BY id FOR SHARE SKIP LOCKED'], ['b', 'SELECT id, v FROM rl ORDER BY id FOR UPDATE SKIP LOCKED'], ['a', 'COMMIT'], ['b', 'SELECT id, v FROM rl ORDER BY id FOR UPDATE SKIP LOCKED'], ['b', 'COMMIT']],
    [`${level}: what was skipped is not held, what was taken is`]: [...at, ...begin, ['a', NEXT], ['b', NEXT], ['c', 'UPDATE rl SET v=5 WHERE id=4'], ['?c'], ['c', 'UPDATE rl SET v=6 WHERE id=2'], ['?c'], ['b', 'COMMIT'], ['?c'], ['a', 'COMMIT']],
    [`${level}: counted, grouped, joined`]: [...at, ...begin, ['a', 'SELECT id FROM rl WHERE id=2 FOR UPDATE'], ['b', 'SELECT COUNT(*) FROM rl FOR UPDATE SKIP LOCKED'], ['b', 'SELECT g, SUM(v) FROM rl GROUP BY g ORDER BY g FOR UPDATE SKIP LOCKED'], ['b', 'SELECT x.id, y.id FROM rl x JOIN rl y ON y.g=x.g ORDER BY x.id, y.id FOR UPDATE SKIP LOCKED'], ['a', 'COMMIT']],
    [`${level}: last first, one with OF`]: [...at, ...begin, ['a', 'SELECT id FROM rl ORDER BY id DESC LIMIT 1 FOR UPDATE SKIP LOCKED'], ['b', 'SELECT id FROM rl ORDER BY id DESC LIMIT 2 FOR UPDATE SKIP LOCKED'], ['c', 'SELECT id FROM rl ORDER BY v DESC LIMIT 1 FOR UPDATE OF rl SKIP LOCKED'], ['c', 'SELECT id FROM rl FOR UPDATE OF nope SKIP LOCKED'], ['b', 'ROLLBACK'], ['c', 'SELECT id FROM rl ORDER BY id DESC FOR SHARE SKIP LOCKED'], ['a', 'COMMIT']],
    ...(level.startsWith('READ') && { [`${level}: a row looked at and not wanted stays free`]: [...at, ...begin, ['a', 'SELECT id FROM rl WHERE g = 1 AND v = 20 FOR UPDATE SKIP LOCKED'], ['b', 'SELECT id FROM rl WHERE g = 1 FOR UPDATE SKIP LOCKED'], ['a', 'COMMIT']] }),
    [`${level}: NOWAIT`]: [...at, ...begin, ['a', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['b', 'SELECT v FROM rl WHERE id=1 FOR UPDATE NOWAIT'], ['b', 'SELECT v FROM rl WHERE id=3 FOR UPDATE NOWAIT'], ['c', 'UPDATE rl SET v=0 WHERE id=3'], ['?c'], ['a', 'COMMIT'], ['b', 'SELECT v FROM rl WHERE id=1 FOR SHARE NOWAIT'], ['b', 'COMMIT'], ['?c']],
  });
}
const WAITS = { done: 'waits' };
const sleep = (ms) => new Promise((f) => setTimeout(f, ms));

module.exports = {
  name: 'locks', about: 'row locks with four connections: who waits, who goes on, who loses', tables: ['rl', 'ru'],
  async run({ tally, opt, random, open }) {
    const names = Object.keys(SCENARIOS);
    for (let s = opt.at ? opt.at[0] : 0; s < (opt.at ? opt.at[0] + 1 : names.length); s++) {
      const steps = SCENARIOS[names[s]];
      if (!steps) return;
      let [a, b] = await play(steps, open, 150);
      if (a.some((x, i) => compare(x, b[i]))) [a, b] = await play(steps, open, 450);
      for (const [i, [who, sql]] of steps.entries()) {
        const shown = `${names[s]}: ${steps.slice(0, i + 1).map((x) => x.join(' ')).join('; ')}`;
        if (opt.at) opt.log(`${who} ${sql || ''}\n  -- nadb:  ${text(a[i])}\n  -- mysql: ${text(b[i])}`);
        await tally.judge(shown, a[i], b[i], `${s}.${i}`, random(opt.seed, 'locks', s, i));
        if (a[i].table && b[i].table) {
          const { sql, answer } = a[i].table;
          await tally.read(shown + '; ' + sql, sql, answer, b[i].table.answer, `${s}.${i}`, random(opt.seed, 'locks', s, i, 'rows'));
        }
      }
    }
  },
};

/** One scenario on both servers at the same time: the answers of its steps. */
async function play(steps, open, patience) {
  return Promise.all(['nadb', 'mysql'].map(async (at) => {
    const conn = {}, last = {}, out = [];
    for (const who of ['a', 'b', 'c', 'd']) conn[who] = await open(at);
    try {
      for (const sql of ['DROP TABLE IF EXISTS rl', 'CREATE TABLE rl (id INT PRIMARY KEY, g INT, v INT, KEY (g))', 'DROP TABLE IF EXISTS ru', 'CREATE TABLE ru (id INT PRIMARY KEY, u INT, v INT, UNIQUE KEY (u))', 'INSERT INTO ru VALUES (1,10,1),(2,20,2),(3,30,3),(4,NULL,4)', 'INSERT INTO rl VALUES (1,1,10),(2,1,20),(3,2,30),(4,9,40)']) await conn.a.ask(sql);
      // A full scan in a SERIALIZABLE transaction would acquire
      // locks the scenario never requested. READ UNCOMMITTED can see
      // another writer's dirty rows. In the job scenarios each writer
      // makes one change and commits it. Inspect it at commit from the
      // idle connection, which reads only committed rows.
      const atCommit = steps.some(([, sql]) => /ISOLATION LEVEL (SERIALIZABLE|READ UNCOMMITTED)/.test(sql));
      const pending = {}, ids = {};
      for (const c of 'abcd') ids[c] = (await conn[c].ask('SELECT CONNECTION_ID()')).rows[0][0];
      for (const [who, sql] of steps) {
        if (who[0] === '!') { conn[who[1]].close(); await sleep(patience); out.push({ done: 'cut' }); continue; }
        const name = who[0].replace('?', '') || who[1];
        if (who[1] === '>') { last[name] = { answer: await conn[name].ask(`${sql} ${ids[who[2]]}`) }; await sleep(patience); out.push(last[name].answer); continue; }
        if (sql) {
          if (atCommit && sql === 'BEGIN') pending[name] = new Set();
          const mine = last[name] = { answer: null };
          mine.work = conn[name].ask(sql).then(async x => {
            // A blocked writer can only read its table after the lock
            // is granted. Keep the read on that connection, including
            // for temporary tables. Never reopen a killed session.
            mine.answer = x;
            if (x.error === 'no answer') return;
            let table;
            if (write(sql)) {
              if (pending[name]) pending[name].add(target(sql));
              else table = target(sql);
            } else if (pending[name] && /^(COMMIT|ROLLBACK)$/.test(sql)) {
              const changed = pending[name];
              if (changed.size > 1) throw Error('expected a single job table');
              table = [...changed][0];
              delete pending[name];
            }
            if (table) {
              const look = 'SELECT * FROM ' + table;
              x.table = { sql: look, answer: ordered(await conn[atCommit ? 'd' : name].ask(look)) };
            }
          });
        }
        await Promise.race([last[name].work, sleep(patience)]);
        out.push(last[name].answer || WAITS);
      }
    } finally { for (const c of Object.values(conn)) c.close(); await sleep(patience / 2); }
    return out;
  }));
}
