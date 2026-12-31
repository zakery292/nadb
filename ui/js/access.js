// Access: who the login is and what it may do; accounts, roles, row policies
// and what makes a token good, as far as it may see them; and how each node
// keeps others out. All from /api/access of one node. Changes are statements
// that are shown first and run as the account itself (statement.js).
import { setupFactor } from './login.js';
import { accessElement as el, getJson, visible } from './util.js';
import { OF_COLUMNS, RIGHTS, account, ask, grantSql, ident, note, rights, same, tableSql, who, words } from './statement.js';

const TIMEOUT = 10000;
const PAGES = [['me', 'You'], ['accounts', 'Accounts'], ['roles', 'Roles'], ['rows', 'Row policies'], ['nodes', 'Nodes']];
const COMMANDS = [['ALL', 'read, add, change and delete'], ['SELECT', 'read'], ['INSERT', 'add'], ['UPDATE', 'change'], ['DELETE', 'delete']];

export function mountAccess(root, cluster) {
  const st = { shown: false, page: 'me', data: null, error: null, busy: false, base: null, open: new Set(), filter: '', tables: [] };
  const nav = el('nav', { class: 'subtabs', attrs: { 'aria-label': 'Access' } });
  const warning = el('p', { class: 'notice', attrs: { role: 'status' }, hidden: true });
  const news = el('p', { class: 'news', attrs: { role: 'status' }, hidden: true });
  const body = el('div', {});
  root.append(nav, warning, news, body);

  const me = () => st.data && st.data.me;
  const canChange = () => !!me()?.factor && st.base?.startsWith('https://');
  const admin = () => !!(canChange() && (me().admin || me().all));
  const mayGive = () => !!(canChange() && (admin() || me().may_grant));
  const isMe = (w) => !!me() && same(w, me());

  /** The node to ask: always the same one, so that a change is seen after it was made. */
  function node() {
    const up = cluster.nodes.filter((n) => n.up);
    // (The Peacekeeper first: changes are made there, and it alone shows the present.)
    return cluster.peacekeeper() || up.find((n) => n.base === st.base) || up[0] || null;
  }

  async function load() {
    const n = node();
    if (st.busy || !n) return;
    st.busy = true; st.base = n.base;
    const [r, t] = await Promise.all([getJson(`${n.base}/api/access`, TIMEOUT), getJson(n.status && n.status.kind === 'data' ? cluster.readUrl(n, '/api/tables') : `${n.base}/api/tables`, TIMEOUT)]);
    st.busy = false; st.at = Date.now();
    if (r.ok) { st.data = r; st.error = null; } else st.error = `${n.label} does not show this: ${r.error}.`;
    if (t.ok) st.tables = t.tables.map((x) => x.name);
    render();
  }

  /** Ask for a statement; then show what it changed. */
  async function change(what) {
    news.hidden = true;
    const outcome = await ask({ base: st.base, ...what });
    if (!outcome) return;
    const besides = note();
    const message = outcome.complete ? visible('Done: ' + what.title + '.') : outcome.message;
    news.textContent = message + (besides ? ' But ' + visible(besides) + '.' : '');
    news.hidden = false;
    await load();
  }

  const button = (text, on, cls) => el('button', { type: 'button', class: cls || 'quiet', text, on: { click: on } });
  const panel = (title, buttons, ...inside) => el('section', { class: 'panel' }, el('div', { class: 'panel-head' }, el('h2', { text: title }), buttons), inside);
  const mark = (text, cls) => el('span', { class: `state ${cls || ''}`, text });

  // Fields -----------------------------------------------------------------

  const databases = () => [...new Set(st.tables.map((t) => t.split('.')[0]))].filter((d) => d !== 'nadb_system').sort();
  const PASSWORD = { name: 'password', label: 'Password', type: 'password', autocomplete: 'new-password' };
  const others = (role) => (st.data.accounts || []).filter((a) => a.role === role);
  const find = (w) => (st.data.accounts || []).find((a) => same(a, w));

  /** Every role that counts for `w` by way of others: [role, by way of]. */
  function byRoles(w) {
    const out = [], next = (find(w) ? find(w).roles : []).map((r) => [r, null]);
    while (next.length) {
      const [r, by] = next.shift();
      if (out.some(([x]) => same(x, r))) continue;
      out.push([r, by]);
      const a = find(r);
      if (a) next.push(...a.roles.map((x) => [x, r]));
    }
    return out;
  }

  // The statements ---------------------------------------------------------

  function newAccount() {
    change({
      title: 'New account', button: 'Create the account',
      text: 'It may do nothing until you give it rights or a role.',
      fields: [
        { name: 'user', label: 'Name', required: true },
        { name: 'host', label: 'May connect from', value: '%', help: '% is any address. Also an address, 192.0.2.%, a network such as 192.0.2.0/24, or localhost. Names of other machines are not looked up.' },
        PASSWORD,
      ],
      sql: (v) => (v.user ? `CREATE USER ${account({ user: v.user, host: v.host || '%' })} IDENTIFIED BY ?` : null),
    });
  }

  function newRole() {
    change({
      title: 'New role', button: 'Create the role', text: 'A role is a set of rights under a name. Nobody logs in as a role: accounts are given it.',
      fields: [{ name: 'user', label: 'Name', required: true }],
      sql: (v) => (v.user ? `CREATE ROLE ${account({ user: v.user, host: '%' })}` : null),
    });
  }

  function password(w) {
    change({
      title: `New password for ${who(w)}`, button: 'Set the password',
      text: isMe(w) ? 'This ends your logins on the console, on every node: log in again with the new one.' : 'This ends its logins on the console. Connections that are open on the MySQL port stay.',
      fields: [PASSWORD],
      sql: () => `ALTER USER ${isMe(w) ? 'CURRENT_USER()' : account(w)} IDENTIFIED BY ?`,
      mine: isMe(w) ? 'Your password was changed. Log in with the new one.' : null,
    });
  }

  function lock(a) {
    const on = !a.locked;
    change({
      title: `${on ? 'Lock' : 'Unlock'} ${who(a)}`, button: on ? 'Lock the account' : 'Unlock the account',
      text: on ? 'Nobody can log in as a locked account. Its rights stay as they are, and connections that are open on the MySQL port go on until they end.' : 'It can log in again with its password.',
      lost: on ? [...(isMe(a) ? ['This is the account you are logged in with: your login ends, and somebody else has to unlock it.'] : []), 'Its logins, and those of every service that uses it.'] : null,
      sql: () => `ALTER USER ${account(a)} ACCOUNT ${on ? 'LOCK' : 'UNLOCK'}`,
      mine: on && isMe(a) ? 'Your account was locked.' : null,
    });
  }

  /** What goes with an account or a role. */
  function goesWith(a) {
    const out = [];
    if (isMe(a)) out.push('This is the account you are logged in with: your login ends.');
    for (const g of rights(a.grants)) out.push(`${g.place}: ${words(g.privs)}`);
    if (a.roles.length) out.push(`Its ${a.roles.length === 1 ? 'role' : 'roles'}: ${a.roles.map(who).join(', ')}.`);
    const had = st.data.accounts.filter((x) => x.roles.some((r) => same(r, a)));
    if (had.length) out.push(`${had.length === 1 ? 'This loses' : 'These lose'} what the role gives: ${had.map(who).join(', ')}.`);
    for (const t of st.data.security || []) {
      for (const p of t.policies.filter((x) => x.to.some((w) => same(w, a)))) {
        out.push(p.to.length === 1 ? `Policy ${p.name} on ${t.table}, which is for nobody else, is dropped too.` : `Policy ${p.name} on ${t.table} no longer names it.`);
      }
    }
    if (!a.role) out.push('Its password. An account made later under this name is another one and gets nothing of this.');
    return out;
  }

  function drop(a) {
    change({
      title: `Drop ${a.role ? 'the role' : 'the account'} ${who(a)}`, button: a.role ? 'Drop the role' : 'Drop the account',
      text: a.role ? null : 'Connections that are open under it are refused every statement from then on.',
      lost: goesWith(a), sql: () => `DROP ${a.role ? 'ROLE' : 'USER'} ${account(a)}`,
      mine: isMe(a) ? 'Your account was dropped.' : null,
    });
  }

  /** `to`: who gets it; null: asked for. */
  function give(to) {
    const all = me().all ? RIGHTS.map(([p]) => p) : null;
    change({
      title: to ? `Give ${who(to)} a right` : 'Give an account a right', button: 'Give the right',
      fields: [
        ...(to ? [] : [{ name: 'user', label: 'To the account', required: true }, { name: 'host', label: 'With the host', value: '%' }]),
        { name: 'level', label: 'On', type: 'select', value: 'table', options: [['table', 'one table'], ['cols', 'some columns of a table'], ['db', 'a whole database'], ['all', 'everything']] },
        { name: 'db', label: 'Database', suggest: true },
        { name: 'tbl', label: 'Table', suggest: true },
        { name: 'cols', label: 'Columns', help: 'Names with commas between.' },
        { name: 'privs', label: 'It may', type: 'checks', options: RIGHTS.map(([p, t]) => [p, t, p === 'SELECT']) },
      ],
      update(f) {
        const l = f.level.get();
        f.db.show(l !== 'all'); f.tbl.show(l === 'table' || l === 'cols'); f.cols.show(l === 'cols');
        f.db.suggest(databases());
        f.tbl.suggest(st.tables.filter((t) => t.startsWith(`${f.db.get()}.`)).map((t) => t.slice(f.db.get().length + 1)));
        const fit = { all: RIGHTS.map(([p]) => p), db: RIGHTS.map(([p]) => p).filter((p) => p !== 'CREATE USER'), table: RIGHTS.map(([p]) => p).filter((p) => p !== 'CREATE USER' && p !== 'CREATE TEMPORARY TABLES'), cols: OF_COLUMNS }[l];
        f.privs.only(all ? fit.filter((p) => all.includes(p)) : fit);
      },
      sql(v) {
        const cols = v.level === 'cols' ? v.cols.split(',').map((c) => c.trim()).filter(Boolean) : null;
        const g = { db: v.level === 'all' ? '*' : v.db, tbl: v.level === 'all' || v.level === 'db' ? '*' : v.tbl, cols };
        const w = to || (v.user ? { user: v.user, host: v.host || '%' } : null);
        return g.db && g.tbl && (!cols || cols.length) ? grantSql(true, v.privs, g, w) : null;
      },
    });
  }

  function take(from, g) {
    change({
      title: `Take rights from ${who(from)}`, button: 'Take away', text: `${g.place}.${byRoles(from).length ? ' What it has through its roles stays.' : ''}`,
      lost: isMe(from) ? ['This is the account you are logged in with: you may not be able to give yourself the right again.'] : null,
      fields: [{ name: 'privs', label: 'It may no longer', type: 'checks', options: RIGHTS.filter(([p]) => g.privs.includes(p)).map(([p, t]) => [p, t, true]) }],
      sql: (v) => grantSql(false, v.privs, g, from),
    });
  }

  function giveRole(a) {
    const free = others(true).filter((r) => !same(r, a) && !a.roles.some((x) => same(x, r)));
    if (!free.length) {
      news.textContent = 'There is no other role to give. Make one on the Roles page first.'; news.hidden = false;
      return;
    }
    change({
      title: `Give ${who(a)} a role`, button: 'Give the role',
      fields: [
        { name: 'role', label: 'Role', type: 'select', options: free.map((r, i) => [String(i), who(r)]) },
        ...(a.role ? [] : [{ name: 'login', label: 'Active from its next login on', type: 'check', value: true, help: 'Otherwise it counts only after SET ROLE in a connection.' }]),
        { name: 'on', label: 'It may give this role to others', type: 'check' },
      ],
      sql(v) {
        const r = free[Number(v.role)];
        return [`GRANT ${account(r)} TO ${account(a)}${v.on ? ' WITH ADMIN OPTION' : ''}`, v.login ? `SET DEFAULT ROLE ${[...a.defaults, r].map(account).join(', ')} TO ${account(a)}` : null];
      },
    });
  }

  function takeRole(a, r) {
    const role = find(r);
    change({
      title: `Take the role ${who(r)} from ${who(a)}`, button: 'Take the role away',
      lost: role && role.grants.length ? rights(role.grants).map((g) => `${g.place}: ${words(g.privs)}`) : ['What the role gives.'],
      sql: () => `REVOKE ${account(r)} FROM ${account(a)}`,
    });
  }

  function atLogin(a, r, on) {
    const set = on ? [...a.defaults, r] : a.defaults.filter((x) => !same(x, r));
    change({
      title: `${on ? 'Turn on' : 'Do not turn on'} ${who(r)} when ${who(a)} logs in`, button: 'Set it',
      sql: () => `SET DEFAULT ROLE ${set.length ? set.map(account).join(', ') : 'NONE'} TO ${account(a)}`,
    });
  }

  /** Accounts that read `table` and are held to its policies if they are on. */
  function readers(table) {
    const [db, ...rest] = table.split('.'), tbl = rest.join('.');
    const reads = (a) => a.grants.some((g) => g.privs.includes('SELECT') && (g.db === '*' || g.db === db) && (g.tbl === '*' || g.tbl === tbl));
    const admins = (a) => a.bypass || a.grants.some((g) => g.db === '*' && g.privs.includes('CREATE USER'));
    return others(false).filter((a) => { const all = [a, ...byRoles(a).map(([r]) => find(r)).filter(Boolean)]; return all.some(reads) && !all.some(admins); });
  }

  function security(t, on) {
    const l = on || !st.data.accounts ? [] : readers(t.table);
    change({
      title: `Turn row security ${on ? 'on' : 'off'} for ${t.table}`, button: on ? 'Turn it on' : 'Turn it off',
      text: on ? `From then on an account sees and changes only the rows that a policy lets it.${t.policies.length ? '' : ' There is no policy yet: until there is one, everybody but administrators sees no rows at all.'}` : null,
      lost: on ? null : [
        `Every account with SELECT on ${t.table} sees all of its rows, whoever they belong to${l.length ? `: ${l.map(who).join(', ')}` : ''}.`,
        ...(t.policies.length ? [`${t.policies.length === 1 ? 'Policy' : 'Policies'} ${t.policies.map((p) => p.name).join(', ')} no longer ${t.policies.length === 1 ? 'counts' : 'count'}. (Kept, and in force again once row security is on.)`] : []),
      ],
      sql: () => `ALTER TABLE ${tableSql(t.table)} ${on ? 'ENABLE' : 'DISABLE'} ROW SECURITY`,
    });
  }

  function force(t) {
    change({
      title: `${t.forced ? 'Let administrators see all rows of' : 'Hold administrators to the policies of'} ${t.table}`, button: 'Set it',
      sql: () => `ALTER TABLE ${tableSql(t.table)} ${t.forced ? 'NO ' : ''}FORCE ROW SECURITY`,
    });
  }

  function securityOn() {
    change({
      title: 'Turn row security on for a table', button: 'Turn it on',
      text: 'From then on an account sees and changes only the rows that a policy lets it. Until there is a policy everybody but administrators sees no rows at all.',
      fields: [{ name: 'table', label: 'Table', type: 'select', options: st.tables.filter((t) => !t.startsWith('nadb_system.') && !(st.data.security || []).some((s) => s.enabled && s.table === t)).map((t) => [t, t]) }],
      sql: (v) => (v.table ? `ALTER TABLE ${tableSql(v.table)} ENABLE ROW SECURITY` : null),
    });
  }

  function newPolicy(t) {
    const names = st.data.accounts || [];
    change({
      title: `New policy on ${t.table}`, button: 'Create the policy',
      fields: [
        { name: 'name', label: 'Name', required: true },
        { name: 'cmd', label: 'For', type: 'select', options: COMMANDS.map(([c, x]) => [c, `${x} rows`]) },
        { name: 'to', label: 'Of', type: 'select', options: [['', 'everybody'], ...names.map((a, i) => [String(i), `${a.role ? 'role ' : ''}${who(a)}`])] },
        { name: 'using', label: 'Rows it can see or change', type: 'area', placeholder: "owner_id = session('user_id')", help: "A condition on the columns of the table. session('...') is a value of the app's token, current_user() the account." },
        { name: 'check', label: 'Rows it may write', type: 'area', help: 'Left out, it is the same condition.' },
        { name: 'only', label: 'Must hold besides every other policy', type: 'check', help: 'Otherwise one policy that lets a row through is enough.' },
      ],
      update(f) { const c = f.cmd.get(); f.using.show(c !== 'INSERT'); f.check.show(c !== 'SELECT' && c !== 'DELETE'); },
      sql(v) {
        const using = v.cmd === 'INSERT' ? '' : v.using, check = v.cmd === 'SELECT' || v.cmd === 'DELETE' ? '' : v.check;
        if (!v.name || !(using || (v.cmd === 'INSERT' && check))) return null;
        return `CREATE POLICY ${ident(v.name)} ON ${tableSql(t.table)}${v.only ? ' AS RESTRICTIVE' : ''}${v.cmd === 'ALL' ? '' : ` FOR ${v.cmd}`}${v.to === '' ? '' : ` TO ${account(names[Number(v.to)])}`}${using ? ` USING (${using})` : ''}${check ? ` WITH CHECK (${check})` : ''}`;
      },
    });
  }

  function dropPolicy(t, p) {
    const left = t.policies.filter((x) => x !== p && !x.restrictive);
    change({
      title: `Drop policy ${p.name} on ${t.table}`, button: 'Drop the policy',
      lost: [
        `What it says: ${says(p)}`,
        p.restrictive ? 'It holds besides the others: without it more rows are seen, or changed.' : left.length ? 'Who saw rows only through it sees them no more.' : `It is the last one that lets rows through: everybody who is held to policies sees no rows of ${t.table} then.`,
      ],
      sql: () => `DROP POLICY ${ident(p.name)} ON ${tableSql(t.table)}`,
    });
  }

  const says = (p) => {
    const does = COMMANDS.find(([c]) => c === p.cmd)[1], rows = p.using == null ? '' : ` rows where ${p.using}`;
    const write = p.check == null ? '' : `${rows ? ', and write only' : ' only'} rows where ${p.check}`;
    return `${p.to.length ? p.to.map(who).join(', ') : 'everybody'} ${p.restrictive ? 'may only' : 'may'} ${does}${rows}${write}.`;
  };

  // The pages --------------------------------------------------------------

  /** Rights as a list; `of`: whose, if they can be taken away. */
  function rightsList(grants, of) {
    const l = rights(grants);
    if (!l.length) return el('p', { class: 'muted', text: 'No rights of its own.' });
    return el('ul', { class: 'rights' }, l.map((g) => el('li', {},
      el('div', {}, el('strong', { text: g.place }), ' ', el('span', { text: words(g.privs) }), el('code', { class: 'muted small block', text: g.privs.length === RIGHTS.length ? 'ALL PRIVILEGES, GRANT OPTION' : g.privs.join(', ') })),
      of && mayGive() ? button('Take away…', () => take(of, g)) : null)));
  }

  function mePage() {
    const m = me();
    if (!m) {
      return [panel('Nobody has to log in', null, el('p', { text: st.data.nodes.some((n) => n.keys === 0) ? 'This cluster runs without a cluster key, so the console cannot tell who you are: whoever reaches this page sees everything. It changes nothing here: use a MySQL client, or give every node a key.' : 'This cluster has no accounts yet: whoever reaches the MySQL port can change everything. Create the first account there, with CREATE USER. It gets every right, and from then on everybody has to log in.' }))];
    }
    const here = cluster.nodes.some(n => n.base === location.origin && n.up && !n.status.open);
    const setup = typeof m.factor === 'boolean' && here && location.protocol === 'https:';
    const by = [
      m.factor ? 'Authenticator codes are on for the console. MySQL still uses your password alone.' :
        (m.factor === false && !setup ? 'Open the console on a node over HTTPS to set up authenticator codes.' : null),
      m.all || m.admin ? 'You administer accounts, roles and row policies.' : m.may_grant ? 'You can give rights you have to others, but not make accounts.' : 'You cannot change what others may do.',
      m.sees_accounts ? null : 'You cannot see other accounts.',
      m.bypass ? 'Row policies do not hold for you: you see all rows.' : null,
      m.needs_token ? 'Tables with row policies want a token with each statement, which the console cannot send: they show nothing here.' : null,
    ].filter(Boolean);
    return [
      panel(`You are ${who(m)}`, [setup ? button(m.factor ? 'Change authenticator…' : 'Set up authenticator…', () => setupFactor(m.factor)) : null, canChange() ? button('Change my password…', () => password(m)) : null, canChange() && m.may_grant && !m.sees_accounts ? button('Give an account a right…', () => give(null)) : null],
        el('p', { text: `${m.host === '%' ? 'You may connect from any address' : `You may connect from ${m.host}`}. ${m.roles.length ? `Active ${m.roles.length === 1 ? 'role' : 'roles'}: ${m.roles.map(who).join(', ')}.` : 'You have no active role.'}` }),
        el('ul', { class: 'plain' }, by.map((t) => el('li', { text: t })))),
      panel('What you may do', null,
        el('p', { class: 'muted small', text: 'Your own rights and those of your active roles together. The console shows what they let you read, nothing else.' }),
        m.all ? el('p', { text: 'Everything: no rights were given out yet on this cluster.' }) : m.grants.length ? rightsList(m.grants) : el('p', { text: 'Nothing yet: no right was given to you. You can log in and see how the cluster runs, but no tables. Ask somebody who administers the accounts.' }),
        m.held.length ? el('div', {}, el('h3', { text: 'Tables that show you only some rows' }), el('p', { class: 'muted small', text: 'Row policies decide which. A table can look empty to you and not be.' }), el('ul', { class: 'plain' }, m.held.map((t) => el('li', { text: t })))) : null),
    ];
  }

  function denied(what, right, more) {
    return el('div', { class: 'denied' }, el('p', {}, el('strong', { text: `You may not see ${what}.` })), el('p', { text: `It takes ${right}, which ${me() ? who(me()) : 'you'} does not have. Somebody who administers the accounts can give it.${more ? ` ${more}` : ''}` }), el('p', {}, el('a', { href: '#/access/me', text: 'What you may do' })));
  }

  function when(a) {
    const t = a.changed || a.created;
    return t ? el('span', { title: `Made ${a.created || 'before this was noted'}`, text: t.replace(/\.\d+$/, '') }) : el('span', { class: 'muted', text: 'not known' });
  }

  function details(a) {
    const through = byRoles(a);
    return el('div', { class: 'details' },
      el('h3', { text: 'What it may do' }), rightsList(a.grants, a),
      through.map(([r, by]) => { const x = find(r); return el('div', { class: 'through' }, el('h4', { text: `Through the role ${who(r)}${by ? `, which ${who(by)} has` : a.role || a.defaults.some((d) => same(d, r)) || by ? '' : ', when it is active'}` }), x ? rightsList(x.grants) : null); }),
      a.roles.length ? [el('h3', { text: 'Roles' }), el('ul', { class: 'rights' }, a.roles.map((r) => {
        const on = a.defaults.some((d) => same(d, r));
        return el('li', {}, el('div', {}, el('strong', { text: who(r) }), a.role ? null : on ? ' active from each login on.' : ' not active at login: it counts only after SET ROLE.', r.admin ? ' It may give this role to others.' : ''),
          admin() ? [a.role ? null : button(on ? 'Not at login…' : 'At login…', () => atLogin(a, r, !on)), button('Take away…', () => takeRole(a, r))] : null);
      }))] : null,
      a.role ? el('p', { class: 'muted', text: (() => { const h = st.data.accounts.filter((x) => x.roles.some((r) => same(r, a))); return a.mandatory ? 'Every account has this role (mandatory_roles).' : h.length ? `Given to ${h.map(who).join(', ')}.` : 'Given to nobody yet.'; })() }) : null,
      a.bypass ? el('p', { text: 'Row policies do not hold for it: it sees all rows.' }) : null,
      a.needs_token ? el('p', { text: 'It must send a token to read a table with row policies.' }) : null,
      a.unreachable ? el('p', { class: 'lagging', text: `Nobody can log in as this account: no address fits ${a.host} (names of machines are not looked up).` }) : null,
      el('div', { class: 'buttons left' },
        mayGive() ? button('Give a right…', () => give(a)) : null,
        admin() ? [button('Give a role…', () => giveRole(a)), a.role ? null : button('New password…', () => password(a)), a.role ? null : button(a.locked ? 'Unlock…' : 'Lock…', () => lock(a)), button('Drop…', () => drop(a), 'danger quiet')] : null));
  }

  function accountsPage(role) {
    const what = role ? 'Roles' : 'Accounts';
    if (!st.data.accounts) return [panel(what, null, denied(role ? 'the roles of this cluster' : 'other accounts', 'SELECT on the database nadb_system', 'That shows the password hashes too, so it is for administrators only.'))];
    const l = others(role).filter((a) => who(a).toLowerCase().includes(st.filter));
    const total = others(role).length;
    const filter = el('input', { type: 'search', value: st.filter, placeholder: `Filter ${what.toLowerCase()}`, attrs: { 'aria-label': `Filter ${what.toLowerCase()}`, autocomplete: 'off' }, on: { input: () => { st.filter = filter.value.trim().toLowerCase(); const at = filter.selectionStart; render(); const f = body.querySelector('input[type=search]'); f.focus(); f.setSelectionRange(at, at); } } });
    const head = [total > 8 || st.filter ? filter : null, admin() ? button(role ? 'New role…' : 'New account…', role ? newRole : newAccount, 'primary') : null];
    if (!total) return [panel(what, head, el('p', { class: 'muted', text: role ? 'No roles yet. A role is a set of rights under a name, to give to several accounts at once.' : 'No accounts yet.' }))];
    const rows = l.flatMap((a, i) => {
      const key = account(a), open = st.open.has(key), id = `a-${i}`;
      const toggle = el('button', { type: 'button', class: 'link', text: a.user, attrs: { 'aria-expanded': String(open), 'aria-controls': open ? id : null, 'data-key': key }, on: { click: () => { if (open) st.open.delete(key); else st.open.add(key); render(); const b = [...body.querySelectorAll('[data-key]')].find((x) => x.dataset.key === key); if (b) b.focus(); } } });
      const every = rights([...a.grants, ...byRoles(a).flatMap(([r]) => (find(r) || { grants: [] }).grants)]);
      const cell = (label, ...c) => el('td', { dataset: { label } }, c);
      return [el('tr', { class: open ? 'is-open' : '' },
        el('th', { attrs: { scope: 'row' } }, toggle, isMe(a) ? el('span', { class: 'muted small', text: ' you' }) : null),
        ...(role ? [] : [cell('Host', a.host), cell('State', a.locked ? mark('locked', 'failed') : a.unreachable ? mark('no address fits', 'stalled') : 'can log in')]),
        cell(role ? 'Contains' : 'Roles', a.roles.length ? a.roles.map(who).join(', ') : el('span', { class: 'muted', text: 'none' })),
        cell('Rights on', every.length ? [...new Set(every.map((g) => (g.db === '*' ? 'everything' : g.tbl === '*' ? g.db : `${g.db}.${g.tbl}`)))].slice(0, 3).join(', ') + (every.length > 3 ? ' …' : '') : el('span', { class: 'muted', text: 'nothing' })),
        cell('Last change', when(a))),
      open ? el('tr', { class: 'detail-row' }, el('td', { id, attrs: { colspan: role ? 4 : 6 } }, details(a))) : null];
    });
    return [panel(what, head,
      el('p', { class: 'muted small', text: `${total} ${total === 1 ? what.slice(0, -1).toLowerCase() : what.toLowerCase()}. Choose one to see what it may do${admin() ? ' and to change it' : ''}. Times are of the server's clock, in UTC.` }),
      l.length ? el('table', { class: 'stack accounts' }, el('thead', {}, el('tr', {}, (role ? ['Role', 'Contains', 'Rights on', 'Last change'] : ['Account', 'Host', 'State', 'Roles', 'Rights on', 'Last change']).map((t) => el('th', { text: t, attrs: { scope: 'col' } })))), el('tbody', {}, rows)) : el('p', { class: 'muted', text: 'None matches the filter.' }))];
  }

  function rowsPage() {
    if (!st.data.security) return [panel('Row policies', null, denied('row policies', 'CREATE USER on everything'), me() && me().held.length ? el('p', { text: `They hold for you on ${me().held.join(', ')}: you see only some of the rows there.` }) : null)];
    const l = st.data.security;
    const tokens = st.data.tokens;
    return [
      panel('Row policies', admin() ? button('Turn on for a table…', securityOn, 'primary') : null,
        el('p', { class: 'muted small', text: 'With row security on, an account sees and changes only the rows a policy lets it, whatever its query says. Administrators see all rows, unless a table holds them to it too.' }),
        l.length ? l.map((t) => el('section', { class: 'policy-table' },
          el('div', { class: 'panel-head' }, el('h3', {}, t.table, ' ', t.enabled ? mark(t.forced ? 'on, also for administrators' : 'on', 'done') : mark('off', 'stalled')),
            admin() ? [button('New policy…', () => newPolicy(t)), t.enabled ? button(t.forced ? 'Not for administrators…' : 'Also for administrators…', () => force(t)) : null, button(t.enabled ? 'Turn off…' : 'Turn on…', () => security(t, !t.enabled), t.enabled ? 'danger quiet' : 'quiet')] : null),
          t.enabled ? null : el('p', { class: 'lagging', text: `Row security is off${t.policies.length ? ': these policies do not count, and' : ':'} everybody who may read the table sees all of its rows.` }),
          t.enabled && !t.policies.some((p) => !p.restrictive) ? el('p', { class: 'lagging', text: 'No policy lets rows through: everybody but administrators sees none.' }) : null,
          t.policies.length ? el('ul', { class: 'rights' }, t.policies.map((p) => el('li', {},
            el('div', {}, el('strong', { text: p.name }), ' ', p.to.length ? says(p) : `E${says(p).slice(1)}`, p.restrictive ? el('span', { class: 'muted', text: ' Must hold besides the others.' }) : null,
              el('code', { class: 'muted small block', text: [p.using == null ? null : `USING (${p.using})`, p.check == null ? null : `WITH CHECK (${p.check})`].filter(Boolean).join(' ') })),
            admin() ? button('Drop…', () => dropPolicy(t, p), 'danger quiet') : null))) : el('p', { class: 'muted', text: 'No policies.' })))
          : el('p', { class: 'muted', text: 'No table has row security. Rights alone decide who reads what.' })),
      panel('Tokens', null,
        el('p', { class: 'muted small', text: 'An application sends the token of its user with a statement, and policies read who that is from it. A token is good if one of these keys signed it. They are changed on the MySQL port (CREATE TOKEN MAPPING).' }),
        tokens.length ? el('table', { class: 'stack' }, el('thead', {}, el('tr', {}, ['Name', 'Key', 'Issuer', 'Audience', 'Role'].map((t) => el('th', { text: t, attrs: { scope: 'col' } })))), el('tbody', {}, tokens.map((t) => el('tr', {},
          el('th', { text: t.name, attrs: { scope: 'row' } }),
          el('td', { dataset: { label: 'Key' } }, el('div', {}, t.public ? `${t.algorithm}, public key` : [`${t.algorithm} `, el('span', { class: 'lagging', text: 'shared secret: whoever has it can make tokens' })])),
          el('td', { dataset: { label: 'Issuer' }, text: t.issuer }), el('td', { dataset: { label: 'Audience' }, text: t.audience }),
          el('td', { dataset: { label: 'Role' }, text: t.roles.length ? t.roles.map(who).join(', ') : t.role_claim ? `from the token's ${t.role_claim}` : 'none' }))))) : el('p', { class: 'muted', text: 'No keys: tokens are refused.' })),
    ];
  }

  const TLS = {
    require: ['good', 'Always', 'Everybody has to use it.'],
    on: ['', 'On', 'Between nodes always. A MySQL client or browser that does not ask for it talks in the clear, with its password (--tls require).'],
    off: ['bad', 'Off', 'Everything is in the clear: data, passwords and logins.'],
  };
  const unsafe = (n) => [n.keys === 0 ? 'without a cluster key: whoever reaches its ports can read and change everything' : null, n.tls === 'off' ? 'without TLS: data, passwords and logins cross the network in the clear' : null].filter(Boolean);

  function nodesPage() {
    return [panel('How the nodes keep others out', null, el('table', { class: 'stack' },
      el('thead', {}, el('tr', {}, ['Node', 'Cluster key', 'TLS'].map((t) => el('th', { text: t, attrs: { scope: 'col' } })))),
      el('tbody', {}, st.data.nodes.map((n) => {
        const [, word, more] = TLS[n.tls] || ['', 'Not known', 'The node does not answer, or runs an older version.'];
        return el('tr', { class: unsafe(n).length ? 'unsafe' : '' },
          el('th', { attrs: { scope: 'row' } }, `Node ${n.node}`, el('span', { class: 'kind', text: n.kind }), el('span', { class: 'addr', text: n.addr })),
          el('td', { dataset: { label: 'Cluster key' } }, el('div', {}, n.keys == null ? 'Not known' : n.keys === 0 ? mark('none', 'failed') : mark('set', 'done'), n.keys > 1 ? el('div', { class: 'small', text: `${n.keys} keys are accepted: a change of keys is under way. Take the old one away when all nodes have the new one.` }) : n.keys === 0 ? el('div', { class: 'small', text: 'Whoever reaches its ports can read and change everything (--key-file).' }) : null)),
          el('td', { dataset: { label: 'TLS' } }, el('div', {}, n.tls === 'off' ? mark('off', 'failed') : n.tls === 'require' ? mark('always', 'done') : n.tls === 'on' ? mark('on', 'done') : word, el('div', { class: 'small', text: more }))));
      }))))];
  }

  function render() {
    nav.replaceChildren(...PAGES.map(([k, t]) => el('a', { href: `#/access/${k}`, text: t, attrs: { 'aria-current': st.page === k ? 'page' : null } })));
    if (!st.shown) return;
    if (!st.data) { body.replaceChildren(el('section', { class: 'panel' }, st.error ? [el('p', { class: 'error', text: st.error }), button('Try again', load)] : el('p', { class: 'muted', text: 'Asking a node who may do what…' }))); return; }
    const bad = st.data.nodes.filter((n) => unsafe(n).length);
    warning.hidden = !bad.length && (!me() || canChange());
    warning.replaceChildren(...bad.map((n) => el('span', { class: 'block' }, el('strong', { text: `Node ${n.node} runs ` }), `${unsafe(n).join(', and ')}.`)));
    if (me() && !canChange()) warning.append('To make changes, open a node over HTTPS and set up an authenticator under You.');
    const page = { me: mePage, accounts: () => accountsPage(false), roles: () => accountsPage(true), rows: rowsPage, nodes: nodesPage }[st.page]();
    body.replaceChildren(...(st.error ? [el('p', { class: 'error', text: `${st.error} What is below was read before.` })] : []), ...page);
  }

  return {
    show(page) {
      const next = PAGES.some(([k]) => k === page) ? page : 'me';
      if (next !== st.page) { st.filter = ''; news.hidden = true; }
      st.page = next; st.shown = true;
      render();
      load();
    },
    hide() { st.shown = false; news.hidden = true; },
    onCluster() { if (st.shown && !st.data && !st.busy && Date.now() - (st.at || 0) > 5000) load(); },
  };
}
