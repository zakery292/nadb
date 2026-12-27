// UNION of members whose columns have other types.
// The texts have no two that are equal but for case: which one stays, or comes
// first, would be a matter of luck.
const COLS = ['i', 'd', 'f', 's', 'b', 'dt', 'u', 'NULL', '1', "'1'", '1.50', "'x'", '1e0', 'i+1', 'COUNT(*)', 'SUM(d)', 'MAX(dt)'];
module.exports = {
  name: 'unions', about: 'UNION and UNION ALL of mixed column types', perRound: 300,
  tables: ['un'],
  setup: (r) => [
    'CREATE TABLE un (id INT PRIMARY KEY, i INT, d DECIMAL(8,2), f DOUBLE, s VARCHAR(10), b VARCHAR(10) COLLATE utf8mb4_bin, dt DATE, u BIGINT UNSIGNED)',
    `INSERT INTO un VALUES ${r.times(8, (n) => `(${n + 1},${[r.below(4), r.pick(['1.50', '2', '0.25']), r.pick(['1.5', '2', '0.1']), r.pick(["'1'", "'A'", "'c'", "'1.50'"]), r.pick(["'b'", "'B'", "'2'"]), r.pick(["'2026-01-01'", "'2026-01-02'"]), r.pick(['1', '18446744073709551615'])].map((v) => (r.below(6) ? v : 'NULL'))})`)}`,
  ],
  next(r) {
    const wide = 1 + r.below(2), columns = r.times(wide, () => r.times(2 + r.below(2), () => r.pick(COLS)));
    const members = 2 + r.below(2);
    let sql = '';
    for (let m = 0; m < members; m++) {
      const cols = columns.map((list) => list[m % list.length]);
      // A bare column next to an aggregate is an error; keep the members apart.
      const all = cols.some((c) => /\(/.test(c)) ? cols.map((c) => (/\(|^['\dN]/.test(c) ? c : `MAX(${c})`)) : cols;
      sql += `${m ? r.pick([' UNION ', ' UNION ALL ', ' UNION DISTINCT ']) : ''}SELECT ${all.map((c, i) => (m ? c : `${c} c${i}`)).join(', ')} FROM un${r.pick(['', '', ` WHERE id < ${1 + r.below(8)}`, ' WHERE i > 9'])}`;
    }
    const order = `ORDER BY ${columns.map((_, i) => i + 1)}`;
    return r.one(() => `${sql} ${order}`, () => `SELECT COUNT(*) n FROM (${sql}) q`, () => `SELECT c0 FROM (${sql}) q WHERE c0 IS NOT NULL ORDER BY 1`);
  },
};
