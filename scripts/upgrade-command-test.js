// `nadb upgrade` on three throwaway nodes (0, 1 data; 2 witness), each a
// systemd service of THIS USER, with a cluster key: from OLD to NEW in the
// right order, while a client writes one row after the other.
//   node scripts/upgrade-command-test.js NEW_BINARY OLD_BINARY [PORT]
// NEW must have a later version than OLD (build it with another `version` in
// Cargo.toml). It is offered as a release by a small HTTPS server of its own,
// laid out as GitHub's; nothing is published or fetched anywhere.
// Shown: every confirmed row is there on both data nodes; how long writes
// paused at each step; and that these change nothing or lead back: --check, the
// wrong order, a node that is down, an older version, a damaged download, a
// server nobody vouches for, new programs that do not start.
// Needs openssl, systemd --user, compat/node_modules (mysql2). VERBOSE=1: all output.
const { fork, spawn, execFileSync, spawnSync } = require('child_process');
const crypto = require('crypto'), fs = require('fs'), https = require('https'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [NEW, OLD, p0 = '27000'] = process.argv.slice(2).map((a, i) => (i < 2 ? path.resolve(a) : a));
const P = +p0, WEB = P + 9, run = process.pid;
const unit = (i) => `nadb-upgrade-test-${run}-${i}`;
const units = path.join(process.env.XDG_RUNTIME_DIR, 'systemd/user');
const dir = process.env.RELEASE_AT || fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-upgrade-test-'));
const at = (...p) => path.join(dir, ...p);
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const said = (bin) => execFileSync(bin, ['version'], { encoding: 'utf8' }).split(' ')[1];
const [vNew, vOld] = [said(NEW), said(OLD)];
const arch = { x64: 'x86_64', arm64: 'aarch64' }[process.arch];
const sha = (f) => crypto.createHash('sha256').update(fs.readFileSync(f)).digest('hex');
let bad = 0;
const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };
const show = (t) => console.log(t.trimEnd().split('\n').map((l) => `      | ${l}`).join('\n'));
const ctl = (...a) => execFileSync('systemctl', ['--user', ...a], { encoding: 'utf8' });
const pid = (i) => ctl('show', unit(i), '-p', 'MainPID').trim().split('=')[1];

// ---------- the release ----------
let damaged = false;
// (A process of its own: its work must not hold up the client that is timed.)
if (process.env.RELEASE_AT) {
  release(process.env.RELEASE_AT).then(() => process.send('ready'));
  process.on('message', (m) => { damaged = m; process.send('done'); });
  process.on('disconnect', () => process.exit(0));
}
async function web() {
  const c = fork(__filename, process.argv.slice(2), { env: { ...process.env, RELEASE_AT: dir } });
  const told = () => new Promise((r) => c.once('message', r));
  await told();
  return { damage: (m) => { c.send(m); return told(); }, close: () => c.disconnect() };
}

function release(dir) {
  const at = (f) => path.join(dir, f);
  execFileSync('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '2', '-subj', '/CN=localhost', '-addext', 'subjectAltName=DNS:localhost', '-addext', 'basicConstraints=critical,CA:FALSE', '-keyout', at('web.key'), '-out', at('web.crt')], { stdio: 'ignore' });
  const name = `nadb-${vNew}-linux-${arch}`, file = fs.readFileSync(NEW);
  const sums = `${sha(NEW)}  ${name}\n`;
  return new Promise((ready) => {
    const s = https.createServer({ key: fs.readFileSync(at('web.key')), cert: fs.readFileSync(at('web.crt')) }, (q, r) => {
      const to = (l) => { r.writeHead(302, { Location: `https://localhost:${WEB}${l}`, 'Content-Length': 0 }); r.end(); };
      const give = (b) => { r.writeHead(200, { 'Content-Length': b.length }); r.end(b); };
      if (q.url === '/releases/latest') return to(`/releases/tag/v${vNew}`);
      if (q.url === `/releases/download/v${vNew}/SHA256SUMS`) return give(Buffer.from(sums));
      if (q.url === `/releases/download/v${vNew}/${name}`) return to('/file');
      if (q.url === '/file') {
        const b = Buffer.from(file);
        if (damaged) b[b.length >> 1] ^= 1;
        return give(b);
      }
      r.writeHead(404, { 'Content-Length': 0 });
      r.end();
    }).listen(WEB, '127.0.0.1', () => ready(s));
  });
}

// ---------- the nodes ----------
function make() {
  execFileSync(OLD, ['key', 'new', at('cluster.key')], { stdio: 'ignore' });
  fs.mkdirSync(units, { recursive: true });
  for (const i of [0, 1, 2]) {
    fs.mkdirSync(at(`${i}`, 'data'), { recursive: true });
    fs.writeFileSync(at(`${i}`, 'data', 'new-cluster'), '');
    fs.copyFileSync(OLD, at(`${i}`, 'nadb'));
    fs.chmodSync(at(`${i}`, 'nadb'), 0o755);
    const nodes = [0, 1, 2].map((n) => `node.${n} = ${n === 2 ? 'witness' : 'data'} 127.0.0.1:${P + n}:${P + 3 + n}`).join('\n');
    fs.writeFileSync(at(`${i}`, 'nadb.conf'), `${nodes}\nid = ${i}\ndir = ${at(`${i}`, 'data')}\nkey-file = ${at('cluster.key')}\ncache-mb = 64\n${i < 2 ? `mysql = 127.0.0.1:${P + 6 + i}\n` : ''}`);
    // Node 1 has no settings file: options, and the rest from its environment.
    const line = `--id 1 --dir ${at('1', 'data')} --cache-mb 64 --mysql 127.0.0.1:${P + 7}\nEnvironment=NADB_CLUSTER=${[0, 1, 2].map((n) => `${n}=${n === 2 ? 'W' : 'D'}@127.0.0.1:${P + n}:${P + 3 + n}`).join(',')} NADB_KEY_FILE=${at('cluster.key')}`;
    fs.writeFileSync(path.join(units, `${unit(i)}.service`), `[Service]\nExecStart=${at(`${i}`, 'nadb')} serve ${i === 1 ? line : `--config ${at(`${i}`, 'nadb.conf')}`}\nRestart=on-failure\nRestartSec=1\nTimeoutStopSec=60\nMemoryMax=900M\nMemorySwapMax=0\nCPUQuota=100%\n`);
  }
  ctl('daemon-reload');
  for (const i of [0, 1, 2]) ctl('start', unit(i));
}
const status = () => spawnSync(NEW, ['status', '--config', at('0', 'nadb.conf')], { encoding: 'utf8', timeout: 9000 }).stdout || '';
const role = (s, i) => (s.split('\n').find((l) => l.startsWith(`${i} `)) || '').trim().split(/\s+/)[2];
async function settled(what) {
  for (const t0 = Date.now(); Date.now() - t0 < 90000; await wait(300)) {
    const s = status();
    if ([0, 1, 2].every((i) => ['peacekeeper', 'follower', 'witness'].includes(role(s, i))) && !/votes in/.test(s) && /peacekeeper/.test(s)) return s;
  }
  throw new Error(`${what}: the cluster did not settle:\n${status()}`);
}
const leader = (s) => [0, 1].find((i) => role(s, i) === 'peacekeeper');

// The command on "machine" i, by the program that was fetched by hand (as
// for the first upgrade), or by the node's own.
function upgrade(i, args, { bin = NEW, trust = true, first = 'upgrade' } = {}) {
  return new Promise((done) => {
    const from = args.includes('--file') ? [] : ['--from', `https://localhost:${WEB}/releases`];
    const c = spawn(bin, [first, '--user-service', unit(i), ...from, ...args], { env: { ...process.env, ...(trust ? { SSL_CERT_FILE: at('web.crt') } : {}) } });
    let out = '';
    c.stdout.on('data', (d) => (out += d));
    c.stderr.on('data', (d) => (out += d));
    c.on('exit', (code) => { if (process.env.VERBOSE) show(out); done({ code, out }); });
  });
}

// ---------- the client ----------
const acked = [], times = [];
let going = true, tries = 0;
async function writer() {
  let c = null, on = 0;
  for (let v = 1; going; v++) {
    tries++;
    try {
      if (!c) c = await mysql.createConnection({ host: '127.0.0.1', port: P + 6 + on, user: 'root', connectTimeout: 2000 });
      await Promise.race([c.query('INSERT INTO f.t VALUES (?, ?)', [v, `row ${v}`]), wait(5000).then(() => { throw new Error('no answer'); })]);
      acked.push(v);
      times.push(Date.now());
      await wait(3);
    } catch (e) {
      if (c) c.destroy();
      c = null;
      on = 1 - on;
      await wait(10);
    }
  }
  if (c) c.destroy();
}
// The longest time without a confirmed row between two moments.
function pause(a, b) {
  let last = a, most = 0;
  for (const t of times) if (t >= a && t <= b) { most = Math.max(most, t - last); last = t; }
  return Math.max(most, b - last);
}
async function measured(name, f) {
  const a = Date.now(), r = await f(), b = Date.now();
  console.log(`      ${name}: ${((b - a) / 1000).toFixed(1)} s for the command, writes paused for ${pause(a, b)} ms at most`);
  return r;
}

// A new "nadb" that says a version and then does what `serve` says.
function fake(name, version, data, serve) {
  fs.writeFileSync(at(name), `#!/bin/bash\nif [ "$1" = version ]; then echo "nadb ${version} (${arch})"; echo "data ${data}"; exit; fi\n${serve}\n`, { mode: 0o755 });
  return at(name);
}
// It must change nothing: neither the program nor the process.
async function refused(what, i, args, says, how) {
  const was = [pid(i), sha(at(`${i}`, 'nadb'))].join();
  const r = await upgrade(i, args, how);
  say(r.code === 1 && r.out.includes(says) && [pid(i), sha(at(`${i}`, 'nadb'))].join() === was, `${what}: refused, nothing changed`);
  show(r.out.trim().split('\n').pop());
}

if (!process.env.RELEASE_AT) (async () => {
  let server = null;
  try {
    console.log(`      from ${vOld} to ${vNew}, in ${dir}`);
    server = await web();
    make();
    let s = await settled('start');
    let c = await mysql.createConnection({ host: '127.0.0.1', port: P + 6 + leader(s), user: 'root' });
    await c.query('CREATE DATABASE f');
    await c.query('CREATE TABLE f.t (v INT PRIMARY KEY, w VARCHAR(40))');
    c.end().catch(() => {});
    const w = writer();
    await wait(2000);
    const format = execFileSync(NEW, ['version', '--data'], { encoding: 'utf8' }).split('\ndata ')[1].trim();

    // What changes nothing.
    s = await settled('before');
    const lead = leader(s), other = 1 - lead;
    const pids = () => [0, 1, 2].map(pid).join();
    let was = pids();
    let r = await upgrade(2, ['--check']);
    say(r.code === 0 && r.out.includes('is possible now') && pids() === was, '--check on the witness: possible, nothing changed');
    show(r.out);
    await refused('--check on the data node that follows', other, ['--check'], 'first node 2, the witness');
    await refused('the data node before the witness', other, [], 'first node 2, the witness');
    await refused('the Peacekeeper first', lead, [], 'first node 2, the witness');
    await refused('an older version', 2, ['--version', '0.0.9'], 'does not go back');
    await refused('a server whose certificate nobody vouches for', 2, [], 'UnknownIssuer', { trust: false });
    await refused('a release that is not there', 2, ['--version', '99.0.0'], 'no such file');
    await server.damage(true);
    await refused('a damaged download', 2, [], 'is damaged');
    await server.damage(false);
    ctl('stop', unit(other));
    await refused(`while node ${other} is down`, 2, [], `node ${other} does not answer`);
    ctl('start', unit(other));
    await settled('back');

    // A script that starts nadb: it is not replaced.
    const file = path.join(units, `${unit(2)}.service`), plain = fs.readFileSync(file, 'utf8'), script = at('2', 'start-nadb');
    const restarted = async (text) => { ctl('stop', unit(2)); fs.writeFileSync(file, text); ctl('daemon-reload'); ctl('start', unit(2)); await settled('restarted'); };
    fs.writeFileSync(script, `#!/bin/bash\nexec ${at('2', 'nadb')} "$@"\n`, { mode: 0o755 });
    const text = sha(script);
    await restarted(plain.replace(/ExecStart=\S+/, `ExecStart=${script}`));
    await refused('a service that starts a script, --check', 2, ['--check'], 'is not the program that runs now');
    await refused('a service that starts a script', 2, [], 'is not the program that runs now');
    say(sha(script) === text && !fs.existsSync(`${script}.old`), 'the script is as it was');
    await restarted(plain);
    // Sums that are there and cannot be read.
    fs.mkdirSync(at('brought', 'SHA256SUMS'), { recursive: true });
    fs.copyFileSync(NEW, at('brought', 'nadb'));
    await refused('--file with a SHA256SUMS that cannot be read', 2, ['--file', at('brought', 'nadb')], 'cannot be read');

    // New programs that do not start.
    r = await measured('a program that ends at once', () => upgrade(2, ['--file', fake('ends', vNew, format, 'echo "no such library" >&2; exit 1')]));
    s = await settled('led back');
    say(r.code === 1 && r.out.includes('changed nothing in the data folder') && sha(at('2', 'nadb')) === sha(OLD), 'a new program that does not start: back to the old one');
    show(r.out);
    r = await upgrade(2, ['--file', fake('writes', vNew, format, `echo x > ${at('2', 'data')}/other; exit 1`)]);
    s = await settled('led back');
    say(r.code === 1 && r.out.includes('in the same format') && sha(at('2', 'nadb')) === sha(OLD), 'one that wrote something in the same format: back to the old one');
    r = await upgrade(2, ['--file', fake('format', vNew, `2 ${format}`, `echo y > ${at('2', 'data')}/other; exit 1`)]);
    say(r.code === 1 && r.out.includes('going back is NOT safe') && pid(2) === '0' && sha(at('2', 'nadb')) === sha(at('format')), 'one that wrote something in another format: not back, the node stays stopped');
    show(r.out.trim().split('\n').pop());
    // (Here it is known what was written: nothing of nadb's.)
    fs.rmSync(at('2', 'data', 'other'));
    fs.renameSync(at('2', 'nadb.old'), at('2', 'nadb'));
    // The same with the log behind a link to another place.
    fs.renameSync(at('2', 'data', 'wal'), at('2', 'far'));
    fs.symlinkSync(at('2', 'far'), at('2', 'data', 'wal'));
    ctl('start', unit(2));
    await settled('with a link');
    r = await upgrade(2, ['--file', fake('format', vNew, `2 ${format}`, `echo y > ${at('2', 'far')}/other; exit 1`)]);
    say(r.code === 1 && r.out.includes('going back is NOT safe') && pid(2) === '0', 'and one that wrote behind a link: not back either');
    if (pid(2) !== '0') ctl('stop', unit(2));
    fs.rmSync(at('2', 'far', 'other'));
    fs.unlinkSync(at('2', 'data', 'wal'));
    fs.renameSync(at('2', 'far'), at('2', 'data', 'wal'));
    fs.copyFileSync(OLD, at('2', 'was'));
    fs.chmodSync(at('2', 'was'), 0o755);
    fs.renameSync(at('2', 'was'), at('2', 'nadb'));
    ctl('start', unit(2));
    await settled('by hand');

    // The upgrade itself.
    const step = async (i, name, how) => {
      const before = await settled(name);
      r = await measured(`${name} (node ${i})`, () => upgrade(i, [], how));
      say(r.code === 0 && r.out.includes('All is well') && sha(at(`${i}`, 'nadb')) === sha(NEW) && sha(at(`${i}`, 'nadb.old')) === sha(OLD), `${name}: upgraded`);
      show(r.out);
      return before;
    };
    await step(2, 'the witness', { first: '--upgrade' });
    await step(1 - leader(await settled('next')), 'the data node that follows');
    const last = leader(await settled('last'));
    if (sha(at(`${last}`, 'nadb')) === sha(OLD)) {
      r = await measured('the Peacekeeper, with a program that ends at once', () => upgrade(last, ['--file', at('ends')]));
      say(r.code === 1 && r.out.includes('changed nothing in the data folder') && sha(at(`${last}`, 'nadb')) === sha(OLD), 'the Peacekeeper with a program that does not start: back to the old one');
      // It led again only by chance: give it the lead, to measure that step.
      for (let n = 0; n < 5 && leader(await settled('lead')) !== last; n++) {
        ctl('restart', unit(1 - last));
        await wait(1500);
      }
    }
    s = await settled('last');
    say(leader(s) === last, `node ${last} leads and is the last with the old version`);
    await step(last, 'the Peacekeeper');
    say(r.out.includes('Every node runs'), 'and says that all are done');
    was = pids();
    r = await upgrade(last, [], { bin: at(`${last}`, 'nadb') });
    say(r.code === 0 && r.out.includes('already') && pids() === was, "again, with the node's own program: nothing to do");

    // Every confirmed row.
    await wait(1000);
    going = false;
    await w;
    await settled('end');
    for (const i of [0, 1]) {
      c = await mysql.createConnection({ host: '127.0.0.1', port: P + 6 + i, user: 'root' });
      const [rows] = await c.query('SELECT v, w FROM f.t');
      const have = new Map(rows.map((x) => [x.v, x.w]));
      const gone = acked.filter((v) => have.get(v) !== `row ${v}`);
      say(gone.length === 0 && acked.length > 1000, `node ${i}: ${acked.length} rows confirmed, ${gone.length} of them missing (${rows.length} there, ${tries - acked.length} tries without an answer)`);
      c.end().catch(() => {});
    }
    const left = fs.readdirSync('/var/tmp').filter((f) => f.startsWith('nadb-upgrade-'));
    say(left.length === 0, 'nothing is left in /var/tmp');
  } catch (e) {
    say(false, e.stack);
  } finally {
    going = false;
    if (server) server.close();
    for (const i of [0, 1, 2]) {
      try { ctl('stop', unit(i)); } catch { /* not there */ }
      try { execFileSync('systemctl', ['--user', 'reset-failed', unit(i)], { stdio: 'ignore' }); } catch { /* it did not fail */ }
      fs.rmSync(path.join(units, `${unit(i)}.service`), { force: true });
    }
    ctl('daemon-reload');
    if (process.env.KEEP) console.log('      kept', dir); else fs.rmSync(dir, { recursive: true, force: true });
    console.log(bad ? `${bad} BAD` : 'all ok');
    process.exit(bad ? 1 : 0);
  }
})();
