// Three scorecards that are never added up, from one run of not-worse.js against several versions of MySQL:
//   correctness    nadb beside the primary version. Cases the versions answer differently are DISPUTED: counted apart,
//                  neither right nor wrong, until somebody has read the manual (compat/disputed.md).
//   compatibility  nadb beside each older version, whatever the primary says.
//   regression     nadb beside the older nadb: what was right before and is not now.
//   node compat/scorecard.js score.0 score.1 ...
const fs = require('fs');
const { same } = require('./absolute');
const lists = (a, b) => a.length === b.length && a.every((x, i) => same(x, b[i]));
const add = (o, k, n = 1) => { o[k] = (o[k] || 0) + n; };

/// One case of the kind `of` (writes or reads); `mysql` is a Map of version to answer, the primary version first.
function judge(score, of, old, now, mysql, equal = lists) {
  const [primary, ...others] = mysql.keys();
  const card = (name) => ((score[name] ??= {})[of] ??= {});
  score.primary ??= primary;
  const disputed = others.some(v => !equal(mysql.get(v), mysql.get(primary)));
  const c = card('correctness');
  add(c, 'cases');
  if (disputed) {
    add(c, 'disputed');
    const as = [...mysql.keys()].filter(v => equal(now, mysql.get(v)));
    add(c, 'disputed: nadb as ' + (as.join(' and ') || 'none of them'));
  } else add(c, equal(now, mysql.get(primary)) ? 'right' : 'wrong');
  for (const v of others) {
    const o = card('compatibility ' + v);
    add(o, 'cases'); add(o, equal(now, mysql.get(v)) ? 'same' : 'different');
  }
  const r = card('regression'), before = equal(old, mysql.get(primary)), after = equal(now, mysql.get(primary));
  add(r, 'cases');
  if (disputed) { if (!equal(old, now)) add(r, 'changed where disputed'); }
  else if (before && !after) add(r, 'lost');
  else if (!before && after) add(r, 'gained');
  return disputed;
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
/// Scores of all cases, into GATE_SCORE; every disputed case with all answers, one JSON a line, into GATE_DISPUTED.
/// `cases` yields [name, of, old, new, Map of version to answer]. Returns the names of the disputed ones.
function publish(cases, equal = lists, show = x => x) {
  const score = {}, names = new Set(), lines = [];
  for (const [name, of, old, now, mysql] of cases) {
    if (!judge(score, of, old, now, mysql, equal)) continue;
    names.add(name);
    const line = { name, mysql: {}, nadb: show(now), 'nadb 0.1.0': show(old) };
    for (const [v, answer] of mysql) line.mysql[v] = show(answer);
    lines.push(JSON.stringify(line) + '\n');
  }
  if (process.env.GATE_SCORE) fs.writeFileSync(process.env.GATE_SCORE, JSON.stringify(score));
  if (process.env.GATE_DISPUTED) fs.writeFileSync(process.env.GATE_DISPUTED, lines.join(''));
  return names;
}
function combine(scores) {
  const total = {};
  for (const s of scores) for (const [card, kinds] of Object.entries(s)) {
    if (card === 'primary') { if ((total.primary ??= kinds) !== kinds) throw Error('different primary versions'); continue; }
    for (const [of, values] of Object.entries(kinds)) for (const [k, n] of Object.entries(values)) add((total[card] ??= {})[of] ??= {}, k, n);
  }
  if (!total.primary) throw Error('missing scores');
  return total;
}
function describe(total) {
  const lines = [];
  for (const [card, kinds] of Object.entries(total)) {
    if (card === 'primary') continue;
    lines.push(card === 'correctness' ? `correctness, MySQL ${total.primary}` : card === 'regression' ? 'regression, nadb 0.1.0' : card.replace(' ', ', MySQL '));
    for (const of of Object.keys(kinds).sort()) {
      const { cases, ...rest } = kinds[of];
      lines.push(`  ${of}: ${cases} cases` + Object.keys(rest).sort().map(k => `, ${k} ${rest[k]}`).join(''));
    }
  }
  return lines.join('\n');
}
module.exports = { judge, combine, describe, versions, publish };
if (require.main === module) {
  try { console.log(describe(combine(process.argv.slice(2).map(f => JSON.parse(fs.readFileSync(f)))))); }
  catch (e) { console.error('NOT MEASURED:', e.message); process.exitCode = 2; }
}
