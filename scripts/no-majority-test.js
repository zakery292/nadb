// With no majority, a statement ends with an error a MySQL client knows,
// within one limit for the whole statement (max(10 × election timeout, 3 s);
// here 3 s), never a wait without end. Three nodes (0, 1 data; 2 witness)
// on this machine, no key. Two cases, each with no account and with one:
//   voters paused     the Peacekeeper's two voters get SIGSTOP; clients on
//                     the Peacekeeper's port
//   leader paused     the Peacekeeper and the witness get SIGSTOP; clients
//                     on the other data node's port
// In each: a read, a write, a PREPARE and an EXECUTE (of one prepared
// before, and of one whose column was gone when it last ran) on connections
// opened before, and a new login.
// Each must fail within LIMIT_MS (default 5000) with 1205 (did not run),
// 1053 (may have run, or go to another server) or 2013/4031 (closed).
//   node scripts/no-majority-test.js BINARY [PORT=25400]
// Needs compat/node_modules (mysql2).
const { spawn, execFileSync } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, p0 = '25400'] = process.argv.slice(2);
const P = +p0, LIMIT = +(process.env.LIMIT_MS || 5000);
const C = [0, 1, 2].map((i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${P + i}:${P + 3 + i}`).join(',');
const env = { ...process.env, NADB_CLUSTER: C };
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
let bad = 0;
const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };

async function run(account) {
  const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-nomaj-'));
  const nodes = [0, 1, 2].map((i) => spawn(bin, ['serve', ...fresh(bin), '--id', i, '--dir', `${dir}/${i}`, ...(i < 2 ? ['--mysql', `127.0.0.1:${P + 6 + i}`] : [])].map(String),
    { env, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] }));
  const login = account ? { user: 'root', password: 'pw-for-this-test' } : { user: 'root' };
  const conn = (i, who = login) => mysql.createConnection({ host: '127.0.0.1', port: P + 6 + i, ...who, connectTimeout: 60000 });
  async function fails(what, f) {
    const t0 = Date.now();
    const r = await Promise.race([f().then(() => ({ answered: true }), (e) => ({ e })), wait(60000).then(() => ({ none: true }))]);
    const ms = Date.now() - t0;
    const code = r.e && (r.e.errno || r.e.code);
    const known = r.e && ([1205, 1053, 2013, 4031].includes(r.e.errno) || /PROTOCOL_CONNECTION_LOST|ECONNRESET/.test(r.e.code || ''));
    say(!!known && ms <= LIMIT, `${account ? 'account' : 'no account'}, ${what}: ${r.answered ? 'ANSWERED' : r.none ? 'NO ANSWER in 60 s' : `${code} ${(r.e.message || '').slice(0, 110)}`} after ${ms} ms`);
  }
  try {
    let st = '';
    for (let i = 0; i < 50 && !/peacekeeper/.test(st); i++) { await wait(200); try { st = execFileSync(bin, ['status'], { env, encoding: 'utf8', timeout: 9000 }); } catch { st = ''; } }
    const pk = /^0 .*peacekeeper/m.test(st) ? 0 : 1;
    const k = await conn(pk, { user: 'root' });
    // (The first account closes this connection: made last.)
    await k.query('CREATE DATABASE f');
    await k.query('CREATE TABLE f.t (v INT)');
    await k.query('CREATE TABLE f.w (id INT PRIMARY KEY, v INT)');
    await k.query('CREATE VIEW f.x AS SELECT id, v FROM f.w');
    if (account) await k.query("CREATE USER 'root'@'%' IDENTIFIED BY 'pw-for-this-test'");
    k.end().catch(() => {});
    await wait(1500);
    for (const [name, stop, port] of [['voters paused, the Peacekeeper\'s port', [1 - pk, 2], pk], ['Peacekeeper and witness paused, the other port', [pk, 2], 1 - pk]]) {
      const a = await conn(port), b = await conn(port), d = await conn(port), e = await conn(port);
      await a.query('SELECT 1'); await b.query('SELECT 1'); await d.query('SELECT 1');
      const before = await e.prepare('SELECT COUNT(*) FROM f.t WHERE v = ?');
      // (Its column was gone at its last run, so the next one asks the
      // Peacekeeper for the last change of the table first.)
      const g = await conn(port), untyped = await g.prepare('DELETE FROM f.x WHERE v <> ?');
      await d.query('ALTER TABLE f.w RENAME COLUMN v TO gone');
      const failed = await untyped.execute([1]).then(() => 0, (e) => e.errno);
      say(failed === 1356, `${account ? 'account' : 'no account'}, ${name}: with its column gone the statement fails with 1356 (${failed})`);
      await d.query('ALTER TABLE f.w RENAME COLUMN gone TO v');
      for (const i of stop) nodes[i].kill('SIGSTOP');
      await wait(1000);
      await fails(`${name}: read on an open connection`, () => a.query('SELECT COUNT(*) FROM f.t'));
      await fails(`${name}: write on an open connection`, () => b.query('INSERT INTO f.t VALUES (1)'));
      await fails(`${name}: PREPARE on an open connection`, () => d.prepare('SELECT v FROM f.t WHERE v > ?'));
      await fails(`${name}: EXECUTE of one prepared before`, () => before.execute([1]));
      await fails(`${name}: EXECUTE of one whose column was gone before`, () => untyped.execute([1]));
      await fails(`${name}: new login`, async () => { const c = await conn(port); await c.query('SELECT 1'); c.end(); });
      for (const i of stop) nodes[i].kill('SIGCONT');
      a.destroy(); b.destroy(); d.destroy(); e.destroy(); g.destroy();
      // (Until it leads again.)
      for (let i = 0; i < 100; i++) { try { const c = await conn(port); await c.query('SELECT 1'); c.end(); break; } catch { await wait(200); } }
    }
  } catch (e) {
    say(false, e.stack);
  } finally {
    for (const n of nodes) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
    await wait(300);
    if (process.env.KEEP) console.log('      kept', dir); else fs.rmSync(dir, { recursive: true, force: true });
  }
}

(async () => {
  await run(false);
  await run(true);
  process.exit(bad ? 1 : 0);
})();
