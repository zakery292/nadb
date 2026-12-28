// Prepared statements with parameters: mysql2 sends a number as DOUBLE and a
// text as it is, and MySQL takes each for what stands beside it (`price + ?`
// given '1.5' is a DECIMAL). Values here are what an application sends for a
// column of the type.
module.exports = {
  name: 'params', about: 'parameters beside columns of each type, in reads and writes', perRound: 60,
  tables: ['ya', 'yb'],
  setup: (r) => [
    'CREATE TABLE ya (id INT PRIMARY KEY, i INT, m DECIMAL(10,2), f DOUBLE, s VARCHAR(20), d DATE, t DATETIME, g INT, c TIME, KEY ki (i), KEY km (m), KEY kt (t), KEY ks (s))',
    `INSERT INTO ya VALUES ${r.times(20, (n) => `(${n},${[r.pick(['NULL', r.below(9)]), r.pick(['NULL', (r.below(900) / 100).toFixed(2)]), r.pick(['NULL', r.below(40) / 8]), r.pick(['NULL', "'a'", "'B'", "'cd'", "'7'"]),
      r.pick(['NULL', `'2024-0${1 + r.below(9)}-1${r.below(9)}'`]), r.pick(['NULL', `'2024-0${1 + r.below(9)}-1${r.below(9)} 0${r.below(9)}:30:00'`]), r.below(3), r.pick(['NULL', `'0${r.below(9)}:15:00'`])]})`)}`,
    'CREATE TABLE yb (k INT PRIMARY KEY, m DECIMAL(12,4), n INT, s VARCHAR(20), t DATETIME)',
    `INSERT INTO yb VALUES ${r.times(8, (n) => `(${n},${(r.below(99999) / 1000).toFixed(3)},${r.below(9)},'${r.pick(['x', 'Y'])}','2024-02-0${1 + r.below(9)} 12:00:00')`)}`,
  ],
  next(r) {
    const p = [];
    const whole = () => (p.push(r.pick([String(r.below(9)), r.below(9)])), '?');
    const part = () => (p.push(r.pick([(r.below(900) / 100).toFixed(2), String(r.below(9)), r.below(9)])), '?');
    const text = () => (p.push(r.pick(['a', 'b', 'cd', '7', "it's", '?'])), '?');
    // (Of a text one execution sends a number, the next one a text again.)
    const any = () => (p.push(r.pick(['a', 'b-7', '7.5', '2024-05-11', 1 + r.below(8), 1.5, null])), '?');
    const day = () => (p.push(`2024-0${1 + r.below(9)}-1${r.below(9)}`), '?');
    const time = () => (p.push(`2024-0${1 + r.below(9)}-1${r.below(9)}${r.pick(['', ' 05:30:00'])}`), '?');
    const clock = () => (p.push(r.pick(['10:20:30.5', '08:45:59', '10:20', '7', '102030', '2024-05-11 08:07:06', '2024-05-11 08:07:06.25', 'x'])), '?');
    // (mysql2 sends a Buffer as a BLOB: a text of the connection, but bytes as the value of a variable.)
    const buffer = (more = []) => (p.push(Buffer.from(r.pick(['61', '41', '6100', '6364', '37', 'c3a9', '', '78', ...more]), 'hex')), '?');
    const bytes = () => buffer(['ff01']);
    const op = () => r.pick(['+', '-', '*', '/', '%']);
    const cmp = () => r.pick(['=', '<', '>=', '<>']);
    const test = () => r.one(
      () => `i ${cmp()} ${whole()}`, () => `m ${cmp()} ${part()}`, () => `s ${cmp()} ${text()}`, () => `d ${cmp()} ${day()}`, () => `t ${cmp()} ${time()}`,
      () => `i IN (${whole()}, ${whole()})`, () => `m BETWEEN ${part()} AND ${part()}`, () => `t >= ${day()} AND t < DATE_ADD(${day()}, INTERVAL ${whole()} DAY)`,
      () => `s LIKE CONCAT(${text()}, '%')`, () => `(${whole()} = 3 OR g = ${whole()})`, () => `m ${op()} ${part()} > 2`, () => `(i, g) = (${whole()}, ${whole()})`);
    const value = () => r.one(
      () => `m ${op()} ${part()}`, () => `i ${r.pick(['+', '-', '*'])} ${whole()}`, () => `f ${r.pick(['+', '*'])} ${whole()}`, () => `COALESCE(m, ${part()})`, () => `IF(g = ${whole()}, ${text()}, s)`,
      () => `CASE WHEN m > ${part()} THEN ${text()} ELSE ${text()} END`, () => `CONCAT(s, ${text()})`, () => `ROUND(m * ${part()}, 2)`, () => `COALESCE(i, ${whole()})`, () => `DATEDIFF(d, ${day()})`, () => `d + INTERVAL ${whole()} DAY`,
      () => `${r.pick(['HOUR', 'MINUTE', 'SECOND', 'TIME', 'TIME_TO_SEC'])}(${clock()})`, () => `TIMEDIFF(${r.pick(['c', 't', '?'])}, ${clock()})`.replace('?,', () => (p.push('2024-05-10 01:00:00'), p.push(p.splice(-2, 1)[0]), '?,')), () => `TIMEDIFF(${clock()}, ${r.pick(['c', 't'])})`,
      () => `ADDTIME(${r.pick(['c', 't'])}, ${clock()})`, () => `SUBTIME(${(p.push(r.pick(['10:20:30.5', '08:45:59', '10:20', '7'])), '?')}, '00:00:01')`, () => `SEC_TO_TIME(${whole()})`, () => `GREATEST(i, ${whole()})`, () => `LEAST(t, ${time()})`,
      () => `COALESCE(s, ${any()})`, () => `COALESCE(d, ${any()})`, () => `IF(g = ${whole()}, ${any()}, s)`, () => `IF(g = 1, ${any()}, i)`, () => `CASE g WHEN 0 THEN ${any()} ELSE m END`, () => `CASE WHEN g < 2 THEN ${any()} END`, () => `NULLIF(${any()}, 'a')`,
      () => `${r.pick(['UPPER', 'LENGTH', 'QUOTE', 'REVERSE', 'MD5', 'JSON_ARRAY', 'HEX', ''])}(${any()})`, () => `UPPER((SELECT ${any()}))`,
      () => `CONCAT_WS('-', s, ${any()}, ${any()})`, () => `REPLACE(${any()}, '7', s)`, () => `${any()} LIKE CONCAT('%', ${any()})`, () => `UPPER(IF(g = 0, ${any()}, ${any()}))`, () => `ELT(g, ${any()}, s)`, () => `CAST(${any()} AS CHAR)`);
    const k = r.below(11);
    let sql, after;
    if (k === 10) {
      sql = r.one(
        () => `SET @v = ${bytes()}`, () => `SET @w = 1, @v = (${r.pick(['', 'SELECT '])}${bytes()})`, () => `SET @v = COALESCE(${buffer()}, 'b')`, () => `SET @v = CONCAT(${buffer()}, 'x')`, () => `SET @v = ${text()}`,
        () => `SELECT ${bytes()} INTO @v`, () => `SELECT id, ${bytes()} INTO @w, @v FROM ya WHERE id = ${whole()}`, () => `SELECT s INTO @v FROM ya WHERE s = ${buffer()} ORDER BY id LIMIT 1`,
        () => `SELECT id FROM ya WHERE s ${r.pick(['=', '<', '>=', '<>', 'LIKE'])} ${buffer()} ORDER BY id`, () => `SELECT id FROM ya WHERE s IN (${buffer()}, ${buffer()}, 'b') ORDER BY id`,
        () => `SELECT ya.id, yb.k FROM ya JOIN yb ON ya.g = yb.n AND yb.s ${r.pick(['=', '<>'])} ${buffer()} ORDER BY ya.id, yb.k`, () => `SELECT ${buffer()} = 'A', 'a' LIKE ${buffer()}, ${buffer()} IN ('A', 'cd'), HEX(${buffer()})`,
        () => `UPDATE ya SET s = ${buffer()} WHERE id = ${whole()}`);
      after = ["SELECT HEX(@v), COLLATION(@v), @v = 'A', @v LIKE 'A', @v IN ('A', 'cd'), 'a' < @v, LENGTH(@v)", 'SELECT id FROM ya WHERE s = @v ORDER BY id', "SELECT id FROM ya WHERE s IN (@v, 'b') ORDER BY id", 'SELECT id FROM ya WHERE s LIKE @v ORDER BY id',
        'SELECT ya.id, yb.k FROM ya JOIN yb ON ya.g = yb.n AND yb.s = @v ORDER BY ya.id, yb.k', 'SELECT id, HEX(s) FROM ya ORDER BY id'];
    }
    else if (k < 4) sql = `SELECT id, ${value()} v FROM ya WHERE ${test()} ORDER BY id`;
    else if (k < 5) sql = `SELECT id FROM ya WHERE ${test()} AND ${test()} ORDER BY id DESC LIMIT ${whole()}`;
    else if (k < 6) sql = `SELECT g, COUNT(*) c, SUM(m ${r.pick(['+', '*'])} ${part()}) v FROM ya WHERE ${test()} GROUP BY g HAVING COUNT(*) > ${whole()} ORDER BY g`;
    else if (k < 7) sql = `SELECT q.id, q.v + ${part()} w FROM (SELECT id, m * ${part()} v FROM ya WHERE ${test()}) q ORDER BY q.id`;
    else {
      sql = r.one(
        () => `UPDATE ya SET m = m + ${part()}, s = ${text()} WHERE ${test()}`,
        () => `UPDATE ya SET t = ${time()}, i = ${whole()} WHERE id = ${whole()}`,
        () => `INSERT INTO yb (k, m, n, s, t) VALUES (${whole()}, ${part()}, ${whole()}, ${text()}, ${time()}) ON DUPLICATE KEY UPDATE m = VALUES(m) + ${part()}, n = n + ${whole()}`,
        () => `INSERT INTO yb (k, m) SELECT id + 100 + ${whole()} * 100, m * ${part()} FROM ya WHERE ${test()} ON DUPLICATE KEY UPDATE m = ${part()}`,
        () => `DELETE FROM ya WHERE ${test()} AND id > ${whole()} + 10`);
      after = ['SELECT * FROM ya ORDER BY id', 'SELECT * FROM yb ORDER BY k'];
    }
    return { sql, params: p, after };
  },
};
