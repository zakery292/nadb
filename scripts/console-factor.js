// Login with an authenticator on three disposable local data nodes.
// NADB_BIN=... [NADB_OLD=.../0.1.4] node scripts/console-factor.js
'use strict';
const { spawn, execFileSync, spawnSync } = require('node:child_process');
const { randomBytes } = require('node:crypto');
const { once } = require('node:events');
const assert = require('node:assert/strict');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path'), https = require('node:https');
const sleep = ms => new Promise(done => setTimeout(done, ms));
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-factor-'));
const bin = process.env.NADB_BIN, old = process.env.NADB_OLD;
const ids = [0, 1, 2], nodes = [];
// Two runs at a time, or nodes left by one that was killed, had the same
// ports: these nodes ended at once, the other ones answered, and it looked
// like a cluster that does not start. So: ports that nobody has now (below
// those the system gives to connections), and a node that ends says why.
const p = Number(process.env.DRILL_PORT) || freePorts();
function freePorts() {
  const look = `const net = require('node:net'); (async () => {
    for (;;) {
      const p = 20000 + 50 * Math.floor(Math.random() * 240), open = [];
      const free = await Promise.all([0,1,2,10,11,12,20,21,22,30,31,32].map(n => new Promise(yes => {
        const s = net.createServer().once('error', () => yes(false)).listen(p + n, '127.0.0.1', () => yes(true)); open.push(s); })));
      open.forEach(s => s.close());
      if (free.every(Boolean)) return console.log(p);
    } })()`;
  return Number(execFileSync(process.execPath, ['-e', look], { encoding: 'utf8' }));
}
for (const s of ['SIGTERM', 'SIGINT', 'SIGHUP']) process.on(s, () => {
  nodes.forEach(n => n.kill('SIGKILL'));
  fs.rmSync(dir, { recursive: true, force: true });
  process.exit(1);
});
const env = { ...process.env, NADB_TLS: '', NADB_KEY_FILE: dir + '/key',
  NADB_CLUSTER: ids.map(i => `${i}=D@127.0.0.1:${p+i}:${p+10+i}`).join(',') };
const user = 'root', password = randomBytes(18).toString('hex');

function start(i, binary, fresh, extra = []) {
  const args = ['serve', ...extra, ...(fresh ? ['--new-cluster'] : []), '--id', i, '--dir', dir + '/' + i,
    '--http', '127.0.0.1:' + (p+20+i), '--mysql', '127.0.0.1:' + (p+30+i)];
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
function mysql(i, sql, pw = password, name = user) {
  return spawnSync('mysql', ['--no-defaults', '--ssl-mode=REQUIRED', '-h127.0.0.1', '-P' + (p+30+i), '-u' + name],
    { input: sql, timeout: 5000, env: { ...process.env, MYSQL_PWD: pw } });
}
async function until(f) {
  for (let n = 0; n < 80; n++) {
    const result = await f();
    if (result) return result;
    const ended = ids.find(i => nodes[i]?.exitCode > 0);
    if (ended !== undefined) throw Error(`node ${ended} ended: ${fs.readFileSync(`${dir}/${ended}.log`, 'utf8').trim().split('\n').pop()}`);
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
      res.on('end', () => { try { resolve({...JSON.parse(data), httpStatus:res.statusCode}); } catch { resolve({error:'json'}); } });
    });
    req.on('error', () => resolve({error:'connection'}));
    req.setTimeout(9000, () => req.destroy());
    req.end(body ? JSON.stringify(body) : undefined);
  });
}
const login = (i, code) => request(i, 'login', { user, password, code });
const otp = require('./console-otp');
// Optional real browser. Mask the private parts before taking any pictures.
async function browserLogin() {
  const { chromium } = require('playwright-core');
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true });
    const errors = [];
    page.on('pageerror', () => errors.push('page error'));
    page.setDefaultTimeout(12000);
    const dialog = page.getByRole('dialog');
    const pictures = async name => {
      for (const width of [1600, 360]) {
        await page.setViewportSize({ width, height: 960 });
        assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
        if (await dialog.isVisible()) assert(await dialog.evaluate(d => d.scrollWidth <= d.clientWidth));
        if (process.env.SCREENSHOTS) await (await dialog.isVisible() ? dialog : page.locator('.login')).screenshot({
          path: path.join(process.env.SCREENSHOTS, name + '-' + width + '.png'),
          mask: [page.locator('canvas, dialog code, .login h2')], maskColor: '#66788a',
        });
      }
    };
    await page.goto('https://127.0.0.1:' + (p+20) + '/#/access/me');
    const signIn = async code => {
      await page.locator('#login-user').fill('operator');
      await page.locator('#login-password').fill(password);
      await page.locator('#login-code').fill(code);
      await page.locator('#login-code').press('Enter');
    };
    await page.locator('#login-code').waitFor();
    await pictures('login');
    await signIn('');
    const setup = page.getByRole('button', {name: 'Set up authenticator…'});
    await setup.waitFor();
    assert.equal(await page.getByText('Change my password…').count(), 0);
    await setup.press('Enter');
    await page.keyboard.press('Escape');
    await dialog.waitFor({state: 'hidden'});
    await setup.press('Enter');
    const input = dialog.locator('input');
    await input.fill(password);
    await input.press('Enter');
    await dialog.locator('canvas').waitFor();
    const seed = await dialog.locator('code').innerText();
    assert.equal(seed.length, 32);
    await pictures('setup');
    await input.fill(otp(seed, Math.floor(Date.now() / 30000)));
    await input.press('Enter');
    await dialog.getByText('Save these recovery codes').waitFor();
    await page.waitForTimeout(2100);
    const codes = await dialog.locator('li code').allTextContents();
    assert.equal(new Set(codes).size, 10);
    assert(await page.evaluate(() => !sessionStorage['nadb.console.login']));
    const saved = await page.evaluate(() => JSON.stringify([sessionStorage,localStorage]));
    assert([password,seed,...codes].every(value => !saved.includes(value)));
    await pictures('recovery');
    await dialog.getByRole('button').press('Enter');
    await signIn(codes[0].toLowerCase().replace(/(.{4})/g, '$1 '));
    await page.getByText(/Authenticator codes are on/).waitFor();
    assert.equal(await setup.count(), 0);
    const replace = page.getByRole('button', { name: 'Change authenticator…' });
    await replace.press('Enter');
    await input.fill(password);
    await input.press('Enter');
    await dialog.locator('canvas').waitFor();
    const next = await dialog.locator('code').innerText();
    assert(next !== seed);
    await input.fill(otp(next, Math.floor(Date.now() / 30000)));
    await input.press('Enter');
    const approve = page.locator('dialog.approval');
    await approve.waitFor();
    assert(await approve.locator('#approve-code').evaluate(i => document.activeElement === i));
    for (const width of [1600, 360]) {
      await page.setViewportSize({width, height: 960});
      assert(await approve.evaluate(d => d.scrollWidth <= d.clientWidth));
      if (process.env.SCREENSHOTS) await approve.screenshot({path: path.join(process.env.SCREENSHOTS, 'approval-' + width + '.png')});
    }
    await approve.locator('input').fill(otp(seed, Math.floor(Date.now() / 30000) + 1));
    await page.keyboard.press('Enter');
    await dialog.getByText('Save these recovery codes').waitFor();
    const updated = await dialog.locator('li code').allTextContents();
    assert.equal(updated.length, 10);
    assert(updated.every(code => !codes.includes(code)));
    await dialog.getByRole('button').press('Enter');
    await signIn(updated[0]);
    await replace.waitFor();
    console.log('Replacement required both the new and old authenticator');
    assert.deepEqual(errors, []);
    console.log('Browser confirmed setup and recovery on the node certificate');
  } finally { await browser.close(); }
}

// The disposable monitoring account first authenticates with a majority.
function metrics(i) {
  return new Promise((resolve, reject) => {
    const req = https.get({hostname:'127.0.0.1', port:p+20+i, path:'/metrics',
      rejectUnauthorized:false, auth:'maint:' + password}, res => {
      res.resume();
      res.on('end', () => resolve(res.statusCode));
    });
    req.on('error', reject);
    req.setTimeout(9000, () => req.destroy());
  });
}

async function test() {
  execFileSync(bin, ['key', 'new', dir + '/key']);
  for (const i of ids) start(i, bin, true);
  await until(() => mysql(0, '', '').status === 0);
  assert.equal(mysql(0, "CREATE USER root IDENTIFIED BY '" + password + "'", '').status, 0);
  if (process.env.CHROMIUM) {
    assert.equal(mysql(0, "CREATE USER operator IDENTIFIED BY '" + password + "'").status, 0);
    await browserLogin();
    assert.equal(mysql(0, 'DROP USER operator').status, 0);
    await until(() => ids.some(i => fs.readFileSync(dir + '/' + i + '.log', 'utf8').includes('console factor removed from "operator"')));
  }
  if (old) {
    const admin = mysql(0, "CREATE USER maint IDENTIFIED BY '" + password + "'; GRANT CREATE USER ON *.* TO maint");
    assert.equal(admin.status, 0);
  }
  const token = await until(async () => (await login(0)).token);
  if (process.geteuid?.() !== 0) {
    const config = dir + '/test.conf';
    fs.writeFileSync(config, 'cluster = ' + env.NADB_CLUSTER + '\nkey-file = ' + dir + '/key\n');
    const result = spawnSync(bin, ['login', 'reset', user, '--config', config], {timeout: 3000});
    assert.notEqual(result.status, 0);
    assert(String(result.stderr).includes('run nadb login as root'));
  }
  const inaccessible = await request(0, 'access', {}, token);
  assert.equal(inaccessible.error, 'factor_required', 'no changes without a factor');
  const enrol = (i, data) => request(i, 'factor', data, token);
  assert.equal((await request(0, 'factor', { password })).error, 'login');
  assert.equal((await enrol(1, {password: ''})).error, 'denied');
  if (old) {
    const roles = await Promise.all(ids.map(i => request(i, 'status', null, token)));
    const other = roles.findIndex((r, i) => i > 0 && r.role === 'follower');
    assert.ok(other > 0);
    await stop(other);
    start(other, old, false);
    await until(async () => (await request(other, 'status', null, token)).ok);
    await sleep(1200);
    assert.equal((await enrol(0, { password })).error, 'versions');
    console.log('Setup waits for the last older follower');
    await stop(other);
    start(other, bin, false);
    await until(async () => (await request(other, 'status', null, token)).ok);
  }
  const setup = await until(async () => {
    const r = await enrol(0, { password });
    return r.error === 'versions' ? null : r;
  });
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
  assert.equal(accepted.wrong_codes, 0);
  assert.equal((await request(0, 'access', null, accepted.token)).me.factor, true);
  const action = JSON.stringify({sql: 'CREATE ROLE reporting'});
  const approve = body => request(0, 'access', body, accepted.token);
  const { ticket } = await approve({ action });
  assert.ok(ticket);
  assert.equal((await approve({action: action + ' ', ticket, code: '000000'})).error, 'approval');
  assert.equal((await approve({action, ticket, code})).error, 'code');
  assert(fs.readFileSync(dir + '/0.log', 'utf8').includes('console code refused for "root"'), 'approval refusal logged');
  const fresh = otp(setup.secret, step + 1);
  assert.equal((await approve({action, ticket, code: fresh})).error, 'approval');
  const again = await approve({action});
  assert.ok(again.ticket);
  const approved = await approve({action, ticket: again.ticket, code: fresh});
  assert.ok(approved.ok, approved.error);
  assert.equal((await approve({action, ticket: again.ticket, code: fresh})).error, 'approval');
  console.log('Only the exact action ran with a fresh code, once');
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
  assert.equal(first.find(r => r.ok).wrong_codes, 1);
  assert.equal((await login(a, confirmed.recovery[0])).error, 'code');
  console.log('Concurrent recovery uses succeeded exactly once');
  const both = await Promise.all([login(a, confirmed.recovery[2]), login(b, confirmed.recovery[3])]);
  assert.ok(both.every(r => r.ok), 'two different recovery codes can both be spent');
  const events = ids.map(i => fs.readFileSync(dir + '/' + i + '.log', 'utf8')).join();
  for (const event of ['console factor set up', 'recovery code used', 'console code refused']) assert(events.includes(event));
  if (process.env.CHROMIUM) assert.ok(events.includes('console factor replaced'));
  for (const i of ids) {
    const log = fs.readFileSync(dir + '/' + i + '.log');
    for (const s of [setup.secret, ...confirmed.recovery]) assert.ok(!log.includes(s));
  }
  if (old) assert.equal(await metrics(a), 200);
  await stop(b);
  const offline = await login(a, confirmed.recovery[1]);
  const attempts = [offline];
  if (old) attempts.push(await request(a, 'login', {user:'maint', password}));
  for (const answer of attempts) {
    assert.equal(answer.httpStatus, 503);
    assert.ok(!answer.token);
    assert.match(answer.detail, /Peacekeeper.*nadb status/);
  }
  assert.ok((await request(a, 'status', null, accepted.token)).ok);
  if (old) assert.equal(await metrics(a), 200);
  await stop(a);
  console.log('No quorum refuses new login and keeps status and monitoring available');
  if (old) {
    for (const i of ids) start(i, old, false);
    await until(async () => (await login(a)).error === 'denied');
    assert.notEqual(mysql(b, '').status, 0);
    assert.equal((await login(b)).error, 'denied');
    const current = await until(async () => {
      const login = await request(a, 'login', {user: 'maint', password});
      if (!login.token) return;
      const states = await Promise.all(ids.map(i => request(i, 'status', null, login.token)));
      return states.find(s => s.role === 'peacekeeper');
    });
    const change = mysql(current.node, "ALTER USER root IDENTIFIED BY '" + password + "'", password, 'maint');
    assert.notEqual(change.status, 0);
    assert.ok(/nadb_console_mark|check constraint/i.test(String(change.stderr)), 'old password change refused by the console marker check');
    assert.equal((await login(current.node)).error, 'denied');
    console.log('0.1.4 refuses the marked account on HTTP and MySQL');
  }
}
module.exports = { dir, bin, p, ids, nodes, env, user, password, start, stop, mysql, until, request, login, otp, sleep };
if (require.main === module) test().catch(e => { console.error(e.message, e.stack.split('\n').find(x => x.includes('at test'))); process.exitCode = 1; })
  .finally(async () => { await Promise.all(ids.map(i => stop(i, 'SIGKILL'))); fs.rmSync(dir, {recursive: true, force: true}); });
