// TIMESTAMPs joined, looked for in subqueries, grouped and summed up in a
// named time zone, in the hour that is there twice (P286). MySQL has another
// answer there for each plan it may choose; nadb has one: two TIMESTAMPs are
// the same if they are the same moment, all else is what the clock says
// (docs/10), also next to a time written in the statement (P302). Its differences are named in known.js only where MySQL gives
// nadb's answer when it is asked for moments, or without its keys.
const START = { 'Europe/London': 1792886400, 'America/New_York': 1793505600, 'Australia/Lord_Howe': 1775309400 };
module.exports = {
  name: 'moments', about: 'joins, subqueries, groups and ends of TIMESTAMPs in the hour that is twice', perRound: 16, tables: ['mn', 'mi', 'mg'],
  setup(r) {
    this.zone = r.pick(Object.keys(START));
    const at = () => `FROM_UNIXTIME(${START[this.zone] + r.below(16) * 900})`;
    const rows = Array.from({ length: 24 }, (_, i) => `(${i + 1},${r.below(3)},${r.below(8) ? at() : 'NULL'},${at()})`).join(',');
    const cols = '(id INT PRIMARY KEY, g INT, ts TIMESTAMP NULL, t3 TIMESTAMP(3) NULL, dt DATETIME';
    const names = ['mn', 'mi', 'mg'], down = () => r.pick(['', ' DESC']), keys = ['', `, KEY (ts${down()}), KEY (dt${down()})`, `, KEY (g${down()}, ts${down()}), KEY (t3${down()})`];
    // (`dt` is what the clock says.)
    return ["SET time_zone='+00:00'", ...names.flatMap((t, i) => [`CREATE TABLE ${t} ${cols}${keys[i]})`, `INSERT INTO ${t} (id,g,ts,t3) VALUES ${rows}`]), `SET time_zone='${this.zone}'`, ...names.map((t) => `UPDATE ${t} SET dt=ts`), "SET time_zone='+00:00'"];
  },
  next(r, i) {
    if (i === 0) return { sql: `SET time_zone='${this.zone}'`, after: [] };
    const t = () => r.pick(this.tables), c = () => r.pick(['ts', 'ts', 't3']), few = (a) => `${a}.id%${2 + r.below(3)}=0`;
    const [A, B] = [t(), t()], op = () => r.pick(['<', '<=', '>', '>=', '<>']);
    // A time as it is written, near the hour that is twice.
    const D = { 'Europe/London': '2026-10-25', 'America/New_York': '2026-11-01', 'Australia/Lord_Howe': '2026-04-05' }[this.zone];
    const at = () => `'${D} 0${r.below(4)}:${r.pick(['00', '15', '30', '45'])}:00'`, C = c();
    const said = () => r.pick([`${C}=${at()}`, `${C}=${at()}`, `${C} IN (${at()}, ${at()})`, `${C} BETWEEN ${at()} AND ${at()}`, `${C}${op()}${at()}`, `${C}>=${at()} AND ${C}<${at()}`]);
    const cond = () => r.pick(['', 'g=1 AND ', 'g IN (0, 2) AND ']) + said();
    if (r.below(3) === 0) return r.one(
      () => ({ sql: `SELECT id, ${C} FROM ${A} WHERE ${cond()} ORDER BY id` }),
      () => ({ sql: `SELECT ${C} FROM ${A} WHERE ${cond()} ORDER BY ${C} LIMIT ${1 + r.below(5)}` }),
      () => ({ sql: `SELECT COUNT(*) n, MAX(${C}) x, MIN(${C}) y, COUNT(DISTINCT ${C}) d FROM ${A} WHERE ${cond()}` }),
      () => ({ sql: `SELECT g, COUNT(*) n, MAX(${C}) x, MIN(${C}) y FROM ${A} WHERE ${cond()} GROUP BY g ORDER BY g` }));
    return r.one(
      () => ({ sql: `SELECT a.id, b.id j FROM ${A} a JOIN ${B} b ON a.${c()}=b.${c()} ORDER BY 1, 2` }),
      () => ({ sql: `SELECT a.id, b.id j FROM ${A} a JOIN ${B} b ON a.g=b.g AND a.ts${r.pick(['=', '<=>'])}b.ts ORDER BY 1, 2` }),
      () => ({ sql: `SELECT a.id, b.id j FROM ${A} a LEFT JOIN ${B} b ON a.${c()}=b.${c()} AND ${few('b')} ORDER BY 1, 2` }),
      () => ({ sql: `SELECT a.id, b.id j FROM ${A} a JOIN ${B} b ON a.dt=b.ts WHERE ${few('a')} ORDER BY 1, 2` }),
      () => ({ sql: `SELECT a.id, b.id j FROM ${A} a JOIN ${B} b ON b.ts${op()}a.${r.pick(['ts', 'dt'])} WHERE ${few('a')} ORDER BY 1, 2` }),
      () => ({ sql: `SELECT id FROM ${A} a WHERE ts ${r.pick(['', 'NOT '])}IN (SELECT ${c()} FROM ${B} b WHERE ${few('b')} AND b.ts IS NOT NULL) ORDER BY id` }),
      () => ({ sql: `SELECT id FROM ${A} a WHERE (g, ts) IN (SELECT g, ts FROM ${B} b WHERE ${few('b')}) ORDER BY id` }),
      () => ({ sql: `SELECT id FROM ${A} a WHERE ${r.pick(['', 'NOT '])}EXISTS (SELECT 1 FROM ${B} b WHERE b.${c()}=a.${c()} AND ${few('b')}) ORDER BY id` }),
      () => ({ sql: `SELECT id, (SELECT COUNT(*) FROM ${B} b WHERE b.ts=a.${r.pick(['ts', 'dt'])}) n FROM ${A} a ORDER BY id` }),
      () => ({ sql: `SELECT COUNT(DISTINCT ts) n, COUNT(DISTINCT g, ts) m FROM ${A} a WHERE ${few('a')}` }),
      () => ({ sql: `SELECT g, COUNT(DISTINCT ts) n FROM ${A} GROUP BY g ORDER BY g` }),
      () => ({ sql: `SELECT g, MAX(ts) x, MIN(ts) y FROM ${A} GROUP BY g ORDER BY g` }),
      () => ({ sql: `SELECT g, MAX(ts) x, MIN(ts) y FROM ${A} a WHERE ${few('a')} GROUP BY g ORDER BY g` }),
      () => ({ sql: `SELECT ts, COUNT(*) n, SUM(id) s FROM ${A} GROUP BY ts ORDER BY 1` }),
      () => ({ sql: `SELECT COUNT(*) n FROM (SELECT DISTINCT g, ts FROM ${A}) d` }),
      () => ({ sql: `SELECT id, COUNT(*) OVER (PARTITION BY ts) n FROM ${A} ORDER BY id` }),
      () => ({ sql: `SELECT MAX(ts) x, MIN(ts) y FROM ${A} a WHERE ${r.pick(['g=1', 'id>3', few('a')])}` }));
  },
};
