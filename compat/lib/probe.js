// The feature probe: runs features.js on nadb and, when given, on MySQL.
//
// Per feature:
//   same       every statement gives MySQL's answer (a note when only the type
//              of a column, or the row count of an ALTER, is another)
//   different  answered, but not as MySQL does
//   refused    nadb refuses a statement that MySQL answers
//   no mysql   MySQL itself refuses it, so there is nothing to measure
//   not asked  answered, and not asked of MySQL: it would change all of that
//              server (`see: 'alone'`)
//   never      refused, and nadb is not going to have it (NEVER)
// Without MySQL only `answered` or `refused` can be told.
const { Server } = require('./server');
const { compare, text } = require('./compare');
const { FIXTURE, FEATURES, NEVER, NOT_MEASURED } = require('../features');

const AFTER = ['DROP VIEW IF EXISTS fv', 'DROP TABLE IF EXISTS fchild, fnew, fp, fq'];
// (Statements that leave the tables as they are: the next can use them.)
const reads = (sql) => /^(SELECT|SHOW|TABLE|VALUES|DESC|EXPLAIN|DO|HELP)\b/.test(sql) && !/\bINTO\b|:=|FOR (UPDATE|SHARE)|SQL_CALC/.test(sql);
const ROUTINES = ['DROP PROCEDURE IF EXISTS fproc', 'DROP FUNCTION IF EXISTS ffun', 'DROP EVENT IF EXISTS fev'];

async function probe(nadbAt, mysqlAt, db) {
  const out = [], sides = mysqlAt ? [nadbAt, mysqlAt] : [nadbAt];
  const each = async (work) => Promise.all(sides.map(async (at, i) => { const s = await new Server(i ? 'mysql' : 'nadb', at, db).open(); try { return await work(s, i); } finally { s.close(); } }));
  let fresh = false;
  // (While nadb has no account anybody may connect; the first one made would
  // shut everyone out.)
  const open = await new Server('nadb', { ...nadbAt, user: 'compat_nobody', password: '' }, undefined).open().then((s) => { s.close(); return true; }, () => false);
  for (const [group, list] of Object.entries(FEATURES)) {
    for (const [name, id, ...statements] of list) {
      if (group === 'Accounts' && open) { out.push({ group, name, id, status: 'not asked', why: 'nadb has no accounts yet, and the first closes it to all others', ms: 0 }); continue; }
      const t0 = Date.now();
      const made = fresh;
      fresh = statements.every((st) => reads(st.sql || st));
      const answers = await each(async (s, i) => { // a connection of its own: settings and locks end with it
        for (const sql of made ? [] : FIXTURE) { const a = await s.ask(sql); if (a.error) throw new Error(`the tables of the probe on ${s.name}: ${text(a)}`); }
        const got = [];
        for (const st of statements) got.push(i && st.see === 'alone' ? null : await s.ask((st.sql || st).replace(/\{db\}/g, db)));
        await s.ask('ROLLBACK');
        if (i) for (const sql of ROUTINES) await s.ask(sql);
        if (JSON.stringify(statements).includes('{db}_probe')) await s.ask(`DROP DATABASE IF EXISTS ${db}_probe`);
        return got;
      });
      const v = verdict(statements, answers);
      if (NEVER[name] && group === 'Never' && v.status === 'refused') Object.assign(v, { status: 'never', why: NEVER[name] });
      out.push({ group, name, id, ...v, ms: Date.now() - t0 });
    }
  }
  await each(async (s) => { for (const sql of AFTER) await s.ask(sql); });
  return out;
}

function verdict(statements, [mine, ref]) {
  let note = '', alone = false;
  const both = statements.flatMap((_, i) => (ref && ref[i] && ref[i].error && mine[i].error ? [i] : [])); // (refused by MySQL too)
  for (const [i, st] of statements.entries()) {
    const sql = st.sql || st, a = mine[i], b = ref && ref[i];
    if (st.see === 'alone') alone = true;
    if (!b) { if (a.error) return { status: 'refused', at: i, sql, why: text(a) }; continue; }
    // MySQL's own refusal is an answer (a CHECK that fails), but only when
    // something before it was answered or nadb gives the same one.
    // (What nadb does not have it says itself, also where MySQL's server is
    // not set up for it.)
    if (b.error && a.error && [1235, 1064].includes(a.error) && a.error !== b.error) return { status: 'refused', at: i, sql, why: `${text(a)}; MySQL here: ${text(b)}` };
    if (b.error && i === 0 && a.error !== b.error) return { status: 'no mysql', sql, why: text(b) };
    if (a.error && !b.error) return { status: 'refused', at: i, sql, why: text(a) };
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
  return { status: alone ? 'not asked' : ref ? 'same' : 'answered', why: note, both };
}

/** What MySQL's own help names and features.js does not (see NOT_MEASURED):
 *  a new version's functions and statements show here. */
async function coverage(mysqlAt) {
  const s = await new Server('mysql', mysqlAt, 'mysql').open();
  const topics = (await s.ask('SELECT name FROM mysql.help_topic ORDER BY name')).rows.map((r) => r[0].replace('()', ''));
  s.close();
  const text = Object.values(FEATURES).flat().map(([name, , ...st]) => [name, ...st.map((x) => x.sql || x)].join(' ')).join('\n').toUpperCase();
  const words = (t) => t.replace(/^(-) (BINARY|UNARY)$/, '$1').replace(/ (FUNCTION|OPERATOR|STATEMENT|DATA TYPE|COMMAND|DYNAMIC)$/, '').replace(/^BETWEEN AND$/, 'BETWEEN').replace(/^(CREATE|DROP) FUNCTION LOADABLE$/, 'LOADABLE FUNCTION').replace(/^ASSIGN-(EQUAL|VALUE)$/, ':=').replace(/^COUNT DISTINCT$/, 'COUNT(DISTINCT').replace(/^MATCH AGAINST$/, 'AGAINST').replace(/^INSERT SELECT$/, 'INSERT ... SELECT').replace(/^BEGIN END$/, 'BEGIN ... END').replace(/^VALUES STATEMENT$/, 'VALUES ROW').replace(/^DECLARE (HANDLER|CONDITION|VARIABLE|CURSOR)$/, 'DECLARE');
  const has = (w) => text.includes(w) && (!/^\w/.test(w) || new RegExp(`\\b${w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}`).test(text));
  const missing = [], reasons = {};
  let lines = 0;
  for (const t of topics) {
    const why = NOT_MEASURED.find(([re]) => re.test(t));
    if (has(words(t))) lines++; else if (why) reasons[why[1]] = (reasons[why[1]] || 0) + 1; else missing.push(t);
  }
  return { topics: topics.length, lines, reasons, missing };
}

module.exports = { probe, coverage };
