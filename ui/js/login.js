// The login: who is logged in, which nodes get to see it, and its screen.
// The token is kept for this tab only (sessionStorage), and goes only to the
// origin (scheme, host and port) that gave it and to those its answer to the
// login named: the members' consoles. Never to an address from a link
// (?nodes=), a saved list or a member list a node shows, nor to another port
// of a node's machine.
import { el, sendJson, shortAddr, visible } from './util.js';

const KEY = 'nadb.console.login';
const SAID = 'nadb.console.login.message';

const store = {
  get(k) { try { return sessionStorage.getItem(k); } catch { return null; /* storage off */ } },
  set(k, v) { try { sessionStorage.setItem(k, v); return true; } catch { return false; } },
  drop(k) { try { sessionStorage.removeItem(k); } catch { /* storage off */ } },
};

/** {token, user, until, base, origins} or null. */
let session = null;
try { session = JSON.parse(store.get(KEY)); } catch { /* none */ }
if (session && !Array.isArray(session.origins)) { session = null; store.drop(KEY); } // of an older page
if (session) setTimeout(() => logOut('This login has expired.'), Math.max(0, session.until - Date.now()));

let leaving = false;
let confirming = false;
let pendingLogout;
const safety = 'A code cannot protect you on a false page. Check the certificate before entering your password or a code. Use trusted HTTPS if possible.';

export const wrongCodes = () => session?.wrong || 0;
export const user = () => session && session.user;

/** The token for a request to `url`, if that node may see it. */
export function tokenFor(url) {
  return session && session.origins.includes(new URL(url).origin) ? session.token : null;
}

/** While logged in, is this address none of those the login named? What it says is then not this cluster's. */
export const stranger = (base) => !!session && !tokenFor(base);

/** A node refused `token`: is the login over? (Not when another cluster's node just does not know it.) */
export function refused(url, code, detail) {
  if (!session) return;
  if (code === 'expired' || code === 'ended' || code === 'elsewhere' || (code === 'login' && new URL(url).origin === new URL(session.base).origin)) logOut(sentence(detail));
}

/** Forget the login and all that was read with it, and start again. */
export function logOut(message) {
  if (leaving) return;
  if (confirming) { pendingLogout = message || 'Please log in again.'; return; }
  leaving = true;
  store.drop(KEY);
  session = null;
  if (message) store.set(SAID, message);
  location.reload();
}

const sentence = (t) => t[0].toUpperCase() + t.slice(1) + (/[.!?]$/.test(t) ? '' : '.');

async function ask(url, init) {
  try {
    const res = await fetch(url, { cache: 'no-store', redirect: 'error', signal: AbortSignal.timeout(8000), ...init });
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
  if (!['login', 'expired', 'ended', 'elsewhere'].includes(said.code)) {
    root.append(el('section', { class: 'panel login', attrs: { 'aria-labelledby': 'h-login' } },
      el('h2', { id: 'h-login', text: `${at} shows nothing yet` }),
      el('p', { text: sentence(said.error) }),
      el('button', { type: 'button', text: 'Try again', on: { click: () => location.reload() } })));
    return;
  }
  const name = el('input', { type: 'text', id: 'login-user', name: 'username', required: true, attrs: { autocomplete: 'username', autocapitalize: 'none', spellcheck: 'false' } });
  const password = el('input', { type: 'password', id: 'login-password', name: 'password', attrs: { autocomplete: 'current-password' } });
  const code = el('input', { type: 'password', id: 'login-code', attrs: { autocomplete: 'one-time-code', 'aria-describedby': 'login-help', spellcheck: 'false', autocapitalize: 'none' } });
  const button = el('button', { type: 'submit', text: 'Log in' });
  const error = el('p', { class: 'error', attrs: { role: 'alert' } });
  const form = el('form', { attrs: { method: 'post' } },
    el('label', { attrs: { for: 'login-user' }, text: 'User' }), name,
    el('label', { attrs: { for: 'login-password' }, text: 'Password' }), password,
    el('label', { attrs: { for: 'login-code' }, text: 'Code (if set)' }), code,
    button);
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    if (button.disabled) return;
    button.disabled = true;
    error.textContent = '';
    const r = await ask(base + '/api/login', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ user: name.value, password: password.value, code: code.value.trim() }) });
    code.value = '';
    if (r.ok) {
      const origins = [...new Set([base, ...(r.consoles || [])].map((u) => new URL(u).origin))];
      const kept = store.set(KEY, JSON.stringify({ token: r.token, user: r.user, wrong: r.wrong_codes, until: Date.now() + r.expires_in * 1000, base, origins }));
      if (kept) { location.reload(); return; }
      r.detail = 'this browser keeps nothing for this page (session storage is off), so the login is lost';
    }
    button.disabled = false;
    error.textContent = sentence(r.detail || r.error || 'the login failed');
    if (r.error === 'code' || r.error === 'wait_code') { code.focus(); return; }
    password.select();
    password.focus();
  });
  root.append(el('section', { class: 'panel login', attrs: { 'aria-labelledby': 'h-login' } },
    el('h2', { id: 'h-login', text: `Log in to ${at}` }),
    message ? el('p', { class: 'notice', text: message, attrs: { role: 'status' } }) : null,
    el('p', { class: 'muted', text: 'With a MySQL account of this cluster. You see the tables it may read.' }),
    form, error,
    el('p', { id: 'login-help', class: 'small', text: 'If you set up an authenticator, enter its six digits or one recovery code.' }),
    el('p', { class: 'small muted', text: safety })));
  name.focus();
}

// Draw the modules locally. No URL, image request or browser storage.
function drawQr(bits) {
  const n = Math.sqrt(bits?.length);
  if (!Number.isInteger(n) || n < 21 || n > 177 || !/^[01]+$/.test(bits)) return null;
  const side = (n + 8) * 5;
  const canvas = el('canvas', { width: side, height: side, attrs: { role: 'img', 'aria-label': 'Scan with your authenticator or use the text below' } });
  const ctx = canvas.getContext('2d');
  if (!ctx) return null;
  ctx.fillStyle = '#fff';
  ctx.fillRect(0, 0, side, side);
  ctx.fillStyle = '#000';
  for (let i = 0; i < bits.length; i++) {
    if (bits[i] === '1') ctx.fillRect((4 + i % n) * 5, (4 + Math.floor(i / n)) * 5, 5, 5);
  }
  return canvas;
}

export function setupFactor(replacing = false) {
  const base = location.origin;
  if (location.protocol !== 'https:' || !tokenFor(base)) return;
  const title = el('h1', { id: 'setup-title', text: replacing ? 'Change your authenticator' : 'Set up an authenticator' });
  const box = el('dialog', { class: 'ask factor', attrs: { 'aria-labelledby': title.id } });
  const info = el('div', {}, el('p', { text: safety }),
    el('p', { text: replacing ? 'You will need both apps. Replacing the key also replaces all recovery codes.' : 'This adds a code to your console login. MySQL will still accept your password alone.' }));
  const label = el('label', { text: 'Enter your password again', attrs: { for: 'setup-input' } });
  const input = el('input', { type: 'password', id: 'setup-input', attrs: { autocomplete: 'current-password' } });
  const error = el('p', { class: 'error', attrs: { role: 'alert' } });
  const next = el('button', { type: 'submit', text: 'Continue' });
  const cancel = el('button', { type: 'button', text: 'Cancel', class: 'quiet', on: { click: () => box.close() } });
  const form = el('form', { method: 'post' }, info, label, input, error, el('div', { class: 'actions' }, next, cancel));
  box.append(title, form);
  document.body.append(box);
  let ticket;
  box.oncancel = e => { if (confirming || leaving) e.preventDefault(); };
  box.onclose = () => { box.replaceChildren(); box.remove(); };
  form.onsubmit = async e => {
    e.preventDefault();
    if (next.disabled || !tokenFor(base)) return;
    error.textContent = '';
    next.disabled = true;
    // Confirmation revokes this tab's token. A poll may notice before
    // the answer arrives. Keep the one copy of the recovery codes visible.
    confirming = cancel.disabled = !!ticket;
    const data = ticket ? { ticket, code: input.value.trim() } : { password: input.value };
    input.value = '';
    const result = replacing && ticket
      ? await approve(base + '/api/factor', data, 'Replace your authenticator and all recovery codes. Use the old app to approve this.')
      : await sendJson(base + '/api/factor', data, 20000);
    confirming = cancel.disabled = next.disabled = false;
    if (!box.open) return;
    if (!result.ok) {
      if (pendingLogout) return logOut(pendingLogout);
      error.textContent = result.cancelled ? 'No change was made.' : result.error || 'Setup failed. Start again.';
      input.focus();
      return;
    }
    if (!ticket) {
      ticket = result.ticket;
      info.replaceChildren(el('p', { text: 'Scan this with your authenticator app or enter the key below. Keep it private.' }),
        drawQr(result.qr), el('code', { text: result.secret }),
        el('p', { text: 'Enter the six digits from the app within five minutes. This will end your console logins.' }));
      label.textContent = replacing ? 'Code from the new app' : 'Code from the app';
      input.autocomplete = 'one-time-code';
      input.inputMode = 'numeric';
      input.required = true;
      next.textContent = replacing ? 'Review change' : 'Turn on codes';
      input.focus();
      box.scrollTop = 0;
      return;
    }
    leaving = true;
    store.drop(KEY);
    session = null;
    ticket = null;
    info.replaceChildren();
    title.textContent = 'Save these recovery codes';
    const done = el('button', { type: 'button', text: 'I saved them. Log in again', on: { click: () => location.reload() } });
    box.replaceChildren(title, el('p', { text: 'Codes are on. Store these ten codes somewhere safe, away from your phone. Each works once with your password. You will only see them here.' }),
      el('ol', {}, result.recovery.map(text => el('li', {}, el('code', { text })))), done);
    done.focus();
    box.scrollTop = 0;
  };
  box.showModal();
  input.focus();
}

// Keep the exact action fixed while the user reads and confirms it.
// The description is text for the reader. The server binds all arguments.
export async function approve(url, data, description, timeout = 20000) {
  if (!url.startsWith('https://') || !tokenFor(url)) return { ok: false, error: 'Open a node over HTTPS and log in again.' };
  const action = typeof data === 'string' ? data : JSON.stringify(data);
  const start = performance.now();
  const first = await sendJson(url, { action }, 10000);
  if (!first.ok || !first.ticket) return { ...first, ok: false, review: true, error: first.error || 'This node cannot check approvals yet.' };
  const info = el('p', { class: 'muted' });
  const input = el('input', { type: 'password', id: 'approve-code', required: true,
    attrs: { inputmode: 'numeric', pattern: '[0-9]{6}', autocomplete: 'one-time-code' } });
  const run = el('button', { type: 'submit', text: 'Approve once' });
  const cancel = el('button', { type: 'button', text: 'Cancel', class: 'quiet' });
  const form = el('form', { method: 'post' },
    el('h1', { id: 'approve-title', text: 'Approve this change' }),
    el('pre', { class: 'sql', text: visible(description), tabIndex: 0 }),
    el('p', { text: 'Use a fresh six-digit code. If you just used one, wait for the next code.' }),
    el('label', { text: 'Authenticator code', attrs: { for: input.id } }), input, info,
    el('div', { class: 'actions' }, cancel, run));
  const dialog = el('dialog', { class: 'ask factor approval', attrs: { 'aria-labelledby': 'approve-title' } }, form);
  document.body.append(dialog);
  const code = await new Promise(resolve => {
    const tick = () => {
      const left = Math.ceil(60 - (performance.now() - start) / 1000);
      info.textContent = left > 0 ? left + ' s left' : 'Time is up. Cancel and review the action again.';
      run.disabled = left <= 0;
    };
    const timer = setInterval(tick, 500);
    tick();
    cancel.onclick = () => dialog.close();
    form.onsubmit = e => { e.preventDefault(); if (!run.disabled) dialog.close('approved'); };
    dialog.onclose = () => {
      clearInterval(timer);
      resolve(dialog.returnValue === 'approved' ? input.value : '');
      input.value = '';
      dialog.remove();
    };
    dialog.showModal();
    input.focus();
  });
  if (!code) return { ok: false, cancelled: true };
  return sendJson(url, { action, ticket: first.ticket, code }, timeout);
}
