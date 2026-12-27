// The differences from MySQL that have a name, by reason.
//
// An entry excuses a difference only when everything in it fits:
//   kind    what sort of difference (see lib/compare.js)
//   part    where it may turn up
//   sql, nadb, mysql   the statement and the two answers, as patterns
//   when    a test of the difference itself: d.cells has the cells that differ
//           ({ column, nadb, mysql, digits: true when only the digits do }),
//           d.lengths the numbers of rows when those do, and d.otherPlan is true
//           when MySQL gives nadb's answer itself once its optimizer is held back
//
// Without `open` the difference is accepted: it is in docs/10 or the roadmap,
// or MySQL's answer is the odd one. With `open: true` it is a defect that has
// a name so that it is counted in one line, but the run still fails: take the
// entry out when it is fixed. Keep entries narrow: `compare.js --plant` shows
// whether one also excuses answers that are plainly wrong.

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

module.exports = [
  // ---------- accepted ----------
  { id: 'mysql-by-plan', kind: 'wrong', when: (d) => d.otherPlan === true,
    reason: 'MySQL has two answers: with parts of its optimizer switched off it gives the one nadb gives' },
  { id: 'write-reads-its-own-table', kind: ['accepted', 'code'], sql: /^(UPDATE|DELETE)\b/, mysql: /^ERR 1093 /,
    reason: 'a table that is written may be read in a subquery; MySQL refuses that (docs/10)' },
  { id: 'children-go-first', part: ['joinwrites', 'fixed-writes'], kind: 'accepted', sql: /^DELETE \w+, ?\w+ FROM/, mysql: /^ERR 1451 /,
    reason: 'a joined DELETE takes the rows of a child table before their parents\' (docs/10)' },
  { id: 'joins-mix-collations', part: 'jointypes', kind: 'accepted', mysql: /^ERR 1267 /,
    reason: 'a join of two columns with other collations is answered; MySQL refuses it (docs/10)' },
  { id: 'spaces-in-bin-joins', part: ['jointypes', 'fixed-text'], kind: 'wrong', sql: /\w\.k=(UPPER\()?\w\.s\b|\w\.s\)?=\w\.k\b/,
    reason: 'a _bin column joined with a _0900_ column: values that differ in trailing spaces only (docs/10)' },
  { id: 'big-numbers-as-doubles', part: 'jointypes', kind: 'wrong', sql: /\w\.[un](\+1)?=\w\.f\b|\w\.f=\w\.[un]\b/,
    reason: 'whole numbers above 2^53 joined with a DOUBLE (docs/10)' },
  { id: 'ci-column-with-bin-subquery', part: 'fixed-text', kind: 'wrong', sql: /WHERE s (=|IN) \(SELECT k FROM/,
    reason: 'a case-insensitive column compared with a subquery on a _bin column (roadmap M2.3)' },
  { id: 'range-below-zero', part: 'windows', kind: 'accepted', sql: /ORDER BY u( DESC)? RANGE/, mysql: /^ERR 1690 BIGINT UNSIGNED/,
    reason: 'RANGE n PRECEDING on an unsigned column: MySQL fails where the bound would be below 0' },
  { id: 'min-of-its-own-order', part: 'windows', kind: 'wrong', sql: /M(IN|AX)\((ABS\(x\)|[^()]+)\) OVER \((?:[^()]|\([^()]*\))*ORDER BY \2(?= |,|\)|$)/,
    when: (d, sql) => every(d, (c) => c.nadb !== null && (c.mysql === null || (c.mysql === '0' && /COALESCE\(M(IN|AX)/.test(sql)))),
    reason: 'MIN or MAX ordered by its own argument: MySQL gives NULL when the first row is NULL, though aggregates skip NULL' },
  { id: 'distinct-not-exists', part: 'nesting', kind: 'wrong', sql: /^SELECT DISTINCT q0\.y, q0\.x FROM ns2 q0 WHERE (q0\.\S+ \S+ \S+ (AND|OR) )?NOT EXISTS/, when: (d) => !!d.lengths && d.lengths[0] > d.lengths[1],
    reason: 'DISTINCT on the columns of an index with NOT EXISTS: MySQL loses rows, and finds them with IGNORE INDEX' },
  { id: 'whole-key-with-average', part: 'nesting', kind: 'wrong', sql: /\bid = \(SELECT AVG\(/, when: (d) => !!d.lengths && d.lengths[0] < d.lengths[1],
    reason: 'a primary key compared with the AVG of a subquery: MySQL cuts it to a whole number and finds id 1 for 1.3333' },
  { id: 'json-last-digit', part: 'jsondocs', kind: 'wrong', when: (d) => every(d, (c) => nearly(c.nadb, c.mysql)),
    reason: 'the last digit of a double in a JSON document: MySQL reads 25e119 as 2.4999999999999998e120' },
  { id: 'time-between-no-time', part: 'fixed-times', kind: 'wrong', sql: /WHERE tm BETWEEN ('nope'|s) AND/, reason: 'TIME BETWEEN with a bound that is no time (docs/10)' },
  { id: 'time-in-mixed-list', part: 'fixed-times', kind: 'wrong', sql: /WHERE tm IN \(s,'10:0'\)/, reason: 'TIME IN a list of columns and constants (docs/10)' },
  { id: 'time-union-digits', part: 'fixed-times', kind: 'wrong', sql: /^SELECT tm FROM tmw UNION SELECT t3/, reason: 'UNION of TIME with other fractions of a second (docs/10)' },
  { id: 'having-without-group', part: 'fixed-times', kind: 'accepted', sql: /HAVING COUNT\(\*\)/, mysql: /^ERR 1140 /, reason: 'a column that is not grouped is not refused (docs/10)' },
  { id: 'if-date-or-text', part: 'dates', kind: 'wrong', sql: /IF\(i > 0, (s, \w+|\w+, s)\)/, when: (d) => every(d, (c) => c.mysql === null || c.nadb === null || c.digits),
    reason: 'IF over a date and a text that is no date (docs/10)' },
  { id: 'json-decimal', part: 'fixed-json', kind: 'wrong', sql: /JSON_TYPE\(CAST\(1\.5 AS JSON\)\)/, reason: 'JSON_TYPE says DOUBLE for a DECIMAL (docs/10)' },
  { id: 'json-search-last', part: ['json', 'fixed-json'], kind: 'wrong', sql: /JSON_SEARCH\(/, when: (d) => every(d, (c) => /\[last/.test(c.mysql) && !/\[last/.test(c.nadb)),
    reason: 'JSON_SEARCH writes $[1] where MySQL writes $[last] (docs/10)' },
  { id: 'json-not-there', part: 'fixed-json', kind: 'refused', sql: /JSON_STORAGE_SIZE|DEFAULT 'q' ON EMPTY|JSON_ARRAY\(0x41\)/, nadb: /^ERR (1235|1064|3144) /,
    reason: 'JSON storage functions, DEFAULT ... ON EMPTY and binary data in JSON (docs/10)' },
  { id: 'decimal-38', part: 'fixed-json', kind: 'refused', sql: /9{38}\*9/, nadb: /^ERR 1690 DECIMAL/, reason: 'decimals past 38 digits (docs/10)' },
  { id: 'views-are-read-only', part: 'fixed-views', kind: 'wrong', sql: /IS_UPDATABLE/, when: (d) => every(d, (c) => c.column === 'IS_UPDATABLE' && c.nadb === 'NO'),
    reason: 'no view is updatable (roadmap M2.5)' },

  // ---------- open: found by compare.js, not fixed ----------
  { id: 'type-without-values', open: true, kind: 'type', when: (d) => typesAll(d, (x) => / text, no values$/.test(x)),
    reason: 'a computed column with only NULLs, or in an answer without rows, is typed as text' },
  { id: 'type-of-subquery', open: true, part: 'nesting', kind: 'type', when: (d) => typesAll(d, (x, y) => /^v text/.test(x) && /^v decimal/.test(y)),
    reason: 'SUM or AVG from a subquery used as a value is typed as text, not DECIMAL' },
  { id: 'type-loses-unsigned', open: true, part: ['windows', 'fixed-windows', 'fixed-text', 'fixed-json'], kind: 'type',
    when: (d) => typesAll(d, (x, y) => (/ int$/.test(x) && / int unsigned$/.test(y)) || / text, no values$/.test(x)),
    reason: 'a computed column of unsigned numbers is typed as signed' },
  { id: 'type-of-union', open: true, part: 'unions', kind: 'type',
    reason: 'a UNION column is typed by the values it has: a member without rows, or a NULL, is left out of it or makes it text' },
  { id: 'digits-of-union', open: true, part: 'unions', kind: ['digits', 'wrong'], sql: /WHERE (i > 9|id < \d)|\bNULL( c\d)?(,| FROM)/,
    reason: 'the same: a member without rows does not make the column a text, so numbers are padded, and sorted as numbers' },
  { id: 'round-adds-digits', open: true, part: 'numbers', kind: ['type', 'digits', 'wrong'], sql: /ROUND\(/, when: (d) => !d.cells || every(d, (c) => near(c, 1e-4)),
    reason: 'ROUND(x, n) has n digits also when x has fewer (MySQL keeps those of x), and none when x is an IF with a whole number in it; a division of it follows' },
  { id: 'mixed-types', open: true, part: 'numbers', kind: ['digits', 'wrong'], sql: /(COALESCE|IF|CASE)\b/,
    // One step of the digit rounded to, summed over a group; a remainder of
    // a DOUBLE may also jump from 0 to the whole divisor.
    when: (d, sql) => every(d, (c) => c.digits || near(c, 1e-2) || (c.nadb !== null && c.mysql !== null && (/ % /.test(sql) || Math.abs(c.nadb - c.mysql) <= (/ROUND\(.*,1\)/.test(sql) ? 0.1001 : 0.001)))),
    reason: 'COALESCE, IF and CASE of mixed number types stay the type of the value taken, not the common one: other digits, and DECIMAL arithmetic where MySQL has DOUBLE' },
  { id: 'sum-of-division', open: true, part: 'numbers', kind: 'wrong', sql: /^SELECT g, (SUM|AVG)\(.*(\/|%|DIV)/, when: (d) => every(d, (c) => near(c, 2e-2)),
    reason: 'SUM and AVG of a division: the last digits differ, as the terms are rounded elsewhere' },
  { id: 'small-double-text', open: true, part: 'numbers', kind: 'wrong', sql: /^SELECT id, CONCAT\(/, when: (d) => every(d, (c) => (/e-\d+$/.test(c.mysql) && Number(c.nadb) === Number(c.mysql)) || (c.nadb === '0' && c.mysql === '-0')),
    reason: 'a DOUBLE below 1e-4 in a text: 0.0000714, MySQL writes 7.14e-5' },
  { id: 'half-of-double', open: true, part: 'numbers', kind: 'wrong', sql: /AS SIGNED\)|ROUND\((COALESCE|IF|CASE)\b.*,-1\)/,
    when: (d, sql) => every(d, (c) => c.nadb !== null && c.mysql !== null && (/,-1\)/.test(sql) ? Math.abs(c.nadb - c.mysql) === 10 : Math.abs(c.nadb - c.mysql) <= (/^SELECT g/.test(sql) ? 8 : 1))),
    reason: 'a half in a DOUBLE column, by CAST(... AS SIGNED) or ROUND of a mixed value: MySQL rounds to the even number (-22.5 to -22), nadb away from zero' },
  { id: 'minus-zero', open: true, part: 'numbers', kind: 'wrong', sql: /^SELECT id, CONCAT\(/, when: (d) => every(d, (c) => c.nadb === '0' && c.mysql === '-0'),
    reason: 'a DOUBLE of minus zero is written as 0 in a text, MySQL writes -0' },
  { id: 'seconds-of-time-text', open: true, part: 'dates', kind: 'digits',
    reason: 'a date and time, or UNIX_TIMESTAMP, made from a text or a text interval has 6 digits after the second in MySQL' },
  { id: 'type-of-seconds', open: true, part: 'dates', kind: 'type', when: (d) => typesAll(d, (x, y) => /time\(\d\)/.test(x) && /time\(\d\)/.test(y) || (/ text/.test(x) && / decimal/.test(y))),
    reason: 'SEC_TO_TIME and dates made from texts say another number of digits after the second; UNIX_TIMESTAMP of a fraction is typed as text' },
  { id: 'json-from-if', open: true, part: 'json', kind: 'wrong', sql: /^SELECT id FROM jsf WHERE IF\(/,
    reason: 'JSON given by IF() as a condition: JSON true counts as false' },
  { id: 'drop-table-count', open: true, kind: 'wrong', sql: /^DROP TABLE /, nadb: /^ok [1-9] changed 0$/, mysql: /^ok 0 changed 0$/,
    reason: 'DROP TABLE reports the number of tables as rows changed' },
  { id: 'view-text', open: true, part: 'fixed-views', kind: 'wrong', sql: /^SHOW CREATE (VIEW|TABLE) v2$/,
    reason: 'SHOW CREATE VIEW gives the query as it was written; MySQL writes it out with full names' },
  { id: 'view-columns', open: true, part: 'fixed-views', kind: 'wrong', sql: /^SHOW COLUMNS FROM v/, when: (d) => every(d, (c) => ['Null', 'Default'].includes(c.column)),
    reason: 'SHOW COLUMNS of a view says every column may be NULL' },
  { id: 'show-tables-title', open: true, part: 'fixed-views', kind: 'name', sql: /^SHOW FULL TABLES LIKE/,
    reason: 'the column title of SHOW TABLES LIKE lacks the pattern' },
  { id: 'row-as-it-was', open: true, part: 'fixed-writes', kind: 'wrong', sql: /^(REPLACE|INSERT) INTO md .*'y'|"a": 2/, nadb: /^ok/, mysql: /^ok 1/,
    reason: 'REPLACE by the same row, or ON DUPLICATE KEY UPDATE that changes nothing: other count of rows' },
  { id: 'time-in-subquery', open: true, part: 'fixed-times', kind: 'wrong', sql: /tm IN \(SELECT s FROM/, reason: 'TIME IN (SELECT text): compared as times, MySQL as texts' },
  { id: 'date-in-numbers', open: true, part: 'fixed-times', kind: 'wrong', sql: /d IN \(20260302, 5\)/, reason: 'DATE IN (a date as number, a number that is no date) finds the row; MySQL does not' },
  { id: 'avg-of-time', open: true, part: 'fixed-times', kind: 'digits', sql: /AVG\(tm\)/, reason: 'AVG of a TIME has 9 digits, MySQL 4' },
  { id: 'convert-tz-1970', open: true, part: 'dates', kind: 'wrong', sql: /CONVERT_TZ\(/, when: (d) => every(d, (c) => /^(1969-12-31|1970-01-01)/.test(c.nadb) && /^1970-01-01/.test(c.mysql)),
    reason: 'CONVERT_TZ of 1970-01-01 00:00:00: out of its range for MySQL, which gives it back as it is' },
  { id: 'date-with-mixed-value', open: true, part: 'dates', kind: 'wrong', sql: /WHERE d (<|<=|>|>=) (COALESCE|IF)\(/,
    reason: 'a DATE next to COALESCE or IF of dates and texts: MySQL compares the days only, nadb the time too' },
  { id: 'no-date-in-coalesce', open: true, part: 'dates', kind: 'accepted', sql: /WHERE (d|dt|d3) (<|<=|>|>=) COALESCE\(/, mysql: /^ERR 1525 /,
    reason: 'a text that is no date, given by COALESCE, is not refused next to a date' },
  { id: 'type-of-number-or-date', open: true, part: 'dates', kind: 'type', sql: /COALESCE\((\d{8}, \w+|\w+, \d{8})\)/, reason: 'COALESCE of a number and a date is typed as a number; MySQL makes it a text' },
  { id: 'number-as-time', open: true, part: 'dates', kind: 'wrong', sql: /(MINUTE|SECOND|HOUR)\b.*\b\d{8}\b/, when: (d) => every(d, (c) => c.nadb === null && ['59', '838'].includes(String(c.mysql))),
    reason: 'HOUR, MINUTE or SECOND of a number too large for a time: MySQL takes 838:59:59, nadb gives NULL' },
  { id: 'json-value-errors', open: true, part: 'fixed-json', kind: ['wrong', 'refused'], sql: /JSON_VALUE\(('\{bad'|'\{"a":"12x"\}'|JSON_OBJECT)/,
    reason: 'JSON_VALUE: a value that does not fit RETURNING, and a broken document, are NULL in MySQL; nadb gives 0, a cut text, and an error' },
  { id: 'window-error-codes', open: true, part: 'fixed-windows', kind: 'code', sql: /^UPDATE wf SET x=ROW_NUMBER|NTILE\(x\)/,
    reason: 'a window function where none may be, or NTILE of a column: refused with another number' },
];
