// JSON functions, paths, comparisons and aggregates.
module.exports = {
  name: 'json', about: 'JSON functions, paths, comparisons and aggregates', perRound: 300,
  tables: ['jsf'],
  setup(r) {
    const { lit, val } = tools(r);
    return [
      'CREATE TABLE jsf (id INT PRIMARY KEY, j JSON, s VARCHAR(50), i INT, d DATE, dt DATETIME, m DECIMAL(6,2), f DOUBLE, b TINYINT(1))',
      `INSERT INTO jsf VALUES ${r.times(12, (n) => `(${n + 1},${n === 7 ? 'NULL' : lit(val(3))},${r.pick(["'x'", "'X'", 'NULL', "'5'"])},${r.below(5)},'2026-01-0${1 + r.below(5)}','2026-01-0${1 + r.below(5)} 10:00:0${r.below(9)}',${r.below(100) / 4},${r.below(100) / 8},1)`)}`,
    ];
  },
  next(r) {
    const { lit, val } = tools(r);
    const cell = () => r.pick(['0', '1', '2', 'last', 'last-1', '5', 'last-4']);
    const leg = (wild) => {
      const k = r.below(wild ? 12 : 7);
      if (k < 4) return '.' + r.pick(['a', 'b', 'c', '"a b"', 'é', 'long', 'zz']);
      if (k < 7) return `[${cell()}]`;
      if (k < 9) return r.pick(['.*', '[*]']);
      return k < 10 ? `[${r.pick(['0 to 1', '1 to last', 'last-1 to last', '0 to last-1', 'last-3 to 1'])}]` : '**' + leg(false);
    };
    const path = (wild) => `'$${r.times(r.below(4), () => leg(wild)).join('')}'`;
    const doc = () => r.one(() => 'j', () => 'j', () => 'j', () => lit(val(2)), () => `CAST(${lit(val(2))} AS JSON)`, () => "j->'$.a'", () => "j->'$[0]'");
    const plain = () => r.pick(['1', "'x'", 'NULL', '1.50', 'true', 'id', 's', 'f', 'm', 'j', "j->'$.a'", 'id=1', 'JSON_ARRAY(1,2)', `CAST(${lit(val(1))} AS JSON)`, "j->>'$.b'"]);
    const any = () => (r.below(8) ? plain() : r.pick(['d', 'dt']));
    const cand = () => r.one(() => lit(val(1)), () => lit(val(0)), () => "j->'$.a'");
    const expr = () => r.one(
      () => `JSON_EXTRACT(${doc()},${path(1)})`, () => `JSON_EXTRACT(${doc()},${path(1)},${path(1)})`, () => `j->${path(1)}`, () => `j->>${path(1)}`,
      () => `${r.pick(['JSON_SET', 'JSON_INSERT', 'JSON_REPLACE', 'JSON_ARRAY_APPEND', 'JSON_ARRAY_INSERT'])}(${doc()},${path(0)},${any()}${r.below(2) ? `,${path(0)},${any()}` : ''})`,
      () => `JSON_REMOVE(${doc()},${path(0)})`, () => `JSON_CONTAINS(${doc()},${cand()}${r.below(2) ? ',' + path(0) : ''})`,
      () => `JSON_CONTAINS_PATH(${doc()},${r.pick(["'one'", "'all'"])},${path(1)},${path(1)})`,
      () => `JSON_SEARCH(${doc()},${r.pick(["'one'", "'all'"])},${r.pick(["'x'", "'%'", "'X'", "'5'", "'a\\\\%'", "'_'"])}${r.below(2) ? `,NULL,${path(1)}` : ''})`,
      () => `JSON_LENGTH(${doc()},${path(1)})`, () => `JSON_KEYS(${doc()},${path(0)})`, () => `JSON_DEPTH(${doc()})`, () => `JSON_TYPE(${doc()})`,
      () => `JSON_MERGE_PATCH(${doc()},${doc()})`, () => `JSON_MERGE_PRESERVE(${doc()},${doc()})`, () => `JSON_OVERLAPS(${doc()},${doc()})`,
      () => `${any()} MEMBER OF(${doc()})`, () => `JSON_OBJECT('k',${any()},'a',${any()})`, () => `JSON_ARRAY(${any()},${any()})`,
      () => `j->${path(0)} ${r.pick(['=', '<', '>', '<>', '<=>'])} ${plain()}`, () => `j->${path(0)} IN (${plain()},${plain()})`,
      () => `COALESCE(j->${path(0)},${any()})`, () => `IF(id>2,j->${path(0)},${any()})`, () => `j->${path(0)}+1`,
      () => `CAST(j->${path(0)} AS ${r.pick(['SIGNED', 'CHAR', 'DECIMAL(10,2)', 'DOUBLE'])})`, () => `JSON_UNQUOTE(${doc()})`, () => `JSON_PRETTY(${doc()})`,
      () => `JSON_VALUE(j,${path(0)})`, () => `CONCAT(j->${path(0)},'!')`);
    const k = r.below(20);
    if (k < 14) return `SELECT id, ${expr()} v FROM jsf ORDER BY id`;
    if (k < 16) return `SELECT id FROM jsf WHERE ${expr()} ORDER BY id`;
    if (k < 17) return `SELECT JSON_ARRAYAGG(${any()}) v FROM jsf`;
    if (k < 18) return `SELECT ${r.pick(['MIN', 'MAX', 'SUM', 'COUNT'])}(j->${path(0)}) v FROM jsf`;
    if (k < 19) return `SELECT COUNT(DISTINCT j->${path(0)}) v FROM jsf`;
    return `SELECT JSON_OBJECTAGG(id,${any()}) v FROM jsf`;
  },
};

function tools(r) {
  const val = (d) => (d <= 0 || r.below(3) === 0 ? r.pick([1, 2, 1.5, -3, 0, 'x', 'X', 'a%', '', '5', 'é"q', true, false, null, 12345678901, 0.1, 1e20])
    : r.below(2) ? r.times(r.below(4), () => val(d - 1)) : Object.fromEntries(r.times(r.below(4), () => [r.pick(['a', 'b', 'c', 'a b', 'é', 'long']), val(d - 1)])));
  return { val, lit: (v) => `'${JSON.stringify(v).replace(/\\/g, '\\\\').replace(/'/g, "''")}'` };
}
