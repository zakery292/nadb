// The AI-generated queries as one number: how many of the 26,214 strict DELETEs of
// not-worse.txt are answered otherwise than by MySQL, beside the number in
// made-up.json. A report: no benchmark, and it fails nothing (AI-GENERATED-QUERIES.md).
//   node compat/made-up.js TOTALS...   (the GATE_REPORT files of not-worse.js)
const fs = require('fs');

function line(reports, held) {
  let cases = 0, wrong = 0;
  for (const r of reports) { const d = r['strict d']?.NEW; if (d) { cases += d.cases; wrong += d.differ; } }
  if (cases !== held.queries) return `AI-generated queries, not a benchmark: not measured (${cases} of ${held.queries})`;
  const by = wrong - held.wrong;
  return `AI-generated queries, not a benchmark: ${wrong} of ${cases} unlike MySQL, ${by > 0 ? `${by} WORSE than` : by < 0 ? `${-by} better than` : 'the same as'} on file (${held.wrong}). See compat/AI-GENERATED-QUERIES.md`;
}

module.exports = { line };
if (require.main === module) console.log(line(process.argv.slice(2).map(f => JSON.parse(fs.readFileSync(f))), require('./made-up.json')));
