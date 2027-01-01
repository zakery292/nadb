// The rules for "the same answer", in one place for every part.
//
// kinds of difference:
//   wrong     both answer, and the values, the order or the row counts differ
//   refused   nadb refuses what MySQL answers
//   accepted  nadb answers what MySQL refuses
//   code      both refuse, with another error number
//   digits    equal values, written with other digits: 1.5 and 1.50
//   type      the same values, but a column has another type
//   name      the same values, but a column has another name
const known = require('../known');

/** Doubles may differ in the last digits: the two add up in another order. */
function same(x, y, tol, floating) {
  if (x === y) return true;
  if (Buffer.isBuffer(x) && Buffer.isBuffer(y)) return x.equals(y);
  if (!floating || !Number.isFinite(x) || !Number.isFinite(y)) return false;
  return Math.abs(x - y) <= Math.max(tol.abs || 0, (tol.rel || 1e-9) * Math.max(Math.abs(x), Math.abs(y)));
}
/** "1" for 1: the right value, which the driver hands over as a string. */
const sameText = (x, y) => x !== null && y !== null && typeof x !== typeof y && String(x) === String(y);

const bare = (v) => (/^-?[\d:. -]*\.\d+$/.test(v) ? String(v).replace(/\.?0+$/, '') : String(v));
const sameButDigits = (c) => c.nadb !== null && c.mysql !== null && bare(c.nadb) === bare(c.mysql);

/** Are they the same rows, each as often, in whatever order? */
const sameRows = (a, b) => {
  const all = (rows) => rows.map((r) => JSON.stringify(r.map((v) => (v === null ? null : String(v))))).sort().join('\n');
  return all(a) === all(b);
};

/** null when both gave the same, else { kind, nadb, mysql } as text, with the
 *  cells that differ and the number of rows when only values do, or the lengths when those do. */
function compare(a, b, { tol = {}, names = false, close } = {}) {
  if (a.error === 1461 || b.error === 1461) throw Error('prepared statement limit (1461)');
  if (a.error || b.error) {
    if (a.error && b.error) return a.error === b.error && a.error !== 'no answer' ? null : diff('code', a, b);
    // (With how many columns the one that answered did: a spoiled answer
    // for an error has none.)
    return { ...diff(a.error ? 'refused' : 'accepted', a, b), width: (a.error ? b : a).names?.length ?? 0 };
  }
  if (a.done || b.done) return a.done === b.done ? null : diff('wrong', a, b);
  const floating = k => a.types[k] === 'double' && b.types[k] === 'double';
  const equal = (v, w, k) => same(v, w, tol, floating(k)) || sameText(v, w);
  if (a.rows.length !== b.rows.length || a.names.length !== b.names.length) {
    const i = a.rows.findIndex((x, n) => !b.rows[n] || !x.every((v, k) => equal(v, b.rows[n][k], k)));
    return { ...diff('wrong', a, b, i < 0 ? a.rows.length : i), lengths: [a.rows.length, b.rows.length] };
  }
  const cells = [];
  a.rows.forEach((x, i) => x.forEach((v, k) => {
    const w = b.rows[i][k];
    if (!equal(v, w, k)) cells.push({ row: i, column: a.names[k], nadb: v, mysql: w });
    else if (close && floating(k) && Number.isFinite(v) && Number.isFinite(w) && !Object.is(v, w)) close(i, k, v, w);
  }));
  for (const c of cells) c.digits = sameButDigits(c);
  if (cells.length) {
    const d = { ...diff(cells.every((c) => c.digits) ? 'digits' : 'wrong', a, b, cells[0].row), cells, rows: a.rows.length };
    return sameRows(a.rows, b.rows) ? { ...d, sameRows: true } : d;
  }
  if (a.types.join() !== b.types.join()) return { kind: 'type', nadb: types(a, b), mysql: types(b, a) };
  if (names && a.names.join('\n') !== b.names.join('\n')) return { kind: 'name', nadb: a.names.join(' | '), mysql: b.names.join(' | ') };
  return null;
}

/** The columns whose type differs: "v int"; "v text, no values" when every
 *  row has NULL there, so no program can notice. */
const types = (a, b) => a.types.map((t, i) => (t === b.types[i] ? '' : `${a.names[i]} ${t}${a.rows.some((r) => r[i] !== null) ? '' : ', no values'}`)).filter(Boolean).join('; ');

const diff = (kind, a, b, row) => ({ kind, nadb: text(a, row), mysql: text(b, row) });

/** An answer in one line; with `row`, from that row on. */
function text(a, row = 0) {
  if (a.error) return `ERR ${a.error} ${a.message}`;
  if (a.done) return a.done;
  const from = a.rows.slice(row, row + 4).map((r) => JSON.stringify(r)).join(' ');
  return `${a.rows.length} rows${row ? `, from row ${row + 1}` : ''}: ${from}`.slice(0, 400);
}

/** The entries of known.js this difference may belong to, the first one first. */
function reasons(part, sql, d) {
  return known.filter((k) => (!k.part || [].concat(k.part).includes(part)) && [].concat(k.kind).includes(d.kind)
    && (!k.sql || k.sql.test(sql)) && (!k.nadb || k.nadb.test(d.nadb)) && (!k.mysql || k.mysql.test(d.mysql)) && (!k.when || k.when(d, sql)));
}

const reason = (part, sql, d) => reasons(part, sql, d)[0];

module.exports = { compare, reason, reasons, text };
