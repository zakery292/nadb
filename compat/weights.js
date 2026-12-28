// Writes crates/nadb-sql/src/weights/*.txt: what each character weighs in
// MySQL's collations, asked from a MySQL 8.0 with WEIGHT_STRING().
//   MYSQL_PWD=... node compat/weights.js 127.0.0.1:3306 [--user root]
// (docs/10 has how nadb makes keys of them.)
const fs = require('fs'), path = require('path');
const OUT = path.join(__dirname, '../crates/nadb-sql/src/weights');
const arg = (n, d) => { const i = process.argv.indexOf(n); return i < 0 ? d : process.argv[i + 1]; };
const quads = (h) => h.match(/.{4}/g) || [];
const hex = (n) => n.toString(16);

/** [character, weights in hex] of all that a character set can hold. */
async function dump(c, collation) {
  const latin = collation.startsWith('latin1'), out = [];
  // (Planes 4 to 13 have no character, and weigh what the rules below say.)
  for (const plane of latin ? [0] : [0, 1, 2, 3, 14, 15, 16]) {
    const from = plane * 0x10000, text = latin ? 'CONVERT(CHAR(n) USING latin1)' : 'CONVERT(CHAR(n USING utf32) USING utf8mb4)';
    const [rows] = await c.query({ rowsAsArray: true, sql: `WITH RECURSIVE s(n) AS (SELECT ${from} UNION ALL SELECT n+1 FROM s WHERE n<${from + (latin ? 255 : 0xffff)}) SELECT n, HEX(WEIGHT_STRING(${text} COLLATE ${collation})) FROM s WHERE n NOT BETWEEN 0xD800 AND 0xDFFF` });
    for (const [n, w] of rows) out.push([n, w || '']);
  }
  return out;
}

/** The weights that need no table: of a CJK sign or a place without a character. */
const byRule = (n, w) => w.length === 8 && w >= 'FB40' && w < 'FC00' && (parseInt(w.slice(0, 4), 16) & 0x3f) === n >> 15 && parseInt(w.slice(4), 16) === ((n & 0x7fff) | 0x8000);
/** Which of them are a CJK sign: `!FB40 4e00-9fd5 ...`, `!FB80 ...`; all others are FBC0. */
function groups(rows) {
  const by = { FB4: [], FB8: [] };
  for (const [n, w] of rows) {
    const list = by[w.slice(0, 3)];
    if (!list || !byRule(n, w.slice(0, 8))) continue;
    const last = list[list.length - 1];
    if (last && last[1] === n - 1) last[1] = n; else list.push([n, n]);
  }
  return Object.entries(by).map(([k, l]) => `!${k}0 ` + l.map((r) => r.map(hex).join('-')).join(' '));
}

/** Lines `from[+n|=n] weights`: +n: this many characters, the last weight one more each; =n: all the same. */
function runs(list) {
  const lines = [];
  let cur = null;
  const end = () => cur && lines.push(hex(cur.from) + (cur.n > 1 ? (cur.step ? '+' : '=') + hex(cur.n) : '') + (cur.w ? ' ' + cur.w : ''));
  for (const [n, w] of list) {
    const next = (step) => (step && /^[0-9A-F]{4}$/.test(cur.w) ? (parseInt(cur.w, 16) + cur.n * step).toString(16).toUpperCase().padStart(4, '0') : step ? null : cur.w);
    if (cur && n === cur.from + cur.n && (cur.step === undefined || cur.step === 0) && w === next(0)) { cur.step = 0; cur.n++; continue; }
    if (cur && n === cur.from + cur.n && (cur.step === undefined || cur.step === 1) && w === next(1)) { cur.step = 1; cur.n++; continue; }
    end();
    cur = { from: n, n: 1, w };
  }
  end();
  return lines;
}

/** utf8mb4_0900_*: three levels, `first/second/third`; a level is left out where each part has its usual weight. */
function levels(rows) {
  const split = (w) => { const l = [[], [], []]; let i = 0; for (const q of quads(w)) if (q === '0000') i++; else l[i].push(q); return l; };
  const all = new Map(rows.map(([n, w]) => [n, split(w)]));
  const out = [];
  for (const [n, l] of all) {
    const usual = (i, v) => l[i].every((x) => x === v);
    if (usual(1, '0020') && usual(2, '0002') && l[1].length === 1 && byRule(n, l[0].join(''))) continue;
    if (n >= 0xac00 && n <= 0xd7a3) {
      const s = n - 0xac00, parts = [0x1100 + Math.floor(s / 588), 0x1161 + Math.floor((s % 588) / 28), ...(s % 28 ? [0x11a7 + (s % 28)] : [])].map((c) => all.get(c));
      if ([0, 1, 2].every((i) => l[i].join('') === parts.map((p) => p[i].join('')).join(''))) continue;
    }
    // (A pair FB40 9234 is one part.)
    const parts = l[0].filter((q) => !(q >= 'FB40' && q < 'FC00')).length;
    let t = l[0].join('');
    const short = (a, k) => a.map((q) => q.slice(-k)).join('');
    if (l[1].length !== l[2].length || l[2].some((q) => q > '00FF') || l[1].some((q) => q > '0FFF')) throw new Error(`U+${hex(n)}: ${l}`);
    const second = !(usual(1, '0020') && l[1].length === parts), third = !usual(2, '0002');
    if (second || third) t += '/' + (second ? short(l[1], 3) : '');
    if (third) t += '/' + short(l[2], 2);
    out.push([n, t]);
  }
  return [...groups(rows), ...runs(out)];
}

const simple = (rows) => [...groups(rows), ...runs(rows.filter(([n, w]) => !byRule(n, w) && !(n > 0xffff && w === 'FFFD')))];
const same = (rows) => runs(rows.filter(([n, w]) => parseInt(w, 16) !== n && !(n > 0xffff && w === 'FFFD')));
const FILES = { '0900': ['utf8mb4_0900_as_cs', levels], unicode: ['utf8mb4_unicode_ci', simple], unicode_520: ['utf8mb4_unicode_520_ci', simple], general: ['utf8mb4_general_ci', same], latin1_swedish: ['latin1_swedish_ci', (r) => runs(r)] };

(async () => {
  const from = arg('--from'), [host, port] = (process.argv[2] || '127.0.0.1:3306').split(':');
  const c = from ? null : await require('mysql2/promise').createConnection({ host, port: Number(port), user: arg('--user', 'root'), password: process.env.MYSQL_PWD, charset: 'utf8mb4' });
  if (c) await c.query('SET SESSION cte_max_recursion_depth=70000');
  fs.mkdirSync(OUT, { recursive: true });
  for (const [name, [collation, how]] of Object.entries(FILES)) {
    const rows = from ? fs.readFileSync(path.join(from, collation + '.txt'), 'utf8').trim().split('\n').map((l) => { const [n, w] = l.split(' '); return [parseInt(n, 16), w || '']; }) : await dump(c, collation);
    const lines = how(rows);
    fs.writeFileSync(path.join(OUT, name + '.txt'), lines.join('\n') + '\n');
    console.log(name, lines.length, 'lines', fs.statSync(path.join(OUT, name + '.txt')).size, 'bytes');
  }
  if (c) await c.end();
})();
