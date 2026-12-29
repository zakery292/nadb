const { target, write } = require('../lib/after');
// Prepared statements kept over changes of what they read and write: each is
// executed again after every change and compared with the same one MySQL kept
// (which keeps the types its parameters got at the prepare: docs/10), and
// beside it with one prepared at that moment on both. The changes come over
// another connection: with --other also through another node, whose DDL the
// first one may not hold yet.
const base = '{db}.kp', other = '{db}.kq', spare = '{db}.kr';
const TYPES = ['INT', 'BIGINT', 'DECIMAL(8,2)', 'DOUBLE', 'VARCHAR(20)', 'VARCHAR(20) COLLATE utf8mb4_bin', 'CHAR(12) COLLATE utf8mb4_0900_as_cs'];
const VALUES = ['7', '007', '7.0', '7.5', '8', 'a', 'A', '', '2024-05-11', '0', 7, 8, 7.5, 0, null];
const IN = { n: ["'7'", "'8'", "'0'", 'NULL'], t: ["'7'", "'007'", "'7.0'", "'a'", "'A'", "''", 'NULL'] };

module.exports = {
  name: 'kept', about: 'prepared statements kept over ALTER, DROP and CREATE, RENAME and new views',
  tables: ['kp', 'kq', 'kr', 'kp_old'], names: true,
  async run({ tally, opt, random, open }) {
    const end = Date.now() + opt.seconds * 1000;
    for (let round = opt.at ? opt.at[0] : 0; opt.at ? round === opt.at[0] : Date.now() < end; round++) await one(round, { tally, opt, random, open });
    const c = await Promise.all([open('nadb'), open('mysql')]);
    await Promise.all(c.map(async (x) => { for (const v of ['kv3', 'kv2', 'kv1', 'ku']) await x.ask(`DROP VIEW IF EXISTS ${v}`); x.close(); }));
  },
};

async function one(round, { tally, opt, random, open }) {
  const r = random(opt.seed, 'kept', round);
  const c = [await open('nadb'), await open('mysql')], d = [await open(opt.other ? 'other' : 'nadb'), await open('mysql')];
  const named = (q) => q.replaceAll('{db}', opt.db);
  const both = (at, q, p) => Promise.all(at.map((x) => x.ask(named(q), p)));
  const type = () => r.pick(TYPES), rows = (t) => r.times(6, (n) => `(${n + 1}, ${r.pick(/CHAR/.test(t) ? IN.t : IN.n)}, ${r.below(3)})`).join(', ');
  const make = (name, t = type()) => [`CREATE TABLE ${name} (id INT PRIMARY KEY, v ${t}, g INT${r.pick(['', ', KEY (v)'])})`, `INSERT INTO ${name} VALUES ${rows(t)}`];
  const view = (n) => `CREATE OR REPLACE VIEW ${opt.db}.kv${n} AS ${n === 1 ? r.pick(['SELECT id, v, g FROM {db}.kp', 'SELECT id, v, g FROM {db}.kp WHERE g < 2', 'SELECT id, v, g FROM {db}.kq']) : `SELECT id, v, g FROM {db}.kv${n - 1}`}`;
  const union = 'CREATE OR REPLACE VIEW {db}.ku AS SELECT id, v, g FROM {db}.kp UNION ALL SELECT id, v, g FROM {db}.kq';
  // What is broken for one step: values given then count for nothing.
  let mend = [];
  const broken = (now, then) => { mend = then; return now; };
  const changes = [
    () => broken([`DROP TABLE ${base}`], make(base)),
    () => { const t = type(); return broken([`ALTER TABLE ${base} RENAME COLUMN v TO w`], [`ALTER TABLE ${base} RENAME COLUMN w TO v`, `ALTER TABLE ${base} MODIFY v ${t}`]); },
    () => [`ALTER TABLE ${base} MODIFY v ${type()}${r.pick(['', ' NULL'])}`],
    () => { const t = type(); return [`ALTER TABLE ${base} MODIFY v ${t}`, `UPDATE ${base} SET v = ${r.pick(IN.n)} WHERE id = ${1 + r.below(6)}`]; },
    () => [`DROP TABLE ${base}`, ...make(base)],
    () => ['DROP TABLE IF EXISTS {db}.kp_old', `RENAME TABLE ${base} TO {db}.kp_old`, ...make(base)],
    () => ['DROP TABLE IF EXISTS {db}.kp_old', `DROP TABLE IF EXISTS ${spare}`, ...make(spare), `RENAME TABLE ${base} TO {db}.kp_old, ${spare} TO ${base}`],
    () => [`DROP TABLE ${other}`, ...make(other)],
    () => [`ALTER TABLE ${other} MODIFY v ${type()}`],
    () => [view(1)], () => [view(2)], () => [union],
    () => [`ALTER TABLE ${base} ADD KEY kx (g)`, `ALTER TABLE ${base} DROP KEY kx`],
    () => [`DROP TABLE IF EXISTS ${spare}`, ...make(spare)], // of no statement here
    () => [`UPDATE ${base} SET g = ${r.below(3)} WHERE id = ${1 + r.below(6)}`],
  ];
  const from = () => r.pick(['kp', 'kp', 'kv1', 'kv2', 'kv3', 'ku']), cmp = () => r.pick(['=', '=', '<', '>=', '<>']);
  const kinds = [
    () => `SELECT id FROM ${from()} WHERE v ${cmp()} ? ORDER BY id`,
    () => `SELECT id FROM ${from()} WHERE v IN (?, '8') ORDER BY id`,
    () => `SELECT id FROM ${from()} WHERE g = 1 AND v = ? UNION SELECT id FROM kq WHERE v = 'a' ORDER BY id`,
    () => `SELECT id FROM kq WHERE id IN (SELECT id FROM ${from()} WHERE v ${cmp()} ?) ORDER BY id`,
    () => `SELECT id FROM (SELECT id, v FROM ${from()}) q WHERE v ${cmp()} ? ORDER BY id`,
    () => `SELECT a.id, b.id FROM ${from()} a JOIN kq b ON a.g = b.g WHERE a.v = ? ORDER BY a.id, b.id`,
    () => `INSERT INTO kw SELECT id, 1 FROM ${from()} WHERE v ${cmp()} ? ON DUPLICATE KEY UPDATE n = kw.n + 1`,
    () => `UPDATE kw SET n = n + 1 WHERE id IN (SELECT id FROM ${from()} WHERE v = ?)`,
    () => `UPDATE ${r.pick(['kp', 'kv1'])} SET g = g + 1 WHERE v ${cmp()} ?`,
    () => `DELETE FROM ${r.pick(['kp', 'kv1'])} WHERE v = ? AND g = 2`,
  ];
  const log = (q, a) => { if (opt.at) opt.log(`${q}${a ? `\n  -- nadb:  ${JSON.stringify(a[0]).slice(0, 200)}\n  -- mysql: ${JSON.stringify(a[1]).slice(0, 200)}` : ''}`); };
  try {
    for (const q of ['DROP TABLE IF EXISTS {db}.kp, {db}.kq, {db}.kr, {db}.kp_old, {db}.kw', ...make(base), ...make(other), 'CREATE TABLE {db}.kw (id INT PRIMARY KEY, n INT)', 'INSERT INTO {db}.kw VALUES (1, 0), (3, 0)', view(1), view(2), view(3), union]) { await both(d, q); log(q); }
    // (Strict, a write is refused or not by which rows the plan looks at.)
    await both(c, "SET sql_mode = ''");
    // (With it a number given for a text in a UNION is compared as a text, on
    // the table itself as a number: compat/receipts/number-through-a-union.md.)
    await c[1].ask("SET optimizer_switch = 'derived_condition_pushdown=off'");
    const kept = r.times(6, () => ({ sql: r.pick(kinds)(), said: [] }));
    let n = 0;
    for (let step = 0; step < 8; step++) {
      if (step) for (const q of mend.length ? mend.splice(0) : r.pick(changes)()) {
        const a = await both(d, q);
        log(q, a);
        // (Nothing after it could be compared.)
        let good = await tally.judge(q, a[0], a[1], `${round}.${n++}`, random(opt.seed, 'kept', round, n));
        if (write(q)) {
          const look = 'SELECT * FROM ' + target(q) + ' ORDER BY id';
          const [x, y] = await both(d, look);
          good = await tally.read(q + '; ' + look, look, x, y, `${round}.${n - 1}`, random(opt.seed, 'kept', round, n, 'rows')) && good;
        }
        if (!good) return;
      }
      const shape = opt.json ? (await d[1].ask(named('SHOW COLUMNS FROM {db}.kp'))).rows : [];
      const is = shape && shape[1] ? ` {kp.v ${shape[1][1]}}` : '';
      for (const [i, k] of kept.entries()) {
        const p = [r.pick(VALUES)];
        // (A comment makes it another statement: prepared now.)
        for (const sql of [k.sql, `${k.sql} -- ${round}.${step}.${i}`]) {
          const a = await both(c, sql, p), now = sql !== k.sql;
          log(`${now ? 'fresh' : 'kept '} ${k.sql} -- with ${JSON.stringify(p)}`, a);
          await tally.judge(`${now ? 'prepared now' : `kept over ${step} changes, given ${JSON.stringify(k.said)}`}${is}: ${k.sql} -- with ${JSON.stringify(p)}`, a[0], a[1], `${round}.${n++}`, random(opt.seed, 'kept', round, n));
          if (!/^SELECT/.test(k.sql)) {
            const told = `${k.sql} -- with ${JSON.stringify(p)}`;
            let same = true;
            for (const q of ['SELECT * FROM kw ORDER BY id', 'SELECT * FROM kp ORDER BY id']) {
              const t = await both(d, q.replace('FROM ', 'FROM {db}.'));
              if (!await tally.read(`${told}; ${q}`, q, t[0], t[1], `${round}.${n++}`, random(opt.seed, 'kept', round, n))) same = false;
            }
            if (!same) return;
          }
        }
        k.said.push(p[0]);
      }
    }
  } finally { [...c, ...d].forEach((x) => x.close()); }
}
