// A Peacekeeper that freezes (SIGSTOP) must not hold up clients of the other
// data node, whenever they connected: node scripts/freeze-test.js BINARY [PORT]
// Needs compat/node_modules (mysql2). Its own three nodes on this machine.
const { spawn, spawnSync, execFileSync } = require('child_process');
const fs = require('fs'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, p0 = '18640'] = process.argv.slice(2), P = +p0;
const cluster = `0=D@127.0.0.1:${P}:${P + 3},1=D@127.0.0.1:${P + 1}:${P + 4},2=W@127.0.0.1:${P + 2}:${P + 5}`;
const env = { ...process.env, NADB_CLUSTER: cluster }, wait = (ms) => new Promise((r) => setTimeout(r, ms));
const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-freeze-'));
const nodes = [0, 1, 2].map((i) => spawn(bin, ['serve', '--new-cluster', '--id', i, '--dir', `${dir}/${i}`, '--mysql', `127.0.0.1:${P + 6 + i}`].map(String), { env, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] }));
const FREEZE = 6000;
(async () => {
  let bad = 0;
  const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };
  let lead = null;
  for (const i of [0, 1, 2]) if (spawnSync(path.join(__dirname, 'running.sh'), [i, nodes[i].pid, `${dir}/${i}.log`, P + i, P + 3 + i, P + 6 + i].map(String), { stdio: 'inherit' }).status) return 1;
  for (let i = 0; i < 50 && lead == null; i++) {
    await wait(200);
    const l = execFileSync(bin, ['status'], { env }).toString().split('\n').find((x) => x.includes('peacekeeper'));
    if (l) lead = +l.trim().split(/\s+/)[0];
  }
  if (lead == null) throw new Error('no Peacekeeper');
  const port = P + 6 + (1 - lead), open = () => mysql.createConnection({ host: '127.0.0.1', port, user: 'root', connectTimeout: 9000 });
  const c = await open();
  await c.query('CREATE DATABASE f'); await c.query('CREATE TABLE f.t (id INT PRIMARY KEY)');
  const pool = await Promise.all(Array.from({ length: 24 }, open));
  // (Every one has used its link to the Peacekeeper.)
  for (const [i, x] of pool.entries()) await x.query('INSERT INTO f.t VALUES (?)', [i]);
  const [inTx, locked] = [await open(), await open()];
  await inTx.query('BEGIN'); await inTx.query('INSERT INTO f.t VALUES (1000)');
  await locked.query("SELECT GET_LOCK('l', 0)");
  const t0 = Date.now(), at = () => Date.now() - t0;
  nodes[lead].kill('SIGSTOP');
  setTimeout(() => nodes[lead].kill('SIGCONT'), FREEZE);
  const sure = new Set(Array.from({ length: 24 }, (_, i) => i));
  const one = async (conn, id) => { const s = at(); try { await (await conn).query('INSERT INTO f.t VALUES (?)', [id]); sure.add(id); return { s, e: at(), ok: true }; } catch (e) { return { s, e: at(), err: e.errno || e.code }; } };
  const read = pool[20].query('SELECT COUNT(*) n FROM f.t').then(([r]) => `${r[0].n} rows after ${at()} ms`, (e) => 'failed: ' + (e.errno || e.code));
  // One that is on its way when it freezes, then a pair every 300 ms.
  const old = [one(pool[0], 100)], fresh = [];
  for (let i = 1; i < 16; i++) { await wait(300); old.push(one(pool[i], 100 + i)); fresh.push(one(open(), 200 + i)); }
  const tx = inTx.query('INSERT INTO f.t VALUES (1001)').then(() => inTx.query('COMMIT')).then(() => 'committed', (e) => e.errno || e.code);
  const lock = locked.query("SELECT RELEASE_LOCK('l')").then(([r]) => JSON.stringify(r), (e) => e.errno || e.code);
  const show = (l) => l.map((r) => `${r.s}+${r.e - r.s}${r.ok ? '' : ' (' + r.err + ')'}`).join(', ');
  const [o, f] = [await Promise.all(old), await Promise.all(fresh)];
  console.log('ms at which it began + ms it took\n  connected before:', show(o), '\n  new:             ', show(f));
  const slow = (l) => l.filter((r) => r.e - r.s > 2500 || (r.s > 2500 && !r.ok)).length;
  say(!slow(o), `connected before: ${slow(o)} of ${o.length} waited longer than 2.5 s, or failed after that time`);
  say(!slow(f), `new connections:  ${slow(f)} of ${f.length} did`);
  const codes = [...new Set([...o, ...f].filter((r) => !r.ok).map((r) => r.err))];
  say(codes.every((x) => x === 1053), `an unknown outcome is 1053, never 1205 or 1213: ${codes}`);
  say(!(await read).startsWith('failed'), `a SELECT on its way when it froze: ${await read}`);
  say(await tx !== 'committed', `a transaction begun on the frozen node: ${await tx}`);
  console.log('      the lock held there:', await lock);
  await wait(Math.max(0, FREEZE - at()) + 1500);
  const c2 = await open(), have = new Set((await c2.query('SELECT id FROM f.t'))[0].map((r) => r.id));
  const lost = [...sure].filter((id) => !have.has(id));
  say(!lost.length, `confirmed ${sure.size}, missing ${lost.length}`);
  say(!have.has(1000) && !have.has(1001), 'nothing of the transaction is there');
  return bad;
})().catch((e) => { console.error(e); return 1; }).then((bad) => {
  for (const n of nodes) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
  fs.rmSync(dir, { recursive: true, force: true });
  process.exit(bad ? 1 : 0);
});
