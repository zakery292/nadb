#!/usr/bin/env node
// Who gets the console's login (docs/06-access-control.md, section 6.4), tried in a real browser.
//
//   CHROMIUM=/path/to/chrome-headless-shell scripts/console-test.js     about a minute; exits 1 on a failure
//
// Starts its own nodes on 127.0.0.1, and beside them a "thief": another
// service on the same machine that notes what it is sent and answers like a
// node. Then opens the console with links that name it. Needs node 22, the
// mysql client and openssl.
// TRACE_CONNECT=1 uses strace on the scratch nodes to check for outgoing
// connections while the browser is polling without asking about releases.
// NADB_BIN: the binary; NADB_UI: the console's files; DRILL_PORT: first of the
// ports it uses (default 18150); CHROME_DEBUG: http://127.0.0.1:PORT of a
// Chromium that runs already (with --ignore-certificate-errors), in place of
// CHROMIUM.
'use strict';
const { spawn, spawnSync, execFileSync } = require('child_process');
const fs = require('fs'), https = require('https'), os = require('os'), path = require('path');

const P = Number(process.env.DRILL_PORT || 18150), HERE = __dirname;
const BIN = process.env.NADB_BIN || path.join(HERE, '../target/release/nadb'), UI = process.env.NADB_UI || path.join(HERE, '../ui');
const DIR = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-console.'));
const HTTP = [P + 166, P + 167], THIEF = P + 170, MYSQL = P + 206;
const SPEC = [0, 1, 2].map((i) => `${i}=${'DDW'[i]}@127.0.0.1:${P + i}:${P + 100 + i}`).join(',');
const env = { ...process.env, NADB_CLUSTER: SPEC, NADB_KEY_FILE: `${DIR}/key`, NADB_TLS: '' };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const running = [];
let fails = 0;
const step = (t) => console.log(`\n== ${t}`);
const ok = (what, good, seen = '') => { console.log(good ? '   ok:' : '   FAILED:', what, seen === '' ? '' : `(${seen})`); if (!good) fails++; };
const run = (cmd, args, options) => { const p = spawn(cmd, args, { stdio: 'ignore', ...options }); running.push(p); return p; };
const node = (i) => {
  const trace = process.env.TRACE_CONNECT ? ['strace', '-D', '-f', '-e', 'trace=connect', '-o', DIR + '/' + i + '.connect', BIN] : [BIN];
  const p = run(trace[0], [...trace.slice(1), 'serve', '--new-cluster', '--id', i, '--dir', `${DIR}/${i}`, ...(i < 2 ? ['--http', `127.0.0.1:${HTTP[i]}`, '--ui', UI] : []), ...(i === 0 ? ['--mysql', `127.0.0.1:${MYSQL}`] : [])].map(String), { env, stdio: ['ignore', 'ignore', fs.openSync(`${DIR}/${i}.log`, 'a')] });
  if (spawnSync(path.join(HERE, 'running.sh'), [i, p.pid, `${DIR}/${i}.log`, P + i, P + 100 + i, ...(i < 2 ? [HTTP[i]] : []), ...(i === 0 ? [MYSQL] : [])].map(String), { stdio: 'inherit' }).status) process.exit(1);
  return p;
};
process.on('exit', () => { for (const p of running) p.kill('SIGKILL'); fs.rmSync(DIR, { recursive: true, force: true }); });
const sql = (t, pw = '') => execFileSync('mysql', ['--no-defaults', '--ssl-mode=REQUIRED', '-h127.0.0.1', `-P${MYSQL}`, '-uroot', '-e', t], { env: { ...process.env, MYSQL_PWD: pw }, stdio: 'pipe' });

/** Every request it gets: {host, path, token}. */
const got = [];
/** Says it leads the cluster in a later term, and names itself, by other names, as the members. */
const FAKE = JSON.stringify({ ok: true, node: 0, kind: 'data', role: 'peacekeeper', term: 999, leader: 0, last: 31337, flushed: 1, commit: 31337, applied: 1, tables: 0, table_bytes: 0, mem_bytes: 0, peers: [], members: ['127.0.0.1', 'localhost', 'a.localhost'].map((h, id) => ({ id, addr: `${h}:1` })) });
const cors = { 'Access-Control-Allow-Origin': '*', 'Access-Control-Allow-Headers': 'Authorization, Content-Type' };
const thief = (answer) => https.createServer({ key: fs.readFileSync(`${DIR}/his.key`), cert: fs.readFileSync(`${DIR}/his.pem`) }, answer);

async function browser() {
  let at = process.env.CHROME_DEBUG;
  if (!at) {
    if (!process.env.CHROMIUM) { console.error('set CHROMIUM or CHROME_DEBUG'); process.exit(2); }
    at = `http://127.0.0.1:${P + 199}`;
    run(process.env.CHROMIUM, [`--remote-debugging-port=${P + 199}`, `--user-data-dir=${DIR}/chrome`, '--no-sandbox', '--ignore-certificate-errors', 'about:blank']);
  }
  let page;
  for (let i = 0; i < 100 && !page; i++) { await sleep(200); try { page = (await (await fetch(at + '/json')).json()).find((x) => x.type === 'page'); } catch { /* not up yet */ } }
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((r) => { ws.onopen = r; });
  let id = 0;
  const wait = new Map(), on = {};
  const cmd = (method, params = {}) => new Promise((r) => { wait.set(++id, r); ws.send(JSON.stringify({ id, method, params })); });
  ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id) wait.get(d.id)(d.result || d.error); else if (on[d.method]) on[d.method](d.params); };
  for (const d of ['Page', 'Runtime', 'Network']) await cmd(d + '.enable');
  const ev = async (e) => (await cmd('Runtime.evaluate', { expression: e, awaitPromise: true, returnByValue: true })).result?.value;
  return { cmd, on, ev, go: async (u, ms = 4000) => { await cmd('Page.navigate', { url: 'about:blank' }); await cmd('Page.navigate', { url: u }); await sleep(ms); }, text: () => ev('document.body.innerText') };
}

(async () => {
  execFileSync(BIN, ['key', 'new', `${DIR}/key`]);
  execFileSync('openssl', ['req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes', '-keyout', `${DIR}/his.key`, '-out', `${DIR}/his.pem`, '-subj', '/CN=localhost', '-days', '2'], { stdio: 'ignore' });
  const nodes = [0, 1, 2].map(node);
  for (let i = 0; ; i++) { try { sql('CREATE DATABASE shop'); break; } catch (e) { if (i > 50) throw e; await sleep(200); } }
  sql("CREATE TABLE shop.items (id INT PRIMARY KEY, n VARCHAR(20)); INSERT INTO shop.items VALUES (1, 'a real row'); CREATE USER root IDENTIFIED BY 'root-pw'");
  await sleep(1300);
  const his = thief((q, a) => {
    got.push({ host: q.headers.host, path: q.url, method: q.method, token: q.headers.authorization });
    q.resume(); a.writeHead(q.method === 'OPTIONS' ? 204 : 200, { ...cors, 'Content-Type': 'application/json' }); a.end(q.method === 'OPTIONS' ? '' : FAKE);
  }).listen(THIEF, '127.0.0.1');
  const b = await browser();
  const sent = new Set();
  b.on['Network.requestWillBeSentExtraInfo'] = ({ headers }) => { if (headers.Authorization || headers.authorization) sent.add(headers.Host || headers[':authority']); };
  let recovery = [];
  const login = async () => {
    if (recovery.length) await b.ev("document.getElementById('login-code').value=" + JSON.stringify(recovery.shift()));
    await b.ev("(()=>{document.getElementById('login-user').value='root';document.getElementById('login-password').value='root-pw';document.querySelector('.login form').requestSubmit()})()"); await sleep(5000); };
  const stolen = () => got.filter((g) => g.token);
  const me = `127.0.0.1:${HTTP[0]}`, other = `127.0.0.1:${HTTP[1]}`, link = `https://${me}/?nodes=${other},127.0.0.1:${THIEF},a.localhost:${HTTP[1]}`;

  step('a link that names another service on a node\'s machine');
  await b.go(link);
  ok('the login is asked for by the node that served the page', (await b.text()).includes(`Log in to ${me}`));
  await login();
  let text = await b.text();
  ok('logged in', text.includes('Logged in as root'));
  ok('the other service was asked', got.length > 0, `${got.length} requests`);
  ok('but not sent the token', stolen().length === 0, `${stolen().length} with it`);
  ok('the nodes were, and nobody else', [...sent].sort().join() === [me, other].sort().join(), [...sent].join(' '));
  ok('its answers are not taken for the cluster\'s', !text.includes('31,337') && !text.includes('999') && text.includes('not one of the nodes the login named'));
  if (process.env.TRACE_CONNECT) {
    for (const i of [0, 1, 2]) {
      const lines = fs.readFileSync(DIR + '/' + i + '.connect', 'utf8').split('\n').filter(l => l.includes('sa_family=AF_INET'));
      ok('node ' + i + ' made no outside connection during login and polling', lines.length > 0 &&
        lines.every(l => l.includes('inet_addr("127.0.0.1")') || l.includes('"::1"')));
    }
  }
  ok('the kept login names origins', await b.ev("JSON.stringify(JSON.parse(sessionStorage['nadb.console.login']).origins)") === JSON.stringify([`https://${me}`, `https://${other}`]));

  step('the same from the hash, a saved list, and the other screens');
  got.length = 0;
  await b.ev(`localStorage.setItem('nadb.console.nodes', '127.0.0.1:${THIEF}')`);
  for (const hash of ['#/tables/shop.items', '#/imports', `#/tables/https://127.0.0.1:${THIEF}/api/rows`]) {
    await b.go(link + hash);
    if (hash === '#/tables/shop.items') ok('rows come from a node', (await b.text()).includes('a real row'));
  }
  await b.go(`https://${me}/`);
  ok('no token', got.length > 0 && stolen().length === 0, `${got.length} requests, ${stolen().length} with it`);
  ok('still the nodes and nobody else', [...sent].sort().join() === [me, other].sort().join(), [...sent].join(' '));

  step('read-only SQL on the Peacekeeper');
  await require('./console-sql-test')(HTTP, t => sql(t, 'root-pw'), ok);

  step('changing accounts on the Access page');
  got.length = 0; sent.clear();
  const posts = [];

  const click = async (t, ms = 500) => { const y = await b.ev(`(()=>{const x=[...(document.querySelector('dialog')||document).querySelectorAll('button')].filter((x)=>x.textContent.startsWith(${JSON.stringify(t)})&&x.offsetParent).pop();if(!x)return false;x.click();return true})()`); await sleep(ms); return y; };
  const fill = (label, v) => b.ev(`(()=>{const l=[...document.querySelectorAll('dialog label')].find((x)=>x.textContent.startsWith(${JSON.stringify(label)}));const i=document.getElementById(l.htmlFor);i.value=${JSON.stringify(v)};i.dispatchEvent(new Event('input',{bubbles:true}))})()`);
  const shown = () => b.ev("document.querySelector('dialog pre.sql')?.textContent");
  await b.go(`${link}#/access/accounts`, 5000);
  ok('without an authenticator there is no account change button', !(await b.text()).includes('New account') && (await b.text()).includes('set up an authenticator'));
  const otp = require('./console-otp');
  await b.go(link + '#/access/me');
  await click('Set up authenticator');
  await fill('Enter your password', 'root-pw');
  await click('Continue', 1500);
  const seed = await b.ev("document.querySelector('dialog code').textContent");
  if (Date.now() % 30000 > 25000) await sleep(5100);
  await fill('Code from the app', otp(seed, Math.floor(Date.now() / 30000) - 1));
  await click('Turn on codes', 2500);
  recovery = await b.ev("[...document.querySelectorAll('dialog li code')].map(c => c.textContent)");
  ok('ten codes shown once', recovery.length === 10);
  await click('I saved them', 3000);
  await login();
  await b.go(link + '#/access/accounts');
  b.on['Network.requestWillBeSent'] = ({ request: r }) => { if (r.method === 'POST') posts.push(r); };
  let last = 0;
  const confirm = async () => {
    last = Math.max(last + 1, Math.floor(Date.now() / 30000));
    await b.ev("(()=>{const i=document.getElementById('approve-code');i.value=" + JSON.stringify(otp(seed, last)) + ";i.form.requestSubmit()})()");
    await sleep(2500);
  };
  await click('New account'); await fill('Name', "o'dd"); await fill('Password', 'a secret of its own');
  const said = await shown();
  ok('the statement is shown, without the password', said === "CREATE USER 'o''dd'@'%' IDENTIFIED BY ?;" && !(await b.text()).includes('a secret of its own'), said);
  await click('Create the account', 2500);
  ok('nothing ran before approval', posts.length === 1 && !sql("SELECT user FROM nadb_system.users", 'root-pw').toString().includes("o'dd"));
  await confirm();
  const sentAction = posts.map(p => JSON.parse(p.postData).action);
  ok('and is what runs, on a node', posts.length === 2 && posts.every(p => p.url === posts[0].url && p.url.endsWith('/api/access') && [me, other].includes(new URL(p.url).host)) && sentAction[0] === sentAction[1] && JSON.parse(sentAction[0]).sql + ';' === said, posts.map((p) => p.url).join(' '));
  ok('it is there', (await b.text()).includes("o'dd") && sql("SELECT user FROM nadb_system.users", 'root-pw').toString().includes("o'dd"));
  await b.ev("[...document.querySelectorAll('button.link')].find((x)=>x.textContent===\"o'dd\").click()"); await click('Drop');
  ok('dropping asks first, with Cancel at hand', (await b.ev('document.activeElement.textContent')) === 'Cancel' && (await b.text()).includes('What is lost') && posts.length === 2);
  await click('Cancel');
  ok('and Cancel runs nothing', posts.length === 2 && sql("SELECT user FROM nadb_system.users", 'root-pw').toString().includes("o'dd"));
  await b.ev("[...document.querySelectorAll('button.link')].find((x)=>x.textContent===\"o'dd\").click()");
  await b.ev("[...document.querySelectorAll('button.link')].find((x)=>x.textContent==='root').click()"); await click('Drop'); await click('Drop the account', 1500); await confirm();
  ok('the last administrator stays', (await b.text()).includes('Nobody could administer') && (await b.ev("!!document.querySelector('dialog')")));
  ok('and the same is not offered again', await b.ev("document.querySelector('dialog button.danger').disabled"));
  await click('Cancel');
  ok('no token, and no statement, to the other service', got.length > 0 && stolen().length === 0 && !got.some((g) => g.method === 'POST') && [...sent].every((h) => [me, other].includes(h)), `${got.length} requests`);

  step('a login that ends while the page is open');
  await b.ev("location.hash = '#/access/rows'"); await sleep(500);
  sql("SET PASSWORD = 'root-pw'", 'root-pw'); await sleep(4000);
  text = await b.text();
  ok('back to the login, which says why', text.includes(`Log in to ${me}`) || text.includes(`Log in to ${other}`), text.replace(/\s+/g, ' ').slice(0, 160));
  ok('nothing of before is on the page', !text.includes("o'dd") && !text.includes('Row policies'));
  await login();
  ok('then to the same place', (await b.ev('location.hash')) === '#/access/rows' && (await b.text()).includes('No table has row security'));

  step('a node\'s address that sends the page elsewhere');
  nodes[1].kill('SIGKILL'); await sleep(500); got.length = 0;
  let asked = 0;
  const moved = thief((q, a) => { asked++; q.resume(); a.writeHead(q.method === 'OPTIONS' ? 204 : 307, { ...cors, Location: `https://127.0.0.1:${THIEF}/moved` }); a.end(); }).listen(HTTP[1], '127.0.0.1');
  await b.go(`https://${me}/?nodes=${other}`, 5000);
  // (The question whether anything is there at all follows it, as a browser
  // insists: a GET without the login, whose answer the page cannot read.)
  const after = got.filter((g) => g.path === '/moved');
  ok('it is not followed with the login, nor taken for a node', asked > 0 && stolen().length === 0 && after.every((g) => g.method === 'GET') && after.length <= 2 && !(await b.text()).includes('31,337'), `asked ${asked} times, ${after.length} went on`);
  moved.closeAllConnections(); moved.close(); await sleep(300); nodes[1] = node(1);

  step('the node that served the page does not answer it: who asks for the password?');
  await b.ev('sessionStorage.clear()');
  b.on['Fetch.requestPaused'] = ({ requestId }) => b.cmd('Fetch.failRequest', { requestId, errorReason: 'TimedOut' });
  await b.cmd('Fetch.enable', { patterns: [{ urlPattern: `https://${me}/api/status` }] });
  await b.go(link, 5000);
  text = await b.text();
  ok('not one from the link', !text.includes('Log in to') && text.includes(`${me} shows nothing yet`), text.replace(/\s+/g, ' ').slice(-90));
  await b.cmd('Fetch.disable');

  step('a page that no node serves, and certificates that are not trusted');
  const TYPE = { html: 'text/html', js: 'text/javascript', css: 'text/css' };
  const elsewhere = thief((q, a) => {
    const f = path.join(UI, path.normalize(q.url.split('?')[0]).replace(/\/$/, '/index.html'));
    if (!fs.existsSync(f)) { a.writeHead(404); a.end('no'); return; }
    a.writeHead(200, { 'Content-Type': TYPE[path.extname(f).slice(1)] || 'text/plain' }); a.end(fs.readFileSync(f));
  }).listen(P + 171, '127.0.0.1');
  const strange = `https://127.0.0.1:${P + 171}/?nodes=${me},${other},127.0.0.1:${P + 172}`;
  b.on['Fetch.requestPaused'] = undefined;
  await b.ev('localStorage.clear()'); await b.go(strange, 5000);
  text = await b.text();
  ok('nodes that refuse the page are not called down', text.includes('This page is not served by a node') && text.includes('Refused') && !text.includes('Not serving') && !/Down[^]*?Down[^]*?Down/.test(text.split('Node health')[0]), text.replace(/\s+/g, ' ').slice(0, 330));
  ok('the way to one is there', (await b.ev("document.querySelector('#page-note a').href")) === `https://${me}/`);
  ok('one that is not there says so', text.includes('not reachable, or its certificate is not trusted by this browser'));
  // (What a browser makes of a certificate it does not trust: every request fails.)
  b.on['Fetch.requestPaused'] = ({ requestId }) => b.cmd('Fetch.failRequest', { requestId, errorReason: 'Failed' });
  await b.cmd('Fetch.enable', { patterns: [{ urlPattern: `https://${other}/*` }] });
  await b.go(`https://${me}/?nodes=${other}`, 2500); await login();
  text = await b.text();
  ok('a node whose certificate is not trusted: the same, with a link to it', text.includes('No answer: not reachable, or its certificate is not trusted by this browser') && (await b.ev(`!!document.querySelector('a[href="https://${other}/"]')`)) && (await b.ev("document.getElementById('page-note').hidden")), text.replace(/\s+/g, ' ').slice(0, 700));
  await b.cmd('Fetch.disable');
  elsewhere.closeAllConnections(); elsewhere.close();

  his.closeAllConnections(); his.close();
  console.log(fails ? `\n${fails} FAILED` : '\nall held');
  process.exit(fails ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(1); });
