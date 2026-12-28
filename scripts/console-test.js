#!/usr/bin/env node
// Who gets the console's login (docs/06-access-control.md, section 6.4), tried in a real browser.
//
//   CHROMIUM=/path/to/chrome-headless-shell scripts/console-test.js     about a minute; exits 1 on a failure
//
// Starts its own nodes on 127.0.0.1, and beside them a "thief": another
// service on the same machine that notes what it is sent and answers like a
// node. Then opens the console with links that name it. Needs node 22, the
// mysql client and openssl.
// NADB_BIN: the binary; NADB_UI: the console's files; DRILL_PORT: first of the
// ports it uses (default 18150); CHROME_DEBUG: http://127.0.0.1:PORT of a
// Chromium that runs already (with --ignore-certificate-errors), in place of
// CHROMIUM.
'use strict';
const { spawn, execFileSync } = require('child_process');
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
const node = (i) => run(BIN, ['serve', '--id', i, '--dir', `${DIR}/${i}`, ...(i < 2 ? ['--http', `127.0.0.1:${HTTP[i]}`, '--ui', UI] : []), ...(i === 0 ? ['--mysql', `127.0.0.1:${MYSQL}`] : [])].map(String), { env, stdio: ['ignore', 'ignore', fs.openSync(`${DIR}/${i}.log`, 'a')] });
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
  const login = async () => { await b.ev("(()=>{document.getElementById('login-user').value='root';document.getElementById('login-password').value='root-pw';document.querySelector('.login form').requestSubmit()})()"); await sleep(5000); };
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

  step('a node\'s address that sends the page elsewhere');
  nodes[1].kill('SIGKILL'); await sleep(500); got.length = 0;
  let asked = 0;
  const moved = thief((q, a) => { asked++; q.resume(); a.writeHead(q.method === 'OPTIONS' ? 204 : 307, { ...cors, Location: `https://127.0.0.1:${THIEF}/moved` }); a.end(); }).listen(HTTP[1], '127.0.0.1');
  await b.go(`https://${me}/?nodes=${other}`, 5000);
  ok('it is not followed', asked > 0 && !got.some((g) => g.path === '/moved'), `asked ${asked} times`);
  moved.closeAllConnections(); moved.close(); await sleep(300); nodes[1] = node(1);

  step('the node that served the page does not answer it: who asks for the password?');
  await b.ev('sessionStorage.clear()');
  b.on['Fetch.requestPaused'] = ({ requestId }) => b.cmd('Fetch.failRequest', { requestId, errorReason: 'TimedOut' });
  await b.cmd('Fetch.enable', { patterns: [{ urlPattern: `https://${me}/api/status` }] });
  await b.go(link, 5000);
  text = await b.text();
  ok('not one from the link', !text.includes('Log in to') && text.includes(`${me} shows nothing yet`), text.replace(/\s+/g, ' ').slice(-90));
  await b.cmd('Fetch.disable');

  his.closeAllConnections(); his.close();
  console.log(fails ? `\n${fails} FAILED` : '\nall held');
  process.exit(fails ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(1); });
