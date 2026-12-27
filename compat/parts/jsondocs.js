// Documents, right and broken: what is refused, and how the rest is kept.
const { escape } = require('mysql2');
module.exports = {
  name: 'jsondocs', about: 'JSON documents stored and read back, broken ones refused', perRound: 200,
  tables: ['jsd'],
  setup: () => ['CREATE TABLE jsd (id INT PRIMARY KEY, d JSON)'],
  next(r, i) {
    const str = () => JSON.stringify(r.times(r.below(8), () => r.pick(['a', 'B', 'é', '"', '\\', '\n', '\u0002', '😀', '/', ' ', "'"])).join(''));
    const num = () => r.pick([String(r.below(100000) - 50000), `${r.below(1000)}.${r.below(1000)}`, `${r.below(90) + 1}e${r.below(40) - 20}`, `-${r.below(9)}.5E+${r.below(18)}`, '18446744073709551615']);
    const ws = () => r.pick(['', ' ', '\n', '\t']);
    const doc = (d) => ws() + r.one(num, num, str, () => r.pick(['true', 'false', 'null']),
      ...(d > 0 ? [() => `[${r.times(r.below(5), () => doc(d - 1))}]`, () => `{${r.times(r.below(6), () => `${ws()}${str()}${ws()}:${doc(d - 1)}`)}}`] : [])) + ws();
    let s = doc(4);
    if (!r.below(5)) { const at = r.below(s.length || 1); s = s.slice(0, at) + r.pick(['', ',', '"', '}', '1', '\\']) + s.slice(at + 1); }
    return { sql: `INSERT INTO jsd VALUES (${i}, ${escape(s)})`, after: [`SELECT d FROM jsd WHERE id = ${i}`] };
  },
};
