const COLS = 'id INT PRIMARY KEY, ts TIMESTAMP NULL, d DATE, d3 DATETIME(3), tm TIME, s VARCHAR(20), m DECIMAL(9,2), i INT, y YEAR, e VARCHAR(9), f DOUBLE, big DOUBLE, j JSON';
const NAMES = 'id,ts,d,d3,tm,s,m,i,y,e,f,big,j';
const ROWS = [
  `(1,'2024-01-01 10:11:12','2024-01-01','2024-01-01 10:11:12.6','00:05:00','2x',9.5,7,2024,'',2.5,1234567890123456.25,'{"a": [1]}')`,
  `(2,'2024-05-13','2024-01-02','2024-01-01','10:00:00','2024-01-02',0,0,1999,'12',1,5,'[1]')`,
  `(3,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL)`,
  `(4,'2024-02-29','2023-05-06','2024-01-01 10:00:00','-01:00:00','abc',-3.25,20240101,2000,'x',0,0,'5')`,
  `(5,NULL,'0000-00-00','2024-05-13','838:59:59','',0,-5,0,'',0,0,'5')`, // (strict: refused by all)
  `(6,'2001-03-02','2024-05-00',NULL,'00:00:05','2024-05-00',5,5,2024,'',0,0,'5')`, // (strict: refused by all)
  `(7,'2024-03-01','2024-02-29','2001-03-02 10:00','00:00:00','x',1,1,2024,'',0,0,'5')`,
];
const fs=require('fs'), name=process.argv[2], db=name.slice(0,2), pg=db==='pg', port={pg:19432,ma:19307,my:19306,ti:19400,na:19403}[db],host='127.0.0.1';
const list=fs.readFileSync('not-worse.txt','utf8').trimEnd().split('\n'),output=[];
const strict='ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION';
async function main(){
const c=pg?new(require('pg').Client)({host,port,user:'postgres',database:'postgres'}):await require('mysql2/promise').createConnection({host,port,user:'root',rowsAsArray:true,dateStrings:true,supportBigNumbers:true,bigNumberStrings:true});
if(pg)await c.connect();
const q=async sql=>pg?(await c.query({text:sql,rowMode:'array'})).rows:(await c.query(sql))[0];
let cols=COLS,rows=ROWS;
if(pg){
cols=COLS.replace('DATETIME','TIMESTAMP').replace('tm TIME','tm INTERVAL').replace('YEAR','SMALLINT').replaceAll('DOUBLE','DOUBLE PRECISION');
rows=rows.map(r=>r.replace("'0000-00-00'",'NULL').replace("'2024-05-00',NULL",'NULL,NULL'));
await q('CREATE TEMP TABLE p ('+cols+')');
}else{
await q('CREATE DATABASE review_'+name+'_'+process.pid); await q('USE review_'+name+'_'+process.pid);
await q("SET sql_mode=''");await q('CREATE TABLE p ('+cols+')');
}
await q('INSERT INTO p VALUES '+rows.join(','));
if(!pg)await q(name.endsWith('strict')?"SET sql_mode='"+strict+"'":'SET sql_mode=DEFAULT');
const info=await q(pg?'select version()':'select version(),@@sql_mode'),base=await q('SELECT * FROM p ORDER BY id');
if(base.length!==7)throw Error('fixture');
console.log(info);fs.writeFileSync(name+'.info',JSON.stringify({info,base},null,2));
const full='1234567',check=async()=>{if(JSON.stringify(await q('SELECT * FROM p ORDER BY id'))!==JSON.stringify(base))throw Error('fixture changed')};
for(let i=0;i<list.length;i++){
await q('BEGIN');let err='',msg='',r;
try{r=await q('DELETE FROM p WHERE '+list[i]+(pg?' RETURNING id':''))}catch(e){if(pg?!/^(22|42|0A|21)/.test(e.code):(!e.errno||e.fatal||[1205,1213,1053,1146,3024,1105].includes(e.errno))) {console.log(i,e.message);if(e.errno!==1105)throw e}
err=String(pg?e.code:e.errno);msg=e.message}
let del='';
if(pg){if(!err)del=r.map(x=>x[0]).sort().join('')}
else{let left=await q('SELECT * FROM p ORDER BY id');if(left.some(x=>JSON.stringify(x)!==JSON.stringify(base[x[0]-1])))throw Error('mutated survivors');del=base.filter(x=>!left.some(y=>x[0]===y[0])).map(x=>x[0]).join('');if(err&&del)throw Error('error changed rows');if(!err&&r.affectedRows!=del.length)throw Error('count mismatch')}
await q('ROLLBACK');output.push([err,del,msg]);
if(i%2000===0){await check();console.log(i,new Date())}
}
await check();fs.writeFileSync(name+'.json',JSON.stringify(output));console.log('done',output.length);await c.end()
}
main().catch(e=>{console.error(e);process.exit(1)})
