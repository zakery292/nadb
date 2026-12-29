// The limit a statement has to find a Peacekeeper in (max(10 × election
// timeout, 3 s), docs/10) counts only time without one, never the time a
// statement runs or waits on a healthy cluster. Three nodes (0, 1 data;
// 2 witness) on this machine, data on disk (not /dev/shm), no key.
//   node scripts/limit-cases-test.js BINARY [PORT=26200] [PART...]
// Parts (all by default):
//   long    healthy, through the Peacekeeper's port and the follower's: a
//           SLEEP(10), a SELECT of 5 s or more, a row lock waited for 8 s
//           (1205 only then), GET_LOCK(x, 12) on a held name (0 after 12 s),
//           an ALTER of a large table, a large commit, mysqldump of it and
//           an import of that dump: each must run to its end.
//   disk    every sync of the log slower (NADB_TEST_SYNC_MS): 2.5 s with
//           --election-ms 1000, both durabilities; 4 s, more than the
//           limit, with the default 300 ms and --durability instant (the
//           default waits for no disk): writes and commits through both
//           ports must be answered as done.
//   move    the Peacekeeper killed three times while 4 connections write
//           and read: reads are answered; a write that failed is in the
//           table only if its error said that it may have run (1053), never
//           after 1205 (it did not run).
//   pause   scripts/run-twice-test.js on both data nodes while, by turns,
//           both voters and then the Peacekeeper and the witness are paused
//           4 s: its exact counts (1205 and 1213 kept nothing).
// Needs compat/node_modules (mysql2) and mysqldump/mysql for "long".
const { spawn, execFileSync, spawnSync } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), path = require('path'), os = require('os');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, p0 = '26200', ...only] = process.argv.slice(2);
const P = +p0;
const want = (p) => only.length === 0 || only.includes(p);
const C = [0, 1, 2].map((i) => `${i}=${i === 2 ? 'W' : 'D'}@127.0.0.1:${P + i}:${P + 3 + i}`).join(',');
const env = { ...process.env, NADB_CLUSTER: C };
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
let bad = 0;
const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };
const base = process.env.DIR || path.join(os.tmpdir(), 'nadb-limit-cases');

async function cluster(name, extra = [], extraEnv = {}) {
  const dir = fs.mkdtempSync(path.join(fs.mkdirSync(base, { recursive: true }) || base, `${name}-`));
  const nodes = [];
  const start = (i) => {
    nodes[i] = spawn(bin, ['serve', ...fresh(bin), '--id', i, '--dir', `${dir}/${i}`, ...extra, ...(i < 2 ? ['--mysql', `127.0.0.1:${P + 6 + i}`] : [])].map(String),
      { env: { ...env, ...extraEnv }, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] });
  };
  for (const i of [0, 1, 2]) start(i);
  const status = () => { try { return execFileSync(bin, ['status'], { env, encoding: 'utf8', timeout: 9000 }); } catch (e) { return String(e.stdout || ''); } };
  const leader = async () => {
    for (let i = 0; i < 300; i++) {
      const s = status();
      if (/^0 .*peacekeeper/m.test(s)) return 0;
      if (/^1 .*peacekeeper/m.test(s)) return 1;
      await wait(200);
    }
    throw new Error('no Peacekeeper in 60 s');
  };
  const conn = (i) => mysql.createConnection({ host: '127.0.0.1', port: P + 6 + i, user: 'root', multipleStatements: true });
  const end = async () => {
    for (const n of nodes) if (n) { n.kill('SIGCONT'); n.kill('SIGKILL'); }
    await wait(300);
    fs.rmSync(dir, { recursive: true, force: true });
  };
  return { dir, nodes, start, leader, conn, end, status };
}

// Runs f; ok if it ends as `expect` says, and took at least `least` ms.
async function lasts(what, least, f, expect = (r) => r.ok) {
  const t0 = Date.now();
  const r = await f().then((v) => ({ ok: true, v }), (e) => ({ ok: false, e }));
  const ms = Date.now() - t0;
  say(expect(r) && ms >= least, `${what}: ${r.ok ? 'answered' : `${r.e.errno || r.e.code} ${(r.e.message || '').slice(0, 100)}`} after ${ms} ms`);
  return r;
}

async function long() {
  const c = await cluster('long');
  try {
    const pk = await c.leader();
    const k = await c.conn(pk);
    await k.query('CREATE DATABASE f; CREATE TABLE f.r (id INT PRIMARY KEY, v INT); INSERT INTO f.r VALUES (1, 0)');
    await k.query('CREATE TABLE f.big (id INT AUTO_INCREMENT PRIMARY KEY, a INT, b VARCHAR(40))');
    await k.query("INSERT INTO f.big (a, b) VALUES (1, 'x')");
    for (let i = 0; i < 20; i++) await k.query("INSERT INTO f.big (a, b) SELECT a + id, RIGHT(CONCAT(b, id), 30) FROM f.big");
    const [[{ n }]] = await k.query('SELECT COUNT(*) AS n FROM f.big');
    console.log(`      f.big has ${n} rows`);
    // A self-join sized to take 5 s or more.
    let m = 1000, took = 0;
    while (took < 5000 && m < 2e6) {
      const t0 = Date.now();
      await k.query(`SELECT COUNT(*) FROM f.big x JOIN f.big y ON y.id <= x.id WHERE x.id <= ${m} AND y.id <= ${m}`);
      took = Date.now() - t0;
      if (took < 5000) m = Math.ceil(m * Math.max(1.5, Math.sqrt(6000 / Math.max(took, 50))));
    }
    for (const [port, via] of [[pk, "the Peacekeeper's port"], [1 - pk, "the follower's port"]]) {
      const a = await c.conn(port), b = await c.conn(port);
      await lasts(`${via}: SELECT SLEEP(10)`, 9500, () => a.query('SELECT SLEEP(10)'));
      await lasts(`${via}: a SELECT of about ${took} ms`, Math.min(took, 5000) * 0.6, () => a.query(`SELECT COUNT(*) FROM f.big x JOIN f.big y ON y.id <= x.id WHERE x.id <= ${m} AND y.id <= ${m}`));
      await b.query('BEGIN'); await b.query('UPDATE f.r SET v = v + 1 WHERE id = 1');
      await a.query('SET SESSION innodb_lock_wait_timeout = 8');
      await lasts(`${via}: a row lock waited for, lock_wait_timeout 8`, 7500, () => a.query('UPDATE f.r SET v = 9 WHERE id = 1'), (r) => !r.ok && r.e.errno === 1205);
      await b.query('ROLLBACK');
      await b.query("SELECT GET_LOCK('held', 0)");
      await lasts(`${via}: GET_LOCK('held', 12) on a held name`, 11500, async () => { const [[x]] = await a.query("SELECT GET_LOCK('held', 12) AS g"); if (x.g !== 0) throw new Error(`gave ${x.g}`); });
      await b.query("SELECT RELEASE_LOCK('held')");
      await lasts(`${via}: ALTER TABLE ADD INDEX on ${n} rows`, 0, () => a.query(`ALTER TABLE f.big ADD INDEX ib${port} (b, a)`));
      await lasts(`${via}: a commit of 100000 rows`, 0, async () => {
        await a.query(`CREATE TABLE f.c${port} (id INT PRIMARY KEY, b VARCHAR(40))`);
        await a.query('BEGIN');
        for (let i = 0; i < 50; i++) await a.query(`INSERT INTO f.c${port} VALUES ${Array.from({ length: 2000 }, (_, j) => `(${i * 2000 + j}, 'some text to make it larger')`).join(',')}`);
        await a.query('COMMIT');
        const [[{ k: got }]] = await a.query(`SELECT COUNT(*) AS k FROM f.c${port}`);
        if (got !== 100000) throw new Error(`found ${got}`);
      });
      const file = `${c.dir}/dump${port}.sql`;
      await lasts(`${via}: mysqldump of f.big`, 0, async () => {
        const r = spawnSync('mysqldump', ['-h127.0.0.1', `-P${P + 6 + port}`, '-uroot', '--single-transaction', '--skip-lock-tables', 'f', 'big', `--result-file=${file}`], { encoding: 'utf8', timeout: 600000 });
        if (r.status !== 0) throw new Error((r.stderr || '').slice(0, 200));
        console.log(`      dump: ${fs.statSync(file).size} bytes`);
      });
      await lasts(`${via}: import of that dump`, 0, async () => {
        await a.query(`CREATE DATABASE g${port}`);
        const r = spawnSync('sh', ['-c', `mysql -h127.0.0.1 -P${P + 6 + port} -uroot g${port} < ${file}`], { encoding: 'utf8', timeout: 600000 });
        if (r.status !== 0) throw new Error((r.stderr || '').slice(0, 200));
        const [[{ k: got }]] = await a.query(`SELECT COUNT(*) AS k FROM g${port}.big`);
        if (got !== n) throw new Error(`imported ${got} of ${n}`);
      });
      a.end(); b.end();
    }
    k.end();
  } catch (e) { say(false, `long: ${e.message}`); } finally { await c.end(); }
}

async function disk(durability, et, ms) {
  const c = await cluster('disk', ['--election-ms', et, '--durability', durability], { NADB_TEST_SYNC_MS: String(ms) });
  durability = `${durability}, sync +${ms} ms, election ${et} ms`;
  try {
    const pk = await c.leader();
    const k = await c.conn(pk);
    await k.query('CREATE DATABASE f');
    await k.query('CREATE TABLE f.t (id INT PRIMARY KEY, b VARCHAR(40))');
    for (const [port, via] of [[pk, "the Peacekeeper's port"], [1 - pk, "the follower's port"]]) {
      const a = await c.conn(port);
      for (let i = 0; i < 3; i++) await lasts(`slow disk, ${durability}, ${via}: INSERT ${i}`, 0, () => a.query(`INSERT INTO f.t VALUES (${port * 100 + i}, 'x')`));
      await lasts(`slow disk, ${durability}, ${via}: a commit of 20000 rows`, 0, async () => {
        await a.query('BEGIN');
        for (let i = 0; i < 10; i++) await a.query(`INSERT INTO f.t VALUES ${Array.from({ length: 2000 }, (_, j) => `(${10000 + port * 100000 + i * 2000 + j}, 'y')`).join(',')}`);
        await a.query('COMMIT');
      });
      a.end();
    }
    const [[{ k: got }]] = await k.query('SELECT COUNT(*) AS k FROM f.t');
    say(got === 40006, `slow disk, ${durability}: all rows there (${got} of 40006)`);
    k.end();
  } catch (e) { say(false, `disk: ${e.message}`); } finally { await c.end(); }
}

async function move() {
  const c = await cluster('move');
  try {
    let pk = await c.leader();
    const k = await c.conn(pk);
    await k.query('CREATE DATABASE f; CREATE TABLE f.w (id INT PRIMARY KEY, who INT)');
    k.end();
    let stop = false, next = 0;
    const out = { ok: 0, read: 0, readErr: {}, ownGone: 0, w1205: [], w1053: [], wOther: {}, done: [] };
    // (A client whose own node was killed loses its connection, and cannot
    // connect to it until it is back: that is no answer of the limit's.)
    const own = (e) => ['ECONNREFUSED', 'ECONNRESET', 'PROTOCOL_CONNECTION_LOST', 'EPIPE'].includes(e.code) || [-111, -104].includes(e.errno);
    const workers = [0, 1, 0, 1].map(async (port, w) => {
      let a = null;
      while (!stop) {
        try {
          a = a || await c.conn(port);
          if (w % 2) { await a.query('SELECT COUNT(*) FROM f.w'); out.read++; continue; }
          const id = ++next;
          try { await a.query('INSERT INTO f.w VALUES (?, ?)', [id, w]); out.done.push(id); out.ok++; } catch (e) {
            if (e.errno === 1205) out.w1205.push(id); else if (e.errno === 1053) out.w1053.push(id); else if (own(e)) { out.w1053.push(id); out.ownGone++; } else out.wOther[e.errno || e.code] = (out.wOther[e.errno || e.code] || 0) + 1;
            if (e.fatal) { a.destroy(); a = null; }
          }
        } catch (e) {
          if (own(e)) out.ownGone++;
          else if (w % 2) out.readErr[e.errno || e.code] = (out.readErr[e.errno || e.code] || 0) + 1;
          if (a) a.destroy(); a = null; await wait(100);
        }
      }
      if (a) a.end();
    });
    for (let round = 0; round < 3; round++) {
      await wait(3000);
      pk = await c.leader();
      c.nodes[pk].kill('SIGKILL');
      await wait(4000);
      c.start(pk);
      await wait(3000);
    }
    stop = true;
    await Promise.all(workers);
    const v = await c.conn(await c.leader());
    const [rows] = await v.query('SELECT id FROM f.w');
    const there = new Set(rows.map((r) => r.id));
    const lost = out.done.filter((id) => !there.has(id)), kept1205 = out.w1205.filter((id) => there.has(id));
    say(lost.length === 0, `move: ${out.ok} writes answered done, all in the table (${lost.length} missing)`);
    say(kept1205.length === 0, `move: ${out.w1205.length} writes answered 1205, none in the table (${kept1205.length} found)`);
    console.log(`      move: 1053 or a lost connection (may have run): ${out.w1053.length}, of them in the table ${out.w1053.filter((id) => there.has(id)).length}; errors of a killed node's own clients ${out.ownGone}`);
    say(Object.keys(out.wOther).length === 0, `move: no other write errors ${JSON.stringify(out.wOther)}`);
    say(Object.keys(out.readErr).length === 0, `move: ${out.read} reads answered, errors ${JSON.stringify(out.readErr)}`);
    v.end();
  } catch (e) { say(false, `move: ${e.message}`); } finally { await c.end(); }
}

async function pause() {
  const c = await cluster('pause');
  try {
    await c.leader();
    const tw = spawn('node', [path.join(__dirname, 'run-twice-test.js'), P + 6, P + 7, 60], { stdio: ['ignore', 'pipe', 'inherit'] });
    let text = '';
    tw.stdout.on('data', (d) => { text += d; });
    const done = new Promise((r) => tw.on('exit', r));
    await wait(5000);
    for (let round = 0; round < 4; round++) {
      const pk = await c.leader();
      const stop = round % 2 ? [pk, 2] : [1 - pk, 2];
      for (const i of stop) c.nodes[i].kill('SIGSTOP');
      await wait(4000);
      for (const i of stop) c.nodes[i].kill('SIGCONT');
      await wait(6000);
    }
    const rc = await done;
    const last = text.trim().split('\n').pop();
    say(rc === 0 && /^ok/.test(last), `pause: run-twice-test while nodes were paused: ${last}`);
  } catch (e) { say(false, `pause: ${e.message}`); } finally { await c.end(); }
}

(async () => {
  if (want('long')) await long();
  if (want('disk')) { await disk('default', 1000, 2500); await disk('instant', 1000, 2500); await disk('instant', 300, 4000); }
  if (want('move')) await move();
  if (want('pause')) await pause();
  process.exit(bad ? 1 : 0);
})();
