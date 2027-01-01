// node scripts/hand-over-links.js BIN PORT 2d1w|3d|4d1w RTT_MS ROUNDS stop|read|command|drain|freeze
// Direct local client ports. Each peer direction has a delay relay.
// The last stopped node rejoins immediately before the next stop.
// With RESTART_ALL=1 restart every other eligible successor too.
'use strict';
const { spawn } = require('node:child_process');
const assert = require('node:assert/strict');
const { once } = require('node:events');
const fs = require('node:fs'), path = require('node:path'), os = require('node:os'), net = require('node:net');
const mysql = require(require.resolve('mysql2/promise', { paths: [path.join(__dirname, '../compat')] }));
const [bin, port, topology, latency, rounds, mode] = process.argv.slice(2);
const n = { '2d1w': 3, '3d': 3, '4d1w': 5 }[topology], P = +port;
assert(n && P > 0 && P + 40 < 65536 && +latency >= 0 && +rounds > 0 && ['stop', 'read', 'command', 'drain', 'freeze'].includes(mode));
const host = '127.0.0.1', ids = Array.from({length:n}, (_, i) => i);
const data = ids.filter(i => i < n - 1 || topology === '3d');
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-hand-links-'));
const nodes = [], sockets = new Set(), relays = [], flags = require('./new-cluster')(bin);
const via = (i,j) => i === j ? P+j : P+15+n*i+j;
const wait = ms => new Promise(resolve => setTimeout(resolve, ms)), now = () => performance.now();
function delay(src, dst, ms) {
  const send = f => ms ? setTimeout(f, ms) : f();
  src.on('data', b => send(() => { if (!dst.destroyed) dst.write(b); }));
  src.on('end', () => send(() => { dst.destroy(); src.destroy(); }));
}
async function relay(i,j) {
  const server = net.createServer({allowHalfOpen:true}, a => {
    const b = net.connect({host, port:P+j, allowHalfOpen:true});
    for (const s of [a,b]) {
      sockets.add(s);
      s.setNoDelay(true);
      s.on('error', () => { a.destroy(); b.destroy(); });
      s.on('close', () => sockets.delete(s));
    }
    delay(a,b,i<j ? Math.floor(+latency/2) : Math.ceil(+latency/2));
    delay(b,a,i>j ? Math.floor(+latency/2) : Math.ceil(+latency/2));
  });
  relays.push(server);
  server.listen(via(i,j),host);
  await once(server,'listening');
}
function boot(i) {
  const network = ids.map(j => j+'='+(data.includes(j)?'D':'W')+'@'+host+':'+via(i,j)+':'+(P+5+j)).join(',');
  const p = nodes[i] = spawn(bin, ['serve',...flags,'--id',String(i),'--dir',path.join(dir,String(i)),
    '--mysql',host+':'+(P+10+i)], { env:{...process.env,NADB_CLUSTER:network}, stdio:['ignore','ignore','pipe'] });
  p.log = '';
  p.stderr.on('data', b => { p.log = (p.log+b).slice(-4096); });
  p.done = once(p,'exit');
}
async function ask(i, command='STATUS') {
  const s = net.connect(P+5+i,host);
  s.setTimeout(5000,()=>s.destroy(Error('timeout')));
  s.write(command+'\n');
  let text='';
  for await (const b of s) {
    text+=b;
    if(text.includes('\n')) return JSON.parse(text.split('\n')[0]);
  }
  throw Error('closed');
}
async function until(check) {
  const end = now()+20000;
  while(now()<end) {
    const v=await check();
    if(v!==undefined) return v;
    await wait(5);
  }
  throw Error('timeout waiting for cluster');
}
const status = i => ask(i).catch(()=>null);
const settled = () => until(async () => {
  const all = await Promise.all(ids.map(status)), h=all.find(x=>x?.role==='peacekeeper');
  if(h && all.every(x=>x && !x.votes_in_ms && x.leader===h.node && x.term===h.term && x.role!=='recovering')
      && h.peers.every(p=>p.flushed===h.last && p.flushed>0)) return h.node;
});
const conn = i => mysql.createConnection({host,port:P+10+i,user:'root'});
async function reading(i) {
  const c=await conn(i);
  const q=c.query('SELECT SLEEP(2) FROM f.t').finally(()=>c.destroy());
  q.catch(()=>{});
  await wait(100);
  return {q};
}
async function drain(a) {
  // A command can wait for an active reader while writes still finish.
  const {q}=await reading(a);
  const command=ask(a,'HANDOVER');
  await wait(100);
  const write=ask(a,'PUT default during kept');
  assert.equal(await Promise.race([q.then(()=> 'read'),write.then(()=> 'write')]), 'write');
  assert((await write).ok);
  await q;
  const result=await command;
  assert(result.ok,JSON.stringify(result));
  const b=await settled();
  assert.notEqual(a,b);
  assert.equal((await ask(b,'GET during')).value, 'kept');
  assert.equal((await ask(a,'HANDOVER')).error,'hand_over');
  await until(async()=>nodes[a].log.match(/hand-over requested by client 127\.0\.0\.1:\d+ refused/) || undefined);
  console.log('PASS read drain and refusal log');
}
async function freeze(b) {
  // Leave a command pending across a change of leader.
  assert.equal(topology,'2d1w');
  const a=1-b;
  const reader=await reading(b);
  const frozen=ask(b,'HANDOVER');
  frozen.catch(()=>{});
  await wait(100);
  nodes[b].kill('SIGSTOP');
  try {
    await until(async()=> (await status(a))?.role==='peacekeeper' || undefined);
  } finally {
    nodes[b].kill('SIGCONT');
  }
  const reply=await frozen;
  assert.equal(reply.error,'hand_over');
  assert.doesNotMatch(reply.detail,/still leading/);
  await reader.q.catch(()=>{});
  assert.match(nodes[b].log,/hand-over requested by client 127\.0\.0\.1:\d+ refused/);
  console.log('PASS frozen leader:',reply.detail);
}
async function run() {
  for(const i of ids) for(const j of ids) if(i!==j) await relay(i,j);
  ids.forEach(boot);
  const first=await settled();
  if(['read','drain','freeze'].includes(mode)) {
    const c=await conn(first);
    await c.query('CREATE TABLE f.t (id INT PRIMARY KEY)');
    await c.query('INSERT INTO f.t VALUES (1)');
    await c.end();
  }
  if(mode==='freeze') return freeze(first);
  if(mode==='drain') return drain(first);
  let last=data.find(i=>i!==first);
  nodes[last].kill('SIGTERM');
  assert.equal((await nodes[last].done)[0],0);
  boot(last);
  const gaps=[];
  for(let r=0;r<+rounds;r++) {
    const a=await settled();
    if(process.env.RESTART_ALL==='1') {
      assert(['stop','read'].includes(mode));
      // Preserve a quorum throughout. Let the actual leader pick the target.
      for(const i of data.filter(i=>i!==a && i!==last)) {
        nodes[i].kill('SIGTERM');
        assert.equal((await nodes[i].done)[0],0);
        boot(i);
        assert.equal(await settled(),a);
      }
    }
    let read;
    if(mode==='read') {
      const c=await conn(a);
      read=c.query('SELECT SLEEP(2) FROM f.t').then(()=> 'ended',()=> 'closed').finally(()=>c.destroy());
      await wait(50);
    }
    const t=now();
    if(mode==='command') {
      const result=await ask(a,'HANDOVER');
      assert(result.ok, JSON.stringify(result));
    } else nodes[a].kill('SIGTERM');
    const b=await until(async()=>{
      const next=(await Promise.all(data.filter(i=>i!==a).map(status))).find(x=>x?.role==='peacekeeper');
      if(next && (await ask(next.node,'PUT default row'+r+' kept')).ok) return next.node;
    });
    const gap=now()-t;
    const log=nodes[a].log.split('\n').filter(l=>l.includes('hand-over') || l.includes('handed over')).slice(-1).join('');
    gaps.push(gap);
    if(mode!=='command') {
      assert.equal((await nodes[a].done)[0],0);
      if(read) assert.equal(await read,'closed');
      boot(a);
    }
    console.log(r,a,b,last,Math.round(gap),log);
    last=a;
  }
  const a=await settled();
  for(let r=0;r<+rounds;r++) assert.equal((await ask(a,'GET row'+r)).value,'kept');
  gaps.sort((a,b)=>a-b);
  console.log('RESULT',topology,latency,mode,gaps.length,Math.round((gaps[(gaps.length-1)>>1]+gaps[gaps.length>>1])/2),Math.round(gaps.at(-1)));
}
run().catch(e=>{console.error(e,...nodes.map(p=>p.log));process.exitCode=1;}).finally(async()=>{
  for (const p of nodes) p.kill('SIGKILL');
  await Promise.all(nodes.map(p=>p.done));
  for (const s of sockets) s.destroy();
  for (const r of relays) r.close();
  fs.rmSync(dir,{recursive:true,force:true});
});
