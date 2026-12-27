// Entry point: which nodes to watch, header health line, and the screens.
// Opened from a node, the page asks that node who the members are and shows
// them all: no list to type. The box is for a page no node serves.
import { baseUrl, getJson, num } from './util.js';
import { Cluster } from './cluster.js';
import { mountOverview } from './overview.js';
import { mountTables } from './tables.js';
import { mountImports } from './imports.js';

const STORE_KEY = 'nadb.console.nodes';

const fromNode = location.protocol.startsWith('http') && !!location.host && (await getJson(location.origin + '/api/status', 3000)).node != null;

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

/** Remember this list: in storage, the address bar and the box. */
function keep(list) {
  if (fromNode) { // found again from the node each time
    const q = new URLSearchParams(location.search); q.delete('nodes');
    history.replaceState(null, '', location.pathname + (q.size ? `?${q}` : '') + location.hash);
    return;
  }
  const canonical = list.map((b) => b.replace(/^http:\/\//, '')).join(',');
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
  cluster.setNodes(list);
  cluster.log(Date.now(), 'info', list.length ? `Watching ${list.length} ${list.length === 1 ? 'address' : 'addresses'}.` : 'No addresses to watch.');
  cluster.emit();
});

mountOverview(screens.cluster, cluster);
const tables = mountTables(screens.tables, cluster);
const imports = mountImports(screens.imports, cluster);

const STATE_WORD = { good: 'Healthy', warn: 'Degraded', bad: 'Not serving', wait: 'Connecting' };
cluster.on(() => {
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
document.documentElement.classList.add('ready');
