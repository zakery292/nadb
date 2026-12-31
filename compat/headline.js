// The headline of the front page: the result of the last nightly run of the public suite, as a small picture.
//   node compat/headline.js COMMIT OUT.svg PARTS OUTPUT...     (OUTPUT: what public-suite.sh printed on each machine)
// A machine without a result makes it "not measured", never a smaller number that looks whole.
const fs = require('fs');

function headline(texts, parts, commit, day) {
  const got = texts.flatMap((t) => t.split('\n')).filter((l) => l.startsWith('public suite ')).map((l) => JSON.parse(l.slice(13)));
  const sum = (k) => got.reduce((n, x) => n + x[k], 0), n = (x) => x.toLocaleString('en-US');
  const whole = got.length === parts && new Set(got.map((x) => x.part)).size === parts, wrong = sum('wrong');
  return { good: whole && !wrong, text: `${!whole ? `not measured (${got.length} of ${parts} machines)` : `${n(sum('queries'))} queries, ${n(wrong)} wrong`} · ${day} · ${commit.slice(0, 7)}` };
}
function svg({ good, text, label = 'Public SQL suite (sqllogictest)', color = good ? '#1a7f37' : '#b42318' }) {
  const w = (s) => Math.round(s.length * 6.6 + 16), a = w(label), b = w(text);
  const say = (x, len, s, dark = false) => `<text x="${x}" y="15" textLength="${len}"${dark ? ' fill="#111"' : ''}>${s}</text>`;
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${a + b}" height="22" role="img" aria-label="${label}: ${text}"><title>${label}: ${text}</title>` +
    `<rect width="${a}" height="22" fill="#444"/><rect x="${a}" width="${b}" height="22" fill="${color}"/>` +
    `<g fill="#fff" font-family="Verdana,DejaVu Sans,sans-serif" font-size="11">${say(8, a - 16, label)}${say(a + 8, b - 16, text, color === '#b78900')}</g></svg>\n`;
}

module.exports = { headline, svg };
if (require.main === module) {
  const [commit, out, parts, ...files] = process.argv.slice(2), h = headline(files.filter((f) => fs.existsSync(f)).map((f) => fs.readFileSync(f, 'utf8')), +parts, commit, new Date().toISOString().slice(0, 10));
  fs.writeFileSync(out, svg(h)); console.log(h.text);
}
