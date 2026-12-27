// Date and time functions, nested, over DATE, DATETIME, TIME and texts.
const two = (n) => String(n).padStart(2, '0');
const q = (s) => `'${s}'`;
const day = (r) => {
  const y = r.pick([1970, 1999, 2000, 2023, 2024, 2025, 2026, 2026, 2027, 2100]), m = r.below(12) + 1;
  const d = r.pick([1, 2, 3, 28, 28, 15, 30, 31, 7, 9]);
  return `${y}-${two(m)}-${two(d <= new Date(Date.UTC(y, m, 0)).getUTCDate() ? d : 28)}`;
};
const clock = (r) => `${two(r.below(24))}:${two(r.below(60))}:${two(r.below(60))}`;
const UNITS = ['SECOND', 'MINUTE', 'HOUR', 'DAY', 'WEEK', 'MONTH', 'QUARTER', 'YEAR'];
const FORMATS = ['%Y-%m-%d', '%Y-%m-%dT%H:%i:%sZ', '%H:00', '%W %D %M %Y', '%a %b %e %l:%i %p', '%j %U %u %V %v %X %x %w', '%y%c %k %h %I %r %T %f %%', '%Y-%u'];
module.exports = {
  name: 'dates', about: 'date and time functions, nested, with their column types', perRound: 500,
  tables: ['df'],
  setup: (r) => [
    'CREATE TABLE df (id INT PRIMARY KEY, d DATE, dt DATETIME, d3 DATETIME(3), t TIME, s VARCHAR(30), i INT, KEY (dt))',
    `INSERT INTO df VALUES ${r.times(40, (n) => {
      const maybe = (make) => (r.below(9) ? q(make()) : 'NULL');
      return `(${n},${maybe(() => day(r))},${maybe(() => `${day(r)} ${clock(r)}`)},${maybe(() => `${day(r)} ${clock(r)}.${String(r.below(1000)).padStart(3, '0')}`)},${q(clock(r))},${q(r.below(5) ? day(r) + (r.below(2) ? ' ' + clock(r) : '') : r.pick(['nope', '', '2026-02-30', '2026-13-01']))},${r.below(100) - 40})`;
    })}`,
  ],
  next(r) {
    const literal = () => r.one(() => q(day(r)), () => q(`${day(r)} ${clock(r)}`), () => q(`${day(r)}T${clock(r)}`), () => q(`${day(r)} ${clock(r).slice(0, 5)}`), () => day(r).replace(/-/g, ''), () => q(day(r).replace(/-/g, '')), () => q(day(r).replace(/-/g, '/')), () => 'NULL', () => q(r.pick(['2026-02-29', '2026-1-5', '26-03-29', 'x'])));
    const col = () => r.pick(['d', 'dt', 'd3', 'dt', 'd3', 's']);
    const span = () => (r.below(6) ? `INTERVAL ${r.pick([r.below(100), -r.below(100), 'i', r.below(2000), "'5'", "'7x'"])} ${r.pick(UNITS)}`
      : `INTERVAL ${r.pick(["'1:30' HOUR_MINUTE", "'2 3:04:05' DAY_SECOND", "'1-6' YEAR_MONTH", "'10:20' MINUTE_SECOND", "'3 12' DAY_HOUR", '1.5 SECOND', "'1:1:1' HOUR_SECOND"])}`);
    const date = (n) => (n <= 0 || !r.below(3) ? (r.below(3) ? col() : literal()) : r.one(
      () => `DATE(${date(n - 1)})`, () => `DATE_ADD(${date(n - 1)}, ${span()})`, () => `DATE_SUB(${date(n - 1)}, ${span()})`,
      () => `${col()} ${r.pick(['+', '-'])} ${span()}`, () => `LAST_DAY(${date(n - 1)})`,
      () => `CONVERT_TZ(${date(n - 1)}, '+00:00', '${r.pick(['+01:00', '-05:30', '+00:00', '+05:45'])}')`,
      () => `TIMESTAMPADD(${r.pick(UNITS)}, ${r.below(50) - 20}, ${date(n - 1)})`, () => `COALESCE(${date(n - 1)}, ${date(n - 1)})`,
      () => `IF(i > 0, ${col()}, ${col()})`, () => `TIMESTAMP(${date(n - 1)})`,
      () => `STR_TO_DATE(DATE_FORMAT(${col()}, '%d/%m/%Y %H:%i'), '%d/%m/%Y %H:%i')`, () => `FROM_UNIXTIME(UNIX_TIMESTAMP(${r.pick(['d', 'dt'])}))`,
      () => `MAKEDATE(${2000 + r.below(40)}, ${r.below(400)})`, () => `FROM_DAYS(TO_DAYS(${date(n - 1)}))`,
      () => `GREATEST(${r.pick(['dt, dt', 'd, d', 'd3, d3', 'd, NULL'])})`));
    const part = () => r.pick(['YEAR', 'MONTH', 'DAY', 'DAYOFMONTH', 'HOUR', 'MINUTE', 'SECOND', 'QUARTER', 'DAYOFWEEK', 'WEEKDAY', 'DAYOFYEAR', 'WEEKOFYEAR', 'DAYNAME', 'MONTHNAME', 'TO_DAYS', 'WEEK', 'YEARWEEK', 'MICROSECOND']);
    const value = r.one(() => date(2), () => date(3), () => `${part()}(${date(1)})`,
      () => `${r.pick(['WEEK', 'YEARWEEK'])}(${date(1)}, ${r.below(8)})`, () => `DATE_FORMAT(${date(1)}, ${q(r.pick(FORMATS))})`,
      () => `DATEDIFF(${date(1)}, ${date(1)})`, () => `TIMESTAMPDIFF(${r.pick(UNITS)}, ${date(1)}, ${date(1)})`, () => `UNIX_TIMESTAMP(${date(1)})`,
      () => `EXTRACT(${r.pick([...UNITS, 'YEAR_MONTH'])} FROM ${date(1)})`, () => `${r.pick(['HOUR', 'TIME_TO_SEC', 'TIME', 'MINUTE'])}(${r.pick(['t', 'dt', 'd3'])})`,
      () => `TIMEDIFF(${r.pick(['t, t', 'dt, dt', 'd3, dt', "t, '01:02:03'"])})`, () => `ADDTIME(${r.pick(['t', 'dt', 'd3'])}, '01:02:03')`,
      () => `SEC_TO_TIME(${r.pick(['i', r.below(1e6), 'i * 100'])})`, () => `MAKETIME(${r.below(30)}, ${r.below(60)}, ${r.below(60)})`,
      () => `${r.pick(['MAX', 'MIN'])}(${date(1)})`, () => `GREATEST(${r.pick(['i, 5', 'i, 2.5', 'i, 3, 9', 'i, 1e0', '1.50, 2'])})`, () => `LEAST(${r.pick(['i, 5', 'i, 2.5', "'a', 'B'"])})`);
    const where = r.below(2) ? '' : ' WHERE ' + r.one(() => `${r.pick(['dt', 'd', 'd3'])} ${r.pick(['>', '<', '>=', '<='])} ${date(1)}`,
      () => `DATE(${r.pick(['dt', 'd3'])}) ${r.pick(['=', '>=', '<'])} ${q(day(r))}`, () => `dt BETWEEN ${q(day(r))} AND ${q(day(r))} + ${span()}`, () => `HOUR(dt) = ${r.below(24)}`);
    return /^M(AX|IN)\(/.test(value) ? `SELECT ${value} x FROM df${where}` : `SELECT id, ${value} x FROM df${where} ORDER BY id`;
  },
};
