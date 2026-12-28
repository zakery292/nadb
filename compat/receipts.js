// Receipts: whenever we say "MySQL does that too" (or "MySQL is wrong there"), the proof is here.
//
//   node compat/receipts.js NADB_HOST:PORT MYSQL_HOST:PORT [--only NAME] [--write "what nadb was built from"]
//
// Runs every case of compat/receipts/cases.js on both servers, step by step, and shows what each answered.
// Without --write it compares with the receipts on file and exits 1 if either server answers otherwise now.
// With --write it makes the receipts anew: nobody types them. DROPS the database nadb_receipt on both.
// NADB_USER, NADB_PWD, MYSQL_USER, MYSQL_PWD (default root, none).
const fs = require('fs'), path = require('path'), mysql = require('mysql2/promise');
const cases = require('./receipts/cases.js'), dir = path.join(__dirname, 'receipts');
const args = process.argv.slice(2), opt = (n) => { const i = args.indexOf(n); return i < 0 ? null : args[i + 1]; };
const at = (a, user, password) => { const [host, port] = (a || '').split(':'); return { host, port: Number(port), user: user || 'root', password: password || '', dateStrings: true }; };
const servers = { nadb: at(args[0], process.env.NADB_USER, process.env.NADB_PWD), mysql: at(args[1], process.env.MYSQL_USER, process.env.MYSQL_PWD) };
if (!servers.nadb.port || !servers.mysql.port) { console.error('receipts.js NADB_HOST:PORT MYSQL_HOST:PORT [--only NAME] [--write BUILD]'); process.exit(2); }

// A step is [session, sql] or [session, 'prepare NAME', sql] or [session, 'execute NAME', values].
async function run(server, one) {
  const open = {}, kept = {}, out = [];
  const conn = async (s) => {
    if (open[s]) return open[s];
    const c = open[s] = await mysql.createConnection(servers[server]);
    c.on('error', () => {});
    await c.query('CREATE DATABASE IF NOT EXISTS nadb_receipt');
    await c.query('USE nadb_receipt');
    return c;
  };
  const first = await mysql.createConnection(servers[server]);
  await first.query('DROP DATABASE IF EXISTS nadb_receipt');
  await first.query('CREATE DATABASE nadb_receipt');
  try {
    for (const [s, what, more] of one.steps) {
      const c = await conn(s);
      let text;
      try {
        let r;
        if (what.startsWith('prepare ')) { kept[what.slice(8)] = await c.prepare(more); text = 'ok'; }
        else {
          [r] = what.startsWith('execute ') ? await kept[what.slice(8)].execute(more) : await c.query(what);
          text = Array.isArray(r) ? (r.length ? r.map((x) => Object.values(x).map(String).join(', ')).join(' / ') : '(no rows)') : r.affectedRows ? `ok, ${r.affectedRows} row(s)` : 'ok';
        }
      } catch (e) { text = `ERROR ${e.errno}: ${e.sqlMessage || e.message}`; }
      out.push(text);
    }
    await first.query('DROP DATABASE nadb_receipt');
  } finally { first.destroy(); for (const c of Object.values(open)) c.destroy(); }
  return out;
}
const brief = (t) => t.replace(/^(ERROR \d+).*/s, '$1'); // the number is compared, the wording is only shown
const cell = (t) => t.replace(/\|/g, '\\|').replace(/\n/g, ' ');

(async () => {
  const version = {};
  for (const s of ['nadb', 'mysql']) { const c = await mysql.createConnection(servers[s]); version[s] = (await c.query('SELECT VERSION() v'))[0][0].v; c.destroy(); }
  if (/nadb/i.test(version.mysql) || !/^8\./.test(version.mysql)) throw new Error('the second server is no MySQL 8: ' + version.mysql);
  let bad = 0;
  for (const [name, one] of Object.entries(cases)) {
    if (opt('--only') && opt('--only') !== name) continue;
    const got = { nadb: await run('nadb', one), mysql: await run('mysql', one) };
    const differ = got.nadb.map((x, i) => (brief(x) === brief(got.mysql[i]) ? null : i + 1)).filter(Boolean);
    const same = one.claim === 'same';
    if (same === differ.length > 0) { bad++; console.log(`CLAIM IS FALSE ${name}: said "${one.claim}", steps that differ: ${differ.join(', ') || 'none'}`); }
    const file = path.join(dir, name + '.json'), page = path.join(dir, name + '.md');
    if (opt('--write')) {
      if (same === differ.length > 0) continue;
      const how = { nadb_built_from: opt('--write'), mysql: version.mysql, made: new Date().toISOString().slice(0, 16) + 'Z' };
      fs.writeFileSync(file, JSON.stringify({ claim: one.claim, ...how, steps: one.steps, ...got }, null, 1) + '\n');
      fs.writeFileSync(page, `# ${one.title}\n\n${one.why}\n\n**Claim: ${same ? 'nadb and MySQL answer the same.' : 'the two differ, and nadb means to.'}** Steps that differ: ${differ.join(', ') || 'none'}.\n\nMySQL ${how.mysql}, nadb built from ${how.nadb_built_from}, ${how.made}. Made by \`compat/receipts.js\`, not by hand.\n\n` +
        '| | Session | Sent | nadb | MySQL |\n|---|---|---|---|---|\n' + one.steps.map(([s, a, b], i) => `| ${i + 1} | ${s} | \`${cell(a.startsWith('execute ') ? a + ' ' + JSON.stringify(b) : a + (b ? ': ' + b : ''))}\` | ${cell(got.nadb[i])} | ${cell(got.mysql[i])} |`).join('\n') + '\n' + (one.docs ? `\nMySQL's manual: ${one.docs}\n` : "\nWe have not found this in MySQL's manual; the proof is the run above.\n"));
      console.log('written ', name);
    } else {
      if (!fs.existsSync(file)) { bad++; console.log('NO RECEIPT', name); continue; }
      const was = JSON.parse(fs.readFileSync(file)); let ok = JSON.stringify(was.steps) === JSON.stringify(one.steps);
      if (!ok) console.log('THE CASE CHANGED since its receipt', name);
      for (const s of ['nadb', 'mysql']) got[s].forEach((x, i) => { if (brief(x) !== brief(was[s][i] || '')) { ok = false; console.log(`CHANGED ${name}, step ${i + 1}, ${s}: was ${was[s][i]}, is ${x}`); } });
      if (ok) console.log('ok      ', name); else bad++;
    }
  }
  process.exit(bad ? 1 : 0);
})().catch((e) => { console.error(e.message); process.exit(2); });
