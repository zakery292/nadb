// Databases and tables: the catalogue from /api/tables, row counts on
// demand (one at a time), and a paged row browser over /api/rows.
import { el, getJson, num, indentJson, took, visible } from './util.js';
import { user } from './login.js';

const TABLES_TIMEOUT = 10000;
const ROWS_TIMEOUT = 20000;
const COUNT_TIMEOUT = 610000;  // the node allows a count 600 s
const COUNT_CONCURRENCY = 1;
const TRUNC = 64;              // characters shown before "more"

const FEATURES = [
  ['columns', 'Columns'],
  ['pk_columns', 'Key columns'],
  ['indexes', 'Indexes'],
  ['unique', 'Unique indexes'],
  ['foreign_keys', 'Foreign keys'],
  ['generated', 'Generated columns'],
  ['auto_increment', 'Auto increment'],
  ['auto_timestamps', 'Automatic timestamps'],
  ['folded_text', 'Case-insensitive text'],
  ['choice', 'ENUM / SET columns'],
  ['json', 'JSON columns'],
];

export function mountTables(root, cluster) {
  const st = {
    tables: null, error: null, loadingList: false, source: null,
    filter: '', selected: null, held: [],
    counts: new Map(),   // name -> {state:'queued'|'running'|'done'|'error', rows, at, error, started}
    queue: [], running: 0,
    readPref: null,
  };

  // Layout.
  const filter = el('input', { type: 'search', id: 'table-filter', placeholder: 'Filter tables', attrs: { 'aria-controls': 'table-list', autocomplete: 'off', spellcheck: 'false' } });
  const reload = el('button', { type: 'button', class: 'quiet', text: 'Reload list' });
  const listMeta = el('p', { class: 'muted small' });
  const list = el('nav', { id: 'table-list', class: 'table-list', attrs: { 'aria-label': 'Tables by database' } });
  const detail = el('div', { class: 'table-detail' });
  root.append(el('div', { class: 'tables-layout' },
    el('aside', { class: 'panel sidebar' },
      el('label', { class: 'sr-only', attrs: { for: 'table-filter' }, text: 'Filter tables' }),
      el('div', { class: 'row-gap' }, filter, reload), listMeta, list),
    el('section', { class: 'panel main', attrs: { 'aria-live': 'off' } }, detail)));

  filter.addEventListener('input', () => { st.filter = filter.value.trim().toLowerCase(); renderList(); });
  reload.addEventListener('click', () => loadList(true));

  async function loadList(force) {
    if (st.loadingList || (st.tables && !force)) return;
    const node = cluster.readNode(st.readPref);
    if (!node && cluster.round === 0) return; // first poll not back yet; onCluster() retries
    if (!node) { st.error = 'No data node is answering. The table list is read from a data node.'; renderList(); return; }
    st.loadingList = true; st.error = null; renderList();
    const [r, a] = await Promise.all([getJson(cluster.readUrl(node, '/api/tables'), TABLES_TIMEOUT), user() ? getJson(node.base + '/api/access', TABLES_TIMEOUT) : {}]);
    st.held = (a.me && a.me.held) || [];
    st.loadingList = false;
    if (r.ok) { st.tables = r.tables; st.source = node.label + (r.local ? ' (its own copy: may be behind)' : ''); }
    else { st.error = `Could not read tables from ${node.label}: ${r.error}.`; st.errorAt = Date.now(); }
    renderList();
    renderDetail();
  }

  function groups() {
    const by = new Map();
    for (const t of st.tables || []) {
      const dot = t.name.indexOf('.');
      const db = dot > 0 ? t.name.slice(0, dot) : '(no database)';
      if (st.filter && !t.name.toLowerCase().includes(st.filter)) continue;
      if (!by.has(db)) by.set(db, []);
      by.get(db).push(t);
    }
    for (const arr of by.values()) arr.sort((a, b) => a.name.localeCompare(b.name));
    return [...by.entries()].sort((a, b) => a[0].localeCompare(b[0]));
  }

  function renderList() {
    if (st.loadingList) { listMeta.textContent = 'Reading the table list…'; return; }
    if (st.error) { listMeta.textContent = st.error; list.replaceChildren(); return; }
    if (!st.tables) { listMeta.textContent = 'Waiting for a data node…'; return; }
    const gs = groups();
    const dbCount = new Set(st.tables.map((t) => t.name.split('.')[0])).size;
    listMeta.textContent = `${dbCount} databases, ${st.tables.length} tables. Open a database to see its tables. Read from ${st.source}.`;
    if (!st.tables.length) { list.replaceChildren(el('p', { class: 'muted' }, user() ? 'No table that you may read.' : 'This node holds no tables yet.')); return; }
    if (!gs.length) { list.replaceChildren(el('p', { class: 'muted', text: 'No table matches the filter.' })); return; }
    const focused = list.contains(document.activeElement) ? document.activeElement.getAttribute('href') : null;
    const scroll = list.scrollTop;
    const open = new Set([...list.querySelectorAll('details[open]')].map((d) => d.dataset.db));
    const first = list.childElementCount === 0;
    list.replaceChildren(...gs.map(([db, ts]) => {
      const isOpen = first || st.filter || open.has(db) || (st.selected && st.selected.startsWith(db + '.'));
      return el('details', { open: !!isOpen, dataset: { db } },
        el('summary', {}, el('span', { class: 'db', text: visible(db) }), el('span', { class: 'muted count', text: ts.length === 1 ? '1 table' : `${ts.length} tables` })),
        el('ul', {}, ts.map((t) => {
          const c = st.counts.get(t.name);
          return el('li', {}, el('a', {
            href: '#/tables/' + encodeURIComponent(t.name),
            attrs: { 'aria-current': st.selected === t.name ? 'page' : null },
          }, el('span', { text: visible(t.name.slice(db.length + 1) || t.name) }),
          c && c.state === 'done' ? el('span', { class: 'muted count', text: num(c.rows) }) : null));
        })));
    }));
    list.scrollTop = scroll;
    if (focused) { const a = [...list.querySelectorAll('a')].find((x) => x.getAttribute('href') === focused); if (a) a.focus({ preventScroll: true }); }
  }

  // Counting: a small queue so a click never fires more than one heavy count per node.
  function requestCount(name) {
    const c = st.counts.get(name);
    if (c && (c.state === 'queued' || c.state === 'running')) return;
    st.counts.set(name, { state: 'queued' });
    st.queue.push(name);
    pump(); renderDetail();
  }
  function pump() {
    while (st.running < COUNT_CONCURRENCY && st.queue.length) {
      const name = st.queue.shift();
      const node = cluster.readNode(st.readPref);
      const c = { state: 'running', started: Date.now(), node: node && node.label };
      st.counts.set(name, c);
      if (!node) { st.counts.set(name, { state: 'error', error: 'no data node is answering' }); continue; }
      st.running++;
      getJson(cluster.readUrl(node, '/api/count?table=' + encodeURIComponent(name)), COUNT_TIMEOUT).then((r) => {
        st.running--;
        st.counts.set(name, r.ok ? { state: 'done', rows: r.rows, at: r.at, node: node.label, ms: r.ms, wall_ms: r.wall_ms } : { state: 'error', error: countError(r.error) });
        renderList(); renderDetail(); pump();
      });
    }
  }
  setInterval(() => { if (st.selected && st.counts.get(st.selected)?.state === 'running') renderCount(); }, 500);

  // Detail + browser.
  let countBox = null;
  let built = { name: null, tables: null };
  const browser = makeBrowser(cluster, () => st.readPref, (b) => { st.readPref = b; });

  function renderDetail() {
    const name = st.selected;
    if (!name) {
      built = { name: null, tables: null };
      detail.replaceChildren(el('h2', { text: 'Databases' }), st.tables && !st.tables.length && user() ? el('p', {}, 'There is no table that you may read. Somebody who administers the accounts can give you the right. ', el('a', { href: '#/access/me', text: 'What you may do' })) : el('p', { class: 'muted', text: 'Open a database on the left and choose a table to see its columns and browse its rows.' }));
      return;
    }
    const t = (st.tables || []).find((x) => x.name === name);
    const dot = name.indexOf('.');
    const head = el('h2', { class: 'table-title' }, el('span', { class: 'muted', text: visible(name.slice(0, dot + 1)) }), visible(name.slice(dot + 1)));
    if (!st.tables || !t) built = { name: null, tables: null };
    if (!st.tables) { detail.replaceChildren(head, el('p', { class: 'muted', text: 'Reading the table list…' })); return; }
    if (!t) { detail.replaceChildren(head, el('p', { text: user() ? 'No table with this name that you may read. It may have been dropped, or your rights changed: reload the list, or see what you may do on the Access page.' : 'No table with this name on the node. It may have been dropped; reload the list.' })); return; }
    const facts = el('dl', { class: 'facts' }, FEATURES.map(([k, label]) => {
      const v = t[k];
      const val = typeof v === 'boolean' ? (v ? 'Yes' : 'No') : num(v);
      return el('div', { class: (v === 0 || v === false) ? 'zero' : '' }, el('dt', { text: label }), el('dd', { text: val }));
    }));
    // Rebuild only when the table or the list changed: moving the browser would lose its scroll position.
    if (built.name !== name || built.tables !== st.tables) {
      const tableChanged = built.name !== name;
      countBox = el('div', { class: 'count-box' });
      detail.replaceChildren(head, st.held.includes(name) ? el('p', { class: 'notice', text: 'Row policies hold for you here: you see and count only the rows they let you, and there may be more.' }) : '', el('div', { class: 'detail-top' }, facts, countBox), browser.root);
      built = { name, tables: st.tables };
      if (tableChanged) browser.open(name);
    }
    renderCount();
  }

  function renderCount() {
    if (!countBox || !st.selected) return;
    const name = st.selected;
    const c = st.counts.get(name);
    const btn = el('button', { type: 'button', text: c && c.state === 'done' ? 'Count again' : 'Count rows', on: { click: () => requestCount(name) } });
    let msg;
    if (!c) msg = el('p', { class: 'muted small', text: 'Exact count, by the narrowest index, on its own thread on the node.' });
    else if (c.state === 'queued') { btn.disabled = true; msg = el('p', { class: 'small', text: 'Waiting for another count to finish…' }); }
    else if (c.state === 'running') {
      btn.disabled = true;
      const secs = Math.floor((Date.now() - c.started) / 1000);
      msg = el('p', { class: 'small' }, el('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }), `Counting on ${c.node}… ${secs} s`);
    } else if (c.state === 'done') {
      msg = el('p', {}, el('strong', { class: 'big-num', text: num(c.rows) }), ` ${c.rows === 1 ? 'row' : 'rows'}`, el('span', { class: 'muted small', text: ` at log index ${num(c.at)}, from ${c.node}` }),
        el('br'), el('span', { class: 'small', text: took(c) }));
    } else msg = el('p', { class: 'error small', text: `Count failed: ${c.error}.` });
    countBox.replaceChildren(msg, btn);
  }

  return {
    show(name) {
      if (name !== st.selected) { st.selected = name; renderList(); }
      loadList(false);
      renderDetail();
    },
    onCluster() {
      // Retry a failed list read at most every ten seconds.
      if (!st.tables && !st.loadingList && cluster.readNode() && Date.now() - (st.errorAt || 0) > 10000) loadList(false);
    },
  };
}

function countError(e) {
  if (e === 'busy') return 'the node is running too many counts; try again shortly';
  if (e === 'no_table') return 'the table no longer exists';
  if (e === 'timeout' || e === 'no reply in time') return 'the node did not finish in 10 minutes';
  return e || 'unknown error';
}

// ---------------------------------------------------------------------------
// Row browser.

function makeBrowser(cluster, getPref, setPref) {
  const st = { table: null, cursors: [null], page: 0, limit: 50, data: null, error: null, loading: false, ctl: null, node: null };
  const root = el('section', { class: 'browser', attrs: { 'aria-labelledby': 'h-rows' } });
  const h = el('h3', { id: 'h-rows', text: 'Rows' });
  const limitSel = el('select', { id: 'rows-limit' }, [50, 100, 250, 1000].map((n) => el('option', { value: String(n), text: String(n) })));
  const nodeSel = el('select', { id: 'rows-node' });
  const first = el('button', { type: 'button', class: 'quiet', text: 'First page' });
  const prev = el('button', { type: 'button', text: 'Previous' });
  const next = el('button', { type: 'button', text: 'Next' });
  const status = el('p', { class: 'muted small rows-status', attrs: { 'aria-live': 'polite' } });
  const grid = el('div', { class: 'grid-wrap', attrs: { tabindex: '0', role: 'region', 'aria-label': 'Rows (scrolls sideways)' } });
  root.append(h,
    el('div', { class: 'toolbar' },
      el('label', { attrs: { for: 'rows-limit' } }, 'Rows per page ', limitSel),
      el('label', { attrs: { for: 'rows-node' } }, 'Read from ', nodeSel),
      el('span', { class: 'spacer' }), first, prev, next),
    status, grid);

  limitSel.addEventListener('change', () => { st.limit = Number(limitSel.value); restart(); });
  nodeSel.addEventListener('change', () => { setPref(nodeSel.value || null); load(); });
  first.addEventListener('click', restart);
  prev.addEventListener('click', () => { if (st.page > 0) { st.page--; load(); } });
  next.addEventListener('click', () => {
    if (st.data && st.data.next) { st.cursors[st.page + 1] = st.data.next; st.page++; st.cursors.length = st.page + 1; load(); }
  });

  function refreshNodes() {
    const data = cluster.nodes.filter((n) => n.up && n.status.kind === 'data');
    const cur = getPref() || '';
    const opts = [el('option', { value: '', text: 'Any data node (a follower first)' })]
      .concat(data.map((n) => el('option', { value: n.base, text: `Node ${n.status.node} (${n.status.role}), ${n.label}` })));
    // Only rebuild when the set changed, so an open select is not disturbed.
    const sig = opts.map((o) => o.value + o.textContent).join('|');
    if (nodeSel.dataset.sig !== sig) { nodeSel.replaceChildren(...opts); nodeSel.dataset.sig = sig; }
    nodeSel.value = cur;
  }
  cluster.on(refreshNodes);

  function restart() { st.cursors = [null]; st.page = 0; load(); }

  async function load() {
    if (!st.table) return;
    if (st.ctl) st.ctl.abort();
    const ctl = st.ctl = new AbortController();
    const node = cluster.readNode(getPref());
    st.loading = true; st.error = null; render();
    if (!node) { st.loading = false; st.error = 'No data node is answering.'; render(); return; }
    const after = st.cursors[st.page];
    const url = cluster.readUrl(node, `/api/rows?table=${encodeURIComponent(st.table)}&limit=${st.limit}` + (after ? `&after=${after}` : ''));
    const r = await getJson(url, ROWS_TIMEOUT, ctl.signal);
    if (ctl !== st.ctl) return; // superseded
    st.loading = false; st.node = node.label + (r.local ? ' (its own copy: may be behind)' : '');
    if (r.ok) st.data = r; else { st.error = `Could not read rows from ${node.label}: ${r.error}.`; }
    render();
  }

  function render() {
    prev.disabled = st.loading || st.page === 0;
    first.disabled = st.loading || st.page === 0;
    next.disabled = st.loading || !st.data || !st.data.next;
    root.setAttribute('aria-busy', st.loading ? 'true' : 'false');
    if (st.loading) { status.textContent = 'Reading rows…'; grid.classList.add('stale'); return; }
    grid.classList.remove('stale');
    if (st.error) { status.textContent = st.error; status.classList.add('error'); return; }
    status.classList.remove('error');
    const d = st.data;
    if (!d) return;
    const startRow = st.page * st.limit + 1;
    status.textContent = d.rows.length
      ? `Page ${st.page + 1}: rows ${num(startRow)} to ${num(startRow + d.rows.length - 1)} in key order${d.next ? '' : ' (last page)'}, at log index ${num(d.at)}, from ${st.node}. ${took(d)}.`
      : (st.page === 0 ? 'This table is empty.' : 'No more rows.') + (took(d) ? ` ${took(d)}.` : '');
    grid.replaceChildren(rowsTable(d));
  }

  return {
    root,
    open(table) {
      st.table = table; st.data = null; st.cursors = [null]; st.page = 0;
      grid.replaceChildren();
      refreshNodes();
      load();
    },
  };
}

function rowsTable(d) {
  const cols = d.columns;
  const kinds = cols.map(colKind);
  return el('table', { class: 'rows' },
    el('thead', {}, el('tr', {}, cols.map((c, i) => el('th', {
      scope: 'col', class: kinds[i] === 'num' ? 'num' : '',
      attrs: { title: `${visible(c.name)}: ${c.type}${c.nullable ? ', may be null' : ', never null'}${c.pk ? ', part of the primary key' : ''}` },
    }, el('span', { class: 'col-name' }, c.pk ? el('span', { class: 'pk', text: 'PK' }) : null, visible(c.name)),
    el('span', { class: 'col-type', text: c.type + (c.nullable ? '' : ', not null') }))))),
    el('tbody', {}, d.rows.map((row) => el('tr', {}, row.map((v, i) => cell(v, cols[i], kinds[i]))))));
}

function colKind(c) {
  const t = c.type;
  if (t === 'json') return 'json';
  if (t === 'bytes') return 'bytes';
  if (/^(u?int\d+|float\d+|decimal)/.test(t)) return 'num';
  return 'text';
}

function cell(v, col, kind) {
  if (v === null) return el('td', { class: 'null' }, el('span', { text: 'null' }));
  if (typeof v === 'object' && typeof v.hex === 'string') return longCell('0x' + v.hex, 'hex mono', 'hex', v.hex.length / 2 + ' bytes');
  if (typeof v === 'number' || (kind === 'num' && typeof v === 'string')) {
    // Large integers and decimals arrive as strings: shown exactly as given.
    return el('td', { class: 'num mono', text: String(v) });
  }
  if (typeof v === 'boolean') return el('td', { text: String(v) });
  const s = String(v);
  if (kind === 'json') return longCell(s, 'json mono', 'json');
  if (s === '') return el('td', { class: 'empty' }, el('span', { text: 'empty' }));
  return longCell(s, '', 'text');
}

function longCell(s, cls, mode, extra) {
  const td = el('td', { class: cls });
  if (s.length <= TRUNC && mode !== 'json') { td.textContent = s; if (extra) td.title = extra; return td; }
  if (s.length <= TRUNC) {
    // Short JSON still gets the pretty view on demand only if it has structure.
    if (!/[{[]/.test(s)) { td.textContent = s; return td; }
  }
  const short = el('span', { class: 'short', text: s.length > TRUNC ? s.slice(0, TRUNC) + '…' : s });
  const btn = el('button', { type: 'button', class: 'more', attrs: { 'aria-expanded': 'false' }, text: 'more' });
  btn.title = `${extra || s.length.toLocaleString('en-GB') + ' characters'}; show all`;
  let full = null;
  btn.addEventListener('click', () => {
    const open = btn.getAttribute('aria-expanded') === 'true';
    if (open) { full.remove(); short.hidden = false; btn.textContent = 'more'; btn.setAttribute('aria-expanded', 'false'); td.classList.remove('open'); return; }
    if (!full) {
      let text = s;
      if (mode === 'json') text = indentJson(s) ?? s;
      if (mode === 'hex') text = s.slice(2).replace(/(.{2})/g, '$1 ').replace(/((?:\S\S ){16})/g, '$1\n').trim();
      full = el('pre', { class: 'full', text });
    }
    short.hidden = true; td.insertBefore(full, btn); btn.textContent = 'less'; btn.setAttribute('aria-expanded', 'true'); td.classList.add('open');
  });
  td.append(short, btn);
  return td;
}
