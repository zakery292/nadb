// Window functions: partitions, orders, ROWS and RANGE frames, over groups
// and inside derived tables. A function whose answer hangs on the order of
// equal rows gets the primary key at the end of its ORDER BY.
const NUM = ['x', 'd', 'f', 'u', 'id', 'x+d', 'ABS(x)', 'x*2'];
const ANY = [...NUM, 't', 'dt', 'e', "COALESCE(t,'-')", 'DATE(dt)'];
module.exports = {
  name: 'windows', about: 'window functions with ROWS and RANGE frames', perRound: 400,
  // MySQL moves a frame by adding and taking away doubles, which leaves dust.
  tables: ['wz'], tol: { rel: 1e-8, abs: 1e-6 },
  setup: (r) => [
    "CREATE TABLE wz (id INT PRIMARY KEY, g INT, x INT, d DECIMAL(10,2), f DOUBLE, t VARCHAR(10), dt DATETIME, e ENUM('b','a','c'), u INT UNSIGNED)",
    `INSERT INTO wz VALUES ${r.times(45, (i) => `(${i + 1},${[r.pick(['NULL', 0, 1, 2, 3]), r.below(4) ? r.below(9) - 3 : 'NULL',
      r.pick(['NULL', (r.below(900) / 100).toFixed(2), r.below(5).toFixed(2)]), r.pick(['NULL', r.below(40) / 8, r.below(4)]),
      r.pick(['NULL', "'a'", "'B'", "'b '", "'A'", "'é'", "'zz'"]), r.pick(['NULL', `'2026-0${1 + r.below(3)}-${10 + r.below(18)} 0${r.below(9)}:00:00'`]),
      r.pick(["'b'", "'a'", "'c'", 'NULL']), r.below(200)]})`)}`,
  ],
  next(r) {
    const spec = (frames = true) => {
      const part = r.below(2) ? `PARTITION BY ${r.pick(['g', 't', 'e', 'g, e', 'x % 2', 'DATE(dt)', 'u > 100'])} ` : '';
      const k = r.below(10), desc = r.below(3) ? '' : ' DESC';
      if (k < 2) return part;
      if (k < 5 || !frames) return `${part}ORDER BY ${r.pick(ANY)}${desc}${r.pick(['', ', id'])}`;
      const from = () => r.pick(['UNBOUNDED PRECEDING', 'CURRENT ROW', `${r.below(4)} PRECEDING`, `${r.below(4)} FOLLOWING`]);
      const to = () => r.pick(['UNBOUNDED FOLLOWING', 'CURRENT ROW', `${r.below(4)} PRECEDING`, `${r.below(4)} FOLLOWING`]);
      if (k < 8) return `${part}ORDER BY ${r.pick(ANY)}${desc}, id ROWS ${r.below(4) ? `BETWEEN ${from()} AND ${to()}` : r.pick(['UNBOUNDED PRECEDING', '2 PRECEDING', 'CURRENT ROW'])}`;
      if (k < 9) return `${part}ORDER BY ${r.pick(['x', 'd', 'u', 'id', 'f'])}${desc} RANGE BETWEEN ${from()} AND ${to()}`;
      const time = (b) => b.replace(/^(\d) /, (_, n) => `INTERVAL ${n} ${r.pick(['DAY', 'WEEK', 'HOUR'])} `);
      return `${part}ORDER BY dt${desc} RANGE BETWEEN ${time(from())} AND ${time(to())}`;
    };
    const call = () => {
      const k = r.below(12);
      if (k < 2) return `${r.pick(['RANK()', 'DENSE_RANK()', 'PERCENT_RANK()', 'CUME_DIST()'])} OVER (${spec()})`;
      if (k < 3) {
        let s = spec(false);
        if (!/, id$/.test(s)) s += /ORDER/.test(s) ? ', id' : 'ORDER BY id';
        return `${r.pick(['ROW_NUMBER()', `NTILE(${1 + r.below(6)})`, `LAG(${r.pick(ANY)})`, `LEAD(${r.pick(ANY)},${r.below(4)})`, `LAG(${r.pick(NUM)},2,0)`, "LEAD(t,1,'x')"])} OVER (${s})`;
      }
      if (k < 5) {
        let s = spec();
        if (!/, id/.test(s) && !/ORDER BY id/.test(s)) s = s.replace(/ORDER BY .*/, '') + 'ORDER BY id' + r.pick([' ROWS BETWEEN 1 PRECEDING AND 2 FOLLOWING', '']);
        return `${r.pick(['FIRST_VALUE', 'LAST_VALUE', 'NTH_VALUE'])}(${r.pick(ANY)}) OVER (${s})`.replace(/^NTH_VALUE\((.*?)\) OVER/, (_, a) => `NTH_VALUE(${a},${1 + r.below(3)}) OVER`);
      }
      const f = r.below(6) ? `${r.pick(['SUM', 'AVG', 'COUNT', 'MIN', 'MAX', 'SUM', 'AVG', 'STDDEV_SAMP'])}(${r.pick(NUM)})` : r.pick(['COUNT(*)', 'MIN(dt)', 'MIN(x)', 'MAX(dt)', 'MAX(d)']);
      return `${f} OVER (${spec()})`;
    };
    const k = r.below(8);
    if (k < 5) return `SELECT id, ${call()} a, ${call()} b FROM wz${r.below(3) ? '' : ' WHERE x > 0'} ORDER BY id`;
    if (k < 6) return `SELECT id, COALESCE(${call()}, 0) a, CASE WHEN x > 1 THEN ${call()} END b FROM wz ORDER BY id LIMIT ${1 + r.below(20)}`;
    if (k < 7) {
      const c = call(); // a STDDEV has other last digits, so nothing is sorted by it
      return `SELECT * FROM (SELECT id, ${c} r FROM wz) q WHERE r IS NOT NULL ORDER BY ${/^STDDEV/.test(c) ? '' : 'r, '}id LIMIT 12`;
    }
    return `SELECT g, COUNT(*) n, SUM(x) s, ${r.pick(['SUM(SUM(x))', 'RANK()', 'AVG(COUNT(*))', 'MAX(SUM(d))'])} OVER (ORDER BY ${r.pick(['g', 'COUNT(*), g', 'SUM(x) DESC, g'])}) r FROM wz GROUP BY g ORDER BY g`;
  },
};
