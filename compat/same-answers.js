// node compat/same-answers.js compare.json prints both counts for GITHUB_OUTPUT.
// Without a file it renders COUNTS as SVG, even if the comparison job never ran.
const fs = require('fs');
const { svg } = require('./headline');
const target = require('./mysql-versions.json').find(v => v.role === 'target');
const natural = n => Number.isSafeInteger(n) && n >= 0;

function counts(report, expected = require('./compare').parts.map(p => p.name)) {
  const remaining = new Set(expected);
  if (!report || report.incomplete || !Array.isArray(report.parts) || !Array.isArray(report.new) ||
      !report.open || typeof report.open !== 'object' || Array.isArray(report.open)) return null;
  let total = 0, fresh = 0, faults = 0;
  for (const p of report.parts) {
    if (!remaining.delete(p?.part) || !natural(p.statements) || !p.statements || !natural(p.new) || p.new > p.statements) return null;
    total += p.statements;
    fresh += p.new;
  }
  for (const f of Object.values(report.open)) {
    if (!natural(f?.count)) return null;
    faults += f.count;
  }
  if (remaining.size || fresh !== report.new.length || !natural(total) || fresh + faults > total) return null;
  return { same: total - fresh - faults, total };
}

function badge(measured) {
  const label = 'Same answers as MySQL ' + target.version;
  const { same, total } = measured || {};
  if (!natural(same) || !natural(total) || !total || same > total)
    return svg({ label, text: 'not measured', color: '#6e7781' });
  const tenths = Number(1000n * BigInt(same) / BigInt(total));
  // Same thresholds as scripts/sequelize-suite.py.
  const color = tenths < 900 ? '#b42318' : tenths < 950 ? '#bc4c00' : tenths < 990 ? '#b78900' : '#1a7f37';
  return svg({ label, color, text: `${(tenths / 10).toFixed(1)} % of ${total.toLocaleString('en-US')} random statements` });
}

module.exports = { counts, badge };
if (require.main === module) {
  const file = process.argv[2];
  let data;
  try { data = JSON.parse(file ? fs.readFileSync(file, 'utf8') : process.env.COUNTS); }
  catch { console.error('No complete comparison result'); }
  if (file) console.log('counts=' + JSON.stringify(counts(data)));
  else process.stdout.write(badge(data));
}
