// Imports: restores recorded by `nadb restore` in the replicated tables
// nadb_system.imports and nadb_system.import_progress (see restore.rs,
// `Journal`). A restore writes a `running` row when it starts, a progress row
// about every 5 s, and a second imports row when it ends (state done or
// failed) whose report JSON names the first row ("import_id") and holds the
// parity report. Only measured figures are shown.
import { el, svg, getJson, num, duration, visible } from './util.js';

const POLL_MS = 5000;
const TIMEOUT_MS = 10000;
const PAGE = 1000;
const MAX_PAGES = 50;
/** No progress row for this long while running: the restore has probably stopped. */
const STALE_MS = 120000;

const SKIP_REASON = {
  SET: 'session settings',
  LOCK: 'table locks',
  UNLOCK: 'table locks',
  ALTER: 'key toggles around each table\u2019s rows (DISABLE/ENABLE KEYS)',
  USE: 'database selection (the target is named on the command line)',
  CREATE: 'CREATE DATABASE (the target is named on the command line)',
  DROP: 'DROP DATABASE',
};

const FEATURES = [
  ['secondary_indexes', 'Secondary indexes', 'ordered index ranges in the engine'],
  ['unique_keys', 'Unique keys', 'enforced on every write (case-insensitive where MySQL was)'],
  ['foreign_keys', 'Foreign keys', 'enforced on every write: RESTRICT, NO ACTION, CASCADE and SET NULL'],
  ['generated_columns', 'Generated columns', 'computed on the Peacekeeper, identical on every node'],
  ['auto_increment', 'Auto-increment', 'counters in the catalog, decided by the Peacekeeper'],
  ['auto_timestamps', 'Automatic timestamps', 'time decided once per statement, shipped in the log'],
  ['folded_text', 'Case-insensitive text (*_ci)', '\u2018folded\u2019 text (case and accent blind)'],
  ['choice', 'ENUM / SET columns', '\u2018choice\u2019 columns, members checked'],
  ['json', 'JSON columns', 'JSON text (path queries come with the query layer)'],
];

export function mountImports(root, cluster) {
  const meta = el('p', { class: 'muted small' });
  const list = el('ol', { class: 'imports-list', attrs: { reversed: true } });
  const drivers = el('div', {});
  root.append(el('section', { class: 'panel', attrs: { 'aria-labelledby': 'h-drivers' } },
    el('h2', { id: 'h-drivers', text: 'Driver compatibility' }),
    el('p', { class: 'muted small', text: 'Application database drivers run against nadb by compat/check.js: each check is a query or a write a real application makes, with the answer it must give. The figures are from the last run saved to the console (check.js --json ui/compat.json), not live.' }),
    drivers));
  root.append(el('section', { class: 'panel', attrs: { 'aria-labelledby': 'h-imports' } },
    el('h2', { id: 'h-imports', text: 'Imports' }),
    el('p', { class: 'muted small', text: 'Dumps loaded with nadb restore, newest first. Each restore records itself in the cluster while it runs. A check with --verify-only writes nothing, so it is not listed here.' }),
    meta, list));

  const st = { visible: false, timer: null, busy: false, data: null, error: null, at: null, source: null, open: new Set(), closed: new Set() };

  async function readAll(node, table) {
    const rows = [];
    let after = '', columns = null;
    for (let i = 0; i < MAX_PAGES; i++) {
      const r = await getJson(cluster.readUrl(node, `/api/rows?table=${table}&limit=${PAGE}${after ? '&after=' + after : ''}`), TIMEOUT_MS);
      if (!r.ok) return r;
      columns = r.columns;
      rows.push(...r.rows);
      if (!r.next) break;
      after = r.next;
    }
    const idx = Object.fromEntries((columns || []).map((c, i) => [c.name, i]));
    return { ok: true, rows: rows.map((row) => Object.fromEntries(Object.entries(idx).map(([k, i]) => [k, row[i]]))) };
  }

  async function load() {
    if (st.busy) return;
    const node = cluster.readNode();
    if (!node) {
      if (cluster.round > 0) { st.error = 'No data node is answering. Imports are read from a data node.'; render(); }
      return;
    }
    st.busy = true;
    const [imp, prog, drv] = await Promise.all([readAll(node, 'nadb_system.imports'), readAll(node, 'nadb_system.import_progress'), getJson(`${node.base}/compat.json`, TIMEOUT_MS)]);
    st.busy = false;
    try { st.drivers = cleanDrivers(drv); } catch { st.drivers = { at: '', compared_with_mysql: false, results: [], groups: Object.create(null) }; }
    if (!imp.ok && imp.error === 'no_table') { st.data = { imports: [], progress: [] }; st.error = null; }
    else if (imp.code === 'denied') { st.denied = true; st.error = 'You may not see the imports: it takes SELECT on nadb_system.imports and nadb_system.import_progress. Somebody who administers the accounts can give it.'; }
    else if (!imp.ok) { st.error = `Could not read the imports from ${node.label}: ${imp.error}.`; }
    else {
      st.data = { imports: imp.rows, progress: prog.ok ? prog.rows : [] };
      st.error = null;
    }
    st.at = Date.now(); st.source = node.label;
    render();
  }

  function schedule() {
    clearTimeout(st.timer);
    if (!st.visible || st.denied) return; // (asked again when the page is opened again)
    st.timer = setTimeout(async () => { await load(); schedule(); }, POLL_MS);
  }

  function render() {
    // A bad report file must not stop the import records below it.
    try { drivers.replaceChildren(driverReport(st.drivers)); }
    catch (e) { drivers.replaceChildren(el('p', { class: 'error', text: `The saved report could not be shown: ${e && e.message}` })); }
    if (st.error) meta.textContent = st.error;
    else if (!st.data) meta.textContent = 'Reading the import records\u2026';
    else meta.textContent = `Read from ${st.source}; refreshed every ${POLL_MS / 1000} s.`;
    if (!st.data) return;
    const imports = model(st.data.imports, st.data.progress, Date.now());
    if (!imports.length) {
      list.replaceChildren(el('li', { class: 'muted', text: 'No imports recorded yet. Run nadb restore DUMP.sql --db NAME against this cluster.' }));
      return;
    }
    const newestDone = imports.find((i) => i.report);
    list.replaceChildren(...imports.map((i) => item(i, i === newestDone)));
  }

  function item(i, newestDone) {
    const state = STATE[i.state];
    const started = i.started ? utc(i.started) : null;
    const head = el('div', { class: 'imp-head' },
      el('span', { class: 'imp-file', text: i.file || 'unnamed file' }),
      el('span', { class: 'muted', text: `into database ${i.target && visible(i.target) || '\u2013'}` }),
      el('span', { class: 'state ' + i.state, text: state.word }),
      started ? el('span', { class: 'muted small', text: `started ${when(started)}` }) : null);
    const body = [];
    body.push(el('p', { class: 'small', text: state.text(i) }));
    if (!i.report) {
      const p = i.lastProgress;
      if (p) {
        const pct = Math.max(0, Math.min(100, p.pct || 0));
        body.push(el('div', { class: 'bar', attrs: { role: 'progressbar', 'aria-valuemin': 0, 'aria-valuemax': 100, 'aria-valuenow': pct.toFixed(1), 'aria-label': 'Share of the dump read' } },
          el('span', { ref: (e) => { e.style.width = `${pct}%`; } })));
        body.push(el('p', { class: 'small' },
          `${pct.toFixed(1)} % of the dump read \u00b7 ${num(p.rows_confirmed)} rows confirmed written \u00b7 ${fmtRate(p.rows_per_s)} rows/s over the last 5 s \u00b7 ${num(p.statements)} statements sent \u00b7 last update ${when(utc(p.at))}`));
        body.push(rateSpark(i.progress));
      }
    } else {
      const key = i.id;
      const open = st.open.has(key) || (newestDone && !st.closed.has(key));
      const sum = el('summary', { text: 'Compatibility report' });
      const det = el('details', { open }, sum, report(i.report));
      // Remember only what the reader chose (a details element built open
      // also fires "toggle", so that event cannot tell).
      sum.addEventListener('click', () => {
        if (det.open) { st.open.delete(key); st.closed.add(key); } else { st.open.add(key); st.closed.delete(key); }
      });
      body.push(det);
    }
    return el('li', { class: 'imp' }, head, ...body);
  }

  return {
    show() { st.visible = true; st.denied = false; load(); schedule(); },
    hide() { st.visible = false; clearTimeout(st.timer); },
    onCluster() { if (st.visible && !st.data && !st.busy && !st.denied) load(); },
  };
}

/** Pair each start row with its outcome row and its progress rows. Newest first. */
function model(rows, progress, now) {
  const starts = new Map();
  const out = [];
  for (const r of rows) {
    let rep = null;
    if (r.report != null) { try { rep = JSON.parse(r.report); } catch { rep = { unreadable: true }; } }
    if (!rep) starts.set(String(r.id), { ...r, progress: [], report: null });
    else r._rep = rep;
  }
  for (const p of progress) {
    const s = starts.get(String(p.import_id));
    if (s) s.progress.push(p);
  }
  for (const r of rows) {
    if (!r._rep) continue;
    const s = starts.get(String(r._rep.import_id));
    if (s) { s.report = r._rep; s.state = r.state; s.endId = r.id; }
    else out.push({ ...r, report: r._rep, progress: [] }); // an outcome without its start row
  }
  for (const s of starts.values()) {
    s.progress.sort((a, b) => (utc(a.at) - utc(b.at)) || (a.id > b.id ? 1 : -1));
    s.lastProgress = s.progress[s.progress.length - 1] || null;
    if (!s.report) {
      const lastAt = s.lastProgress ? utc(s.lastProgress.at) : utc(s.started);
      s.quietMs = now - lastAt;
      if (s.quietMs > STALE_MS) s.state = 'stalled';
      else if (!s.lastProgress) s.state = 'starting';
      else if (s.lastProgress.pct >= 100) s.state = 'checking';
      else s.state = 'running';
    }
    out.push(s);
  }
  for (const i of out) if (!STATE[i.state]) i.state = i.report && i.report.at_parity ? 'done' : 'failed';
  return out.sort((a, b) => (utc(b.started) - utc(a.started)) || (a.id < b.id ? 1 : -1));
}

const STATE = {
  starting: { word: 'Starting', text: () => 'Started; the first progress record comes after about 5 s.' },
  running: { word: 'Running', text: () => 'Loading the dump.' },
  checking: { word: 'Checking parity', text: () => 'The whole dump is loaded; now comparing row counts and content checksums table by table.' },
  stalled: { word: 'No longer reporting', text: (i) => `No progress recorded for ${duration(i.quietMs)} (a running restore records one every 5 s). It was probably stopped before it finished, so it has no report.` },
  done: { word: 'Done, at parity', text: (i) => doneText(i.report) },
  failed: { word: 'Failed', text: (i) => `Not at parity: ${i.report.verdict || 'see the report'}. ` + doneText(i.report) },
};

function doneText(r) {
  if (!r || r.unreadable) return 'The report could not be read.';
  const parts = [];
  if (r.rows) parts.push(`${num(r.rows.confirmed)} of ${num(r.rows.in_dump)} rows written`);
  if (r.tables) parts.push(`${num(r.tables.matched)} of ${num(r.tables.total)} tables identical`);
  if (typeof r.duration_s === 'number') parts.push(`took ${dur(r.duration_s)}`);
  if (typeof r.rows_per_s === 'number') parts.push(`${fmtRate(r.rows_per_s)} rows/s while loading`);
  return parts.join(' \u00b7 ') + '.';
}

/** The report file as read, or null when there is none. Hand-made or
 *  corrupt files are reduced to well-formed checks, and the per-driver
 *  totals are counted from those checks rather than trusted (review of
 *  0739086: {"results":[null]} threw and stopped the screen). */
function cleanDrivers(d) {
  if (!d || typeof d !== 'object' || !Array.isArray(d.results)) return null;
  // Only primitives become text: an object may have no usable toString
  // (review of bcdd7aa).
  const str = (v) => (typeof v === 'string' ? v : typeof v === 'number' || typeof v === 'boolean' ? String(v) : '');
  const results = d.results.filter((r) => r && typeof r === 'object').map((r) => ({
    group: str(r.group) || 'other', name: str(r.name) || '(unnamed check)', pass: r.pass === true, why: str(r.why), ms: typeof r.ms === 'number' ? r.ms : 0,
  }));
  // No prototype: a group called __proto__ is just a group.
  const groups = Object.create(null);
  for (const r of results) {
    const g = (groups[r.group] ||= { passed: 0, total: 0 });
    g.total++; if (r.pass) g.passed++;
  }
  return { at: str(d.at), compared_with_mysql: d.compared_with_mysql === true, results, groups };
}

/** The saved compat/check.js report: per driver passed of total, the
 *  failures with their reasons, and every check. */
function driverReport(d) {
  if (!d) {
    return el('div', { class: 'score placeholder' },
      el('span', { class: 'big-num', text: 'not measured on this console' }),
      el('span', { class: 'what', text: 'Run: cd compat && node check.js HOST:MYSQL_PORT --json ../ui/compat.json (against a cluster with no accounts yet, or as an account allowed everything). No figure is shown until then.' }));
  }
  if (!d.results.length) return el('p', { class: 'error', text: 'The saved report (ui/compat.json) holds no readable checks, so there is no figure. Run check.js again.' });
  const when = new Date(d.at);
  const groups = Object.entries(d.groups || {});
  const failed = d.results.filter((r) => !r.pass);
  const scores = el('div', { class: 'scores' }, ...groups.map(([g, v]) =>
    score(g, ratio(v.passed, v.total), `${num(v.passed)} of ${num(v.total)} checks passed${d.compared_with_mysql ? ', each answer also compared with MySQL\u2019s' : ''}`)));
  const byGroup = new Map();
  for (const r of d.results) { if (!byGroup.has(r.group)) byGroup.set(r.group, []); byGroup.get(r.group).push(r); }
  const all = el('details', {}, el('summary', { text: `All ${num(d.results.length)} checks` }),
    ...[...byGroup].map(([g, rs]) => el('div', {}, el('h3', { text: g }),
      el('ul', { class: 'reasons' }, ...rs.map((r) => el('li', { class: r.pass ? '' : 'bad' },
        `${r.pass ? '\u2713' : '\u2717'} ${r.name}`, r.pass ? '' : ` \u2014 ${r.why}`, el('span', { class: 'muted', text: ` (${num(r.ms)} ms)` })))))));
  return el('div', {},
    el('p', { class: 'muted small', text: `Measured ${isNaN(when) ? 'at an unknown time' : when.toLocaleString()}${d.compared_with_mysql ? ', side by side with MySQL' : ''}.` }),
    scores,
    failed.length
      ? el('div', {}, el('h3', { text: `Failing (${num(failed.length)})` }), el('ul', { class: 'reasons' }, ...failed.map((r) => el('li', { class: 'bad' }, `${r.group}: ${r.name} \u2014 ${r.why}`))))
      : el('p', { class: 'muted', text: 'Every check passed.' }),
    all);
}

function report(r) {
  if (r.unreadable) return el('p', { class: 'error', text: 'This report is not valid JSON.' });
  const t = r.tables || {}, s = r.statements || {}, rows = r.rows || {};
  const needed = (s.total ?? 0) - (s.skipped ?? 0);
  const scores = el('div', { class: 'scores' },
    score('Conversion success', ratio(rows.confirmed, rows.in_dump), `${num(rows.confirmed)} rows confirmed written of ${num(rows.in_dump)} rows in the dump; nadb counts ${num(rows.in_nadb)} now`),
    score('Statements applied', ratio(s.applied, needed), `${num(s.applied)} of the ${num(needed)} dump statements that change schema or data${s.skipped ? `; ${num(s.skipped)} more were not needed (see below)` : ''}`),
    score('Schema compatibility', ratio(t.definition_matched, t.total), `${num(t.created)} of ${num(t.total)} tables created; ${num(t.definition_matched)} with the same definition (columns, types, keys, indexes)`),
    score('Content parity', ratio(t.matched, t.total), `${num(t.matched)} of ${num(t.total)} tables with identical row count and content checksum`),
    score('Speed', typeof r.rows_per_s === 'number' ? `${fmtRate(r.rows_per_s)} rows/s` : '\u2013', `loading took ${dur(r.load_s)}; with the parity checks ${dur(r.duration_s)}`));

  const issues = el('div', {});
  const skipped = Object.entries(s.skipped_by_kind || {});
  if (skipped.length) {
    issues.append(el('h3', { text: `Statements skipped because nadb does not need them (${num(s.skipped)})` }),
      el('ul', { class: 'reasons' }, ...skipped.map(([k, v]) => el('li', {}, `${k} \u00d7${num(v)}: ${SKIP_REASON[k] || 'carries no data'}`))));
  }
  if (s.unsupported) {
    issues.append(el('h3', { text: `Statements not supported, not applied (${num(s.unsupported)})` }),
      el('ul', { class: 'reasons' }, ...(s.unsupported_reasons || []).map((x) => el('li', { class: 'mono', text: x })),
        (s.unsupported_reasons || []).length < s.unsupported ? el('li', { class: 'muted', text: `and ${num(s.unsupported - s.unsupported_reasons.length)} more` }) : null));
  }
  const counts = [['failed', 'failed'], ['unsure', 'of unknown outcome that no retry could settle'], ['unreadable', 'that could not be read']].filter(([k]) => s[k]);
  if (counts.length) {
    issues.append(el('h3', { text: 'Other statement problems' }),
      el('ul', { class: 'reasons' }, ...counts.map(([k, w]) => el('li', { class: 'bad', text: `${num(s[k])} statement(s) ${w}` }))));
  }
  if ((r.other_errors || []).length) {
    issues.append(el('h3', { text: 'Errors' }), el('ul', { class: 'reasons' }, ...r.other_errors.map((x) => el('li', { class: 'mono', text: x }))));
  }

  const f = r.features || {};
  const features = el('table', {},
    el('caption', { class: 'sr-only', text: 'MySQL features in the dump and how nadb holds them' }),
    el('thead', {}, el('tr', {}, el('th', { text: 'MySQL feature' }), el('th', { class: 'num', text: 'In the dump' }), el('th', { text: 'In nadb' }))),
    el('tbody', {}, ...FEATURES.map(([k, name, how]) => el('tr', {}, el('td', { text: name }), el('td', { class: 'num', text: num(f[k] ?? 0) }), el('td', { class: 'muted', text: how })))));

  const per = [...(r.per_table || [])].sort((a, b) => (a.matched - b.matched) || a.name.localeCompare(b.name));
  const tables = el('table', { class: 'rows' },
    el('caption', { class: 'sr-only', text: 'Each table of the dump' }),
    el('thead', {}, el('tr', {}, ...['Table', 'Rows in the dump', 'Rows in nadb', 'Rows confirmed written', 'Content', 'Definition', 'Result', 'Note']
      .map((h, i) => el('th', { class: i >= 1 && i <= 3 ? 'num' : null, text: h })))),
    el('tbody', {}, ...per.map((p) => el('tr', {},
      el('td', { class: 'mono', text: visible(p.name) }),
      el('td', { class: 'num', text: num(p.rows_in_dump) }),
      el('td', { class: 'num' + (p.rows_in_nadb !== p.rows_in_dump ? ' bad' : ''), text: p.rows_in_nadb == null ? 'could not count' : num(p.rows_in_nadb) }),
      el('td', { class: 'num', text: num(p.rows_confirmed) }),
      el('td', { class: p.content === 'differs' ? 'bad' : p.content === 'same' ? '' : 'muted', text: p.content }),
      el('td', { class: p.definition_match ? '' : 'bad', text: p.definition_match ? 'same' : 'differs' }),
      el('td', { class: p.matched ? '' : 'bad', text: p.matched ? 'identical' : 'NOT identical' }),
      el('td', { class: 'small', text: p.note || '' })))));

  return el('div', { class: 'report' }, scores, issues,
    el('h3', { text: 'Feature mapping (MySQL \u2192 nadb)' }), el('div', { class: 'scroll-x' }, features),
    el('h3', { text: `Tables (${num(per.length)})` }), el('div', { class: 'grid-wrap' }, tables));
}

function score(what, value, detail) {
  return el('div', { class: 'score' }, el('span', { class: 'what', text: what }), el('span', { class: 'big-num', text: value }), el('span', { class: 'what', text: detail }));
}

/** a / b as a percentage, never rounded up to 100 %. */
function ratio(a, b) {
  if (typeof a !== 'number' || typeof b !== 'number') return '\u2013';
  if (b === 0) return a === 0 ? 'nothing to do' : '\u2013';
  const p = (a / b) * 100;
  if (p === 100) return '100 %';
  return `${(Math.floor(p * 10) / 10).toFixed(1)} %`;
}

function rateSpark(progress) {
  const W = 360, H = 40, P = 3;
  const pts = progress.filter((p) => typeof p.rows_per_s === 'number');
  const g = svg('svg', { viewBox: `0 0 ${W} ${H}`, width: W, height: H, class: 'spark', role: 'img' });
  if (pts.length < 2) return null;
  const ts = pts.map((p) => utc(p.at));
  const t0 = ts[0], t1 = ts[ts.length - 1];
  const top = Math.max(1, ...pts.map((p) => p.rows_per_s));
  const x = (t) => P + ((t - t0) / Math.max(1, t1 - t0)) * (W - 2 * P);
  const y = (v) => H - P - (v / top) * (H - 2 * P);
  g.append(svg('line', { x1: P, x2: W - P, y1: H - P, y2: H - P, class: 'g-grid' }));
  g.append(svg('path', { d: 'M' + pts.map((p, i) => `${x(ts[i]).toFixed(1)} ${y(p.rows_per_s).toFixed(1)}`).join(' L'), class: 'spark-line' }));
  const text = `Rows written per second since the start (${duration(t1 - t0)}): now ${fmtRate(pts[pts.length - 1].rows_per_s)}, highest ${fmtRate(top)}`;
  g.setAttribute('aria-label', text);
  const tip = svg('title', {}); tip.textContent = text; g.prepend(tip);
  return el('div', {}, g, el('span', { class: 'muted small', text: text }));
}

/** 'YYYY-MM-DD HH:MM:SS' written in UTC by the restore → ms since 1970. */
function utc(s) {
  if (!s) return NaN;
  return Date.parse(String(s).replace(' ', 'T') + 'Z');
}

function when(t) {
  if (!isFinite(t)) return 'at an unknown time';
  const d = new Date(t);
  const ago = Date.now() - t;
  const at = d.toLocaleString('en-GB', { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false });
  return ago >= 0 && ago < 86400000 ? `${at} (${duration(ago)} ago)` : at;
}

function dur(s) {
  if (typeof s !== 'number') return '\u2013';
  return s < 0.1 ? 'under 0.1 s' : duration(s * 1000); // recorded to 0.1 s
}

function fmtRate(r) {
  if (typeof r !== 'number' || !isFinite(r)) return '\u2013';
  if (r === 0) return '0';
  if (r < 10) return r.toFixed(1);
  return Math.round(r).toLocaleString('en-GB');
}

