// Login with an authenticator on three disposable local data nodes.
// NADB_BIN=... [NADB_OLD=.../0.1.4] node scripts/console-factor.js
'use strict';
const { spawn, execFileSync, spawnSync } = require('node:child_process');
const { createHmac, randomBytes } = require('node:crypto');
const { once } = require('node:events');
const assert = require('node:assert/strict');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path'), https = require('node:https');
const sleep = ms => new Promise(done => setTimeout(done, ms));
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-factor-'));
const bin = process.env.NADB_BIN, old = process.env.NADB_OLD;
const p = Number(process.env.DRILL_PORT || 26430), ids = [0, 1, 2], nodes = [];
const env = { ...process.env, NADB_TLS: '', NADB_KEY_FILE: dir + '/key',
  NADB_CLUSTER: ids.map(i => `${i}=D@127.0.0.1:${p+i}:${p+10+i}`).join(',') };
const user = 'root', password = randomBytes(18).toString('hex');

function start(i, binary, fresh) {
  const args = ['serve', ...(fresh ? ['--new-cluster'] : []), '--id', i, '--dir', dir + '/' + i,
    '--http', '127.0.0.1:' + (p+20+i), '--mysql', '127.0.0.1:' + (p+30+i)];
  if (binary === bin) args.push('--no-update-check');
  const log = fs.openSync(dir + '/' + i + '.log', 'a');
  nodes[i] = spawn(binary, args.map(String), { env, stdio: ['ignore', 'ignore', log] });
  fs.closeSync(log);
}
async function stop(i, signal = 'SIGTERM') {
  const n = nodes[i];
  if (n && n.exitCode == null && !n.signalCode) {
    const done = once(n, 'exit');
    n.kill(signal);
    await done;
  }
}
function mysql(i, sql, pw = password) {
  return spawnSync('mysql', ['--no-defaults', '--ssl-mode=REQUIRED', '-h127.0.0.1', '-P' + (p+30+i), '-u' + user],
    { input: sql, timeout: 5000, env: { ...process.env, MYSQL_PWD: pw } });
}
async function until(f) {
  for (let n = 0; n < 80; n++) {
    const result = await f();
    if (result) return result;
    await sleep(200);
  }
  throw Error('timed out waiting for local cluster');
}
function request(i, api, body, token) {
  return new Promise(resolve => {
    const req = https.request({ hostname: '127.0.0.1', port: p+20+i, path: '/api/' + api, rejectUnauthorized: false,
      method: body ? 'POST' : 'GET', agent: false, headers: { 'Content-Type': 'application/json', ...(token ? { Authorization: 'Bearer ' + token } : {}) } }, res => {
      let data = '';
      res.on('data', part => { data += part; });
      res.on('end', () => { try { resolve(JSON.parse(data)); } catch { resolve({error:'json'}); } });
    });
    req.on('error', () => resolve({error:'connection'}));
    req.setTimeout(9000, () => req.destroy());
    req.end(body ? JSON.stringify(body) : undefined);
  });
}
const login = (i, code) => request(i, 'login', { user, password, code });
function otp(secret, step) {
  let bits = '';
  for (const c of secret) bits += 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'.indexOf(c).toString(2).padStart(5, '0');
  const seed = Buffer.from(bits.match(/.{8}/g).map(x => parseInt(x, 2)));
  const t = Buffer.alloc(8);
  t.writeBigUInt64BE(BigInt(step));
  const h = createHmac('sha1', seed).update(t).digest();
  return String((h.readUInt32BE(h[19] & 15) & 0x7fffffff) % 1000000).padStart(6, '0');
}
async function test() {
  execFileSync(bin, ['key', 'new', dir + '/key']);
  for (const i of ids) start(i, bin, true);
  await until(() => mysql(0, '', '').status === 0);
  assert.equal(mysql(0, "CREATE USER root IDENTIFIED BY '" + password + "'", '').status, 0);
  const token = await until(async () => (await login(0)).token);
  const enrol = (i, data) => request(i, 'factor', data, token);
  assert.equal((await request(0, 'factor', { password })).error, 'login');
  assert.equal((await enrol(1, {password: ''})).error, 'denied');
  const setup = await enrol(0, { password });
  assert.ok(setup.secret && setup.qr && setup.ticket, setup.error);
  assert.equal((await enrol(1, {ticket: setup.ticket, code: 'wrong'})).error, 'code');
  if (Date.now() % 30000 > 24000) await sleep(6100);
  const step = Math.floor(Date.now() / 30000);
  const confirmed = await enrol(1, {ticket: setup.ticket, code: otp(setup.secret, step-1)});
  assert.ok(confirmed.ok, confirmed.error);
  assert.equal(new Set(confirmed.recovery).size, 10);
  console.log('Setup confirmed on another node');
  assert.equal((await login(1)).error, 'code');
  assert.equal((await login(2, otp(setup.secret, step-1))).error, 'code');
  assert.equal((await enrol(0, {password})).error, 'ended');
  assert.equal(mysql(0, 'SET PASSWORD = ' + "'" + password + "'").status, 0);
  assert.equal(mysql(1, '').status, 0);
  assert.equal((await login(1)).error, 'code');
  const code = otp(setup.secret, step);
  const accepted = await login(0, code);
  assert.ok(accepted.token, accepted.error);
  const status = await Promise.all(ids.map(i => request(i, 'status', null, accepted.token)));
  const leader = status.findIndex(s => s.role === 'peacekeeper');
  assert.ok(leader >= 0);
  await stop(leader, 'SIGKILL');
  const [a,b] = ids.filter(i => i !== leader);
  await until(async () => (await request(a, 'status', null, accepted.token)).role === 'peacekeeper' ||
    (await request(b, 'status', null, accepted.token)).role === 'peacekeeper');
  const replay = await login(b, code);
  assert.equal(replay.error, 'code');
  console.log('A committed step stays spent after losing the Peacekeeper');
  const first = await Promise.all([login(a, confirmed.recovery[0]), login(b, confirmed.recovery[0])]);
  assert.equal(first.filter(r => r.ok).length, 1);
  assert.equal((await login(a, confirmed.recovery[0])).error, 'code');
  console.log('Concurrent recovery uses succeeded exactly once');
  for (const i of ids) {
    const log = fs.readFileSync(dir + '/' + i + '.log');
    for (const s of [setup.secret, ...confirmed.recovery]) assert.ok(!log.includes(s));
  }
  await stop(b);
  assert.ok(!(await login(a, confirmed.recovery[1])).token);
  await stop(a);
  console.log('No quorum refuses login');
  if (old) {
    for (const i of ids) start(i, old, false);
    await until(async () => (await login(a)).error === 'denied');
    assert.notEqual(mysql(b, '').status, 0);
    assert.equal((await login(b)).error, 'denied');
    console.log('0.1.4 refuses the marked account on HTTP and MySQL');
  }
}
test().catch(e => { console.error(e.message, e.stack.split('\n').find(x => x.includes('at test'))); process.exitCode = 1; })
  .finally(async () => { await Promise.all(ids.map(i => stop(i, 'SIGKILL'))); fs.rmSync(dir, {recursive: true, force: true}); });
