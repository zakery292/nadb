// Row locks, step by step, with several connections on each server.
//
// A step is [connection, statement], or
//   ['?b']  what became of the statement b is waiting on: its answer or "waits"
//   ['!d']  the connection d is cut
// Whether a statement waits is a matter of time, so a scenario that differs
// runs again, on both, with three times the patience, and only that counts.
const { compare, text } = require('../lib/compare');

const RR = 'SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ', RC = 'SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED';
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
  'a queue, first come first served': [['a', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['b', 'UPDATE rl SET v=v+1 WHERE id=1'], ['c', 'UPDATE rl SET v=v+1 WHERE id=1'], ['?c'], ['a', 'UPDATE rl SET v=100 WHERE id=1'], ['a', 'COMMIT'], ['?b'], ['?c'], ['a', 'SELECT v FROM rl WHERE id=1']],
  'a plain read first, then a lock': [['a', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=2'], ['a', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['b', 'UPDATE rl SET v=5 WHERE id=1'], ['?b'], ['a', 'UPDATE rl SET v=6 WHERE id=1'], ['a', 'COMMIT'], ['?b'], ['a', 'SELECT v FROM rl WHERE id=1']],
  // What was read is old, what is written is not: no change is lost.
  'REPEATABLE READ: read, others write, add': [['a', RR], ['a', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'UPDATE rl SET v=v+5 WHERE id=1'], ['a', 'SELECT v FROM rl WHERE id=1'], ['a', 'UPDATE rl SET v=v+1 WHERE id=1'], ['a', 'SELECT v FROM rl WHERE id=1'], ['a', 'COMMIT'], ['b', 'SELECT v FROM rl WHERE id=1']],
  'REPEATABLE READ: a locking read sees the present': [['a', RR], ['a', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'UPDATE rl SET v=15 WHERE id=1'], ['a', 'SELECT v FROM rl WHERE id=1 FOR UPDATE'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'UPDATE rl SET v=16 WHERE id=1'], ['?b'], ['a', 'COMMIT'], ['?b']],
  'REPEATABLE READ: an insert meets a row it does not see': [['a', RR], ['a', 'BEGIN'], ['a', 'SELECT COUNT(*) FROM rl'], ['b', 'INSERT INTO rl VALUES (70,1,1)'], ['a', 'SELECT COUNT(*) FROM rl WHERE id=70'], ['a', 'INSERT INTO rl VALUES (70,1,2)'], ['a', 'UPDATE rl SET v=9 WHERE id=70'], ['a', 'SELECT * FROM rl WHERE id=70'], ['a', 'COMMIT']],
  'REPEATABLE READ: write what was read (the last wins)': [['a', RR], ['b', RR], ['a', 'BEGIN'], ['b', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'SELECT v FROM rl WHERE id=1'], ['a', 'UPDATE rl SET v=11 WHERE id=1'], ['b', 'UPDATE rl SET v=12 WHERE id=1'], ['?b'], ['a', 'COMMIT'], ['?b'], ['b', 'COMMIT'], ['a', 'SELECT v FROM rl WHERE id=1']],
  'READ COMMITTED: each read is of the present': [['a', RC], ['a', 'BEGIN'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'BEGIN'], ['b', 'UPDATE rl SET v=33 WHERE id=1'], ['a', 'SELECT v FROM rl WHERE id=1'], ['b', 'COMMIT'], ['a', 'SELECT v FROM rl WHERE id=1'], ['a', 'UPDATE rl SET v=v+1 WHERE id=1'], ['a', 'COMMIT'], ['a', 'SELECT v FROM rl WHERE id=1']],
  'READ COMMITTED: two add to the same row': [['a', RC], ['b', RC], ['a', 'BEGIN'], ['b', 'BEGIN'], ['a', 'UPDATE rl SET v=v+1 WHERE id=1'], ['b', 'UPDATE rl SET v=v+1 WHERE id=1'], ['?b'], ['a', 'COMMIT'], ['?b'], ['b', 'COMMIT'], ['a', 'SELECT v FROM rl WHERE id=1']],
};
const WAITS = { done: 'waits' };
const sleep = (ms) => new Promise((f) => setTimeout(f, ms));

module.exports = {
  name: 'locks', about: 'row locks with four connections: who waits, who goes on, who loses', tables: ['rl'],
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
      for (const sql of ['DROP TABLE IF EXISTS rl', 'CREATE TABLE rl (id INT PRIMARY KEY, g INT, v INT, KEY (g))', 'INSERT INTO rl VALUES (1,1,10),(2,1,20),(3,2,30),(4,9,40)']) await conn.a.ask(sql);
      for (const [who, sql] of steps) {
        if (who[0] === '!') { conn[who[1]].close(); await sleep(patience); out.push({ done: 'cut' }); continue; }
        const name = who.replace('?', '');
        if (sql) { const mine = last[name] = { answer: null }; mine.work = conn[name].ask(sql).then((x) => { mine.answer = x; }); }
        await Promise.race([last[name].work, sleep(patience)]);
        out.push(last[name].answer || WAITS);
      }
    } finally { for (const c of Object.values(conn)) c.close(); await sleep(patience / 2); }
    return out;
  }));
}
