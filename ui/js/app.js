// Entry point: which nodes to watch, header health line, and the screens.
// Opened from a node, the page asks that node who the members are and shows
// them all: no list to type. The box is for a page no node serves.
import { SCHEME, baseUrl, bytes, el, getJson, num } from './util.js';
import { Cluster } from './cluster.js';
import { mountOverview } from './overview.js';
import { mountTables } from './tables.js';
import { mountImports } from './imports.js';
import { mountAccess } from './access.js';
import { logOut, mountLogin, user } from './login.js';

const STORE_KEY = 'nadb.console.nodes';

const REFUSED = ['login', 'expired', 'ended', 'no_accounts', 'accounts', 'host', 'elsewhere'];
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
const screens = { cluster: document.getElementById('screen-cluster'), tables: document.getElementById('screen-tables'), imports: document.getElementById('screen-imports'), access: document.getElementById('screen-access') };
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

// Same order as upgrade.rs. Compare numeric parts as numbers, and put
// pre-releases before the final release with the same three numbers.
function versionParts(text) {
  if (typeof text !== 'string' || text.length > 40) return null;
  const match = text.match(/^(\d+\.\d+\.\d+)(?:-([a-zA-Z0-9.]+))?$/);
  if (!match) return null;
  const parts = match[1].split('.').map(BigInt);
  if (!match[2]) return [...parts, 1];
  return [...parts, 0, ...match[2].split('.').map(p => /^\d+$/.test(p) ? BigInt(p) : p)];
}

function older(a, b) {
  for (let i = 0; i < Math.min(a.length, b.length); i++) {
    if (a[i] === b[i]) continue;
    if (typeof a[i] !== typeof b[i]) return typeof a[i] === 'bigint';
    return a[i] < b[i];
  }
  return a.length < b.length;
}

/** The screens, for as long as nothing has to be logged in to. */
function watch() {
  mountOverview(screens.cluster, cluster);
  const tables = mountTables(screens.tables, cluster);
  const imports = mountImports(screens.imports, cluster);
  const access = mountAccess(screens.access, cluster);

  const STATE_WORD = { good: 'Healthy', warn: 'Degraded', bad: 'Not serving', wait: 'Connecting' };
  const OPEN = {
    no_accounts: 'This cluster is open: it has no accounts yet, so nobody is asked to log in, and whoever reaches the MySQL port can change everything. Create the first account there (CREATE USER).',
    no_key: 'This cluster is open: it runs without a cluster key, so nobody is asked to log in here, and whoever reaches the nodes\' own ports can change everything. Give every node --key-file to close it.',
  };
  const openNote = document.getElementById('open-note');
  const pageNote = document.getElementById('page-note');
  // Keep the same link across polls so a keyboard user can follow it.
  const updateNote = document.getElementById('update-note');
  const list = new Intl.ListFormat('en-GB');
  let shownUpdate = '';
  function noteUpdates() {
    // Nodes check at different times. Use the newest valid report once,
    // including older nodes that could not check for themselves.
    let latest;
    for (const n of cluster.nodes) {
      if (!n.up || !user() || n.status.open || !n.status.update) continue;
      const { version, url } = n.status.update;
      const parts = versionParts(version);
      // Only a GitHub release page, never a free-form link from a node.
      const tag = typeof url === 'string' && url.match(/^https:\/\/github\.com\/[\w-]+\/nadb\/releases\/tag\/v([\w.-]+)$/);
      if (!parts || !tag || tag[1] !== version) continue;
      if (!latest || older(latest.parts, parts)) latest = { version, url, parts };
    }
    const groups = new Map();
    const live = latest ? cluster.nodes.filter(n => n.up).map(n => n.status) : [];
    for (const { version, node } of live.sort((a, b) => a.node - b.node)) {
      const parts = versionParts(version);
      if (!parts || !older(parts, latest.parts)) continue;
      if (!groups.has(version)) groups.set(version, new Set());
      groups.get(version).add(String(node));
    }
    const running = [...groups].map(([version, nodes]) => nodes.size === 1
      ? 'Node ' + list.format(nodes) + ' runs ' + version + '.'
      : 'Nodes ' + list.format(nodes) + ' run ' + version + '.').join(' ');
    const key = running ? latest.url + ' ' + running : '';
    if (key === shownUpdate) return;
    shownUpdate = key;
    updateNote.hidden = !running;
    updateNote.replaceChildren();
    if (running) updateNote.append(
      el('strong', {}, el('a', { text: 'nadb ' + latest.version, href: latest.url, target: '_blank', rel: 'noopener noreferrer' }),
        ' is available. '), running, ' Run ', el('code', { text: 'nadb upgrade' }),
      ' as an administrator on one machine at a time.');
  }
  const versions = document.getElementById('versions');
  const versionNote = document.getElementById('version-note');
  const warnings = document.getElementById('warnings');
  let seenWarnings = '';
  function noteWarnings() {
    const messages = cluster.report?.warnings ?? (cluster.nodes.some(n => n.up)
      ? ['Warnings are not known. Check nadb status on a machine in the cluster.'] : []);
    const key = JSON.stringify(messages);
    if (key === seenWarnings) return;
    seenWarnings = key;
    warnings.hidden = !messages.length;
    warnings.querySelector('ul').replaceChildren(...messages.map(text => el('li', { text })));
  }
  const diskNote = document.getElementById('disk-note');
  /** Which disks are nearly full; a node that went down with one probably stopped for that. */
  function noteDisks(low) {
    const text = low.map((n) => {
      const sys = n.status.sys, free = `${bytes(sys.fs_free_bytes)} free of ${bytes(sys.fs_total_bytes)}`;
      return n.up ? `Node ${n.status.node}: ${free}, and ${bytes(sys.disk_least_bytes)} must stay free.`
        : `Node ${n.status.node} is down. When it last answered its disk was nearly full (${free}), so it may have stopped for that.`;
    }).join(' ');
    const now = !text ? '' : (low.some((n) => n.up) ? 'New data is refused (error 1021) until there is room; reading, DELETE and DROP go on. ' : '') + text;
    diskNote.hidden = !now;
    if (diskNote.dataset.text === now) return;
    diskNote.dataset.text = now;
    diskNote.replaceChildren(...(now ? [el('strong', { text: low.length > 1 ? 'Disks nearly full. ' : 'Disk nearly full. ' }), now] : []));
  }
  let noted = '';
  /** No node can be read, and that may be due to this page or browser and not to them. */
  function notePage(why) {
    const n = why && cluster.nodes.find((x) => x.why === why);
    const now = n ? `${why} ${n.base}` : '';
    if (now === noted) return;
    noted = now;
    pageNote.hidden = !n;
    if (!n) return;
    const there = el('a', { href: `${n.base}/`, text: `${n.base}/` });
    pageNote.replaceChildren(...(why === 'refused'
      ? [el('strong', { text: fromNode ? 'The nodes do not know this page\u2019s address. ' : 'This page is not served by a node. ' }), `The nodes therefore do not let it read their answers, and whether they are well cannot be seen here. Open the console from a node: `, there, `. (Or start the nodes with --http-origin ${location.origin}.)`]
      : [el('strong', { text: 'No node can be read. ' }), 'They are not reachable, or this browser does not trust their certificates. Open one, and accept its certificate if the browser asks: ', there, '. Each node has a certificate of its own, so do that for each.']));
  }
  cluster.on(() => {
    const open = cluster.nodes.find((n) => n.up && n.status.open);
    openNote.hidden = !open;
    if (open && openNote.textContent !== OPEN[open.status.open]) openNote.textContent = OPEN[open.status.open] || '';
    const s = cluster.summary();
    health.dataset.state = s.why ? 'warn' : s.state;
    let line;
    if (!s.total) line = 'Add node addresses to start watching.';
    else if (!s.asked) line = `Asking ${s.total} nodes…`;
    else {
      const parts = [`${s.up}/${s.total} nodes`];
      if (s.pk) parts.push(`Peacekeeper node ${s.pk.node}`, `term ${num(s.pk.term)}`, `commit ${num(s.pk.commit)}`);
      else if (s.unread) parts.push(`Peacekeeper node ${s.unread.node}, which this browser cannot read`);
      else parts.push(s.up ? 'no Peacekeeper' : s.why === 'refused' ? 'they refuse this page' : s.why ? 'no answer that this browser takes' : 'none answering');
      line = parts.join(', ');
    }
    notePage(s.why);
    noteWarnings();
    // Keep the last disk reading if a nearly full node stops answering.
    noteDisks(s.low.filter(n => !cluster.report || !n.up));
    noteUpdates();
    const word = s.why ? 'Not known' : s.unread || (!cluster.report && s.up && s.pk) ? 'Partly seen' : STATE_WORD[s.state];
    health.querySelector('.state-word').textContent = word;
    healthText.textContent = line;
    const known = new Set(cluster.nodes.filter(n => n.up && n.status.version).map(n => n.status.version));
    const labels = [...known];
    if (cluster.nodes.some(n => !n.up || !n.status.version)) labels.push('not known');
    const version = labels.join(', ');
    versions.textContent = version ? `Version${labels.length > 1 ? 's' : ''} ${version}` : '';
    versionNote.hidden = known.size < 2;
    document.title = s.asked && s.total ? `nadb ${version}: ${word.toLowerCase()}, ${line}` : 'nadb console';
    tables.onCluster();
    imports.onCluster();
    access.onCluster();
  });

  function route() {
    const h = decodeURIComponent(location.hash.replace(/^#\/?/, ''));
    const [screen, ...rest] = h.split('/');
    const name = Object.hasOwn(screens, screen) ? screen : 'cluster';
    for (const [k, node] of Object.entries(screens)) node.hidden = k !== name;
    for (const t of tabs) t.setAttribute('aria-current', t.dataset.screenLink === name ? 'page' : 'false');
    if (name === 'tables') tables.show(rest.join('/') || null);
    if (name === 'imports') imports.show(); else imports.hide();
    if (name === 'access') access.show(rest[0]); else access.hide();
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
