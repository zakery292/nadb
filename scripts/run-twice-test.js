// scripts/run-twice-test.js PORT_A PORT_B SECONDS   (U, PW: user and password; PLANT=1 writes one twice: must end BAD)
// Two data nodes of one running cluster, by their MySQL ports; or one MySQL server, its port given twice. DROPS the database nadb_tw.
// 1205 and 1213 say that nothing was kept, so the counts must be exact.
// Prepared writes on both nodes while tables change all the time: is any write kept twice, or lost?
const mysql=require('../compat/node_modules/mysql2/promise');const [p0,p1,secs]=process.argv.slice(2).map(Number);
const con=p=>mysql.createConnection({host:'127.0.0.1',port:p,user:process.env.U||'root',password:process.env.PW||''});
(async()=>{const a=await con(p0);await a.query('DROP DATABASE IF EXISTS nadb_tw');await a.query('CREATE DATABASE nadb_tw');await a.query('USE nadb_tw');
 await a.query('CREATE TABLE c(id INT PRIMARY KEY,v INT,hit INT)');await a.query('CREATE TABLE l(id INT AUTO_INCREMENT PRIMARY KEY,who INT,n INT,UNIQUE(who,n))');await a.query('CREATE TABLE other(id INT)');
 for(let i=0;i<8;i++)await a.query(`INSERT INTO c VALUES(${i},${i},0)`);
 let stop=false;const ok=Array(8).fill(0),unk=Array(8).fill(0),ins=Array(8).fill(0),errs={};let ddl=0,wrong=0,refused=0;const say=e=>{errs[e.errno||e.code]=(errs[e.errno||e.code]||0)+1};
 const w=ok.map(async(_,i)=>{const c=await con(i%2?p1:p0);await c.query('USE nadb_tw');let n=0,u,s;const prep=async()=>{u=await c.prepare('UPDATE c SET hit=hit+1 WHERE v=? AND id=?');s=await c.prepare('INSERT INTO l(who,n) VALUES(?,?)')};await prep();
  while(!stop){const tx=n%3===0;let du=0,di=0;try{if(tx)await c.query('BEGIN');const [r]=await u.execute([i,i]);if(r.affectedRows!==1)wrong++;if(tx)du=r.affectedRows;else ok[i]+=r.affectedRows;if(process.env.PLANT&&i===3&&n===20)await u.execute([i,i]);const [q]=await s.execute([i,n]);if(q.affectedRows!==1)wrong++;if(tx)di=1;else ins[i]++;if(tx){await c.query('COMMIT');ok[i]+=du;ins[i]+=di}}
   catch(e){say(e);if(e.errno!==1205&&e.errno!==1213)unk[i]++;refused++;try{await c.query('ROLLBACK')}catch{}}
   n++;if(n%50===0){await u.close();await s.close();try{await prep()}catch(e){say(e);await new Promise(r=>setTimeout(r,200));await prep()}}}await c.end()});
 const d=[p0,p1].map(async(p,k)=>{const c=await con(p);await c.query('USE nadb_tw');for(let i=0;!stop;i++){for(const q of k?['ALTER TABLE other ADD COLUMN x INT','ALTER TABLE other DROP COLUMN x','CREATE VIEW vw AS SELECT * FROM c','DROP VIEW vw']:['ALTER TABLE c ADD COLUMN y'+i+' INT','ALTER TABLE c DROP COLUMN y'+i,'ALTER TABLE l ADD COLUMN z INT','ALTER TABLE l DROP COLUMN z']){try{await c.query(q);ddl++}catch(e){say(e)}}}await c.end()});
 await new Promise(r=>setTimeout(r,secs*1000));stop=true;await Promise.all([...w,...d]);
 const [h]=await a.query('SELECT id,hit FROM c ORDER BY id'),[l]=await a.query('SELECT who,COUNT(*) k FROM l GROUP BY who ORDER BY who');let bad=0,surplus=0;
 h.forEach((x,i)=>{surplus+=x.hit-ok[i];const lo=ok[i],hi=ok[i]+unk[i];if(x.hit<lo||x.hit>hi){bad++;console.log('BAD counter',i,'confirmed',lo,'failed',unk[i],'found',x.hit)}});l.forEach(x=>{const i=x.who;if(x.k<ins[i]||x.k>ins[i]+unk[i]){bad++;console.log('BAD rows',i,ins[i],unk[i],x.k)}});
 console.log(bad||wrong?'BAD':'ok',JSON.stringify({confirmed:ok.reduce((x,y)=>x+y),refused,unclear:unk.reduce((x,y)=>x+y),errs,ddl,wrongAffected:wrong,bad,foundMoreThanConfirmed:surplus,rowsMoreThanConfirmed:l.reduce((a,x)=>a+x.k-ins[x.who],0)}));await a.query('DROP DATABASE nadb_tw');await a.end();process.exit(bad||wrong?1:0)})().catch(e=>{console.error(e);process.exit(2)});
