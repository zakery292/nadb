// Rows compared, ANY and ALL, LIKE ... ESCAPE, USING and NATURAL joins,
// LATERAL. Few values and many NULLs: the empty set and NULL have rules of
// their own in each. (No text has another sign where one has a sign: nadb sorts
// signs by their code, MySQL by its collation.)
const VALUES = ['NULL', '0', '1', '2', '3'], TEXTS = ['NULL', "'a'", "'B'", "'b'", "'ab%'", "'a_b'", "'%a'"];
const OPS = ['=', '<>', '<', '<=', '>', '>=', '<=>'];
module.exports = {
  name: 'syntax', about: 'rows, ANY and ALL, ESCAPE, USING, NATURAL, LATERAL', perRound: 300,
  tables: ['sxa', 'sxb', 'sxc'],
  setup: (r) => [
    'CREATE TABLE sxa (id INT PRIMARY KEY, x INT, y INT, s VARCHAR(10), KEY kx (x))',
    'CREATE TABLE sxb (id INT PRIMARY KEY, x INT, z INT, s VARCHAR(10), KEY kxz (x, z))',
    'CREATE TABLE sxc (id INT PRIMARY KEY, y INT, z INT)',
    ...['sxa', 'sxb'].map((t) => `INSERT INTO ${t} VALUES ${r.times(7, (n) => `(${n + 1},${r.pick(VALUES)},${r.pick(VALUES)},${r.pick(TEXTS)})`)}`),
    `INSERT INTO sxc VALUES ${r.times(5, (n) => `(${n + 2},${r.pick(VALUES)},${r.pick(VALUES)})`)}`,
  ],
  next(r) {
    const op = () => r.pick(OPS), some = () => r.pick(['ANY', 'ALL', 'SOME']);
    const where = () => r.pick(['', '', ' WHERE q.id < 3', ' WHERE q.id > 9', ' WHERE q.id = a.id', ' WHERE q.x = a.y', ' WHERE q.x IS NOT NULL']);
    const row = (t) => r.pick([`(${t}.x, ${t}.y)`, `(${t}.id, ${t}.x)`, `ROW(${t}.y, ${r.below(3)})`, `(${r.pick(VALUES)}, ${t}.x)`]);
    const pair = () => `(${r.pick(VALUES)}, ${r.pick(VALUES)})`;
    const cols = () => r.pick(['q.x, q.z', 'q.id, q.x', 'q.z, 1']);
    const test = () => r.one(
      () => `${row('a')} ${op()} ${pair()}`,
      () => `${row('a')} ${r.pick(['IN', 'NOT IN'])} (${r.times(1 + r.below(3), pair).join(', ')})`,
      () => `${row('a')} ${r.pick(['IN', 'NOT IN'])} (SELECT ${cols()} FROM sxb q${where()})`,
      () => `${row('a')} ${op()} (SELECT ${cols()} FROM sxb q WHERE q.id = ${r.pick(['a.id', '2', '9'])})`,
      () => `a.${r.pick(['x', 'y', 'id'])} ${r.pick(OPS.slice(0, 6))} ${some()} (SELECT q.${r.pick(['x', 'z'])} FROM sxb q${where()})`,
      () => `a.s ${r.pick(OPS.slice(0, 6))} ${some()} (SELECT q.s FROM sxb q${where()})`,
      () => `a.s ${r.pick(['LIKE', 'NOT LIKE'])} ${r.pick(["'%|%'", "'|_%'", "'%||%'", "'%b'", "'a%'", "'|%a'"])} ESCAPE '${r.pick(['|', '|', 'a', '%', '_'])}'`,
    );
    const kind = () => r.pick([' JOIN ', ' LEFT JOIN ', ' RIGHT JOIN ']), natural = () => r.pick([' NATURAL JOIN ', ' NATURAL LEFT JOIN ', ' NATURAL RIGHT JOIN ']);
    const all = (n) => ` ORDER BY ${Array.from({ length: n }, (_, i) => i + 1)}`;
    return r.one(
      () => `SELECT a.id, ${test()} t FROM sxa a ORDER BY a.id`,
      () => `SELECT a.id FROM sxa a WHERE ${test()} ORDER BY a.id`,
      () => `SELECT a.id FROM sxa a WHERE ${r.pick(['', 'NOT '])}(${test()}) ${r.pick(['AND', 'OR'])} ${test()} ORDER BY a.id`,
      () => { const u = r.pick(['id', 'x', 'id, x', 'x, s', 's']); return `SELECT * FROM sxa${kind()}sxb USING (${u})${all(4)}, 5, 6`; },
      () => { const j = natural(); return `SELECT * FROM sxa${j}sxb${all(5)}`; },
      () => `SELECT * FROM (SELECT id, x FROM sxa) a${natural()}(SELECT id, z FROM sxb) b${natural()}sxc${all(4)}`,
      () => `SELECT id, a.x, b.z FROM sxa a${kind()}sxb b USING (id) WHERE id ${r.pick(OPS)} ${r.below(6)} ORDER BY 1, 2, 3`,
      () => `SELECT a.id, l.* FROM sxa a${r.pick([' JOIN ', ' LEFT JOIN '])}LATERAL (SELECT q.id i, q.z FROM sxb q WHERE q.${r.pick(['x', 'z', 'id'])} ${r.pick(OPS)} a.${r.pick(['x', 'y', 'id'])} ORDER BY q.id${r.pick(['', ' LIMIT 1', ' DESC LIMIT 2'])}) l ON ${r.pick(['TRUE', 'l.z = a.x', 'l.i > 2'])}${all(3)}`,
      () => `SELECT a.id, l.n, l.m FROM sxa a, LATERAL (SELECT COUNT(*) n, ${r.pick(['MAX', 'MIN', 'SUM'])}(q.z) m FROM sxb q WHERE q.x ${r.pick(OPS)} a.y) l WHERE ${r.pick(['TRUE', 'l.n > 1', 'a.x = 1'])} ORDER BY 1`,
    );
  },
};
