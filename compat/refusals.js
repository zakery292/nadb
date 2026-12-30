// Constants a date or time column cannot take, in UPDATE and DELETE, on nadb and on MySQL 9.7.4: whichever rows
// change, and whether the write is refused (crates/nadb-sql/src/valid.rs).
//   node compat/refusals.js NADB_PORT MYSQL_PORT
// Ends with 1 if nadb changes a row of a statement MySQL refuses, under STRICT. The other differences are counted.
'use strict';
const mysql = require('mysql2/promise');
const { schema } = require('./lib/gate-db');
const V={date:["'2024-05-06'","'24-5-6'","'2024/05/06'","'2024-05-06 9:30'","'2024-05-06T09:30:00+01:00'","'2024-05-06 09:30:00.1234567'","'2024-05-06 09:61'","'2024-05'","'2024-00-00'","'2024-05-00'","'2024-02-30'","'1969-01-01'","'0000-00-00 00:00:00'","'20240506093000'","'240506'","'20240506x'","'2024-05-06 x'","'09:30'","'9'","0","5","101","20240506","20240506093000","20240506.5","20240230","20240500","19690101","93000","99991231","NULL"],
time:["'9:30'","'09:30:00.1234567'","'838:59:59'","'839:00:00'","'-9:30'","'1 09:30'","'9'","'93000.5'","'2024-05-06 9:30'","'24-5-6'","'20240506x'","'240506'","'x9:30'","0","5","93000","93000.5","939999","8385960","-93000","20240506","20240506093000","NULL"]};
const cols={d:'date',dt:'date',dt3:'date',ts:'date',tm:'time',tm3:'time'},ops=['=','<>','<','>=','<=>'];
const W=[x=>x,x=>`id=1 AND ${x}`,x=>`id=4 AND ${x}`,x=>`id=99 AND ${x}`,x=>`${x} OR id=1`,x=>`NOT (${x})`,x=>`n=0 AND ${x}`];
const C=[];for(const [c,f] of Object.entries(cols)){const P=[];for(const v of V[f]){for(const o of ops)P.push(`${c} ${o} ${v}`);P.push(`${v} > ${c}`,`${c} IN (${v})`);}
 V[f].forEach((v,i)=>V[f].forEach((w,j)=>{if(i!==j&&(i*7+j*3)%5<2)for(const n of ['','NOT '])P.push(`${c} ${n}BETWEEN ${v} AND ${w}`,`${c} ${n}IN (${v}, ${w})`);if(i<j&&(i+j)%11===0)P.push(`${c} IN (${v}, ${w}, '2024-05-07')`);}));
 P.forEach((p,i)=>{C.push(W[0](p));C.push(W[1+i%6](p));});}
const rows=[[1,'2024-05-06','2024-05-06 09:30:00','2024-05-06 09:30:00.250','2024-05-06 09:30:00','09:30:00','09:30:00.250',0,'2024-05-06','09:30:00'],[2,'2024-05-07','2024-05-06 00:00:00','2024-05-06','2024-05-06','10:00:00','10:00:00',1,'2023-01-02','00:00:00'],[3,'2023-01-02','2023-01-02 10:00:00','2023-01-02 10:00:00','2023-01-02 10:00:00','-01:00:00','00:00:05',5,null,'23:00:00'],[4,null,null,null,null,null,null,null,null,null],[5,'2030-12-31','2030-12-31 23:59:59','2030-12-31 23:59:59.999','2030-12-31 23:59:59','23:59:59','23:59:59.999',9,'2030-12-31','-01:00:00']];
const modes={strict:'STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO',strictonly:'STRICT_TRANS_TABLES',loose:''};

async function part(port, reference, k, parts) {
  const c = await mysql.createConnection({ host: '127.0.0.1', port: +port, user: 'root', timezone: 'Z' });
  const q = async (...a) => (await c.query(...a))[0];
  const version = (await q('SELECT VERSION() v'))[0].v;
  if (reference ? version !== '9.7.4' : !/nadb/i.test(version)) throw Error('unexpected version ' + version);
  const db = schema('refusals') + '_' + k, out = [];
  await q("SET time_zone='+00:00'");
  try {
    await q('CREATE DATABASE ' + db);
    await q('USE ' + db);
    await q('CREATE TABLE t (id INT PRIMARY KEY,d DATE,dt DATETIME,dt3 DATETIME(3),ts TIMESTAMP NULL,tm TIME,tm3 TIME(3),n INT,k DATE,ck TIME,mark INT DEFAULT 0)');
    await q('INSERT INTO t (id,d,dt,dt3,ts,tm,tm3,n,k,ck) VALUES ?', [rows]);
    for (const [mode, m] of Object.entries(modes)) {
      await q('SET sql_mode=?', [m]);
      for (let i = k; i < C.length; i += parts) {
        const verb = (i / parts | 0) % 2 ? 'UPDATE t SET mark=1' : 'DELETE FROM t';
        let error = 0;
        await q('BEGIN');
        try { await q(`${verb} WHERE ${C[i]}`); } catch (e) { if (e.fatal) throw e; error = e.errno; }
        const left = (await q('SELECT id FROM t WHERE mark=0 ORDER BY id')).map(r => r.id).join('');
        await q('ROLLBACK');
        out.push({ mode, sql: `${verb} WHERE ${C[i]}`, error, left });
      }
    }
  } finally { await q('DROP DATABASE IF EXISTS ' + db); await c.end(); }
  return out;
}
(async () => {
  const [nadb, ref] = process.argv.slice(2), parts = 4;
  const all = (p, r) => Promise.all([...Array(parts).keys()].map(k => part(p, r, k, parts))).then(x => x.flat());
  const [a, b] = await Promise.all([all(nadb, false), all(ref, true)]);
  if (!a.length || a.length !== b.length) throw Error('incomplete');
  const total = {}, bad = [];
  b.forEach((my, i) => {
    const extra = [...my.left].some(r => !a[i].left.includes(r)), few = [...a[i].left].some(r => !my.left.includes(r));
    const what = extra ? my.error ? 'changes rows, MySQL refuses' : 'changes too many rows' : a[i].error && !my.error ? 'refuses, MySQL runs' : few ? 'changes too few rows' : !a[i].error !== !my.error ? 'other, rows the same' : 'same';
    (total[my.mode] ??= {})[what] = (total[my.mode][what] || 0) + 1;
    if (my.mode !== 'loose' && extra && my.error) bad.push(`[${my.mode}] ${my.sql}`);
  });
  console.log(total);
  if (bad.length) console.log(`WORSE THAN A REFUSAL: ${bad.length}\n` + bad.slice(0, 40).join('\n'));
  process.exitCode = bad.length ? 1 : 0;
})().catch(e => { console.error(e); process.exit(2); });
