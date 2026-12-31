// Polls every node's /api/status and keeps a client-side picture of the
// cluster: per-node state, the write-rate history and an event log.
import { SCHEME, bytes, getJson, reachable, shortAddr } from './util.js';
import { user, logOut, stranger, tokenFor } from './login.js';

const POLL_MS = 1000;
const TIMEOUT_MS = 1500;
const PROBE_MS = 5000; // how often to look again why a node cannot be read
const HISTORY = 300;   // samples kept for the write-rate graph (about five minutes)
const MAX_EVENTS = 300;
const NODE_HISTORY = 120; // per-node samples for the health sparklines (about two minutes)

// Same order as upgrade.rs. Compare numeric parts as numbers, and put
// pre-releases before the final release with the same three numbers.
export function versionParts(text) {
  if (typeof text !== 'string' || text.length > 40) return null;
  const match = text.match(/^(\d+\.\d+\.\d+)(?:-([a-zA-Z0-9.]+))?$/);
  if (!match) return null;
  const parts = match[1].split('.').map(BigInt);
  if (!match[2]) return [...parts, 1];
  return [...parts, 0, ...match[2].split('.').map(p => /^\d+$/.test(p) ? BigInt(p) : p)];
}

export function older(a, b) {
  for (let i = 0; i < Math.min(a.length, b.length); i++) {
    if (a[i] === b[i]) continue;
    if (typeof a[i] !== typeof b[i]) return typeof a[i] === 'bigint';
    return a[i] < b[i];
  }
  return a.length < b.length;
}

function release(nodes) {
  // Nodes check at different times. Use the newest valid report once,
  // including older nodes that could not check for themselves.
  let latest;
  for (const n of nodes) {
    if (!n.up || !user() || n.status.open || !n.status.update) continue;
    const { version, url } = n.status.update;
    const parts = versionParts(version);
    // Only a GitHub release page, never a free-form link from a node.
    const tag = typeof url === 'string' && url.match(/^https:\/\/github\.com\/[\w-]+\/nadb\/releases\/tag\/v([\w.-]+)$/);
    if (!parts || !tag || tag[1] !== version) continue;
    if (!latest || older(latest.parts, parts)) latest = { version, url, parts };
  }
  return latest;
}

export class Cluster {
  constructor(bases) {
    this.listeners = new Set();
    this.history = [];          // {t, commit, rate}
    this.events = [];           // newest first: {t, level, text}
    // Cluster-wide state survives edits to the address list.
    this.pk = undefined;       // undefined = not known yet; null = none; else node id
    this.pkTerm = null;
    this.maxTerm = null;
    this.lostAt = null;        // when the cluster was first seen without a settled Peacekeeper
    this.prevCommit = null;
    this.prevT = null;
    this.setNodes(bases);
    this.timer = null;
    this.running = false;
  }

  setNodes(bases) {
    this.nodes = bases.map((base) => ({
      base, label: shortAddr(base),
      status: null,     // last good /api/status body
      up: null,         // null = not asked yet, true/false afterwards
      error: null,
      why: null,        // not up: 'down', 'refused' (it is there, but this page may not read it) or 'unsure'
      probedAt: 0,
      changedAt: null,  // when up/down last flipped
      lastSeen: null,
      samples: [],      // per-node health readings, oldest first (see sample())
    }));
    this.report = this.latest = null;
    this.round = 0;
  }

  on(fn) { this.listeners.add(fn); return () => this.listeners.delete(fn); }
  emit() { for (const fn of this.listeners) fn(this); }

  start() {
    if (this.running) return;
    this.running = true;
    const tick = async () => {
      if (!this.running) return;
      const started = performance.now();
      await this.pollOnce();
      if (!this.running) return;
      this.timer = setTimeout(tick, Math.max(50, POLL_MS - (performance.now() - started)));
    };
    tick();
  }

  stop() { this.running = false; clearTimeout(this.timer); }

  async pollOnce() {
    const nodes = this.nodes;
    const results = await Promise.all(nodes.map((n) => this.ask(n)));
    if (nodes !== this.nodes) return; // node list changed while we waited
    const now = Date.now();
    this.round++;
    results.forEach((r, i) => this.absorb(nodes[i], r, now));
    // A failed node must change the page before discovery or the
    // cluster-wide checks wait for that same node a second time.
    this.latest = release(nodes);
    if (!nodes.some(n => n.up && n.status.cluster_checks && tokenFor(n.base))) this.report = null;
    this.derive(now);
    this.emit();
    await this.follow(now);
    if (nodes !== this.nodes) return this.emit(); // the list was changed: asked again next round
    // Only a node the login named can supply the cluster-wide reading.
    const source = nodes.find(n => n.up && n.status.cluster_checks && tokenFor(n.base));
    if (!source) return;
    const target = this.latest ? '?to=' + encodeURIComponent(this.latest.version) : '';
    const report = await getJson(source.base + '/api/cluster' + target, 3000);
    if (nodes !== this.nodes) return;
    this.report = report?.ok && Array.isArray(report.warnings) ? report : null;
    this.emit();
  }

  /** A node's status; if there is none, why, as far as a page can know. */
  async ask(n) {
    const r = await getJson(n.base + '/api/status', TIMEOUT_MS);
    if (!r.unreachable) { n.why = r.ok ? null : 'down'; n.probedAt = 0; return r; }
    if (Date.now() - n.probedAt > PROBE_MS) {
      n.why = await reachable(n.base, TIMEOUT_MS) ? (r.late ? 'down' : 'refused') : n.base.startsWith('https:') && !r.late ? 'unsure' : 'down';
      n.probedAt = Date.now();
    }
    if (n.why === 'refused') r.error = `it answers, but does not let a page from ${location.origin === 'null' ? 'a file' : location.origin} read that`;
    if (n.why === 'unsure') r.error = 'not reachable, or its certificate is not trusted by this browser';
    return r;
  }

  /**
   * The nodes know who their members are: when one moved to another machine,
   * watch it there (once it answers there as that node), and let go of an
   * address that is down and belongs to no member. Members are looked for on
   * the console port of the node that named them; several nodes on one host
   * cannot be told apart that way, so then the list is left alone.
   */
  async follow(now) {
    const from = this.peacekeeper() || this.nodes.find((n) => n.up && n.status.members);
    const members = (from && from.status.members) || [];
    if (!members.length || (this.nodes.every((n) => n.up) && this.nodes.length >= members.length)) return;
    const host = (m) => m.addr.replace(/:\d+$/, '');
    if (new Set(members.map(host)).size !== members.length) return;
    const nodes = this.nodes;
    const here = (m) => nodes.find((n) => (n.up ? n.status.node === m.id : new URL(n.base).hostname === host(m)));
    const port = new URL(from.base).port;
    const missing = members.filter((m) => !here(m));
    const found = (await Promise.all(missing.map(async (m) => {
      const base = `${SCHEME}${host(m)}${port ? ':' + port : ''}`;
      const r = await getJson(base + '/api/status', TIMEOUT_MS);
      return r.ok && r.node === m.id ? base : null;
    }))).filter(Boolean);
    if (nodes !== this.nodes) return;
    const all = found.length === missing.length;
    const kept = nodes.filter((n) => n.up || !all || members.some((m) => here(m) === n));
    if (!found.length && kept.length === nodes.length) return;
    // (Nodes already watched keep their history.)
    const have = new Map(kept.map((n) => [n.base, n]));
    this.setNodes([...have.keys(), ...found]);
    this.nodes = this.nodes.map((n) => have.get(n.base) || n);
    this.log(now, 'info', `Watching all ${this.nodes.length} members the cluster names.`);
    if (this.onMoved) this.onMoved(this.nodes.map((n) => n.base));
  }

  absorb(n, r, now) {
    const wasUp = n.up;
    const prevRole = n.status && n.status.role;
    if (!r.unreachable && stranger(n.base)) r = { ok: false, error: 'not one of the nodes the login named, so it is not sent the login and its answers are not shown (if it is one and was down then, log in again)' };
    if (r.ok) {
      n.up = true; n.error = null; n.lastSeen = now;
      if (n.status && n.status.node !== r.node) n.samples = []; // a different node at this address
      n.status = r;
      const sys = r.sys || {}, low = !!sys.disk_low;
      if (low !== !!n.low) this.log(now, low ? 'bad' : 'good', low ? `${this.name(n)}: its disk is nearly full (${bytes(sys.fs_free_bytes)} free). New data is refused.` : `${this.name(n)}: its disk has room again (${bytes(sys.fs_free_bytes)} free).`);
      n.low = low;
      this.sample(n, r, now);
      if (wasUp === false) this.log(now, 'good', `${this.name(n)} is answering again (${r.role}).`);
      else if (prevRole && prevRole !== r.role) this.log(now, r.role === 'recovering' || r.role === 'candidate' ? 'warn' : 'info', `${this.name(n)}: ${prevRole} → ${r.role}.`);
    } else {
      if (r.code === 'login' && n.status && n.status.open) return logOut('This cluster takes logins now.');
      n.up = false; n.error = r.error || 'error';
      if (wasUp !== false) this.log(now, n.why === 'down' ? 'bad' : 'warn', `${this.name(n)} ${n.why === 'down' ? 'is down' : 'cannot be read'}: ${n.error}.`);
    }
    if (wasUp !== n.up) n.changedAt = now;
  }

  /**
   * One health reading for a node, with rates worked out against the
   * previous reading. Rates are null until there are two readings, and after
   * a gap (the node was down) or a restart (an index or counter went back).
   */
  sample(n, r, now) {
    const sys = r.sys || {};
    const loopMs = r.loop ? Object.values(r.loop).reduce((a, v) => a + (v.ms || 0), 0) : null;
    const blocks = r.reads ? r.reads.blocks_read : null;
    const s = {
      t: now, last: r.last, applied: r.applied,
      cpu: sys.cpu_pct ?? null, rss: sys.rss_bytes ?? null,
      read: sys.disk_read_bytes_per_s ?? null, write: sys.disk_write_bytes_per_s ?? null,
      backlog: Math.max(0, r.last - r.applied),
      loopMs, blocks,
      recvRate: null, applyRate: null, loopBusy: null, blockRate: null,
    };
    const p = n.samples[n.samples.length - 1];
    if (p && now - p.t < 5000 && now > p.t) {
      const dt = (now - p.t) / 1000;
      const rate = (a, b) => (a != null && b != null && a >= b ? (a - b) / dt : null);
      s.recvRate = rate(s.last, p.last);
      s.applyRate = rate(s.applied, p.applied);
      s.blockRate = rate(s.blocks, p.blocks);
      const busy = rate(s.loopMs, p.loopMs);
      s.loopBusy = busy == null ? null : Math.min(100, busy / 10); // ms per s → %
    }
    n.samples.push(s);
    if (n.samples.length > NODE_HISTORY) n.samples.splice(0, n.samples.length - NODE_HISTORY);
  }

  name(n) {
    return n.status ? `Node ${n.status.node}` : n.label;
  }

  /** Reachable node claiming Peacekeeper with the highest term, or null. */
  peacekeeper() {
    let best = null;
    for (const n of this.nodes) {
      if (n.up && n.status.role === 'peacekeeper' && (!best || n.status.term > best.status.term)) best = n;
    }
    return best;
  }

  /** The Peacekeeper by what the others say, if it may be a node that this page cannot read: {node, term}. */
  hiddenKeeper() {
    if (this.peacekeeper() || !this.nodes.some((n) => n.why === 'refused' || n.why === 'unsure')) return null;
    const by = this.nodes.filter((n) => n.up && n.status.leader != null).sort((a, b) => b.status.term - a.status.term)[0];
    return by && !this.nodes.some((n) => n.up && n.status.node === by.status.leader) ? { node: by.status.leader, term: by.status.term } : null;
  }

  derive(now) {
    const up = this.nodes.filter((n) => n.up);
    // Terms.
    const maxTerm = up.length ? Math.max(...up.map((n) => n.status.term)) : null;
    if (maxTerm != null && this.maxTerm != null && maxTerm > this.maxTerm) {
      this.log(now, 'warn', `Term ${this.maxTerm} → ${maxTerm}.`);
      if (this.lostAt == null) this.lostAt = now;
    }
    if (maxTerm != null) this.maxTerm = Math.max(this.maxTerm ?? 0, maxTerm);

    // Peacekeeper.
    const pkNode = this.peacekeeper();
    const unread = this.hiddenKeeper();
    const pk = pkNode ? pkNode.status.node : unread ? unread.node : null;
    const pkTerm = pkNode ? pkNode.status.term : unread ? unread.term : null;
    if (up.length === 0) {
      // Nothing answers: say nothing about the Peacekeeper beyond the down events.
    } else if (this.pk === undefined) {
      if (pk != null) this.log(now, 'info', `Peacekeeper is node ${pk} (term ${pkTerm}).`);
      else { this.log(now, 'warn', 'No Peacekeeper.'); this.lostAt = now; }
    } else if (pk == null) {
      if (this.pk != null) { this.log(now, 'bad', `No Peacekeeper (node ${this.pk} no longer leads).`); }
      if (this.lostAt == null) this.lostAt = now;
    } else if (pk !== this.pk || pkTerm !== this.pkTerm) {
      const took = this.lostAt != null ? `took ${formatTook(now - this.lostAt)}` : 'within one poll';
      const what = pk === this.pk ? `Node ${pk} is Peacekeeper again in term ${pkTerm}` : `Peacekeeper is now node ${pk} (term ${pkTerm})`;
      this.log(now, 'good', `${what}; the election ${took}.`);
      this.lostAt = null;
    }
    if (up.length) { this.pk = pk; this.pkTerm = pkTerm; }

    // Write rate from the commit index (global, so any reachable node will do; prefer the Peacekeeper).
    const commit = pkNode ? pkNode.status.commit : (up.length ? Math.max(...up.map((n) => n.status.commit)) : null);
    if (commit != null) {
      let rate = 0;
      if (this.prevCommit != null && this.prevT != null && commit >= this.prevCommit) {
        rate = (commit - this.prevCommit) / Math.max(0.001, (now - this.prevT) / 1000);
      }
      this.history.push({ t: now, commit, rate: this.prevCommit == null ? null : rate });
      this.prevCommit = commit; this.prevT = now;
    } else {
      this.history.push({ t: now, commit: null, rate: null });
    }
    if (this.history.length > HISTORY) this.history.splice(0, this.history.length - HISTORY);
  }

  log(t, level, text) {
    this.events.unshift({ t, level, text });
    if (this.events.length > MAX_EVENTS) this.events.length = MAX_EVENTS;
  }

  /** One-line summary for the header. */
  summary() {
    const total = this.nodes.length;
    const up = this.nodes.filter((n) => n.up).length;
    const asked = this.nodes.some((n) => n.up !== null);
    const pkNode = this.peacekeeper();
    const unread = this.hiddenKeeper();
    let state;
    if (!asked) state = 'wait';
    else if (up === 0) state = 'bad';
    else if (!pkNode && !unread) state = 'bad';
    else if (up < total || this.nodes.some((n) => n.up && (n.status.role === 'recovering' || n.low))) state = 'warn';
    else if (!this.report && this.nodes.every(n => n.status.open)) state = 'open';
    else if (!this.report || this.report.warnings.length) state = 'warn';
    else state = 'good';
    const why = up ? null : ['refused', 'unsure'].find((w) => this.nodes.some((n) => n.why === w)) || null;
    const low = this.nodes.filter((n) => n.low);
    return { low, total, up, why, unread, pk: pkNode ? pkNode.status : null, state, asked };
  }

  /**
   * A reachable data node to read tables from: the Peacekeeper, which alone
   * shows the present; a follower only when picked (or none leads), and then
   * read as its own state, which may be behind (see readUrl).
   */
  readNode(preferId) {
    const data = this.nodes.filter((n) => n.up && n.status.kind === 'data');
    if (preferId != null) {
      const p = data.find((n) => n.base === preferId);
      if (p) return p;
    }
    return data.find((n) => n.status.role === 'peacekeeper') || data[0] || null;
  }

  /** The URL of a console read on `node`: `local=1` unless it is the Peacekeeper. */
  readUrl(node, path) {
    if (node.status.role === 'peacekeeper') return node.base + path;
    return node.base + path + (path.includes('?') ? '&' : '?') + 'local=1';
  }
}

/** What stands in place of the role of a node that shows nothing. */
export const WHY = { down: 'Down', refused: 'Refused', unsure: 'No answer' };

function formatTook(ms) {
  if (ms < 1000) return `${Math.round(ms)} ms`;
  return `${(ms / 1000).toFixed(1)} s`;
}
