const { write } = require('../lib/after');
// What a transaction's SELECTs see while others write, at the levels READ
// COMMITTED and REPEATABLE READ: three connections, one statement at a time.
//
// Nobody writes a row that another open transaction wrote, and ids and values
// of the unique key are never used twice, so nothing has to wait: that is the
// part `locks`. (At SERIALIZABLE a plain SELECT of MySQL locks what it reads,
// nadb's is checked at COMMIT; at READ UNCOMMITTED MySQL shows what is not
// committed, nadb never does.)
const LEVELS = ['READ COMMITTED', 'REPEATABLE READ'];

function scenario(r) {
  const steps = [], open = {}, owner = {}, gone = {}; // owner: row -> connection, gone: what a connection deleted
  let fresh = 100, held = null; // held: who took inserts back; MySQL keeps their gaps locked
  let rows = [1, 2, 3, 4, 5, 6, 7, 8];
  const add = (who, sql) => steps.push([who, sql]);
  const read = () => r.pick([
    'SELECT * FROM iso ORDER BY id', 'SELECT COUNT(*) FROM iso', `SELECT id, v FROM iso WHERE g=${r.below(4)} ORDER BY id`,
    `SELECT COUNT(*) FROM iso WHERE g=${r.below(4)}`, `SELECT id, g FROM iso WHERE g>${r.below(4)} ORDER BY g, id`, `SELECT g, COUNT(*), SUM(v) FROM iso GROUP BY g ORDER BY g`,
    `SELECT v FROM iso WHERE id=${r.pick(rows)}`, `SELECT id, u FROM iso WHERE u>${r.below(9)} ORDER BY u`, `SELECT id FROM iso WHERE u=${r.pick([...rows, fresh])}`,
    'SELECT MAX(u), MIN(g) FROM iso', 'SELECT g FROM iso ORDER BY g LIMIT 3', `SELECT a.id, b.id FROM iso a JOIN iso b ON b.g=a.g AND b.id>a.id ORDER BY 1, 2`,
    `SELECT id FROM iso WHERE id IN (SELECT id FROM iso WHERE g=${r.below(4)}) ORDER BY id`, `SELECT g FROM iso WHERE g IN (0,2) ORDER BY g DESC`,
  ]);
  const end = (who, sql) => {
    add(who, sql);
    for (const id of Object.keys(owner)) if (owner[id] === who) delete owner[id];
    if (sql === 'ROLLBACK') rows = [...rows.filter((id) => !(open[who].made.includes(id))), ...gone[who]];
    delete open[who];
    if (held === who) held = null;
  };
  for (let i = 0; i < 26; i++) {
    const who = r.pick(['a', 'a', 'b', 'c']), t = open[who];
    if (!t && who !== 'c' && r.below(3)) {
      add(who, `SET ${r.pick(['', 'SESSION '])}TRANSACTION ISOLATION LEVEL ${r.pick(LEVELS)}`);
      add(who, r.pick(['BEGIN', 'START TRANSACTION', 'START TRANSACTION WITH CONSISTENT SNAPSHOT']));
      open[who] = { made: [], save: null }; gone[who] = [];
      continue;
    }
    if (r.below(2)) { add(who, read()); continue; }
    if (t && !r.below(6)) { end(who, r.pick(['COMMIT', 'COMMIT', 'ROLLBACK'])); continue; }
    if (t && !r.below(5)) {
      // (Rows of the part taken back stay this one's until the end.)
      if (t.save && r.below(2)) {
        if (held && held !== who) continue;
        add(who, 'ROLLBACK TO s'); held = who;
        rows = [...rows.filter((id) => !t.made.slice(t.save[0]).includes(id)), ...gone[who].slice(t.save[1])];
        t.made.length = t.save[0]; gone[who].length = t.save[1];
      } else { add(who, 'SAVEPOINT s'); t.save = [t.made.length, gone[who].length]; }
      continue;
    }
    const free = rows.filter((id) => !owner[id] || owner[id] === who);
    const quiet = held && held !== who;
    if (quiet && !free.length) continue;
    if (!quiet && (!free.length || !r.below(4))) {
      const id = ++fresh;
      add(who, `INSERT INTO iso VALUES (${id},${r.below(4)},${id},${r.below(50)})`);
      rows.push(id);
      if (t) { owner[id] = who; t.made.push(id); }
      continue;
    }
    const id = r.pick(free);
    if (t) owner[id] = who;
    if (!r.below(5)) {
      add(who, `DELETE FROM iso WHERE id=${id}`);
      rows = rows.filter((x) => x !== id);
      if (t) gone[who].push(id);
    } else add(who, `UPDATE iso SET ${quiet ? 'v=v+1' : r.pick([`g=${r.below(4)}`, 'g=g+1', 'v=v+1', `u=${++fresh}`, `g=${r.below(4)}, u=${++fresh}`])} WHERE id=${id}`);
  }
  for (const who of ['a', 'b']) { if (open[who]) { add(who, read()); end(who, 'COMMIT'); } }
  add('c', 'SELECT * FROM iso ORDER BY id');
  add('c', 'SELECT g, id FROM iso WHERE g>=0 ORDER BY g, id');
  return steps;
}

module.exports = {
  name: 'isolation', about: 'what a transaction sees while others write, at READ COMMITTED and REPEATABLE READ', tables: ['iso'],
  async run({ tally, opt, random, open }) {
    const end = Date.now() + opt.seconds * 1000;
    const conns = {};
    for (const at of ['nadb', 'mysql']) for (const who of ['a', 'b', 'c']) conns[at + who] = await open(at);
    const both = (who, sql) => Promise.all([conns['nadb' + who].ask(sql), conns['mysql' + who].ask(sql)]);
    try {
      for (let round = opt.at ? opt.at[0] : 0; opt.at ? round === opt.at[0] : Date.now() < end; round++) {
        for (const who of ['a', 'b', 'c']) for (const sql of ['ROLLBACK', "SET SESSION transaction_isolation='REPEATABLE-READ'"]) await both(who, sql);
        for (const sql of ['DROP TABLE IF EXISTS iso', 'CREATE TABLE iso (id INT PRIMARY KEY, g INT, u INT, v INT, KEY (g), UNIQUE KEY (u))',
          'INSERT INTO iso VALUES (1,0,1,10),(2,1,2,20),(3,1,3,30),(4,2,4,40),(5,2,5,50),(6,2,6,60),(7,3,7,70),(8,0,8,80)']) await both('c', sql);
        const steps = scenario(random(opt.seed, 'isolation', round)), told = [];
        for (const [i, [who, sql]] of steps.entries()) {
          const [a, b] = await both(who, sql);
          told.push(`${who}: ${sql}`);
          if (opt.at) opt.log(`${who} ${sql}\n  -- nadb:  ${JSON.stringify(a.rows || a.done || a.message)}\n  -- mysql: ${JSON.stringify(b.rows || b.done || b.message)}`);
          let good = await tally.judge(told.join('; '), a, b, `${round}.${i}`, random(opt.seed, 'isolation', round, i, 'plant'));
          if (write(sql)) {
            const look = 'SELECT * FROM iso ORDER BY id', [x, y] = await both(who, look);
            good = await tally.read(told.join('; ') + '; ' + look, look, x, y, `${round}.${i}`, random(opt.seed, 'isolation', round, i, 'rows')) && good;
          }
          if (!good) break;
        }
      }
    } finally { for (const c of Object.values(conns)) c.close(); }
  },
};
