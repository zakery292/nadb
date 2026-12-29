// The differences from MySQL that have a name, by reason.
//
// An entry excuses a difference only when everything in it fits:
//   kind    what sort of difference (see lib/compare.js)
//   part    where it may turn up
//   sql, nadb, mysql   the statement and the two answers, as patterns
//   when    a test of the difference itself: d.cells has the cells that differ
//           ({ column, nadb, mysql, digits: true when only the digits do }),
//           d.rows the number of rows, d.lengths both numbers when those differ, and d.otherPlan is true
//           when MySQL gives nadb's answer itself once its optimizer is held back
//
// With `open: true` it is a fault of nadb that has a name, so that it is
// counted in one line; the run still does not end with 0. Take the entry out
// when it is fixed. Without it `receipt` names the proof, in receipts/, that
// MySQL itself gives nadb's answer to the same question, or that either is
// allowed; `npm test` refuses an entry with neither. "It is documented" and
// "ours is better" are no reasons: then it is a fault. Keep entries narrow:
// `compare.js --plant` shows whether one also excuses answers that are plainly
// wrong. An entry with `confirm` holds only when MySQL, asked that statement,
// gives nadb's answer, each time.

const every = (d, test) => !!d.cells && d.cells.every(test);
/** Types that differ, as pairs: [['v text', 'v int'], ...]. */
const typePairs = (d) => { const a = d.nadb.split('; '), b = d.mysql.split('; '); return a.map((x, i) => [x, b[i] || '']); };
const typesAll = (d, test) => d.kind === 'type' && typePairs(d).every(([x, y]) => test(x, y));
const near = (c, by) => c.nadb !== null && c.mysql !== null && Math.abs(c.nadb - c.mysql) <= by * Math.max(Math.abs(c.nadb), Math.abs(c.mysql));

/** The same text but for numbers that differ in the 16th digit. */
const nearly = (x, y) => {
  const number = /-?\d+(\.\d+)?(e[+-]?\d+)?/g;
  if (typeof x !== 'string' || typeof y !== 'string' || x.replace(number, '#') !== y.replace(number, '#')) return false;
  const a = x.match(number), b = y.match(number);
  return a.every((v, i) => Math.abs(v - b[i]) <= 1e-15 * Math.abs(v));
};

/** The statement with TIMESTAMPs compared as moments, and every other use of
 *  one as what the clock says, over the table without keys. */
const moments = (sql) => {
  const u = (x) => `UNIX_TIMESTAMP(${x})`, col = '(?:\\w\\.)?(?:ts|t3)';
  return sql.replace(new RegExp(`\\b(${col})(=|<=>)(${col})\\b`, 'g'), (_, a, o, b) => `${u(a)}${o}${u(b)}`)
    .replace(new RegExp(`\\b(${col}) (NOT )?IN \\(SELECT (${col}) `), (_, a, n, b) => `${u(a)} ${n || ''}IN (SELECT ${u(b)} `)
    .replace('(g, ts) IN (SELECT g, ts ', '(g, UNIX_TIMESTAMP(ts)) IN (SELECT g, UNIX_TIMESTAMP(ts) ')
    .replace(/(?<![(\w.])((?:\w\.)?(?:ts|t3))(?=<|>|=| IN \('| BETWEEN )|(?<=[<>=])(\w\.ts)\b/g, (x) => `CAST(${x} AS DATETIME)`)
    .replace('PARTITION BY ts', 'PARTITION BY CONCAT(ts)').replace(/\bm[ig]\b/g, 'mn'); // (`mn`: the same rows, no key)
};

module.exports = [
  // ---------- MySQL gives two answers to one question, nadb the other of them ----------
  { id: 'mysql-by-plan', receipt: 'mysql-by-plan', kind: 'wrong', when: (d) => d.otherPlan === true,
    reason: 'MySQL has two answers: with parts of its optimizer switched off it gives the one nadb gives' },
  { id: 'mysql-json-beside-an-equal-text', receipt: 'mysql-json-beside-an-equal-text', part: 'jointypes', kind: 'wrong', sql: /^SELECT .* p JOIN jtq q ON p\.(\w)=q\.(\w) .*\b(r\.j=[pq]\.[gsk]\b|[pq]\.[gsk]=r\.j\b)/,
    // (Equal for the join, but not what the optimizer puts one for the other by.)
    confirm: (sql) => sql.replace(/ ON p\.(\w)=q\.(\w) /, ' ON CONCAT(p.$1)=CONCAT(q.$2) '),
    reason: "JSON = text is exact; from p.g=q.g MySQL takes p.g ('a') for q.g ('A ') there" },
  { id: 'mysql-text-by-key', receipt: 'mysql-text-by-key', part: 'collations', kind: 'wrong', sql: /^SELECT (id FROM co WHERE \w (LIKE|BETWEEN) |id FROM co WHERE (\w)=\(SELECT M(?:IN|AX)\(\3\) FROM co WHERE \3 |x\.id a, y\.i b FROM co x )/,
    // (No key serves CONCAT(column), which has the column's collation.)
    confirm: (sql) => sql.replace(/WHERE (\w) /, 'WHERE CONCAT($1) ').replace(/ON x\.(\w)=y\.(\w)/, 'ON CONCAT(x.$1)=CONCAT(y.$2)'),
    reason: 'MySQL misses rows by a key (a tab or a space at the end); without the key it finds those that nadb finds' },
  { id: 'mysql-text-by-prefix-key', receipt: 'text-by-prefix-key', part: 'collations', kind: 'wrong', sql: /^SELECT COUNT\(\*\) n, COUNT\(\w\) c, .* z FROM co WHERE \w > /,
    confirm: (sql) => sql.replace(/ z FROM co WHERE (\w) > /, ' z FROM co WHERE CONCAT($1) > '),
    reason: "MySQL misses rows by a key of a column's first characters (v > 'éœ-' with KEY (v(2))); without the key it finds those that nadb finds" },
  { id: 'mysql-text-by-hash', receipt: 'mysql-text-by-hash', part: 'collations', kind: 'wrong', sql: /^SELECT COUNT\(\*\) (n, MIN\(id\) i FROM co GROUP BY|FROM \(SELECT \w t FROM co UNION SELECT)/,
    confirm: (sql) => sql.replace(/^SELECT COUNT\(\*\) n/, 'SELECT SQL_BIG_RESULT COUNT(*) n')
      .replace(/^SELECT COUNT\(\*\) FROM (.*) UNION SELECT/, 'SELECT COUNT(DISTINCT t) + (COUNT(t) < COUNT(*)) FROM $1 UNION ALL SELECT'),
    reason: 'texts of characters without weight and spaces are equal, but MySQL counts them apart in the temporary table of a UNION or GROUP BY; its COUNT(DISTINCT) and its sort count as nadb does' },
  { id: 'spaces-in-bin-joins', receipt: 'spaces-in-bin-joins', part: ['jointypes', 'fixed-text'], kind: 'wrong', sql: /\w\.k=(UPPER\()?\w\.s\b|\w\.s\)?=\w\.k\b/,
    // (MySQL gives nadb's answer when it cannot read the _0900_ column's
    // index: CONCAT(r.s); IGNORE INDEX (s) does the same.)
    confirm: (sql) => sql.replace(/\b(\w)\.s\b(?!\()/g, 'CONCAT($1.s)'),
    reason: 'a _bin column joined with a _0900_ column: values that differ in spaces at the end only, which MySQL misses by the index and finds without' },
  { id: 'mysql-reads-p-key-for-q-key', receipt: 'mysql-reads-p-key-for-q-key', part: 'jointypes', kind: 'wrong', sql: /JOIN \w+ q ON q\.k=p\.k LEFT JOIN \w+ r ON q\.k=r\.j\b/,
    when: (d) => every(d, (c) => c.mysql === null && c.nadb !== null),
    confirm: (sql) => sql.replace('ON q.k=p.k', 'ON CONCAT(q.k)=p.k'),
    reason: 'MySQL matches the LEFT JOIN on p.k where q.k is written (equal to it but for trailing spaces) and misses the row; nadb follows q.k' },
  { id: 'mysql-reads-p-key-for-q-key-inner', receipt: 'mysql-reads-p-key-for-q-key', part: 'jointypes', kind: 'wrong', sql: /JOIN \w+ q ON (q\.k=p\.k|p\.k=q\.k) JOIN \w+ r ON (q\.k=r\.j|r\.j=q\.k)\b/,
    confirm: (sql) => sql.replace(/ON (q\.k=p\.k|p\.k=q\.k)/, 'ON CONCAT(q.k)=p.k'),
    reason: 'the same in an inner join: MySQL finds rows whose q.k ("a ") is not r.j ("a") because p.k is, or misses them the other way round' },
  { id: 'big-numbers-as-doubles', receipt: 'big-numbers-as-doubles', part: 'jointypes', kind: 'wrong', sql: /\w\.[un](\+1)?=\w\.f\b|\w\.f=\w\.[un]\b/,
    // (nadb compares them as doubles: MySQL gives nadb's answer when told so.)
    confirm: (sql) => sql.replace(/\b(\w)\.([un])(\+1)?=(\w)\.f\b/g, 'CAST($1.$2$3 AS DOUBLE)=$4.f').replace(/\b(\w)\.f=(\w)\.([un])\b/g, '$1.f=CAST($2.$3 AS DOUBLE)'),
    reason: 'whole numbers above 2^53 joined with a DOUBLE: MySQL has another answer by the index than without' },
  { id: 'mysql-no-pad-index-under-pad-collate', receipt: 'spaces-in-bin-joins', kind: 'wrong', sql: /\bWHERE \w+ ?= ?'[^']*' COLLATE utf8mb4_bin\b/,
    when: (d) => d.lengths && d.lengths[0] > d.lengths[1],
    confirm: (sql) => sql.replace(/\bWHERE (\w+) ?=/, 'WHERE CONCAT($1) ='),
    reason: "a utf8mb4_0900_ai_ci (no pad) column with an index, = 'a' COLLATE utf8mb4_bin (pad space): MySQL reads the index and misses 'a ', which it matches itself with IGNORE INDEX; nadb matches it" },
  { id: 'mysql-year-zero-under-an-index', receipt: 'mysql-year-zero-under-an-index', part: 'chars', kind: 'wrong', sql: /\bFROM ey WHERE y (<=?|BETWEEN \d+ AND) \d+ ORDER BY id$/,
    when: (d) => !!d.lengths && d.lengths[0] > d.lengths[1],
    // (MySQL gives nadb's answer without the index, and on a table without one.)
    confirm: (sql) => sql.replace(/\bFROM ey WHERE /, 'FROM ey IGNORE INDEX (y) WHERE '),
    reason: 'YEAR 0 (0000) below a number under 1901: MySQL\'s range over the index on y leaves the row out, a scan finds it' },
  { id: 'mysql-range-of-a-bin-char', receipt: 'mysql-between-of-a-bin-key', part: 'chars', kind: 'wrong', sql: /\bWHERE b (BETWEEN '[^']*' AND|<=) '[^']*' ORDER BY id$/,
    when: (d) => d.lengths && d.lengths[0] > d.lengths[1],
    // (MySQL gives nadb's answer without the index.)
    confirm: (sql) => sql.replace(/\bFROM ch WHERE b /, 'FROM ch IGNORE INDEX (b) WHERE b '),
    reason: "a CHAR with a _bin collation and an index, b BETWEEN 'A' AND 'a': MySQL's range misses the row 'a', which it finds itself with b = 'a' or IGNORE INDEX" },
  { id: 'mysql-keeps-first-outer-row-in-nested-with', receipt: 'mysql-keeps-first-outer-row-in-nested-with', kind: 'wrong', sql: /\(WITH \w+ AS \(SELECT \w+\.\w+( AS \w+)?\) SELECT \(SELECT /i,
    when: (d) => every(d, (c) => c.mysql === d.cells[0].mysql) && new Set(d.cells.map((c) => c.row)).size < d.rows,
    reason: 'P178: a WITH query reading the outer row, read again one subquery further in: MySQL keeps the first outer row\'s value for every row (its answer changes with the rows\' order); nadb reads each row\'s' },
  { id: 'mysql-range-checked-before-analyze', receipt: 'mysql-range-checked-before-analyze', part: 'nesting', kind: 'wrong', sql: /\(SELECT SUM\([^]*\bFROM ns2 q1\b[^]*\bq1\.y >= q0\.x\b/,
    when: (d) => every(d, (c) => c.mysql === null || (c.nadb !== null && Number(c.mysql) < Number(c.nadb))),
    confirm: (sql) => sql.replace(/\bFROM ns2 q1\b/g, 'FROM ns2 q1 IGNORE INDEX (y)'),
    reason: 'a SUM subquery over a range that hangs on the outer row, by KEY (y, x): MySQL gives NULL or too little, and the sums without the index' },
  { id: 'mysql-extreme-of-a-rounded-key', receipt: 'mysql-average-rounded-for-a-key', part: 'nesting', kind: 'wrong', sql: /\(SELECT (MIN|MAX)\((q\d)\.(\w+)\) FROM \w+ \2 WHERE \2\.\3 (?:=|[<>]=?) \(SELECT AVG\(/,
    confirm: (sql) => sql.replace(/\b(MIN|MAX)\((q\d)\.(\w+)\)/g, '$1($2.$3+0)'),
    reason: 'MAX(x) WHERE x = (SELECT AVG(x) ...) of 2.11 on an indexed INT (and < or >): MySQL looks 2 up in the index and gives 2; with COUNT(*) beside it, or IGNORE INDEX, it gives NULL itself, as nadb does' },
  { id: 'ci-column-with-bin-subquery', receipt: 'spaces-in-bin-joins', part: 'fixed-text', kind: 'wrong', sql: /WHERE s (=|IN) \(SELECT k FROM/,
    confirm: (sql) => sql.replace(/\bWHERE s /, 'WHERE CONCAT(s) '),
    reason: "a _0900_ column with an index compared with a _bin subquery: MySQL misses 'a ' for 'a' by the index and finds it without (it is the space at the end, not the case)" },
  { id: 'mysql-null-safe-row-of-a-subquery', receipt: 'mysql-null-safe-row-of-a-subquery', part: 'syntax', kind: 'wrong', sql: /\) <=> \(SELECT /,
    // (MySQL gives nadb's answer with the row taken apart: a <=> (SELECT x ...)
    // AND b <=> (SELECT z ...).)
    confirm: (sql) => sql.replace(/(?:\bROW)?\(([^()]+)\) <=> \(SELECT ([^()]+?) FROM ([^()]+)\)/g, (all, left, right, rest) => {
      const l = left.split(',').map((x) => x.trim()), r = right.split(',').map((x) => x.trim());
      return l.length === r.length && l.length > 1 ? `(${l.map((x, i) => `${x} <=> (SELECT ${r[i]} FROM ${rest})`).join(' AND ')})` : all;
    }),
    reason: "a row with a NULL <=> a row of a subquery: MySQL says 0 for (NULL, 2) <=> (SELECT x, z ...) that reads (NULL, 2), and 1 for the same two rows written out; nadb says 1 for both" },
  { id: 'min-of-its-own-order', receipt: 'min-of-its-own-order', part: 'windows', kind: 'wrong', sql: /M(IN|AX)\((ABS\(x\)|[^()]+)\) OVER \((?:[^()]|\([^()]*\))*ORDER BY \2(?= |,|\)|$)/,
    // (MySQL gives nadb's answer with the argument in COALESCE().)
    confirm: (sql) => sql.replace(/\bM(IN|AX)\((ABS\(x\)|[^()]+)\) OVER \(/g, 'M$1(COALESCE($2)) OVER ('),
    reason: 'MIN or MAX ordered by its own argument: MySQL gives NULL where the row\'s own value is NULL, though aggregates skip NULL (MIN(x+0) is right)' },
  { id: 'distinct-not-exists', receipt: 'distinct-not-exists', part: 'nesting', kind: 'wrong', sql: /^SELECT DISTINCT q0\.y, q0\.x FROM ns2 q0 WHERE (q0\.\S+ \S+ \S+ (AND|OR) )?NOT EXISTS/, when: (d) => !!d.lengths && d.lengths[0] > d.lengths[1],
    // (MySQL gives nadb's answer without the index on (y, x).)
    confirm: (sql) => sql.replace(/^SELECT DISTINCT q0\.y, q0\.x FROM ns2 q0 /, 'SELECT DISTINCT q0.y, q0.x FROM ns2 q0 IGNORE INDEX (y) '),
    reason: 'DISTINCT on the columns of an index with NOT EXISTS: MySQL loses rows, and finds them with IGNORE INDEX' },
  { id: 'mysql-between-of-a-bin-key', receipt: 'mysql-between-of-a-bin-key', part: 'ends', kind: 'wrong', sql: /\bb BETWEEN 'X' AND 'x'/, confirm: (q) => q.replace(/\bb BETWEEN/g, 'CONCAT(b) BETWEEN'),
    reason: "b BETWEEN 'X' AND 'x' on an indexed _bin column: MySQL misses the rows with 'x', and finds them without the index" },
  { id: 'mysql-min-with-null-range', receipt: 'mysql-min-with-null-range', part: 'ends', kind: 'wrong', sql: /\bMIN\(v\)[^]*\bv IS NULL\b/, confirm: (q) => q.replace(/\bMIN\(v\)/g, 'MIN(v + 0)'),
    reason: 'MIN(v) by an index with WHERE v IS NULL OR ...: MySQL gives NULL for groups that have values, and the least value for MIN(v + 0)' },
  { id: 'whole-key-with-average', receipt: 'mysql-average-rounded-for-a-key', part: 'nesting', kind: 'wrong', sql: /\bid = \(SELECT AVG\(/, when: (d) => !!d.lengths && d.lengths[0] < d.lengths[1],
    // (MySQL gives nadb's answer with id + 0, which it does not cut.)
    confirm: (sql) => sql.replace(/\b(\w+\.)?id = \(SELECT AVG\(/g, '$1id + 0 = (SELECT AVG('),
    reason: 'a primary key compared with the AVG of a subquery: MySQL cuts it to a whole number and finds id 1 for 1.3333' },
  { id: 'json-equal-through-folded-join', receipt: 'json-equal-through-folded-join', part: 'jointypes', kind: 'wrong', sql: /\bJOIN \w+ (\w+) ON (\w+)\.(g|s)=(\w+)\.\3 (LEFT )?JOIN \w+ (\w+) ON (\6\.j=(\2|\4)\.\3|(\2|\4)\.\3=\6\.j)(?!\w)/, when: (d) => !!d.lengths && d.lengths[0] !== d.lengths[1],
    confirm: (sql) => sql.replace(/ ON (\w+)\.(g|s)=(\w+)\.\2 /, ' ON CONCAT($1.$2)=CONCAT($3.$2) '),
    reason: 'a JSON column = a text column that is joined to a third by a _ci collation: MySQL puts the third column (ß, á) in place of the named one (a) and compares it as JSON, bytes, so rows go missing or are too many (the same rows match with p.id IN (2,3) and do not with p.id = 3); nadb compares the column named' },
  { id: 'min-of-key-above-average', receipt: 'mysql-average-rounded-for-a-key', part: 'nesting', kind: 'wrong', sql: /\(SELECT MIN\((\w+\.)(id|x)\) FROM \w+ \w+ WHERE \1\2 > \(SELECT AVG\(/, when: (d) => every(d, (c) => c.nadb !== null && (c.mysql === null || Number(c.mysql) > Number(c.nadb))),
    // (MySQL gives nadb's answer with + 0, which it does not round.)
    confirm: (sql) => sql.replace(/(\(SELECT MIN\((\w+\.)(id|x)\) FROM \w+ \w+ WHERE \2\3) > \(SELECT AVG\(/g, '$1 + 0 > (SELECT AVG('),
    reason: 'the smallest key (or whole number x) above the AVG of a subquery: MySQL rounds the average to a whole number first (5.5 to 6) and finds 7 where 6 is above 5.5' },
  { id: 'max-of-key-below-average', receipt: 'mysql-average-rounded-for-a-key', part: 'nesting', kind: 'wrong', sql: /\(SELECT MAX\((\w+\.)id\) FROM \w+ \w+ WHERE \1id < \(SELECT AVG\(/, when: (d) => every(d, (c) => c.mysql === null || (c.nadb !== null && Number(c.mysql) < Number(c.nadb))),
    confirm: (sql) => sql.replace(/(\(SELECT MAX\((\w+\.)id\) FROM \w+ \w+ WHERE \2id) < \(SELECT AVG\(/g, '$1 + 0 < (SELECT AVG('),
    reason: 'MAX of the primary key below the AVG of a subquery: MySQL cuts 1.14 to 1 and misses id 1; MAX(id + 0), and 1.14 written out, give 1' },
  { id: 'unique-value-of-two-rows', receipt: 'unique-value-of-two-rows', part: 'locks', kind: 'wrong', sql: /REPEATABLE READ: a unique value .*(SELECT id(, u)? FROM ru WHERE u(=10| IN \(10,20,30\)) ORDER BY (u, )?id|JOIN ru y ON y\.u=x\.u ORDER BY 1, 2)$/, when: (d) => !!d.lengths && d.lengths[0] > d.lengths[1] && d.lengths[0] <= d.lengths[1] + 2,
    reason: 'one transaction sees a value of a unique key in two rows: MySQL finds both in a scan or a range, and only the older one by u=10 (docs/10)' },
  { id: 'key-equals-average', receipt: 'mysql-average-rounded-for-a-key', part: 'nesting', kind: 'wrong', sql: /\(SELECT MIN\((\w+)\.(id|x)\) FROM \w+ \1 WHERE [^]*\b\1\.x = \(SELECT AVG\(/, confirm: (q) => q.replace(/(\w+\.x) = \(SELECT AVG\(/g, '$1 + 0 = (SELECT AVG('),
    reason: 'an indexed INT compared with the AVG of a subquery: MySQL rounds 2.6667 to 3 and finds that; with 2.6667 written out, or without the index, it finds nothing' },
  { id: 'json-last-digit', receipt: 'json-last-digit', part: 'jsondocs', kind: 'wrong', when: (d) => every(d, (c) => nearly(c.nadb, c.mysql)),
    reason: 'the last digit of a double in a JSON document: MySQL reads 25e119 as 2.4999999999999998e120' },
  { id: 'mysql-time-in-constants', receipt: 'mysql-time-in-constants', part: 'fixed-times', kind: 'wrong', sql: /WHERE (tm|t3) IN \(('[^']*'|NULL)(,('[^']*'|NULL))+\)/,
    confirm: (sql) => sql.replace(/(tm|t3) IN \(([^)]*)\)/, (_, c, l) => `(${l.split(',').map((x) => `${c}=${x}`).join(' OR ')})`),
    reason: "TIME IN constants of which one is no time, or NULL: MySQL finds none of them, each with = it does, as nadb" },
  { id: 'time-between-no-time', receipt: 'time-between-no-time', part: 'fixed-times', kind: 'wrong', sql: /WHERE tm BETWEEN ('nope'|s) AND/, confirm: (sql) => sql.replace(/tm BETWEEN (\S+) AND/, 'tm >= $1 AND tm <='),
    reason: 'TIME BETWEEN with a bound that is no time: MySQL finds rows that it does not find with >= AND <=' },
  { id: 'latin1-variable-in-like', receipt: 'latin1-variable-in-like', part: 'fixed-text', kind: 'wrong', sql: /^SELECT id FROM lk WHERE [abm] (LIKE @e|BETWEEN @e AND @e) ORDER BY id$/, mysql: /^0 rows/,
    confirm: (sql) => sql.replace(/\bWHERE ([abm]) /, 'WHERE CONCAT($1) '),
    reason: 'LIKE and BETWEEN with a latin1 variable that holds an é: MySQL finds nothing by a key of another set, and without the key what nadb finds' },
  { id: 'mysql-range-by-prefix-key', receipt: 'mysql-range-by-prefix-key', part: 'collations', kind: 'wrong', sql: /^SELECT (?:id|COUNT\(\*\).*) FROM co WHERE (\w) (>=?|BETWEEN) /,
    confirm: (sql) => sql.replace(/ FROM co WHERE (\w) (>=?|BETWEEN) /, ' FROM co IGNORE INDEX (k$1) WHERE $1 $2 '),
    reason: 'a range from below by a key on the first characters, KEY (u(2)): MySQL misses a text with a character without weight among them, and finds it with IGNORE INDEX' },

  // ---------- either is allowed ----------
  { id: 'children-go-first', receipt: 'children-go-first', part: ['joinwrites', 'fixed-writes'], kind: 'accepted', sql: /^DELETE \w+, ?\w+ FROM/, mysql: /^ERR 1451 /,
    reason: "a joined DELETE takes the rows of a child table before their parents'; MySQL refuses it or not, by the order its optimizer chooses" },
  { id: 'extreme-of-equal-texts', receipt: 'extreme-of-equal-texts', part: 'linked', kind: 'wrong', sql: /\bM(IN|AX)\(x\.b\)/,
    when: (d) => every(d, (c) => typeof c.nadb === 'string' && typeof c.mysql === 'string' && c.nadb !== c.mysql && c.nadb.replace(/ +$/, '') === c.mysql.replace(/ +$/, '')),
    reason: "MIN, MAX of 'a' and 'a ', equal in a collation with PAD SPACE: either; MySQL gives one or the other by the key it reads" },
  { id: 'mysql-by-clock-or-by-key', receipt: 'by-clock-or-by-key', part: ['moments', 'zones'], kind: ['wrong', 'accepted'], confirm: moments,
    reason: 'the hour that is there twice, or the one that is missing: MySQL finds other rows by a key than without one, nadb the same by both (docs/10)' },
  { id: 'joined-update-reads-own-write', receipt: 'joined-update-reads-own-write', part: 'joinwrites', kind: 'wrong',
    sql: /^UPDATE (\w+) (INNER )?JOIN (\w+) ON [^;]* SET (?=[^;]*\b(\1\.\w+=[^;,]*\b\3\.(\w+)\b[^;]*(?<![\w.])(?:\3\.)?\5=|\3\.\w+=[^;,]*\b\1\.(\w+)\b[^;]*(?<![\w.])(?:\1\.)?\6=))/,
    // (Only the values of the column set from the other table, the rows as
    // many, and MySQL's the one the other SET writes: T.c=N, or T.c=T.c+N.)
    when: (d, sql) => {
      const u = sql.split(';')[0];
      const set = [...u.matchAll(/(?:SET |, ?)\w+\.(\w+)=(?:\w+\.\w+|COALESCE\(\w+\.\w+,-?\d+\))(?=,| WHERE|$)/g)].map((m) => m[1]);
      const writes = [...u.matchAll(/(?:SET |, ?)((?:\w+\.)?\w+)=(?:\1\+)?(-?\d+)(?=,| WHERE|$)/g)].map((m) => ({ step: m[0].includes('+'), n: Number(m[2]) }));
      return writes.length > 0 && every(d, (c) => set.includes(c.column) && typeof c.nadb === 'number' && typeof c.mysql === 'number' && (c.nadb > 0 || c.nadb === -1 && u.includes(',-1)')) && c.mysql > 0
        && writes.some((w) => (w.step ? c.mysql - c.nadb === w.n : c.mysql === w.n)));
    },
    reason: 'UPDATE a JOIN b that sets a column of one table from a column of the other and that column too, where several rows join one: 12, 12, 12 or 12, 13, 13 or 13, 13, 13, by the order of the tables. MySQL lets its optimizer choose and gives all three; nadb goes by the order written' },

  // ---------- faults of nadb, what is stored or found wrongly first ----------
  { id: 'type-without-values', open: true, receipt: 'create-table-as-types', kind: 'type', when: (d) => typesAll(d, (x) => / text, no values$/.test(x)),
    reason: 'a computed column with only NULLs, or in an answer without rows, is typed as text; CREATE TABLE AS then makes a TEXT column of a number' },
  { id: 'exact-double-sum', open: true, receipt: 'sum-of-doubles', part: 'numbers', kind: 'wrong', sql: /^SELECT g, (SUM|AVG)\(/,
    when: (d) => every(d, (c) => typeof c.nadb === 'number' && typeof c.mysql === 'number' && Math.abs(c.nadb - c.mysql) <= 1e-13 * Math.max(1, Math.abs(c.nadb), Math.abs(c.mysql))),
    reason: 'SUM and AVG of DOUBLEs: nadb adds without rounding in between, MySQL one by one; mostly the last digits, but 1 and 0 for 1e16, 1, -1e16' },
  { id: 'quotient-of-many-digits', open: true, receipt: 'quotient-of-more-than-65-digits', part: 'numbers', kind: 'wrong', sql: / \/ /,
    // (Equal to the 9th decimal, and more than 65 digits before it ends.)
    when: (d) => every(d, (c) => [c.nadb, c.mysql].every((v) => /^-?\d{55,}\.\d{10,}$/.test(v)) && c.nadb.replace(/(\.\d{9}).*/, '$1') === c.mysql.replace(/(\.\d{9}).*/, '$1')),
    reason: 'a quotient with more than 65 digits: MySQL cuts it after 9 decimals and fills up with 0, nadb gives all of them' },
  { id: 'time-union-digits', open: true, receipt: 'union-of-times', part: 'fixed-times', kind: 'wrong', sql: /^SELECT tm FROM tmw UNION SELECT t3/, reason: 'UNION of TIME with other fractions of a second: nadb keeps 10:00:00 and 10:00:00.000 apart, a row too many, and CREATE TABLE AS makes a TEXT column of it' },
  { id: 'prefix-key-and-no-weight', open: true, receipt: 'prefix-key-and-no-weight', part: 'collations', kind: 'wrong', sql: /^SELECT id FROM co WHERE (\w) ?(IN |=|<|>)/,
    // (MySQL by the same key gives nadb's answer; by the table the right one.)
    confirm: (sql) => sql.replace(/^SELECT id FROM co WHERE (\w)/, 'SELECT id FROM co FORCE INDEX (k$1) WHERE $1'),
    reason: 'a key on the first characters, KEY (t(2)), misses equal texts with a character without weight among them. MySQL does so by the key too, but finds them without it and with IGNORE INDEX; nadb never does' },
  { id: 'date-beside-a-number', open: true, receipt: 'date-beside-a-number', part: 'datenumbers', kind: ['wrong', 'type'], sql: /^SELECT id, (SUM|AVG)\(IF\(id % 3, 5, dt\)\) OVER /,
    when: (d) => (d.kind === 'type' ? typesAll(d, (x, y) => /^v decimal/.test(x) && y === 'v double') : every(d, (c) => c.column === 'v' && Math.abs(c.nadb - c.mysql) <= 5.1e-5)),
    reason: 'a sum over rows of which some are numbers and some dates: a DOUBLE in MySQL, its AVG shown with four digits; a DECIMAL, and all digits, here' },
  { id: 'minus-zero', open: true, receipt: 'doubles-as-text', part: 'numbers', kind: 'wrong', sql: /^SELECT id, CONCAT\(/, when: (d) => every(d, (c) => c.nadb === '0' && c.mysql === '-0'),
    reason: 'a DOUBLE of minus zero is written as 0 in a text, MySQL writes -0' },
  { id: 'if-date-or-text', open: true, receipt: 'if-of-a-date-and-a-text', part: 'dates', kind: 'wrong', sql: /IF\(i > 0, (s, \w+|\w+, s)\)/,
    // (Seen: the same but for digits, or 0 where MySQL says NULL for a text that is no date.)
    when: (d) => every(d, (c) => c.digits || (c.nadb === '0' && c.mysql === null)),
    reason: 'UNIX_TIMESTAMP over IF of a date and a text that is no date: 0, MySQL NULL; other digits after the second' },
  { id: 'number-as-time', open: true, receipt: 'number-as-a-time', part: 'dates', kind: 'wrong', sql: /(MINUTE|SECOND|HOUR)\b.*\b\d{8}\b/, when: (d) => every(d, (c) => c.nadb === null && ['59', '838'].includes(String(c.mysql))),
    reason: "MINUTE, SECOND or HOUR of COALESCE(number, text) too large for a time: MySQL takes the text's 838:59:59, nadb gives NULL" },
  { id: 'seconds-of-time-text', open: true, receipt: 'seconds-with-digits', part: 'dates', kind: 'digits',
    reason: 'a date and time, or UNIX_TIMESTAMP, made from a text or a text interval has 6 digits after the second in MySQL' },
  { id: 'ansi-name-in-a-title', open: true, receipt: 'titles-under-ansi-quotes', part: 'modes', kind: 'name', when: (d) => d.nadb !== d.mysql && d.nadb.replace(/`/g, '"') === d.mysql,
    reason: 'with ANSI_QUOTES a computed column is headed `a` + 1 where MySQL heads it "a" + 1; a query around it does not find the column by its name' },
  { id: 'write-reads-its-own-table', open: true, receipt: 'write-reads-its-own-table', kind: ['accepted', 'code'], sql: /^(UPDATE|DELETE)\b/, mysql: /^ERR 1093 /,
    reason: 'a table that is written may be read in a subquery; MySQL refuses that, 1093' },
  { id: 'title-under-ansi-quotes', open: true, receipt: 'titles-under-ansi-quotes', part: 'fixed-spellings', kind: 'name', sql: /^SELECT "/,
    when: (d) => d.nadb.trim().replace(/`/g, '"').replace(/x "y/, 'x ""y') === d.mysql.trim(),
    reason: 'sql_mode ANSI_QUOTES: a computed column without AS is headed `a` + 1 where MySQL heads it "a" + 1 (docs/10)' },
  { id: 'range-below-zero', open: true, receipt: 'range-below-zero', part: 'windows', kind: 'accepted', sql: /ORDER BY u( DESC)? RANGE/, mysql: /^ERR 1690 BIGINT UNSIGNED/,
    reason: 'RANGE n PRECEDING on an unsigned column: MySQL fails where the bound would be below 0, as with any unsigned subtraction; nadb answers' },
  { id: 'mysql-1030-virtual-update', open: true, part: 'ignore', kind: 'wrong', sql: /^UPDATE lgi SET /, mysql: /Got error 1 - 'Operation not permitted' from storage engine/,
    reason: "SHOW WARNINGS after a strict UPDATE that fails on a VIRTUAL column: MySQL adds a second error, 1030 'Operation not permitted' from storage engine. No use to anybody, but we cannot show that it is wrong" },
  { id: 'alter-temporary-rows', open: true, part: 'fixed-temporary', kind: 'wrong', sql: /^ALTER TABLE tl/, nadb: /^ok 0 /, mysql: /^ok 1 /,
    reason: 'ALTER of a temporary table reports no rows; MySQL reports how many it has copied' },
  { id: 'json-decimal', open: true, receipt: 'json-type-of-a-decimal', part: 'fixed-json', kind: 'wrong', sql: /JSON_TYPE\(CAST\(1\.5 AS JSON\)\)/, reason: 'JSON_TYPE says DOUBLE for a DECIMAL' },
  { id: 'json-not-there', open: true, receipt: 'json-of-bytes-refused', part: 'fixed-json', kind: 'refused', sql: /JSON_ARRAY\(0x41\)/, nadb: /^ERR (1235|1064|3144) /,
    reason: 'binary data in JSON is refused' },
  { id: 'two-faults-group-and-having', open: true, part: 'titles', kind: 'code', sql: / GROUP BY .* HAVING /, nadb: /^ERR 1055 /, mysql: /^ERR 1054 .* in 'having clause'/,
    reason: 'an item that is not grouped, and an unknown name in HAVING' },
  { id: 'two-faults-in-alter', open: true, part: 'alters', kind: 'code', sql: /^ALTER TABLE al [^;]*, [^;]*$/, when: (d) => /^ERR 1054 /.test(d.nadb) && /^ERR 3959 /.test(d.mysql) || /^ERR 1061 /.test(d.nadb) && /^ERR 1072 /.test(d.mysql),
    reason: 'an ALTER with two faults, refused by both: a CHECK that names a renamed column or a name that is not there; two keys of one name or a key on no column' },
  { id: 'two-faults-in-group', open: true, part: 'titles', kind: 'code', sql: / GROUP BY [^ ]+, /, nadb: /^ERR (1052|1054) .*group statement/, mysql: /^ERR 1056 /,
    reason: 'GROUP BY of a sum, and of a name that is unknown or ambiguous' },
  { id: 'two-faults-having-and-order', open: true, part: 'titles', kind: 'code', sql: / HAVING .* ORDER BY /, nadb: /^ERR 1052 .*order clause/, mysql: /^ERR 1054 .* in 'having clause'/,
    reason: 'an unknown name in HAVING, and an ambiguous one in ORDER BY' },
  { id: 'group-over-using', open: true, receipt: 'grouped-through-an-outer-join', part: 'titles', kind: 'accepted', sql: / (LEFT|RIGHT) JOIN tb USING .* GROUP BY /, mysql: /^ERR 1055 /,
    reason: 'a column that USING makes equal to a grouped one counts as grouped through a LEFT or RIGHT JOIN too, where MySQL has 1055' },
  { id: 'having-a-repeated-group', open: true, receipt: 'grouped-through-an-outer-join', part: 'titles', kind: 'accepted', sql: / GROUP BY .* HAVING /, mysql: /^ERR 1054 .*having clause/,
    reason: 'HAVING of a column that is grouped twice, or only equal to a grouped one through USING, is answered; MySQL has 1054' },
  { id: 'variable-decimal-digits', open: true, receipt: 'create-table-as-types', part: 'variables', kind: 'type', sql: /^SET @n = 1.5/,
    reason: 'a variable holding a DECIMAL is a column of its own digits, in MySQL of 30' },
  { id: 'variable-that-is-no-date', open: true, receipt: 'date-above-a-variable-refused', part: 'fixed-text', kind: 'refused', sql: /^SELECT COUNT\(\*\) FROM uw WHERE d > @w/, nadb: /^ERR 1525 /,
    reason: "d > @v (all but =) with a text that is no date: refused with 1525, MySQL compares it as a column's text" },
  { id: 'parameter-after-its-table-changed', open: true, part: 'modes', kind: ['digits', 'wrong'], sql: /^SELECT 1; ALTER TABLE mod_d .* after the prepare(, and back)?; SELECT id, LEAST\(t, \?\) v/,
    reason: 'LEAST(datetime, ?) once its own table was altered and a value of another kind came: MySQL writes a date with a time and six digits, the same moment; and a number after a date is NULL there, here a text that is compared' },
  { id: 'parameter-type-without-values', open: true, part: 'params', kind: 'type', when: (d) => typesAll(d, (x, y) => /, no values$/.test(x) && /, no values$/.test(y)),
    reason: 'an answer without rows, or with only NULLs, after a statement was prepared again for the kind of a value: MySQL types it by the value it had then (docs/10)' },
  { id: 'parameter-type-after-another', open: true, part: 'params', kind: 'type', sql: /^SELECT id, (IF\(g = 1, \?, i|COALESCE\(d, \?)\)/, when: (d) => typesAll(d, (x, y) => / double$/.test(x) && / int$/.test(y) || / date$/.test(x) && / text$/.test(y)),
    reason: 'after a statement was prepared again, a whole DOUBLE beside an INT is a DOUBLE column here, an INT in MySQL, and a NULL beside a DATE a DATE here, a text in MySQL; the values are the same' },
  { id: 'oneof-strict-write', open: true, part: 'oneof', kind: 'accepted', sql: /^strict: (DELETE|UPDATE)/,
    reason: 'a strict write that makes a number or a date of a text that is none is refused by MySQL (1292), not always here' },
  { id: 'oneof-beside-a-date', open: true, part: 'oneof', kind: ['wrong', 'accepted', 'refused', 'code'], sql: /oo\.[dm]\b|op\.[dm]\b|DATE'|TIMESTAMP'/,
    reason: 'a date beside a number, or beside a text that is no date (in a list, after CASE x WHEN, as a parameter): MySQL compares some of them another way' },
  { id: 'oneof-parameter', open: true, part: 'oneof', kind: ['wrong', 'refused', 'code', 'digits'], sql: / -- with /,
    reason: 'a parameter among the values: beside a number a text that is none is 0 here, also for LIKE, and signed beside an UNSIGNED' },
  { id: 'oneof-case-when', open: true, part: 'oneof', kind: 'wrong', sql: /^\w+: SELECT id, CASE /, reason: 'CASE x WHEN text WHEN number: MySQL compares x with each in the type of all of a kind, nadb with each by itself' },
  { id: 'oneof-digits-of-a-number', open: true, part: 'oneof', kind: ['wrong', 'digits'], sql: / LIKE |^\w+: SELECT (COUNT\(DISTINCT|MIN\()/, reason: 'IF or CASE of a DECIMAL and a DOUBLE as a text: MySQL writes 0.00, nadb 0, or the other way round' },
  { id: 'oneof-list-of-texts-and-numbers', open: true, part: 'oneof', kind: 'refused', sql: /^strict: .* IN \(/, nadb: /^ERR 1292 /,
    reason: 'text IN (text, number) in a strict write: MySQL stops at the first that is equal, nadb reads the text as a number first and refuses' },
  { id: 'oneof-unsigned', open: true, part: 'oneof', kind: 'type', sql: /^\w+: SELECT MIN\(/, reason: 'the column of a MIN or MAX over IFNULL, IF or CASE: UNSIGNED is told as signed, a number beside a parameter as another kind of number; the values are the same' },
  { id: 'oneof-digits-in-a-union', open: true, part: 'oneof', kind: 'wrong', sql: /UNION/, reason: 'IFNULL(int, decimal) in a UNION with a text: MySQL writes 7.00 there, nadb 7' },
  { id: 'parameter-decimal-in-a-branch', open: true, part: 'params', kind: 'type', sql: /^SELECT id, (IF|CASE|NULLIF)\b/, when: (d) => typesAll(d, (x, y) => / (text|int|decimal\(\d+\))(, no values)?$/.test(x) && / decimal\(30\)(, no values)?$/.test(y)),
    reason: 'a parameter beside a DECIMAL in IF, CASE and NULLIF: the column is a DECIMAL with 30 digits in MySQL, one with the digits of the values here; the values are the same (docs/10)' },
  { id: 'type-loses-unsigned', open: true, receipt: 'create-table-as-types', part: ['windows', 'fixed-windows', 'fixed-text', 'fixed-json', 'fixed-bytes'], kind: 'type',
    when: (d) => typesAll(d, (x, y) => (/ int$/.test(x) && / int unsigned$/.test(y)) || / text, no values$/.test(x)),
    reason: 'a computed column of unsigned numbers is typed as signed' },
  { id: 'type-of-seconds', open: true, part: 'dates', kind: 'type', when: (d) => typesAll(d, (x, y) => /time\(\d\)/.test(x) && /time\(\d\)/.test(y) || (/ text/.test(x) && / decimal/.test(y))),
    reason: 'SEC_TO_TIME and dates made from texts say another number of digits after the second; UNIX_TIMESTAMP of a fraction is typed as text' },
  // (The database entry of the catalog will settle this one.)
  { id: 'database-dropped', open: true, part: 'presets', kind: ['wrong', 'code', 'accepted', 'refused', 'type'], sql: /DROP DATABASE/, when: (d) => /^ERR (1046|1049) /.test(d.mysql) && /^(ERR (1146|1050) |ok|\d+ rows)/.test(d.nadb) || /^ERR 1050 /.test(d.nadb) || every(d, (c) => /_pre$/.test(c.nadb) && [null, 'none'].includes(c.mysql) || c.column === 'd' && c.nadb === 0),
    reason: 'a database is there as long as it has a table: DROP DATABASE of the chosen one leaves it chosen, where MySQL has none then, and says 1049 of one that is gone' },
  { id: 'set-read-when-it-runs', open: true, part: 'presets', kind: ['wrong', 'code', 'accepted', 'refused', 'type', 'digits'], sql: /; prepare SET (nope|NAMES (nope|latin1|\?)|autocommit = \?|sql_select_limit = \?|last_insert_id) ?/,
    reason: 'a wrong name or value in a SET is found when it runs, not at the prepare; a parameter is taken as its value, also where MySQL takes none; SET last_insert_id is refused' },
  { id: 'column-read-when-it-runs', open: true, receipt: 'prepare-looks-up-no-names', part: 'presets', kind: ['wrong', 'code', 'accepted', 'refused', 'type', 'digits'], sql: /; prepare SELECT nope;/, reason: 'an unknown column is found when it runs, not at the prepare' },
  // (MySQL refuses the prepare under ANSI_QUOTES, so the driver prepares again without it.)
  { id: 'quoted-name-read-when-it-runs', open: true, receipt: 'prepare-looks-up-no-names', part: 'modes', kind: 'refused', sql: /^SET sql_mode = 'ANSI(_QUOTES)?'; .* after the prepare.*; SELECT CONCAT\(\?, "dq"\)$/, nadb: /^ERR 1054 Unknown column 'dq'/, reason: 'an unknown column is found when it runs, not at the prepare' },
  { id: 'prepare-of-what-nadb-has-not', open: true, part: 'unprepared', kind: ['refused', 'accepted', 'code'], sql: /^(binary|named): (CALL |ANALYZE TABLE t (UPDATE|DROP) HISTOGRAM|SELECT 1 INTO (OUT|DUMP)FILE|BEGIN SELECT|EXPLAIN (PARTITIONS|EXTENDED)|TABLE$|\/\*!99999)/,
    reason: 'the prepare of a statement that nadb does not have, or that is none, is taken or refused in another way than in MySQL' },
  { id: 'settings-not-kept', open: true, part: 'presets', kind: 'wrong', sql: /; prepare SET (@a = LAST_INSERT_ID\(9\)|unique_checks = 0);/, when: (d) => every(d, (c) => /^(last|last_insert_id|unique_checks)$/.test(c.column)),
    reason: 'SET @a = LAST_INSERT_ID(9) does not set it for later statements, and @@unique_checks always says 1 (not only prepared)' },
  { id: 'variable-of-a-quotient', open: true, part: 'presets', kind: ['wrong', 'code', 'accepted', 'refused', 'type', 'digits'], sql: /; prepare SET @a = 1 \/ 3;/, when: (d) => every(d, (c) => c.column === 'a'), reason: 'SET @a = 1/3 keeps the four digits that are shown, MySQL nine' },
  { id: 'no-date-beside-a-date', open: true, receipt: 'prepared-no-date-beside-a-date', part: 'between', kind: ['wrong', 'type'], sql: /^its table .*\b[dt] [=<] \?.* -- with (""|"6"|"7x"|"b-7"|6|1\.5)(;|$)/, when: (d) => /^ok/.test(d.nadb) || every(d, (c) => c.nadb === null && /^[01]$/.test(c.mysql)),
    reason: 'after a change of its table a value that is no date is NULL beside a date, in MySQL smaller than every date' },
  { id: 'prepared-times-in-a-list', open: true, receipt: 'prepared-times-in-a-list', part: 'between', kind: 'wrong', sql: /(WHERE|\() ?h (NOT )?IN \(\?, \?\)/, reason: 'h IN (?, ?) beside a TIME finds times that MySQL does not' },
  { id: 'between-with-null', open: true, receipt: 'between-with-null', part: 'between', kind: 'wrong', sql: /[dthif] (NOT )?BETWEEN \? AND \?\)?( ORDER BY id)? -- with (null and|.* and null)/, reason: 'x NOT BETWEEN NULL AND y is always NULL; it is true where x is above y' },
  { id: 'prepared-text-among-numbers', open: true, receipt: 'prepared-date-text-for-a-decimal', part: 'between', kind: 'wrong', sql: /(IF\(g = 1, \?, [if]\)|CASE WHEN g = 1 THEN \? ELSE [if] END) LIKE '%05-06%' -- with "2024-/, reason: 'IF(g = 1, ?, number) given a date text: MySQL leaves the text, nadb takes a number' },
  { id: 'prepared-decimal-as-text', open: true, receipt: 'prepared-decimal-stored-as-text', part: 'between', kind: ['wrong', 'type', 'digits'], sql: /COALESCE|IF|CASE|LEAST/, when: (d) => /^x decimal\(\d+\)$/.test(d.nadb) && /^x decimal\(\d+\)$/.test(d.mysql) || every(d, (c) => c.nadb != null && c.mysql != null && /\.\d*0{20,}\|?$/.test(c.nadb.length > c.mysql.length ? c.nadb : c.mysql) && parseFloat(c.nadb) === parseFloat(c.mysql)),
    reason: 'a prepared DECIMAL has 30 digits after the point, also as a text, or, after PREPARE, too few' },
  { id: 'view-text', open: true, receipt: 'view-as-it-was-written', part: 'fixed-views', kind: 'wrong', sql: /^SHOW CREATE (VIEW|TABLE) v2$/,
    reason: 'SHOW CREATE VIEW gives the query as it was written; MySQL writes it out with full names' },
  { id: 'view-columns', open: true, receipt: 'view-as-it-was-written', part: 'fixed-views', kind: 'wrong', sql: /^SHOW COLUMNS FROM v/, when: (d) => every(d, (c) => ['Null', 'Default'].includes(c.column)),
    reason: 'SHOW COLUMNS of a view says every column may be NULL' },
  { id: 'type-of-number-or-date', open: true, receipt: 'create-table-as-types', part: 'dates', kind: 'type', sql: /COALESCE\((\d{8}, .+|.+, \d{8})\)/, reason: 'COALESCE of a number and a date is typed as a number; MySQL makes it a text' },
  { id: 'window-error-codes', open: true, part: 'fixed-windows', kind: 'code', sql: /^UPDATE wf SET x=ROW_NUMBER|NTILE\(x\)/,
    reason: 'a window function where none may be, or NTILE of a column: refused with another number' },
  { id: 'double-exponent-as-text', open: true, receipt: 'doubles-as-text', part: 'numbers', kind: 'wrong', sql: /^SELECT id, CONCAT\(/,
    when: (d) => every(d, (c) => /e-\d+$/.test(c.mysql) && !/e/.test(c.nadb) && Number(c.nadb) === Number(c.mysql)),
    reason: 'a small DOUBLE of many digits is written out in a text, 0.0000444..., where MySQL writes 4.444...e-5' },
];
