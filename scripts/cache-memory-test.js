// Replacement under a memory limit. Use a disposable, empty single data
// node and NODE_PATH set to compat/node_modules. Give the loopback host and SQL port.
//   node scripts/cache-memory-test.js load HOST PORT
// Stop cleanly. Restart with the same files, a 768 MiB cgroup limit,
// no swap, --cache-mb 512, and the client port two above the SQL port.
//   node scripts/cache-memory-test.js read HOST PORT [SECONDS=900]
// One connection fills the cache. Then 24 others replace those blocks.
// A killed node, a missing key, a stalled cache or an overshoot fails.
const mysql = require('mysql2/promise');
const net = require('node:net');
const { randomBytes, randomInt } = require('node:crypto');
const assert = require('node:assert/strict');
const [mode, host, port, seconds = '900'] = process.argv.slice(2);
assert(net.isIPv4(host) && host.split('.')[0] === '127');
const config = {host, port: +port, user: 'root'};
const rows = 1177000;

async function load() {
  const pool = mysql.createPool({...config, connectionLimit: 8});
  await pool.query('CREATE DATABASE m');
  await pool.query('CREATE TABLE m.t(id INT PRIMARY KEY,k INT,v TEXT,n INT,KEY(k))');
  let next = 0;
  await Promise.all(Array.from({length: 8}, async () => {
    while (next < rows) {
      const batch = [];
      for (let j = 0; j < 1000; ++j) {
        const i = next++;
        const v = randomBytes(300 + randomInt(1900)).toString('base64').slice(0, 300 + randomInt(2600));
        batch.push([i, i % 5000, v, 0]);
      }
      await pool.query('INSERT INTO m.t VALUES ?', [batch]);
    }
  }));
  await pool.end();
  console.log('rows', next);
}

function status() {
  return new Promise((resolve, reject) => {
    const link = net.connect(+port + 2, host, () => link.write('STATUS\n'));
    link.setTimeout(5000, () => link.destroy(new Error('STATUS timeout')));
    link.once('error', reject);
    let buf = '';
    link.on('data', chunk => {
      buf += chunk;
      if (buf.includes('\n')) {
        link.destroy();
        resolve(buf.split('\n')[0]);
      }
    });
    link.once('end', () => reject(new Error('STATUS closed')));
  }).then(JSON.parse);
}

async function read() {
  assert(Number.isInteger(+seconds) && +seconds > 0);
  const one = await mysql.createConnection(config);
  for (let i = 0; i < 460000; i += 400) {
    const ids = Array.from({length: 50}, (_, j) => i + j * 8);
    const [result] = await one.query('SELECT n FROM m.t WHERE id IN (?)', [ids]);
    assert.equal(result.length, ids.length);
  }
  const pool = mysql.createPool({...config, connectionLimit: 24});
  const end = Date.now() + seconds * 1000;
  let seed = 33, queries = 0, peak = 0;
  const latency = new Uint32Array(200000);
  function id() {
    seed = (Math.imul(1664525, seed) + 1013904223) >>> 0;
    return Math.floor(seed * rows / 4294967296);
  }
  const start = await status();
  async function monitor() {
    while (Date.now() < end) {
      const s = await status();
      peak = Math.max(peak, s.sys.rss_bytes);
      assert(peak > 0 && peak < 768 * 2 ** 20);
      assert(s.reads.cache.bytes <= s.reads.cache.capacity);
      await new Promise(resolve => setTimeout(resolve, 1000));
    }
  }
  async function reader() {
    while (Date.now() < end) {
      const ids = Array.from({length: 8}, id);
      const t = performance.now();
      const [result] = await pool.query('SELECT n FROM m.t WHERE id IN (?)', [ids]);
      latency[Math.min(latency.length - 1, Math.floor((performance.now() - t) * 100))]++;
      assert.equal(result.length, new Set(ids).size);
      ++queries;
    }
  }
  await Promise.all([monitor(), ...Array.from({length: 24}, reader)]);
  const last = await status();
  const evictions = last.reads.cache.evictions - start.reads.cache.evictions;
  assert(evictions > 0);
  let total = 0;
  const p99 = latency.findIndex(n => (total += n) >= queries * 0.99);
  console.log({seconds, queries, evictions, peak, p99_ms: (p99 + 1) / 100, memory: last.memory});
  await pool.end();
  await one.end();
}

assert(['load', 'read'].includes(mode));
(mode === 'load' ? load() : read()).catch(e => { console.error(e); process.exit(1); });
