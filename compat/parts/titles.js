// ORDER BY, GROUP BY and HAVING of names: a title, a column behind an alias,
// a column of USING and NATURAL, and which of them a name stands for.
const COL = ['id', 'v', 'n'];
module.exports = {
  name: 'titles', about: 'what a name in ORDER BY, GROUP BY and HAVING stands for, with USING', perRound: 100, tables: ['ta', 'tb'],
  setup(r) {
    const rows = () => { const out = []; for (let i = 1; i <= 8; i++) if (r.below(3)) out.push(`(${i},${r.below(9) ? r.below(9) : 'NULL'},${r.below(9)})`); return out.length ? out : ['(1,1,1)']; };
    return ['CREATE TABLE ta (id INT PRIMARY KEY, v INT, n INT)', 'CREATE TABLE tb (id INT PRIMARY KEY, v INT, n INT, KEY (v))', `INSERT INTO ta VALUES ${rows()}`, `INSERT INTO tb VALUES ${rows()}`];
  },
  // Three of four statements name only what there is once: a column of one
  // table or of USING, or a title of the statement. The others name anything.
  next(r) {
    const c = () => r.pick(COL), t = () => r.pick(['ta', 'tb']), any = !r.below(4);
    const [f, once] = r.pick([['ta', COL], ['ta', COL], ...['JOIN', 'LEFT JOIN', 'RIGHT JOIN'].flatMap((j) => [[`ta ${j} tb USING (id)`, ['id']], [`ta ${j} tb USING (id,v)`, ['id', 'v']]]), ['ta NATURAL JOIN tb', COL], ['ta JOIN tb ON ta.id=tb.id', []]]);
    const one = f === 'ta', titles = [];
    const col = () => (one ? r.pick([c(), `ta.${c()}`]) : r.pick([`${t()}.${c()}`, `${t()}.${c()}`, any ? c() : r.pick([...once, 'ta.id'])]));
    const title = () => { const x = r.pick(['', '', 'x', 'y', c()]); if (x) titles.push(x); return x && ` ${x}`; };
    const item = () => r.pick([col, col, col, () => `-${col()}`, () => `${col()}+1`])() + title();
    const name = () => (any ? r.pick([c(), c(), c(), 'x', 'y', `${t()}.${c()}`]) : r.pick([...once, ...titles, ...titles, `${one ? 'ta' : t()}.${c()}`]));
    // (All that is selected ends the order: then it is one order.)
    const order = (k) => ` ORDER BY ${r.pick([name(), name(), `${name()} DESC`, `-${name()}`, `${name()}, ${name()}`])}, ${Array.from({ length: k }, (_, i) => i + 1)}`;
    const items = (k) => r.times(k, item).join(', ');
    // What is grouped, selected with or without a title, and a name for it.
    const grouped = () => {
      if (any) return { list: item(), by: `${name()}${r.pick(['', `, ${name()}`])}` };
      const g = r.pick([col(), col(), `-${col()}`]), x = title();
      return { list: g + x, by: r.pick([g, g, x.trim() || g]) + r.pick(['', '', `, ${col()}`]) };
    };
    const sum = () => `${r.pick(['MAX', 'MIN', 'SUM', 'COUNT'])}(${col()})${title()}`;
    return r.one(
      () => { const l = items(2); return { sql: `SELECT ${l} FROM ${f}${order(2)}` }; },
      () => { const l = items(3); return { sql: `SELECT ${l} FROM ${f}${order(3)}` }; },
      () => { const l = items(2); return { sql: `SELECT DISTINCT ${l} FROM ${f} ORDER BY ${!any && titles.length ? `${r.pick(titles)}, ` : any ? `${name()}, ` : ''}1, 2` }; },
      () => { const l = items(2); return { sql: `SELECT ${l} FROM ${f} HAVING ${any || !titles.length ? name() : r.pick(titles)} > ${r.below(6)}${order(2)}` }; },
      () => { const g = grouped(); return { sql: `SELECT ${g.list}, ${sum()} FROM ${f} GROUP BY ${g.by} ORDER BY ${any ? `${name()}, ` : titles.length ? `${r.pick(titles)}, ` : ''}1, 2` }; },
      () => { const g = grouped(), s = sum(); return { sql: `SELECT ${g.list}, ${s} FROM ${f} GROUP BY ${g.by} HAVING ${r.pick([any ? name() : r.pick([...titles, sum().split(' ')[0]]), `MAX(${any ? name() : col()})`, any ? `-${name()}` : `-(${g.by.split(',')[0]})`])} > ${r.below(6) - 2} ORDER BY 1, 2` }; },
      () => { const l = item(); return { sql: `SELECT *, ${l} FROM ${f}${order(1)}, ${one ? 'id' : 'ta.id, tb.id'}` }; });
  },
};
