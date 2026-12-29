// node scripts/result-reserve-test.js BINARY LOOPBACK FIRST_PORT [seconds=60] [--baseline]
// Two data nodes and a witness. Fill the buffered result pool with a sort
// whose last row sleeps. No server test hooks. Requires compat/node_modules.
const assert = require('node:assert/strict');
const {spawn} = require('node:child_process');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path'), net = require('node:net');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, host, port, seconds='60'] = process.argv.slice(2);
assert(net.isIPv4(host) && host.split('.')[0]==='127');
const base=+port, duration=+seconds*1000, baseline=process.argv.includes('--baseline');
const root=fs.mkdtempSync(path.join(os.tmpdir(),'nadb-result-'));
const env={PATH:process.env.PATH,NADB_CLUSTER:[0,1,2].map(i=>i+'='+(i===2?'W':'D')+'@'+host+':'+(base+i)+':'+(base+3+i)).join(',')};
const servers=[], clients=[];
const wait=ms=>new Promise(r=>setTimeout(r,ms));
function status(i) {
  return new Promise((yes,no)=>{
    const s=net.connect(base+3+i,host,()=>s.write('STATUS\n'));
    let text='';
    s.setTimeout(3000,()=>s.destroy(Error('STATUS timeout')));
    s.on('error',no);
    s.on('data',buf=>{
      text+=buf;
      if(text.includes('\n')) {s.destroy();yes(JSON.parse(text));}
    });
  });
}
async function until(check) {
  for(let i=0;i<200;i++) {
    const value=await check();
    if(value) return value;
    await wait(50);
  }
  throw Error('condition not met');
}
async function connect(i) {
  const c=await mysql.createConnection({host,port:base+6+i,user:'root',multipleStatements:true});
  clients.push(c);
  return c;
}
const p99=samples=>samples.sort((a,b)=>a-b)[Math.ceil(samples.length*.99)-1];
async function measure(clients,ms,tag) {
  const end=performance.now()+ms;
  const result={};
  await Promise.all(clients.map(async(c,i)=>{
    const samples=[], commits=[], via=i%2;
    while(performance.now()<end) {
      if(i<2) {
        const t=performance.now();
        const [[r]]=await c.query('SELECT pad FROM d.t WHERE id=1'+(samples.length%2?' ORDER BY id+0':''));
        samples.push(performance.now()-t);
        assert.equal(r.pad.length,4096);
      } else {
        await c.beginTransaction();
        let t=performance.now();
        await c.query('UPDATE d.t SET n=n+1 WHERE id='+(via+2));
        samples.push(performance.now()-t);
        t=performance.now();
        await c.commit();
        commits.push(performance.now()-t);
      }
      await wait(3);
    }
    assert(samples.length>0);
    const key=(i<2?'read':'write')+via;
    result[key]=p99(samples);
    if(commits.length) result['commit'+via]=p99(commits);
    console.log(tag,key,samples.length,'p99 ms',result[key],'commit',result['commit'+via]);
  }));
  return result;
}
async function refused(c,sql,report=true) {
  let rows=0;
  const e=await new Promise((yes,no)=>{
    const q=c.connection.query(sql);
    q.on('result',()=>rows++);
    q.once('error',yes);
    q.once('end',()=>no(Error('unexpected EOF')));
  });
  if(report) console.log('refused',rows,e.errno,e.message);
  assert.equal(rows,0);
  assert.equal(e.errno,1105);
  assert.match(e.message,/waited 0 ms/);
}
async function run() {
  for(const i of [0,1,2]) {
    const log=fs.openSync(path.join(root,i+'.log'),'a');
    servers.push(spawn(bin,['serve','--new-cluster','--id',String(i),'--dir',path.join(root,String(i)),
      ...(i===2?[]:['--mysql',host+':'+(base+6+i)])],{env,stdio:['ignore','ignore',log]}));
    fs.closeSync(log);
  }
  const leader=await until(async()=>{
    for(const i of [0,1]) if((await status(i).catch(()=>({}))).role==='peacekeeper') return {i};
  });
  const pk=leader.i;
  const admin=await connect(pk), holder=await connect(pk);
  await admin.query('CREATE DATABASE d; CREATE TABLE d.t(id INT PRIMARY KEY, pad TEXT,n INT); INSERT INTO d.t VALUES '+
    Array.from({length:513},(_,j)=>"("+(j+1)+",REPEAT('x',4096),0)").join(','));
  const work=await Promise.all([0,1,0,1].map(connect));
  const used=async()=> (await status(pk)).memory.statements;
  const hold=async(rows,width)=>{
    // Use a non-index order, keeping the projected rows until the sleep.
    const q=holder.query("SELECT REPEAT('x',"+width+"), IF(id="+(rows+1)+",SLEEP(180),0) FROM d.t WHERE id<="+(rows+1)+" ORDER BY id+0");
    const done=q.then(()=>null,e=>e);
    await until(async()=>await used()>=rows*width);
    return async()=>{
      await admin.query('KILL QUERY '+holder.threadId);
      await done;
      await until(async()=>await used()===0);
    };
  };
  const probe=await hold(1,4096);
  const extra=(await used())-4096;
  await probe();
  console.log('leader',pk,'overhead per row',extra);
  await measure(work,1000,'warm');
  const idle=await measure(work,duration,'idle');
  const target=(baseline?256:252)*1024*1024;
  const finish=await hold(512,target/512-extra);
  assert.equal(await used(),target);
  console.log('held',target);
  for(const c of work.slice(0,2)) {
    // Require a buffered lookup too, independently of streaming slots.
    const [[r]]=await c.query('SELECT pad FROM d.t WHERE id=1 ORDER BY id+0');
    assert.equal(r.pad.length,4096);
  }
  const full=await measure(work,duration,'full');
  assert.equal(await used(),target);
  for(const c of work.slice(0,2)) await refused(c,'SELECT pad FROM d.t ORDER BY id+0');
  // 513 rows at 4096 bytes each. Avoid the streaming plan so these
  // queries all have to ask the shared result pool for space.
  const medium=[];
  for(let j=0;j<20;j++) medium.push(...await Promise.all(Array.from({length:10},(_,i)=>connect(i%2))));
  await Promise.all([
    ...medium.map(c=>refused(c,'SELECT pad FROM d.t ORDER BY id+0',false)),
    ...work.slice(0,2).map(async c=>{
      const [[r]]=await c.query('SELECT pad FROM d.t WHERE id=1 ORDER BY id+0');
      assert.equal(r.pad.length,4096);
    }),
  ]);
  assert.equal(await used(),target);
  console.log('200 concurrent results refused before row one, both points answered');
  for(const c of medium) c.destroy();
  // The second row does not fit beside the first. After sorting, keep
  // just the second, whether it is larger or smaller than the first.
  const best=n=>"SELECT REPEAT('z',IF(id=1,12000,"+n+")) AS v FROM d.t WHERE id<=2 ORDER BY IF(id=1,2,1) LIMIT 1";
  for(const n of [8000,15000]) {
    const [[r]]=await admin.query(best(n));
    assert.equal(r.v.length,n);
    assert.equal(await used(),target);
  }
  await refused(admin,best(18000));
  assert.equal(await used(),target);
  const [a,b]=work;
  await a.beginTransaction();
  await a.query('UPDATE d.t SET n=33 WHERE id=4');
  await refused(a,'SELECT pad FROM d.t WHERE id>=20 ORDER BY id+0 FOR UPDATE');
  await b.beginTransaction();
  await b.query('SELECT id FROM d.t WHERE id=20 FOR UPDATE NOWAIT');
  await assert.rejects(b.query('SELECT id FROM d.t WHERE id=4 FOR UPDATE NOWAIT'),e=>e.errno===3572);
  await b.rollback();
  await a.commit();
  assert.equal((await b.query('SELECT n FROM d.t WHERE id=4'))[0][0].n,33);
  await finish();
  console.log('previous lock held, refused statement released, prior write committed');
  for(const k in idle) assert(full[k]<=idle[k]*3,k+' p99 over three times idle');
}
run().catch(e=>{console.error(e.message,e.stack);process.exitCode=1;}).finally(async()=>{
  for(const c of clients)c.destroy();
  for(const p of servers)if(p.exitCode===null)p.kill('SIGTERM');
  for(const p of servers)if(p.exitCode===null&&p.signalCode===null)await new Promise(r=>p.once('exit',r));
  fs.rmSync(root,{recursive:true,force:true});
});
