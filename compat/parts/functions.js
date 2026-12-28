// Functions of bits, codes, angles and addresses, nested, over numbers, texts
// and bytes; the BIT_ aggregates and RAND(seed).
const q = (s) => (s === null ? 'NULL' : `'${s}'`);
module.exports = {
  name: 'functions', about: 'bit, text code, angle, address and UUID functions, BIT_ aggregates, RAND(seed)', perRound: 400,
  tables: ['fz'],
  setup: (r) => [
    'CREATE TABLE fz (id INT PRIMARY KEY, i INT, u BIGINT UNSIGNED, m DECIMAL(8,2), f DOUBLE, s VARCHAR(40), b VARBINARY(16), g INT)',
    `INSERT INTO fz VALUES ${r.times(25, (n) => `(${n},${[
      r.pick(['NULL', r.below(400) - 200, r.below(2 ** 31), r.below(9)]),
      r.pick(['NULL', r.below(1000), '18446744073709551615', '9223372036854775808', r.below(2 ** 32)]),
      r.pick(['NULL', (r.below(4000) - 2000) / 100, 0, 2.5]),
      r.pick(['NULL', (r.below(1000) - 500) / 8, 0.5, 1e10]),
      q(r.pick([null, '', 'a', 'Robert', 'été', '1.2.3.4', '10.1', '::1', '1:2::ffff:9', '6ccd780c-baba-1026-9564-5b8c656024db', '12', '7x', "it''s", 'Tschaikowski', '€5'])),
      r.pick(['NULL', "x''", "x'0F'", "x'00FF10'", "x'01020304'", "x'6ccd780cbaba102695645b8c656024db'", "x'00000000000000000000FFFF01020304'"]), r.below(4)]})`)}`,
  ],
  next(r) {
    const num = (d) => (d <= 0 || !r.below(3) ? r.pick(['i', 'u', 'i', 'g', 'id', String(r.below(300)), '-1', '0', 'NULL']) : r.one(
      () => `(${num(d - 1)} ${r.pick(['&', '|', '^', '<<', '>>'])} ${num(d - 1)})`, () => `~${num(0)}`, () => `BIT_COUNT(${r.pick([num(d - 1), 'b', 's', 'm'])})`,
      () => `ORD(${text(d - 1)})`, () => `INET_ATON(${text(d - 1)})`, () => `CRC32(${r.pick(['b', text(d - 1)])})`, () => `BIT_LENGTH(${r.pick(['b', text(d - 1)])})`,
      () => `${r.pick(['IS_UUID', 'IS_IPV4', 'IS_IPV6'])}(${text(0)})`, () => `${r.pick(['IS_IPV4_COMPAT', 'IS_IPV4_MAPPED'])}(${bin(0)})`,
      () => `INTERVAL(${num(0)}, ${r.below(9)}, ${10 + r.below(90)}, ${100 + r.below(900)})`, () => `FIELD(${num(0)}, ${r.below(9)}, 7)`, () => `ANY_VALUE(${r.pick(['i', 'u', 'id'])})`));
    const text = (d) => (d <= 0 || !r.below(3) ? r.pick(['s', 's', q('abc'), q('Pfister'), q('255.1.2.3')]) : r.one(
      () => `SOUNDEX(${text(d - 1)})`, () => `QUOTE(${text(d - 1)})`, () => `INET_NTOA(${num(d - 1)})`, () => `INET6_NTOA(${bin(d - 1)})`,
      () => `CHAR(${r.below(90) + 33}, ${r.below(90) + 33} USING utf8mb4)`, () => `EXPORT_SET(${num(0)}, 'Y', ${text(0)}, ',', ${r.below(12)})`,
      () => `MAKE_SET(${num(0)}, 'a', ${text(0)}, 'c')`, () => `HEX(${bin(d - 1)})`, () => `HEX(${num(0)})`, () => `FORMAT_BYTES(${num(0)})`));
    const bin = (d) => (d <= 0 ? 'b' : r.one(() => 'b', () => `INET6_ATON(${text(d - 1)})`, () => `(b ${r.pick(['<<', '>>'])} ${r.below(20)})`, () => '~b', () => `AES_ENCRYPT(${text(d - 1)}, ${q('k' + r.below(9))})`,
      () => `UUID_TO_BIN('6ccd780c-baba-1026-9564-5b8c656024db', ${r.below(2)})`, () => `CHAR(${num(0)})`));
    const angle = (d) => `${r.pick(['SIN', 'COS', 'TAN', 'ASIN', 'ACOS', 'ATAN', 'DEGREES', 'RADIANS'])}(${d <= 0 ? r.pick(['i', 'm', 'f', '0.5', '1', 'g']) : angle(d - 1)})`;
    const k = r.below(12);
    if (k < 3) return `SELECT id, ${num(2)} v FROM fz ORDER BY id`;
    if (k < 5) return `SELECT id, ${text(2)} v FROM fz ORDER BY id`;
    if (k < 6) return `SELECT id, ${bin(2)} v FROM fz ORDER BY id`;
    if (k < 7) return `SELECT id, ROUND(${angle(1)}, 9) v FROM fz ORDER BY id`;
    if (k < 9) return `SELECT g, ${r.pick(['BIT_AND', 'BIT_OR', 'BIT_XOR'])}(${r.pick([num(1), 'm', 'f', 's'])}) v FROM fz GROUP BY g${r.pick(['', ' WITH ROLLUP'])}${r.pick(['', ' HAVING v > 5'])}`;
    if (k < 10) return `SELECT id, ${r.pick(['BIT_AND', 'BIT_OR', 'BIT_XOR'])}(${num(1)}) OVER (${r.pick(['', 'PARTITION BY g '])}ORDER BY id) v FROM fz ORDER BY id`;
    if (k < 11) return `SELECT id, RAND(${r.pick([r.below(1e6), 'id', 'i', 'm', '-5', 'g + 1'])}) v FROM fz WHERE id > ${r.below(9)} ORDER BY id`;
    return `SELECT id FROM fz WHERE ${num(2)} ${r.pick(['=', '<', '>', '<>'])} ${num(1)} ORDER BY id`;
  },
};
