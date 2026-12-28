// The feature probe: runs features.js on nadb and, when given, on MySQL.
//
// Per feature:
//   same       every statement gives MySQL's answer (a note when only the type
//              of a column, or the row count of an ALTER, is another)
//   different  answered, but not as MySQL does
//   refused    nadb refuses a statement that MySQL answers
//   no mysql   MySQL itself refuses it, so there is nothing to measure
// Without MySQL only `answered` or `refused` can be told.
const { Server } = require('./server');
const { compare, text } = require('./compare');
const { FIXTURE, FEATURES } = require('../features');

const AFTER = ['DROP VIEW IF EXISTS fv', 'DROP TABLE IF EXISTS fchild, fnew, fp, fq'];
const ROUTINES = ['DROP PROCEDURE IF EXISTS fproc', 'DROP FUNCTION IF EXISTS ffun', 'DROP EVENT IF EXISTS fev'];

async function probe(nadbAt, mysqlAt, db) {
  const out = [], sides = mysqlAt ? [nadbAt, mysqlAt] : [nadbAt];
  const each = async (work) => Promise.all(sides.map(async (at, i) => { const s = await new Server(i ? 'mysql' : 'nadb', at, db).open(); try { return await work(s, i); } finally { s.close(); } }));
  for (const [group, list] of Object.entries(FEATURES)) {
    for (const [name, id, ...statements] of list) {
      const t0 = Date.now();
      const answers = await each(async (s, i) => { // a connection of its own: settings and locks end with it
        for (const sql of FIXTURE) { const a = await s.ask(sql); if (a.error) throw new Error(`the tables of the probe on ${s.name}: ${text(a)}`); }
        const got = [];
        for (const st of statements) got.push(await s.ask((st.sql || st).replace(/\{db\}/g, db)));
        await s.ask('ROLLBACK');
        if (i) for (const sql of ROUTINES) await s.ask(sql);
        return got;
      });
      out.push({ group, name, id, ...verdict(statements, answers), ms: Date.now() - t0 });
    }
  }
  await each(async (s) => { for (const sql of AFTER) await s.ask(sql); });
  return out;
}

function verdict(statements, [mine, ref]) {
  let note = '';
  for (const [i, st] of statements.entries()) {
    const sql = st.sql || st, a = mine[i], b = ref && ref[i];
    if (!b) { if (a.error) return { status: 'refused', sql, why: text(a) }; continue; }
    // MySQL's own refusal is an answer (a CHECK that fails), but only when
    // something before it was answered or nadb gives the same one.
    if (b.error && i === 0 && a.error !== b.error) return { status: 'no mysql', sql, why: text(b) };
    if (a.error && !b.error) return { status: 'refused', sql, why: text(a) };
    if (st.see && !b.error) {
      if (st.see === 'columns' && a.names.join() !== b.names.join()) return { status: 'different', sql, why: `columns ${a.names.join(', ')}; MySQL: ${b.names.join(', ')}` };
      continue;
    }
    const d = compare(a, b);
    // How many rows an ALTER says it touched does not say whether it worked.
    if (d && a.done && /^(ALTER|CREATE|DROP|RENAME|TRUNCATE)/.test(sql)) note = `works, but says "${a.done}"; MySQL: "${b.done}"`;
    else if (d && d.kind === 'type') note = `same values, other column type: ${d.nadb}; MySQL: ${d.mysql}`;
    else if (d) return { status: 'different', sql, why: `${d.nadb}; MySQL: ${d.mysql}` };
  }
  return { status: ref ? 'same' : 'answered', why: note };
}

module.exports = { probe };
