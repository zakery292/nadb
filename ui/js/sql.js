// Only the Peacekeeper named by the login sees the query. Never store its
// text or result in the address bar, history or browser storage.
import { el, sendJson, visible } from './util.js';
import { user, tokenFor } from './login.js';

export function mountSql(root, cluster) {
  const db = el('input', { id: 'query-db', value: 'main', autocomplete: 'off', spellcheck: false });
  const sql = el('textarea', { id: 'query-text', rows: 5, spellcheck: false, autocomplete: 'off',
    attrs: { 'aria-describedby': 'query-help', 'aria-keyshortcuts': 'Control+Enter Meta+Enter' } });
  const run = el('button', { class: 'primary', text: 'Run query', type: 'submit', disabled: true });
  const stop = el('button', { text: 'Stop', type: 'button', disabled: true });
  const why = el('p', { class: 'muted' });
  const status = el('p', { attrs: { role: 'status' } });
  const results = el('section', { class: 'panel query-results', hidden: true });
  const form = el('form', { class: 'panel query' },
    el('h2', { text: 'Read data with SQL' }),
    el('p', { id: 'query-help', text: 'Run one SELECT, SHOW, EXPLAIN SELECT or DESCRIBE. You can only read what your account allows. No changes or locks.' }),
    el('p', { class: 'small muted', text: 'Up to 10 seconds, 1,000 rows and 4 MiB. One query at a time per account.' }),
    el('label', { htmlFor: db.id, text: 'Database' }), db,
    el('label', { htmlFor: sql.id, text: 'SQL statement' }), sql,
    el('div', { class: 'query-actions' }, run, stop, el('span', { class: 'muted small', text: 'Ctrl or ⌘ + Enter to run' })),
    why, status);
  root.append(form, results);
  let active = null;

  function onCluster() {
    const pk = cluster.peacekeeper();
    why.textContent = !user() ? 'Log in to run a query.' :
      !pk || !tokenFor(pk.base) ? 'Waiting for a Peacekeeper you can reach.' :
      !pk.status.read_sql ? 'SQL support on the Peacekeeper is not known. Check its version.' : '';
    run.disabled = !!active || !!why.textContent || !sql.value.trim();
    db.readOnly = sql.readOnly = !!active;
    stop.disabled = !active || active.stopping;
  }
  sql.addEventListener('input', onCluster);
  sql.addEventListener('keydown', event => {
    if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
      event.preventDefault();
      if (!run.disabled) form.requestSubmit();
    }
  });
  form.addEventListener('submit', async event => {
    event.preventDefault();
    onCluster();
    if (run.disabled) return;
    const id = Array.from(crypto.getRandomValues(new Uint32Array(4))).join('-');
    const url = cluster.peacekeeper().base + '/api/sql';
    active = { url, id };
    results.hidden = true;
    results.replaceChildren();
    status.className = '';
    status.textContent = 'Running…';
    onCluster();
    stop.focus();
    const r = await sendJson(url, { id, sql: sql.value, db: db.value.trim() }, 13000);
    const focus = document.activeElement === stop || document.activeElement === document.body;
    active = null;
    onCluster();
    if (focus && !root.hidden) run.focus();
    if (!r.ok || !Array.isArray(r.columns) || !Array.isArray(r.rows)) {
      status.className = 'error';
      status.textContent = (r.code || r.error) === 'not_leader'
        ? 'This node no longer leads. Wait for the Peacekeeper to appear on the Cluster screen, then run the query again.'
        : r.detail || r.error || 'No result. Check the Peacekeeper and try again.';
      return;
    }
    status.textContent = r.rows.length + (r.rows.length === 1 ? ' row' : ' rows') + ' in ' + r.ms + ' ms.';
    show(results, r);
  });
  stop.addEventListener('click', async () => {
    const job = active;
    if (!job || job.stopping) return;
    job.stopping = true;
    status.textContent = 'Stopping…';
    onCluster();
    // A quick click can reach the node before the query. Keep the same
    // node and id across elections and wait for the original answer.
    while (active === job) {
      const r = await sendJson(job.url + '/stop', { id: job.id }, 4000);
      if (active !== job || r.found) return;
      if (!r.ok) {
        status.textContent = 'Could not confirm Stop. The 10 second limit still applies.';
        job.stopping = false;
        return onCluster();
      }
      await new Promise(resolve => setTimeout(resolve, 200));
    }
  });
  return { onCluster };
}

function show(root, { columns, rows }) {
  const body = el('tbody');
  const first = el('button', { text: 'Previous' });
  const next = el('button', { text: 'Next' });
  const count = el('span', { attrs: { role: 'status' } });
  const scroll = el('div', { class: 'scroll-x', tabIndex: 0, attrs: { role: 'region', 'aria-label': 'Query results' } },
    el('table', {}, el('thead', {}, el('tr', {}, columns.map(text => el('th', { text: visible(text), scope: 'col' })))), body));
  // Keep wide results from creating thousands of cells at once.
  const size = Math.max(1, Math.min(50, Math.floor(2000 / Math.max(1, columns.length))));
  let start = 0;
  function page(at) {
    start = at;
    const end = Math.min(start + size, rows.length);
    first.disabled = !start;
    next.disabled = end >= rows.length;
    count.textContent = 'Rows ' + (start + 1) + '–' + end + ' of ' + rows.length;
    body.replaceChildren(...rows.slice(start, end).map(row => el('tr', {}, row.map(v =>
      v === null ? el('td', { class: 'null', text: 'NULL' }) : el('td', { text: String(v) })))));
    scroll.scrollLeft = 0;
  }
  first.onclick = () => page(start - size);
  next.onclick = () => page(start + size);
  if (rows.length > size) root.append(el('div', { class: 'query-actions' }, first, next, count));
  root.append(scroll);
  page(0);
  root.hidden = false;
}
