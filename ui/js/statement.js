// Statements about accounts, roles, grants and policies: how they are
// written, what rights are in plain words, and the dialog that shows a
// statement before it runs, and then sends just that (POST /api/access).
import { accessElement as el, visible } from './util.js';
import { approve, logOut } from './login.js';

/** 'text' and `name`, as SQL. */
export const quote = (s) => `'${s.replace(/\\/g, '\\\\').replace(/'/g, "''")}'`;
export const ident = (s) => '`' + s.replace(/`/g, '``') + '`';
export const account = (w) => `${quote(w.user)}@${quote(w.host)}`;
export const level = (db, tbl) => `${db === '*' ? '*' : ident(db)}.${tbl === '*' ? '*' : ident(tbl)}`;
/** "db.table" of the catalogue, as SQL. */
export const tableSql = (full) => { const i = full.indexOf('.'); return level(full.slice(0, i), full.slice(i + 1)); };

/** For people: ann, or ann@192.0.2.% if she comes from there only. */
export const who = (w) => (w.host === '%' ? w.user : `${w.user}@${w.host}`);
export const same = (a, b) => a.user === b.user && a.host === b.host;

/** Every right there is, and what it lets one do. */
export const RIGHTS = [
  ['SELECT', 'read rows'],
  ['INSERT', 'add rows'],
  ['UPDATE', 'change rows'],
  ['DELETE', 'delete rows'],
  ['CREATE', 'create tables'],
  ['DROP', 'drop tables'],
  ['ALTER', 'change how tables are made'],
  ['INDEX', 'add and drop indexes'],
  ['REFERENCES', 'point foreign keys at it'],
  ['CREATE TEMPORARY TABLES', 'make temporary tables'],
  ['TRIGGER', 'make triggers'],
  ['CREATE USER', 'administer accounts, roles and row policies'],
  ['GRANT OPTION', 'give these rights to others'],
];
/** Those a column can have. */
export const OF_COLUMNS = ['SELECT', 'INSERT', 'UPDATE', 'REFERENCES'];
const WORDS = new Map(RIGHTS);

const and = (l) => (l.length < 2 ? l.join('') : `${l.slice(0, -1).join(', ')} and ${l[l.length - 1]}`);
const upper = (t) => t[0].toUpperCase() + t.slice(1);

/** Where a right is good for: "Everything", "Database shop", "Table shop.items", "Columns a, b of shop.items". */
function place(g) {
  if (g.db === '*') return 'Everything';
  if (g.tbl === '*') return `Database ${g.db}`;
  if (!g.cols) return `Table ${g.db}.${g.tbl}`;
  return `${g.cols.length > 1 ? 'Columns' : 'Column'} ${g.cols.join(', ')} of ${g.db}.${g.tbl}`;
}

/** What these privileges let one do there. */
export function words(privs) {
  if (RIGHTS.every(([p]) => privs.includes(p))) return 'Do everything, and give any right to others.';
  const most = RIGHTS.filter(([p]) => p !== 'CREATE USER' && p !== 'GRANT OPTION' && p !== 'CREATE TEMPORARY TABLES').every(([p]) => privs.includes(p));
  const said = most
    ? ['do everything with the data and the tables', ...['CREATE USER', 'GRANT OPTION'].filter((p) => privs.includes(p)).map((p) => WORDS.get(p))]
    : RIGHTS.filter(([p]) => privs.includes(p)).map(([, t]) => t);
  return said.length ? `${upper(and(said))}.` : 'Nothing yet.';
}

/** The rights of an account or role by place, columns with the same rights together: {place, privs, db, tbl, cols}. */
export function rights(grants) {
  const out = [];
  for (const g of grants) {
    if (g.col == null) { out.push({ ...g, cols: null }); continue; }
    const key = g.privs.join();
    const with_ = out.find((o) => o.cols && o.db === g.db && o.tbl === g.tbl && o.privs.join() === key);
    if (with_) with_.cols.push(g.col); else out.push({ db: g.db, tbl: g.tbl, cols: [g.col], privs: g.privs });
  }
  const order = (g) => (g.db === '*' ? 0 : g.tbl === '*' ? 1 : g.cols ? 3 : 2);
  out.sort((a, b) => order(a) - order(b) || place(a).localeCompare(place(b)));
  return out.map((g) => ({ ...g, place: place(g) }));
}

/** GRANT or REVOKE of `privs` at one place. */
export function grantSql(grant, privs, g, to) {
  const list = privs.map((p) => (g.cols && p !== 'GRANT OPTION' ? `${p} (${g.cols.map(ident).join(', ')})` : p));
  const option = grant && privs.includes('GRANT OPTION');
  const named = option ? list.filter((p) => p !== 'GRANT OPTION') : list;
  if (!named.length || !to) return null;
  return `${grant ? 'GRANT' : 'REVOKE'} ${named.join(', ')} ON ${level(g.db, g.tbl)} ${grant ? 'TO' : 'FROM'} ${account(to)}${option ? ' WITH GRANT OPTION' : ''}`;
}

let serial = 0;

/** A field of a form: {name, label, type, value, options, help, ...}. */
function field(f, changed) {
  const id = `f-${++serial}`;
  const help = f.help ? el('span', { class: 'help muted small', id: `${id}-h`, text: f.help }) : null;
  const attrs = { 'aria-describedby': help ? help.id : null, autocomplete: f.autocomplete || 'off', spellcheck: 'false', autocapitalize: 'none', list: f.suggest ? `${id}-l` : null, placeholder: f.placeholder };
  const on = { input: changed, change: changed };
  if (f.type === 'checks') {
    const boxes = f.options.map(([value, label, set]) => el('input', { type: 'checkbox', value, checked: !!set, id: `${id}-${value.replace(/\W/g, '-')}`, on }));
    return {
      node: el('fieldset', { class: 'checks' }, el('legend', { text: f.label }), help,
        f.options.map(([value, label], i) => el('label', { attrs: { for: boxes[i].id } }, boxes[i], el('span', {}, upper(label), el('code', { class: 'muted', text: ` ${value}` }))))),
      get: () => boxes.filter((b) => b.checked && !b.disabled).map((b) => b.value),
      only(allowed) { for (const b of boxes) { b.disabled = !allowed.includes(b.value); b.closest('label').hidden = b.disabled; } },
      show(on) { this.node.hidden = !on; },
    };
  }
  let input;
  if (f.type === 'select') input = el('select', { id, attrs, on }, f.options.map(([value, label]) => el('option', { value, text: label, selected: value === f.value })));
  else if (f.type === 'area') input = el('textarea', { id, value: f.value || '', rows: 3, attrs, on, class: 'mono' });
  else if (f.type === 'check') input = el('input', { type: 'checkbox', id, checked: !!f.value, attrs: { 'aria-describedby': attrs['aria-describedby'] }, on });
  else input = el('input', { type: f.type || 'text', id, value: f.value || '', required: !!f.required, attrs, on });
  const label = el('label', { attrs: { for: id }, text: f.label });
  const list = f.suggest ? el('datalist', { id: `${id}-l` }) : null;
  const node = el('div', { class: f.type === 'check' ? 'field check' : 'field' }, f.type === 'check' ? [input, label] : [label, input], list, help);
  return {
    node, input,
    get: () => (f.type === 'check' ? input.checked : f.type === 'password' || f.type === 'select' ? input.value : input.value.trim()),
    suggest(v) { if (list) list.replaceChildren(...v.map((x) => el('option', { value: x, label: visible(x) }))); },
    show(on) { node.hidden = !on; },
  };
}

/**
 * Ask for what a statement needs, show it, and run it when told to.
 *
 *   title, text      what this is
 *   lost             what is lost by it (then it is asked with Cancel first)
 *   fields           what to ask for
 *   update(fields)   after each change, to show and hide some
 *   sql(values)      the statement, or several to run one after the other; null: something is missing
 *   button           what the button says
 *   base             the node to send it to
 *   mine             it ends this login: what to say at the next
 * Resolves with a report of completed steps, or null if nothing ran.
 */
export function ask({ title, text, lost, fields = [], update, sql, button, base, mine }) {
  const said = el('p', { class: 'error', attrs: { role: 'alert' } });
  const shown = el('pre', { class: 'sql', attrs: { tabindex: '0', 'aria-label': 'The statement that will run' } });
  const run = el('button', { type: 'submit', class: lost ? 'danger' : 'primary', text: button });
  const cancel = el('button', { type: 'button', text: 'Cancel', attrs: { autofocus: lost || !fields.length ? true : null } });
  const made = {};
  let list = [], done = 0, busy = false, unknown = false;
  function report() {
    const describe = part => part.map(s => visible(s) + ';').join(' ');
    const parts = [];
    if (done) parts.push('Ran ' + describe(list.slice(0, done)));
    if (unknown) parts.push('Unknown whether this ran. Check before retrying. ' + describe([list[done]]));
    const rest = list.slice(done + Number(unknown));
    if (rest.length) parts.push('Did not run ' + describe(rest));
    return parts.join(' ');
  }
  const values = () => Object.fromEntries(Object.entries(made).map(([k, f]) => [k, f.get()]));
  function changed() {
    if (update) update(made);
    const s = sql(values());
    list = (Array.isArray(s) ? s : [s]).filter(Boolean);
    shown.textContent = list.length ? list.map((x) => visible(x) + ';').join('\n') : 'Fill in the fields above to see the statement.';
    shown.classList.toggle('muted', !list.length);
    run.disabled = !list.length || busy;
    said.textContent = '';
  }
  for (const f of fields) made[f.name] = field(f, changed);
  const needsPassword = () => list.some((x) => x.includes('?')) && made.password;
  const form = el('form', { attrs: { novalidate: true } },
    text ? el('p', { text }) : null,
    lost ? el('div', { class: 'lost' }, el('p', {}, el('strong', { text: 'What is lost' })), el('ul', {}, lost.map((l) => el('li', { text: l })))) : null,
    Object.values(made).map((f) => f.node),
    el('h2', { text: 'This will run' }), shown,
    made.password ? el('p', { class: 'muted small', text: 'The password takes the place of the ? and is sent apart. It is not shown, logged or kept.' }) : null,
    said, el('div', { class: 'buttons' }, cancel, run));
  const id = `d-${++serial}`;
  const dialog = el('dialog', { class: 'ask', attrs: { 'aria-labelledby': id } }, el('h1', { id, text: title }), form);
  if (fields.length && !lost) { const first = Object.values(made)[0]; if (first.input) first.input.setAttribute('autofocus', ''); }
  changed();
  document.body.append(dialog);
  dialog.showModal();
  return new Promise((resolve) => {
    cancel.addEventListener('click', () => dialog.close());
    dialog.addEventListener('cancel', (e) => { if (busy) e.preventDefault(); });
    dialog.addEventListener('close', () => {
      dialog.remove();
      resolve(done || unknown ? { complete: done === list.length, message: report() } : null);
    });
    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      if (busy || run.disabled) return;
      const secret = needsPassword() ? made.password.get() : null;
      if (made.password && !secret) { said.textContent = 'Give a password.'; made.password.input.focus(); return; }
      busy = true; run.disabled = true; cancel.disabled = true; said.textContent = '';
      // Keep the preview and the eventual report on the same inputs while
      // a review or a submission is in flight.
      const fields = form.querySelectorAll('input:enabled, select:enabled, textarea:enabled');
      for (const c of fields) c.disabled = true;
      for (const s of list.slice(done)) {
        const r = await approve(`${base}/api/access`, { sql: s, password: s.includes('?') && secret ? secret : undefined }, s + ';');
        if (r.cancelled) { busy = false; dialog.close(); return; }
        if (!r.ok) {
          busy = false; cancel.disabled = false;
          // (Refused for good: the same again gets the same answer. `changed` lets it go again.)
          unknown = !r.review && (r.unreachable || r.code === 'busy');
          run.disabled = unknown || (!r.unreachable && !['busy', 'approval', 'code', 'wait_code', 'too_often'].includes(r.code));
          if (run.disabled && lost) cancel.focus();
          // (What ran is not run again: the rest goes on with these values.)
          if (!done && !unknown) for (const c of fields) c.disabled = false;
          const why = r.error || 'it was refused';
          said.textContent = (done || unknown ? report() + ' ' : '') + visible(upper(why)) + (/[.!?]$/.test(why) ? '' : '.');
          return;
        }
        done++;
        if (r.note) alertLater(r.note);
      }
      busy = false;
      if (mine) { logOut(mine); return; }
      dialog.close();
    });
  });
}

let later = null;
const alertLater = (t) => { later = t; };
/** What a statement that ran wants to be known besides. */
export function note() { const t = later; later = null; return t; }
