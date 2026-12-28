// ORDER BY, GROUP BY and HAVING of names: a title, a column behind an alias,
// a column of USING and NATURAL, and which of them a name stands for.
const COL = ['id', 'v', 'n'];
module.exports = {
  name: 'titles', about: 'what a name in ORDER BY, GROUP BY and HAVING stands for, with USING', perRound: 100, tables: ['ta', 'tb'],
  setup(r) {
    const rows = () => { const out = []; for (let i = 1; i <= 8; i++) if (r.below(3)) out.push(`(${i},${r.below(9) ? r.below(9) : 'NULL'},${r.below(9)})`); return out.length ? out : ['(1,1,1)']; };
    return ['CREATE TABLE ta (id INT PRIMARY KEY, v INT, n INT)', 'CREATE TABLE tb (id INT PRIMARY KEY, v INT, n INT, KEY (v))', `INSERT INTO ta VALUES ${rows()}`, `INSERT INTO tb VALUES ${rows()}`];
  },
  next(r) {
    const c = () => r.pick(COL), t = () => r.pick(['ta', 'tb']), name = () => r.pick([c(), c(), c(), 'x', 'y', `${t()}.${c()}`]);
    const title = () => r.pick(['', '', ' x', ' y', ` ${c()}`]);
    const from = () => r.pick(['ta', ...['JOIN', 'LEFT JOIN', 'RIGHT JOIN'].map((j) => `ta ${j} tb USING (${r.pick(['id', 'id', 'id,v'])})`), 'ta NATURAL JOIN tb', 'ta JOIN tb ON ta.id=tb.id']);
    const col = (f) => (f === 'ta' ? r.pick([c(), `ta.${c()}`]) : r.pick([`${t()}.${c()}`, `${t()}.${c()}`, c()]));
    const item = (f) => r.pick([col(f), col(f), col(f), `-${col(f)}`, `${col(f)}+1`]) + title();
    // (All that is selected ends the order: then it is one order.)
    const order = (k) => ` ORDER BY ${r.pick([name(), name(), `${name()} DESC`, `-${name()}`, `${name()}, ${name()}`])}, ${Array.from({ length: k }, (_, i) => i + 1)}`;
    const f = from();
    return r.one(
      () => ({ sql: `SELECT ${item(f)}, ${item(f)} FROM ${f}${order(2)}` }),
      () => ({ sql: `SELECT ${item(f)}, ${item(f)}, ${item(f)} FROM ${f}${order(3)}` }),
      () => ({ sql: `SELECT DISTINCT ${item(f)}, ${item(f)} FROM ${f}${order(2)}` }),
      () => ({ sql: `SELECT ${item(f)}, ${item(f)} FROM ${f} HAVING ${name()} > ${r.below(6)}${order(2)}` }),
      () => ({ sql: `SELECT ${item(f)}, COUNT(*)${title()} FROM ${f} GROUP BY ${name()}${order(2)}` }),
      () => ({ sql: `SELECT ${item(f)}, ${r.pick(['MAX', 'MIN', 'SUM'])}(${col(f)})${title()} FROM ${f} GROUP BY ${name()}${r.pick(['', `, ${name()}`])} HAVING ${r.pick([name(), name(), `MAX(${name()})`, `-${name()}`])} > ${r.below(6) - 2} ORDER BY 1, 2` }),
      () => ({ sql: `SELECT *, ${item(f)} FROM ${f}${order(1)}, ${t() === 'ta' || f !== 'ta' ? 'ta.id' : 'id'}` }));
  },
};
