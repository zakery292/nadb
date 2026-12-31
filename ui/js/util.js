// Small helpers shared by every panel. No dependencies.
import { refused, tokenFor } from './login.js';

// Display only. Keep values, identifiers and the bytes to be approved
// unchanged. A direction override or a line separator must never rearrange
// a name or make part of a statement look like a separate instruction.
export function visible(value) {
  const text = String(value);
  const escaped = text.replace(/[\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}\p{Zl}\p{Zp}\u2800]|[^\S ]/gu,
    c => '\\u{' + c.codePointAt(0).toString(16).toUpperCase() + '}');
  return text === escaped ? text : escaped + ' [Warning, hidden characters shown as escapes]';
}

/** Create an element. `props` may hold class, text, attrs (object), on (object of listeners). */
export function el(tag, props = {}, ...children) {
  return element(String, tag, props, children);
}

// Access panels and dialogs include names in labels, prose and SQL.
// Other panels opt in for names only, leaving formatted data intact.
export function accessElement(tag, props = {}, ...children) {
  return element(visible, tag, props, children);
}

function element(display, tag, props, children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (v == null || v === false) continue;
    if (k === 'class') e.className = v;
    else if (k === 'text') e.textContent = display(v);
    else if (k === 'attrs') for (const [a, av] of Object.entries(v)) { if (av != null && av !== false) e.setAttribute(a, av === true ? '' : av); }
    else if (k === 'on') for (const [ev, fn] of Object.entries(v)) e.addEventListener(ev, fn);
    else if (k === 'dataset') Object.assign(e.dataset, v);
    else if (k === 'ref') v(e); // (styles are set this way: the page allows none in attributes)
    else e[k] = v;
  }
  for (const c of children.flat(Infinity)) {
    if (c == null || c === false) continue;
    e.append(c instanceof Node ? c : document.createTextNode(display(c)));
  }
  return e;
}

const SVGNS = 'http://www.w3.org/2000/svg';
export function svg(tag, attrs = {}) {
  const e = document.createElementNS(SVGNS, tag);
  for (const [k, v] of Object.entries(attrs)) if (v != null) e.setAttribute(k, v);
  return e;
}

/** Bytes as a short human string (binary units, one decimal). */
export function bytes(n) {
  if (typeof n !== 'number' || !isFinite(n)) return '–';
  const u = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return (i === 0 ? String(n) : n.toFixed(n >= 100 ? 0 : 1)) + ' ' + u[i];
}

/** Whole numbers with thin grouping (1 234 567). Strings pass through unchanged. */
export function num(n) {
  if (typeof n === 'string') return n;
  if (typeof n !== 'number' || !isFinite(n)) return '–';
  return n.toLocaleString('en-GB');
}

export function clock(t) {
  const d = new Date(t);
  return d.toLocaleTimeString('en-GB', { hour12: false });
}

export function duration(ms) {
  if (ms < 1000) return `${Math.max(0, Math.round(ms))} ms`;
  const s = ms / 1000;
  if (s < 60) return `${s.toFixed(s < 10 ? 1 : 0)} s`;
  const m = Math.floor(s / 60);
  return `${m} min ${Math.round(s % 60)} s`;
}

/** For an address without one: as this page came (a page over HTTPS may ask nothing over HTTP). */
export const SCHEME = location.protocol === 'https:' ? 'https://' : 'http://';

/** Normalise "host:port" or a URL into a base URL with no trailing slash. */
export function baseUrl(addr) {
  let a = addr.trim();
  if (!a) return null;
  if (!/^https?:\/\//i.test(a)) a = SCHEME + a;
  return a.replace(/\/+$/, '');
}

/** The short label shown for an address: host:port without the scheme. */
export function shortAddr(base) {
  return base.replace(/^https?:\/\//i, '');
}

/**
 * GET a JSON endpoint with a timeout, with the login if that node may see it. Resolves to the parsed body (which has
 * its own `ok`), or to {ok:false, error, unreachable:true} when the node did
 * not answer. A refusal has its word in `code` and says why in `error`.
 * Never rejects.
 */
export const getJson = (url, timeoutMs, signal) => request(url, timeoutMs, signal);

/** POST `body` as JSON; the same otherwise. */
export const sendJson = (url, body, timeoutMs) => request(url, timeoutMs, null, { method: 'POST', body: JSON.stringify(body) });

async function request(url, timeoutMs, signal, more = {}) {
  const ctl = new AbortController();
  const timer = setTimeout(() => ctl.abort('timeout'), timeoutMs);
  const onOuter = () => ctl.abort('cancelled');
  if (signal) signal.addEventListener('abort', onOuter, { once: true });
  try {
    const t0 = performance.now();
    const token = tokenFor(url);
    const res = await fetch(url, { signal: ctl.signal, cache: 'no-store', redirect: 'error', ...more, headers: { ...(token ? { Authorization: `Bearer ${token}` } : {}), ...(more.body ? { 'Content-Type': 'application/json' } : {}) } });
    const text = await res.text();
    try {
      const body = JSON.parse(text);
      if (body && typeof body === 'object') {
        body.wall_ms = Math.round(performance.now() - t0);
        if (!res.ok && body.detail) {
          body.code = body.error;
          body.error = body.detail;
          if (token && res.status === 401) refused(url, body.code, body.detail);
        }
        return body;
      }
    } catch { /* fall through */ }
    return { ok: false, error: `HTTP ${res.status}: not JSON` };
  } catch (e) {
    const why = ctl.signal.aborted ? (signal && signal.aborted ? 'cancelled' : 'no reply in time') : `cannot connect${/^https:/.test(url) && !url.startsWith(location.origin + '/') ? ' (if it runs, open its address once: this browser may not trust its certificate)' : ''}`;
    return { ok: false, error: why, unreachable: true, late: ctl.signal.aborted };
  } finally {
    clearTimeout(timer);
    if (signal) signal.removeEventListener('abort', onOuter);
  }
}

/**
 * Is anything there? A browser gives the same error for a node that is down,
 * one that does not let this page read its answers (CORS), and one whose
 * certificate it does not trust. A request whose answer the page does not ask
 * to see gets through in the second case only. No login goes with it: here a
 * browser follows redirects, whatever the page says.
 */
export async function reachable(base, timeoutMs) {
  try {
    await fetch(base + '/api/health', { mode: 'no-cors', cache: 'no-store', credentials: 'omit', signal: AbortSignal.timeout(timeoutMs) });
    return true;
  } catch { return false; }
}

/**
 * Re-indent JSON text without parsing it into JS values, so large integers
 * and exact decimals keep every digit. Returns null if the text is not
 * balanced JSON-looking text.
 */
export function indentJson(text, step = '  ') {
  let out = '', depth = 0, inStr = false, esc = false;
  const nl = () => '\n' + step.repeat(depth);
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (inStr) {
      out += c;
      if (esc) esc = false;
      else if (c === '\\') esc = true;
      else if (c === '"') inStr = false;
      continue;
    }
    switch (c) {
      case '"': inStr = true; out += c; break;
      case '{': case '[': {
        // Keep empty containers on one line.
        let j = i + 1; while (j < text.length && /\s/.test(text[j])) j++;
        if (text[j] === (c === '{' ? '}' : ']')) { out += c + text[j]; i = j; break; }
        depth++; out += c + nl(); break;
      }
      case '}': case ']': depth--; if (depth < 0) return null; out += nl() + c; break;
      case ',': out += ',' + nl(); break;
      case ':': out += ': '; break;
      case ' ': case '\n': case '\r': case '\t': break;
      default: out += c;
    }
  }
  return depth === 0 && !inStr ? out : null;
}

// "Retrieved in N s": the node's own time ("ms", every answer carries it),
// with the time including the network beside it.
export function took(r) {
  if (!r || typeof r.ms !== 'number') return '';
  const f = (ms) => (ms < 10000 ? (ms / 1000).toFixed(3) : (ms / 1000).toFixed(1));
  const net = typeof r.wall_ms === 'number' ? ` (${f(r.wall_ms)} s including the network)` : '';
  return `Retrieved in ${f(r.ms)} s${net}`;
}
