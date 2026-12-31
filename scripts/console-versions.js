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
    ok: true, node, version, kind: node === 2 ? 'witness' : 'data',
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
      user: 'operator', token: 'fixture', until: Date.now() + 60000, base: origins[0], origins,
    });
  }, origins);
  await page.route('**/*', route => {
    const { origin, pathname } = new URL(route.request().url());
    const i = origins.indexOf(origin);
    if (i < 0) { errors.push('unexpected request ' + origin); return route.abort(); }
    if (pathname === '/api/status') return route.fulfill({
      json: nodes[i], headers: { 'Access-Control-Allow-Origin': '*' },
    });
    if (pathname.startsWith('/api/')) return route.fulfill({ json: { ok: true, tables: [] } });
    return route.fulfill({ path: path.join(__dirname, '../ui', pathname === '/' ? 'index.html' : pathname) });
  });
  async function screens(name) {
    for (const width of [1600, 360]) {
      await page.setViewportSize({ width, height: width === 360 ? 1040 : 900 });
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
  nodes[0].update = { version: '0.1.5', url };
  const link = page.getByRole('link', { name: 'nadb 0.1.5' });
  await link.waitFor({ timeout: 3000 });
  assert.equal(await link.getAttribute('href'), url);
  assert.match(await page.innerText('main'), /nadb upgrade/);
  await page.locator('[data-screen-link=access]').focus();
  await page.keyboard.press('Tab');
  await page.waitForTimeout(1100); // A poll must not lose keyboard focus.
  assert(await link.evaluate(a => a === document.activeElement));
  await screens('update');
  nodes[0].update.url = 'javascript:void(0)';
  await link.waitFor({ state: 'detached', timeout: 3000 });
  delete nodes[0].update;
  assert.deepEqual(errors, []);
}

(async () => {
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM });
  try { await check(browser); } finally { await browser.close(); }
})().catch(e => { console.error(e); process.exitCode = 1; });
