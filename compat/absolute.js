// Compare full cases and individual answers. Refusal codes may differ
// across servers. A row that one server refuses still counts as an answer.
const fs = require('fs');
const refusal = x => /^(?:CREATE )?E\d+$/.test(x);
function same(x, y) {
  if ([x, y].some(v => /^(?:CREATE )?E1461$/.test(v))) throw Error('prepared statement limit (1461)');
  return x === y || refusal(x) && refusal(y);
}
function record(report, group, side, result, mysql, deletion = false) {
  const counts = (report[group] ??= {})[side] ??= {
    cases: 0, differ: 0, answers: 0, unequal: 0, tooMany: 0, tooFew: 0, refuses: 0, runs: 0,
  };
  counts.cases++;
  const n = Math.max(result.length, mysql.length);
  const at = (a, i) => a.length === 1 && refusal(a[0]) ? a[0] : a[i];
  let differs = result.length !== mysql.length;
  counts.answers += n;
  for (let i = 0; i < n; i++) {
    if (!same(at(result, i), at(mysql, i))) {
      differs = true;
      counts.unequal++;
    }
  }
  if (!differs) return;
  counts.differ++;
  if (!deletion) return;
  const rows = result => {
    const value = result.split('|')[0];
    return value.startsWith('left ') ? value.slice(5).split(',').filter(Boolean) : [...value];
  };
  if (refusal(result[0])) counts.refuses++;
  else if (refusal(mysql[0])) counts.runs++;
  else {
    // A different set of the same size can still lose a row.
    const left = rows(result[0]);
    if (rows(mysql[0]).some(id => !left.includes(id))) counts.tooMany++;
    else counts.tooFew++;
  }
}
function describe(report) {
  return Object.keys(report).sort().map(group => {
    const show = side => {
      const c = report[group][side];
      let line = side + ' differs from MySQL: ' + c.differ + ' of ' + c.cases + ' cases (' + c.unequal + ' of ' + c.answers + ' answers)';
      if (/ (d|kept DELETE)$/.test(group)) line += ', too many ' + c.tooMany + ', too few ' + c.tooFew +
        ', refuses ' + c.refuses + ', runs where refused ' + c.runs;
      return line;
    };
    return group + ' ' + show('OLD') + ' / ' + show('NEW');
  }).join(' | ');
}
function publish(report, log = console.log) {
  if (process.env.GATE_REPORT) fs.writeFileSync(process.env.GATE_REPORT, JSON.stringify(report));
  log(describe(report));
}
module.exports = { refusal, same, record, publish, describe };

if (require.main === module) {
  try {
    const total = {};
    for (const file of process.argv.slice(2)) {
      for (const [group, sides] of Object.entries(JSON.parse(fs.readFileSync(file)))) {
        for (const [side, values] of Object.entries(sides)) {
          const all = (total[group] ??= {})[side] ??= {};
          for (const [k, v] of Object.entries(values)) all[k] = (all[k] || 0) + v;
        }
      }
    }
    if (!Object.keys(total).length) throw Error('missing totals');
    console.log(describe(total));
  } catch (e) {
    console.error('NOT MEASURED:', e.message);
    process.exitCode = 2;
  }
}
