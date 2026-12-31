// Cluster screen: node table with a log ruler per node, the Peacekeeper's
// peer progress, a write-rate graph and the event log.
import { el, sendJson, svg, bytes, num, clock, duration } from './util.js';
import { tokenFor } from './login.js';
import { WHY, versionParts, older } from './cluster.js';
import { mountHealth, openIt } from './health.js';

const ROLE_TEXT = {
  peacekeeper: 'Peacekeeper', follower: 'Follower', witness: 'Witness',
  candidate: 'Candidate', recovering: 'Recovering',
};

export function mountOverview(root, cluster) {
  const nodesBody = el('tbody');
  const nodesTable = el('table', { class: 'nodes' },
    el('caption', { class: 'sr-only', text: 'Nodes in the cluster' }),
    el('thead', {}, el('tr', {},
      th('Node'), th('Version'), th('Role'), th('Term', 'num'),
      th('Log', 'ruler', 'Shaded: applied. Bar end: last entry received. Tick: flushed to disk. Dashed line: commit.'),
      th('Last', 'num'), th('Flushed', 'num'), th('Commit', 'num'), th('Applied', 'num'),
      th('Behind', 'num', 'Peacekeeper last index minus this node\'s applied index'),
      th('Store tables', 'num'), th('Table bytes', 'num'), th('Memory', 'num'),
      th('Checkpoint', 'num'), th('Horizon', 'num'),
    )),
    nodesBody);

  const peersBody = el('tbody');
  const peersNote = el('p', { class: 'muted small' });
  const peersTable = el('table', { class: 'peers' },
    el('caption', { class: 'sr-only', text: 'Peer progress as seen by the Peacekeeper' }),
    el('thead', {}, el('tr', {}, th('Peer'), th('Received', 'num'), th('Flushed', 'num'), th('Behind', 'num', 'Peacekeeper last index minus the flushed index the peer reported'))),
    peersBody);

  const rateNow = el('span', { class: 'rate-now' });
  const rateMeta = el('span', { class: 'muted small' });
  const graph = el('div', { class: 'graph' });
  const eventsList = el('ol', { class: 'events', attrs: { reversed: true } });
  const live = el('p', { class: 'sr-only', attrs: { 'aria-live': 'polite' } });

  const check = el('button', { type: 'button', text: 'Check for updates' });
  const answer = el('div', { id: 'update-note', attrs: { role: 'status' } });
  const updates = el('section', { class: 'panel updates', hidden: true, attrs: { 'aria-label': 'Updates' } },
    el('div', {}, check, el('div', { class: 'muted small', text: 'Asks github.com. Nothing about your data is sent.' })), answer);
  const list = new Intl.ListFormat('en-GB');
  check.addEventListener('click', async () => {
    if (check.disabled || updates.hidden) return;
    check.disabled = true;
    cluster.latest = null;
    answer.textContent = 'Checking…';
    const result = await sendJson(location.origin + '/api/updates', {}, 10000);
    check.disabled = false;
    const { version, url } = result;
    const parts = versionParts(version);
    const tag = typeof url === 'string' && url.match(/^https:\/\/github\.com\/[\w-]+\/nadb\/releases\/tag\/v([\w.-]+)$/);
    if (!result.ok || !parts || !tag || tag[1] !== version) {
      answer.textContent = 'Could not reach github.com. Check this node’s internet connection and try again.';
      return;
    }
    const latest = { version, url, parts };
    const groups = new Map();
    const live = cluster.nodes.filter(n => n.up).map(n => n.status);
    for (const { version, node } of live.sort((a, b) => a.node - b.node)) {
      const parts = versionParts(version);
      if (!parts || !older(parts, latest.parts)) continue;
      if (!groups.has(version)) groups.set(version, new Set());
      groups.get(version).add(String(node));
    }
    const running = [...groups].map(([version, nodes]) => nodes.size === 1
      ? 'Node ' + list.format(nodes) + ' runs ' + version + '.'
      : 'Nodes ' + list.format(nodes) + ' run ' + version + '.').join(' ');
    if (!running) {
      answer.textContent = live.some(n => versionParts(n.version)) ? 'You have the newest version.' : 'Latest release is nadb ' + version + '. Your version is not known.';
      return;
    }
    cluster.latest = latest;
    answer.replaceChildren(el('strong', { text: 'nadb ' + version + ' is available. ' }), running, ' ',
      el('a', { text: 'Release notes', href: url, target: '_blank', rel: 'noopener noreferrer' }),
      ' · Run ', el('code', { text: 'nadb upgrade' }), ' on one machine at a time.');
  });

  const plan = el('div');
  const checklist = el('details', { class: 'panel checklist' },
    el('summary', { text: 'Upgrade checklist' }), plan);
  const steps = el('section', { class: 'panel', attrs: { 'aria-labelledby': 'h-steps' } });
  const healthSection = el('section', { class: 'panel', attrs: { 'aria-labelledby': 'h-health' } });
  mountHealth(healthSection, cluster);

  root.append(
    steps,
    updates,
    checklist,
    el('section', { class: 'panel', attrs: { 'aria-labelledby': 'h-nodes' } },
      el('h2', { id: 'h-nodes', text: 'Nodes' }),
      el('div', { class: 'scroll-x', tabIndex: 0, attrs: { role: 'region', 'aria-labelledby': 'h-nodes' } }, nodesTable)),
    healthSection,
    el('div', { class: 'split' },
      el('section', { class: 'panel', attrs: { 'aria-labelledby': 'h-activity' } },
        el('h2', { id: 'h-activity', text: 'Writes' }),
        el('p', { class: 'rate-line' }, rateNow, ' ', rateMeta),
        graph),
      el('section', { class: 'panel', attrs: { 'aria-labelledby': 'h-peers' } },
        el('h2', { id: 'h-peers', text: 'Peer progress' }),
        peersNote, peersTable)),
    el('section', { class: 'panel', attrs: { 'aria-labelledby': 'h-events' } },
      el('h2', { id: 'h-events', text: 'Events' }),
      el('p', { class: 'muted small', text: 'Seen by this page while it is open, at one-second polls, so timings are accurate to about a second.' }),
      eventsList, live),
  );

  let shownEvents = 0;
  let lastTopEvent = null;

  function render() {
    const pkNode = cluster.peacekeeper();
    const pk = pkNode ? pkNode.status : null;
    const up = cluster.nodes.filter((n) => n.up);
    const hi = up.length ? Math.max(...up.map((n) => n.status.last)) : 0;
    const lowCandidates = up.map((n) => n.status.applied);
    const lo = Math.max(0, Math.min(hi - 24, ...lowCandidates) - 2);
    const commit = pk ? pk.commit : (up.length ? Math.max(...up.map((n) => n.status.commit)) : null);

    showSteps(steps, cluster.nodes);
    updates.hidden = !cluster.nodes.some(n => n.up && n.base === location.origin && n.status.check_updates && tokenFor(n.base));
    showChecklist(plan, cluster.report?.upgrade);

    // Nodes.
    nodesBody.replaceChildren(...cluster.nodes.map((n) => nodeRow(n, pk, lo, hi, commit)));

    // Peers.
    if (!pk) {
      peersNote.textContent = 'No Peacekeeper is answering, so there is no peer progress to show.';
      peersBody.replaceChildren();
    } else {
      peersNote.textContent = `As reported by node ${pk.node}, the Peacekeeper, at last index ${num(pk.last)}.`;
      peersBody.replaceChildren(...(pk.peers || []).map((p) => {
        const match = cluster.nodes.find((n) => n.status && n.status.node === p.id);
        const behind = pk.last - p.flushed;
        return el('tr', {},
          el('th', { attrs: { scope: 'row' } }, `Node ${p.id}`, match ? el('span', { class: 'addr', text: match.label }) : null),
          td(num(p.received), 'num'), td(num(p.flushed), 'num'),
          td(behind > 0 ? num(behind) : 'in step', 'num' + (behind > 0 ? ' lagging' : ' muted')));
      }));
      if (!(pk.peers || []).length) peersBody.replaceChildren(el('tr', {}, el('td', { attrs: { colspan: 4 }, class: 'muted', text: 'The Peacekeeper reports no peers.' })));
    }

    // Writes.
    const h = cluster.history;
    const last = h[h.length - 1];
    const rates = h.map((s) => s.rate).filter((r) => r != null);
    if (last && last.rate != null) {
      rateNow.textContent = `${fmtRate(last.rate)} entries/s`;
      const peak = Math.max(0, ...rates);
      const span = h.length > 1 ? duration(h[h.length - 1].t - h[0].t) : '';
      rateMeta.textContent = `now. Peak ${fmtRate(peak)} in the last ${span}; commit index ${num(last.commit)}.`;
    } else {
      rateNow.textContent = '–';
      rateMeta.textContent = 'waiting for two readings of the commit index';
    }
    graph.replaceChildren(rateGraph(h));

    // Events (only re-render when something new arrived).
    if (cluster.events.length !== shownEvents || cluster.events[0] !== lastTopEvent) {
      shownEvents = cluster.events.length; lastTopEvent = cluster.events[0];
      eventsList.replaceChildren(...cluster.events.map((e) => el('li', { class: 'ev ' + e.level },
        el('time', { text: clock(e.t), attrs: { datetime: new Date(e.t).toISOString() } }),
        el('span', { class: 'ev-mark', attrs: { 'aria-hidden': 'true' }, text: MARK[e.level] }),
        el('span', { text: e.text }))));
      if (!cluster.events.length) eventsList.replaceChildren(el('li', { class: 'muted', text: 'Nothing yet.' }));
      if (lastTopEvent && lastTopEvent.level !== 'info') live.textContent = lastTopEvent.text;
    }
  }

  cluster.on(render);
  render();
}

function showChecklist(plan, upgrade) {
  const nodes = upgrade?.nodes;
  if (!Array.isArray(nodes) || !nodes.length) {
    plan.replaceChildren(el('p', { text: 'Upgrade order not known. Check with nadb upgrade --check on a machine in the cluster.' }));
    return;
  }
  const target = upgrade.target ? 'nadb ' + upgrade.target : 'the next upgrade';
  const first = nodes.find(n => n.ready === true);
  const heading = !upgrade.target ? 'No newer version is known.' : first ? 'Ready to upgrade. Start with node ' + first.node + '.'
    : nodes.every(n => n.state === 'done') ? 'All nodes are up to date.' : 'The upgrade must wait.';
  function instruction(n) {
    if (n.ready === true && !upgrade.target) return el('div', { text: 'First in the order.' });
    if (n.ready === true) {
      return el('div', {}, el('strong', { text: 'Now' }), ' · On this machine run ', el('code', { text: 'sudo nadb upgrade' }));
    }
    const label = n.state === 'wait' ? 'Wait' : n.state === 'done' ? 'Done' : 'No';
    const text = String(n.reason || 'Reason not known.');
    const sentence = text[0].toUpperCase() + text.slice(1) + (/[.!?]$/.test(text) ? '' : '.');
    return el('div', {}, el('strong', { text: label, class: label === 'No' ? 'error' : '' }), ' · ', sentence);
  }
  plan.replaceChildren(
    el('p', {}, el('strong', { text: heading }), ' Order for ' + target + '. Check again after each node.'),
    el('ol', {}, nodes.map(n => el('li', {},
      el('strong', { text: 'Node ' + n.node + ' · ' + (ROLE_TEXT[n.role] || 'Role not known') }),
      instruction(n)))),
    el('p', { class: 'small muted' }, 'The service, files and free space on the machine are checked when you run ', el('code', { text: 'nadb upgrade' }), '.'));
}

// Match nadb status (steps.rs). A finished step disappears unless it failed.
function showSteps(section, nodes) {
  const items = [], unknown = [];
  for (const n of nodes) {
    const s = n.status;
    if (!n.up || !Array.isArray(s.steps)) {
      if (s) unknown.push('Node ' + s.node);
      continue;
    }
    for (const step of s.steps) {
      if (!step || (step.over && !step.failed)) continue;
      const name = 'Node ' + s.node + ' · ' + (step.name || 'Step not known');
      const total = step.of_bytes || step.of_files;
      const done = step.of_bytes ? step.bytes : step.files;
      const percent = total ? Math.min(99, Math.floor(100 * done / total)) : null;
      const detail = [];
      if (step.of_files) detail.push(num(step.files) + ' of ' + num(step.of_files) + ' files');
      if (step.of_bytes) detail.push(bytes(step.bytes) + ' of ' + bytes(step.of_bytes));
      const stalled = !step.over && step.still_ms > 60000;
      if (!step.over) detail.push(stalled || step.left_s == null ? 'Time left not known' : 'About ' + timeLeft(step.left_s) + ' left');
      items.push(el('article', { class: 'step' },
        el('h3', { text: name }),
        el('div', { class: 'step-bar' },
          el('progress', { attrs: { max: 100, value: percent, 'aria-label': name } }),
          el('strong', { text: percent == null ? 'not known' : percent + '%' })),
        el('p', { class: 'muted small', text: detail.join(' · ') }),
        step.failed && el('p', { class: 'error', text: 'Some work failed. ' + step.failed +
          (step.errors > 1 ? ' See the node log for all ' + num(step.errors) + ' errors.' : '') }),
        stalled && el('p', { class: 'lagging', text: 'No progress for ' + duration(step.still_ms) +
          '. The disk may be slow to respond. Check the disk and the node log.' })));
    }
  }
  section.hidden = !items.length;
  if (!items.length) return;
  section.replaceChildren(
    el('h2', { id: 'h-steps', text: 'Optimising existing files' }),
    el('p', { text: 'You can keep using the database while nadb reads files from the previous version.' }),
    el('div', { class: 'step-grid' }, items));
  if (unknown.length) section.append(el('p', { class: 'muted small', text: unknown.join(', ') + ' · Progress not known' }));
}

function timeLeft(seconds) {
  if (seconds < 90) return Math.max(1, seconds) + ' s';
  if (seconds < 5400) return Math.round(seconds / 60) + ' min';
  if (seconds < 172800) return Math.round(seconds / 3600) + ' h';
  return Math.round(seconds / 86400) + ' days';
}

const MARK = { good: '▲', bad: '▼', warn: '◆', info: '•' };

function th(text, cls, title) {
  return el('th', { class: cls, attrs: { scope: 'col', title } }, text, title ? el('span', { class: 'hint', attrs: { 'aria-hidden': 'true' }, text: '?' }) : null);
}
function td(text, cls) { return el('td', { class: cls, text }); }

function nodeRow(n, pk, lo, hi, commit) {
  const s = n.status;
  if (!n.up) {
    const label = n.up === null ? 'Asking…' : WHY[n.why] || 'Down';
    const since = n.up === false && n.changedAt ? ` (since ${clock(n.changedAt)})` : '';
    const last = s ? ` Last seen as node ${s.node}, ${s.role}, term ${s.term}.` : '';
    return el('tr', { class: n.up === null ? 'node pending' : n.why === 'down' ? 'node down' : 'node' },
      el('th', { attrs: { scope: 'row' } }, s ? `Node ${s.node}` : '—', el('span', { class: 'addr', text: n.label })),
      td('not known', 'version'),
      el('td', {}, el('span', { class: 'role ' + (n.up === null ? 'pending' : n.why === 'down' ? 'down' : 'candidate'), text: label })),
      el('td', { attrs: { colspan: 12 }, class: 'muted' }, n.up === false ? [`${n.error}${since}.${last}`, openIt(n)] : ''));
  }
  const isPk = s.role === 'peacekeeper' && pk && pk.node === s.node;
  const behind = pk ? pk.last - s.applied : null;
  return el('tr', { class: 'node' + (isPk ? ' keeper' : '') + (s.kind === 'witness' ? ' witness' : '') },
    el('th', { attrs: { scope: 'row' } }, `Node ${s.node}`, el('span', { class: 'addr', text: n.label })),
    td(s.version || 'not known', 'version'),
    el('td', {}, el('span', { class: 'role ' + s.role, text: ROLE_TEXT[s.role] || s.role }),
      el('span', { class: 'kind', text: s.kind === 'witness' ? 'witness, no data' : 'data' })),
    td(num(s.term), 'num'),
    el('td', { class: 'ruler' }, ruler(s, lo, hi, commit, isPk)),
    td(num(s.last), 'num'), td(num(s.flushed), 'num' + (s.flushed < s.last ? ' lagging' : '')),
    td(num(s.commit), 'num'), td(num(s.applied), 'num' + (s.applied < s.commit ? ' lagging' : '')),
    td(behind == null ? '–' : behind > 0 ? num(behind) : behind === 0 ? '0' : `ahead ${num(-behind)}`, 'num' + (behind > 0 ? ' lagging' : '')),
    td(num(s.tables), 'num'),
    td(bytes(s.table_bytes), 'num'), td(bytes(s.mem_bytes), 'num'),
    td(num(s.checkpoint), 'num'), td(num(s.horizon), 'num'));
}

/** A small ruler of the recent log: where this node has applied, flushed and received up to, against commit. */
function ruler(s, lo, hi, commit, isPk) {
  const W = 168, H = 22, pad = 3;
  const span = Math.max(1, hi - lo);
  const x = (i) => pad + ((Math.min(Math.max(i, lo), hi) - lo) / span) * (W - 2 * pad);
  const g = svg('svg', { viewBox: `0 0 ${W} ${H}`, width: W, height: H, role: 'img',
    'aria-label': `Applied ${s.applied}, flushed ${s.flushed}, last ${s.last}, commit ${commit ?? 'unknown'}; scale ${lo} to ${hi}` });
  const y = 7, bh = isPk ? 10 : 8;
  g.append(svg('rect', { x: pad, y, width: W - 2 * pad, height: bh, class: 'r-track' }));
  g.append(svg('rect', { x: pad, y, width: Math.max(0, x(s.last) - pad), height: bh, class: 'r-recv' }));
  g.append(svg('rect', { x: pad, y, width: Math.max(0, x(s.applied) - pad), height: bh, class: 'r-applied' + (isPk ? ' keeper' : '') }));
  g.append(svg('line', { x1: x(s.flushed), x2: x(s.flushed), y1: y - 3, y2: y + bh + 3, class: 'r-flushed' }));
  if (commit != null) g.append(svg('line', { x1: x(commit), x2: x(commit), y1: 1, y2: H - 1, class: 'r-commit' }));
  if (s.applied < lo) {
    g.append(svg('path', { d: `M${pad + 6} ${y + 1} L${pad + 1} ${y + bh / 2} L${pad + 6} ${y + bh - 1}`, class: 'r-off' }));
  }
  return g;
}

function fmtRate(r) {
  if (r == null) return '–';
  if (r === 0) return '0';
  if (r < 10) return r.toFixed(1);
  return Math.round(r).toLocaleString('en-GB');
}

function rateGraph(h) {
  const W = 600, H = 120, L = 40, R = 6, T = 8, B = 18;
  const pts = h.filter((s) => s.rate != null);
  const g = svg('svg', { viewBox: `0 0 ${W} ${H}`, class: 'rate-svg', role: 'img' });
  if (pts.length < 2) {
    g.setAttribute('aria-label', 'Write rate: not enough readings yet');
    return g;
  }
  const t1 = pts[pts.length - 1].t, t0 = Math.min(pts[0].t, t1 - 60000);
  const peak = Math.max(...pts.map((p) => p.rate));
  const top = niceCeil(Math.max(peak, 1));
  const x = (t) => L + ((t - t0) / (t1 - t0)) * (W - L - R);
  const y = (r) => T + (1 - r / top) * (H - T - B);
  g.setAttribute('aria-label', `Write rate over the last ${duration(t1 - t0)}: now ${fmtRate(pts[pts.length - 1].rate)}, peak ${fmtRate(peak)} entries per second`);
  for (const frac of [0, 0.5, 1]) {
    const yy = y(top * frac);
    g.append(svg('line', { x1: L, x2: W - R, y1: yy, y2: yy, class: 'g-grid' }));
    const lab = svg('text', { x: L - 6, y: yy + 4, class: 'g-label', 'text-anchor': 'end' });
    lab.textContent = fmtRate(top * frac);
    g.append(lab);
  }
  const ago = svg('text', { x: L, y: H - 4, class: 'g-label' }); ago.textContent = `${duration(t1 - t0)} ago`;
  const now = svg('text', { x: W - R, y: H - 4, class: 'g-label', 'text-anchor': 'end' }); now.textContent = 'now';
  g.append(ago, now);
  // Gaps (no reading) break the line.
  let d = '', area = '', run = [];
  const flush = () => {
    if (run.length) {
      d += 'M' + run.map((p) => `${x(p.t).toFixed(1)} ${y(p.rate).toFixed(1)}`).join(' L');
      area += `M${x(run[0].t).toFixed(1)} ${y(0)} L` + run.map((p) => `${x(p.t).toFixed(1)} ${y(p.rate).toFixed(1)}`).join(' L') + ` L${x(run[run.length - 1].t).toFixed(1)} ${y(0)} Z`;
    }
    run = [];
  };
  for (const s of h) { if (s.rate == null) flush(); else if (s.t >= t0) run.push(s); }
  flush();
  g.append(svg('path', { d: area, class: 'g-area' }), svg('path', { d, class: 'g-line' }));
  return g;
}

function niceCeil(v) {
  const p = Math.pow(10, Math.floor(Math.log10(v)));
  for (const m of [1, 2, 5, 10]) if (v <= m * p) return m * p;
  return 10 * p;
}
