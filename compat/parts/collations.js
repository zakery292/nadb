// Texts under every collation nadb has: signs, accents, letters of other
// scripts, characters without weight, tabs and spaces at the end; with and
// without an index, in WHERE, ORDER BY, GROUP BY, joins, IN, LIKE and unique
// keys; what collations meet, and the connection's own.
const C = {
  a: 'utf8mb4_0900_ai_ci', s: 'utf8mb4_0900_as_ci', c: 'utf8mb4_0900_as_cs', z: 'utf8mb4_0900_bin', u: 'utf8mb4_unicode_ci', v: 'utf8mb4_unicode_520_ci', g: 'utf8mb4_general_ci', b: 'utf8mb4_bin',
  m: 'utf8mb3_general_ci', n: 'utf8mb3_unicode_ci', o: 'utf8mb3_unicode_520_ci', p: 'utf8mb3_bin', x: 'ascii_general_ci', y: 'ascii_bin', l: 'latin1_swedish_ci', k: 'latin1_bin',
};
const cols = Object.keys(C);
const ASCII = ['a', 'A', 'b', 'B', 'z', 'Z', '0', '9', '_', '-', '%', ' ', '~', '|', '{', '!', 'ss', 'ae'];
const LATIN = ['é', 'É', 'è', 'e', 'ß', 'æ', 'Æ', 'ø', 'å', 'Å', 'ü', 'ñ', 'ÿ', '½', '€', '’', '×', 'µ'];
const WIDE = ['ł', 'đ', 'œ', 'ı', 'ﬁ', 'Ａ', 'е', 'я', 'α', 'ς', 'σ', 'א', 'ب', 'ก', 'ไ', 'か', 'カ', 'ｶ', '日', '本', '가', '각', '→', '①'];
const hex = (h) => ({ hex: h });
// (Tab, zero, delete; combining acute, zero width joiner, soft hyphen, one past the plane, the last.)
const ODD = [hex('09'), hex('00'), hex('7F'), hex('0A'), hex('CC81'), hex('E2808D'), hex('EFBFBD'), hex('EE8080')];
const FOUR = ['😀', '𝒜', '𠀀', hex('F48FBFBF')];
const charset = (c) => (c === '-' ? 'utf8mb4' : C[c].split('_')[0]);
const letters = (c) => { const s = charset(c); return s === 'ascii' ? [...ASCII, ...ODD.slice(0, 4)] : s === 'latin1' ? [...ASCII, ...LATIN, ...ODD.slice(0, 2)] : [...ASCII, ...LATIN, ...WIDE, ...ODD, ...(s === 'utf8mb4' ? FOUR : [])]; };
// One to four of them; a text of the test's own bytes, so that nothing between spoils it.
const text = (r, c, few) => {
  let l = r.below(3) ? letters(c).slice(0, few || 1e3) : ASCII, h = '';
  for (let i = r.below(5); i > 0; i--) { const x = r.pick(l); h += x.hex || Buffer.from(x).toString('hex'); }
  h += r.pick(['', '', '', '20', '2020', '09']);
  return `CONVERT(x'${h}' USING utf8mb4)`;
};
const plain = (r, c) => `'${r.times(r.below(4), () => r.pick(letters(c).filter((x) => !x.hex))).join('')}${r.pick(['', '', ' '])}'`;
module.exports = {
  name: 'collations', about: 'texts under every collation, with and without an index, and where collations meet', perRound: 60, tables: ['co', 'cw', 'cq'],
  setup(r) {
    const keyed = cols.filter(() => r.below(3));
    const row = (i) => `(${i},${cols.map((c) => (r.below(15) ? text(r, c) : 'NULL'))})`;
    const uniq = r.pick(cols);
    return [
      `SET NAMES utf8mb4 COLLATE ${r.pick(['utf8mb4_0900_ai_ci', 'utf8mb4_unicode_ci', 'utf8mb4_bin', 'utf8mb4_general_ci'])}`,
      `CREATE TABLE co (id INT PRIMARY KEY, ${cols.map((c) => `${c} VARCHAR(12) CHARACTER SET ${charset(c)} COLLATE ${C[c]}`)}${keyed.map((c, i) => `, KEY k${c} (${c}${i % 5 === 4 ? '(2)' : ''}${i % 4 === 3 ? ' DESC' : ''})`).join('')})`,
      `CREATE TABLE cw (${cols.map((c) => `${c} VARCHAR(12) CHARACTER SET ${charset(c)} COLLATE ${C[c]}`)}, i INT, KEY (i))`,
      `CREATE TABLE cq (t VARCHAR(12) CHARACTER SET ${charset(uniq)} COLLATE ${C[uniq]} PRIMARY KEY, i INT)`,
      `INSERT INTO co VALUES ${r.times(40, (i) => row(i))}`, `INSERT INTO cw (i,${cols}) VALUES ${r.times(12, (i) => row(i))}`,
    ];
  },
  next(r) {
    const c = r.pick(cols), d = r.pick(cols), t = () => (r.below(3) ? text(r, c) : plain(r, c)), op = () => r.pick(['=', '=', '<', '<=', '>', '>=', '<>', '<=>']);
    // (The byte form of a text of the row itself: it is found at least once.)
    const own = `(SELECT ${c} FROM cw WHERE i=${1 + r.below(12)} LIMIT 1)`;
    return r.one(
      () => ({ sql: `SELECT id FROM co WHERE ${c} ${op()} ${t()} COLLATE ${charset(c) === 'utf8mb4' ? C[c] : 'utf8mb4_unicode_ci'} ORDER BY id` }),
      () => ({ sql: `SELECT id FROM co WHERE ${c} ${op()} ${plain(r, c)} ORDER BY id` }),
      () => ({ sql: `SELECT id FROM co WHERE ${c} ${op()} ${own} ORDER BY id` }),
      () => ({ sql: `SELECT id FROM co WHERE ${c} IN (${plain(r, c)},${plain(r, c)},${plain(r, c)}) ORDER BY id` }),
      () => ({ sql: `SELECT id FROM co WHERE ${c} BETWEEN ${plain(r, c)} AND ${plain(r, c)} ORDER BY id` }),
      () => ({ sql: `SELECT id FROM co WHERE ${c} LIKE ${r.pick([`'${r.pick(letters(c).filter((x) => !x.hex))}%'`, `'${r.pick(letters(c).filter((x) => !x.hex))}_'`, `'%${r.pick(letters(c).filter((x) => !x.hex))}'`, plain(r, c)])} ORDER BY id` }),
      () => ({ sql: `SELECT id, HEX(${c}) FROM co ORDER BY ${c}${r.pick(['', ' DESC'])}, id` }),
      () => ({ sql: `SELECT id FROM co WHERE ${c} > ${plain(r, c)} ORDER BY ${c}, id LIMIT ${1 + r.below(9)}` }),
      () => ({ sql: `SELECT COUNT(*) n, MIN(id) i FROM co GROUP BY ${c} ORDER BY i` }),
      // (Of equal texts either may be the least: what is asked is where it stands.)
      () => ({ sql: `SELECT COUNT(*) n, COUNT(${c}) c, MIN(${c})=(SELECT ${c} FROM co WHERE ${c} IS NOT NULL ORDER BY ${c} LIMIT 1) a, MAX(${c})=(SELECT ${c} FROM co ORDER BY ${c} DESC LIMIT 1) z FROM co${r.pick(['', ` WHERE ${c} > ${plain(r, c)}`, ` WHERE ${c} < ${plain(r, c)}`])}` }),
      () => ({ sql: `SELECT id FROM co WHERE ${c}=(SELECT ${r.pick(['MIN', 'MAX'])}(${c}) FROM co${r.pick(['', ` WHERE ${c} >= ${plain(r, c)}`])}) ORDER BY id` }),
      () => ({ sql: `SELECT COUNT(DISTINCT ${c}), COUNT(DISTINCT ${c}, ${d}) FROM co` }),
      () => ({ sql: `SELECT x.id a, y.i b FROM co x JOIN cw y ON x.${c}=y.${c} ORDER BY 1,2` }),
      () => ({ sql: `SELECT x.id a, y.i b FROM co x ${r.pick(['JOIN', 'LEFT JOIN'])} cw y ON x.${c}=y.${d} ORDER BY 1,2` }),
      () => ({ sql: `SELECT id FROM co WHERE ${c} ${r.pick(['IN', 'NOT IN'])} (SELECT ${r.below(3) ? c : d} FROM cw WHERE ${r.pick([c, 'i'])} IS NOT NULL) ORDER BY id` }),
      () => ({ sql: `SELECT id, ${c}${op()}${d}, STRCMP(${c},${d}) FROM co WHERE id<9 ORDER BY id` }),
      () => ({ sql: `SELECT ${t()} ${op()} ${plain(r, c)} a, ${r.pick(["N'", "_utf8mb4'", "_latin1'", "_utf8mb3'"])}${r.pick(['a', 'A', 'a ', 'é', ''])}' ${op()} ${plain(r, c)} b` }),
      () => ({ sql: `SELECT id, INSTR(${c}, ${plain(r, c)}), REPLACE(${c}, ${plain(r, c)}, '.'), FIELD(${c}, ${plain(r, c)}, ${plain(r, c)}) FROM co WHERE id<9 ORDER BY id` }),
      () => ({ sql: `SELECT id, RANK() OVER (ORDER BY ${c}) k, ROW_NUMBER() OVER (PARTITION BY ${c} ORDER BY id) n FROM co ORDER BY id` }),
      () => ({ sql: `SELECT COUNT(*) FROM (SELECT ${c} t FROM co UNION SELECT ${r.below(3) ? c : d} FROM cw) q` }),
      () => ({ sql: `INSERT ${r.pick(['', 'IGNORE '])}INTO cq VALUES (${plain(r, 'x')},1),(${plain(r, 'x')},2)${r.pick(['', ''])}`, after: ['SELECT HEX(t), i FROM cq ORDER BY t'] }),
      () => ({ sql: `INSERT INTO cq VALUES (${plain(r, 'x')},1) ON DUPLICATE KEY UPDATE i=i+1`, after: ['SELECT HEX(t), i FROM cq ORDER BY t'] }),
      () => ({ sql: `DELETE FROM cq WHERE t ${op()} ${plain(r, 'x')}`, after: ['SELECT HEX(t), i FROM cq ORDER BY t'] }),
      () => ({ sql: `UPDATE co SET ${c}=${plain(r, c)} WHERE id=${1 + r.below(40)}`, after: [`SELECT id, HEX(${c}) FROM co ORDER BY ${c}, id`] }),
      () => ({ sql: `SET ${r.pick(['NAMES utf8mb4 COLLATE ', 'collation_connection='])}${r.pick(['utf8mb4_0900_ai_ci', 'utf8mb4_unicode_ci', 'utf8mb4_bin', 'utf8mb4_0900_as_cs', 'utf8mb4_unicode_520_ci'])}`, after: ['SELECT @@collation_connection, @@character_set_connection'] }));
  },
};
