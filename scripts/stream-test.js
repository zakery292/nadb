// node scripts/stream-test.js SERVER LOOPBACK FIRST_PORT [SECOND_SERVER [--mixed]]
// --tls exercises timed writes to encrypted client links. --timers runs
// stalled clients and long computations. See long-read-test.py for slow delivery.
// --serializable-only stops after the dependent-write COMMIT proof.
// --mixed expects a buffered answer when only one server supports streams.
// Requires the same mysql2 installation as who-served-test.js. Starts
// disposable data nodes and a witness if SECOND_SERVER is supplied.
const assert = require('node:assert/strict');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path'), net = require('node:net');
const { spawn } = require('node:child_process');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, host, port, other] = process.argv.slice(2).filter(x=>!x.startsWith('--'));
assert(net.isIPv4(host) && host.split('.')[0] === '127');
const mixed = process.argv.includes('--mixed');
const base = +port, nodes = other ? [0,1,2] : [0];
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-stream-'));
const group = nodes.map(i => i+'='+(i===2?'W':'D')+'@'+host+':'+(base+i)+':'+(base+3+i)).join(',');
const env = {NADB_CLUSTER:group, PATH: process.env.PATH};
const wait = n => new Promise(r => setTimeout(r,n));
const live = [], connections = [];
function start(i) {
  const log = fs.openSync(path.join(root,i+'.log'),'a');
  live[i] = spawn(i===1 ? other : bin,['serve','--id',String(i),'--new-cluster','--dir',path.join(root,String(i)),...(i===2?[]:['--mysql',host+':'+(base+6+i)])],{env,stdio:['ignore','ignore',log]});
  fs.closeSync(log);
}
async function status(i=0) {
  return new Promise((resolve,reject) => {
    const s = net.connect(base+3+i,host,() => s.write('STATUS\n'));
    let text = '';
    s.setTimeout(2000,()=>s.destroy(new Error('status timeout')));
    s.on('error',reject);
    s.on('data',b=>{
      text+=b;
      if (text.includes('\n')) {
        s.destroy();
        try { resolve(JSON.parse(text)); } catch(e) { reject(e); }
      }
    });
  });
}
async function until(test) {
  for (let i=0;i<400;i++) {
    if (await test()) return;
    await wait(100);
  }
  throw new Error('condition did not hold');
}
async function open(i=0) {
  const ssl=process.argv.includes('--tls') ? {ca:fs.readFileSync(path.join(root,String(i),'tls-cert.pem'))} : undefined;
  const c = await mysql.createConnection({user:'root',host,port:base+6+i,multipleStatements:true,ssl});
  connections.push(c);
  return c;
}
async function check(c, port) {
  const q = 'SELECT id,b,v,d FROM s.t WHERE a=1 ORDER BY b DESC';
  const [all, fields] = await c.query(q);
  assert.equal(all.length,32);
  assert.equal(all[0].id,32);
  assert.equal(all[1].v,null);
  assert.deepEqual(all[0].v, Buffer.from([0,255]));
  const [rows, binary] = await c.execute(q+' LIMIT ? OFFSET ?',[5,2]);
  assert.deepEqual(rows, all.slice(2,7));
  const meta = f=>f.map(x=>[x.name,x.columnType,x.flags,x.decimals]);
  assert.deepEqual(meta(binary),meta(fields));
  const [empty,zero] = await c.query(q+' LIMIT 0');
  assert.deepEqual(empty,[]);
  assert.deepEqual(meta(zero),meta(fields));
  const [served]=await c.query('SELECT id,@@nadb_node AS node,@@nadb_term AS term,@@nadb_applied AS applied FROM s.t ORDER BY id');
  assert.equal(served.length,32);
  assert(served[0].node===0 && served[0].term>0 && served[0].applied>0);
  for(const {node,term,applied} of served) assert.deepEqual([node,term,applied],[0,served[0].term,served[0].applied]);
  const [multi]=await c.query(q+' LIMIT 2; SELECT FOUND_ROWS() AS n; SELECT SUM(id) AS total FROM s.t');
  assert.equal(multi[1][0].n,2);
  assert.equal(+multi[2][0].total,528);
  console.log('text, prepared, NULL, blob, decimal, fields, reverse index, following results',port);
}
function paused(c) {
  const rows = c.connection.query('SELECT id,pad FROM s.t ORDER BY id').stream({highWaterMark:1});
  const first = new Promise((yes,no)=>{rows.once('data',r=>{rows.pause();assert.equal(r.pad.length,1000000);yes(r.id);});rows.once('error',no);});
  const end = new Promise(resolve=>{rows.once('error',e=>resolve(e.errno||'closed'));rows.once('end',()=>resolve('EOF'));});
  return {first,end,rows};
}
async function interruption(c, a) {
  await a.query("START TRANSACTION; INSERT INTO s.t(id,b) VALUES(55,55)");
  const q = a.connection.query("SELECT id FROM s.t WHERE id=1 OR SLEEP(1)=0 ORDER BY id");
  const first = new Promise((yes,no)=>{q.once('result',yes);q.once('error',no);});
  const ended = new Promise(yes=>{q.once('error',e=>yes(e.errno));q.once('end',()=>yes('EOF'));});
  assert.equal((await first).id,1);
  await c.query('KILL QUERY '+a.threadId);
  assert.equal(await ended,1317);
  await a.query('COMMIT');
  assert.equal((await c.query('SELECT b FROM s.t WHERE id=55'))[0][0].b,55);
  await c.query('DELETE FROM s.t WHERE id=55');
  await a.query('SET max_execution_time=100');
  await assert.rejects(a.query("SELECT id FROM s.t WHERE id=1 OR SLEEP(1)=0 ORDER BY id"),e=>e.errno===3024);
  await a.query('SET max_execution_time=0');
  console.log('KILL QUERY at a row boundary retains prior writes, max_execution_time wins');
}
async function late(c) {
  const rows=[];
  const q = c.connection.query("SELECT id FROM s.t WHERE JSON_LENGTH(IF(id=1,'[1]','bad'))=1 ORDER BY id; SELECT 17 AS wrong");
  q.on('result',r=>rows.push(r.id));
  const error=await new Promise(yes=>{q.once('error',e=>yes(e.message));q.once('end',()=>yes('EOF'));});
  assert.match(error,/JSON/);
  assert.deepEqual(rows,mixed ? [] : [1]);
  assert.equal((await c.query('SELECT 42 AS ok'))[0][0].ok,42);
  console.log(mixed ? 'buffered late error' : 'error after a row, remaining statement skipped, next command answered');
}
async function policy(c, via) {
  await c.query("CREATE USER root");
  c=await open();
  await c.query("CREATE USER 'limited'; GRANT SELECT (id,b) ON s.t TO 'limited'; ALTER TABLE s.t ENABLE ROW SECURITY; CREATE POLICY few ON s.t FOR SELECT TO limited USING (id<=3)");
  const r=await mysql.createConnection({host,user:'limited',port:base+6+via});
  connections.push(r);
  let fields = false;
  const denied = r.connection.query('SELECT pad FROM s.t');
  denied.on('fields',()=>{fields=true;});
  assert(await new Promise(yes=>{denied.once('error',()=>yes(true));denied.once('end',()=>yes(false));}));
  assert(!fields);
  assert.deepEqual((await r.query('SELECT id FROM s.t ORDER BY id')).at(0).map(x=>x.id),[1,2,3]);
  const q=r.connection.query("SELECT id FROM s.t WHERE id=1 OR SLEEP(0.25)=0 ORDER BY id");
  const rows=[];
  const first=new Promise((yes,no)=>{q.once('result',yes);q.once('error',no);});
  const done=new Promise((yes,no)=>{q.on('result',r=>rows.push(r.id));q.once('end',yes);q.once('error',no);});
  await first;
  await c.query("REVOKE SELECT (id,b) ON s.t FROM 'limited'");
  await done;
  assert.deepEqual(rows,[1,2,3]);
  await assert.rejects(r.query('SELECT id FROM s.t'));
  console.log('column denial before fields, row policy, concurrent revoke applies on next statement');
}
// Optional wall-clock check of the same boundaries as the clock unit test.
// With a second server both reads take the forwarding path.
async function timers(via) {
  const hold = await open(via);
  const read = paused(hold);
  assert.equal(await read.first,1);
  const start=Date.now();
  const elapsed=()=>Math.round((Date.now()-start)/1000);
  const active=async()=> (await status(via)).answer_bytes;
  await until(async()=>await active()>0);
  // Both compute for four seconds per row. Neither client is slow.
  async function pace(large) {
    const c=await open(via);
    const q=c.connection.query('SELECT id'+(large?',pad':'')+' FROM s.t WHERE id=1 OR SLEEP(4)=0 ORDER BY id');
    let count=0;
    const end=await new Promise(resolve=>{
      q.on('result',r=>assert.equal(++count,r.id));
      q.once('error',()=>resolve('error'));
      q.once('end',()=>resolve('EOF'));
      c.connection.stream.once('close',()=>resolve('closed'));
    });
    console.log('paced',large,count,end,elapsed());
    assert(elapsed()>=119 && elapsed()<150);
    assert.equal(end,'EOF');
    assert.equal(count,32);
  }
  const stalled=async()=>{
    await wait(55000);
    const held=await active();
    assert(held>1000000);
    await until(async()=> await active()<1000000);
    console.log('stalled client released',held,elapsed());
    assert(elapsed()>=59 && elapsed()<70);
    hold.destroy();
  };
  await Promise.all([stalled(),pace(false),pace(true)]);
  await until(async()=> (await status()).answer_bytes===0 && (await status(via)).answer_bytes===0);
}

async function failover() {
  await until(async()=> { const f=await status(1); return !f.votes_in_ms && f.applied >= (await status()).commit; });
  const client=await open(1);
  const q=client.connection.query("SELECT id FROM s.t WHERE id=1 OR SLEEP(0.2)=0 ORDER BY id");
  const rows=[];
  const first=new Promise((yes,no)=>{q.once('result',yes);q.once('error',no);});
  const done=new Promise(yes=>{
    q.on('result',r=>rows.push(r.id));
    q.once('end',()=>yes('EOF'));
    q.once('error',e=>yes(e.message));
    client.connection.stream.once('close',()=>yes('disconnect'));
  });
  assert.equal((await first).id,1);
  live[0].kill('SIGSTOP');
  try {
    await until(async()=> (await status(1)).role==='peacekeeper');
    const next=await open(1);
    await next.query('INSERT INTO s.t(id,b) VALUES(88,88)');
    assert.equal((await next.query('SELECT b FROM s.t WHERE id=88'))[0][0].b,88);
  } finally {
    live[0].kill('SIGCONT');
  }
  const result=await Promise.race([done,wait(9000).then(()=> 'timeout')]);
  assert(!['EOF','timeout'].includes(result),result);
  assert.deepEqual(rows,[1]);
  console.log('replacement confirmed a write, old stream failed without replay', result);
}
async function ordered(a,b) {
  await a.query("CREATE TABLE s.u(id INT PRIMARY KEY,u INT,UNIQUE(u)); INSERT INTO s.u VALUES(1,10),(2,20),(3,30)");
  await a.query("SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ; BEGIN; SELECT COUNT(*) FROM s.u");
  await b.query('UPDATE s.u SET u=11 WHERE id=1');
  await a.query('UPDATE s.u SET u=10 WHERE id=2');
  const results=[];
  const [hinted]=await a.query("SELECT id FROM s.u IGNORE INDEX (u) WHERE u=10 ORDER BY id");
  assert.deepEqual(hinted.map(r=>r.id),[1,2]);
  for (const suffix of ['ORDER BY id', 'ORDER BY id DESC', 'ORDER BY id LIMIT 1']) {
    const [rows]=await a.query('SELECT id FROM s.u WHERE u=10 '+suffix);
    results.push(rows.map(r=>r.id));
  }
  await a.query('COMMIT');
  await a.query("CREATE TABLE s.p(id INT PRIMARY KEY,b VARCHAR(9),KEY k(b(2))); INSERT INTO s.p VALUES(1,'ab'),(2,CONVERT(x'61E2808D62' USING utf8mb4)),(3,'x'),(4,'y'),(5,'z')");
  // Changing access paths for a prefix key can change the set of
  // matches. Compare against the buffered sort on the ordinary path.
  const [plain]=await a.query("SELECT id FROM s.p WHERE b='ab' ORDER BY id");
  const [sorted]=await a.query("SELECT id FROM s.p WHERE b='ab' ORDER BY id+0");
  console.log('ordered snapshot and prefix',results,plain,sorted);
  assert.deepEqual(results,[[1,2],[2,1],[1]]);
  assert.deepEqual(plain,sorted);
}

async function main(){
  start(0);
  if(other) { start(2); await wait(700); start(1); }
  await until(async()=> (await status().catch(()=>({}))).role==='peacekeeper');
  const c=await open();
  await c.query('CREATE DATABASE s; CREATE TABLE s.t(id INT PRIMARY KEY,a INT,b INT,v BLOB,d DECIMAL(6,2),pad MEDIUMTEXT,KEY ab(a,b))');
  for(let i=1;i<=32;i++) await c.query("INSERT INTO s.t VALUES(?,1,?,IF(?%2=1,NULL,X'00FF'),2.50,REPEAT('q',1000000))",[i,i,i]);
  await check(c,0);
  const via=other?1:0;
  if(other) await until(async()=>{const s=await status(1).catch(()=>null);return s&& s.applied >= (await status()).commit;});
  if(other) await check(await open(1),1);
  if(process.argv.includes('--timers')) return timers(via);
  const a=await open(via), b=await open(via);
  await a.query('SET TRANSACTION ISOLATION LEVEL SERIALIZABLE; START TRANSACTION; UPDATE s.t SET b=60 WHERE id=1');
  assert.equal((await a.query('SELECT b FROM s.t WHERE id=1'))[0][0].b,60);
  await a.query('SELECT b FROM s.t WHERE id=2');
  await b.query('UPDATE s.t SET b=40 WHERE id=2');
  await assert.rejects(a.query('COMMIT'));
  console.log('own changes, concurrent serializable conflict');
  // The value read decides a later write. If that read becomes stale, the
  // dependent write must not commit even though it changes a different row.
  const priorB=(await b.query('SELECT b FROM s.t WHERE id=1'))[0][0].b;
  await a.query('SET TRANSACTION ISOLATION LEVEL SERIALIZABLE; START TRANSACTION');
  const seen=(await a.query('SELECT b FROM s.t WHERE id=2'))[0][0].b;
  await b.query('UPDATE s.t SET b=b+1 WHERE id=2');
  await a.query('UPDATE s.t SET b=? WHERE id=1',[seen+1]);
  await assert.rejects(a.query('COMMIT'),e=>e.errno===1213);
  assert.equal((await b.query('SELECT b FROM s.t WHERE id=1'))[0][0].b,priorB);
  await b.query('UPDATE s.t SET b=? WHERE id=2',[seen]);
  console.log('dependent serializable write refused at COMMIT');
  if(process.argv.includes('--serializable-only')) return;
  await late(a);
  if(mixed) return;
  await ordered(a,b);
  const admin=via ? await open(via) : c;
  await interruption(admin,a);
  const rss=()=>live.map(p=>Number(fs.readFileSync('/proc/'+p.pid+'/status','utf8').match(/VmRSS:\s+(\d+)/)[1]));
  const before=await status(), initial=rss();
  const reads=[paused(a),paused(b)];
  assert.deepEqual(await Promise.all(reads.map(x=>x.first)),[1,1]);
  // Reading a table from a cold store can leave no buffer outstanding
  // between two rows. Wait until both writers actually face backpressure.
  let samples=0, held;
  await until(async()=>{
    held=await status();
    if (held.answer_bytes>0) samples++; else samples=0;
    return samples>=3;
  });
  await wait(500);
  assert((await status()).answer_bytes>0,'a brief pause must not end both streams');
  console.log('RSS KiB before and during pause',initial,rss());
  console.log('held',held.answer_bytes,'streamed',held.select_streams,'retained',held.retained_files,held.retained_bytes);
  assert(held.select_streams >= before.select_streams+2 && held.answer_bytes>0 && held.answer_bytes<=256*1024*1024);
  assert.equal((await c.query('SELECT b FROM s.t WHERE id=2'))[0][0].b,40);
  const closed=new Promise(resolve=>a.connection.stream.once('close',resolve));
  await admin.query('KILL CONNECTION '+a.threadId);
  reads[0].rows.resume();
  a.connection.resume();
  await Promise.race([closed,wait(5000)]);
  assert(a.connection.stream.destroyed);
  assert(!reads[0].rows.readableEnded);
  b.connection.stream.destroy();
  await until(async()=> { const s=await status(); return s.answer_bytes===0 && s.retained_files===0 && s.retained_bytes===0; });
  console.log('concurrent slow clients, short read, KILL CONNECTION, disconnect, charges returned');
  const extra=await open(via);
  const resume=paused(extra);
  assert.equal(await resume.first,1);
  await wait(500);
  let n=1;
  resume.rows.on('data',r=>{
    assert.equal(r.id,++n);
    assert.equal(r.pad.length,1000000);
  });
  resume.rows.resume();
  assert.equal(await resume.end,'EOF');
  assert.equal(n,32);
  console.log('resumed after socket backpressure, each row delivered once');
  // One row that cannot fit the packet and conversion buffers. The next
  // result must still start at its own packet sequence on a clean link.
  const wide='SELECT '+Array(55).fill('pad').join(',')+' FROM s.t WHERE id=1';
  await assert.rejects(extra.query(wide),e=>e.errno===1105 && /answer budget/.test(e.message));
  assert.equal((await extra.query('SELECT id FROM s.t WHERE id=1'))[0][0].id,1);
  console.log('oversized row refused, subsequent query succeeded');
  await policy(c, via);
  if(via) await failover();
}
main().catch(e=>{console.error(e); for(const i of nodes) console.error(fs.readFileSync(path.join(root,i+".log"),"utf8").slice(-800));process.exitCode=1;}).finally(async()=>{
  for (const c of connections) c.destroy();
  for (const p of live) if(p&&p.exitCode===null) p.kill('SIGTERM');
  for (const p of live) if(p&&p.exitCode===null&&p.signalCode===null) await new Promise(r=>p.once('exit',r));
  fs.rmSync(root,{recursive:true,force:true});
});
