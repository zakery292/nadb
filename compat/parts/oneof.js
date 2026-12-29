// One of several values of different kinds (IFNULL, COALESCE, IF, CASE,
// NULLIF, LEAST, GREATEST): the type of the whole decides how it is compared,
// sorted, grouped and joined, not the value a row happens to give. Every pair
// of kinds, in every place, plain and prepared; what a DELETE and an UPDATE
// take by it as well.
const ORIGINAL = {
  t: { type: 'VARCHAR(20)', rows: ["'x'", "'0'", 'NULL', "'7'", "'abc'", "'10'"], lit: ["'x'", "'0'", "'7.0'", "''"] },
  i: { type: 'INT', rows: ['7', '0', '10', 'NULL', '-3', '0'], lit: ['0', '7', '-3'] },
  u: { type: 'BIGINT UNSIGNED', rows: ['0', '18446744073709551615', '7', '10', 'NULL', '9'], lit: ['18446744073709551615'] },
  n: { type: 'DECIMAL(8,2)', rows: ['0', '7.00', '9.50', 'NULL', '-3.25', '10'], lit: ['7.00', '0.50'] },
  f: { type: 'DOUBLE', rows: ['0', '7', '0.5', '1e20', 'NULL', '-3.25'], lit: ['7e0', '5e-1'] },
  d: { type: 'DATE', rows: ["'2024-05-06'", 'NULL', "'2020-01-01'", "'2024-05-06'", "'1999-12-31'", "'2024-05-07'"], lit: ["DATE'2024-05-06'"] },
  m: { type: 'DATETIME', rows: ["'2024-05-06 00:00:00'", "'2024-05-06 10:11:12'", 'NULL', "'2020-01-01 00:00:00'", "'1999-12-31 23:59:59'", "'2024-05-07 01:02:03'"], lit: ["TIMESTAMP'2024-05-06 00:00:00'"] },
  h: { type: 'TIME', rows: ["'00:00:00'", "'10:11:12'", "'-01:00:00'", 'NULL', "'100:00:00'", "'00:00:07'"], lit: ["TIME'10:11:12'"] },
  j: { type: 'JSON', rows: ["'0'", "'\"x\"'", "'[1]'", "'7'", 'NULL', "'\"7\"'"], lit: ["CAST('7' AS JSON)"] },
  b: { type: 'BIT(8)', rows: ['0', '55', '7', '120', '10', 'NULL'], lit: ["b'110111'"] },
  e: { type: "ENUM('x','0','abc')", rows: ["'0'", "'x'", "'abc'", 'NULL', "'0'", "'x'"], lit: [] },
  y: { type: 'YEAR', rows: ['2024', '2020', 'NULL', '1999', '0', '2007'], lit: [] },
};
const KINDS = {
  ...ORIGINAL,
  s: { type: "SET('x','0','abc')", rows: ["'0'", "'x'", "'abc'", 'NULL', "'x,abc'", "''"] },
  v: { ...ORIGINAL.t, type: 'VARBINARY(20)' },
  r: { ...ORIGINAL.f, type: 'FLOAT' },
  z: { ...ORIGINAL.m, type: 'TIMESTAMP NULL' },
  a: { ...ORIGINAL.t, type: 'CHAR(20)' },
};
const NESTED = process.env.ONEOF === 'nested';
// Without ONEOF=all only what is repaired: LEAST, GREATEST, NULLIF, BETWEEN,
// JSON, BIT, TIME and YEAR still differ often (docs/10).
const ALL = process.env.ONEOF === 'all';
const NAMES = NESTED ? Object.keys(KINDS) : (process.env.ONEOF_KINDS || (ALL ? Object.keys(ORIGINAL).join('') : 'tiunfdme')).split('');
const FORMS = {
  plain: (a) => a,
  ifnull: (a, b) => `IFNULL(${a}, ${b})`, coalesce: (a, b, c) => `COALESCE(${a}, ${b}, ${c})`, if: (a, b) => `IF(g = 1, ${a}, ${b})`, case: (a, b) => `CASE g WHEN 1 THEN ${a} WHEN 2 THEN ${b} END`,
  when: (a, b, c) => `CASE WHEN g = 1 THEN ${a} WHEN id > 4 THEN ${c} ELSE ${b} END`, nullif: (a, b) => `NULLIF(${a}, ${b})`, least: (a, b) => `LEAST(${a}, ${b})`, greatest: (a, b) => `GREATEST(${a}, ${b})`,
};
FORMS.concat = (a, b) => `CONCAT(${a}, ${b})`;
// Sweep ordered pairs, functions, positions and negation before repeating.
// Only the neighbours, operation, parameters and SQL mode vary by seed.
const nestedForms = ['greatest', 'least', 'coalesce', 'if', 'case', 'concat'];
const nestedKinds = Object.keys(KINDS);
// Every temporal/JSON literal combination in the small range regression.
const day = "DATE'2020-01-01'", array = "CAST('[1]' AS JSON)";
const literals = [];
for (const f of ['GREATEST', 'LEAST']) {
  for (const [a, b] of [[day, array], [day, "'abc'"], ["TIME'10:11:12'", array], ['9.5', array], [day, '9.5'], [day, "CAST('7' AS JSON)"]]) {
    for (const bounds of ["9.5 AND 'abc'", "0 AND 'abc'", "'2020-01-01' AND '2024-01-01'", day + " AND 'abc'", '9.5 AND 3', "'' AND 7"]) {
      for (const neg of ['', 'NOT ']) literals.push(`${f}(${a},${b}) ${neg}BETWEEN ${bounds}`);
    }
  }
}
function nested(r, n) {
  const i = n - 2 * 6 * nestedForms.length * nestedKinds.length ** 2;
  if (literals[i]) return { sql: `SELECT (${literals[i]}) AS hit`, literal: true };
  const take = (size) => { const i = n % size; n = Math.floor(n / size); return i; };
  const slot = take(6), form = nestedForms[take(nestedForms.length)];
  const a = nestedKinds[take(nestedKinds.length)], b = nestedKinds[take(nestedKinds.length)];
  const neg = take(2) ? 'NOT ' : '';
  const column = () => 'oo.' + r.pick(nestedKinds);
  const x = () => r.chance(0.65) ? column() : r.pick(["'abc'", "'0'", "'2020-01-01'", '9.5', '0', '7', 'NULL']);
  const args = [x(), x(), x()];
  args[slot % 3] = FORMS[form]('oo.' + a, 'oo.' + b, column());
  const [v, lo, hi] = args;
  const where = slot < 3 ? `${v} ${neg}BETWEEN ${lo} AND ${hi}` : `${v} ${neg}IN (${lo}, ${hi})`;
  const info = { form, place: ['value', 'lower', 'upper', 'needle', 'first', 'last'][slot], pair: a + ' ' + b, neg };
  const k = r.below(6);
  if (k > 1) return { ...info, sql: `SELECT id FROM oo WHERE ${where} ORDER BY id` };
  return { ...info, write: true, sql: k ? `DELETE FROM oo WHERE ${where}` : `UPDATE oo SET o = o + 1 WHERE ${where}` };
}
const PLACES = {
  compare: (r, e, x) => ({ where: `${e} ${r.pick(['=', '<>', '<', '<=', '>', '>=', '<=>'])} ${x()}` }), in: (r, e, x) => ({ where: `${e} ${r.pick(['', 'NOT '])}IN (${x()}, ${x()})` }),
  between: (r, e, x) => ({ where: `${e} ${r.pick(['', 'NOT '])}BETWEEN ${x()} AND ${x()}` }), like: (r, e) => ({ where: `${e} ${r.pick(['', 'NOT '])}LIKE ${r.pick(["'%7%'", "'0'", "'%.%'", "'x%'", "'2024%'"])}` }),
  inside: (r, e, x) => ({ where: `${x()} IN (${e}, ${x()})` }), truth: (r, e) => ({ where: r.pick([e, `NOT ${e}`]) }),
  order: (r, e) => ({ sql: `SELECT id FROM oo ORDER BY ${e}${r.pick(['', ' DESC'])}, id` }), group: (r, e) => ({ sql: `SELECT COUNT(*), MIN(id) FROM oo GROUP BY ${e} ORDER BY 2` }),
  distinct: (r, e) => ({ sql: `SELECT COUNT(DISTINCT ${e}) FROM oo` }), union: (r, e, x, c) => ({ sql: `SELECT COUNT(*) FROM (SELECT ${e} v FROM oo UNION SELECT ${c()} FROM oo) z` }),
  join: (r, e, x, c) => ({ sql: `SELECT oo.id, op.id FROM oo JOIN op ON ${e} = op.${c()} ORDER BY 1, 2` }), minmax: (r, e) => ({ sql: `SELECT MIN(${e}), MAX(${e}) FROM oo` }),
  over: (r, e) => ({ sql: `SELECT id, DENSE_RANK() OVER (ORDER BY ${e}) k FROM oo ORDER BY id` }), when: (r, e, x) => ({ sql: `SELECT id, CASE ${e} WHEN ${x()} THEN 1 WHEN ${x()} THEN 2 ELSE 3 END k FROM oo ORDER BY id` }),
  outer: (r, e, x, c) => ({ sql: `SELECT id, (SELECT COUNT(*) FROM op WHERE op.${c()} = ${e}) k FROM oo ORDER BY id` }),
};
const mixed = (r, form, a, b) => {
  const one = (k) => (KINDS[k].lit.length && r.chance(0.25) ? r.pick(KINDS[k].lit) : `oo.${k}`);
  return FORMS[form](one(a), one(b), one(r.pick([a, b])));
};
const formsOf = Object.keys(FORMS).filter((f) => f !== 'concat' && (ALL || !['nullif', 'least', 'greatest', 'plain'].includes(f))), placesOf = Object.keys(PLACES).filter((p) => ALL || p !== 'between');
function next(r) {
  const a = r.pick(NAMES), b = r.pick(NAMES), form = r.pick(formsOf), place = r.pick(placesOf);
  const e = mixed(r, form, a, b);
  // (Beside a text most of the time: there it went wrong.)
  const value = (k) => (KINDS[k].lit.length && r.chance(0.6) ? r.pick(KINDS[k].lit) : `oo.${k}`);
  const x = () => (r.chance(0.5) ? value('t') : r.chance(0.2) ? mixed(r, r.pick(formsOf), r.pick(NAMES), r.pick(NAMES)) : value(r.pick(NAMES)));
  const made = PLACES[place](r, e, x, () => (r.chance(0.5) ? 't' : r.pick(NAMES)));
  const tell = { form, place, pair: a < b ? `${a} ${b}` : `${b} ${a}` };
  if (made.sql) return { ...tell, sql: made.sql };
  const w = made.where, k = r.below(6);
  if (k > 1) return { ...tell, sql: `SELECT id FROM oo WHERE ${w} ORDER BY id` };
  return { ...tell, write: true, sql: k ? `DELETE FROM oo WHERE ${w}` : `UPDATE oo SET o = o + 1 WHERE ${w}` };
}
// The texts and whole numbers of a statement as parameters.
function marked(sql) {
  const params = [];
  const text = sql.replace(/(\bDATE|TIMESTAMP|TIME|b|LIKE |CAST\()?'([^']*)'|(?<=, |= |> |< |\()\b(0|7)\b(?=[,) ]|$)/g, (all, before, t, n) => {
    if (before || (t === undefined && n === undefined)) return all;
    params.push(t === undefined ? +n : t);
    return '?';
  });
  return params.length ? { sql: text, params } : null;
}
const row = (n) => `(${n + 1}, ${1 + n % 2}, 0, ${NAMES.map((k) => KINDS[k].rows[n]).join(', ')})`;
const make = (t) => `CREATE TABLE ${t} (id INT PRIMARY KEY, g INT, o INT, ${NAMES.map((k) => `${k} ${KINDS[k].type}`).join(', ')})`;

module.exports = {
  name: 'oneof', about: 'one of several values of different kinds: compared, sorted, grouped and joined by the type of the whole', tables: ['oo', 'op'], next, nested,
  async run({ tally, opt, random, open }) {
    const c = [await open('nadb'), await open('mysql')], both = (q, p) => Promise.all(c.map((x) => x.ask(q, p)));
    const need = async sql => {
      for (const r of await both(sql)) if (r.error) throw new Error(sql + ': ' + r.error);
    };
    // A connection's collation can decide which branch is converted.
    // Keep the default run reproducible and support an explicit replay.
    const collation = process.env.ONEOF_COLLATION ?? (NESTED ? 'utf8mb4_0900_ai_ci' : null);
    if (collation !== null) {
      if (!['utf8mb4_general_ci', 'utf8mb4_0900_ai_ci'].includes(collation)) throw new Error('bad ONEOF_COLLATION');
      await need('SET NAMES utf8mb4 COLLATE ' + collation);
    }
    for (const q of ['DROP TABLE IF EXISTS oo, op', make('oo'), make('op')]) await need(q);
    for (const t of ['oo', 'op']) await need(`INSERT INTO ${t} VALUES ${[0, 1, 2, 3, 4, 5].map(row).join(', ')}`);
    // A release comparison must run the same rounds at either speed.
    const rounds = process.env.ONEOF_ROUNDS === undefined ? null : Number(process.env.ONEOF_ROUNDS);
    if (rounds !== null && (!Number.isSafeInteger(rounds) || rounds < 1)) throw new Error('bad ONEOF_ROUNDS');
    const end = Date.now() + opt.seconds * 1000;
    let was = null;
    for (let n = opt.at ? opt.at[0] : 0; opt.at ? n === opt.at[0] : rounds === null ? Date.now() < end : n < rounds; n++) {
      const r = random(opt.seed, 'oneof', n), q = NESTED ? nested(r, n) : next(r), p = !q.literal && r.chance(0.3) && marked(q.sql), mode = q.literal ? '' : r.pick(['STRICT_TRANS_TABLES', '']);
      if (mode !== was) await need(`SET sql_mode = '${was = mode}'`);
      if (q.write) await need('BEGIN');
      const asked = p || q, look = q.write ? ['SELECT * FROM oo ORDER BY id'] : [];
      let earlier = false;
      for (const [i, one] of [asked, ...look.map((sql) => ({ sql }))].entries()) {
        const [a, b] = await both(one.sql, one.params), about = `${mode ? 'strict' : 'lax'}: ${asked.sql}${p ? `   -- with ${JSON.stringify(p.params)}` : ''}${i ? `; ${one.sql}` : ''}`;
        if (opt.at) opt.log(`${about}\n  -- nadb:  ${JSON.stringify(a)}\n  -- mysql: ${JSON.stringify(b)}`);
        opt.each?.(q, about, a, b);
        const good = await tally.judge(about, a, b, `${n}.${i}`, random(opt.seed, 'oneof', n, i), undefined, i && one.sql);
        if (i && !good) tally.after?.push({ where: `${n}.${i}`, sql: about, earlier });
        earlier = !good;
      }
      if (q.write) await need('ROLLBACK');
    }
    c.forEach((x) => x.close());
  },
};
