// Rank individual answers against the same reference. A post-write read
// is also checked by primary key so a repair cannot pay for another loss.
const { compare } = require('./compare');

function one(a, r) {
  return { ...a, rows: [r] };
}
function wrong(a, r, b, s) {
  return compare(one(a, r), one(b, s))?.kind === 'wrong';
}

// Match the shorter result to an ordered subsequence of the longer one.
// An omitted first row does not make every subsequent value wrong.
function mismatches(a, b) {
  if (a.rows.length > b.rows.length) return mismatches(b, a);
  const gaps = b.rows.length - a.rows.length;
  const cost = Array(gaps + 1).fill(0);
  for (const [i, r] of a.rows.entries()) {
    for (let j = 0; j <= gaps; j++) {
      cost[j] += Number(wrong(a, r, b, b.rows[i + j]));
      if (j) cost[j] = Math.min(cost[j], cost[j - 1]);
    }
  }
  return cost[gaps];
}

function byKey(a, b, write, width, score) {
  const key = row => JSON.stringify(row.slice(0, width).map(String));
  const wanted = new Map(b.rows.map(row => [key(row), row]));
  const positions = b.rows.map(key);
  const matched = [];
  const note = (kind, id) => {
    score[kind]++;
    if (write) score.damage.push(kind + ' ' + id);
  };
  for (const row of a.rows) {
    const id = key(row), expected = wanted.get(id);
    if (!expected) { note('extra', id); continue; }
    wanted.delete(id);
    matched.push(id);
    const d = compare(one(a, row), one(b, expected));
    if (d?.kind !== 'wrong') continue;
    score.wrong++;
    if (write) for (const col of d.cells?.filter(c => !c.digits).map(c => c.column) || ['*']) {
      score.damage.push('changed ' + id + '.' + col);
    }
  }
  const ordered = positions.filter(id => !wanted.has(id));
  for (const id of wanted.keys()) note('missing', id);
  score.outOfOrder = matched.filter((id, i) => id !== ordered[i]).length;
}

function counts(done) {
  const m = /^ok (\d+)(?: changed (\d+))?(?: id (\d+))?$/.exec(done);
  return m && [+m[1], +(m[2] || 0), m[3]];
}

function rank({ answer: a, mysql: b, difference: d, sql, write = false }) {
  const score = { level: 0, kind: d?.kind || 'equal', wrong: 0, extra: 0, missing: 0, outOfOrder: 0, damage: [] };
  if (!d) return score;
  if (['type', 'digits', 'name'].includes(d.kind)) return { ...score, level: 1 };
  if (a.error) return { ...score, level: 2 };
  score.level = 3;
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
    write ||= /\b(?:UPDATE|DELETE)\b[^;]*;\s*SELECT \* FROM/i.test(sql);
    const width = write ? 1 : b.names[0] !== 'id' ? 0 : b.names[1] === 'id' ? 2 : 1;
    if (width) byKey(a, b, write, width, score);
    else {
      score.missing = Math.max(0, b.rows.length - a.rows.length);
      score.extra = Math.max(0, a.rows.length - b.rows.length);
      score.wrong = mismatches(a, b);
    }
  }
  return score;
}

function worse(before, after) {
  if (after.level !== before.level) return after.level > before.level;
  return ['wrong', 'extra', 'missing', 'outOfOrder', 'affected', 'changed'].some(k => (after[k] || 0) > (before[k] || 0)) ||
    after.damage.some(x => !before.damage.includes(x));
}


// All three stages compare the same two ranks, always with the same
// reference. A single regression is enough, even in an improved case.
function assess(old, candidate, mysql, sql = '', write = false) {
  const measure = answer => rank({ answer, mysql, sql, write, difference: compare(answer, mysql) });
  const before = measure(old), after = measure(candidate);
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
