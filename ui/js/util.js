// Small helpers shared by every panel. No dependencies.
import { refused, tokenFor } from './login.js';

/** Create an element. `props` may hold class, text, attrs (object), on (object of listeners). */
export function el(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (v == null || v === false) continue;
    if (k === 'class') e.className = v;
    else if (k === 'text') e.textContent = v;
    else if (k === 'attrs') for (const [a, av] of Object.entries(v)) { if (av != null && av !== false) e.setAttribute(a, av === true ? '' : av); }
    else if (k === 'on') for (const [ev, fn] of Object.entries(v)) e.addEventListener(ev, fn);
    else if (k === 'dataset') Object.assign(e.dataset, v);
    else if (k === 'ref') v(e); // (styles are set this way: the page allows none in attributes)
    else e[k] = v;
  }
  for (const c of children.flat()) {
    if (c == null || c === false) continue;
    e.append(c instanceof Node ? c : document.createTextNode(String(c)));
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
export async function getJson(url, timeoutMs, signal) {
  const ctl = new AbortController();
  const timer = setTimeout(() => ctl.abort('timeout'), timeoutMs);
  const onOuter = () => ctl.abort('cancelled');
  if (signal) signal.addEventListener('abort', onOuter, { once: true });
  try {
    const t0 = performance.now();
    const token = tokenFor(url);
    const res = await fetch(url, { signal: ctl.signal, cache: 'no-store', redirect: 'error', headers: token ? { Authorization: `Bearer ${token}` } : {} });
    const text = await res.text();
    try {
      const body = JSON.parse(text);
      if (body && typeof body === 'object') {
        body.wall_ms = Math.round(performance.now() - t0);
        if ((res.status === 401 || res.status === 403 || res.status === 503) && body.detail) {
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
    return { ok: false, error: why, unreachable: true };
  } finally {
    clearTimeout(timer);
    if (signal) signal.removeEventListener('abort', onOuter);
  }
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
