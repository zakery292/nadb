// Browser checks with different versions of /api/status. No network or cluster.
// Set CHROMIUM to a headless Chromium and install playwright-core outside the repo
// (NODE_PATH). Optional SCREENSHOTS is an existing folder outside the repo.
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const { chromium } = require('playwright-core');

async function check(browser) {
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  const nodes = ['0.1.3', '0.1.4', undefined].map((version, node) => ({
    ok: true, check_updates: true, cluster_checks: true, read_sql: true, node, version, kind: node === 2 ? 'witness' : 'data',
    role: ['peacekeeper', 'follower', 'witness'][node], term: 5, leader: 0,
    last: 4260, flushed: 4260, commit: 4260, applied: 4260, tables: 0,
    table_bytes: 0, mem_bytes: 0, checkpoint: 0, horizon: 0, steps: [],
    peers: node ? [] : [1, 2].map(id => ({ id, received: 4260, flushed: 4260 })),
    sys: { cpu_pct: 2, cores: 4, rss_bytes: 67108864 },
  }));
  delete nodes[2].steps;
  const origins = nodes.map(n => 'https://node-' + n.node + '.test');
  await page.addInitScript(origins => {
    sessionStorage['nadb.console.login'] = JSON.stringify({
      user: 'operator', wrong: location.search === '?attempts' ? 10 : 0, token: 'fixture', until: Date.now() + 60000, base: origins[0], origins,
    });
  }, origins);
  let answer, asks = 0;
  let target, pending, holdReport, follower = false, waitForStop = false;
  const report = { ok: true, warnings: [] };
  await page.route('**/*', route => {
    const { origin, pathname } = new URL(route.request().url());
    const i = origins.indexOf(origin);
    if (i < 0) { errors.push('unexpected request ' + origin); return route.abort(); }
    if (pathname === '/api/updates') {
      asks++;
      assert.equal(origin, origins[0]);
      assert.equal(route.request().method(), 'POST');
      assert.deepEqual(route.request().postDataJSON(), {});
      assert.equal(route.request().headers().authorization, 'Bearer fixture');
      return route.fulfill({ json: answer });
    }
    if (pathname === '/api/cluster') {
      if (holdReport) { holdReport(route); return; }
      target = new URL(route.request().url()).searchParams.get('to');
      return route.fulfill({ json: report });
    }
    if (pathname === '/api/sql') {
      assert.equal(origin, origins[0]);
      assert.equal(route.request().method(), 'POST');
      assert.equal(route.request().postDataJSON().sql, 'SELECT id, n FROM shop.items');
      if (follower) return route.fulfill({ json: { ok: false, error: 'not_leader' } });
      if (waitForStop) {
        pending = route;
        return;
      }
      return route.fulfill({ json: { ok: true, ms: 2, columns: ['id', 'n'],
        rows: [['1', 'a real row'], ['2', '<b>sample</b>'], ['3', null]] } });
    }
    if (pathname === '/api/sql/stop') {
      assert.equal(route.request().postDataJSON().id, pending.request().postDataJSON().id);
      pending.fulfill({ json: { ok: false, detail: 'Query stopped.' } });
      return route.fulfill({ json: { ok: true, found: true } });
    }
    if (pathname === '/api/status') return route.fulfill({
      json: nodes[i], headers: { 'Access-Control-Allow-Origin': '*' },
    });
    if (pathname.startsWith('/api/')) return route.fulfill({ json: { ok: true, tables: [] } });
    return route.fulfill({ path: path.join(__dirname, '../ui', pathname === '/' ? 'index.html' : pathname) });
  });
  async function screens(name) {
    for (const width of [1600, 360]) {
      await page.setViewportSize({ width, height: width === 360 ? 1040 : 900 });
      if (name.startsWith('checklist')) await page.locator('.checklist').evaluate(e => e.scrollIntoView({ block: 'start' }));
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'fits ' + width);
      if (process.env.SCREENSHOTS) await page.screenshot({ path: path.join(process.env.SCREENSHOTS, name + '-' + width + '.png') });
    }
  }
  await page.goto(origins[0] + '/?nodes=' + origins.slice(1).join(','));
  await page.waitForSelector('.nodes .keeper', { timeout: 5000 });
  assert.deepEqual(await page.locator('.nodes .version').allTextContents(), ['0.1.3', '0.1.4', 'not known']);
  assert.match(await page.innerText('header'), /0\.1\.3.*0\.1\.4/);
  assert.match(await page.title(), /0\.1\.3.*0\.1\.4/);
  assert.match(await page.innerText('main'), /Nodes are running different versions/);
  await screens('versions');
  nodes[1].version = nodes[0].version;
  await page.waitForFunction(() => !document.body.innerText.includes('running different versions'));
  const url = 'https://github.com/example/nadb/releases/tag/v0.1.5';
  const button = page.getByRole('button', { name: 'Check for updates' });
  const link = page.getByRole('link', { name: 'Release notes' });
  const notice = page.locator('#update-note');
  await button.waitFor({ timeout: 3000 });
  await page.waitForTimeout(2200);
  assert.equal(asks, 0, 'ordinary status polls do not ask for releases');
  answer = { ok: true, version: '0.1.5', url };
  await button.focus();
  await button.press('Enter');
  await link.waitFor({ timeout: 3000 });
  assert.equal(await link.getAttribute('href'), url);
  assert((await notice.innerText()).startsWith('nadb 0.1.5 is available. Nodes 0 and 1 run 0.1.3.'));
  await page.keyboard.press('Tab');
  await page.waitForTimeout(1100);
  assert(await link.evaluate(a => a === document.activeElement));
  assert.equal(asks, 1);
  await screens('update');
  const latest = '0.1.10';
  answer = { ok: true, version: latest, url: url.replace('0.1.5', latest) };
  nodes[1].version = '0.1.10-rc.2';
  nodes[2].version = latest;
  await page.getByText('0.1.10-rc.2', { exact: true }).first().waitFor({ timeout: 3000 });
  await button.click();
  await notice.getByText(/nadb 0.1.10 is available/).waitFor({ timeout: 3000 });
  assert.equal(await notice.locator('a').count(), 1);
  assert((await notice.innerText()).includes('Node 0 runs 0.1.3. Node 1 runs 0.1.10-rc.2.'));
  assert(!(await notice.innerText()).includes('Node 2'));
  nodes[1].version = nodes[0].version;
  delete nodes[2].version;
  answer = { ok: true, version: '0.1.5', url: 'javascript:void(0)' };
  await button.click();
  await notice.getByText(/Could not reach github.com/).waitFor({ timeout: 3000 });
  assert.equal(await notice.locator('a').count(), 0);
  answer = { ok: true, version: '0.1.3', url: url.replace('0.1.5', '0.1.3') };
  await button.click();
  await notice.getByText(/You have the newest version/).waitFor({ timeout: 3000 });
  assert.equal(asks, 4);
  const work = { name: 'table files: index for faster reads', of_files: 20, files: 8,
    bytes: 50331648, of_bytes: 83886080, still_ms: 500, left_s: 180, failed: null, over: false };
  nodes[0].steps = [work, { ...work, name: 'Finished', over: true }];
  nodes[1].steps = [{ ...work, files: 5, bytes: 20971520, still_ms: 90000, left_s: null }];
  const panel = page.getByRole('region', { name: 'Optimising existing files' });
  await panel.waitFor({ timeout: 3000 });
  const progress = await panel.innerText();
  for (const label of ['Node 0', 'Node 1', work.name, '60%', '8 of 20 files', '3 min left',
    '25%', '5 of 20 files', 'disk', 'Node 2', 'not known']) assert(progress.includes(label), label);
  assert(!progress.includes('Finished'));
  assert.deepEqual(await panel.locator('progress').evaluateAll(bars => bars.map(b => b.value)), [60, 25]);
  await screens('progress');
  nodes[0].steps = [{ ...work, over: true, failed: '<b>read failed</b>', errors: 2 }];
  nodes[1].steps = [];
  await panel.getByText(/<b>read failed<\/b>/).waitFor({ timeout: 3000 });
  assert.equal(await panel.locator('b').count(), 0);
  assert(!(await panel.innerText()).includes('3 min left'));
  nodes[0].steps = [{ ...work, over: true }];
  await panel.waitFor({ state: 'hidden', timeout: 3000 });
  report.warnings = ['Only one copy of new data. Keep node 0 running.',
    'The cluster went on after a majority crashed. Check the log.',
    'Node 1 has just started and may vote again in 2.3 s. If another node fails now, nobody may be able to lead.', 'Node 1: disk nearly full.',
    'Node 0: index for faster reads stands still. Check the disk.'];
  const warnings = page.locator('#warnings');
  await warnings.waitFor({ timeout: 3000 });
  assert.deepEqual(await warnings.locator('li').allTextContents(), report.warnings);
  const state = page.locator('.state-word');
  assert.equal(await state.innerText(), 'Degraded');
  assert(await warnings.evaluate(w => w === document.querySelector('main').firstElementChild));
  await screens('warnings');
  report.warnings = ['<b>disk</b>'];
  await warnings.getByText('<b>disk</b>').waitFor({ timeout: 3000 });
  assert.equal(await warnings.locator('b').count(), 0);
  report.warnings = [];
  await warnings.waitFor({ state: 'hidden', timeout: 3000 });
  assert.equal(await state.innerText(), 'Healthy');
  answer = { ok: true, version: '0.1.5', url };
  await button.click();
  report.upgrade = { target: '0.1.5', nodes: [
    { node: 2, role: 'witness', ready: true, state: 'now' },
    { node: 1, role: 'follower', ready: false, state: 'wait', reason: 'After node 2.' },
    { node: 0, role: 'peacekeeper', ready: false, state: 'wait', reason: 'Last, because it leads.' },
  ] };
  const checklist = page.locator('.checklist');
  await checklist.waitFor({ timeout: 3000 });
  await checklist.locator('summary').focus();
  await page.keyboard.press('Enter');
  await checklist.getByText(/Ready to upgrade. Start with node 2/).waitFor({ timeout: 3000 });
  assert.match(await checklist.innerText(), /sudo nadb upgrade/);
  assert.match(await checklist.innerText(), /Wait.*After node 2/);
  assert.match(await checklist.innerText(), /Wait.*Last, because it leads/);
  assert.doesNotMatch(await checklist.innerText(), /\bNo\b/);
  assert.equal(target, '0.1.5');
  assert.equal(await checklist.locator('li').count(), 3);
  assert.equal(await checklist.locator('button').count(), 0);
  await screens('checklist');
  report.upgrade.target = null;
  answer = { ok: false, error: 'offline' };
  await button.click();
  await checklist.getByText('No newer version is known.').waitFor({ timeout: 3000 });
  assert.doesNotMatch(await checklist.innerText(), /Start with node|sudo nadb upgrade/);
  report.upgrade.target = '0.1.5';
  answer = { ok: true, version: '0.1.5', url };
  await button.click();
  report.upgrade.nodes[0] = { node: 2, role: 'witness', ready: false, state: 'blocked',
    reason: 'Make room on the data disk. 12 MiB free, 64 MiB needed.' };
  await checklist.getByText(/Make room on the data disk/).waitFor({ timeout: 3000 });
  assert.equal(await checklist.locator('li code').count(), 0);
  await screens('checklist-blocked');
  report.upgrade.nodes[0].reason = '<b>Wait</b>';
  await checklist.getByText(/<b>Wait<\/b>/).waitFor({ timeout: 3000 });
  assert.equal(await checklist.locator('b').count(), 0);
  assert.match(await checklist.innerText(), /No.*<b>Wait/);
  delete report.upgrade;
  await checklist.getByText(/Upgrade order not known/).waitFor({ timeout: 3000 });
  report.ok = false;
  await warnings.waitFor({ timeout: 3000 });
  assert.notEqual(await state.innerText(), 'Healthy');
  report.ok = true;
  answer = { ok: false, error: 'offline' };
  await button.click();
  await warnings.waitFor({ state: 'hidden', timeout: 3000 });
  await page.locator('[data-screen-link=sql]').click({ timeout: 3000 });
  const input = page.getByLabel('SQL statement');
  await input.fill('SELECT id, n FROM shop.items');
  await input.press('Control+Enter');
  const output = page.locator('.query-results');
  await output.getByText('<b>sample</b>').waitFor({ timeout: 3000 });
  assert.equal(await output.locator('b').count(), 0);
  assert.equal(await output.locator('td.null').innerText(), 'NULL');
  await page.evaluate(() => window.scrollTo(0, 0));
  await screens('sql');
  follower = true;
  await input.press('Control+Enter');
  await page.getByText(/This node no longer leads/).waitFor({ timeout: 3000 });
  follower = false;
  waitForStop = true;
  const run = page.getByRole('button', { name: 'Run query' });
  await Promise.all([page.waitForRequest('**/api/sql'), run.click()]);
  assert(await run.isDisabled());
  const stop = page.getByRole('button', { name: 'Stop', exact: true });
  assert(await stop.evaluate(b => b === document.activeElement));
  await stop.press('Enter');
  await page.getByText('Query stopped.').waitFor({ timeout: 3000 });
  assert(await run.isEnabled());
  delete nodes[0].read_sql;
  await page.getByText(/SQL support .*not known/).waitFor({ timeout: 3000 });
  assert(await run.isDisabled());
  // An outstanding report cannot keep an old Healthy label on screen.
  await page.locator('[data-screen-link=cluster]').click();
  nodes[1].role = 'recovering';
  const held = await new Promise(resolve => { holdReport = resolve; });
  assert.notEqual(await state.innerText(), 'Healthy');
  holdReport = null;
  await held.fulfill({ json: report });
  nodes[1].role = 'follower';
  for (const node of nodes) { node.open = 'no_key'; delete node.cluster_checks; delete node.check_updates; }
  await page.getByText('All nodes answering', { exact: true }).waitFor({ timeout: 3000 });
  assert.equal(await warnings.isVisible(), false);
  assert.equal(await button.isVisible(), false);
  assert(!await page.locator('#login-note').isVisible());
  for (const node of nodes) delete node.open;
  await page.goto(origins[0] + '/?attempts');
  await page.getByText(/10 wrong codes.*Change it now/).waitFor({ timeout: 3000 });
  await screens('login-warning');
  // All answers here are simulated. Exercise both dialogs and preserve
  // the exact action through retries, cancellation and connection loss.
  let requests = [], mode;
  await page.route('**/api/access', route => {
    const body = route.request().postDataJSON();
    if (mode === 'offline' || (mode === 'lost' && body.ticket)) return route.abort();
    if (mode === 'refuse' && body.ticket) return route.fulfill({status:409, json:{ok:false,error:'refused',detail:'Change refused.'}});
    requests.push(JSON.parse(body.action).sql);
    return route.fulfill({json: body.ticket ? {ok:true} : {ok:true,ticket:'fixture'}});
  });
  const sample = 'item\u202e\u200b\n';
  const escaped = 'item\\u{202E}\\u{200B}\\u{A}';
  async function review() {
    requests = [];
    await page.evaluate(async sample => {
      const {ask} = await import('/js/statement.js');
      window.result = ask({base:location.origin, title:sample, button:'Continue',
        fields:[{name:'item', label:'Item', type:'select', options:[[sample, sample]]}],
        sql:v => [v.item, 'next']});
    }, sample);
  }
  const preview = page.locator('dialog.ask:not(.approval)');
  const submit = preview.getByRole('button',{name:'Continue'});
  const confirm = page.locator('dialog.approval');
  const accept = async () => {
    await confirm.locator('input').fill('123456');
    await confirm.locator('input').press('Enter');
  };
  await review();
  assert((await preview.innerText()).includes(escaped));
  assert((await preview.innerText()).includes('hidden characters'));
  mode = 'offline';
  await submit.press('Enter');
  await preview.getByText(/cannot connect/i).waitFor({timeout:3000});
  assert(await submit.isEnabled());
  assert(await preview.locator('select').isEnabled());
  mode = 'ok';
  await submit.press('Enter');
  assert((await confirm.innerText()).includes(escaped));
  await screens('escaped');
  await accept();
  await confirm.getByText('next;', {exact:true}).waitFor();
  await page.keyboard.press('Escape');
  const partial = await page.evaluate(() => window.result);
  assert.match(partial.message, /Ran.*item.*Did not run.*next/s);
  assert.deepEqual(requests,[sample,sample,'next']);
  for (const failure of ['refuse','lost']) {
    mode = 'ok';
    await review();
    await submit.press('Enter');
    await accept();
    await confirm.getByText('next;', {exact:true}).waitFor();
    mode = failure;
    await accept();
    await preview.getByText(/Ran.*item/).waitFor({timeout:3000});
    await preview.getByRole('button',{name:'Cancel'}).press('Enter');
    const outcome = await page.evaluate(() => window.result);
    assert.match(outcome.message, failure === 'lost' ? /Unknown.*next/s : /Did not run.*next/s);
  }
  assert.deepEqual(errors, []);
}

(async () => {
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM });
  try { await check(browser); } finally { await browser.close(); }
})().catch(e => { console.error(e); process.exitCode = 1; });
