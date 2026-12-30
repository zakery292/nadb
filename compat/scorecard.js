// One target and a scoreboard, from one run of not-worse.js, value-order.js or oneof-check.js:
//   target      nadb beside the pinned version of MySQL (the first of mysql-versions.json): what we repair to.
//   older       nadb beside each older version: green or red, for information. Nothing is repaired for them, nothing fails.
//   regression  what nadb 0.1.0 answered as the target does and this nadb does not, and the other way round.
//   node compat/scorecard.js score.0 score.1 ...
const fs = require('fs');
const { same } = require('./absolute');
const lists = (a, b) => a.length === b.length && a.every((x, i) => same(x, b[i]));
const add = (o, k, n = 1) => { o[k] = (o[k] || 0) + n; };

/// One case of the kind `of` (writes or reads); `mysql` is a Map of version to answer, the target first.
/// Says whether the versions of MySQL differ.
function judge(score, of, old, now, mysql, equal = lists) {
  const [target, ...older] = mysql.keys();
  score.target ??= target;
  const count = (name, same) => {
    const c = ((score[name] ??= {})[of] ??= {});
    add(c, 'cases'); add(c, same ? 'same' : 'different');
  };
  const before = equal(old, mysql.get(target)), after = equal(now, mysql.get(target));
  count(target, after);
  for (const v of older) count(v, equal(now, mysql.get(v)));
  const r = ((score.regression ??= {})[of] ??= {});
  add(r, 'cases');
  if (before && !after) add(r, 'lost');
  if (!before && after) add(r, 'gained');
  return older.some(v => !equal(mysql.get(v), mysql.get(target)));
}
/// The servers behind "3306" or "3306,3307,3308": Map of version to port. Several have to be the pinned ones, in their order.
async function versions(ports) {
  const list = String(ports).split(',').map(Number), found = new Map();
  if (!list.length || new Set(list).size !== list.length || list.some(p => !Number.isInteger(p) || p < 1 || p > 65535)) throw Error('supply the port of MySQL, or several with commas');
  if (list.length === 1) return found.set('MySQL', list[0]);
  for (const port of list) {
    const c = await require('mysql2/promise').createConnection({ host: '127.0.0.1', port, user: 'root' });
    try {
      const [[{ v }]] = await c.query('SELECT VERSION() v');
      if (/nadb/i.test(v) || !/^(8\.[04]|9)\./.test(v)) throw Error('unexpected MySQL version ' + v);
      found.set(v, port);
    } finally { await c.end(); }
  }
  const pinned = require('./mysql-versions.json').map(x => x.version).join();
  if ([...found.keys()].join() !== pinned) throw Error(`found MySQL ${[...found.keys()]}, pinned are ${pinned}`);
  return found;
}
/// Scores of all cases, into GATE_SCORE; where the versions differ, all answers, one JSON a line, into GATE_VERSIONS.
/// `cases` yields [name, of, old, new, Map of version to answer].
function publish(cases, equal = lists, show = x => x) {
  const score = {}, lines = [];
  for (const [name, of, old, now, mysql] of cases) {
    if (!judge(score, of, old, now, mysql, equal)) continue;
    const line = { name, mysql: {}, nadb: show(now), 'nadb 0.1.0': show(old) };
    for (const [v, answer] of mysql) line.mysql[v] = show(answer);
    lines.push(JSON.stringify(line) + '\n');
  }
  if (process.env.GATE_SCORE) fs.writeFileSync(process.env.GATE_SCORE, JSON.stringify(score));
  if (process.env.GATE_VERSIONS) fs.writeFileSync(process.env.GATE_VERSIONS, lines.join(''));
}
function combine(scores) {
  const total = {};
  for (const s of scores) for (const [name, kinds] of Object.entries(s)) {
    if (name === 'target') { if ((total.target ??= kinds) !== kinds) throw Error('different targets'); continue; }
    for (const [of, values] of Object.entries(kinds)) for (const [k, n] of Object.entries(values)) add((total[name] ??= {})[of] ??= {}, k, n);
  }
  if (!total.target) throw Error('missing scores');
  return total;
}
function describe(total) {
  const lines = [];
  for (const [name, kinds] of Object.entries(total)) {
    if (name === 'target') continue;
    const all = Object.keys(kinds).sort(), n = (of, k) => kinds[of][k] || 0;
    if (name === 'regression') {
      lines.push(`since nadb 0.1.0, by MySQL ${total.target}: ` + all.map(of => `${of} ${n(of, 'gained')} more right, ${n(of, 'lost')} no longer right`).join('; '));
      continue;
    }
    const green = all.every(of => !n(of, 'different'));
    lines.push(`${green ? 'GREEN' : 'RED  '} MySQL ${name}${name === total.target ? ' (the target)' : ''}: ` +
      all.map(of => `${of} ${n(of, 'different')} of ${n(of, 'cases')} different`).join('; '));
  }
  return lines.join('\n');
}
module.exports = { judge, combine, describe, versions, publish };
if (require.main === module) {
  try { console.log(describe(combine(process.argv.slice(2).map(f => JSON.parse(fs.readFileSync(f)))))); }
  catch (e) { console.error('NOT MEASURED:', e.message); process.exitCode = 2; }
}
