// The page of `nadb check --page`: take files, show how far it is, show the
// report. The node of the check is started by the program that serves this.
import { el, num, bytes, duration } from './util.js';

const $ = (id) => document.getElementById(id);
const SOURCE = /\.([cm]?[jt]s|[jt]sx|py|php|rb|java|go|cs)$/i;
// As in crates/nadb/src/check_source.rs: other people's code, built files.
const OTHERS = new Set(['node_modules', 'bower_components', 'vendor', 'dist', 'build', 'target', 'out', 'obj', 'coverage', 'venv', 'env', '__pycache__', 'site-packages', 'third_party']);
const TOO_BIG = 4 << 20;

let key = sessionStorage.getItem('nadb.check.key') || '';
/** {name, sql: [{path, file}], source: [...], role, dump, log} */
let items = [];
let upload = null;

function fail(text) {
  $('error').textContent = text;
  $('error').hidden = !text;
  if (text) $('error').scrollIntoView({ block: 'nearest' });
}

function show(id) {
  for (const s of ['give', 'going', 'done']) $(s).hidden = s !== id;
}

async function ask(method, path, body) {
  let r;
  try {
    r = await fetch(path, { method, body, headers: { 'X-Nadb-Check': key }, cache: 'no-store' });
  } catch {
    throw new Error('nadb check --page does not answer. Is it still running?');
  }
  if (!r.ok) {
    const e = await r.json().catch(() => ({}));
    throw new Error(e.error || `HTTP ${r.status}`);
  }
  return r;
}

/** Tell errors, whatever a button does. */
const told = (f) => async (...a) => { fail(''); try { await f(...a); } catch (e) { fail(e.message); } };

// What was dropped --------------------------------------------------------

async function walk(entry, path, out) {
  if (entry.isFile) {
    if (/\.sql$/i.test(entry.name) || SOURCE.test(entry.name)) {
      out.push({ path, file: await new Promise((yes, no) => entry.file(yes, no)) });
    }
    return;
  }
  if (entry.name.startsWith('.') || OTHERS.has(entry.name)) return;
  const reader = entry.createReader();
  for (;;) {
    const some = await new Promise((yes, no) => reader.readEntries(yes, no));
    if (!some.length) return;
    for (const e of some) await walk(e, `${path}/${e.name}`, out);
  }
}

function addFolder(name, files) {
  const fine = files.filter((f) => f.path.split('/').slice(1, -1).every((p) => !p.startsWith('.') && !OTHERS.has(p)));
  const sql = fine.filter((f) => /\.sql$/i.test(f.path)), source = fine.filter((f) => SOURCE.test(f.path) && f.file.size <= TOO_BIG);
  if (!sql.length && !source.length) throw new Error(`${name}: there is no .sql file and no source file in it.`);
  items.push({ name, folder: true, sql, source, role: sql.length ? 'sql' : 'source' });
}

async function addFile(file) {
  if (/\.(gz|zip|bz2|xz|zst|7z)$/i.test(file.name)) throw new Error(`${file.name}: unpack it first.`);
  const one = [{ path: file.name, file }];
  if (SOURCE.test(file.name)) { items.push({ name: file.name, sql: [], source: one, role: 'source' }); return; }
  const head = await file.slice(0, 4096).text();
  const log = /started with:|^Time\s+Id\s+Command|^# Time: |\t\s*\d+ (Query|Connect|Prepare|Execute)\t/m.test(head) || !/\.sql$/i.test(file.name);
  items.push({ name: file.name, sql: one, source: [], role: log ? 'log' : 'sql', dump: /(MySQL|MariaDB) dump/.test(head) });
}

function settle() {
  const names = new Set();
  items = items.filter((i) => !names.has(i.name) && names.add(i.name));
  // Dumps make the tables that migrations change.
  items.sort((a, b) => (b.dump ? 1 : 0) - (a.dump ? 1 : 0));
  draw();
}

function draw() {
  const size = (l) => l.reduce((n, f) => n + f.file.size, 0);
  const files = (n, what) => `${num(n)} ${what}${n === 1 ? '' : 's'}`;
  $('items').replaceChildren(...items.map((it, at) => {
    const can = it.folder
      ? [it.sql.length && ['sql', `Migrations (${files(it.sql.length, '.sql file')})`], it.source.length && ['source', `Source (${files(it.source.length, 'file')})`], it.sql.length && it.source.length && ['both', 'Both']]
      : it.source.length ? [['source', 'Source']] : [['sql', 'Dump or migration'], ['log', 'Query log']];
    const about = it.folder ? `folder, ${bytes(size(it.sql) + size(it.source))}` : bytes(size([...it.sql, ...it.source]));
    const before = items.slice(0, at).findLastIndex((x) => x.role === 'sql' || x.role === 'both');
    return el('li', {},
      el('span', { class: 'item-name' }, it.name, el('span', { class: 'muted', text: about })),
      el('select', { attrs: { 'aria-label': `What ${it.name} is` }, on: { change: (e) => { it.role = e.target.value; draw(); } } },
        ...can.filter(Boolean).map(([v, t]) => el('option', { value: v, text: t, selected: it.role === v }))),
      (it.role === 'sql' || it.role === 'both') && before >= 0 && el('button', { type: 'button', class: 'quiet', text: 'Run earlier', on: { click: () => { items.splice(at, 1); items.splice(before, 0, it); draw(); } } }),
      el('button', { type: 'button', class: 'quiet', text: 'Remove', attrs: { 'aria-label': `Remove ${it.name}` }, on: { click: () => { items.splice(at, 1); draw(); } } }));
  }));
  const logs = items.filter((i) => i.role === 'log').length, runs = items.filter((i) => i.role === 'sql' || i.role === 'both').length;
  $('order').hidden = runs < 2;
  $('start').disabled = !items.length || logs > 1;
  $('start-said').textContent = logs > 1 ? 'One query log at a time, please.' : items.length && !runs ? 'Without a dump there are no tables: most of it will be not known.' : '';
}

const drop = $('drop');
for (const e of ['dragenter', 'dragover']) document.addEventListener(e, (ev) => { ev.preventDefault(); drop.classList.add('over'); });
document.addEventListener('dragleave', (ev) => { if (!ev.relatedTarget) drop.classList.remove('over'); });
document.addEventListener('drop', told(async (ev) => {
  ev.preventDefault();
  drop.classList.remove('over');
  if ($('give').hidden) return;
  // (The list is gone after the first wait.)
  const entries = [...ev.dataTransfer.items].filter((i) => i.kind === 'file').map((i) => [i.webkitGetAsEntry?.(), i.getAsFile()]);
  $('start-said').textContent = 'Reading the folder';
  try {
    for (const [entry, file] of entries) {
      if (entry?.isDirectory) {
        const files = [], reader = entry.createReader();
        for (;;) {
          const some = await new Promise((yes, no) => reader.readEntries(yes, no));
          if (!some.length) break;
          for (const e of some) await walk(e, `${entry.name}/${e.name}`, files);
        }
        addFolder(entry.name, files);
      } else if (file) await addFile(file);
    }
  } finally { settle(); }
}));
$('pick-files').addEventListener('click', () => $('files').click());
$('pick-folder').addEventListener('click', () => $('folder').click());
$('files').addEventListener('change', told(async (e) => {
  const files = [...e.target.files];
  e.target.value = '';
  try { for (const f of files) await addFile(f); } finally { settle(); }
}));
$('folder').addEventListener('change', told(async (e) => {
  const files = [...e.target.files].map((file) => ({ path: file.webkitRelativePath, file }));
  e.target.value = '';
  if (files.length) try { addFolder(files[0].path.split('/')[0], files); } finally { settle(); }
}));

// The check --------------------------------------------------------------

/** One file, as a stream from the disk: it may be larger than memory. */
function put({ path, file }, sent) {
  return new Promise((yes, no) => {
    const x = upload = new XMLHttpRequest();
    x.open('PUT', `/file?path=${encodeURIComponent(path)}`);
    x.setRequestHeader('X-Nadb-Check', key);
    x.upload.onprogress = (e) => sent(e.loaded);
    x.onload = () => {
      if (x.status === 200) return yes();
      let said = `HTTP ${x.status}`;
      try { said = JSON.parse(x.responseText).error; } catch { /* as it is */ }
      no(new Error(said));
    };
    x.onerror = () => no(new Error(`${path}: it could not be read, or nadb check --page has ended. Is there room for a copy on the disk?`));
    x.onabort = () => no(new Error('Stopped.'));
    x.send(file);
  });
}

function going(title, part, file, said, must = '') {
  $('going-title').textContent = title;
  $('bar').style.width = `${Math.min(100, Math.max(0, part * 100))}%`;
  $('going-file').textContent = file;
  $('going-said').textContent = said;
  $('going-must').textContent = must;
}

$('start').addEventListener('click', told(async () => {
  const run = (i) => i.role === 'sql' || i.role === 'both', src = (i) => i.role === 'source' || i.role === 'both';
  const files = new Map();
  for (const i of items) for (const f of [...(run(i) || i.role === 'log' ? i.sql : []), ...(src(i) ? i.source : [])]) files.set(f.path, f);
  const all = [...files.values()], total = all.reduce((n, f) => n + f.file.size, 0);
  await ask('POST', '/new');
  show('going');
  try {
    let before = 0;
    for (const f of all) {
      const sent = (n) => going('Copying to the check’s own folder', total ? (before + n) / total : 0, f.path, `${bytes(before + n)} of ${bytes(total)}`);
      sent(0);
      await put(f, sent);
      before += f.file.size;
    }
    upload = null;
    await ask('POST', '/start', JSON.stringify({ sql: items.filter(run).map((i) => i.name), log: items.find((i) => i.role === 'log')?.name || '', source: items.some(src), db: $('db').value }));
  } catch (e) {
    upload = null;
    show('give');
    throw e;
  }
  await watch();
}));

$('stop').addEventListener('click', told(async () => { if (upload) upload.abort(); else await ask('POST', '/stop'); }));

async function watch() {
  for (;;) {
    const s = await (await ask('GET', '/state')).json();
    if (s.state === 'running') {
      show('going');
      const p = s.progress;
      going('Checking', p && p.at[1] ? p.at[0] / p.at[1] : 0,
        p ? `${p.file}${p.files[1] > 1 ? ` (${num(p.files[0])} of ${num(p.files[1])} files)` : ''}` : 'Starting a nadb for the check',
        `${p ? `${num(p.statements)} statements, ${num(p.rows)} rows, ` : ''}${duration(s.ms)}`,
        p?.must_change ? `${num(p.must_change)} must change so far` : '');
    } else if (s.state === 'done') {
      const html = await (await ask('GET', '/report')).text();
      // (Made by the program, which escapes every value; and the policy of
      // this page runs no script but its own.)
      $('report').innerHTML = html;
      show('done');
      window.nadbReport($('report'));
      window.scrollTo(0, 0);
      return;
    } else {
      show('give');
      if (s.error) fail(s.error);
      return;
    }
    await new Promise((r) => setTimeout(r, 400));
  }
}

async function save(path, name) {
  const url = URL.createObjectURL(await (await ask('GET', path)).blob());
  const a = el('a', { href: url, download: name });
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 60000);
}
$('save-html').addEventListener('click', told(() => save('/report.html', 'nadb-check.html')));
$('save-json').addEventListener('click', told(() => save('/report.json', 'nadb-check.json')));
$('again').addEventListener('click', told(async () => { await ask('POST', '/new'); items = []; draw(); $('report').replaceChildren(); show('give'); }));

told(async () => {
  const ticket = location.hash.slice(1);
  if (/^[0-9a-f]{64}$/.test(ticket)) {
    history.replaceState(null, '', '/');
    key = (await (await ask('POST', '/open', ticket)).json()).key;
    sessionStorage.setItem('nadb.check.key', key);
  }
  await watch();
})();
