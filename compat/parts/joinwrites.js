// UPDATE and DELETE over joins; the tables are read back after each.
const look = ['SELECT * FROM wa ORDER BY id', 'SELECT * FROM wb ORDER BY id', 'SELECT * FROM wc ORDER BY k1, k2'];
// Each order runs on the unmodified rows. Neither may leak into the
// actual comparison or the next generated statement.
const counted = 'UPDATE wa JOIN wb ON wb.id=wa.x SET wa.y=COALESCE(wb.v,-1), wb.v=wb.v+1';
async function joinOrders(mysql, sql) {
  if (sql !== counted) return [];
  const answers = [];
  for (const order of ['wa STRAIGHT_JOIN wb', 'wb STRAIGHT_JOIN wa']) {
    if (!(await mysql.ask('BEGIN')).done) throw Error('cannot BEGIN joined update probe');
    try {
      const answer = await mysql.ask(sql.replace('wa JOIN wb', order));
      if (!answer.done) throw Error('cannot measure ' + order + ': ' + answer.error);
      answers.push(answer);
    } finally {
      if (!(await mysql.ask('ROLLBACK')).done) throw Error('cannot ROLLBACK joined update probe');
    }
  }
  return answers;
}

module.exports = {
  counted, joinOrders,
  name: 'joinwrites', about: 'UPDATE and DELETE of joined tables, and the tables after it', perRound: 6,
  tables: ['wa', 'wb', 'wc'],
  setup(r) {
    const some = (n) => (r.below(8) ? r.below(n) : 'NULL'), used = new Set(), A = [], B = [], C = [];
    for (let i = 1; i < 13; i++) {
      let u = r.below(15);
      if (used.has(u)) u = 'NULL';
      used.add(u);
      A.push(`(${i},${some(9)},${some(9)},'${r.pick(['p', 'Q', 'r'])}${r.below(3)}')`);
      B.push(`(${i},${u},${some(20)},'${r.pick(['p', 'q', 'R'])}${r.below(3)}')`);
      C.push(`(${i % 4},${i},${r.below(6) ? 1 + r.below(12) : 'NULL'},${r.below(30)})`);
    }
    return [
      'CREATE TABLE wa (id INT PRIMARY KEY, x INT, y INT, s VARCHAR(20), KEY (x))',
      'CREATE TABLE wb (id INT PRIMARY KEY, aid INT, v INT, s VARCHAR(20), UNIQUE KEY (aid))',
      'CREATE TABLE wc (k1 INT, k2 INT, aid INT, w INT NOT NULL DEFAULT 7, PRIMARY KEY (k1,k2), FOREIGN KEY (aid) REFERENCES wa (id) ON DELETE SET NULL)',
      `INSERT INTO wa VALUES ${A}`, `INSERT INTO wb VALUES ${B}`, `INSERT INTO wc VALUES ${C}`,
    ];
  },
  next(r) {
    const j = r.pick(['JOIN', 'LEFT JOIN', 'INNER JOIN']);
    const where = () => r.pick(['', '', ` WHERE wa.id<${r.below(13)}`, ` WHERE wa.x=${r.below(9)}`, ' WHERE wa.x>wa.y', " WHERE wa.s LIKE 'p%'", ` WHERE wa.id IN (${r.below(12)},${r.below(12)},3)`, ` WHERE wa.id IN (SELECT aid FROM wc WHERE w>${r.below(30)})`]);
    const from = r.pick([`wa ${j} wb ON wb.aid=wa.id`, `wa ${j} wb ON wb.id=wa.x`, `wa ${j} wb ON wb.aid=wa.id AND wb.v>${r.below(20)}`, `wa ${j} wb USING(id)`, 'wa, wb', `wa ${j} (SELECT aid, v, s, id FROM wb WHERE v<${r.below(20)}) wb ON wb.aid=wa.id`]);
    const cross = from === 'wa, wb', derived = from.includes('SELECT'), w = where();
    const W = cross ? (w ? w + ' AND wb.id=wa.id' : ' WHERE wb.id=wa.id') : w;
    const setA = () => r.pick(['wa.x=wb.v', 'wa.x=wa.x+1', 'wa.y=wa.x', "wa.s=CONCAT(wb.s,'z')", 'wa.y=COALESCE(wb.v,-1)', `wa.x=${r.below(9)}`, 'y=9', 'wa.x=DEFAULT', 'wa.y=(SELECT MAX(w) FROM wc WHERE wc.aid=wa.id)']);
    const setB = () => r.pick(['wb.v=wb.v+1', 'wb.v=5', `v=${r.below(9)}`, 'wb.s=UPPER(wb.s)']);
    const update = () => `UPDATE ${from} SET ${setA()}${W}`;
    const sql = r.one(update, update,
      () => `UPDATE ${from} SET ${setA()}${r.pick(['', ", wa.s='k'"])}${derived ? '' : ', ' + setB()}${W}`,
      () => `UPDATE wa JOIN wc ON wc.aid=wa.id SET wc.w=wa.id${r.pick(['', ',wa.y=3', ',wa.id=wa.id+50'])}${where()}`,
      () => `UPDATE wa p JOIN wa q ON q.id=p.id+1 SET p.y=${r.pick(['q.id', 'p.id', '4'])}${r.pick(['', ", q.s='t'"])}`,
      () => `DELETE ${r.pick(['wa', 'wb', 'wa, wb', 'wb, wa', 'wa.*', 'wc'])} FROM ${from}${W}${r.below(3) ? ` ${W ? 'AND' : 'WHERE'} wb.id<${r.below(6)}` : ''}`,
      () => `DELETE FROM ${r.pick(['wa', 'wb', 'wa.*, wb'])} USING ${from}${W || ' WHERE wa.id<4'}`,
      () => `DELETE wc FROM wc LEFT JOIN wa ON wa.id=wc.aid WHERE wa.id IS NULL${r.pick(['', ` OR wa.x>${r.below(9)}`])}`,
      () => r.pick([`SELECT id FROM ${from} ORDER BY id`, `UPDATE ${from} SET s='x'`, `UPDATE ${from} SET wa.x=1 WHERE s='p1'`,
        `SELECT wa.id FROM ${from} WHERE wa.id<5${cross ? ' AND wa.id=wb.id' : ''} ORDER BY id`, `SELECT x, COUNT(*) FROM ${from} GROUP BY id ORDER BY id`,
        'UPDATE wa JOIN wa ON 1 SET wa.x=1', 'UPDATE wa SET wb.x=1', `UPDATE wa SET wa.x=wa.y WHERE id<${r.below(9)}`, `SELECT wa.id, v FROM ${from} WHERE s='p1'`,
        `DELETE q FROM ${from}`, `SELECT wa.x AS s FROM ${from} ORDER BY s, wa.id, wb.id`, `SELECT wa.x AS s FROM ${from} GROUP BY s ORDER BY s`]));
    return { sql, after: look };
  },
};
