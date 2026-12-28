// The page of `nadb setup --web`: asks which machines, shows what was seen,
// the plan and how it goes. The program that serves this does the work.
import { el } from './util.js';

const $ = (id) => document.getElementById(id);
const base = location.pathname.replace(/[^/]*$/, '');
// (Of this address: another setup in the same tab has another.)
const KEPT = `nadb.setup.${base}`;
let key = sessionStorage.getItem(KEPT) || '';
let last = '';
let over = false;
/** The questions are filled in once, and then the person's. */
let asked = false;

function fail(text) {
  $('error').textContent = text;
  $('error').hidden = !text;
  if (text) $('error').scrollIntoView({ block: 'nearest' });
}

async function ask(method, path, body) {
  let r;
  try {
    r = await fetch(base + path, { method, body: body && JSON.stringify(body), headers: { 'X-Nadb-Setup': key }, cache: 'no-store' });
  } catch {
    throw Object.assign(new Error('nadb setup --web does not answer: it has ended, or the tunnel to it is cut. Start it again; it goes on from there.'), { gone: true });
  }
  const j = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(j.error || `HTTP ${r.status}`);
  return j;
}

/** Tell errors, whatever a button does; and it does it once. */
const told = (f) => async (e) => {
  e?.preventDefault?.();
  const b = e?.submitter || e?.currentTarget;
  if (b) b.disabled = true;
  fail('');
  try { await f(e); } catch (x) { fail(x.message); }
  if (b) b.disabled = false;
};
/** A button that asks for something and shows what became of it. */
const does = (path, body) => told(async () => { await ask('POST', path, body?.()); await draw(); });

// The questions ------------------------------------------------------------

let count = 0;
function addMachine(m = {}) {
  const id = ++count;
  const said = el('p', { class: 'said muted', attrs: { role: 'status' } });
  const to = el('input', { type: 'text', id: `to-${id}`, value: m.to || '', spellcheck: false, placeholder: 'user@10.0.0.1, or local', attrs: { autocapitalize: 'none' } });
  const list = el('datalist', { id: `own-${id}` });
  const address = el('input', { type: 'text', id: `at-${id}`, value: m.address || '', spellcheck: false, attrs: { list: list.id, autocapitalize: 'none' } });
  const kind = el('select', { id: `kind-${id}` }, el('option', { value: 'data', text: 'data' }), el('option', { value: 'witness', text: 'witness' }));
  kind.value = m.kind || 'data';
  const row = el('li', { class: 'machine' },
    el('div', {}, el('label', { htmlFor: to.id, text: 'As ssh takes it' }), to),
    el('div', {}, el('label', { htmlFor: address.id, text: 'Its address for the other nodes' }), address, list),
    el('div', {}, el('label', { htmlFor: kind.id, text: 'Keeps' }), kind),
    el('button', { type: 'button', class: 'quiet', text: 'Remove', attrs: { 'aria-label': 'Remove this machine' }, on: { click: () => row.remove() } }),
    said);
  const say = (text, bad) => { said.textContent = text; said.className = `said ${bad ? 'error' : 'muted'}`; };
  let own = m.address || '';
  row.reach = async () => {
    const name = to.value.trim();
    if (!name) return say('');
    say('Trying it…');
    try {
      const a = (await ask('POST', 'machine', { to: name })).addresses;
      if (to.value.trim() !== name) return;
      list.replaceChildren(...a.map((v) => el('option', { value: v })));
      if (!address.value || address.value === own) address.value = own = a[0] || '';
      say(`It answers.${a.length > 1 ? ` Its addresses: ${a.join(', ')}` : ''}`);
    } catch (e) {
      if (to.value.trim() === name) say(e.message, true);
    }
  };
  to.addEventListener('change', () => { row.trying = row.reach(); });
  row.answers = () => ({ to: to.value.trim(), address: address.value.trim(), kind: kind.value, ports: m.ports || '' });
  $('machines').append(row);
}
$('add').addEventListener('click', () => { addMachine(); $('machines').lastElementChild.querySelector('input').focus(); });

/** `0.0.0.0:3306` is shown as the port alone. */
const port = (at, usual) => (at || usual).replace(/^0\.0\.0\.0:/, '');

function fillIn(f) {
  asked = true;
  $('machines').replaceChildren();
  const nodes = f.nodes || [{}, {}, {}];
  nodes.forEach(addMachine);
  $('mysql').value = port(f.mysql, '3306');
  $('http').value = port(f.http, '7300');
  $('dir').value = f.dir;
  $('from-file').hidden = !f.nodes && !f.wrong;
  const fixed = f.given || f.own;
  $('from-file').textContent = f.own ? `${f.file} in this folder was not written by nadb setup, so it goes as it is. To answer here instead, move it away and load this page again.` : f.given ? `These are the machines of ${f.file}. To change something, change it in that file.` : `These are your answers of last time (${f.file}). With them that setup goes on.`;
  if (f.wrong) $('from-file').textContent = `What was in ${f.file} cannot be read: ${f.wrong}`;
  for (const i of $('ask').querySelectorAll('input, select, .machine button')) i.disabled = fixed;
  $('add').hidden = fixed;
  $('more').hidden = fixed;
  $('undo-old').hidden = !f.nodes;
  $('ask').dataset.given = fixed ? 'yes' : '';
}

$('ask').addEventListener('submit', told(async () => {
  let plan;
  if (!$('ask').dataset.given) {
    const rows = [...$('machines').children];
    await Promise.all(rows.map((r) => r.trying));
    const nodes = rows.map((r) => r.answers()).filter((a) => a.to || a.address);
    if (!nodes.length) throw new Error('Name a machine first.');
    plan = { nodes, mysql: $('mysql').value.trim(), http: $('http').value.trim(), dir: $('dir').value.trim() };
  }
  await ask('POST', 'look', plan);
  await draw();
}));

function undo() {
  $('sure').returnValue = '';
  $('sure').showModal();
}
$('sure').addEventListener('close', () => { if ($('sure').returnValue === 'yes') does('undo')(); });
$('undo-old').addEventListener('click', undo);

// What was seen, planned and done ------------------------------------------

const lightWord = { green: 'good', amber: 'could be better', red: 'in the way' };

function checkRow(c) {
  return el('li', {}, el('span', { class: `light ${c.light}`, text: c.light, title: lightWord[c.light] }), el('span', { class: 'muted', text: c.what }), el('span', { text: c.said }),
    c.fix && el('span', { class: 'fix muted', text: c.fix }));
}

/** The steps of one machine in words. */
function words(p) {
  const files = p.steps.filter((s) => s.do === 'file');
  const at = (test) => files.find(test)?.at;
  const has = (word) => p.steps.some((s) => s.do === 'command' && s.command.startsWith(word));
  const unit = at((f) => f.at.endsWith('.service'));
  const conf = at((f) => f.kind === 'text' && f.at.endsWith('.conf'));
  const key = at((f) => f.kind === 'key');
  const program = at((f) => f.kind === 'program');
  const data = p.steps.find((s) => s.do === 'folder' && s.owner === 'nadb')?.at;
  return [
    has('useradd') && 'Makes a system user nadb that nobody can log in as.',
    program && `Puts the program at ${program}.`,
    conf && `Writes the settings to ${conf}.`,
    key && `Writes the cluster key to ${key}, for the user nadb only.`,
    data && (p.kind === 'witness' ? `Keeps its votes in ${data}. (A witness has none of your data.)` : `Keeps the data in ${data}.`),
    unit && 'Starts nadb as a service, which also starts with the machine.',
    `Listens on the ports ${p.ports}.`,
  ].filter(Boolean);
}

function exactly(s) {
  if (s.do === 'command') return s.command;
  return `${s.do} ${s.at}${s.mode ? ` (${s.mode}, ${s.owner}${s.there ? ', there already' : ''})` : ''}`;
}

function card(title, sub, ...rest) {
  return el('section', { class: 'panel card' }, el('h2', {}, title, sub && el('span', { class: 'muted', text: ` ${sub}` })), rest);
}

function cards(s) {
  const of = (n, step) => s.events.filter((e) => e.step === step && e.node === n);
  const planning = s.phase === 'plan';
  const working = ['doing', 'failed', 'undoing', 'undone', 'done'].includes(s.phase);
  const one = (n, title, sub) => {
    const did = of(n, 'do').at(-1);
    const seen = of(n, 'check');
    const plan = of(n, 'plan')[0];
    const list = seen.length > 0 && el('ul', { class: 'rows' }, seen.map(checkRow));
    const bad = seen.some((c) => c.light !== 'green');
    const parts = [];
    if (did && (working || !seen.length)) {
      const word = { doing: el('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }), done: el('span', { class: 'light green', text: 'done ' }), failed: el('span', { class: 'light red', text: 'failed ' }) }[did.state];
      parts.push(el('p', { class: 'doing' }, did.state === 'doing' && !s.busy ? null : word, did.said));
    }
    if (planning && plan) {
      parts.push(el('ul', { class: 'words' }, words(plan).map((w) => el('li', { text: w }))),
        el('details', {}, el('summary', { text: 'Exactly' }), el('pre', { class: 'sql', text: plan.steps.map(exactly).join('\n') })));
    }
    if (list) parts.push(planning || working ? el('details', { open: planning && bad }, el('summary', { text: bad ? 'What was seen (something could be better)' : 'What was seen: all good' }), list) : list);
    return parts.length ? card(title, sub, parts) : null;
  };
  const nodes = (s.nodes || []).map((n) => one(n.node, n.to, `${n.kind}, node ${n.node}, ${n.address}`));
  return [...nodes, one(null, 'All together')].filter(Boolean);
}

const button = (text, on, kind) => el('button', { type: 'button', class: kind, text, on: { click: on } });

function row(name, value, copy) {
  if (!value) return [];
  const shown = value instanceof Node ? value : el('code', { text: value });
  const b = copy && navigator.clipboard && el('button', { type: 'button', class: 'quiet', text: 'Copy', on: { click: () => navigator.clipboard.writeText(value).then(() => { b.textContent = 'Copied'; }) } });
  return [el('dt', { text: name }), el('dd', {}, shown, b)];
}

const STEP = { ask: 'ask', looking: 'look', red: 'look', plan: 'plan', doing: 'do', failed: 'do', undoing: 'do', undone: 'do', already: 'done', done: 'done' };

/** What each phase says: colour, heading, sentence, buttons. */
function says(s) {
  const amber = s.events.some((e) => e.light === 'amber');
  const stop = [button(s.stopping ? 'Stopping…' : 'Stop', does('stop'))];
  const again = () => button('Look again', does('look'), 'primary');
  const change = () => button('Change the machines', does('no'));
  const close = () => button('Close', told(end));
  switch (s.phase) {
    case 'looking': return ['', 'Looking at the machines', 'nadb is copied into a folder there for this, which is removed at the end. Nothing else is changed.', stop];
    case 'red': return ['red', 'Something is in the way', s.error || 'What is red below has to be put right first. Nothing was changed.', [again(), change()]];
    case 'plan': return [amber ? 'amber' : 'green', 'This is the plan', `${amber ? 'It works, and something could be better: see amber below. ' : ''}Nothing was changed yet. If you say yes, this is done on all machines at once${s.account ? ', and the first account is made' : ''}. No firewall is changed.`, [button('Yes, do it', does('yes', () => ({ user: $('user').value.trim(), password: $('password').value })), 'primary'), change()]];
    case 'doing': return ['', 'Setting up the cluster', 'This takes a few seconds, or a minute on slow machines.', stop];
    case 'failed': return ['red', 'It is not finished', `${s.error || ''}\nWhat is done stays. Go on from there, or undo it.`, [button('Go on', does('look'), 'primary'), button('Undo', undo, 'danger quiet')]];
    case 'undoing': return ['', 'Taking away what this setup made', '', stop];
    case 'undone': return ['green', 'Undone', 'The machines are as they were.', [button('Start again', does('no')), close()]];
    case 'already': return ['green', 'This cluster is set up already', 'Its state, on any of its machines: sudo nadb status --config /etc/nadb/nadb.conf', [close()]];
    default: return ['green', 'The cluster runs', `It took ${Math.round(s.end.seconds)} s. Any of the machines will do for programs.`, []];
  }
}

/** `password`: one that was made up, once the cluster runs. */
function show(s, password) {
  const text = JSON.stringify(s);
  if (text === last) return;
  const before = last && JSON.parse(last).phase;
  last = text;
  for (const li of $('steps').children) {
    if (li.dataset.step === STEP[s.phase]) li.setAttribute('aria-current', 'step'); else li.removeAttribute('aria-current');
  }
  $('ask').hidden = s.phase !== 'ask';
  $('work').hidden = s.phase === 'ask';
  if (s.phase === 'ask') {
    if (!asked || before !== 'ask') fillIn(s.form);
    if (s.error) fail(s.error);
    return;
  }
  const [state, title, lead, buttons] = says(s);
  $('answer').dataset.state = state;
  $('title').textContent = title;
  $('lead').textContent = lead;
  $('lead').className = 'doing';
  $('account').hidden = s.phase !== 'plan' || !s.account;
  if (s.phase === 'plan' && before !== 'plan') $('user').value = s.user;
  if (s.phase !== 'plan') $('password').value = '';
  $('buttons').replaceChildren(...buttons);
  $('result').hidden = s.phase !== 'done';
  if (s.phase === 'done') {
    const e = s.end;
    $('result').replaceChildren(...[
      row('Console', e.console && el('a', { href: e.console, target: '_blank', rel: 'noopener noreferrer', text: e.console })),
      row('MySQL', e.mysql, true),
      row('Account', e.user),
      row('Password', password, true),
      password && [el('dt', { text: '' }), el('dd', {}, el('strong', { text: 'Write it down now: it is shown this once, and kept nowhere.' }))],
      row('Cluster key', el('span', { text: 'It is on the machines, in /etc/nadb/cluster.key. Keep a copy somewhere safe, away from them.' })),
      row('Status', 'sudo nadb status --config /etc/nadb/nadb.conf', true),
    ].filter(Boolean).flat());
  }
  $('cards').replaceChildren(...cards(s));
  if (before !== s.phase) window.scrollTo(0, 0);
}

async function draw() {
  if (over) return;
  const s = await ask('GET', 'state');
  s.busy = ['looking', 'doing', 'undoing'].includes(s.phase);
  const made = s.phase === 'done' ? (await ask('POST', 'password')).password : null;
  if (over) return;
  show(s, made);
  // It is on the screen: the program forgets the password, and ends.
  if (s.phase === 'done') await end();
}

async function end() {
  over = true;
  try { await ask('POST', 'end'); } catch (e) { if (!e.gone) { over = false; throw e; } }
  sessionStorage.removeItem(KEPT);
  $('buttons').replaceChildren(el('p', { class: 'muted', text: 'nadb setup has ended. This window can be closed.' }));
}

(async () => {
  try {
    if (!key) {
      key = (await ask('POST', 'open')).key;
      sessionStorage.setItem(KEPT, key);
    }
  } catch (e) {
    fail(e.message);
    return;
  }
  while (!over) {
    try {
      await draw();
      if (!$('error').hidden && $('error').dataset.gone) { fail(''); delete $('error').dataset.gone; }
    } catch (e) {
      fail(e.message);
      if (e.gone) $('error').dataset.gone = 'yes';
    }
    await new Promise((r) => setTimeout(r, $('ask').hidden ? 400 : 3000));
  }
})();
