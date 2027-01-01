// Large values under a memory limit. Use a disposable, empty single data node
// with a memory limit of 1 GiB or less and no swap, and NODE_PATH set to
// compat/node_modules. Give the loopback host and SQL port.
//   node scripts/large-values-test.js HOST PORT [SECONDS=900] [CLIENTS=8] [MIB=8]
// Each client writes a row of 1 to MIB MiB every 2 seconds and reads it back.
// Two others write and read small rows meanwhile. A killed node, an error or
// another value than was written fails. Needs about 20 GB of disk for 900 s:
// old versions of the rows stay for a while.
const mysql = require('mysql2/promise');
const net = require('node:net');
const { randomBytes } = require('node:crypto');
const assert = require('node:assert/strict');
const [host, port, seconds = '900', clients = '8', mib = '8'] = process.argv.slice(2);
assert(net.isIPv4(host) && host.split('.')[0] === '127');
const config = {host, port: +port, user: 'root', maxAllowedPacket: 1 << 29};
const wait = ms => new Promise(done => setTimeout(done, ms));
const large = [], small = [];
let until;

async function writer(i) {
  const c = await mysql.createConnection(config);
  for (let j = 0; Date.now() < until; ++j) {
    const began = Date.now(), id = i * 32 + j % 32;
    const v = randomBytes(((i + j) % +mib + 1) * 786432).toString('base64');
    await c.query('REPLACE INTO large.t VALUES (?,?)', [id, v]);
    const [[row]] = await c.query('SELECT v FROM large.t WHERE id=?', [id]);
    assert(row.v === v, `row ${id} came back with another value`);
    large.push(Date.now() - began);
    await wait(Math.max(0, 2000 - (Date.now() - began)));
  }
  await c.end();
}

async function little(k) {
  const c = await mysql.createConnection(config);
  for (let j = 0; Date.now() < until; ++j) {
    const began = performance.now(), id = k * 1000 + j % 1000;
    if (j % 2) await c.query('REPLACE INTO large.s VALUES (?,?)', [id, 'x'.repeat(80)]);
    else await c.query('SELECT v FROM large.s WHERE id=?', [id]);
    small.push(performance.now() - began);
    await wait(20);
  }
  await c.end();
}

const at = (all, p) => +all.sort((a, b) => a - b)[Math.floor((all.length - 1) * p)].toFixed(1);
const figures = all => ({n: all.length, p50: at(all, .5), p99: at(all, .99), max: at(all, 1)});

(async () => {
  const c = await mysql.createConnection(config);
  await c.query('CREATE DATABASE large');
  await c.query('CREATE TABLE large.t (id INT PRIMARY KEY, v LONGTEXT)');
  await c.query('CREATE TABLE large.s (id INT PRIMARY KEY, v VARCHAR(100))');
  await c.end();
  until = Date.now() + +seconds * 1000;
  await Promise.all([...Array.from({length: +clients}, (_, i) => writer(i)), little(0), little(1)]);
  console.log(JSON.stringify({large_ms: figures(large), small_ms: figures(small)}));
})().catch(e => { console.error(e); process.exit(1); });
