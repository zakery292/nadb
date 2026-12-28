// Entry point: which nodes to watch, header health line, and the screens.
// Opened from a node, the page asks that node who the members are and shows
// them all: no list to type. The box is for a page no node serves.
import { SCHEME, baseUrl, getJson, num } from './util.js';
import { Cluster } from './cluster.js';
import { mountOverview } from './overview.js';
import { mountTables } from './tables.js';
import { mountImports } from './imports.js';
import { logOut, mountLogin, user } from './login.js';

const STORE_KEY = 'nadb.console.nodes';

const REFUSED = ['login', 'expired', 'ended', 'no_accounts', 'accounts', 'host'];
const served = location.protocol.startsWith('http') && location.host ? await getJson(location.origin + '/api/status', 3000) : {};
// (A node that is slow or busy is still a node: only a page from a server that
// has no such API takes its nodes from the link, or a link could choose who
// gets asked for the password.)
const fromNode = location.protocol.startsWith('http') && !!location.host && !/^HTTP (404|405|501): not JSON$/.test(served.error || '');

function initialNodes() {
  // (?nodes= is for several nodes on one machine, whose console ports the
  // members' addresses do not tell.)
  const q = new URLSearchParams(location.search).get('nodes');
  if (fromNode) return q ? `${location.host},${q}` : location.host;
  if (q) return q;
  try { return localStorage.getItem(STORE_KEY) || ''; } catch { return ''; /* storage off */ }
}

function parseNodes(text) {
  const seen = new Set();
  return text.split(/[\s,]+/).map(baseUrl).filter((b) => b && !seen.has(b) && seen.add(b));
}

const nodesInput = document.getElementById('nodes');
const nodesForm = document.getElementById('nodes-form');
const health = document.getElementById('health');
const healthText = document.getElementById('health-text');
const screens = { cluster: document.getElementById('screen-cluster'), tables: document.getElementById('screen-tables'), imports: document.getElementById('screen-imports') };
const tabs = [...document.querySelectorAll('[data-screen-link]')];

let text = initialNodes();
nodesInput.value = text.split(/[\s,]+/).filter(Boolean).join(', ');
const cluster = new Cluster(parseNodes(text));

nodesForm.hidden = fromNode;

/** The first node that will not show itself before a login, and what it said; null if one does. */
async function shut() {
  if (fromNode) return served.node != null ? null : [location.origin, served];
  for (const n of cluster.nodes) {
    const r = await getJson(n.base + '/api/status', 3000);
    if (r.node != null) return null;
    if (REFUSED.includes(r.code)) return [n.base, r];
  }
  return null;
}

/** Remember this list: in storage, the address bar and the box. */
function keep(list) {
  if (fromNode) { // found again from the node each time
    const q = new URLSearchParams(location.search); q.delete('nodes');
    history.replaceState(null, '', location.pathname + (q.size ? `?${q}` : '') + location.hash);
    return;
  }
  const canonical = list.map((b) => (b.startsWith(SCHEME) ? b.slice(SCHEME.length) : b)).join(',');
  try { localStorage.setItem(STORE_KEY, canonical); } catch { /* storage off */ }
  // Written by hand so commas and colons stay readable in the address bar.
  const others = new URLSearchParams(location.search); others.delete('nodes');
  const rest = others.toString();
  const search = (canonical ? `?nodes=${canonical.split(',').map((a) => encodeURIComponent(a).replace(/%3A/gi, ':')).join(',')}` : '') + (rest ? (canonical ? '&' : '?') + rest : '');
  history.replaceState(null, '', location.pathname + search + location.hash);
  if (document.activeElement !== nodesInput) nodesInput.value = canonical.split(',').filter(Boolean).join(', ');
}
cluster.onMoved = keep;

nodesForm.addEventListener('submit', (e) => {
  e.preventDefault();
  const list = parseNodes(nodesInput.value);
  nodesInput.blur();
  keep(list);
  location.reload(); // it may be another cluster, with a login of its own
});

document.getElementById('who').hidden = !user();
document.getElementById('who-name').textContent = user() ? `Logged in as ${user()}` : '';
document.getElementById('log-out').addEventListener('click', () => logOut());

/** The screens, for as long as nothing has to be logged in to. */
function watch() {
  mountOverview(screens.cluster, cluster);
  const tables = mountTables(screens.tables, cluster);
  const imports = mountImports(screens.imports, cluster);

  const STATE_WORD = { good: 'Healthy', warn: 'Degraded', bad: 'Not serving', wait: 'Connecting' };
  const OPEN = {
    no_accounts: 'This cluster is open: it has no accounts yet, so nobody is asked to log in, and whoever reaches the MySQL port can change everything. Create the first account there (CREATE USER).',
    no_key: 'This cluster is open: it runs without a cluster key, so nobody is asked to log in here, and whoever reaches the nodes\' own ports can change everything. Give every node --key-file to close it.',
  };
  const openNote = document.getElementById('open-note');
  cluster.on(() => {
    const open = cluster.nodes.find((n) => n.up && n.status.open);
    openNote.hidden = !open;
    if (open && openNote.textContent !== OPEN[open.status.open]) openNote.textContent = OPEN[open.status.open] || '';
    const s = cluster.summary();
    health.dataset.state = s.state;
    let line;
    if (!s.total) line = 'Add node addresses to start watching.';
    else if (!s.asked) line = `Asking ${s.total} nodes…`;
    else {
      const parts = [`${s.up}/${s.total} nodes`];
      if (s.pk) parts.push(`Peacekeeper node ${s.pk.node}`, `term ${num(s.pk.term)}`, `commit ${num(s.pk.commit)}`);
      else parts.push(s.up ? 'no Peacekeeper' : 'none answering');
      line = parts.join(', ');
    }
    health.querySelector('.state-word').textContent = STATE_WORD[s.state];
    healthText.textContent = line;
    document.title = s.asked && s.total ? `nadb: ${STATE_WORD[s.state].toLowerCase()}, ${line}` : 'nadb console';
    tables.onCluster();
    imports.onCluster();
  });

  function route() {
    const h = decodeURIComponent(location.hash.replace(/^#\/?/, ''));
    const [screen, ...rest] = h.split('/');
    const name = screen === 'tables' || screen === 'imports' ? screen : 'cluster';
    for (const [k, node] of Object.entries(screens)) node.hidden = k !== name;
    for (const t of tabs) t.setAttribute('aria-current', t.dataset.screenLink === name ? 'page' : 'false');
    if (name === 'tables') tables.show(rest.join('/') || null);
    if (name === 'imports') imports.show(); else imports.hide();
  }
  addEventListener('hashchange', route);
  route();

  if (!cluster.nodes.length) nodesInput.focus();
  cluster.start();
}

const closed = await shut();
if (closed) {
  document.getElementById('screen-login').hidden = false;
  health.querySelector('.state-word').textContent = 'Not logged in';
  document.querySelector('.tabs').hidden = true;
  document.title = 'nadb console: log in';
  mountLogin(document.getElementById('screen-login'), ...closed);
} else {
  watch();
}
document.documentElement.classList.add('ready');
