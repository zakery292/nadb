// Does a program get slower by itself over the hours? One cluster (two data
// nodes and a witness) for each program named, side by side, under the same
// limits of CPU and memory, with the same statements at the same fixed pace:
// not as many as it can. Needs Linux with `systemd-run --user`, and
// NODE_PATH set to compat/node_modules.
//   node scripts/soak.js DIR NAME=PROGRAM [NAME=PROGRAM ...] [--minutes 60] [--rate 350]
//     [--line 5] [--probe 3] [--cpu 50] [--cache 128] [--memory 576] [--port 27400]
//     [--weights lookup=50,list=10,...] [--free-gb 12] [--keep]
// The first program makes the data (DIR/base, used again by the next run);
// the others start from a copy of its files, as after an upgrade.
// Every LINE minutes one line for each program, from the node that leads; the
// whole of it in DIR/lines.jsonl. Every PROBE lines the load stops, and each
// kind of read is run alone with the same keys as before: what one costs then
// (CPU, blocks visited, blocks from files) is not blurred by the load.
// Ends with 1 if a statement failed, a node was lost, or the leader changed.
const mysql = require('mysql2/promise');
const fs = require('node:fs');
const path = require('node:path');
const {execFileSync} = require('node:child_process');

const options = {minutes: 60, rate: 350, line: 5, probe: 3, cpu: 50, cache: 128, memory: 576, port: 27400, 'free-gb': 12, weights: '', keep: false};
const words = [];
for (let i = 2; i < process.argv.length; ++i) {
  const a = process.argv[i];
  if (!a.startsWith('--')) { words.push(a); continue; }
  const key = a.slice(2);
  if (!(key in options)) throw Error('unknown option ' + a);
  options[key] = key === 'keep' ? true : key === 'weights' ? process.argv[++i] : Number(process.argv[++i]);
  if (Number.isNaN(options[key])) throw Error(a + ' takes a number');
}
const root = path.resolve(words.shift() || '.');
const programs = words.map(w => ({name: w.slice(0, w.indexOf('=')), file: path.resolve(w.slice(w.indexOf('=') + 1))}));
if (!programs.length || programs.some(p => !/^[a-z0-9]+$/i.test(p.name) || !fs.existsSync(p.file))) throw Error('give DIR NAME=PROGRAM ...');
const sleep = ms => new Promise(r => setTimeout(r, ms));
const mib = n => (n / 2 ** 20).toFixed(0);

// ---------- the clusters ----------

function unit(p, id) { return `nadb-soak-${options.port}-${p.name}-${id}`; }
function systemctl(...args) { return execFileSync('systemctl', ['--user', ...args], {encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore']}).trim(); }

function ports(at) { // peer, client, mysql, http of each node
  return [0, 1, 2].map(id => [0, 1, 2, 3].map(k => options.port + at * 20 + id * 4 + k));
}

// A quorum can keep serving after a unit dies, including the witness.
// --collect removes failed units, so a vanished cgroup is a failure too.
function checkUnits(p) {
  if (p.lost) return;
  for (const [id, group] of p.group.entries()) {
    try {
      if (/^populated 1$/m.test(fs.readFileSync(path.join(group, 'cgroup.events'), 'utf8'))) continue;
    } catch {}
    console.error(new Date().toISOString(), unit(p, id), 'lost');
    p.lost = true;
    ++bad;
    break;
  }
}

async function start(p, at, dir, fresh, cpu) {
  p.ports = ports(at);
  p.dir = dir;
  const cluster = p.ports.map((x, id) => `${id}=${id === 2 ? 'W' : 'D'}@127.0.0.1:${x[0]}:${x[1]}`).join(',');
  p.group = [];
  p.lost = false;
  for (const id of [0, 1, 2]) {
    fs.mkdirSync(path.join(dir, String(id)), {recursive: true});
    const data = id === 2 ? [] : ['--mysql', `127.0.0.1:${p.ports[id][2]}`, '--cache-mb', String(options.cache)];
    const log = path.join(root, `${p.name}-${id}.log`);
    execFileSync('systemd-run', ['--user', '-q', '--collect', '--unit', unit(p, id),
      '-p', `MemoryMax=${id === 2 ? 256 : options.memory}M`, '-p', 'MemorySwapMax=0', '-p', `CPUQuota=${id === 2 ? 20 : cpu}%`, '-p', `StandardError=append:${log}`, '-p', `StandardOutput=append:${log}`,
      p.file, 'serve', ...(fresh ? ['--new-cluster'] : []), '--id', String(id), '--dir', path.join(dir, String(id)), '--cluster', cluster,
      // Under a quota a node may stand still for most of 100 ms: that is no failure here.
      '--election-ms', '1000', '--slow-ms', '1000', '--http', `127.0.0.1:${p.ports[id][3]}`, ...data], {stdio: 'inherit'});
    p.group[id] = '/sys/fs/cgroup' + systemctl('show', '-P', 'ControlGroup', unit(p, id));
  }
  p.watch = setInterval(() => checkUnits(p), 1000);
  for (let i = 0; ; ++i) {
    await sleep(500);
    try { p.leader = await leader(p); break; } catch (e) { if (i > 240) throw Error(`${p.name} does not start: ${e.message}`); }
  }
  p.pool = mysql.createPool({host: '127.0.0.1', port: p.ports[p.leader][2], user: 'root', connectionLimit: 32, multipleStatements: false, connectTimeout: 60000});
  for (let i = 0; ; ++i) {
    try { await p.pool.query('SELECT 1'); break; } catch (e) { if (i > 120) throw e; await sleep(500); }
  }
}

async function stop(p) {
  if (p.pool) { await Promise.race([p.pool.end().catch(() => {}), sleep(5000)]); p.pool = null; }
  if (p.watch) {
    clearInterval(p.watch);
    p.watch = null;
    checkUnits(p);
  }
  // All at once: a leader alone would hand over and the next one lead for a moment.
  try { systemctl('stop', ...[0, 1, 2].map(id => unit(p, id))); } catch {}
}

async function metrics(p, id) {
  const r = await fetch(`http://127.0.0.1:${p.ports[id][3]}/metrics`, {signal: AbortSignal.timeout(20000)});
  if (!r.ok) throw Error('metrics: ' + r.status);
  const m = {};
  for (const l of (await r.text()).split('\n')) if (l && l[0] !== '#') { const i = l.lastIndexOf(' '); m[l.slice(0, i)] = +l.slice(i + 1); }
  return m;
}
async function leader(p) {
  for (const id of [0, 1]) if ((await metrics(p, id)).nadb_peacekeeper === 1) return id;
  throw Error('nobody leads');
}

function status(p, id) {
  const out = execFileSync(process.execPath, ['-e', `
    const c=require('node:net').connect(${p.ports[id][1]},'127.0.0.1',()=>c.write('STATUS\\n'));let b='';
    c.setTimeout(20000,()=>process.exit(1));c.on('error',()=>process.exit(1));
    c.on('data',d=>{b+=d;if(b.includes('\\n')){process.stdout.write(b.split('\\n')[0],()=>process.exit(0))}});`], {encoding: 'utf8', maxBuffer: 1 << 26});
  return JSON.parse(out);
}

function group(p, id) {
  const of = f => Object.fromEntries(fs.readFileSync(path.join(p.group[id], f), 'utf8').trim().split('\n').map(l => { const [k, v] = l.split(' '); return [k, +v]; }));
  const c = of('cpu.stat');
  const pid = fs.readFileSync(path.join(p.group[id], 'cgroup.procs'), 'utf8').trim().split('\n')[0];
  const io = Object.fromEntries(fs.readFileSync(`/proc/${pid}/io`, 'utf8').trim().split('\n').map(l => l.split(': ')));
  const mem = of('memory.stat');
  return {cpu: c.usage_usec / 1e6, periods: c.nr_periods, throttled: c.nr_throttled, throttledFor: c.throttled_usec / 1e6, device: +io.read_bytes, file: mem.file, anon: mem.anon, refault: mem.workingset_refault_file};
}

async function sample(p) {
  const id = await leader(p).catch(() => -1);
  if (id < 0) throw Error(`${p.name}: nobody leads`);
  const [m, g, other, s] = [await metrics(p, id), group(p, id), group(p, 1 - id), status(p, id)];
  return {at: Date.now(), id, m, g, other, levels: s.reads.levels, lag: s.applied - s.horizon, applied: s.applied};
}

// ---------- the data ----------

const PARENTS = 500, DEVICES = 5000, EVENTS = 1200000, PLANS = 10000, JOBS = 200000, STEP = 7200, DAY = 86400;
const NOW = Date.UTC(2026, 11, 1) / 1000, FROM = NOW - 365 * DAY;
function random(seed) { // mulberry32
  return () => { seed = (seed + 0x6D2B79F5) | 0; let t = Math.imul(seed ^ (seed >>> 15), 1 | seed); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
}
const when = s => new Date(s * 1000).toISOString().slice(0, 19).replace('T', ' ');
const word = r => Math.floor(r() * 2 ** 32).toString(16).padStart(8, '0');
function text(r) { // 20 to 60 KB of numbers, as a plan or a forecast has
  const parts = [], size = 20000 + r() * 40000;
  for (let n = 0; n < size;) { const s = `{"slot":${parts.length},"kw":${(r() * 9).toFixed(3)},"soc":${(r() * 100).toFixed(1)},"price":${(r() * 40).toFixed(2)},"mode":"${r() < 0.5 ? 'charge' : 'hold'}"}`; parts.push(s); n += s.length + 1; }
  return `[${parts.join(',')}]`;
}
const event = (r, at) => [1 + Math.floor(r() * PARENTS), when(at), Math.floor(r() * 20), +(r() * 1000).toFixed(2), `${word(r)} ${word(r)} seen by ${word(r)}`, r() < 0.3 ? null : 1];
const job = (r, at) => [1 + Math.floor(r() * PARENTS), r() < 0.9 ? 'done' : 'open', when(at), `${word(r)}${word(r)}${word(r)}${word(r)}`, r() < 0.5 ? null : 1];

async function load(p) {
  const q = (s, a) => p.pool.query(s, a);
  await q('CREATE DATABASE soak');
  await q('CREATE TABLE soak.device(id INT PRIMARY KEY, owner INT NOT NULL, name VARCHAR(60), state VARCHAR(20), touched DATETIME, n BIGINT NOT NULL, KEY owner_id(owner))');
  await q('CREATE TABLE soak.plan(id BIGINT AUTO_INCREMENT PRIMARY KEY, parent INT NOT NULL, made DATETIME NOT NULL, state VARCHAR(20), cost DOUBLE, body MEDIUMTEXT, KEY parent_made(parent, made))');
  await q('CREATE TABLE soak.reading(parent INT NOT NULL, at DATETIME NOT NULL, a DOUBLE, b DOUBLE, c DOUBLE, d DOUBLE, PRIMARY KEY(parent, at))');
  await q('CREATE TABLE soak.event(id BIGINT AUTO_INCREMENT PRIMARY KEY, parent INT NOT NULL, at DATETIME NOT NULL, kind INT, val DOUBLE, note VARCHAR(80), seen TINYINT, KEY parent_at(parent, at))');
  await q('CREATE TABLE soak.job(id BIGINT AUTO_INCREMENT PRIMARY KEY, parent INT NOT NULL, state VARCHAR(10), due DATETIME, token VARCHAR(40), closed TINYINT, KEY state_due(state, due))');
  const r = random(1);
  const fill = async (table, columns, total, batch, row) => {
    for (let n = 0; n < total;) {
      const many = []; // several connections, in order of time all the same
      for (let c = 0; c < 4 && n < total; ++c) {
        const rows = [];
        for (let j = 0; j < batch && n < total; ++j) rows.push(row(n++));
        many.push(q(`INSERT INTO soak.${table}(${columns}) VALUES ?`, [rows]));
      }
      await Promise.all(many);
    }
    console.log(`${new Date().toISOString().slice(11, 19)} ${table}: ${total} rows`);
  };
  await fill('device', 'id,owner,name,state,touched,n', DEVICES, 1000, i => [i + 1, 1 + i % PARENTS, 'device ' + word(r), 'on', when(NOW), 0]);
  const steps = 365 * DAY / STEP;
  await fill('reading', 'parent,at,a,b,c,d', PARENTS * steps, 2000, i => [1 + i % PARENTS, when(FROM + Math.floor(i / PARENTS) * STEP), ...[1, 2, 3, 4].map(() => +(r() * 5000).toFixed(1))]);
  await fill('event', 'parent,at,kind,val,note,seen', EVENTS, 2000, i => event(r, FROM + i / EVENTS * 365 * DAY));
  await fill('job', 'parent,state,due,token,closed', JOBS, 2000, i => job(r, FROM + i / JOBS * 365 * DAY));
  await fill('plan', 'parent,made,state,cost,body', PLANS, 20, i => [1 + i % PARENTS, when(NOW - 20 * 1800 + Math.floor(i / PARENTS) * 1800), 'old', r() * 9, text(r)]);
}

async function quiet(p) { // until no file is written any more
  for (let same = 0, last = -1; same < 5;) {
    await sleep(3000);
    const now = (await metrics(p, 0)).nadb_table_bytes + (await metrics(p, 1)).nadb_table_bytes;
    same = now === last ? same + 1 : 0;
    last = now;
  }
}

// ---------- the load ----------

// Of 100 statements. `clean` is not among them: one UPDATE and one DELETE a minute.
const weights = {lookup: 42, event: 8, list: 10, newest: 4, short: 6, recent: 4, day: 8, month: 3, year: 1, insert: 12, touch: 5, plan: 0.2, job: 1};
for (const w of options.weights.split(',').filter(Boolean)) { const [k, v] = w.split('='); if (!(k in weights)) throw Error('no kind ' + k); weights[k] = +v; }
const sum = Object.values(weights).reduce((a, b) => a + b);

// One maker for each program, from the same seed: the same statements.
function maker(seed) {
  const r = random(seed), some = n => 1 + Math.floor(r() * n);
  // Most reads are of a part of the parents, as in life.
  const parent = () => r() < 0.6 ? some(PARENTS / 5) : some(PARENTS);
  let clock = NOW, events = EVENTS;
  const range = (days, by) => () => {
    const to = days > 300 ? NOW : NOW - Math.floor(r() * r() * 300) * DAY;
    return [`SELECT ${by} AS t, SUM(a), AVG(b), MAX(c), SUM(d) FROM soak.reading WHERE parent = ? AND at >= ? AND at < ? GROUP BY t ORDER BY t`, [parent(), when(to - days * DAY), when(to)]];
  };
  const of = {
    lookup: () => ['SELECT * FROM soak.device WHERE id = ?', [some(DEVICES)]],
    event: () => ['SELECT * FROM soak.event WHERE id = ?', [events - Math.floor(r() * r() * r() * events)]],
    list: () => ['SELECT id, kind, val, note, seen FROM soak.event WHERE id > ? ORDER BY id LIMIT 50', [Math.max(0, events - Math.floor(r() * r() * r() * events) - 50)]],
    newest: () => ['SELECT * FROM soak.plan WHERE parent = ? ORDER BY made DESC LIMIT 1', [parent()]],
    short: () => ['SELECT id, made, state, cost FROM soak.plan WHERE parent = ? ORDER BY made DESC LIMIT 10', [parent()]],
    recent: () => ['SELECT id, at, kind, val, note FROM soak.event WHERE parent = ? ORDER BY at DESC LIMIT 50', [parent()]],
    day: range(1, 'HOUR(at)'),
    month: range(30, 'DATE(at)'),
    year: range(365, "DATE_FORMAT(at, '%Y-%m')"),
    insert: () => { ++events; return ['INSERT INTO soak.event(parent,at,kind,val,note,seen) VALUES (?)', [event(r, clock)]]; },
    touch: () => ['UPDATE soak.device SET touched = ?, n = n + 1 WHERE id = ?', [when(clock), some(DEVICES / 5)]],
    plan: () => ['INSERT INTO soak.plan(parent,made,state,cost,body) VALUES (?)', [[some(PARENTS), when(clock), 'new', r() * 9, text(r)]]],
    job: () => ['INSERT INTO soak.job(parent,state,due,token,closed) VALUES (?)', [job(r, clock)]],
  };
  return {
    of,
    next(time) {
      clock = time;
      let x = r() * sum;
      for (const k in weights) if ((x -= weights[k]) < 0) return [k, ...of[k]()];
      return ['lookup', ...of.lookup()];
    },
  };
}
const cleaning = minute => [
  ['clean', 'UPDATE soak.job SET closed = 1, state = \'done\' WHERE state <=> \'open\' AND closed <=> NULL AND due < ? LIMIT 200', [when(FROM + minute * 6 * 3600)]],
  ['clean', 'DELETE FROM soak.job WHERE state <=> \'done\' AND closed <=> 1 AND due < ? LIMIT 200', [when(FROM + minute * 12 * 3600)]],
];

let bad = 0;
class Load {
  constructor(p) { this.p = p; this.make = maker(7); this.sent = 0; this.minute = 0; this.open = 0; this.spent = 0; this.rows = DEVICES + EVENTS + PLANS + JOBS + PARENTS * 365 * DAY / STEP; this.clear(); }
  clear() { this.took = {}; this.errors = 0; this.late = 0; }
  async one(kind, sql, args, due) {
    ++this.open;
    try {
      const [x] = await this.p.pool.query(sql, args);
      if (x.affectedRows && sql[0] !== 'U') this.rows += sql[0] === 'D' ? -x.affectedRows : x.affectedRows;
    } catch (e) {
      ++this.errors; ++bad;
      if (this.said !== e.code) console.log(`${this.p.name}: ${kind}: ${e.code} ${e.message}`.slice(0, 300));
      this.said = e.code;
    }
    (this.took[kind] ||= []).push(performance.now() - due);
    --this.open;
  }
  start() {
    const began = performance.now(), had = this.sent, before = this.spent;
    this.timer = setInterval(() => {
      const ms = performance.now() - began;
      this.spent = before + ms;
      while (this.sent - had < ms / 1000 * options.rate) {
        // (From the moment it was due: waiting for a free connection counts.)
        const due = began + (this.sent - had) / options.rate * 1000;
        ++this.sent;
        this.one(...this.make.next(NOW + this.sent / options.rate), due);
      }
      while (this.minute < this.spent / 60000) { const now = performance.now(); for (const c of cleaning(++this.minute)) this.one(...c, now); }
      this.late = Math.max(this.late, this.open);
    }, 2);
  }
  async stop() { clearInterval(this.timer); for (let i = 0; this.open && i < 3000; ++i) await sleep(100); }
}

function at(sorted, part) { return sorted.length ? sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * part))] : 0; }
const up = (a, b) => a - b;

async function line(load, before, n) {
  const p = load.p, now = await sample(p), took = load.took, peak = load.late, errors = load.errors;
  load.clear();
  const secs = (now.at - before.at) / 1000, d = k => now.m[k] - before.m[k];
  const all = Object.entries(took).filter(([k]) => k !== 'clean').flatMap(([, v]) => v).sort((a, b) => a - b);
  const writes = ['insert', 'touch', 'plan', 'job', 'clean'].flatMap(k => took[k] || []).sort((a, b) => a - b);
  const every = Object.values(took).flat(), hits = d('nadb_cache_hits_total'), misses = d('nadb_cache_misses_total');
  const g = k => up(now.g[k], before.g[k]);
  const o = {
    line: n, program: p.name, utc: new Date().toISOString().slice(11, 19), secs, statements: every.length, errors, most_open: peak,
    writes: writes.length, write_p99: at(writes, 0.99),
    p50: at(all, 0.5), p95: at(all, 0.95), p99: at(all, 0.99), over1: every.filter(x => x > 1000).length, over5: every.filter(x => x > 5000).length,
    cpu: g('cpu') / secs, throttled: g('throttled') / (g('periods') || 1), cpu_ms: g('cpu') / every.length * 1000, other_cpu: up(now.other.cpu, before.other.cpu) / secs,
    blocks: d('nadb_store_blocks_read_total') / every.length, visited: (hits + misses) / every.length, found: hits / (hits + misses || 1), read: d('nadb_store_block_bytes_read_total'), device: g('device'),
    rss: now.m.nadb_resident_bytes, used: now.m.nadb_allocator_used_bytes, free: now.m.nadb_allocator_free_bytes, file: now.g.file, capacity: now.m.nadb_cache_capacity_bytes, cache: now.m.nadb_cache_bytes,
    tables: now.m.nadb_tables, table_bytes: now.m.nadb_table_bytes, memtable: now.m.nadb_memtable_bytes, levels: now.levels, kept_versions: now.lag, written: d('nadb_disk_written_bytes_total'),
    loop: now.m.nadb_loop_longest_turn_seconds * 1000, loop_cpu: d('nadb_loop_cpu_seconds_total') / secs,
    kinds: Object.fromEntries(Object.entries(took).map(([k, v]) => { v.sort((a, b) => a - b); return [k, {n: v.length, p50: +at(v, 0.5).toFixed(1), p95: +at(v, 0.95).toFixed(1), p99: +at(v, 0.99).toFixed(1), max: +v.at(-1).toFixed(0)}]; })),
  };
  if (now.id !== before.id || now.m.nadb_term !== before.m.nadb_term) { o.leader_changed = true; ++bad; }
  const rows = o.rows = load.rows;
  fs.appendFileSync(path.join(root, 'lines.jsonl'), JSON.stringify(o) + '\n');
  const f = (x, n = 0) => x.toFixed(n);
  console.log([o.utc, p.name.padEnd(5), String(o.statements).padStart(6), `${f(o.p50, 1)}/${f(o.p95)}/${f(o.p99)} ms`.padStart(18), `>1s ${o.over1} >5s ${o.over5}`.padStart(13),
    `cpu ${f(o.cpu, 3)}`, `thr ${f(o.throttled * 100)}%`, `${f(o.cpu_ms, 2)} ms/st`, `other ${f(o.other_cpu, 2)}`, `blocks ${f(o.blocks, 2)} of ${f(o.visited, 1)}`, `found ${f(o.found * 100, 1)}%`, `read ${mib(o.read)} (disk ${mib(o.device)})`,
    `rss ${mib(o.rss)}`, `cache ${mib(o.capacity)}`, `files ${o.levels.map(l => l.tables ?? l.files ?? JSON.stringify(l)).join('+')} ${mib(o.table_bytes)} MiB`, `rows ${rows}`, `turn ${f(o.loop)} ms`, errors ? `ERRORS ${errors}` : '', o.leader_changed ? 'LEADER CHANGED' : ''].join(' '));
  return now;
}

// What one statement of each kind costs when nothing else runs.
async function probe(p, n) {
  const make = maker(99), c = await p.pool.getConnection(), out = {};
  for (const kind of ['lookup', 'event', 'list', 'newest', 'short', 'recent', 'day', 'month', 'year']) {
    const times = 30, work = Array.from({length: times}, () => make.of[kind]());
    const a = [await metrics(p, p.leader), group(p, p.leader)];
    for (const w of work) await c.query(...w);
    const b = [await metrics(p, p.leader), group(p, p.leader)];
    const d = k => (b[0][k] - a[0][k]) / times;
    out[kind] = {cpu_ms: +((b[1].cpu - a[1].cpu) / times * 1000).toFixed(2), visited: +(d('nadb_cache_hits_total') + d('nadb_cache_misses_total')).toFixed(1), blocks: +d('nadb_store_blocks_read_total').toFixed(1)};
  }
  c.release();
  fs.appendFileSync(path.join(root, 'lines.jsonl'), JSON.stringify({probe: n, program: p.name, utc: new Date().toISOString().slice(11, 19), kinds: out}) + '\n');
  console.log(`         ${p.name.padEnd(5)} alone, CPU ms / blocks visited / from files: ` + Object.entries(out).map(([k, v]) => `${k} ${v.cpu_ms}/${v.visited}/${v.blocks}`).join('  '));
}

function room() {
  const s = fs.statfsSync(root), free = s.bavail * s.bsize / 2 ** 30;
  if (free < options['free-gb']) throw Error(`only ${free.toFixed(1)} GB free on the disk: stopped`);
  return free;
}

async function main() {
  fs.mkdirSync(root, {recursive: true});
  room();
  const base = path.join(root, 'base');
  if (!fs.existsSync(path.join(base, 'done'))) {
    fs.rmSync(base, {recursive: true, force: true});
    const p = programs[0];
    await start(p, 0, base, true, 200);
    await load(p);
    await quiet(p);
    await stop(p);
    fs.writeFileSync(path.join(base, 'done'), '');
  }
  for (const [i, p] of programs.entries()) {
    const dir = path.join(root, p.name);
    fs.rmSync(dir, {recursive: true, force: true});
    for (const id of ['0', '1', '2']) fs.cpSync(path.join(base, id), path.join(dir, id), {recursive: true});
    await start(p, i, dir, false, options.cpu);
  }
  const loads = programs.map(p => new Load(p));
  const lines = Math.round(options.minutes / options.line);
  const each = f => Promise.all(loads.map(f));
  if (options.probe) await each(l => probe(l.p, 0));
  let before = await each(l => sample(l.p));
  loads.forEach(l => l.start());
  for (let n = 1; n <= lines; ++n) {
    await sleep(options.line * 60000);
    before = await each((l, i) => line(l, before[i], n));
    const free = room();
    if (n % 3 === 0 || n === lines) console.log(`         ${free.toFixed(1)} GB free, load of the machine ${fs.readFileSync('/proc/loadavg', 'utf8').split(' ')[0]}`);
    if (options.probe && n % options.probe === 0) {
      await each(l => l.stop());
      await each(l => probe(l.p, n));
      before = await each(l => sample(l.p));
      each(l => l.clear());
      if (n < lines) loads.forEach(l => l.start());
    }
  }
  await each(l => l.stop());
}

async function end(code) {
  for (const p of programs) await stop(p);
  if (!options.keep) for (const p of programs) fs.rmSync(path.join(root, p.name), {recursive: true, force: true});
  process.exit(code || (bad ? 1 : 0));
}
for (const s of ['SIGINT', 'SIGTERM']) process.on(s, () => end(1));
main().then(() => end(bad ? 1 : 0), e => { console.error(e); end(1); });
