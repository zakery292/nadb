// Full-text search while versions are mixed (doc 19, section 0).
//   node scripts/fulltext-mixed.js NEW_BINARY OLD_BINARY [PORT]
// Two data nodes and a witness of its own on this machine. Node 1 is OLD (0.1.6
// or 0.1.7) and node 0, which leads, NEW:
//   - a FULLTEXT index on one column works as before, also read by the old node;
//   - one on several columns, and a procedure with MATCH, are refused (1235):
//     a node of 0.1.7 would end over them;
//   - the old node then leads, and answers;
//   - once node 1 is NEW too, all of it is taken, and the old index still finds.
// Needs compat/node_modules (mysql2).
const { spawn, execFileSync } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [NEW, OLD, p0 = '18800'] = process.argv.slice(2);
const P = +p0;
const cluster = [0, 1, 2].map((i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${P + i}:${P + 3 + i}`).join(',');
const env = { ...process.env, NADB_CLUSTER: cluster };
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-fulltext-mixed-'));
const nodes = [];
let bad = 0;
const say = (ok, what, more = '') => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what, ok ? '' : more); };
const start = (i, bin) => {
  const made = fs.existsSync(`${dir}/${i}`) ? [] : fresh(bin);
  nodes[i] = spawn(bin, ['serve', ...made, '--id', i, '--dir', `${dir}/${i}`, ...(i < 2 ? ['--mysql', `127.0.0.1:${P + 6 + i}`] : [])].map(String),
    { env, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] });
};
const up = (i) => nodes[i].exitCode == null && nodes[i].signalCode == null;
const stop = async (i) => { if (up(i)) { nodes[i].kill('SIGTERM'); await new Promise((r) => nodes[i].once('exit', r)); } };
const leader = () => {
  try {
    const l = execFileSync(NEW, ['status'], { env, timeout: 4000 }).toString().split('\n').find((x) => x.includes('peacekeeper'));
    return l ? +l.trim().split(/\s+/)[0] : null;
  } catch { return null; }
};
// A node leads when the other data node was away.
const lead = async (i, otherBin) => {
  for (let k = 0; k < 20 && leader() !== i; k++) {
    await stop(1 - i);
    for (let n = 0; n < 60 && leader() !== i; n++) await wait(500);
    start(1 - i, otherBin);
    await wait(3000);
  }
  return leader() === i;
};
async function ask(i, sql) {
  for (let k = 0; ; k++) {
    let c;
    try {
      c = await mysql.createConnection({ host: '127.0.0.1', port: P + 6 + i, user: 'root', rowsAsArray: true });
      const [r] = await c.query(sql);
      return Array.isArray(r) ? JSON.stringify(r) : 'done';
    } catch (e) {
      if (k < 20 && (!e.errno || e.errno < 1000 || e.code === 'ECONNREFUSED')) { await wait(500); continue; }
      return `${e.errno} ${e.message}`;
    } finally { if (c) c.destroy(); }
  }
}

// For what is to be taken: a node that has just come up has not shown yet what
// it knows.
const taken = async (q) => {
  let r;
  for (let k = 0; k < 40 && /Waiting for node/.test(r = await ask(0, q)); k++) await wait(500);
  return r;
};

(async () => {
  try {
    await fresh.before(OLD, `${dir}/1`, () => { start(1, OLD); return nodes[1]; });
    start(0, NEW); start(2, NEW);
    await wait(3000);
    start(1, OLD);
    say(await lead(0, OLD), 'the new node leads');
    for (const q of ['CREATE DATABASE ft', 'CREATE TABLE ft.m (id INT PRIMARY KEY, a TEXT, b TEXT, FULLTEXT f(a))', "INSERT INTO ft.m VALUES (1,'red fox','bird'),(2,'blue','red red')"]) {
      const r = await taken(q);
      say(r === 'done', q.slice(0, 50), r);
    }
    say(await ask(0, "SELECT id FROM ft.m WHERE MATCH(a) AGAINST('red')") === '[[1]]', 'a search with its score');
    const refused = ["CREATE PROCEDURE ft.p() SELECT id, MATCH(a) AGAINST('red') FROM ft.m", 'ALTER TABLE ft.m ADD FULLTEXT g(a,b)', 'CREATE TABLE ft.n (a TEXT, b TEXT, FULLTEXT g(a,b))'];
    for (const q of refused) {
      const r = await ask(0, q);
      say(/^1235 .*Waiting for node 1/.test(r), 'refused: ' + q.slice(0, 50), r);
    }
    say(await lead(1, NEW), 'the old node leads');
    const r = await ask(1, "SELECT id FROM ft.m WHERE MATCH(a) AGAINST('red' IN BOOLEAN MODE)");
    say(up(1) && r === '[[1]]', 'the old node answers', r);
    await stop(1);
    start(1, NEW);
    await wait(3000);
    say(await lead(0, NEW), 'all are new');
    for (const q of refused) {
      const r = await taken(q);
      say(r === 'done', 'taken: ' + q.slice(0, 50), r);
    }
    say(await ask(0, "SELECT id FROM ft.m WHERE MATCH(a,b) AGAINST('+red +bird' IN BOOLEAN MODE)") === '[[1]]', 'a search in both columns');
    say(await ask(0, "SELECT id FROM ft.m WHERE MATCH(a) AGAINST('red')") === '[[1]]', 'the old index still finds');
    const check = await ask(0, 'CHECK TABLE ft.m');
    say(check.includes('"OK"'), 'CHECK TABLE', check);
    say([0, 1, 2].every(up), 'every node runs');
  } catch (e) { say(false, e.message); }
  for (const i of [0, 1, 2]) if (nodes[i]) await stop(i);
  if (bad) console.log('logs in', dir); else fs.rmSync(dir, { recursive: true });
  process.exit(bad ? 1 : 0);
})();
