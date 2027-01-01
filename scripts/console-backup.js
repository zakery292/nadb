// Console backups, entirely on an isolated three-node cluster.
// NADB_BIN=... node scripts/console-backup.js, optionally with CHROMIUM.
'use strict';
const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const { randomBytes } = require('node:crypto');
const fs = require('node:fs'), path = require('node:path'), https = require('node:https');
const { dir, bin, p, ids, nodes, env, password, start, stop, mysql, until, request, login, otp, sleep } = require('./console-factor');
const folder = i => path.join(dir, 'backups-' + i);
function boot(i, fresh) {
  const file = path.join(dir, 'node-' + i + '.conf');
  if (fresh) {
    fs.mkdirSync(folder(i), {mode: 0o700});
    fs.writeFileSync(file, i < 2 ? 'console-backup-dir = ' + folder(i) + '\n' : '');
  }
  start(i, bin, fresh, ['--config', file]);
}
async function turn(i, token) {
  return new Promise((resolve, reject) => {
    https.get({hostname: '127.0.0.1', port: p+20+i, path: '/metrics', rejectUnauthorized: false,
      headers: {Authorization: 'Bearer ' + token}}, r => {
      let text = '';
      r.on('data', b => { text += b; });
      r.on('end', () => {
        const m = text.match(/^nadb_loop_longest_turn_seconds ([0-9.e+-]+)/m);
        if (m) resolve(Number(m[1]) * 1000); else reject(Error('no turn measurement'));
      });
    }).on('error', reject);
  });
}

async function test() {
  execFileSync(bin, ['key', 'new', dir + '/key']);
  for (const i of ids) boot(i, true);
  await until(() => mysql(0, '', '').status === 0);
  assert.equal(mysql(0, "CREATE USER root IDENTIFIED BY '" + password + "'", '').status, 0);
  const before = await until(async () => (await login(0)).token);
  assert.equal((await request(0, 'backup')).error, 'login');
  assert.equal((await request(0, 'backup', null, before)).error, 'factor_required');
  assert.equal((await request(0, 'backup', {action:'backup'}, before)).error, 'factor_required');
  assert.equal(mysql(0, "CREATE USER reader IDENTIFIED BY '" + password + "'; GRANT SELECT ON *.* TO reader").status, 0);
  const reader = await request(0, 'login', {user:'reader',password});
  assert.ok(reader.token);
  assert.equal((await request(0, 'backup', null, reader.token)).error, 'denied');
  const setup = await request(0, 'factor', {password}, before);
  assert.ok(setup.ticket, setup.error);
  if (Date.now() % 30000 > 24000) await sleep(6100);
  let step = Math.floor(Date.now()/30000)-1;
  const enabled = await request(0, 'factor', {ticket:setup.ticket,code:otp(setup.secret,step)}, before);
  assert.ok(enabled.ok, enabled.error);
  const token = (await login(0,enabled.recovery[0])).token;
  assert.ok(token);
  const list = i => request(i,'backup',null,token);
  const status = i => request(i,'status',null,token);
  assert.equal((await list(2)).error, 'disabled');
  assert.equal((await request(0,'backup',{action:'elsewhere'},token)).error,'action');
  const ready = async i => until(async () => { const r = await list(i); return r.ok && !r.busy && r; });
  await ready(0);
  await ready(1);
  console.log('Off without a folder, login and factor required, SELECT alone cannot copy');
  // Large values from the existing backup drill, enough to observe the copy.
  assert.equal(mysql(0, 'CREATE DATABASE drill; CREATE TABLE drill.big (id INT PRIMARY KEY, v LONGBLOB)').status, 0);
  for (let n=1; n<=8; n++) {
    const sql = "INSERT INTO drill.big VALUES (" + n + ", x'" + randomBytes(512*1024).toString('hex') + "')";
    assert.equal(mysql(0,sql).status, 0);
  }
  const roles = await Promise.all(ids.map(status));
  const leader = roles.findIndex(s => s.role === 'peacekeeper');
  const worker = leader === 0 ? 1 : 0, other = 1-worker;
  const measure = async label => console.log(label, 'longest loop turn (ms), nodes 0–2', await Promise.all(ids.map(i => turn(i,token))));
  const fresh = async () => {
    while (step > Math.floor(Date.now()/30000)) await sleep(300);
    step = Math.max(step+1, Math.floor(Date.now()/30000));
    return otp(setup.secret,step);
  };
  const run = async i => {
    const action = 'backup';
    const first = await request(i,'backup',{action},token);
    assert.ok(first.ticket, first.error);
    return request(i,'backup',{action, ticket:first.ticket,code:await fresh()},token);
  };
  // Allow the rolling longest-turn gauge to forget the fixture inserts.
  if (process.env.MEASURE) await sleep(62000);
  await measure('before');
  const started = await run(worker);
  assert.ok(started.ok,started.error);
  const completed = await ready(worker);
  assert.equal(completed.files.length,1,completed.message);
  const file = completed.files[0];
  assert.ok(file.verified && file.size > 4000000 && file.time > 0);
  const saved = path.join(folder(worker),file.name);
  assert.equal(fs.statSync(saved).mode & 0o777,0o600);
  execFileSync(bin, ['backup','verify',saved], {env,stdio:'ignore'});
  await measure('after copy and verify');
  console.log('The CLI verified the console file.', file.size, 'bytes');
  if (process.env.CHROMIUM) await pictures(worker, enabled.recovery[1]);
  // Pause the owner as soon as its scratch file appears, leaving the
  // majority available for the competing request.
  let paused = false;
  const watch = fs.watch(folder(worker), (_,name) => {
    if (!paused && name?.endsWith('.part')) { paused = true; nodes[worker].kill('SIGSTOP'); }
  });
  try {
    const attempt = run(worker);
    await until(() => paused);
    const remote = await list(other);
    assert.equal(remote.owner,worker);
    assert(remote.since > 0 && remote.id.startsWith(worker + '-'));
    if (process.geteuid?.() !== 0) {
      const result = require('node:child_process').spawnSync(bin, ['backup','clear-job',remote.id,'--config',dir + '/node-' + worker + '.conf'],{env});
      assert.notEqual(result.status,0);
      assert(String(result.stderr).includes('as root'));
    }
    assert.equal((await run(other)).error,'busy');
    await stop(leader,'SIGKILL');
    nodes[worker].kill('SIGCONT');
    await attempt;
    await until(async () => (await status(worker)).role === 'peacekeeper' ||
        (await status(ids.find(i => i !== leader && i !== worker))).role === 'peacekeeper');
    boot(leader,false);
    await until(async () => (await status(leader)).ok);
    await ready(worker);
    console.log('One job across nodes and the owner released it through an election');
  } finally { watch.close(); }
  const kill = fs.watch(folder(worker), (_,name) => {
    if (name?.endsWith('.part')) nodes[worker].kill('SIGKILL');
  });
  try {
    await run(worker);
    await until(() => nodes[worker].signalCode);
    await until(async () => (await list(other)).owner === worker);
    fs.writeFileSync(dir + '/node-' + worker + '.conf', '');
    boot(worker,false);
    await ready(other);
    await until(async () => (await list(worker)).error === 'disabled');
    console.log('Restarting the owner cleared the interrupted job');
  } finally { kill.close(); }
}
async function pictures(i, code) {
  const browser = await require('playwright-core').chromium.launch({executablePath:process.env.CHROMIUM});
  try {
    const page = await browser.newPage({ignoreHTTPSErrors:true});
    page.setDefaultTimeout(12000);
    await page.goto('https://127.0.0.1:' + (p+20+i) + '/#/backups');
    await page.locator('#login-user').fill('root');
    await page.locator('#login-password').fill(password);
    await page.locator('#login-code').fill(code);
    await page.locator('#login-code').press('Enter');
    const box = page.locator('#screen-backups');
    await box.locator('tbody tr').first().waitFor();
    assert.equal(await box.locator('a').count(),0);
    for (const width of [1600,360]) {
      await page.setViewportSize({width,height:940});
      assert(await box.evaluate(b => b.scrollWidth <= b.clientWidth));
      if (process.env.SCREENSHOTS) await box.screenshot({path:path.join(process.env.SCREENSHOTS,'backup-'+width+'.png')});
    }
    await box.getByRole('button',{name:'Make a backup'}).press('Enter');
    await page.getByRole('dialog').waitFor();
    await page.keyboard.press('Escape');
    await page.getByRole('dialog').waitFor({state:'hidden'});
    console.log('Keyboard approval and cancel, wide and narrow list without links');
    // A change of Peacekeeper: the page says it, and looks again by itself.
    await page.route('**/api/backup', r => r.fulfill({status:503,contentType:'application/json',
      body:JSON.stringify({ok:false,error:'unavailable',detail:'No answer from the Peacekeeper.'})}), {times:1});
    await box.getByRole('button',{name:'Refresh'}).click();
    await box.getByText('No answer from the Peacekeeper.').waitFor();
    await box.locator('tbody tr').first().waitFor();
    console.log('The page recovered from a change of Peacekeeper without a click');
    // Something in the way: said, and no start is offered.
    await page.route('**/api/backup', async r => { const a = await r.fetch(); await r.fulfill({response:a,json:{...await a.json(),hindrance:'Not on this disk.'}}); }, {times:1});
    await box.getByRole('button',{name:'Refresh'}).click();
    await box.getByText('Not on this disk.').waitFor();
    assert(await box.getByRole('button',{name:'Make a backup'}).isDisabled());
    assert(await box.locator('tbody tr').count() > 0);
  } finally { await browser.close(); }
}
test().catch(e => { console.error(e.message, e.stack.split('\n').find(x => x.includes('at test'))); process.exitCode=1; })
  .finally(async () => { await Promise.all(ids.map(i => stop(i,'SIGKILL'))); fs.rmSync(dir,{recursive:true,force:true}); });
