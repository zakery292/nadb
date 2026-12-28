// After a confirmed change of rights or row policies, the next statement of
// another connection must follow it, while others prepare statements all the
// time (they had the old rights published as the new ones, until the next
// change: about 2 in 100 changes).
//   NADB_USER=.. NADB_PWD=.. node compat/rights.js PORT [SECONDS] [CLIENTS]
const m=require('mysql2/promise');const [port, secs = 20, n = 2] = process.argv.slice(2);
(async()=>{const A={host:'127.0.0.1',port:+port,user:process.env.NADB_USER||'root',password:process.env.NADB_PWD||''};const r=await m.createConnection(A);await r.query('CREATE DATABASE IF NOT EXISTS w_rl');
const out={};const add=(k)=>out[k]=(out[k]||0)+1;const end=Date.now()+secs*1000;
// others, whose statements need the table definitions at once
let stop=false;const busy=(await Promise.all([...Array(12)].map(()=>m.createConnection(A)))).map(async(c,i)=>{let k=0;await c.query(`CREATE TABLE IF NOT EXISTS w_rl.b${i} (id INT PRIMARY KEY, v INT)`);while(!stop){k++;try{await c.execute(`SELECT id FROM w_rl.b${i} WHERE id = ? AND ${k} = ${k}`,[k]);c.unprepare(`SELECT id FROM w_rl.b${i} WHERE id = ? AND ${k} = ${k}`)}catch(e){add('busy '+e.errno)}}});
await Promise.all([...Array(+n)].map(async(_,i)=>{const T='w_rl.t'+i,u='w_rl'+i;const a=await m.createConnection(A);
await a.query(`DROP TABLE IF EXISTS ${T}`);await a.query(`CREATE TABLE ${T} (id INT PRIMARY KEY, owner VARCHAR(9))`);await a.query(`INSERT INTO ${T} VALUES (1,'ann'),(2,'bob')`);
await a.query(`DROP USER IF EXISTS ${u}`);await a.query(`CREATE USER ${u} IDENTIFIED BY 'p'`);await a.query(`GRANT SELECT ON w_rl.* TO ${u}`);
const p=await m.createConnection({...A,user:u,password:'p'});const see=async()=>{try{return JSON.stringify((await p.query(`SELECT id FROM ${T} ORDER BY id`))[0].map(x=>x.id))}catch(e){return String(e.errno)}};
const step=async(name,q,want,tx)=>{await a.query(q);const g=await see();add(name+(tx?' in tx':'')+(g===want?' ok':' WRONG '+g))};
for(let k=0;Date.now()<end;k++){const tx=k%2;if(tx){await p.query('SET TRANSACTION ISOLATION LEVEL READ COMMITTED');await p.query('BEGIN');await see()}
await step('enable',`ALTER TABLE ${T} ENABLE ROW SECURITY`,'[]',tx);await step('policy',`CREATE POLICY own ON ${T} USING (owner = 'ann')`,'[1]',tx);
await step('revoke',`REVOKE SELECT ON w_rl.* FROM ${u}`,'1142',tx);await step('grant',`GRANT SELECT ON w_rl.* TO ${u}`,'[1]',tx);
await step('drop policy',`DROP POLICY own ON ${T}`,'[]',tx);await step('disable',`ALTER TABLE ${T} DISABLE ROW SECURITY`,'[1,2]',tx);if(tx)await p.query('ROLLBACK')}}));
stop=true;await Promise.all(busy);console.log(JSON.stringify(out,null,1));process.exit(Object.keys(out).some((k)=>/WRONG|busy/.test(k))||!out['revoke ok']?1:0)})().catch(e=>{console.log(e);process.exit(1)});
