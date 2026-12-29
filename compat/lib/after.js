// Rows are compared on the connection which did the write, before a
// rollback. A table need not have a key. Sort copies by the complete row
// so scan order does not matter, keeping duplicates and NULLs.
const write = sql => /^\s*(INSERT|UPDATE|DELETE|REPLACE)\b/i.test(sql);
const key = row => JSON.stringify(row);
function ordered(answer) {
  if (!answer.rows) return answer;
  const rows = answer.rows.map(r => [key(r), r]).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  return { ...answer, rows: rows.map(x => x[1]) };
}

// A generator may update through a join or cascade to a second table.
// Read each of its tables, including a second database where used.
async function inspect(tables, both, judge) {
  let same = true;
  for (const table of tables) {
    const sql = 'SELECT * FROM ' + table;
    const [a, b] = await both(sql);
    if (!await judge(sql, ordered(a), ordered(b))) same = false;
  }
  return same;
}

// The two expression checks have a small fixed fixture, a primary key in
// column zero and only INSERT or DELETE. Represent an unchanged row by
// its id. Include the full answer if that invariant was broken.
function inserted(expected, actual) {
  return key(actual) === key(expected) ? 'ok' : 'rows ' + key(actual);
}
function deleted(before, after, error) {
  const ids = after.map(row => row[0]);
  if (error && key(before) === key(after)) return error;
  const kept = before.filter(row => ids.includes(row[0]));
  return ids.join('') + (error || key(kept) !== key(after) ? '|' + key([error, after]) : '');
}

// The setup statements in the generators are simple single-table writes.
function target(sql) {
  const t = sql.match(/^\s*(?:INSERT|REPLACE|UPDATE|DELETE)\s+(?:IGNORE\s+)?(?:(?:INTO|FROM)\s+)?([^\s(]+)/i);
  if (!t) throw new Error('No target for ' + sql);
  return t[1];
}

module.exports = { target, write, ordered, inspect, inserted, deleted };
