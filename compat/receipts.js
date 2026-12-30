// Receipts: whenever we say "MySQL does that too" (or "MySQL answers otherwise when asked in another way"), the proof is here.
//
//   node compat/receipts.js NADB_HOST:PORT MYSQL_HOST:PORT [--only NAME[,NAME...]] [--write "what nadb was built from"] [--plant] [--db NAME]
//
// Runs every case of compat/receipts/cases.js on both servers, step by step, and shows what each answered.
// Without --write it compares with the receipts on file and exits 1 if either server answers otherwise now.
// With --write it makes the receipts anew: nobody types them. DROPS the database nadb_receipt (--db) on both.
// "asked in another way" and "either is allowed" are not believed: the case names in `itself` the step where MySQL ITSELF gives
// nadb's answer, for every step that differs, and a run where it does not fails (see faults() below).
// A case with `builds` is wrong in some builds of MySQL only. A run on another one says NOT SEEN HERE and does not fail, if MySQL
// and nadb then agree in every step, also with the step named in `itself`; --write needs a MySQL that shows it.
// --plant changes each claim and each answer in turn and counts the changes that were not noticed: a test of this tool.
// NADB_USER, NADB_PWD, MYSQL_USER, MYSQL_PWD (default root, none).
process.env.TZ = 'UTC'; // the driver sends a Date in this machine's time zone; the same everywhere, or a receipt depends on it
const fs = require('fs'), path = require('path'), mysql = require('mysql2/promise');
const cases = require('./receipts/cases.js'), dir = path.join(__dirname, 'receipts');
const args = process.argv.slice(2), opt = (n) => { const i = args.indexOf(n); return i < 0 ? null : args[i + 1]; };
const at = (a, user, password) => { const [host, port] = (a || '').split(':'); return { host, port: Number(port), user: user || 'root', password: password || '', dateStrings: true, supportBigNumbers: true, bigNumberStrings: true, jsonStrings: true }; };
const target = require('./mysql-versions.json')[0].version;
const DB = opt('--db') || 'nadb_receipt';
if (!/^\w+$/.test(DB)) { console.error('--db is a plain name: letters, digits, _'); process.exit(2); }
const servers = { nadb: at(args[0], process.env.NADB_USER, process.env.NADB_PWD), mysql: at(args[1], process.env.MYSQL_USER, process.env.MYSQL_PWD) };
if (require.main === module && (!servers.nadb.port || !servers.mysql.port)) { console.error('receipts.js NADB_HOST:PORT MYSQL_HOST:PORT [--only NAME[,NAME]] [--write BUILD] [--plant] [--db NAME]'); process.exit(2); }

// A step is [session, sql] or [session, 'prepare NAME', sql] or [session, 'execute NAME', values] or
// [session, 'counts', sql] for the matched and changed rows of an UPDATE, or
// [session, 'titles', sql]: what the columns of the answer are called. {db} in any sql is the database, {db}_two one beside it.
const value = (v) => (Buffer.isBuffer(v) ? '0x' + v.toString('hex') : String(v));
async function run(server, one) {
  const open = {}, kept = {}, out = [];
  const conn = async (s) => {
    if (open[s]) return open[s];
    const c = open[s] = await mysql.createConnection(servers[server]);
    c.on('error', () => {});
    await c.query(`CREATE DATABASE IF NOT EXISTS ${DB}`);
    await c.query(`USE ${DB}`);
    return c;
  };
  const first = await mysql.createConnection(servers[server]);
  const clean = async () => { for (const n of [DB, DB + '_two']) await first.query(`DROP DATABASE IF EXISTS ${n}`); };
  await clean();
  await first.query(`CREATE DATABASE ${DB}`);
  try {
    for (const step of one.steps) {
      const [s, what, more] = step.map((x) => (typeof x === 'string' ? x.replace(/\{db\}/g, DB) : x));
      const c = await conn(s);
      let text;
      try {
        let r;
        if (what === 'titles') text = (await c.query({ sql: more, rowsAsArray: true }))[1].map((f) => f.name).join(' | ');
        else if (what === 'counts') {
          [r] = await c.query(more);
          text = 'matched ' + r.affectedRows + ', changed ' + r.changedRows;
        }
        else if (what.startsWith('prepare ')) { kept[what.slice(8)] = await c.prepare(more); text = 'ok'; }
        else {
          [r] = what.startsWith('execute ') ? await kept[what.slice(8)].execute(more) : await c.query({ sql: what, rowsAsArray: true });
          text = Array.isArray(r) ? (r.length ? r.map((x) => Object.values(x).map(value).join(', ')).join(' / ') : '(no rows)') : r.affectedRows ? `ok, ${r.affectedRows} row(s)${r.insertId ? `, insert id ${r.insertId}` : ''}` : 'ok';
        }
      } catch (e) { if (!(e.errno > 0)) throw e; text = `ERROR ${e.errno}: ${e.sqlMessage || e.message}`; }
      out.push(text.replaceAll(DB, 'nadb_receipt')); // (the same receipt whatever the database was called)
    }
    await clean();
  } finally { first.destroy(); for (const c of Object.values(open)) c.destroy(); }
  return out;
}
const brief = (t) => t.replace(/^(ERROR \d+).*/s, '$1'); // the number is compared, the wording is only shown
const whose = (one) => (one.claim === 'same' ? 'the same on both' : one.wrong === 'mysql' ? `nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way${one.builds ? ', in some of its builds' : ''}` : one.wrong === 'neither' ? 'they differ: either is allowed' : 'they differ: a fault of nadb, open');

/** Why the answers do not bear out what the case says; empty when they do. Steps are counted from 1.
 *  What it cannot see: whether the step named in `itself` asks the same thing in other words. That is for the reader. */
function faults(one, got) {
  const differ = got.nadb.flatMap((x, i) => (brief(x) === brief(got.mysql[i]) ? [] : [i + 1])), out = [], n = (i) => got.nadb[i - 1], m = (i) => got.mysql[i - 1];
  if (!['same', 'differs'].includes(one.claim) || ![undefined, 'mysql', 'neither'].includes(one.wrong)) out.push(`no such claim: ${one.claim}, ${one.wrong}`);
  if (one.claim === 'same') { if (differ.length || one.wrong || one.itself) out.push(`said "same", steps that differ: ${differ.join(', ') || 'none'}`); return { differ, out }; }
  if (one.builds && one.wrong === 'mysql' && !differ.length && (one.itself || []).length) {
    for (const [i, j] of one.itself) if (i === j || brief(m(j) || '') !== brief(n(i))) out.push(`step ${j}: MySQL does not give nadb's answer of step ${i}`);
    return { differ, out, absent: !out.length };
  }
  if (!differ.length) out.push('said "differs", steps that differ: none');
  if (one.wrong) {
    const shown = new Map(one.itself || []);
    for (const i of differ) if (!shown.has(i)) out.push(`step ${i} differs, and no step is named where MySQL itself gives nadb's answer`);
    for (const [i, j] of shown) {
      if (!differ.includes(i)) out.push(`step ${i} was to differ and does not`);
      else if (i === j || brief(m(j) || '') !== brief(n(i))) out.push(`step ${j}: MySQL does not give nadb's answer of step ${i}`);
    }
  } else if (one.itself) out.push('a fault of nadb needs no `itself`');
  return { differ, out };
}
/** --plant: the ways a case can be untrue, each of which faults() must notice. */
function* planted(one, got) {
  const { differ } = faults(one, got), copy = (s, i, t) => ({ ...got, [s]: got[s].map((x, k) => (k === i - 1 ? t : x)) });
  yield ['the opposite claim', { ...one, claim: one.claim === 'same' ? 'differs' : 'same' }, got];
  if (one.claim === 'same') for (const i of got.nadb.keys()) yield [`another answer of nadb in step ${i + 1}`, one, copy('nadb', i + 1, 'planted')];
  else yield ['nadb answers as MySQL', one, { ...got, nadb: got.mysql }];
  if (one.claim === 'differs' && !one.wrong) yield ['blamed on MySQL without a step', { ...one, wrong: 'mysql' }, got];
  if (one.wrong) {
    yield ['no step named', { ...one, itself: [] }, got];
    for (const i of differ) yield [`another answer of nadb in step ${i}`, one, copy('nadb', i, 'planted')];
    for (const [, j] of one.itself) yield [`another answer of MySQL in step ${j}`, one, copy('mysql', j, 'planted')];
  }
}
// One line for each receipt: the step that tells them apart, or the last one.
function table(found) {
  return '| What | Result | The step that shows it | nadb | MySQL |\n|---|---|---|---|---|\n' + found.map(([name, one, got, link]) => {
    const absent = faults(one, got).absent, apart = got.nadb.findIndex((x, i) => brief(x) !== brief(got.mysql[i])), i = one.show ? one.show - 1 : apart < 0 ? one.steps.length - 1 : apart, [, a, b] = one.steps[i];
    return `| ${link ? `[${one.title}](steps.md#${name})` : one.title} | ${absent ? 'the same on both here: they differ in other builds of MySQL only' : whose(one)} | \`${cell(sent(a, b))}\` | ${cell(got.nadb[i])} | ${cell(got.mysql[i])} |`;
  }).join('\n') + '\n';
}
/// The page of all receipts: what is open first, what is alike last.
function overview(all) {
  const part = (title, text, of) => { const some = all.filter(([, one]) => of(one)); return some.length ? `## ${title}: ${some.length}\n\n${text}\n\n${table(some)}\n` : ''; };
  const built = [...new Set(all.map(([, , got]) => `MySQL ${got.mysql_version}, nadb built from ${got.nadb_built_from}`))], days = all.map(([, , got]) => got.made).sort();
  const proof = all.filter(([, one]) => one.proof);
  all = all.filter(([, one]) => !one.proof);
  return '# nadb beside MySQL: the receipts\n\nWhat an ordinary application can meet when it moves from MySQL to nadb. Statements that nobody writes are not listed here;\nsee [the AI-generated queries](../AI-GENERATED-QUERIES.md).\n\nEach line was run on both databases by `compat/receipts.js`; nobody typed the answers. A line opens every step of its run.\n\n' +
    `Measured ${days[0].slice(0, 10)}${days[0].slice(0, 10) === days.at(-1).slice(0, 10) ? '' : ' to ' + days.at(-1).slice(0, 10)}: ${built.join('; ')}. They are asked again every night; a changed answer is reported there:\n[![tests](https://github.com/zakery292/nadb/actions/workflows/tests.yml/badge.svg)](https://github.com/zakery292/nadb/actions/workflows/tests.yml)\n\n` +
    part('Faults of nadb, open', 'nadb answers otherwise than MySQL, and MySQL is right.', (o) => o.claim === 'differs' && !o.wrong) +
    part('Either is allowed', 'Each names a step in which MySQL gives the other answer itself.', (o) => o.wrong === 'neither') +
    part('The same on both', 'Asked because somebody doubted it, or because it was once a fault.', (o) => o.claim === 'same') +
    `${proof.length} more cases, in which MySQL's answer depends on how it is asked, are at the end of [steps.md](steps.md#where-mysqls-answer-depends-on-how-it-is-asked): \`compare.js\` needs their proof.\n`;
}
function steps([name, one, got]) {
  const { differ } = faults(one, got);
  return `<a id="${name}"></a>\n## ${one.title}\n\n${one.why}\n\n**Claim: ${whose(one)}.** Steps that differ: ${differ.join(', ') || 'none'}.${(one.itself || []).map(([i, j]) => ` MySQL itself gives nadb's answer of step ${i} in step ${j}.`).join('')}\n\n` +
    '| | Session | Sent | nadb | MySQL |\n|---|---|---|---|---|\n' + one.steps.map(([s, a, b], i) => `| ${i + 1} | ${s} | \`${cell(sent(a, b))}\` | ${cell(got.nadb[i])} | ${cell(got.mysql[i])} |`).join('\n') + '\n' + (one.docs ? `\nMySQL's manual: ${one.docs}\n` : '');
}
const sent = (a, b) => (a.startsWith('execute ') ? a + ' ' + JSON.stringify(b) : a + (b ? ': ' + b : ''));
const cell = (t) => t.replace(/\|/g, '\\|').replace(/\n/g, ' ');

module.exports = { faults, planted };
if (require.main === module) (async () => {
  const version = {};
  for (const s of ['nadb', 'mysql']) { const c = await mysql.createConnection(servers[s]); version[s] = (await c.query('SELECT VERSION() v'))[0][0].v; c.destroy(); }
  if (/nadb/i.test(version.mysql) || version.mysql !== target) throw new Error(`the second server is not MySQL ${target}, the target: ${version.mysql}`);
  let bad = 0, spoiled = 0, unseen = 0;
  const only = opt('--only') && opt('--only').split(',');
  for (const n of only || []) if (!cases[n]) throw new Error('no such case: ' + n);
  const seen = [], answers = path.join(dir, 'answers.json'), onFile = fs.existsSync(answers) ? JSON.parse(fs.readFileSync(answers)) : {};
  for (const [name, one] of Object.entries(cases)) {
    if (only && !only.includes(name)) continue;
    const got = { nadb: await run('nadb', one), mysql: await run('mysql', one) };
    seen.push([name, one, { ...got, made: new Date().toISOString(), version: version.mysql }, false]);
    const { differ, out, absent } = faults(one, got);
    if (absent) console.log(`NOT SEEN HERE ${name}: MySQL ${version.mysql} answers right, as nadb. ${one.builds}`);
    if (out.length) { bad++; for (const o of out) console.log(`CLAIM IS FALSE ${name}: ${o}`); one.steps.forEach(([s, a, b], i) => console.log(`  ${i + 1} ${s} ${sent(a, b)}\n      nadb   ${got.nadb[i]}\n      mysql  ${got.mysql[i]}`)); }
    if (args.includes('--plant') && !out.length) for (const [what, o, g] of planted(one, got)) { spoiled++; if (!faults(o, g).out.length) { unseen++; bad++; console.log(`NOT NOTICED ${name}: ${what}`); } }
    if (opt('--write')) {
      if (absent) { bad++; console.log('NOT WRITTEN', name); }
      if (out.length || absent) continue;
      onFile[name] = { claim: one.claim, nadb_built_from: opt('--write'), mysql_version: version.mysql, made: new Date().toISOString().slice(0, 16) + 'Z', steps: one.steps, ...got };
      console.log('written ', name);
    } else {
      if (!onFile[name]) { bad++; console.log('NO RECEIPT', name); continue; }
      const was = onFile[name]; let ok = JSON.stringify(was.steps) === JSON.stringify(one.steps);
      if (!ok) console.log('THE CASE CHANGED since its receipt', name);
      for (const s of ['nadb', 'mysql']) got[s].forEach((x, i) => { if (brief(x) !== brief(was[s][i] || '') && !(absent && s === 'mysql' && one.itself.some(([k]) => k === i + 1))) { ok = false; console.log(`CHANGED ${name}, step ${i + 1}, ${s}: was ${was[s][i]}, is ${x}`); } });
      if (ok) console.log('ok      ', name + (one.builds && !absent ? ' (seen here)' : '')); else bad++;
    }
  }
  if (opt('--write')) {
    const all = Object.keys(cases).filter((n) => onFile[n]).map((n) => [n, cases[n], onFile[n], true]);
    fs.writeFileSync(answers, JSON.stringify(Object.fromEntries(all.map(([n, , got]) => [n, got])), null, 1) + '\n');
    fs.writeFileSync(path.join(dir, 'README.md'), overview(all));
    fs.writeFileSync(path.join(dir, 'steps.md'), '# The receipts, step by step\n\nMade by `compat/receipts.js`, not by hand. The overview: [README.md](README.md).\n\n' + all.filter(([, one]) => !one.proof).map(steps).join('\n') +
      '\n# Where MySQL\'s answer depends on how it is asked\n\nEach names a step in which MySQL itself gives the answer nadb gives. `compare.js` needs these.\n\n' + all.filter(([, one]) => one.proof).map(steps).join('\n'));
  }
  if (args.includes('--plant')) console.log(`${spoiled} claims or answers made untrue on purpose, ${unseen} of them not noticed`);
  // On GitHub: the same table on the page of the run, with the answers of that run.
  if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `## Receipts: nadb beside MySQL ${version.mysql}\n\n${bad ? `**${bad} NOT as on file, see the log.**` : 'All as on file.'}\n\n` + table(seen));
  process.exit(bad ? 1 : 0);
})().catch((e) => { console.error(e.message); process.exit(2); });
