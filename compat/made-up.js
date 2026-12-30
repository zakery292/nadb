// The made-up queries as one number: how many of the 26,214 strict DELETEs of
// not-worse.txt are answered otherwise than by MySQL, beside the number in
// made-up.json. A report: it is no standard and fails nothing (doc 00).
//   node compat/made-up.js TOTALS...   (the GATE_REPORT files of not-worse.js)
const fs = require('fs');

function line(reports, held) {
  let cases = 0, wrong = 0;
  for (const r of reports) { const d = r['strict d']?.NEW; if (d) { cases += d.cases; wrong += d.differ; } }
  if (cases !== held.queries) return `made-up queries: not measured (${cases} of ${held.queries})`;
  const by = wrong - held.wrong;
  return `made-up queries: ${wrong} of ${cases} wrong, ${by > 0 ? `${by} WORSE than` : by < 0 ? `${-by} better than` : 'the same as'} on file (${held.wrong}). Only a report.`;
}

module.exports = { line };
if (require.main === module) console.log(line(process.argv.slice(2).map(f => JSON.parse(fs.readFileSync(f))), require('./made-up.json')));
