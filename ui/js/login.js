// The login: who is logged in, which nodes get to see it, and its screen.
// The token is kept for this tab only (sessionStorage), and goes only to the
// machine that gave it and to the members that machine names: an address in
// a link (?nodes=) never gets it.
import { el, shortAddr } from './util.js';

const KEY = 'nadb.console.login';
const SAID = 'nadb.console.login.message';

const store = {
  get(k) { try { return sessionStorage.getItem(k); } catch { return null; /* storage off */ } },
  set(k, v) { try { sessionStorage.setItem(k, v); return true; } catch { return false; } },
  drop(k) { try { sessionStorage.removeItem(k); } catch { /* storage off */ } },
};

/** {token, user, until, base, hosts} or null. */
let session = null;
try { session = JSON.parse(store.get(KEY)); } catch { /* none */ }
if (session) setTimeout(() => logOut('This login has expired.'), Math.max(0, session.until - Date.now()));

let leaving = false;

export const user = () => session && session.user;

/** The token for a request to `url`, if that machine may see it. */
export function tokenFor(url) {
  return session && session.hosts.includes(new URL(url).hostname) ? session.token : null;
}

const hostsOf = (members) => (members || []).map((m) => m.addr.replace(/:\d+$/, ''));

/** A node we trust named the cluster's members: they may see the token too. */
export function trust(base, members) {
  if (!tokenFor(base)) return;
  const more = hostsOf(members).filter((h) => !session.hosts.includes(h));
  if (!more.length) return;
  session.hosts.push(...more);
  store.set(KEY, JSON.stringify(session));
}

/** A node refused `token`: is the login over? (Not when another cluster's node just does not know it.) */
export function refused(url, code, detail) {
  if (code === 'expired' || code === 'ended' || (code === 'login' && new URL(url).origin === new URL(session.base).origin)) logOut(sentence(detail));
}

/** Forget the login and all that was read with it, and start again. */
export function logOut(message) {
  if (leaving) return;
  leaving = true;
  store.drop(KEY);
  session = null;
  if (message) store.set(SAID, message);
  location.reload();
}

const sentence = (t) => t[0].toUpperCase() + t.slice(1) + (/[.!?]$/.test(t) ? '' : '.');

async function ask(url, init) {
  try {
    const res = await fetch(url, { cache: 'no-store', signal: AbortSignal.timeout(8000), ...init });
    return await res.json();
  } catch { return { ok: false, detail: 'the node does not answer' }; }
}

/**
 * The login screen, for the node at `base`, which answered `said` when asked
 * for its status.
 */
export function mountLogin(root, base, said) {
  const message = store.get(SAID);
  store.drop(SAID);
  const at = shortAddr(base);
  if (!['login', 'expired', 'ended'].includes(said.code)) {
    root.append(el('section', { class: 'panel login', attrs: { 'aria-labelledby': 'h-login' } },
      el('h2', { id: 'h-login', text: `${at} shows nothing yet` }),
      el('p', { text: sentence(said.error) }),
      el('button', { type: 'button', text: 'Try again', on: { click: () => location.reload() } })));
    return;
  }
  const name = el('input', { type: 'text', id: 'login-user', name: 'username', required: true, attrs: { autocomplete: 'username', autocapitalize: 'none', spellcheck: 'false' } });
  const password = el('input', { type: 'password', id: 'login-password', name: 'password', attrs: { autocomplete: 'current-password' } });
  const button = el('button', { type: 'submit', text: 'Log in' });
  const error = el('p', { class: 'error', attrs: { role: 'alert' } });
  const form = el('form', { attrs: { method: 'post' } },
    el('label', { attrs: { for: 'login-user' }, text: 'User' }), name,
    el('label', { attrs: { for: 'login-password' }, text: 'Password' }), password,
    button);
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    if (button.disabled) return;
    button.disabled = true;
    error.textContent = '';
    const r = await ask(base + '/api/login', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ user: name.value, password: password.value }) });
    if (r.ok) {
      const st = await ask(base + '/api/status', { headers: { Authorization: `Bearer ${r.token}` } });
      const hosts = [...new Set([new URL(base).hostname, ...hostsOf(st.members)])];
      const kept = store.set(KEY, JSON.stringify({ token: r.token, user: r.user, until: Date.now() + r.expires_in * 1000, base, hosts }));
      if (kept) { location.reload(); return; }
      r.detail = 'this browser keeps nothing for this page (session storage is off), so the login is lost';
    }
    button.disabled = false;
    error.textContent = sentence(r.detail || r.error || 'the login failed');
    password.select();
    password.focus();
  });
  root.append(el('section', { class: 'panel login', attrs: { 'aria-labelledby': 'h-login' } },
    el('h2', { id: 'h-login', text: `Log in to ${at}` }),
    message ? el('p', { class: 'notice', text: message, attrs: { role: 'status' } }) : null,
    el('p', { class: 'muted', text: 'With a MySQL account of this cluster. You see the tables it may read.' }),
    form, error));
  name.focus();
}
