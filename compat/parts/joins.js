// Join trees: brackets, LEFT and INNER, ON with AND / OR, WHERE.
module.exports = {
  name: 'joins', about: 'join trees with brackets, LEFT JOIN, ON and WHERE', perRound: 400,
  tables: ['jn0', 'jn1', 'jn2', 'jn3', 'jn4'],
  setup: (r) => [0, 1, 2, 3, 4].flatMap((t) => [
    `CREATE TABLE jn${t} (id INT PRIMARY KEY, x INT, y INT${t % 2 ? ', KEY k_x (x)' : ''})`,
    `INSERT INTO jn${t} VALUES ${r.times(7, (i) => `(${i + 1},${r.below(6) ? 1 + r.below(5) : 'NULL'},${r.below(4)})`)}`,
  ]),
  next(r) {
    let k = 0;
    const col = () => r.pick(['id', 'x', 'y']);
    const on = (left, right) => {
      const equal = () => `${r.pick(left)}.${col()} = ${r.pick(right)}.${col()}`;
      if (r.below(3)) return equal();
      return equal() + r.pick([' AND ', ' AND ', ' OR ']) + r.one(equal, () => `${r.pick(right)}.y = ${r.below(4)}`, () => `${r.pick(left)}.x < ${r.pick(right)}.id`);
    };
    const leaf = () => { const a = `a${k++}`; return [`jn${r.below(5)} ${a}`, [a]]; };
    const tree = (depth) => {
      let [sql, names] = depth > 0 && !r.below(3) ? group(depth - 1) : leaf();
      for (let i = 1 + r.below(3); i > 0 && k < 5; i--) {
        const [s, n] = depth > 0 && r.below(2) ? group(depth - 1) : leaf();
        sql += `${r.pick([' LEFT JOIN ', ' JOIN '])}${s} ON ${on(names, n)}`;
        names = names.concat(n);
      }
      return [sql, names];
    };
    const group = (depth) => { const [s, n] = tree(depth); return [n.length > 1 ? `(${s})` : s, n]; };
    const [from, names] = tree(2);
    const where = r.below(2) ? '' : ' WHERE ' + r.one(() => `${r.pick(names)}.y = ${r.below(4)}`, () => `${r.pick(names)}.id IS NULL`, () => `${r.pick(names)}.x IN (1,2,3)`);
    return `SELECT ${names.map((a, i) => `${a}.id AS c${i}`).join()} FROM ${from}${where} ORDER BY ${names.map((_, i) => i + 1)}`;
  },
};
