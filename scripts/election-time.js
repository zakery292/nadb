// Time to a new Peacekeeper: after kill -9 of the Peacekeeper, after a
// clean stop of it (SIGTERM), and after a clean stop and start of all.
//   node scripts/election-time.js BINARY [PORT] [ROUNDS]
// Its own three nodes (two data, one witness) on this machine.
const { spawn, execFileSync } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path');
const [bin, p0 = '18760', roundsArg = '8'] = process.argv.slice(2), P = +p0, ROUNDS = +roundsArg;
const cluster = `0=D@127.0.0.1:${P}:${P + 3},1=D@127.0.0.1:${P + 1}:${P + 4},2=W@127.0.0.1:${P + 2}:${P + 5}`;
const env = { ...process.env, NADB_CLUSTER: cluster }, wait = (ms) => new Promise((r) => setTimeout(r, ms));
const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-elect-'));
const nodes = [];
const start = (i) => { nodes[i] = spawn(bin, ['serve', ...fresh(bin), '--id', i, '--dir', `${dir}/${i}`].map(String), { env, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] }); };
const exited = (i) => new Promise((r) => (nodes[i].exitCode != null || nodes[i].signalCode != null ? r() : nodes[i].once('exit', r)));
const leader = (not) => {
  try {
    const l = execFileSync(bin, ['status'], { env, timeout: 2000 }).toString().split('\n').find((x) => x.includes('peacekeeper'));
    const n = l ? +l.trim().split(/\s+/)[0] : null;
    return n === not ? null : n;
  } catch { return null; }
};
const until = async (not) => { const t = Date.now(); while (Date.now() - t < 60000) { const l = leader(not); if (l != null) return [l, Date.now() - t]; await wait(20); } return [null, 60000]; };
const stats = (l) => { const s = [...l].sort((a, b) => a - b); return `median ${s[s.length >> 1]} ms, min ${s[0]}, max ${s[s.length - 1]} (${l.join(' ')})`; };
(async () => {
  [0, 1, 2].forEach(start);
  let [lead] = await until(null);
  const out = { kill: [], stop: [], all: [] };
  for (const how of ['kill', 'stop']) for (let r = 0; r < ROUNDS; r++) {
    const t = Date.now();
    nodes[lead].kill(how === 'kill' ? 'SIGKILL' : 'SIGTERM');
    const old = lead;
    const [n] = await until(old);
    out[how].push(Date.now() - t);
    await exited(old); start(old);
    await wait(1500);
    lead = n ?? (await until(null))[0];
  }
  for (let r = 0; r < ROUNDS; r++) {
    for (const i of [0, 1, 2]) nodes[i].kill('SIGTERM');
    await Promise.all([0, 1, 2].map(exited));
    const t = Date.now();
    [0, 1, 2].forEach(start);
    [lead] = await until(null);
    out.all.push(Date.now() - t);
    await wait(1000);
  }
  for (const k of Object.keys(out)) console.log(`${k.padEnd(5)} ${stats(out[k])}`);
})().catch((e) => console.error(e)).then(() => {
  for (const n of nodes) n.kill('SIGKILL');
  setTimeout(() => { fs.rmSync(dir, { recursive: true, force: true }); process.exit(0); }, 300);
});
