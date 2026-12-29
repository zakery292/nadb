// Rank each answer against the same reference, retaining where the
// damage was found. A repair cannot pay for another loss.
const { compare } = require('./compare');

// Use column numbers. Two projected columns can have the same name.
// Keep both levels for a wrong value: changing it to different digits
// of the right number is an improvement in the same cell.
function cellDifference(a, row, b, expected, col) {
  const project = (r, side) => ({ names: ['v'], types: [side.types[col]], rows: [[r[col]]] });
  return compare(project(row, a), project(expected, b))?.kind;
}

function cells(a, row, b, expected, label, score) {
  let wrong = false;
  for (let col = 0; col < expected.length; col++) {
    const kind = cellDifference(a, row, b, expected, col);
    if (kind === 'wrong' || kind === 'digits') score.damage.push('changed ' + label + '.' + col);
    if (kind === 'wrong') {
      score.damage.push('wrong ' + label + '.' + col);
      wrong = true;
    }
  }
  return wrong;
}

// Tuple keys are unique in the generated projections (including joins).
// A duplicate in the reference needs multiset matching instead.
function byKey(a, b, key, score) {
  const wanted = new Map(b.rows.map(row => [key(row), row]));
  const positions = b.rows.map(key);
  const matched = [];
  for (const row of a.rows) {
    const id = key(row), expected = wanted.get(id);
    if (!expected) {
      score.extra++;
      score.damage.push('extra ' + id);
      continue;
    }
    wanted.delete(id);
    matched.push(id);
    if (cells(a, row, b, expected, id, score)) score.wrong++;
  }
  const ordered = positions.filter(id => !wanted.has(id));
  for (const id of wanted.keys()) {
    score.missing++;
    score.damage.push('missing ' + id);
  }
  matched.forEach((id, i) => {
    if (id !== ordered[i]) {
      score.outOfOrder++;
    }
  });
}

// Match occurrences one to one, using the same number and buffer rules
// as compare(). A floating point tolerance can overlap, so allow an
// earlier match to move to make room for another occurrence.
function multiset(a, b, columns, digits, label, score) {
  const owner = new Map();
  const fits = (i, j) => columns.every(col => {
    const d = cellDifference(a, a.rows[j], b, b.rows[i], col);
    return d !== 'wrong' && (digits || d !== 'digits');
  });
  function find(i, seen) {
    for (let j = 0; j < a.rows.length; j++) {
      if (seen.has(j) || !fits(i, j)) continue;
      seen.add(j);
      if (!owner.has(j) || find(owner.get(j), seen)) {
        owner.set(j, i);
        return true;
      }
    }
    return false;
  }
  for (let i = 0; i < b.rows.length; i++) {
    if (!find(i, new Set())) score.damage.push(label + ' missing #' + i);
  }
  if (a.rows.length > b.rows.length && digits && label === 'row') {
    for (const [j, row] of a.rows.entries()) if (!owner.has(j)) score.damage.push('extra ' + JSON.stringify(row));
  }
  return owner.size;
}

function anonymous(a, b, score) {
  const columns = b.names.map((_, i) => i);
  const matched = multiset(a, b, columns, true, 'row', score);
  const exact = multiset(a, b, columns, false, 'exact row', score);
  // Whole tuples can all be wrong and still contain correct cells.
  if (columns.length > 1 && exact < b.rows.length) for (const col of columns) {
    multiset(a, b, [col], true, 'column ' + col, score);
    multiset(a, b, [col], false, 'exact column ' + col, score);
  }
  score.missing = Math.max(0, b.rows.length - a.rows.length);
  score.extra = Math.max(0, a.rows.length - b.rows.length);
  score.wrong = Math.min(a.rows.length, b.rows.length) - matched;
  return exact;
}

function rowKey(b, write) {
  const width = write ? 1 : b.names[0] !== 'id' ? 0 : b.names[1] === 'id' ? 2 : 1;
  const key = row => JSON.stringify(row.slice(0, width).map(v => v === null ? null : String(v)));
  return width && new Set(b.rows.map(key)).size === b.rows.length ? key : null;
}

function rankRows(a, b, sql, write, score) {
  const key = rowKey(b, write);
  const ordered = /\bORDER\s+BY\b/i.test(sql);
  for (let i = 0; i < Math.max(a.types.length, b.types.length); i++) {
    if (a.types[i] !== b.types[i]) score.damage.push('type ' + i);
  }
  if (key) byKey(a, b, key, score);
  else {
    const exact = anonymous(a, b, score);
    if (!ordered && !score.wrong && !score.missing && !score.extra && a.names.length === b.names.length) {
      score.kind = exact < b.rows.length ? 'digits' : score.damage.length ? 'type' : 'equal';
      score.level = Number(score.kind !== 'equal');
    }
  }
}

// Longest subsequence in reference order using only occurrences available
// in both results. Counts limit duplicates, without imposing the other
// result's order. The release generator has small anonymous projections.
function sharedLength(a, other, mysql) {
  const equal = (row, side, i) => mysql.names.every((_, col) =>
    cellDifference(side, row, mysql, mysql.rows[i], col) !== 'wrong');
  const memo = new Map();
  function length(i, j, available) {
    if (i === mysql.rows.length || j === a.rows.length || !available.length) return 0;
    const id = [i, j, ...available].join(',');
    if (memo.has(id)) return memo.get(id);
    let n = Math.max(length(i + 1, j, available), length(i, j + 1, available));
    if (equal(a.rows[j], a, i)) {
      const k = available.find(index => equal(other.rows[index], other, i));
      if (k !== undefined) n = Math.max(n, 1 + length(i + 1, j + 1, available.filter(index => index !== k)));
    }
    memo.set(id, n);
    return n;
  }
  return length(0, 0, [...other.rows.keys()]);
}

function protectOrder(old, candidate, mysql, sql, write, before, after) {
  if (!mysql.rows || !old.rows || !candidate.rows || (!before.level && !after.level)) return;
  const key = rowKey(mysql, write);
  if (key) {
    const positions = a => {
      const map = new Map();
      a.rows.forEach((r, i) => { if (!map.has(key(r))) map.set(key(r), i); });
      return map;
    };
    const x = positions(old), y = positions(candidate);
    const common = mysql.rows.map(key).filter(id => x.has(id) && y.has(id));
    for (const [i, left] of common.entries()) for (const right of common.slice(i + 1)) {
      const pair = 'reversed ' + left + ' ' + right;
      if (x.get(left) > x.get(right)) before.damage.push(pair);
      if (y.get(left) > y.get(right)) after.damage.push(pair);
    }
    return;
  }
  if (!/\bORDER\s+BY\b/i.test(sql)) return;
  const complete = r => !r.missing && !r.extra && !r.wrong;
  if (complete(before) && complete(after)) {
    for (const [i, row] of mysql.rows.entries()) {
      cells(old, old.rows[i], mysql, row, 'position ' + i, before);
      cells(candidate, candidate.rows[i], mysql, row, 'position ' + i, after);
    }
  } else {
    before.inOrder = sharedLength(old, candidate, mysql);
    after.inOrder = sharedLength(candidate, old, mysql);
    if (before.inOrder > after.inOrder) after.damage.push('shorter shared subsequence');
    if (after.inOrder > before.inOrder) before.damage.push('shorter shared subsequence');
  }
}

function counts(done) {
  const m = /^ok (\d+)(?: changed (\d+))?(?: id (\d+))?$/.exec(done);
  return m && [+m[1], +(m[2] || 0), m[3]];
}

function rank({ answer: a, mysql: b, difference: d, sql, write = false }) {
  const score = { level: 0, kind: d?.kind || 'equal', wrong: 0, extra: 0, missing: 0, outOfOrder: 0, damage: [] };
  if (!d) return score;
  if (a.error) return { ...score, level: 2 };
  score.level = ['type', 'digits', 'name'].includes(d.kind) ? 1 : 3;
  if (a.done) {
    const got = counts(a.done), expected = b.error ? [0, 0, '0'] : counts(b.done);
    if (got && expected) {
      score.affected = Math.abs(got[0] - expected[0]);
      score.changed = Math.abs(got[1] - expected[1]);
      score.extra = Math.max(0, got[0] - expected[0], got[1] - expected[1]);
      score.missing = Math.max(0, expected[0] - got[0], expected[1] - got[1]);
      score.wrong = Number(got[2] !== expected[2]);
    } else score.wrong = 1;
  } else if (!b.rows) {
    score.extra = a.rows.length;
  } else {
    // ONEOF projects unique id, (id,id) on joins, or aggregates.
    // Its full table reads after UPDATE/DELETE have id in column zero.
    rankRows(a, b, sql, write, score);
  }
  return score;
}

function worse(before, after) {
  if (after.level > before.level) return true;
  if (before.level === 2 || after.level === 2) return false;
  // Count repeated damage too (two extra copies of the same row).
  const remaining = new Map();
  for (const id of before.damage) remaining.set(id, (remaining.get(id) || 0) + 1);
  for (const id of after.damage) {
    if (!remaining.get(id)) return true;
    remaining.set(id, remaining.get(id) - 1);
  }
  return ['wrong', 'extra', 'missing', 'affected', 'changed'].some(k => (after[k] || 0) > (before[k] || 0));
}

// All three stages compare the same two ranks, always with the same
// reference. A single regression is enough, even in an improved case.
function assess(old, candidate, mysql, sql = '', write = false) {
  write ||= /\b(?:UPDATE|DELETE)\b[^;]*;\s*SELECT \* FROM/i.test(sql);
  const measure = answer => rank({ answer, mysql, sql, write, difference: compare(answer, mysql) });
  const before = measure(old), after = measure(candidate);
  protectOrder(old, candidate, mysql, sql, write, before, after);
  return { before, after, worse: worse(before, after), better: worse(after, before) };
}

function table(rows, width) {
  // A stored cell is checked byte for byte, including its JS type.
  return {
    rows: rows.map(([id, ...rest]) => [id, ...rest.map(x => JSON.stringify(x))]),
    names: Array.from({ length: width }, (_, i) => i ? 'c' + i : 'id'),
    types: Array(width).fill('text'),
  };
}
const fail = s => ({ error: +s.match(/E(\d+)$/)[1] });
const scalar = s => /^(?:CREATE )?E\d+$/.test(s) ? fail(s) : { rows: [[s]], names: ['v'], types: ['text'] };

// The compact DELETE format saves just the surviving IDs when no
// cells changed. On damage it saves [error, full rows] after a bar.
function deletion(s, base) {
  const at = s.indexOf('|');
  if (at >= 0) {
    const [error, rows] = JSON.parse(s.slice(at + 1));
    return { error, rows };
  }
  if (/^E\d+$/.test(s)) return { error: s, rows: base };
  const ids = s.startsWith('left ') ? s.slice(5).split(',').filter(Boolean) : [...s];
  return { rows: ids.map(id => base.find(r => String(r[0]) === id) || [+id]) };
}

function compact(old, candidate, mysql, form, base) {
  const values = [old, candidate, mysql];
  if (form === 'd') {
    const data = values.map(x => deletion(x, base));
    const packets = data.map(x => x.error ? fail(x.error) : { done: 'ok 0 changed 0 id 0' });
    const reply = assess(...packets);
    const effects = assess(...data.map(x => table(x.rows, base[0].length)), '', true);
    // A refusal and the state of the table are separate observations.
    // Never let one repair cancel out a regression in the other.
    return { before: { reply: reply.before, rows: effects.before }, after: { reply: reply.after, rows: effects.after },
      worse: reply.worse || effects.worse, better: reply.better || effects.better };
  }
  if (form === 'k' && values.some(x => /^rows (?!\[)/.test(x))) {
    const ids = s => s.startsWith('rows ') ? table(s.slice(5).split(',').filter(Boolean).map(id => [+id]), 1) : scalar(s);
    return assess(...values.map(ids));
  }
  if (['g', 'c', 'k'].includes(form) && values.some(x => x.startsWith('rows ['))) {
    const stored = s => s.startsWith('rows [') ? table(JSON.parse(s.slice(5)), base[0]?.length || 1) :
      /^E\d+$/.test(s) ? fail(s) : table(base, base[0]?.length || 1);
    return assess(...values.map(stored), '', true);
  }
  return assess(...values.map(scalar));
}

module.exports = { assess, compact };
