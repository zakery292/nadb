#!/usr/bin/env node
// Compares nadb with MySQL: random and fixed statements on both, every
// answer side by side. See usage below, README.md, and known.js for the
// differences that are known.
const fs = require('fs');
const path = require('path');
const { parse, address } = require('./lib/args');
const { makeDatabase } = require('./lib/server');
const { runPart, SHOWN } = require('./lib/run');
const known = require('./known'), cases = require('./receipts/cases');

const parts = fs.readdirSync(path.join(__dirname, 'parts')).filter((f) => f.endsWith('.js')).sort()
  .flatMap((f) => require('./parts/' + f));

const usage = `node compare.js [NADB_HOST:PORT] [MYSQL_HOST:PORT] [options]

Addresses also come from NADB and MYSQL; accounts from NADB_USER, NADB_PWD,
MYSQL_USER, MYSQL_PWD (user root without them). Passwords only that way.

  --seconds N     how long each random part runs (default 20)
  --jobs N        parts at the same time (default 3)
  --seed S        another seed gives other statements (default 1);
                  "random" takes one from the clock and prints it
  --only a,b      only these parts
  --db NAME       the database to work in, on both (default compat). Tables of
                  the parts are dropped there; two runs at once need two names
  --repeat P/S/R.N  run that one statement again, with the tables it needs, and
                  print everything as SQL (a difference prints this line)
  --other H:P     another node of the same nadb: the part kept changes its
                  tables through that one
  --plant         spoil about every tenth right answer of nadb and see
                  whether the comparison notices. An excused change to a
                  table read after a write or any oneof answer also fails,
                  even with --allow-open
  --allow-open    end with 0 when nothing but known faults is left: a gate for
                  what is new
  --json FILE     write what was found
  --list          the parts and the known differences

Every difference is one of three. NEW: nobody has looked at it. FAULT: a fault
of nadb that has a name in known.js and is not fixed. Allowed: MySQL itself
gives nadb's answer too, or either will do; each has its proof in receipts/.
Ends with 0: no difference, or allowed ones only; 1: something NEW (or, with
--plant, something not noticed); 3: nothing new, but known FAULTS (0 with
--allow-open); 2: it could not run.

Parts: ${parts.map((p) => p.name).join(', ')}`;

const { words, opt, number, stop } = parse(process.argv.slice(2), {
  values: ['seconds', 'jobs', 'seed', 'only', 'db', 'repeat', 'json', 'other'], flags: ['plant', 'list', 'allow-open'], usage,
});

const whose = (k) => (k.open ? 'FAULT ' : cases[k.receipt].wrong === 'neither' ? 'either' : 'mysql ');

async function main() {
  if (opt.list) {
    for (const p of parts) console.log(`${p.name.padEnd(12)} ${p.about}`);
    console.log('\nKnown differences:');
    for (const k of known) console.log(`  ${whose(k)} ${k.id}: ${k.reason}${k.receipt ? ` [receipts/steps.md#${k.receipt}]` : ''}`);
    return 0;
  }
  const nadb = words[0] || process.env.NADB, mysql = words[1] || process.env.MYSQL;
  if (!nadb || !mysql || words.length > 2) stop('Two addresses are needed: nadb and MySQL.');
  const run = {
    nadb: address(nadb, process.env.NADB_USER, process.env.NADB_PWD),
    mysql: address(mysql, process.env.MYSQL_USER, process.env.MYSQL_PWD),
    other: opt.other && address(opt.other, process.env.NADB_USER, process.env.NADB_PWD),
    db: opt.db || 'compat', seconds: number('seconds', 20), plant: !!opt.plant, json: !!opt.json, log: console.log, at: null,
    seed: opt.seed === 'random' ? String(Date.now() % 1e6) : opt.seed || '1',
  };
  if (!/^\w+$/.test(run.db)) stop('--db is a plain name: letters, digits, _');
  let chosen = parts;
  const named = (n) => parts.find((p) => p.name === n) || stop(`No part is called ${n}`);
  if (opt.only) chosen = opt.only.split(',').map(named);
  if (opt.repeat) {
    const m = /^([\w-]+)\/([\w-]+)\/(\d+)\.(\d+)$/.exec(opt.repeat) || stop('--repeat takes PART/SEED/ROUND.NUMBER');
    chosen = [named(m[1])]; run.seed = m[2]; run.at = [Number(m[3]), Number(m[4])];
  }
  for (const at of [run.nadb, run.mysql]) await makeDatabase(at, run.db);

  console.log(`seed ${run.seed}, ${chosen.length} parts, ${run.seconds} s for each random one`);
  const t0 = Date.now(), tallies = [], again = run.db === 'compat' ? '' : ` --db ${run.db}`;
  await schedule(chosen, number('jobs', 3), async (part) => {
    const t = await runPart(part, run);
    tallies.push(t);
    report(t, again, run);
  });

  const sum = (f) => tallies.reduce((n, t) => n + f(t), 0);
  const total = (which) => {
    const all = {};
    for (const t of tallies) for (const [id, k] of Object.entries(t[which])) (all[id] ||= { count: 0, example: k.example }).count += k.count;
    return all;
  };
  const count = (list) => Object.values(list).reduce((n, k) => n + k.count, 0);
  const closeFloats = tallies.flatMap(t => t.closeFloats);
  console.log(`${closeFloats.length} stored floating point cases within tolerance with different bits (${closeFloats.reduce((n, x) => n + x.cells.length, 0)} cells)`);
  for (const x of closeFloats) console.log(`  ${x.part}/${run.seed}/${x.where} ${x.sql} ${JSON.stringify(x.cells)}`);
  const seen = total('known'), open = total('open'), fresh = tallies.flatMap((t) => t.fresh), missed = sum((t) => t.missed.length);
  console.log('');
  for (const k of known) if (seen[k.id]) console.log(`${whose(k)} ${String(seen[k.id].count).padStart(5)}  ${k.id}: ${k.reason}`);
  for (const k of known) if (open[k.id]) { console.log(`FAULT  ${String(open[k.id].count).padStart(5)}  ${k.id}: ${k.reason}`); show(open[k.id].example, again, run); }
  console.log(`${sum((t) => t.statements)} statements in ${((Date.now() - t0) / 1000).toFixed(0)} s, ${sum((t) => t.refusedByBoth)} of them refused by both: ${fresh.length} new differences, ${count(open)} by known faults of nadb (${Object.keys(open).length} causes), ${count(seen)} allowed (${Object.keys(seen).length} causes)`);
  console.log(fresh.length ? 'NEW differences: look at them first' : count(open) ? 'Nothing new. Known faults of nadb are left: this is not "the same as MySQL"' : 'Nothing but what is allowed');
  if (run.plant) console.log(`${sum((t) => t.planted)} answers spoiled on purpose, ${missed} of them not noticed, ${sum((t) => t.excused.filter((x) => !x.fault).length)} would pass as allowed and ${sum((t) => t.excused.filter((x) => x.fault).length)} as a known fault (an entry of known.js may be too wide)`);
  const excused = {};
  for (const t of tallies) for (const x of t.excused) {
    const counts = excused[x.id] ||= { other: 0, afterWrite: 0 };
    counts[x.read ? 'afterWrite' : 'other']++;
  }
  for (const [id, c] of Object.entries(excused)) console.log(`  ${id} excused ${c.afterWrite} planted reads after writes and ${c.other} other planted answers`);
  if (opt.json) {
    fs.writeFileSync(opt.json, JSON.stringify({
      at: new Date().toISOString(), seed: run.seed, seconds: run.seconds, closeFloats, known: seen, open, new: fresh,
      ...(run.plant && { excused }),
      ...(tallies.some(t => t.incomplete) && { incomplete: true }),
      after: tallies.flatMap(t => t.after.map(x => ({ part: t.part.name, ...x }))),
      parts: tallies.map((t) => ({ part: t.part.name, statements: t.statements, refused_by_both: t.refusedByBoth, new: t.fresh.length, ms: t.ms })),
    }, null, 2));
  }
  return exitCode(tallies, opt['allow-open']);
}

function exitCode(tallies, allowOpen) {
  if (tallies.some(t => t.fresh.length || t.missed.length || t.excused.some(x => x.read || t.part.name === 'oneof'))) return 1;
  return !allowOpen && tallies.some(t => Object.keys(t.open).length) ? 3 : 0;
}

function report(t, again, run) {
  const count = (list) => Object.values(list).reduce((n, x) => n + x.count, 0), k = count(t.known), o = count(t.open);
  console.log(`${t.fresh.length || o || t.missed.length ? 'DIFFERS' : 'same   '} ${t.part.name.padEnd(12)} ${String(t.statements).padStart(6)} statements, ${t.fresh.length} new, ${o} by known faults, ${k} allowed (${(t.ms / 1000).toFixed(0)} s)`);
  // One example of each shape first: one cause can give hundreds.
  const shapes = new Map();
  for (const d of t.fresh) { const s = d.kind + d.sql.replace(/'[^']*'|\d+/g, '#').slice(0, 40); if (!shapes.has(s)) shapes.set(s, d); }
  for (const d of [...shapes.values()].slice(0, SHOWN)) show(d, again, run);
  if (t.fresh.length > SHOWN) console.log(`  ... ${t.fresh.length} in all; --json FILE keeps every one`);
  for (const m of [...t.missed, ...t.excused].slice(0, SHOWN)) console.log(`  planted "${m.what}" ${m.why}: ${m.sql}`);
}

const show = (d, again, run) => console.log(`  ${d.kind}: ${d.sql}\n    nadb:   ${d.nadb}\n    mysql:  ${d.mysql}\n    repeat: node compare.js${again} --repeat ${d.part}/${run.seed}/${d.where}`);

// fixed-checks lists all check constraints in this database. Another
// part can create a constraint between the two servers' metadata reads.
async function schedule(chosen, jobs, visit) {
  const queue = chosen.filter(p => p.name !== 'fixed-checks');
  const worker = async () => {
    for (let p; (p = queue.shift());) await visit(p);
  };
  for (const p of chosen) if (p.name === 'fixed-checks') await visit(p);
  await Promise.all(Array.from({ length: Math.min(jobs, queue.length) }, worker));
}

module.exports = { exitCode, schedule, parts };
if (require.main === module) main().then((code) => process.exit(code), (e) => { console.error('could not run:', e.code || '', e.message); process.exit(2); });
