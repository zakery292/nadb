// A data node that does not lead stands still (SIGSTOP) while clients of it
// have rows and a named lock: how long do clients of the Peacekeeper wait?
//   node scripts/silent-node-test.js BINARY [PORT]
// Needs compat/node_modules (mysql2). Its own three nodes, with a cluster key.
const { spawn, spawnSync, execFileSync } = require('child_process');
const fs = require('fs'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, p0 = '18660'] = process.argv.slice(2), P = +p0;
const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-silent-'));
fs.writeFileSync(`${dir}/key`, require('crypto').randomBytes(32).toString('hex') + '\n', { mode: 0o600 });
const env = { ...process.env, NADB_KEY_FILE: `${dir}/key`, NADB_CLUSTER: `0=D@127.0.0.1:${P}:${P + 3},1=D@127.0.0.1:${P + 1}:${P + 4},2=W@127.0.0.1:${P + 2}:${P + 5}` };
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const nodes = [0, 1, 2].map((i) => spawn(bin, ['serve', '--new-cluster', '--id', i, '--dir', `${dir}/${i}`, '--mysql', `127.0.0.1:${P + 6 + i}`].map(String), { env, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] }));
(async () => {
  let bad = 0, lead = null;
  const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };
  for (const i of [0, 1, 2]) if (spawnSync(path.join(__dirname, 'running.sh'), [i, nodes[i].pid, `${dir}/${i}.log`, P + i, P + 3 + i, P + 6 + i].map(String), { stdio: 'inherit' }).status) return 1;
  for (let i = 0; i < 50 && lead == null; i++) {
    await wait(200);
    const l = execFileSync(bin, ['status'], { env }).toString().split('\n').find((x) => x.includes('peacekeeper'));
    if (l) lead = +l.trim().split(/\s+/)[0];
  }
  if (lead == null) throw new Error('no Peacekeeper');
  const open = (n) => mysql.createConnection({ host: '127.0.0.1', port: P + 6 + n, user: 'root', connectTimeout: 9000 });
  const a = await open(lead), b = await open(lead), c = await open(1 - lead), d = await open(1 - lead);
  await a.query('CREATE DATABASE f'); await a.query('CREATE TABLE f.t (id INT PRIMARY KEY, n INT)');
  await a.query('INSERT INTO f.t VALUES (1, 0), (2, 0)');
  await c.query('BEGIN'); await c.query('UPDATE f.t SET n = 5 WHERE id = 1');
  await d.query("SELECT GET_LOCK('l', 0)");
  await wait(6000);
  // Six seconds of nothing are no silence: the nodes talk all the time.
  await c.query('UPDATE f.t SET n = 6 WHERE id = 1');
  say(true, 'a transaction left alone for 6 s goes on');
  nodes[1 - lead].kill('SIGSTOP');
  const t0 = Date.now(), at = () => Date.now() - t0;
  const row = a.query('UPDATE f.t SET n = n + 1 WHERE id = 1').then(() => at());
  const lock = b.query("SELECT GET_LOCK('l', 30) x").then(([r]) => [r[0].x, at()]);
  const other = await (await open(lead)).query('UPDATE f.t SET n = 1 WHERE id = 2').then(() => at());
  say(other < 1500, `another row: ${other} ms`);
  const ms = await row, [got, lms] = await lock;
  say(ms > 1000 && ms < 8000, `the row it had: ${ms} ms`);
  say(got === 1 && lms < 8000, `the named lock: ${got} after ${lms} ms`);
  nodes[1 - lead].kill('SIGCONT');
  const said = await Promise.race([c.query('COMMIT').then(() => 'committed', (e) => e.errno || e.code), wait(9000).then(() => 'no answer')]);
  say(![ 'committed', 'no answer' ].includes(said), `COMMIT of the transaction that was rolled back: ${said}`);
  const again = await open(1 - lead);
  await again.query('UPDATE f.t SET n = n + 10 WHERE id = 1');
  const [[r]] = await a.query('SELECT n FROM f.t WHERE id = 1');
  say(r.n === 11, `the row is ${r.n}: only what was confirmed (1 + 10)`);
  if (bad) for (const i of [0, 1, 2]) console.log(`-- node ${i}:`, fs.readFileSync(`${dir}/${i}.log`, 'utf8').split('\n').slice(-6).join('\n'));
  return bad;
})().catch((e) => { console.error(e); return 1; }).then((bad) => {
  for (const n of nodes) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
  fs.rmSync(dir, { recursive: true, force: true });
  process.exit(bad ? 1 : 0);
});
