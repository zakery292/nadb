// Node health cards: process CPU and memory, disk I/O, log throughput,
// apply backlog, store size and levels, and how far each node is behind the
// Peacekeeper, with sparklines of the last two minutes of one-second polls.
// Host figures come from STATUS "sys" (Linux /proc on the node; null where
// the node cannot read them). Rates are worked out by this page between polls.
import { el, svg, bytes, num, duration } from './util.js';
import { WHY } from './cluster.js';

const ROLE_TEXT = {
  peacekeeper: 'Peacekeeper', follower: 'Follower', witness: 'Witness',
  candidate: 'Candidate', recovering: 'Recovering',
};

export function mountHealth(section, cluster) {
  const note = el('p', { class: 'muted small', text: 'Measured on each node (process figures are for the nadb process alone). Rates are the change between this page\u2019s one-second polls; sparklines show the last two minutes.' });
  const grid = el('div', { class: 'health-grid' });
  section.append(el('h2', { id: 'h-health', text: 'Node health' }), note, grid);

  function render() {
    const pk = cluster.peacekeeper();
    grid.replaceChildren(...cluster.nodes.map((n) => card(n, pk ? pk.status : null)));
    if (!cluster.nodes.length) grid.replaceChildren(el('p', { class: 'muted', text: 'No nodes to watch.' }));
  }
  cluster.on(render);
  render();
}

/** For a node this page cannot read, but its own page may: the way there. */
export const openIt = (n) => (n.why === 'refused' || n.why === 'unsure' ? [' ', el('a', { href: `${n.base}/`, target: '_blank', rel: 'noopener', text: `Open ${n.label}` })] : null);

function card(n, pk) {
  const s = n.status;
  const title = el('h3', { class: 'hc-title' }, s ? `Node ${s.node}` : n.label,
    el('span', { class: 'addr', text: n.label }));
  if (!n.up) {
    return el('article', { class: 'health-card ' + (n.up === null ? 'pending' : n.why === 'down' ? 'down' : 'unread') }, title,
      el('p', { class: n.up === null ? 'muted' : n.why === 'down' ? 'error' : 'lagging' }, n.up === null ? 'Asking\u2026' : [`${WHY[n.why] || 'Down'}: ${n.error}.`, n.low ? ' Its disk was nearly full when it last answered.' : '', openIt(n)]));
  }
  const sys = s.sys || {};
  const h = n.samples || [];
  const cur = h[h.length - 1] || {};
  const isPk = s.role === 'peacekeeper' && pk && pk.node === s.node;
  const rows = [];

  // CPU.
  const cores = sys.cores;
  rows.push(metric('CPU used by nadb', sys.cpu_pct == null ? 'not measured' : `${fmt1(sys.cpu_pct)} %`,
    cores ? `of one core; the machine has ${cores} cores, load average ${sys.load1 ?? '\u2013'} over the last minute` : null,
    spark(h, 'cpu', { max: 100, unit: '%', label: 'CPU used by nadb' })));

  // What it costs to run: totals since the node started, and the same for a
  // 30-day month. A cloud charges for cores, for what is sent and for disk.
  const up = sys.up_seconds;
  if (sys.cpu_seconds != null && up > 0) {
    const month = (v) => bytes(v * (30 * 86400) / up);
    rows.push(metric('Cost to run', `${(sys.cpu_seconds / up).toFixed(2)} cores on average`,
      `${num(Math.round(sys.cpu_seconds))} CPU seconds in ${span(up)} since it started. `
      + (up < 3600 ? 'A monthly figure needs an hour of running.'
        : `At this rate, 30 days take ${num(Math.round(sys.cpu_seconds / up * 720))} core hours, and send ${month(sys.sent_peers_bytes)} to other nodes and ${month(sys.sent_clients_bytes)} to clients.`), null));
  }

  // Memory.
  const used = sys.sys_mem_total_bytes != null && sys.sys_mem_available_bytes != null ? sys.sys_mem_total_bytes - sys.sys_mem_available_bytes : null;
  rows.push(metric('Memory held by nadb', bytes(sys.rss_bytes),
    used != null ? `machine: ${bytes(used)} in use of ${bytes(sys.sys_mem_total_bytes)}, ${bytes(sys.sys_mem_available_bytes)} available${sys.swap_used_bytes ? `, ${bytes(sys.swap_used_bytes)} swapped out` : ''}` : null,
    spark(h, 'rss', { unit: 'B', label: 'Memory held by nadb' })));

  // Disk I/O.
  rows.push(metric('Disk writes by nadb', sys.disk_write_bytes_per_s == null ? 'not measured' : `${bytes(sys.disk_write_bytes_per_s)}/s`,
    sys.disk_read_bytes_per_s == null ? null : `reads from disk: ${bytes(sys.disk_read_bytes_per_s)}/s (cache hits not counted)`,
    spark(h, 'write', { unit: 'B/s', label: 'Disk writes by nadb' })));

  // Room on the disk, for a witness too: its log needs some.
  if (sys.fs_free_bytes != null) {
    rows.push(metric('Free on its disk', bytes(sys.fs_free_bytes),
      `of ${bytes(sys.fs_total_bytes)}${sys.disk_low ? `. Nearly full: ${bytes(sys.disk_least_bytes)} must stay free, so new data is refused` : sys.disk_least_bytes ? `; new data is refused below ${bytes(sys.disk_least_bytes)}` : ''}`, null, sys.disk_low));
  }

  // Log throughput and backlog.
  rows.push(metric('Log entries received', cur.recvRate == null ? '\u2013' : `${fmtRate(cur.recvRate)} /s`,
    cur.applyRate == null ? 'waiting for two polls' : `applied to tables: ${fmtRate(cur.applyRate)} /s`,
    spark(h, 'recvRate', { unit: '/s', label: 'Log entries received per second' })));
  if (s.kind === 'data') {
    rows.push(metric('Waiting to be applied', `${num(cur.backlog ?? Math.max(0, s.last - s.applied))} entries`,
      'received but not yet in the tables (last minus applied)',
      spark(h, 'backlog', { unit: '', label: 'Log entries waiting to be applied' })));
  }

  // Replication.
  if (isPk) {
    rows.push(metric('Replication', 'leads', 'this node is the Peacekeeper; the others copy its log', null));
  } else if (pk) {
    const peer = (pk.peers || []).find((p) => p.id === s.node);
    if (peer) {
      const behind = Math.max(0, pk.last - peer.flushed);
      rows.push(metric('Behind the Peacekeeper', behind ? `${num(behind)} entries` : 'in step',
        `as the Peacekeeper sees it: received ${num(peer.received)}, flushed to disk ${num(peer.flushed)}, its last ${num(pk.last)}`, null, behind > 0));
    } else {
      const behind = Math.max(0, pk.last - s.applied);
      rows.push(metric('Behind the Peacekeeper', behind ? `${num(behind)} entries` : 'in step', 'Peacekeeper\u2019s last index minus this node\u2019s applied index', null, behind > 0));
    }
  }

  // Event loop.
  rows.push(metric('Event loop busy', cur.loopBusy == null ? '\u2013' : `${fmt1(cur.loopBusy)} %`,
    'share of time the node\u2019s single event loop spent working (an election can start after 150 ms of silence)',
    spark(h, 'loopBusy', { max: 100, unit: '%', label: 'Event loop busy' })));

  // Store.
  if (s.kind === 'data') {
    const levels = (s.reads && s.reads.levels) || [];
    const lv = levels.map((c, i) => `L${i} ${c}`).join(' \u00b7 ');
    rows.push(metric('Data on disk', sys.data_dir_bytes == null ? 'not measured yet' : bytes(sys.data_dir_bytes),
      [`table files ${bytes(s.table_bytes)} in ${num(s.tables)} files`, `in memory ${bytes(s.mem_bytes)}`].join('; '), null));
    rows.push(metric('Table files per level', lv || '\u2013',
      cur.blockRate == null ? 'L0 is the newest; files move down as they are merged' : `blocks read from table files: ${fmtRate(cur.blockRate)} /s`, null));
  } else if (sys.data_dir_bytes != null) {
    rows.push(metric('Data on disk', bytes(sys.data_dir_bytes), 'a witness keeps the log only, no tables', null));
  }

  const shown = h.length > 1 ? duration(h[h.length - 1].t - h[0].t) : null;
  return el('article', { class: 'health-card' + (isPk ? ' keeper' : '') },
    title,
    el('p', { class: 'hc-role' }, el('span', { class: 'role ' + s.role, text: ROLE_TEXT[s.role] || s.role }),
      ` ${s.kind === 'witness' ? 'witness, no data' : 'data node'}, term ${num(s.term)}`,
      shown ? el('span', { class: 'muted small', text: ` \u00b7 sparklines: last ${shown}` }) : null),
    el('dl', { class: 'hc-metrics' }, ...rows));
}

function metric(label, value, detail, chart, warn) {
  return el('div', { class: 'hc-row' },
    el('dt', {}, label),
    el('dd', {},
      el('span', { class: 'hc-value' + (warn ? ' lagging' : ''), text: value }),
      chart,
      detail ? el('span', { class: 'hc-detail', text: detail }) : null));
}

/** A sparkline of one sample field: a line over its range (or 0..max), gaps break it. */
function spark(h, key, { max, unit, label }) {
  const W = 120, H = 26, P = 2;
  const pts = h.filter((p) => p[key] != null);
  const g = svg('svg', { viewBox: `0 0 ${W} ${H}`, width: W, height: H, class: 'spark', role: 'img' });
  if (pts.length < 2) { g.setAttribute('aria-label', `${label}: not enough readings yet`); return g; }
  const t1 = h[h.length - 1].t, t0 = Math.min(h[0].t, t1 - 60000);
  const vals = pts.map((p) => p[key]);
  const hi = max != null ? Math.max(max, ...vals) : Math.max(...vals);
  const top = hi > 0 ? hi : 1;
  const x = (t) => P + ((t - t0) / Math.max(1, t1 - t0)) * (W - 2 * P);
  const y = (v) => H - P - (v / top) * (H - 2 * P);
  let d = '', run = [];
  const flush = () => { if (run.length > 1) d += 'M' + run.map((p) => `${x(p.t).toFixed(1)} ${y(p[key]).toFixed(1)}`).join(' L'); run = []; };
  for (const p of h) { if (p[key] == null) flush(); else run.push(p); }
  flush();
  g.append(svg('line', { x1: P, x2: W - P, y1: H - P, y2: H - P, class: 'g-grid' }));
  g.append(svg('path', { d, class: 'spark-line' }));
  const last = pts[pts.length - 1];
  g.append(svg('circle', { cx: x(last.t), cy: y(last[key]), r: 2, class: 'spark-dot' }));
  const lo = Math.min(...vals), peak = Math.max(...vals);
  const show = (v) => (unit === 'B' || unit === 'B/s' ? bytes(v) + (unit === 'B/s' ? '/s' : '') : `${fmtRate(v)}${unit && unit !== '/s' ? ' ' + unit : unit}`);
  const text = `${label} over the last ${duration(t1 - pts[0].t)}: now ${show(last[key])}, lowest ${show(lo)}, highest ${show(peak)}`;
  g.setAttribute('aria-label', text);
  const tip = svg('title', {}); tip.textContent = text; g.prepend(tip);
  return g;
}

/** Seconds as days, hours or minutes. */
function span(s) {
  return s >= 172800 ? `${(s / 86400).toFixed(1)} days` : s >= 7200 ? `${(s / 3600).toFixed(1)} hours` : `${Math.max(1, Math.round(s / 60))} min`;
}
function fmt1(v) { return typeof v === 'number' ? v.toFixed(1) : '\u2013'; }
function fmtRate(r) {
  if (r == null) return '\u2013';
  if (r === 0) return '0';
  if (r < 10) return r.toFixed(1);
  return Math.round(r).toLocaleString('en-GB');
}
