const { write } = require('../lib/after');
// Between the prepare of a statement and its run a table changes, always:
// another one, its own, or its own away and back. MySQL types the parameters
// again only for the statement's own tables, and then a value that does not
// fit the old type goes in as it is sent. Each statement is new on both, by the
// protocol and as PREPARE and EXECUTE; the changes come over another
// connection, with --other also through another node.
const MAKE = 'CREATE TABLE {db}.bt (id INT PRIMARY KEY, g INT, o VARCHAR(60), d DATE, t DATETIME, i INT, f DOUBLE, s VARCHAR(20), h TIME)';
const FILL = `INSERT INTO {db}.bt VALUES (1, 1, NULL, '2024-05-05', '2024-05-05 10:11:12', 7, 7.25, '007', '01:02:03'), (2, 2, NULL, '2024-05-07', '2024-05-07 10:11:12', 8, 0.5, 'b', '05:00:00'), (3, 1, NULL, NULL, NULL, NULL, NULL, NULL, NULL)`;
const TEXTS = ['ALTER TABLE {db}.bt MODIFY d VARCHAR(20), MODIFY t VARCHAR(30), MODIFY h VARCHAR(20)', "INSERT INTO {db}.bt (id, g, d, t, h) VALUES (4, 1, '2024-5-5', '2024-5-5 10:11:12', '1:2:3')"];
const CHANGES = {
  'nothing': [], 'another table made': ['CREATE TABLE {db}.bu (id INT)', 'DROP TABLE {db}.bu'], 'another table altered': ['ALTER TABLE {db}.bv ADD COLUMN x INT', 'ALTER TABLE {db}.bv DROP COLUMN x'],
  'a view made': ['CREATE OR REPLACE VIEW {db}.bw AS SELECT id FROM {db}.bv'], 'its table given a key': ['ALTER TABLE {db}.bt ADD KEY kg (g)'], 'its table given a column': ['ALTER TABLE {db}.bt ADD COLUMN z INT'],
  'its table renamed away and back': ['RENAME TABLE {db}.bt TO {db}.bx', 'RENAME TABLE {db}.bx TO {db}.bt'], 'its table made again': ['DROP TABLE {db}.bt', MAKE, FILL],
};
// (Only for comparisons.)
const TYPES = {
  'its dates made texts': TEXTS, 'its dates made texts and back': [...TEXTS, 'ALTER TABLE {db}.bt MODIFY d DATE, MODIFY t DATETIME, MODIFY h TIME'],
  'its DATE made a DATETIME, its DATETIME a DATE': ['ALTER TABLE {db}.bt MODIFY d DATETIME, MODIFY t DATE'], 'its numbers made texts': ['ALTER TABLE {db}.bt MODIFY i VARCHAR(20), MODIFY f VARCHAR(20)'],
};
const VALUES = [6, 20240506, 1.5, '6', '2024-5-6', '2024-05-06', '20240506', '2024-05-06 01:02:03', '2024-5-6 1:2:3', 'b-7', '', '7x', null];
// (What can be read as the type of the column.)
const DATES = [20240506, '2024-5-6', '2024-05-05', '20240505', '2024-05-05 10:11:12', '2024-5-7 10:11:12', '2024-5-5 0:00', null], NUMBERS = [7, '7', '007', '7.0', 8, 0.5, null];
const FIT = { d: DATES, t: DATES, h: ['1:2:3', '01:02:03', '10203', '5:00', null], i: NUMBERS, f: NUMBERS };
const literal = (v) => (v === null ? 'NULL' : typeof v === 'number' ? String(v) : `'${v}'`);

module.exports = {
  name: 'between', about: 'a table changes between the prepare of a statement and its run', tables: ['bt', 'bu', 'bv', 'bx'], names: true,
  async run({ tally, opt, random, open }) {
    const c = [await open('nadb'), await open('mysql')], d = [await open(opt.other ? 'other' : 'nadb'), await open('mysql')];
    const both = (at, q, p) => Promise.all(at.map((x) => x.ask(q.replaceAll('{db}', opt.db), p)));
    for (const q of ['DROP TABLE IF EXISTS {db}.bu, {db}.bv, {db}.bx', 'CREATE TABLE {db}.bv (id INT)']) await both(d, q);
    const end = Date.now() + opt.seconds * 1000;
    for (let n = opt.at ? opt.at[0] : 0; opt.at ? n === opt.at[0] : Date.now() < end; n++) {
      const r = random(opt.seed, 'between', n), col = r.pick(['d', 'd', 't', 'i', 'f', 's']), v = r.pick(VALUES);
      const e = r.pick([`COALESCE(${col}, ?)`, `IF(g = 1, ?, ${col})`, `CASE WHEN g = 1 THEN ? ELSE ${col} END`, `LEAST(${col}, ?)`, `CONCAT(COALESCE(${col}, ?), '|')`, `${col} = ?`, `${col} < ?`]);
      const like = r.pick(["LIKE '%05-06%'", "LIKE '2024%'", "LIKE '6%'", "LIKE '%-7%'"]);
      let sql = r.one(() => `SELECT id, ${e} x FROM bt ORDER BY id`, () => `UPDATE bt SET o = ${e}`, () => `DELETE FROM bt WHERE ${e} ${like}`, () => `INSERT INTO bt (id, o) SELECT id + 10, ${e} FROM bt`);
      let vals = [v], what = r.pick(Object.keys(CHANGES)), strict = false;
      const named = r.below(2) === 1;
      if (r.below(2)) {
        const y = r.pick(Object.keys(FIT)), all = { ...CHANGES, ...TYPES };
        const where = `${y} ${r.pick(['= ?', '<> ?', '< ?', '<= ?', '> ?', '>= ?', '<=> ?', 'IN (?)', 'NOT IN (?)', 'BETWEEN ? AND ?', 'NOT BETWEEN ? AND ?', 'IN (?, ?)', 'NOT IN (?, ?)'])}`, w = r.below(4) === 0 ? `NOT (${where})` : where;
        sql = r.pick([`SELECT id FROM bt WHERE ${w} ORDER BY id`, `DELETE FROM bt WHERE ${w}`, `UPDATE bt SET o = 'x' WHERE ${w}`]);
        [vals, what, strict] = [where.split('?').slice(1).map(() => r.pick(FIT[y])), r.pick([...Object.keys(TYPES), ...Object.keys(all)]), r.below(2) === 1];
      }
      const change = async q => {
        const [a, b] = await both(d, q);
        if (!write(q)) return;
        await tally.judge(q, a, b, `${n}.2`, random(opt.seed, 'between', n, 2));
        const look = 'SELECT * FROM {db}.bt ORDER BY id', [x, y] = await both(d, look);
        await tally.read(q + '; ' + look, look, x, y, `${n}.3`, random(opt.seed, 'between', n, 3));
      };
      for (const q of ['DROP TABLE IF EXISTS {db}.bt', MAKE, FILL]) await change(q);
      await both(c, `SET sql_mode = '${strict ? 'STRICT_TRANS_TABLES' : ''}'`);
      const at = c.map((x) => x.conn);
      const of = named ? await both(c, `PREPARE p FROM ${JSON.stringify(sql)}`) : await Promise.all(at.map((x) => x.prepare(sql).catch((e) => ({ error: e.errno, message: e.message }))));
      const refused = of.map((s) => (s.error ? s : null)), about0 = `${named ? 'PREPARE' : 'prepare'}: ${sql}`;
      if (refused.some((x) => x)) {
        const [x, y] = refused.map((x) => x || { done: 'prepared' });
        if (opt.at) opt.log(`${about0}\n  -- nadb:  ${JSON.stringify(x)}\n  -- mysql: ${JSON.stringify(y)}`);
        await tally.judge(about0, x, y, `${n}.0`, random(opt.seed, 'between', n, 0));
        continue;
      }
      for (const q of CHANGES[what] || TYPES[what]) await change(q);
      if (named) await both(c, `SET ${vals.map((x, i) => `@v${i} = ${literal(x)}`)}`);
      const a = named ? await both(c, `EXECUTE p USING ${vals.map((_, i) => `@v${i}`)}`) : await Promise.all(c.map((x, i) => x.run(of[i], vals)));
      const about = `${what} between ${named ? 'PREPARE and EXECUTE' : 'prepare and execute'}: ${sql} -- with ${vals.map((x) => JSON.stringify(x)).join(' and ')}${strict ? ', strict' : ''}`;
      if (opt.at) opt.log(`${about}\n  -- nadb:  ${JSON.stringify(a[0])}\n  -- mysql: ${JSON.stringify(a[1])}`);
      await tally.judge(about, a[0], a[1], `${n}.0`, random(opt.seed, 'between', n, 0));
      if (!/^SELECT/.test(sql)) {
        const t = await both(d, 'SELECT * FROM {db}.bt ORDER BY id');
        await tally.read(`${about}; SELECT * FROM bt ORDER BY id`, 'SELECT * FROM bt ORDER BY id', t[0], t[1], `${n}.1`, random(opt.seed, 'between', n, 1));
      }
      if (!named) await Promise.all(of.map((s) => s.close()));
    }
    await both(d, 'DROP VIEW IF EXISTS {db}.bw');
    [...c, ...d].forEach((x) => x.close());
  },
};
