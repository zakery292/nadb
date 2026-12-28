// INSERT ... ON DUPLICATE KEY UPDATE: columns of the SELECT's tables, row
// aliases, subqueries; the table is read back after each.
module.exports = {
  name: 'upserts', about: 'ON DUPLICATE KEY UPDATE with columns of a SELECT, row aliases and subqueries', perRound: 6,
  tables: ['ut', 'us', 'ur'],
  setup(r) {
    const n = (m) => (r.below(8) ? r.below(m) : 'NULL'), T = [], S = [], R = [];
    for (let i = 1; i < 9; i++) T.push(`(${i},${10 * i},${n(20)},'${r.pick(['a', 'B', 'c'])}${i}')`);
    for (let i = 1; i < 7; i++) S.push(`(${i},${1 + r.below(12)},${n(20)},${n(9)},'${r.pick(['x', 'Y'])}')`);
    for (let i = 1; i < 13; i++) R.push(`(${i},${n(9)})`);
    return [
      'CREATE TABLE ut (id INT PRIMARY KEY, u INT, v INT, s VARCHAR(40), UNIQUE KEY (u))',
      'CREATE TABLE us (k INT PRIMARY KEY, id INT, v INT, z INT, c VARCHAR(9))',
      'CREATE TABLE ur (id INT PRIMARY KEY, y INT)',
      `INSERT INTO ut VALUES ${T}`, `INSERT INTO us VALUES ${S}`, `INSERT INTO ur VALUES ${R}`,
    ];
  },
  next(r) {
    const id = () => 1 + r.below(12);
    const sub = (q) => r.pick([`(SELECT y FROM ur WHERE ur.id=${q})`, `(SELECT COUNT(*) FROM ur WHERE y>${q})`, `EXISTS (SELECT 1 FROM ur WHERE ur.id=${q} AND y<5)`, `(SELECT MAX(y)+ut.id FROM ur WHERE ur.id<${q})`]);
    const of = (t) => r.pick([`v=${t}.z`, `v=z`, `v=ut.v+${t}.v`, `s=CONCAT(ut.s,${t}.c)`, `s=c, v=ut.v+1`, `v=VALUES(v)+z`, `v=v`, `v=${t}.v+1, s=ut.v`, `ut.v=IF(${t}.z>3,z,ut.v)`, `v=${sub(`${t}.id`)}`, `v=${sub('ut.id')}+z`, `v=nope`, `v=${t}.nope`, `u=ut.u, v=${t}.k`]);
    const order = (t) => ` ORDER BY ${t}k`;
    const sql = r.one(
      () => `INSERT INTO ut (id,v) SELECT id, v FROM us${order('')} ON DUPLICATE KEY UPDATE ${of('us')}`,
      () => `INSERT INTO ut (id,v) SELECT x.id, 5 FROM us x WHERE x.k<${id()}${order('x.')} ON DUPLICATE KEY UPDATE ${of('x')}`,
      () => `INSERT INTO ut (id,v) SELECT us.id, ur.y FROM us ${r.pick(['JOIN', 'LEFT JOIN'])} ur ON ur.id=us.z${order('us.')} ON DUPLICATE KEY UPDATE ${r.pick(['v=ur.y', 'v=y+z', 'v=ur.id', 'v=id', of('us')])}`,
      () => `INSERT INTO ut (id,v) SELECT d.id, d.m FROM (SELECT id, MIN(k) k, MAX(v) m, MAX(z) z FROM us GROUP BY id) d${order('d.')} ON DUPLICATE KEY UPDATE ${r.pick(['v=d.z', 'v=ut.v+m', 'v=z+m'])}`,
      () => `INSERT INTO ut (id,v) SELECT id, COUNT(*) FROM us GROUP BY id ORDER BY id ON DUPLICATE KEY UPDATE ${r.pick(['v=VALUES(v)', 'v=ut.v+1', 'v=us.v'])}`,
      () => `INSERT INTO ut (id,v) SELECT x.id+${r.below(3)}, x.v FROM ut x${r.pick(['', ` WHERE x.id<${id()}`])} ORDER BY x.id ON DUPLICATE KEY UPDATE v=${r.pick(['x.v', 'x.id', 'ut.v+x.id', 'v', 'VALUES(v)'])}`,
      () => `INSERT INTO ut (id,v) VALUES (${id()},${id()}),(${id()},3) AS new ON DUPLICATE KEY UPDATE ${r.pick(['v=new.v', 'v=ut.v+new.v', 'v=v', 'v=new.u', 'ut.v=new.id', `v=${sub('new.id')}`, `v=${sub('new.v')}, s='n'`])}`,
      () => `INSERT INTO ut (id,v) VALUES (${id()},${id()}),(${id()},3) AS new(a,b) ON DUPLICATE KEY UPDATE ${r.pick(['v=b', 'v=v+a', 'v=new.b', 'v=new.v', `v=${sub('a')}`, `v=${sub('new.b')}+v`])}`,
      () => `INSERT INTO ut (id,u,v) VALUES (${id()},${10 * id()},${sub(String(id()))}) ON DUPLICATE KEY UPDATE ${r.pick(['v=ut.v+1', 'v=VALUES(v)', `v=${sub('ut.id')}`, 'u=u+1'])}`,
    );
    return { sql, after: ['SELECT * FROM ut ORDER BY id'] };
  },
};
