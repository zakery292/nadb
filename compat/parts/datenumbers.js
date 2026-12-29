// A date or time where a number is wanted: every function, operator, sum and
// condition that takes a number, over every type of date. (The other parts
// give numbers to functions of numbers and dates to functions of dates, so
// nobody saw that STDDEV, BIT_OR, d & 1 and SUM() OVER read the digits a date
// begins with.)
module.exports = {
  name: 'datenumbers', about: 'dates and times where a number is wanted: sums, bits, angles, conditions, windows', perRound: 200,
  tables: ['dq'], tol: { abs: 1e-6 },
  setup(r) {
    const two = (n) => String(n).padStart(2, '0');
    const day = () => `202${r.below(5)}-${two(1 + r.below(12))}-${two(1 + r.below(28))}`;
    const at = () => r.pick(['00:00:00', '00:05:00', '23:59:59', '10:00:00', `${two(r.below(24))}:${two(r.below(60))}:${two(r.below(60))}`]);
    const ms = () => r.pick(['.000', '.5', '.499', '.678', '.999']);
    const q = (s) => (r.below(9) ? `'${s}'` : 'NULL');
    return ['CREATE TABLE dq (id INT PRIMARY KEY, g INT, d DATE, tm TIME, t3 TIME(3), dt DATETIME, d3 DATETIME(3), ts TIMESTAMP NULL)',
      `INSERT INTO dq VALUES ${r.times(16, (n) => `(${n},${r.below(4)},${q(day())},${q(r.pick(['', '-']) + at())},${q(r.pick(['', '-', '1']) + at() + ms())},${q(`${day()} ${at()}`)},${q(`${day()} ${at()}${ms()}`)},${q(`${day()} 1${at().slice(1)}`)})`)}`];
  },
  next(r) {
    const col = r.pick(['d', 'tm', 't3', 'dt', 'd3', 'ts']), n = r.below(9);
    const x = r.pick([col, col, col, col, 'DATE(dt)', 'TIME(d3)', `IF(id > 3, ${col}, NULL)`, `NULLIF(${col}, NULL)`, 'IF(id % 2, d, dt)', 'IF(id % 3, 5, dt)', 'ADDTIME(tm, \'0:0:1\')', "TIME '10:11:12.6'", "DATE '2024-02-29'"]);
    // (A DOUBLE has 16 digits; a DATETIME(3) has 17.)
    const small = r.pick(['d', 'tm', 't3', 'DATE(dt)', 'TIME(d3)', 'IF(id > 3, tm, NULL)']);
    const bits = () => r.pick([`${x} & ${1 + r.below(255)}`, `${x} | ${n}`, `${x} ^ ${n}`, `~${x}`, `${x} << ${n}`, `${x} >> ${n}`, `${n} & ${x}`, `BIT_COUNT(${x})`, `1 << (${x} & 7)`]);
    const real = () => r.pick(['SIN', 'COS', 'ATAN', 'DEGREES', 'RADIANS', 'SQRT', 'LN', 'SIGN', 'ABS']) + `(${small})`;
    const whole = () => r.pick([`LEFT('abc', ${x})`, `RIGHT('abc', ${x})`, `SUBSTR('abc', 1, ${x})`, `SUBSTR('abc', ${x})`, `INSERT('abcd', 1, ${x}, 'x')`, `SUBSTRING_INDEX('a.b.c', '.', ${x})`, `ELT(${x} & 1, 'a')`,
      `EXPORT_SET(${x}, 1, 0, ',', 12)`, `MAKE_SET(${x}, 'a', 'b', 'c')`, `HEX(CHAR(${x}, 65))`, `INET_NTOA(${x})`, `MAKEDATE(${x}, 1)`, `MAKETIME(${x}, 1, 1)`, `WEEK('2024-01-01', ${x})`,
      `CAST(${x} AS SIGNED)`, `CAST(${x} AS UNSIGNED)`, `FORMAT(${small}, 1)`, `DATE_ADD('2024-01-01', INTERVAL ${small} SECOND)`, `FIELD(${x}, ${n}, 20240101, 500)`, `ROUND(${small})`, `DATE_ADD('2024-01-01', INTERVAL ${x} MICROSECOND)`,
      `FROM_UNIXTIME(${r.pick(['d', 'tm'])})`, `INTERVAL(${x}, ${n}, 100000, 20230000, 20230101000000)`]);
    const asked = () => r.pick([`${x} AND 1`, `${x} OR 0`, `${x} XOR ${r.below(2)}`, `NOT ${x}`, `${x} IS TRUE`, `${x} IS NOT FALSE`, `IF(${x}, 1, 0)`, `CASE WHEN ${x} THEN 1 ELSE 0 END`]);
    const sum = (e) => r.pick(['STD', 'STDDEV_SAMP', 'VARIANCE', 'VAR_SAMP']) + `(${e})`, bit = () => r.pick(['BIT_AND', 'BIT_OR', 'BIT_XOR']) + `(${x})`;
    // (What STDDEV gives has other last digits.)
    const about = (e) => `${e} > ${r.pick([0, 1, 1000, 1000000])}`;
    const over = r.pick(['OVER ()', 'OVER (ORDER BY id)', 'OVER (PARTITION BY g ORDER BY id)', 'OVER (ORDER BY id ROWS 2 PRECEDING)']);
    return r.one(
      () => `SELECT id, ${bits()} v FROM dq ORDER BY id`,
      () => `SELECT id, ROUND(${real()}, 6) v FROM dq ORDER BY id`,
      () => `SELECT id, ${whole()} v FROM dq ORDER BY id`,
      () => `SELECT id, ${asked()} v FROM dq ORDER BY id`,
      () => `SELECT ${sum(small)} v, ${about(sum(x))} w FROM dq`,
      () => `SELECT g, ${sum(small)} v, ${bit()} w FROM dq GROUP BY g${r.pick(['', ' WITH ROLLUP'])}`,
      () => `SELECT ${bit()} v, SUM(${bits()}) w FROM dq`,
      // (A VARCHAR with the same looks stays 2024, and LEFT(s, '12x') is 12.)
      () => `SELECT g, SUM(DISTINCT CONCAT(${col})) v, COUNT(DISTINCT CONCAT(${col})) n FROM dq GROUP BY g ORDER BY g`,
      () => `SELECT id, ${r.pick(["LEFT('abcdefghijkl', @)", "SUBSTR('abcdefghijkl', @)", "REPEAT('a', @)", "INSERT('abcdef', 2, @, 'x')", "SUBSTRING_INDEX('a.b.c', '.', @)", 'MAKEDATE(2024, @)', 'FROM_DAYS(@)', "WEEK('2024-01-01', @)"]).replace('@', `RIGHT(${col}, ${1 + r.below(9)})`)} v FROM dq ORDER BY id`,
      () => `SELECT id, ${r.pick(['SUM', 'AVG'])}(${x}) ${over} v, ${bit()} ${over} w, ${sum(small)} ${over} z FROM dq ORDER BY id`,
      () => `SELECT id FROM dq WHERE ${r.pick([x, `NOT ${x}`, `${x} AND id > 3`, `${x} OR id = 5`, bits()])} ORDER BY id`,
      () => `SELECT g FROM dq GROUP BY g HAVING ${r.pick([`MAX(${x})`, bit(), about(sum(x))])} ORDER BY g`,
      () => `SELECT id FROM dq ORDER BY ${bits()}, id`,
      () => `SELECT ${bits()} k, COUNT(*) n FROM dq GROUP BY k ORDER BY k`,
      () => `SELECT id FROM dq a WHERE (SELECT ${col} FROM dq b WHERE b.id = a.id) ${r.pick(['+ 0', '& 255', '* 2'])} > ${r.pick([99, 200000, 20230000])} ORDER BY id`,
      () => `SELECT g, STD((SELECT ${small} FROM dq b WHERE b.id = a.id)) w FROM dq a GROUP BY g ORDER BY g`,
      () => `SELECT a.id, b.id j FROM dq a JOIN dq b ON a.g = b.g AND a.${col} ORDER BY 1, 2`,
      () => `SELECT ${r.pick(['BIT_OR(v)', 'BIT_XOR(v)', about(sum('v'))])} w FROM (SELECT ${x} v FROM dq) q`);
  },
};
