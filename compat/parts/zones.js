// TIMESTAMP in a named time zone, near the hours that are twice and those
// that are missing. Both servers need their zone tables (`nadb zones`,
// mysql_tzinfo_to_sql); without them all is refused by both.
//
// With an index on a TIMESTAMP, MySQL finds other rows of the later hour than
// without one: so `za`, which has rows there, has none, and `zb` has none
// there.
const ZONES = { 'Europe/London': [['2026-10-25', 1], ['2026-03-29', 1]], 'America/New_York': [['2026-11-01', 1], ['2026-03-08', 2]], 'Australia/Lord_Howe': [['2026-04-05', 1], ['2026-10-04', 2]], 'America/Sao_Paulo': [['2018-02-17', 23], ['2018-11-04', 0]] };
const two = (n) => String(n).padStart(2, '0');
module.exports = {
  name: 'zones', about: 'SET time_zone and CONVERT_TZ with names, near changes of the clock', perRound: 14, tables: ['za', 'zb'],
  setup(r) {
    this.zone = r.pick(Object.keys(ZONES));
    // Seconds of UTC around the changes; `later`: in the hour that is twice, too.
    const secs = { 'Europe/London': [1792886400, 1774742400], 'America/New_York': [1793505600, 1772949600], 'Australia/Lord_Howe': [1775309400, 1791037800], 'America/Sao_Paulo': [1518915600, 1541296800] }[this.zone];
    const row = (i, later) => { const s = secs[later ? r.below(2) : 1] + r.below(16) * 900 + r.pick([0, 0, 0, 1, 899]); return `(${i},FROM_UNIXTIME(${s}),FROM_UNIXTIME(${s + 900 * r.below(3)}.5),${r.below(3)})`; };
    const rows = (later) => Array.from({ length: 12 }, (_, i) => row(i + 1, later)).join(',');
    const cols = '(id INT PRIMARY KEY, ts TIMESTAMP NULL, t3 TIMESTAMP(3) NULL, x INT, dt DATETIME';
    return ["SET time_zone='+00:00'", `CREATE TABLE za ${cols})`, `CREATE TABLE zb ${cols}, KEY (ts), KEY (x, t3))`,
      `INSERT INTO za (id,ts,t3,x) VALUES ${rows(true)}`, `INSERT INTO zb (id,ts,t3,x) VALUES ${rows(false)}`, 'UPDATE za SET dt=ts', 'UPDATE zb SET dt=ts'];
  },
  next(r, i) {
    if (i === 0) return { sql: `SET time_zone='${this.zone}'`, after: [] }; // (`after`: a repeat needs it, too)
    const time = () => { const [d, h] = r.pick(ZONES[this.zone]); return `${d} ${two((h + r.below(3)) % 24)}:${r.pick(['00', '15', '30', '45'])}:${r.pick(['00', '00', '01', '59'])}`; };
    const at = () => `'${time()}'`, t = () => r.pick(['za', 'zb']), c = () => r.pick(['ts', 't3']), op = () => r.pick(['<', '<=', '>', '>=']);
    const other = () => r.pick([...Object.keys(ZONES), 'UTC', '+05:30', 'Asia/Kolkata']);
    const cond = (c) => r.pick([`${c}${op()}${at()}`, `${c}>=${at()} AND ${c}<${at()}`, `${c} BETWEEN ${at()} AND ${at()}`, `${c}${op()}'${time().slice(0, 10)}'`, `DATE(${c})='${time().slice(0, 10)}'`, `x=${r.below(3)} AND ${c}${op()}${at()}`]);
    const back = (t) => [`SELECT id, UNIX_TIMESTAMP(ts) a, UNIX_TIMESTAMP(t3) b, x FROM ${t} ORDER BY id`];
    const T = t(), C = c();
    return r.one(
      () => ({ sql: `SELECT id, ${C}, UNIX_TIMESTAMP(${C}) u, HOUR(${C}) h, dt FROM ${T} ORDER BY id` }),
      () => ({ sql: `SELECT id, ${C} FROM ${T} WHERE ${cond(C)} ORDER BY id` }),
      () => ({ sql: `SELECT id, ${C} FROM zb WHERE ${cond(C)} ORDER BY ${C}, id LIMIT ${1 + r.below(5)}` }),
      () => ({ sql: `SELECT id, ${C} FROM ${T} ORDER BY ${C} ${r.pick(['', 'DESC'])}, id LIMIT ${1 + r.below(8)}` }),
      () => ({ sql: `SELECT id, ROW_NUMBER() OVER (ORDER BY ${C}, id) n FROM ${T} ORDER BY id` }),
      () => ({ sql: `SELECT ${C} a, COUNT(*) n, SUM(id) s FROM ${T} GROUP BY ${C} ORDER BY 1` }),
      () => ({ sql: `SELECT id, CONVERT_TZ(${r.pick([C, 'dt', at()])},'${r.pick([this.zone, other()])}','${other()}') z FROM ${T} ORDER BY id` }),
      () => ({ sql: `SELECT UNIX_TIMESTAMP(${at()}) a, CONVERT_TZ(${at()},'${this.zone}','${other()}') b, CAST('${time()}+00:00' AS DATETIME) c, FROM_UNIXTIME(UNIX_TIMESTAMP(${at()})) d` }),
      () => ({ sql: `SELECT a.id, b.id j FROM zb a JOIN zb b ON a.ts=b.${r.pick(['ts', 't3', 'dt'])} ORDER BY 1, 2` }),
      () => ({ sql: `SELECT id, (SELECT COUNT(*) FROM zb WHERE zb.ts${op()}za.dt) n FROM za ORDER BY id` }),
      () => ({ sql: `UPDATE ${T} SET x=x+1 WHERE ${cond(C)}`, after: back(T) }),
      () => ({ sql: `UPDATE za SET ts=${r.pick(['ts', at(), 'ts + INTERVAL 15 MINUTE', 't3'])}, x=9 WHERE id=${1 + r.below(12)}`, after: back('za') }),
      () => ({ sql: `INSERT INTO za (id,ts,t3) VALUES (${20 + i},${r.pick([at(), `'${time()}+00:00'`])},${at()})`, after: back('za') }),
      () => ({ sql: `INSERT IGNORE INTO za (id,ts,x) VALUES (${20 + i},${at()},1)`, after: back('za') }),
      () => ({ sql: `DELETE FROM ${T} WHERE ${cond(C)} AND id<4`, after: back(T) }));
  },
};
