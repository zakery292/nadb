#!/usr/bin/env node
// Is `nadb check` right about what nadb does not have? (docs/12)
//
//   node compat/check.js HOST:PORT --against HOST:PORT --only features --json f.json
//   node compat/checker.js target/release/nadb f.json [-v]
//
// Writes every feature of features.js into one SQL file, each in a database
// of its own, lets `nadb check` read it, and holds what it says against what
// the probe measured (f.json):
//   silent    refused, and the check says nothing, or only "it runs"
//   no advice refused, and the check does not say what to do instead
//   alarm     it works, and the check says it must change
//   unsaid    answered in another way than MySQL, and the check says nothing
// Fails on the first three.
const fs = require('fs'), os = require('os'), path = require('path');
const { spawnSync } = require('child_process');
const { FIXTURE, FEATURES } = require('./features');

const [bin, json] = process.argv.slice(2), all = process.argv.includes('-v');
if (!json) { console.error('checker.js NADB F.JSON [-v]'); process.exit(2); }
const probed = new Map(JSON.parse(fs.readFileSync(json, 'utf8')).features.map((f) => [`${f.group}/${f.name}`, f]));

const lines = [], places = new Map();
const put = (sql) => { lines.push(...sql.replace(/;\s*$/, '').split('\n'), ';;'); };
lines.push('DELIMITER ;;');
let n = 0;
for (const [group, list] of Object.entries(FEATURES)) {
  for (const [name, , ...statements] of list) {
    const db = `f${++n}`;
    put(`CREATE DATABASE ${db}`);
    put(`USE ${db}`);
    for (const sql of FIXTURE) put(sql);
    places.set(`${group}/${name}`, statements.map((st) => { const at = lines.length + 1; put((st.sql || st).replace(/\{db\}/g, db)); return at; }));
    put('ROLLBACK');
    // (What it set must not reach the next: they share the connection.)
    if (/\bSET\b/.test(statements.map((st) => st.sql || st).join())) put("SET sql_mode = DEFAULT, time_zone = DEFAULT, autocommit = 1, foreign_key_checks = 1");
  }
}
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-checker-'));
const file = path.join(dir, 'features.sql'), report = path.join(dir, 'report.json');
fs.writeFileSync(file, lines.join('\n') + '\n');
const run = spawnSync(bin, ['check', file, '--report', report], { encoding: 'utf8', maxBuffer: 1 << 28 });
if (!fs.existsSync(report)) { console.error(run.stdout.slice(-2000), run.stderr.slice(-2000)); process.exit(2); }
const said = new Map();
for (const f of JSON.parse(fs.readFileSync(report, 'utf8')).findings) said.set(f.line, f);
fs.rmSync(dir, { recursive: true });

const out = { silent: [], 'no advice': [], alarm: [], unsaid: [] };
let right = 0;
for (const [key, at] of places) {
  const p = probed.get(key);
  if (!p || p.status === 'no mysql') continue;
  const found = at.map((l) => said.get(l)).filter(Boolean);
  // (That MySQL refuses it too is no false alarm.)
  const refused = found.filter((f) => !(p.both || []).some((i) => at[i] <= f.line && f.line < (at[i + 1] || Infinity))).find((f) => ['must_change', 'unknown', 'needs_a_change'].includes(f.verdict));
  const tell = (f) => (f ? `line ${f.line}: ${f.verdict}: ${f.why} -> ${f.instead}` : '');
  if (['refused', 'never'].includes(p.status)) {
    const here = said.get(at[p.at || 0]);
    if (!here) out.silent.push([key, p.sql, `${p.why} ${tell(refused)}`]);
    else if (!here.instead && here.verdict !== 'needs_a_change') out['no advice'].push([key, p.sql, tell(here)]);
    else { right++; if (all) console.log(`${key}\n   ${p.sql}\n   ${tell(here)}`); }
  } else if (p.status === 'different' && !found.length) out.unsaid.push([key, p.sql, p.why]);
  else if (p.status === 'same' && refused && refused.verdict === 'must_change') out.alarm.push([key, '', tell(refused)]);
  else right++;
}
for (const [kind, list] of Object.entries(out)) {
  if (list.length) console.log(`\n${kind} (${list.length})`);
  for (const [key, sql, why] of list) console.log(`  ${key}\n     ${(sql || '').slice(0, 160)}\n     ${why.slice(0, 260)}`);
}
console.log(`\n${right} right, ${Object.entries(out).map(([k, l]) => `${l.length} ${k}`).join(', ')}`);
process.exit(out.silent.length + out['no advice'].length + out.alarm.length ? 1 : 0);
