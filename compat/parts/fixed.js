// Lists of statements written by hand, in fixed/*.sql, run in order. Titles
// of the columns are compared too.
const list = (name, about, tables) => ({ name: 'fixed-' + name, about: 'fixed list: ' + about, file: name, tables, names: true });
module.exports = [
  list('views', 'views, what they may and may not do, and what lists them', []),
  list('temporary', 'temporary tables of one connection', []),
  list('unions', 'UNION: types, order, members', ['un1', 'un2']),
  list('windows', 'window functions and their errors', ['wf']),
  list('json', 'JSON functions one by one', ['jsa', 'jsb']),
  list('times', 'dates and TIME compared with texts, numbers and each other', ['tme', 'tmw', 'tbw']),
  list('counter', 'the next AUTO_INCREMENT value in SHOW CREATE TABLE', ['cta', 'ctb', 'ctc', 'ctd', 'cte', 'ctf']),
  list('clock', 'SET timestamp: what NOW() says', ['cl']),
  list('subqueries', 'subqueries that many rows ask', ['sp', 'sd']),
  list('writes', 'UPDATE and DELETE over joins, with their errors', ['ma', 'mb', 'mc']),
  list('text', 'collations through functions, joins, groups and subqueries', ['tca', 'tcb', 'tcq', 'tcr', 'lv', 'lk']),
  list('order', 'constants and user variables in ORDER BY and GROUP BY', ['ov']),
  list('settings', 'what SET, READ ONLY and sql_mode change, and rows counted', ['sta', 'stb', 'stc', 'ste']),
  list('zones', 'SET time_zone: TIMESTAMP columns and functions', ['zna', 'znb']),
  list('values', 'the types of COALESCE, IF, CASE and UNION, dates next to mixed values, JSON as a condition, PI(), typed literals', ['va']),
  list('bytes', 'binary strings that are no UTF-8: comparisons, sorts, joins, functions', ['bya', 'byk']),
  list('functions', 'functions one by one: bits, angles, addresses, UUID, AES, RAND(n), LAST_INSERT_ID(n), JSON_VALUE ... ON EMPTY, and their errors', ['fna', 'fnb', 'fnq1', 'fnq2', 'fnq3', 'fnq4', 'fnq5']),
  list('syntax', 'rows, ANY and ALL, ESCAPE, USING and NATURAL, hints, TABLE and VALUES, INSERT SET, LATERAL, := in a query', ['sya', 'syb', 'syc']),
  list('spellings', 'other ways to write a thing: types, literals, WITH before a write; sql_select_limit, sql_safe_updates, sql_mode ANSI', ['spa', 'spb', 'spc', 'spd']),
  list('written', "dates and X'41' in what is written: SET, VALUES, generated columns, CHECK, and as errors; JSON_CONTAINS of arrays", ['dn', 'ck', 'hx', 'q', 'jc', 'e']),
  list('generated', 'GENERATION_EXPRESSION of generated columns', ['gx']),
  list('checks', 'CHECK constraints: what they stop, ALTER TABLE, what is refused', ['cka', 'ckb', 'ckc']),
  list('keynames', 'columns that foreign keys refer to, renamed, changed and dropped; RENAME TO with other changes', []),
  list('waits', 'innodb_lock_wait_timeout and lock_wait_timeout', []),
];
