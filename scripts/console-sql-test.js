// Run by console-test.js, with only its own disposable cluster and accounts.
// Uses the policy from compat/rows.js and the self-join from limit-cases-test.js.
'use strict';
const https = require('node:https');
const { randomUUID } = require('node:crypto');
const { setTimeout: sleep } = require('node:timers/promises');

module.exports = async (ports, setup, ok) => {
  function api(port, path, data, token) {
    return new Promise((resolve, reject) => {
      const body = data && JSON.stringify(data);
      const headers = body ? { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(body) } : {};
      if (token) headers.Authorization = 'Bearer ' + token;
      const request = https.request({ hostname: 'localhost', family: 4, port, path, headers,
        method: body ? 'POST' : 'GET', rejectUnauthorized: false, agent: false }, response => {
        let text = '';
        response.setEncoding('utf8');
        response.on('data', part => { text += part; });
        response.on('end', () => {
          try { resolve(JSON.parse(text)); } catch (e) { reject(e); }
        });
      });
      request.on('error', reject);
      request.setTimeout(16000, () => request.destroy(new Error('query did not finish')));
      request.end(body);
    });
  }
  const password = randomUUID();
  setup("CREATE TABLE shop.filtered (id INT PRIMARY KEY, owner VARCHAR(8)); " +
    "INSERT INTO shop.filtered VALUES (1,'a'), (2,'b'); " +
    "ALTER TABLE shop.filtered ENABLE ROW SECURITY; CREATE POLICY own ON shop.filtered USING (owner = 'a'); " +
    "CREATE USER reader IDENTIFIED BY '" + password + "'; GRANT SELECT ON shop.filtered TO reader");
  const login = await api(ports[0], '/api/login', { user: 'reader', password });
  if (!login.ok) throw new Error('test login failed');
  const status = await Promise.all(ports.map(p => api(p, '/api/status', null, login.token)));
  const port = ports[status.findIndex(s => s.role === 'peacekeeper')];
  if (!port) throw new Error('no Peacekeeper');
  const call = (path, body) => api(port, '/api/' + path, body, login.token);
  const query = (sql, id = randomUUID()) => call('sql', { id, sql, db: 'shop' });
  const read = 'SELECT id FROM filtered';
  ok('a login is required for a query and Stop',
    !(await api(port, '/api/sql', { id: 'read', sql: read })).ok &&
    !(await api(port, '/api/sql/stop', { id: 'read' })).ok);
  ok('the account sees only its rows', JSON.stringify((await query(read)).rows) === '[["1"]]');
  ok('it needs a grant on other tables', (await query('SELECT id FROM items')).error === 'denied');
  ok('the transaction is read only', (await query('SELECT @@transaction_read_only')).rows?.[0][0] === '1');
  ok('a second statement is refused', !(await query(read + '; ' + read)).ok);
  ok('even a read cannot lock a row', !(await query(read + ' FOR SHARE')).ok);
  ok('a description and a plan', (await query('DESCRIBE filtered')).ok && (await query('EXPLAIN ' + read)).ok);

  setup('CREATE TABLE shop.big (id INT PRIMARY KEY); GRANT SELECT ON shop.big TO reader');
  for (let at = 1; at <= 32000; at += 1000) {
    setup('INSERT INTO shop.big VALUES ' + Array.from({ length: 1000 }, (_, i) => '(' + (at + i) + ')').join(','));
  }
  ok('exactly 1000 rows fit', (await query('SELECT id FROM big LIMIT 1000')).rows?.length === 1000);
  ok('a larger explicit LIMIT cannot lift the row cap', !(await query('SELECT id FROM big LIMIT 1001')).ok);
  ok('wide answers are limited too', !(await query("SELECT REPEAT('a', 8192) FROM big LIMIT 1000")).ok);
  const slow = 'SELECT COUNT(*) FROM big x JOIN big y ON y.id <= x.id WHERE x.id <= 32000 AND y.id <= 32000';
  const id = randomUUID();
  const running = query(slow, id);
  await sleep(350);
  ok('a second query is refused while the first runs', (await query(read)).detail?.includes('already'));
  const start = Date.now();
  const stopped = await call('sql/stop', { id });
  ok('Stop reached the worker', stopped.found && !(await running).ok && Date.now() - start < 4000);
  ok('the worker released its slot', (await query(read)).ok);
  const then = Date.now();
  const answer = await query(slow);
  ok('the node ends long reads after ten seconds', !answer.ok && Date.now() - then >= 9500 && Date.now() - then < 13000, answer.detail);
  await sleep(500);
  ok('no job left behind after timeout', (await query(read)).ok);
  // Return the disposable cluster to the state the other screens use.
  setup('DROP POLICY own ON shop.filtered; ALTER TABLE shop.filtered DISABLE ROW SECURITY; ' +
    'DROP TABLE shop.filtered, shop.big; DROP USER reader');
};
