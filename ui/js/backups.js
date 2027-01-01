// The node serving this tab owns the destination. A filename is never a
// link or an argument to a request.
import { bytes, el, getJson } from './util.js';
import { approve, tokenFor } from './login.js';

export function mountBackups(root) {
  const url = location.origin + '/api/backup';
  const refresh = el('button', { type: 'button', class: 'quiet', text: 'Refresh' });
  const make = el('button', { type: 'button', text: 'Make a backup', hidden: true });
  const state = el('p', { attrs: { role: 'status' } });
  const result = el('p', { class: 'error', attrs: { role: 'alert' }, hidden: true });
  const files = el('div');
  const title = el('h2', { text: 'Backups on this node' });
  root.append(el('section', { class: 'panel backups' },
    el('div', { class: 'panel-head' }, title, refresh, make),
    el('p', { text: 'A backup saves all databases and accounts in the folder set on this machine. The file stays there.' }),
    state, result, files));
  let timer, shown = false, busy = false, node;

  function render(rows) {
    if (!rows.length) {
      files.replaceChildren(el('p', { text: 'No backup files in this folder yet.' }));
      return;
    }
    const headings = ['File', 'Saved (local time)', 'Size', 'Verified'];
    const cell = (text, i) => el('td', { dataset: { label: headings[i] }, text });
    files.replaceChildren(el('table', { class: 'stack' },
      el('thead', {}, el('tr', {}, headings.map(text => el('th', { text, scope: 'col' })))),
      el('tbody', {}, rows.sort((a, b) => b.time - a.time).map(f => el('tr', {},
        cell(f.name, 0), cell(f.time == null ? 'Not known' : new Date(f.time * 1000).toLocaleString(), 1),
        cell(bytes(f.size), 2), cell(f.verified ? 'Yes' : 'No', 3))))),
    el('p', { class: 'muted small', text: 'Yes means this node checked the whole file since it last started. For other files, run nadb backup verify on the machine before using them.' }));
  }

  async function load() {
    if (!shown || busy) return;
    clearTimeout(timer);
    make.disabled = refresh.disabled = busy = true;
    if (location.protocol !== 'https:' || !tokenFor(url)) {
      state.textContent = 'Open a node over HTTPS and log in to see backups.';
      files.replaceChildren();
      make.hidden = true;
      refresh.disabled = busy = false;
      return;
    }
    const r = await getJson(url, 12000);
    refresh.disabled = busy = false;
    if (!r.ok || !Array.isArray(r.files)) {
      state.textContent = r.error || 'This node cannot show backups yet.';
      make.hidden = true;
      files.replaceChildren();
      // A change of Peacekeeper or a restart of this node passes: look again.
      if (shown && (!r.code || r.code === 'unavailable')) timer = setTimeout(load, 3000);
      return;
    }
    node = r.node;
    title.textContent = 'Backups on node ' + node;
    make.hidden = false;
    make.disabled = r.busy || !!r.hindrance;
    state.textContent = r.busy ? (r.owner == null ? 'Checking for an interrupted backup…' :
      'Node ' + r.owner + ' has held the job since ' + new Date(r.since * 1000).toLocaleString() +
      '. If the node stopped, restart it. If it cannot return, have root confirm the machine is stopped before clearing job ' + r.id + '.') : r.message;
    if (!r.busy && r.hindrance) state.textContent = (r.message ? r.message + ' ' : '') + r.hindrance;
    render(r.files);
    if (shown && r.busy) timer = setTimeout(load, 2000);
  }
  make.onclick = async () => {
    if (busy || make.disabled || make.hidden) return;
    result.hidden = true;
    make.disabled = refresh.disabled = busy = true;
    const r = await approve(url, 'backup', 'Save every database and account on node ' + node + '. The backup contains password hashes and is not encrypted.');
    if (!r.ok && !r.cancelled) {
      result.textContent = r.error || 'Check the folder before trying again.';
      result.hidden = false;
    }
    busy = false;
    await load();
  };
  refresh.onclick = load;
  return {
    show() { shown = true; load(); },
    hide() { shown = false; clearTimeout(timer); },
  };
}
