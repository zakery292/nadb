// Row policies and signed tokens (docs/06 section 3) on a running nadb:
//   node compat/rows.js [host:port] [--other host:port] [--http host:port] [--rows N]
// --http: the consoles of the nodes (with commas between), of a cluster with a key: what it shows is held to the same.
// Makes the database w_rowsec and accounts and roles named w_rs_*, and drops
// them at the end. NADB_USER / NADB_PWD: an administrator.
const mysql = require('mysql2/promise');
const crypto = require('crypto');

const arg = (n, d) => { const i = process.argv.indexOf(n); return i < 0 ? d : process.argv[i + 1]; };
const at = (process.argv[2] || '').includes(':') ? process.argv[2] : '127.0.0.1:3306';
const other = arg('--other', at);
const ROWS = Number(arg('--rows', 60000));
const DB = 'w_rowsec', SECRET = crypto.randomBytes(24).toString('hex');
const rsa = crypto.generateKeyPairSync('rsa', { modulusLength: 2048 });
const ec = crypto.generateKeyPairSync('ec', { namedCurve: 'P-256' });
const pem = (k) => k.publicKey.export({ type: 'spki', format: 'pem' });

const b64 = (x) => Buffer.from(typeof x === 'string' ? x : JSON.stringify(x)).toString('base64url');
const now = () => Math.floor(Date.now() / 1000);
function token(claims, { alg = 'HS256', key = SECRET, head = {} } = {}) {
  const s = b64({ alg, typ: 'JWT', ...head }) + '.' + b64({ iss: 'https://login.example.com', aud: 'app', exp: now() + 600, ...claims });
  if (alg.startsWith('HS')) return s + '.' + crypto.createHmac('sha256', key).update(s).digest('base64url');
  return s + '.' + crypto.sign('sha256', Buffer.from(s), alg === 'ES256' ? { key, dsaEncoding: 'ieee-p1363' } : key).toString('base64url');
}

let failed = 0, passed = 0;
const is = (what, got, want) => {
  const a = JSON.stringify(got), b = JSON.stringify(want);
  if (a === b) passed++; else { failed++; console.log('FAIL', what, '\n   got ', a.slice(0, 300), '\n   want', b.slice(0, 300)); }
};
const open = async (user, password, where = at, more = {}) => {
  const [host, port] = where.split(':');
  const c = await mysql.createConnection({ host, port: Number(port), user, password, database: DB, multipleStatements: true, ...more });
  c.on('error', () => {});
  return c;
};
const err = async (p) => { try { await p; return 0; } catch (e) { return e.errno; } };
const text = async (p) => { try { await p; return ''; } catch (e) { return e.sqlMessage || String(e); } };
const col = async (c, q, v) => (await c.query({ sql: q, rowsAsArray: true }, v))[0].map((r) => r[0]);

(async () => {
  const [host, port] = at.split(':');
  const root = await mysql.createConnection({ host, port: Number(port), user: process.env.NADB_USER || 'root', password: process.env.NADB_PWD || '' });
  const R = async (...qs) => { for (const q of qs) await root.query(q); };
  const clean = async () => {
    for (const m of ['w_rs_hs', 'w_rs_rs', 'w_rs_es', 'w_rs_m']) await R(`DROP TOKEN MAPPING IF EXISTS ${m}`);
    await R(`DROP DATABASE IF EXISTS ${DB}`, 'DROP USER IF EXISTS w_rs_svc, w_rs_plain, w_rs_free, w_rs_all, w_rs_gone, w_rs_view, w_rs_def', 'DROP ROLE IF EXISTS w_rs_user, w_rs_admin, w_rs_no');

  };
  await clean();
  await R(
    `CREATE TABLE ${DB}.t (id INT PRIMARY KEY, owner VARCHAR(40) COLLATE utf8mb4_bin NOT NULL, n INT, s VARCHAR(40), KEY ko (owner), KEY kn (n))`,
    `INSERT INTO ${DB}.t VALUES (1,'ann',1,'a'),(2,'bob',2,'secret-b'),(3,'ann',3,'c'),(4,'bob',4,'secret-d')`,
    `CREATE TABLE ${DB}.open (id INT PRIMARY KEY)`, `INSERT INTO ${DB}.open VALUES (1)`,
    "CREATE USER w_rs_svc IDENTIFIED BY 'p'", "CREATE USER w_rs_plain IDENTIFIED BY 'p'", "CREATE USER w_rs_free IDENTIFIED BY 'p'",
    'CREATE ROLE w_rs_user, w_rs_admin, w_rs_no',
    `GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, ALTER, DROP, CREATE TEMPORARY TABLES ON ${DB}.* TO w_rs_svc, w_rs_plain, w_rs_free`,
    'GRANT w_rs_user, w_rs_admin TO w_rs_svc',
    `ALTER TABLE ${DB}.t ENABLE ROW SECURITY`,
    `CREATE POLICY own ON ${DB}.t USING (owner = session('user_id'))`,
    `CREATE POLICY adm ON ${DB}.t FOR SELECT TO w_rs_admin USING (TRUE)`,
    'ALTER USER w_rs_svc REQUIRE NADB TOKEN', 'ALTER USER w_rs_free BYPASS ROW SECURITY',
  );
  const values = "VALUES (user_id FROM 'sub', org FROM 'org.id') ROLE FROM 'role'";
  const head = "ISSUER 'https://login.example.com' AUDIENCE 'app'";
  await root.query(`CREATE TOKEN MAPPING w_rs_hs ${head} ALGORITHM HS256 KEY ? ${values} LEEWAY 0`, [SECRET]);
  await root.query(`CREATE TOKEN MAPPING w_rs_rs ISSUER 'rs' AUDIENCE 'app' ALGORITHM RS256 KEY ? ${values}`, [pem(rsa)]);
  await root.query(`CREATE TOKEN MAPPING w_rs_es ISSUER 'es' AUDIENCE 'app' ALGORITHM ES256 KEY ? ${values}`, [pem(ec)]);
  const ann = token({ sub: 'ann' }), bob = token({ sub: 'bob' });
  const hint = (t) => `/*+ NADB_TOKEN('${t}') */ `;
  const c = await open('w_rs_svc', 'p');
  const p = await open('w_rs_plain', 'p');
  const ids = (x, t, tail = '') => col(x, `${t ? hint(t) : ''}SELECT id FROM t ${tail} ORDER BY id`);

  // --- the three ways, and none
  is('with ann', await ids(c, ann), [1, 3]);
  is('with bob', await ids(c, bob), [2, 4]);
  is('RS256', await ids(c, token({ iss: 'rs', sub: 'ann' }, { alg: 'RS256', key: rsa.privateKey })), [1, 3]);
  is('ES256', await ids(c, token({ iss: 'es', sub: 'ann' }, { alg: 'ES256', key: ec.privateKey })), [1, 3]);
  is('none, required', await err(c.query('SELECT * FROM t')), 1227);
  is('none, required, count', await err(c.query('SELECT COUNT(*) FROM t')), 1227);
  is('none, required, write', await err(c.query('DELETE FROM t')), 1227);
  is('none, required, insert', await err(c.query("INSERT INTO t VALUES (9,'ann',1,'')")), 1227);
  is('none, required, in a view or subquery', await err(c.query('SELECT (SELECT MAX(id) FROM t)')), 1227);
  is('none, another table', await col(c, 'SELECT id FROM open'), [1]);
  is('none, not required', await ids(p), []);
  is('bypass', await ids(await open('w_rs_free', 'p')), [1, 2, 3, 4]);
  is('administrator', await col(root, `SELECT id FROM ${DB}.t ORDER BY id`), [1, 2, 3, 4]);
  is('after the first word', await col(c, `SELECT /*+ NADB_TOKEN('${ann}') */ id FROM t ORDER BY id`), [1, 3]);
  is('hint elsewhere', await err(c.query(`SELECT id FROM t /*+ NADB_TOKEN('${ann}') */`)), 1064);
  is('what it says', (await c.query({ sql: `${hint(token({ sub: 'x y', org: { id: 7 } }))}SELECT session('user_id'), session('org'), session('nope')`, rowsAsArray: true }))[0], [['x y', '7', null]]);
  is('session() alone', await col(p, "SELECT session('user_id')"), [null]);
  is('statements apart', (await c.query({ sql: `${hint(ann)}SELECT COUNT(*) n FROM t; ${hint(bob)}SELECT MIN(id) n FROM t`, rowsAsArray: true }))[0], [[[2]], [[2]]]);
  is('the next has none', await err(c.query(`${hint(ann)}SELECT COUNT(*) FROM t; SELECT MIN(id) FROM t`)), 1227);
  is('execute()', (await c.execute(`${hint(ann)}SELECT id FROM t WHERE id > ? ORDER BY id`, [1]))[0], [{ id: 3 }]);

  // --- writes with the WHERE forgotten
  is('update all', (await c.query(`${hint(ann)}UPDATE t SET n = n + 10`))[0].affectedRows, 2);
  is('others stay', await col(root, `SELECT n FROM ${DB}.t ORDER BY id`), [11, 2, 13, 4]);
  is('give away', await err(c.query(`${hint(ann)}UPDATE t SET owner = 'bob'`)), 1369);
  is('insert for another', await err(c.query(`${hint(ann)}INSERT INTO t VALUES (9,'bob',1,'')`)), 1369);
  is('insert ignore', await err(c.query(`${hint(ann)}INSERT IGNORE INTO t VALUES (9,'bob',1,'')`)), 1369);
  is('bulk insert', await err(c.query(`${hint(ann)}INSERT INTO t VALUES ${Array.from({ length: 600 }, (_, i) => `(${100 + i},'${i === 599 ? 'bob' : 'ann'}',1,'')`)}`)), 1369);
  is('bulk insert, own', (await c.query(`${hint(ann)}INSERT INTO t VALUES ${Array.from({ length: 600 }, (_, i) => `(${100 + i},'ann',1,'')`)}`))[0].affectedRows, 600);
  is('bulk replace of another', await err(c.query(`${hint(ann)}REPLACE INTO t VALUES ${Array.from({ length: 600 }, (_, i) => `(${i === 0 ? 2 : 100 + i},'ann',1,'')`)}`)), 1369);
  is('delete', (await c.query(`${hint(ann)}DELETE FROM t WHERE id >= 0 AND id <> 1 AND id <> 3`))[0].affectedRows, 600);
  is('duplicate', await text(c.query(`${hint(ann)}INSERT INTO t VALUES (2,'ann',1,'mine')`)), "Duplicate entry '2' for key 't.PRIMARY'");
  is('upsert of another', await err(c.query(`${hint(ann)}INSERT INTO t VALUES (2,'ann',1,'') ON DUPLICATE KEY UPDATE s = 'mine'`)), 1369);
  is('for update', await col(c, `${hint(token({ sub: 'ann', role: 'w_rs_admin' }))}SELECT id FROM t ORDER BY id FOR UPDATE`), [1, 3]);
  for (const q of ['ALTER TABLE t ADD z INT', 'TRUNCATE t', 'DROP TABLE t', 'CREATE INDEX i ON t (s)', `DROP DATABASE ${DB}`]) is(q, await err(p.query(q)), 1142);
  is('policy by a service', await err(p.query('DROP POLICY own ON t')), 1227);
  is('mapping by a service', await err(p.query('SHOW TOKEN MAPPINGS')), 1227);
  is('explain', JSON.stringify((await c.query(`${hint(ann)}EXPLAIN SELECT * FROM t`))[0]).includes('Using row policy'), true);

  // --- what is asked of a column, not of a row: one answer a row that is seen
  for (const [e, v] of [['DEFAULT(n)', null], ['COLLATION(owner)', 'utf8mb4_bin'], ["CHARSET(CONCAT(owner, 'x'))", 'utf8mb4'], ['COERCIBILITY(id)', 5]]) {
    is(`${e} with ann`, await col(c, `${hint(ann)}SELECT ${e} FROM t`), [v, v]);
    is(`${e} without`, [await col(p, `SELECT ${e} FROM t`), await err(c.query(`SELECT ${e} FROM t`))], [[], 1227]);
  }
  is('DEFAULT() in WHERE', await col(c, `${hint(ann)}SELECT id FROM t WHERE DEFAULT(n) IS NULL ORDER BY id`), [1, 3]);
  is('SHOW INDEX WHERE', (await p.query("SHOW INDEX FROM t WHERE Key_name = 'ko'"))[0].map((r) => [r.Column_name, r.Cardinality]), [['owner', null]]);

  // --- temporary tables: under no policy, and opening nothing
  {
    const x = await open('w_rs_plain', 'p'), y = await open('w_rs_svc', 'p'), T = `${hint(ann)}`;
    const before = await y.prepare(`${T}SELECT id, owner FROM t WHERE id > ? ORDER BY id`);
    const got = async (st, ...v) => (await st.execute(v))[0].map((r) => r.id);
    is('temporary: prepared', await got(before, 0), [1, 3]);
    await y.query(`${T}CREATE SQL SECURITY INVOKER VIEW ti AS SELECT id, owner, n FROM t`);
    await R(`CREATE VIEW ${DB}.td AS SELECT id, owner, n FROM ${DB}.t`);
    is('temporary: AS SELECT, no token', await err(y.query('CREATE TEMPORARY TABLE t AS SELECT * FROM t')), 1227);
    await y.query(`${T}CREATE TEMPORARY TABLE t AS SELECT * FROM t`);
    is('temporary: only the allowed rows', await col(y, 'SELECT id FROM t ORDER BY id'), [1, 3]);
    await y.query("INSERT INTO t VALUES (50, 'bob', 50, 'mine')");
    is('temporary: no policy', [await col(y, 'SELECT id FROM t ORDER BY id'), (await y.query("UPDATE t SET owner = 'eve'"))[0].affectedRows], [[1, 3, 50], 3]);
    is('temporary: prepared before', await got(before, 0), [1, 3, 50]);
    const after = await y.prepare('SELECT id FROM t WHERE id > ? ORDER BY id');
    is('temporary: prepared after', await got(after, 1), [3, 50]);
    is('temporary: an invoker view, no token', await err(y.query('SELECT * FROM ti')), 1227);
    is('temporary: an invoker view', await col(y, `${T}SELECT id FROM ti ORDER BY id`), [1, 3]);
    is('temporary: a definer view', await col(y, `${T}SELECT id FROM td ORDER BY id`), [1, 3]);
    is('temporary: joined with a view', await col(y, `${T}SELECT ti.id FROM ti JOIN t ON t.id = ti.id ORDER BY 1`), [1, 3]);
    is('temporary: INSERT SELECT from a view', (await y.query(`${T}INSERT INTO t SELECT id + 100, owner, n, '' FROM ti`))[0].affectedRows, 2);
    is('temporary: into the table through a view', await err(y.query(`${T}INSERT INTO ti VALUES (60, 'bob', 1)`)), 1369);
    await y.query('BEGIN'); await y.query('DELETE FROM t WHERE id > 1'); await y.query(`${T}UPDATE ti SET n = n WHERE id > 0`);
    is('temporary: in a transaction', [await col(y, 'SELECT id FROM t'), await col(y, `${T}SELECT id FROM ti ORDER BY id`)], [[1], [1, 3]]); await y.query('COMMIT');
    is('temporary: others see none', await ids(x), []);
    await y.query('ALTER TABLE t DROP COLUMN owner'); await y.query('TRUNCATE TABLE t');
    is('temporary: prepared, no token needed', await got(after, 0), []);
    await y.query('DROP TEMPORARY TABLE t');
    is('temporary: dropped, prepared before', await got(before, 0), [1, 3]);
    is('temporary: dropped, prepared after, no token', await after.execute([0]).then(() => 0, (e) => e.errno), 1227);
    is('temporary: dropped', [await ids(y, ann), await err(y.query('SELECT * FROM t'))], [[1, 3], 1227]);
    await y.query('CREATE TEMPORARY TABLE l LIKE t'); await y.query('ALTER TABLE l RENAME TO t');
    is('temporary: renamed onto it', [await col(y, 'SELECT id FROM t'), await ids(y, ann)], [[], []]);
    is('temporary: the hidden name', await err(y.query('SELECT * FROM `\u0001' + DB + '`.t')), 1064); // (MySQL allows it in a name: 1142, or 1049 for root)
    await y.query("INSERT INTO t VALUES (70, 'bob', 1, '')"); await y.query('DROP TABLE t');
    is('temporary: DROP TABLE took that one', await ids(y, ann), [1, 3]);
    is('temporary: DROP TABLE of the table', await err(y.query('DROP TABLE t')), 1142);
    await y.query('CREATE TEMPORARY TABLE t (z INT)'); await (await open('w_rs_svc', 'p')).query(`${hint(ann)}INSERT INTO t VALUES (3,'ann',13,'c') ON DUPLICATE KEY UPDATE n = 13`);
    is('temporary: another connection of the account', await ids(await open('w_rs_svc', 'p'), ann), [1, 3]);
    is('temporary: all is as it was', await col(root, `SELECT CONCAT(id, owner, n) FROM ${DB}.t ORDER BY id`), ['1ann11', '2bob2', '3ann13', '4bob4']);
    await R(`DROP VIEW ${DB}.ti, ${DB}.td`); x.destroy(); y.destroy();
  }

  // --- roles by token
  is('role', await ids(c, token({ sub: 'ann', role: 'w_rs_admin' })), [1, 2, 3, 4]);
  is('role not granted', await err(c.query(`${hint(token({ sub: 'ann', role: 'w_rs_no' }))}SELECT 1 FROM open`)), 1227);
  is('role unknown', await err(c.query(`${hint(token({ sub: 'ann', role: 'root' }))}SELECT 1 FROM open`)), 1227);

  // --- attacks
  const none = b64({ alg: 'none' }) + '.' + ann.split('.')[1] + '.';
  const attack = {
    'alg none': none,
    'alg none, old signature': none + ann.split('.')[2],
    'other secret': token({ sub: 'ann' }, { key: 'x'.repeat(48) }),
    'RS256 as HS256 with the public key': token({ iss: 'rs', sub: 'ann' }, { key: pem(rsa) }),
    'RS256 in the header, signed by HMAC': (() => { const s = b64({ alg: 'RS256' }) + '.' + b64({ iss: 'rs', aud: 'app', sub: 'ann', exp: now() + 60 }); return s + '.' + crypto.createHmac('sha256', pem(rsa)).update(s).digest('base64url'); })(),
    'aud': token({ sub: 'ann', aud: 'other' }), 'iss': token({ sub: 'ann', iss: 'other' }),
    'expired': token({ sub: 'ann', exp: now() - 1 }), 'no exp': token({ sub: 'ann', exp: undefined }), 'nbf': token({ sub: 'ann', nbf: now() + 60 }),
    'tampered': [ann.split('.')[0], bob.split('.')[1], ann.split('.')[2]].join('.'),
    'crit': token({ sub: 'ann' }, { head: { crit: ['b64'], b64: false } }),
    'key in it': token({ sub: 'ann' }, { alg: 'ES256', key: crypto.generateKeyPairSync('ec', { namedCurve: 'P-256' }).privateKey, head: { jwk: {} } }),
  };
  for (const [n, t] of Object.entries(attack)) {
    const m = await text(c.query(`${hint(t)}SELECT * FROM t`));
    is(`attack: ${n}`, [/^Access denied; the token was refused: /.test(m), t.split('.').some((x) => x && m.includes(x))], [true, false]);
    is(`attack: ${n}, other table`, await err(p.query(`${hint(t)}SELECT * FROM open`)), 1227);
  }
  is('huge', await err(c.query(`${hint('a'.repeat(9000) + '.b.c')}SELECT 1`)), 1064);
  is('huge claims', await err(c.query(`${hint(token({ sub: 'ann', x: 'y'.repeat(9000) }))}SELECT 1`)), 1064);
  for (const q of ["SET nadb.user_id = 'ann'", "SET SESSION nadb.user_id = 'ann'", "SET @@session.nadb.user_id = 'ann'", "SET GLOBAL nadb.token = 'a.b.c'", `SET nadb.token = '${ann}'`, `SET SESSION nadb.token = '${ann}', autocommit = 1`]) is(q.slice(0, 40), await err(p.query(q)), 1231);
  is('nothing was set', await ids(p), []);
  await p.query("SET @user_id = 'ann'"); is('a user variable', await ids(p), []);

  // --- a transaction's token
  is('local outside', await err(c.query(`SET LOCAL nadb.token = '${ann}'`)), 1231);
  await c.query('BEGIN'); await c.query('SET LOCAL nadb.token = ?', [ann]);
  is('in it', await ids(c), [1, 3]);
  is('the statement first', await ids(c, bob), [2, 4]);
  await c.query('UPDATE t SET n = 0'); await c.query('COMMIT');
  is('gone at commit', await err(c.query('SELECT * FROM t')), 1227);
  is('it wrote', await col(root, `SELECT n FROM ${DB}.t ORDER BY id`), [0, 2, 0, 4]);
  await c.query('BEGIN'); await c.query('SET LOCAL nadb.token = ?', [ann]); await c.query('ROLLBACK');
  is('gone at rollback', await err(c.query('SELECT * FROM t')), 1227);
  await c.query('BEGIN'); await c.query('SET LOCAL nadb.token = ?', [ann]); await c.query('BEGIN');
  is('gone at another BEGIN', await err(c.query('SELECT * FROM t')), 1227); await c.query('ROLLBACK');
  await c.query('SET autocommit = 0'); await c.query('SET LOCAL nadb.token = ?', [ann]);
  is('autocommit = 0', await ids(c), [1, 3]); await c.query('COMMIT');
  is('and gone', await err(c.query('SELECT * FROM t')), 1227); await c.query('ROLLBACK'); await c.query('SET autocommit = 1');
  { // a transaction lost by a conflict
    await c.query('BEGIN'); await c.query('SET LOCAL nadb.token = ?', [ann]); await ids(c);
    await c.query('UPDATE t SET n = 5 WHERE id = 1');
    await R(`ALTER POLICY own ON ${DB}.t USING (owner = session('user_id') AND id > 0)`);
    is('policy changed under it', await err(c.query('COMMIT')), 1213);
    is('lost with it', await err(c.query('SELECT * FROM t')), 1227);
    is('nothing written', await col(root, `SELECT n FROM ${DB}.t WHERE id = 1`), [0]);
    await c.query('BEGIN'); await c.query('SET LOCAL nadb.token = ?', [ann]); await c.query('UPDATE t SET n = 5 WHERE id = 1');
    await R(`CREATE POLICY more ON ${DB}.open USING (TRUE)`, `DROP POLICY more ON ${DB}.open`);
    is('of another table: no harm', await err(c.query('COMMIT')), 0);
  }
  // (BEGIN goes with the first statement: one that is refused leaves it as open.)
  for (const [q, code] of [["INSERT INTO t VALUES (90, 'bob', 0, '')", 1369], ["INSERT INTO t VALUES (91, 'ann', 0, 'x') ON DUPLICATE KEY UPDATE owner = nosuch", 1054], ["SELECT * FROM mysql.user", null], ["INSERT INTO t VALUES (2, 'ann', 0, '')", 1062]]) {
    await c.query('BEGIN'); await c.query('SET LOCAL nadb.token = ?', [ann]);
    const got = await err(c.query(q));
    is(`first in it: ${q}`, code === null ? got !== 0 : got, code === null ? true : code);
    await c.query('UPDATE t SET n = n + 10 WHERE id = 1');
    is('then', await err(c.query('ROLLBACK')), 0);
    is('rolled back', await col(root, `SELECT n FROM ${DB}.t WHERE id = 1`), [5]);
  }

  // --- a session's token, and pools
  await c.query('SET SESSION nadb.token = ?', [ann]);
  is('session', await ids(c), [1, 3]);
  is('refused, and the old one is gone', [await err(c.query('SET SESSION nadb.token = ?', [attack.expired])), await err(c.query('SELECT * FROM t'))], [1227, 1227]);
  await c.query('SET SESSION nadb.token = ?', [ann]);
  is('rubbish, and the old one is gone', [await err(c.query("SET SESSION nadb.token = 'x'")), await err(c.query('SELECT * FROM t'))], [1231, 1227]);
  await c.query('SET SESSION nadb.token = ?', [ann]); await c.query('SET SESSION nadb.token = NULL');
  is('taken away', await err(c.query('SELECT * FROM t')), 1227);
  const short = token({ sub: 'ann', exp: now() + 3 });
  await c.query('SET SESSION nadb.token = ?', [short]); is('before it expires', await ids(c), [1, 3]);
  await c.query('BEGIN'); await c.query('UPDATE t SET n = 6 WHERE id = 1');
  await new Promise((r) => setTimeout(r, 3200));
  is('it expired', await text(c.query('SELECT * FROM t')), 'Access denied; the token was refused: it has expired');
  is('for a write too', await err(c.query('UPDATE t SET n = 7')), 1227);
  await c.query('ROLLBACK'); await c.query('SET SESSION nadb.token = NULL');
  {
    const x = await open('w_rs_svc', 'p');
    await x.query('SET SESSION nadb.token = ?', [ann]);
    if (x.reset) { await x.reset(); is('gone at a reset', await err(x.query('SELECT * FROM t')), 1227); } else console.log('(mysql2 without reset: not tried)');
    await x.end();
    const pool = mysql.createPool({ host, port: Number(port), user: 'w_rs_svc', password: 'p', database: DB, connectionLimit: 4 });
    const jobs = Array.from({ length: 400 }, (_, i) => async () => {
      const [who, want] = i % 2 ? [ann, 'ann'] : [bob, 'bob'];
      if (i % 5 === 0) return (await err(pool.query('SELECT owner FROM t'))) === 1227;
      if (i % 5 === 1) {
        const k = await pool.getConnection();
        try { await k.beginTransaction(); await k.query('SET LOCAL nadb.token = ?', [who]); const [r] = await k.query('SELECT owner FROM t'); await k.commit(); return r.length > 0 && r.every((y) => y.owner === want); } finally { k.release(); }
      }
      const [r] = await pool.query(`${hint(who)}SELECT owner FROM t`);
      return r.length > 0 && r.every((y) => y.owner === want);
    });
    is('a pool never mixes', (await Promise.all(jobs.map((j) => j()))).every(Boolean), true);
    await pool.end();
  }
  // PREPARE / EXECUTE: each with its own token; none is kept.
  await c.query("PREPARE s FROM 'SELECT id FROM t ORDER BY id'");
  is('EXECUTE as ann', await col(c, `${hint(ann)}EXECUTE s`), [1, 3]);
  is('EXECUTE as bob', await col(c, `${hint(bob)}EXECUTE s`), [2, 4]);
  is('EXECUTE without', await err(c.query('EXECUTE s')), 1227);
  is('PREPARE with one', await err(c.query(`PREPARE s2 FROM "${hint(ann)}SELECT 1"`)), 1295);
  is('SET @v = (...)', [await err(c.query('SET @v = (SELECT MAX(id) FROM t)')), await col(c, `${hint(ann)}SET @v = (SELECT MAX(id) FROM t); SELECT @v`).then((x) => x.length)], [1227, 2]);

  // --- not shown
  const seen = [];
  const look = await open('w_rs_plain', 'p');
  const slow = c.query(`${hint(ann)}SELECT SLEEP(1), COUNT(*) FROM t`).catch(() => {});
  await new Promise((r) => setTimeout(r, 300));
  seen.push(JSON.stringify((await root.query('SHOW FULL PROCESSLIST'))[0]), JSON.stringify((await root.query('SELECT * FROM information_schema.PROCESSLIST'))[0]));
  await slow; await look.end();
  is('not in the process list', seen.some((s) => s.includes(ann.split('.')[2]) || s.includes(ann.split('.')[1])), false);
  is('no secret is shown', JSON.stringify((await root.query('SHOW TOKEN MAPPINGS'))[0]).includes(SECRET), false);

  // --- the other node, a new key, dropped
  const d = await open('w_rs_svc', 'p', other);
  is('the other node', [await ids(d, ann), await err(d.query('SELECT * FROM t'))], [[1, 3], 1227]);
  await c.query('BEGIN'); await c.query('SET LOCAL nadb.token = ?', [ann]); await c.query('UPDATE t SET n = 8 WHERE id = 1');
  await root.query('ALTER TOKEN MAPPING w_rs_hs KEY ?', [SECRET + 'x']);
  is('commit with a key taken away', await err(c.query('COMMIT')), 1213);
  is('the old key is gone', [await err(c.query(`${hint(ann)}SELECT * FROM t`)), await err(d.query(`${hint(ann)}SELECT * FROM t`))], [1227, 1227]);
  is('the new one', await ids(d, token({ sub: 'ann' }, { key: SECRET + 'x' })), [1, 3]);
  await root.query('ALTER TOKEN MAPPING w_rs_hs KEY ?', [SECRET]);
  is('a private key', await err(root.query("ALTER TOKEN MAPPING w_rs_rs KEY '" + ['BEGIN', 'END'].map(w => '-----' + w + ' PRIV' + 'ATE KEY-----').join('\nAAAA\n') + "'")), 1210);

  // --- every form of a query, on tables without a primary key and with keys
  // on expressions: as on a table that has only ann's rows
  {
    const def = "(id INT NOT NULL, owner VARCHAR(20) COLLATE utf8mb4_bin, n INT, s VARCHAR(20), KEY kx ((UPPER(s))), KEY ky ((n + 1), owner))";
    await R(`CREATE TABLE ${DB}.k ${def}`, `CREATE TABLE ${DB}.kf ${def}`, `CREATE TABLE ${DB}.o (id INT PRIMARY KEY, n INT)`, `INSERT INTO ${DB}.o VALUES (1,1),(2,2),(3,3),(4,4),(5,9)`);
    const rows = Array.from({ length: 60 }, (_, i) => [i, i % 3 ? 'bob' : 'ann', i % 7, `s${i % 11}`]);
    const put = (t, v) => root.query(`INSERT INTO ${DB}.${t} VALUES ?`, [v]);
    await put('k', rows); await put('kf', rows.filter((r) => r[1] === 'ann'));
    await R(`ALTER TABLE ${DB}.k ENABLE ROW SECURITY`, `CREATE POLICY own ON ${DB}.k USING (owner = session('user_id'))`);
    const sort = (r) => JSON.stringify(r.map((x) => JSON.stringify(x)).sort());
    const get = async (x, q, tok) => (await x.query({ sql: (tok ? hint(tok) : '') + q, rowsAsArray: true }))[0];
    for (const q of [
      'TABLE $', 'TABLE $ ORDER BY id LIMIT 5', "SELECT id FROM $ WHERE UPPER(s) = 'S3'", 'SELECT id FROM $ WHERE n + 1 = 3', 'SELECT id FROM $ ORDER BY UPPER(s), id LIMIT 7', 'SELECT MIN(n + 1), MAX(UPPER(s)), COUNT(*) FROM $', 'SELECT UPPER(s), COUNT(*) FROM $ GROUP BY 1',
      'SELECT id FROM o WHERE id = ANY (SELECT id FROM $)', 'SELECT id FROM o WHERE id <> ALL (SELECT n FROM $)', 'SELECT id FROM o WHERE id >= ALL (SELECT n FROM $)', 'SELECT id FROM o WHERE n > SOME (SELECT id FROM $)',
      'SELECT id FROM o WHERE (id, n) IN (SELECT id, n FROM $)', 'SELECT id FROM o WHERE (id, n) NOT IN (SELECT n, n FROM $)', 'SELECT id FROM o WHERE (id, n) = (SELECT id, n FROM $ WHERE id = 3)', 'SELECT id FROM o WHERE (id, n) = (SELECT id, n FROM $ WHERE id = 4)',
      'SELECT o.id, q.id FROM o JOIN LATERAL (SELECT id FROM $ WHERE $.n = o.n ORDER BY id LIMIT 2) q ON TRUE', 'SELECT o.id, q.c FROM o LEFT JOIN LATERAL (SELECT COUNT(*) c, n FROM $ WHERE $.id < o.id GROUP BY n) q ON TRUE', 'SELECT x.id, q.m FROM $ x, LATERAL (SELECT MAX(y.id) m FROM $ y WHERE y.n = x.n) q',
      'SELECT * FROM o NATURAL JOIN $', 'SELECT * FROM $ NATURAL LEFT JOIN o', 'SELECT * FROM o NATURAL RIGHT JOIN (SELECT id, s FROM $) z', 'SELECT * FROM o JOIN $ USING (id, n)',
      'SELECT @n := id, n FROM $ ORDER BY id', 'SELECT @m := MAX(id) FROM $', '(SELECT id, n FROM $) UNION (TABLE o) ORDER BY 1, 2 LIMIT 9', 'WITH RECURSIVE r AS (SELECT MIN(id) i FROM $ UNION ALL SELECT i + 1 FROM r WHERE i < 4) SELECT i, (SELECT COUNT(*) FROM $ WHERE id = i) FROM r',
    ]) {
      const [a, b] = [await get(c, q.replaceAll('$', 'k'), ann).catch((e) => [e.errno]), await get(p, q.replaceAll('$', 'kf')).catch((e) => [e.errno, 'x'])];
      is(`form: ${q}`, sort(a), sort(b));
      if (!q.includes(':=')) {
        const plan = await get(c, `EXPLAIN ${q.replaceAll('$', 'k')}`, ann).then((r) => JSON.stringify(r).includes('Using row policy'), (e) => e.errno);
        if (q.includes('LATERAL') ? ![true, 1235].includes(plan) : plan !== true) is(`its plan: ${q} ${plan}`, plan, true);
      }
      is(`without a token: ${q}`, await err(c.query(q.replaceAll('$', 'k'))), 1227);
    }
    is('what := set', (await get(c, 'SELECT @m', ann))[0], [57]);
    is('INSERT ... SET', [await err(c.query(`${hint(ann)}INSERT INTO k SET id = 100, owner = 'ann', n = 1`)), await err(c.query(`${hint(ann)}INSERT INTO k SET id = 101, owner = 'bob', n = 1`)), await err(c.query("INSERT INTO k SET id = 102, owner = 'ann'"))], [0, 1369, 1227]);
    is('INSERT ... TABLE', (await c.query(`${hint(ann)}INSERT INTO k TABLE k`))[0].affectedRows, 21);
    is('LIKE', [await err(p.query('CREATE TABLE kl LIKE k')), await col(p, 'SELECT COUNT(*) FROM kl')], [0, [0]]);
    // ALTER ... CONVERT TO, and one that copies: the policy stays.
    await R(`ALTER TABLE ${DB}.k ADD PRIMARY KEY (id, s, n, owner)`).catch(() => {}); await R(`ALTER TABLE ${DB}.k CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_bin`);
    is('after CONVERT TO', (await get(c, 'SELECT DISTINCT owner FROM k', ann))[0], ['ann']);
  }

  // --- starts_with(): the rows by a key are those without one, whatever sign ends the text ('-' is before ',' and ':' before '9' in a collation)
  for (const coll of ['utf8mb4_0900_ai_ci', 'utf8mb4_0900_as_cs', 'utf8mb4_unicode_ci', 'utf8mb4_bin', 'utf8mb4_0900_bin']) {
    const signs = ['-', ':', ',', '/', '9', '_', '.', '~', ' ', 'z', 'Z', '@'], all = signs.flatMap((x) => [`org${x}`, `org${x}a`, `org${x}~~`, `org${x}\t`, `org${x}é`, `org${x}😀`]);
    await R(`DROP TABLE IF EXISTS ${DB}.sw`, `CREATE TABLE ${DB}.sw (id INT PRIMARY KEY, o VARCHAR(20) COLLATE ${coll}, KEY (o))`);
    await root.query(`INSERT INTO ${DB}.sw VALUES ?`, [all.map((x, i) => [i, x])]);
    // (More rows, so that the key is worth taking.)
    await R(`INSERT INTO ${DB}.sw SELECT 1000 + a.id * 100 + b.id, CONCAT('q', b.o) FROM ${DB}.sw a JOIN ${DB}.sw b`, `ALTER TABLE ${DB}.sw ENABLE ROW SECURITY`, `CREATE POLICY own ON ${DB}.sw USING (starts_with(o, session('user_id')))`);
    for (const x of signs) {
      const t = hint(token({ sub: `org${x}` })), want = all.map((v, i) => [v, i]).filter(([v]) => v.startsWith(`org${x}`)).map((v) => v[1]);
      is(`starts_with, ${coll}, '${x}'`, [await col(c, `${t}SELECT id FROM sw ORDER BY id`), await col(c, `${t}SELECT COUNT(*) FROM sw WHERE o > 'a'`)], [want, [want.length]]);
    }
  }

  // --- warnings, CHECK TABLE, KILL
  await R(`DROP TABLE IF EXISTS ${DB}.said, ${DB}.q`, `CREATE TABLE ${DB}.said (id INT PRIMARY KEY, owner VARCHAR(20), v VARCHAR(20), k INT, KEY (k))`, `INSERT INTO ${DB}.said VALUES (1,'ann','mine1x',1),(2,'bob','hidden2x',2),(3,'ann','3',3)`, `ALTER TABLE ${DB}.said ENABLE ROW SECURITY`, `CREATE POLICY own ON ${DB}.said USING (owner = session('user_id'))`);
  {
    const heard = async (x, q) => { await x.query(q); return JSON.stringify((await x.query('SHOW WARNINGS'))[0]); };
    for (const q of ['SELECT v + 0 FROM said', 'SELECT id FROM said WHERE v + 0 > 5', 'SELECT CAST(v AS SIGNED) FROM said ORDER BY v + 0', 'SELECT SUM(v + 0) FROM said', 'UPDATE IGNORE said SET k = k WHERE CAST(v AS SIGNED) = 77']) {
      const w = await heard(c, hint(ann) + q);
      is(`warnings: ${q}`, [w.includes('mine1x'), w.includes('hidden')], [true, false]);
    }
    is('warnings: a token is in none', (await heard(c, `${hint(ann)}SELECT 'x' && 1`)).includes(ann.slice(0, 20)), false);
    const dup = await heard(c, `${hint(ann)}INSERT IGNORE INTO said VALUES (2, 'ann', 'z', 9)`);
    is('warnings: a hidden duplicate', [dup.includes('Duplicate'), dup.includes('hidden')], [true, false]);
    is('CHECK TABLE', (await c.query(`${hint(ann)}CHECK TABLE said`))[0].map((r) => r.Msg_text), ['OK']);
    is('ANALYZE TABLE without SELECT', await err((await open('w_rs_svc', 'p')).query('ANALYZE TABLE nadb_system.users')), 1142);
    const [x, y] = [await open('w_rs_svc', 'p'), await open('w_rs_plain', 'p')];
    const id = (z) => col(z, 'SELECT CONNECTION_ID()').then((r) => r[0]);
    is('KILL of another account', [await err(y.query(`KILL ${await id(x)}`)), await err(y.query(`KILL QUERY ${await id(x)}`)), await err(y.query(`KILL ${await id(root)}`))], [1095, 1095, 1095]);
    is('KILL: it is still there', await ids(x, ann), [1, 3]);
    is('KILL: none of that id', await err(y.query('KILL 4000000000')), 1094);
    is('PROCESSLIST: its own', (await y.query('SHOW PROCESSLIST'))[0].every((r) => r.User === 'w_rs_plain'), true);
    const its = await id(x);
    const slow = err(x.query(`${hint(ann)}SELECT SLEEP(20) FROM said`));
    await new Promise((r) => setTimeout(r, 400));
    is('KILL QUERY of its own', [await err((await open('w_rs_svc', 'p')).query(`KILL QUERY ${its}`)), (await slow) in { 0: 1, 1317: 1 }], [0, true]);
    is('KILL by an administrator', [await err(root.query(`KILL ${its}`)), (await err(x.query('SELECT 1'))) !== 0], [0, true]);
  }

  // --- SKIP LOCKED: not what is hidden, neither shown nor held
  await R(`CREATE TABLE ${DB}.q (id INT PRIMARY KEY, owner VARCHAR(20), k INT, KEY (k))`, `INSERT INTO ${DB}.q VALUES (1,'ann',1),(2,'bob',2),(3,'ann',3),(4,'bob',4),(5,'ann',5),(7,'ann',7)`, `ALTER TABLE ${DB}.q ENABLE ROW SECURITY`, `CREATE POLICY own ON ${DB}.q USING (owner = session('user_id'))`);
  for (const by of ['id', 'k']) {
    const [x, y, z] = [await open('w_rs_svc', 'p'), await open('w_rs_svc', 'p'), await open('w_rs_svc', 'p')];
    const r2 = await mysql.createConnection({ host, port: Number(port), user: process.env.NADB_USER || 'root', password: process.env.NADB_PWD || '', database: DB });
    for (const t of [x, y, z, r2]) await t.query('BEGIN');
    const next = (t, who, tail = 'LIMIT 1') => col(t, `${who ? hint(who) : ''}SELECT id FROM q WHERE ${by} > 0 ORDER BY ${by} ${tail} FOR UPDATE SKIP LOCKED`);
    is(`SKIP LOCKED by ${by}: one each`, [await next(x, ann), await next(y, ann)], [[1], [3]]);
    is(`SKIP LOCKED by ${by}: hidden ones are free`, await col(r2, `SELECT id FROM q WHERE owner = 'bob' ORDER BY id FOR UPDATE SKIP LOCKED`), [2, 4]);
    is(`SKIP LOCKED by ${by}: the rest`, await next(z, ann, ''), [5, 7]);
    is(`SKIP LOCKED by ${by}: of the other's`, await next(z, bob, ''), []);
    for (const t of [x, y, z]) await t.query('ROLLBACK');
    await x.query('BEGIN');
    is(`SKIP LOCKED by ${by}: held hidden ones say nothing`, [await next(x, ann, ''), await col(y, `${hint(ann)}SELECT COUNT(*) FROM q FOR UPDATE SKIP LOCKED`)], [[1, 3, 5, 7], [0]]);
    for (const t of [x, r2]) await t.query('ROLLBACK');
    for (const t of [x, y, z, r2]) await t.end();
  }

  // --- a link between nodes goes from one client to the next (links.rs): nothing of the first is left on it
  for (const where of [at, other]) {
    for (let i = 0; i < 6; i++) {
      const x = await open('w_rs_svc', 'p', where);
      await x.query('SET ROLE w_rs_admin'); await x.query('SET SESSION nadb.token = ?', [token({ sub: 'ann', role: 'w_rs_admin' })]);
      await x.query('CREATE TEMPORARY TABLE open (id INT PRIMARY KEY)'); await x.query('INSERT INTO open VALUES (77)');
      await x.query("SET SESSION sql_mode = '', time_zone = '+05:00', foreign_key_checks = 0"); await x.query('SELECT GET_LOCK(?, 0)', ['w_rs_l']); await x.query('SELECT RELEASE_LOCK(?)', ['w_rs_l']);
      if (i % 3 === 1) { await x.query('BEGIN'); await x.query('SELECT id FROM t FOR UPDATE'); }
      if (i % 3 === 2) { await x.query('BEGIN'); await x.query('ROLLBACK'); }
      is('link: the first', [await col(x, 'SELECT id FROM open'), (await col(x, 'SELECT id FROM t ORDER BY id')).length], [[77], 4]);
      if (i % 2) x.destroy(); else await x.end();
      const y = await open('w_rs_plain', 'p', where);
      is('link: the next', [await col(y, 'SELECT id FROM open'), await ids(y), await col(y, "SELECT CONCAT_WS('|', CURRENT_ROLE(), CURRENT_USER(), COALESCE(session('user_id'), 'none'))")], [[1], [], ['NONE|w_rs_plain@%|none']]);
      const z = await open('w_rs_svc', 'p', where);
      is('link: the same account', [await err(z.query('SELECT id FROM t')), await col(z, 'SELECT CURRENT_ROLE()'), await col(z, 'SELECT id FROM open')], [1227, ['NONE'], [1]]);
      // KILL finds the one that has the link now.
      const its = (await col(z, 'SELECT CONNECTION_ID()'))[0], slow = z.query(`${hint(ann)}SELECT SLEEP(20) FROM t`).then(() => 0, (e) => e.errno), t0 = Date.now();
      await new Promise((r) => setTimeout(r, 200)); await (await open('w_rs_svc', 'p', where)).query(`KILL QUERY ${its}`); await slow;
      is('link: KILL QUERY', Date.now() - t0 < 5000, true);
      await y.end(); await z.end();
    }
  }

  // --- the HTTP API
  for (const web of (arg('--http') || '').split(',').filter(Boolean)) {
    const login = async (user) => (await (await fetch(`http://${web}/api/login`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ user, password: 'p' }) })).json()).token;
    // (A console that does not lead says so; its own copy is asked for by name.)
    const get = async (user, path) => {
      const one = async (p) => { const r = await fetch(`http://${web}${p}`, { headers: { authorization: `Bearer ${await login(user)}` } }); return [r.status, await r.json()]; };
      const [s, j] = await one(path);
      return j.error === 'not_leader' ? one(path + (path.includes('?') ? '&' : '?') + 'local=1') : [s, j];
    };
    const see = async (user, t, more = '') => { const [s, j] = await get(user, `/api/rows?table=${DB}.${t}${more}`); return j.rows || [s, j.error]; };
    const count = async (user, t) => { const [s, j] = await get(user, `/api/count?table=${DB}.${t}`); return j.rows ?? [s, j.error]; };
    await R('DROP USER IF EXISTS w_rs_web', 'DROP ROLE IF EXISTS w_rs_webr', "CREATE USER w_rs_web IDENTIFIED BY 'p'", 'CREATE ROLE w_rs_webr', `CREATE TABLE ${DB}.h (id INT PRIMARY KEY, owner VARCHAR(20), pay INT)`, `INSERT INTO ${DB}.h VALUES (1,'w_rs_web@%',10),(2,'bob',20),(3,'w_rs_web@%',30),(4,'bob',40)`,
      `CREATE TABLE ${DB}.hp (id INT, pay INT, PRIMARY KEY (pay))`, `INSERT INTO ${DB}.hp VALUES (1, 901), (2, 902), (3, 903)`, `CREATE VIEW ${DB}.hv AS SELECT * FROM ${DB}.h`);
    const settle = () => new Promise((r) => setTimeout(r, 1300)); // (accounts are read once a second)
    await settle();
    is('http: no grant', [await see('w_rs_web', 'h'), await count('w_rs_web', 'h'), (await get('w_rs_web', '/api/tables'))[1].tables], [[403, 'denied'], [403, 'denied'], []]);
    await R(`GRANT SELECT ON ${DB}.h TO w_rs_webr`, 'GRANT w_rs_webr TO w_rs_web'); await settle();
    is('http: a role that is not active', await see('w_rs_web', 'h'), [403, 'denied']);
    await R('SET DEFAULT ROLE w_rs_webr TO w_rs_web'); await settle();
    is('http: a role', [(await see('w_rs_web', 'h')).length, await count('w_rs_web', 'h'), (await get('w_rs_web', '/api/tables'))[1].tables.map((t) => t.name)], [4, 4, [`${DB}.h`]]);
    await R(`ALTER TABLE ${DB}.h ENABLE ROW SECURITY`); await settle();
    is('http: no policy, no rows', [await see('w_rs_web', 'h'), await count('w_rs_web', 'h')], [[], 0]);
    await R(`CREATE POLICY mine ON ${DB}.h USING (owner = current_user())`); await settle();
    is('http: a policy', [(await see('w_rs_web', 'h')).map((r) => r[0]), await count('w_rs_web', 'h')], [[1, 3], 2]);
    is('http: page by page', await (async () => { const out = []; let after = ''; for (let i = 0; i < 9; i++) { const j = (await get('w_rs_web', `/api/rows?table=${DB}.h&limit=1${after}`))[1]; out.push(...j.rows.map((r) => r[0])); if (!j.next) break; after = `&after=${j.next}`; } return out; })(), [1, 3]);
    await R(`REVOKE SELECT ON ${DB}.h FROM w_rs_webr`, `GRANT SELECT (id, owner) ON ${DB}.h TO w_rs_web`, `GRANT SELECT (id) ON ${DB}.hp TO w_rs_web`); await settle();
    is('http: some columns', [await see('w_rs_web', 'h'), (await get('w_rs_web', `/api/rows?table=${DB}.h`))[1].columns.map((x) => x.name)], [[[1, 'w_rs_web@%'], [3, 'w_rs_web@%']], ['id', 'owner']]);
    const hp = (await get('w_rs_web', `/api/rows?table=${DB}.hp&limit=2`))[1];
    is('http: a key it may not see', [hp.rows, hp.next, hp.more], [[[1], [2]], null, true]);
    is('http: a view, the secrets of tokens', [(await see('w_rs_web', 'hv'))[1], (await get('w_rs_web', '/api/rows?table=nadb_system.token_mappings'))[0]], ['denied', 403]);
    is('http: a token is asked for', [await see('w_rs_svc', 'h'), await count('w_rs_svc', 'h')], [[200, 'denied'], [200, 'denied']]);
    is('http: BYPASS, no token', [(await see('w_rs_free', 'h')).length, await count('w_rs_free', 'h')], [4, 4]);
    is('http: a role does not log in', await login('w_rs_webr'), undefined);
    const old = await login('w_rs_web'); await R('DROP USER w_rs_web', "CREATE USER w_rs_web IDENTIFIED BY 'p'", `GRANT SELECT ON ${DB}.* TO w_rs_web`); await settle();
    is('http: an account made again', (await (await fetch(`http://${web}/api/status`, { headers: { authorization: `Bearer ${old}` } })).json()).error, 'ended');
    await R('DROP USER w_rs_web', 'DROP ROLE w_rs_webr', `DROP VIEW ${DB}.hv`, `DROP TABLE ${DB}.h, ${DB}.hp`);
  }

  // --- a transaction that reads an earlier moment: rights and policies of now
  for (const level of ['REPEATABLE READ', 'READ COMMITTED', 'SERIALIZABLE']) {
    const T = `${DB}.m`;
    const start = async (...qs) => {
      await R(`DROP TABLE IF EXISTS ${T}, ${DB}.m2`, `DROP VIEW IF EXISTS ${DB}.mv`, `CREATE TABLE ${T} (id INT PRIMARY KEY, owner VARCHAR(20), x INT)`, `INSERT INTO ${T} VALUES (1,'ann',1),(2,'bob',2)`, `CREATE VIEW ${DB}.mv AS SELECT id, x FROM ${T}`, ...qs);
      await p.query('ROLLBACK'); await p.query(`SET TRANSACTION ISOLATION LEVEL ${level}`); await p.query('BEGIN');
      return ids2(p);
    };
    const ids2 = async (x, t = 'm') => col(x, `SELECT id FROM ${t} ORDER BY id`).catch((e) => e.errno);
    const own = [`ALTER TABLE ${T} ENABLE ROW SECURITY`, `CREATE POLICY own ON ${T} USING (owner = 'ann')`];
    is(`${level}: before`, await start(), [1, 2]);
    await R(...own); is(`${level}: a policy made in between`, await ids2(p), [1]);
    await R(`DROP POLICY own ON ${T}`, `CREATE POLICY own ON ${T} USING (owner = 'bob')`); is(`${level}: changed`, await ids2(p), [2]);
    is(`${level}: held`, await start(...own), [1]);
    await R(`ALTER TABLE ${T} DISABLE ROW SECURITY`); is(`${level}: taken off`, await ids2(p), [1, 2]);
    await start(...own); await R(`RENAME TABLE ${T} TO ${DB}.m2`); const gone = await ids2(p);
    is(`${level}: renamed`, [1412, 1146].includes(gone), true);
    await start(...own); await R(`DROP TABLE ${T}`); is(`${level}: dropped`, [1412, 1146].includes(await ids2(p)), true);
    await start(...own); await R(`DROP TABLE ${T}`, `CREATE TABLE ${T} (id INT PRIMARY KEY)`); { const r = await ids2(p); is(`${level}: made again`, r === 1412 || r.length === 0, true); }
    await start(...own); await ids2(p, 'mv'); await R(`CREATE OR REPLACE VIEW ${DB}.mv AS SELECT id FROM ${T}`);
    is(`${level}: a view that shows less`, [1412, 1054].includes(await err(p.query('SELECT x FROM mv'))), true);
    await start(...own); await R(`ALTER TABLE ${T} ADD COLUMN z INT DEFAULT 5`, `CREATE POLICY zz ON ${T} AS RESTRICTIVE USING (z = 6)`);
    { const r = await ids2(p); is(`${level}: a policy on a new column`, typeof r === 'number' || r.length === 0, true); }
    await start(); await R(`REVOKE SELECT ON ${DB}.* FROM w_rs_plain`);
    is(`${level}: SELECT taken away`, [await ids2(p), await ids2(p, 'mv')], [1142, 1142]);
    await R(`GRANT SELECT ON ${DB}.* TO w_rs_plain`); is(`${level}: given again`, await ids2(p), [1, 2]);
    await start(); await p.query('UPDATE m SET x = 3 WHERE id = 2'); await R(...own);
    is(`${level}: its own write is hidden too`, await ids2(p), [1]);
    is(`${level}: and cannot be committed`, await err(p.query('COMMIT')), 1213);
    await start(); await p.query('UPDATE m SET x = 3 WHERE id = 2'); await R(`REVOKE UPDATE ON ${DB}.* FROM w_rs_plain`);
    is(`${level}: UPDATE taken away`, [await err(p.query('UPDATE m SET x = 4')), await err(p.query('COMMIT')), await col(root, `SELECT x FROM ${T} WHERE id = 2`)], [1142, 1213, [2]]);
    await R(`GRANT UPDATE ON ${DB}.* TO w_rs_plain`);
    // Another's new rows stay unseen, or are seen, as the level says; never those of others.
    await start(...own); await R(`INSERT INTO ${T} VALUES (3,'ann',1),(4,'bob',1)`);
    is(`${level}: rows made since`, await ids2(p), level === 'READ COMMITTED' ? [1, 3] : [1]);
    await p.query('UPDATE m SET x = x + 1'); is(`${level}: with own writes`, await col(p, 'SELECT id FROM m WHERE x > 1 ORDER BY id'), level === 'REPEATABLE READ' ? [1, 3] : [1, 3]);
    await p.query('ROLLBACK');
  }

  // --- writes through views, and in transactions whose rights change
  {
    const T = `${DB}.w`, rows = () => col(root, `SELECT CONCAT_WS(':', id, owner, x) FROM ${T} ORDER BY id`);
    await R('DROP USER IF EXISTS w_rs_view, w_rs_def', "CREATE USER w_rs_view IDENTIFIED BY 'p'", 'CREATE USER w_rs_def', `CREATE TABLE ${T} (id INT PRIMARY KEY, owner VARCHAR(20), x INT, u INT UNIQUE)`,
      `GRANT SELECT, INSERT, UPDATE, DELETE ON ${T} TO w_rs_def`, `CREATE POLICY own ON ${T} USING (owner = 'ann')`,
      `CREATE DEFINER = w_rs_def VIEW ${DB}.wv AS SELECT id, owner AS o, x AS y FROM ${T} WHERE x < 10 WITH CHECK OPTION`, `GRANT SELECT, INSERT, UPDATE, DELETE ON ${DB}.wv TO w_rs_view`);
    const fresh = async (on) => { await R(`ALTER TABLE ${T} DISABLE ROW SECURITY`, `DELETE FROM ${T}`, `INSERT INTO ${T} VALUES (1,'ann',1,1),(2,'bob',2,2),(3,'ann',50,3),(4,'bob',4,4)`); if (on) await R(`ALTER TABLE ${T} ENABLE ROW SECURITY`); };
    const v = await open('w_rs_view', 'p');
    await fresh(true);
    is('through a view: SELECT', await col(v, 'SELECT id FROM wv'), [1]);
    is('the table itself', await err(v.query('SELECT id FROM w')), 1142);
    await v.query('UPDATE wv SET y = y + 1'); is('UPDATE', await rows(), ['1:ann:2', '2:bob:2', '3:ann:50', '4:bob:4']);
    is('UPDATE out of the view', await err(v.query('UPDATE wv SET y = 10')), 1369);
    is('UPDATE out of the policy', await err(v.query("UPDATE wv SET o = 'bob'")) !== 0, true);
    is('INSERT', [await err(v.query("INSERT INTO wv VALUES (5, 'ann', 5)")), await err(v.query("INSERT INTO wv VALUES (6, 'bob', 5)")) !== 0, await err(v.query("INSERT INTO wv VALUES (7, 'ann', 70)"))], [0, true, 1369]);
    for (const q of ["REPLACE INTO wv VALUES (2, 'ann', 5)", "INSERT INTO wv VALUES (2, 'ann', 5) ON DUPLICATE KEY UPDATE y = 9"]) is(q, await err(v.query(q)) !== 0, true);
    await v.query('DELETE FROM wv'); is('DELETE', await rows(), ['2:bob:2', '3:ann:50', '4:bob:4']);
    await R(`REVOKE UPDATE ON ${T} FROM w_rs_def`); is('the definer may not', await err(v.query('UPDATE wv SET y = 1')), 1356);
    await R(`GRANT UPDATE (x) ON ${T} TO w_rs_def`); is('only a column', [await err(v.query('UPDATE wv SET y = 1')), await err(v.query("UPDATE wv SET o = 'ann'"))], [0, 1356]);
    await R(`REVOKE UPDATE (x) ON ${T} FROM w_rs_def`, `GRANT UPDATE ON ${T} TO w_rs_def`);
    for (const level of ['REPEATABLE READ', 'READ COMMITTED', 'SERIALIZABLE']) {
      const say = (w) => `${level}, through a view: ${w}`;
      const go = async (on) => { await v.query('ROLLBACK'); await fresh(on); await v.query(`SET TRANSACTION ISOLATION LEVEL ${level}`); await v.query('BEGIN'); await col(v, 'SELECT id FROM wv'); await v.query('UPDATE wv SET y = 7'); };
      await go(false); await v.query('COMMIT'); is(say('nothing changed'), await rows(), ['1:ann:7', '2:bob:7', '3:ann:50', '4:bob:7']);
      await go(false); await R(`CREATE OR REPLACE VIEW ${DB}.unused AS SELECT 1 AS a`); is(say('another view made'), await err(v.query('COMMIT')), 0);
      await go(false); await R(`ALTER TABLE ${T} ENABLE ROW SECURITY`); is(say('a policy since'), [await col(v, 'SELECT id FROM wv'), await err(v.query('COMMIT')), (await rows())[1]], [[1], 1213, '2:bob:2']);
      await go(true); await R(`REVOKE UPDATE ON ${DB}.wv FROM w_rs_view`); is(say('its own right gone'), [await err(v.query('UPDATE wv SET y = 8')), await err(v.query('COMMIT')), (await rows())[0]], [1142, 1213, '1:ann:1']); await R(`GRANT UPDATE ON ${DB}.wv TO w_rs_view`);
      await go(true); await R(`REVOKE UPDATE ON ${T} FROM w_rs_def`); is(say("the definer's gone"), [await err(v.query('UPDATE wv SET y = 8')), await err(v.query('COMMIT')), (await rows())[0]], [1356, 1213, '1:ann:1']); await R(`GRANT UPDATE ON ${T} TO w_rs_def`);
      // A unique value another gave up and this one took: two rows have it,
      // for who may see both (P245); a hidden one stays hidden.
      for (const [own, hid] of [["'ann'", false], ["'bob'", true]]) {
        await p.query('ROLLBACK'); await R(`ALTER TABLE ${T} DISABLE ROW SECURITY`, `DELETE FROM ${T}`, `INSERT INTO ${T} VALUES (1,${own},1,7),(2,'ann',2,8)`, `ALTER TABLE ${T} ENABLE ROW SECURITY`);
        await p.query(`SET TRANSACTION ISOLATION LEVEL ${level}`); await p.query('BEGIN'); await col(p, 'SELECT id FROM w'); await R(`UPDATE ${T} SET u = 9 WHERE id = 1`); await p.query('UPDATE w SET u = 7 WHERE id = 2');
        const one = await col(p, 'SELECT id FROM w WHERE u = 7 ORDER BY id'), all = await col(p, 'SELECT id FROM w WHERE u + 0 = 7 ORDER BY id'), n = await col(p, 'SELECT COUNT(*) FROM w FORCE INDEX (u) WHERE u > 0');
        is(say(`a unique value of ${own}`), [one, n], [level === 'REPEATABLE READ' && !hid ? [1, 2] : [2], [hid ? 1 : 2]]); is(say('by the index as without'), one, all);
        await p.query('ROLLBACK');
      }
    }
    // Two accounts ask the same at the same time: each its own answer.
    await fresh(true); await R(`GRANT SELECT ON ${T} TO w_rs_view`, `DROP POLICY own ON ${T}`, `CREATE POLICY a ON ${T} TO w_rs_view USING (owner = 'ann')`, `CREATE POLICY b ON ${T} TO w_rs_plain USING (owner = 'bob')`);
    for (const q of ['SELECT id FROM w WHERE id IN (SELECT id FROM w) ORDER BY id', 'SELECT id FROM (SELECT id FROM w) a WHERE id IN (SELECT id FROM (SELECT id FROM w) a) ORDER BY id', 'WITH a AS (SELECT id FROM w) SELECT x.id FROM a x JOIN a y ON y.id = x.id ORDER BY 1', 'SELECT o.id FROM w o WHERE EXISTS (SELECT 1 FROM w i WHERE i.x = o.x) ORDER BY o.id']) {
      const got = await Promise.all(Array.from({ length: 40 }, (_, i) => col(i % 2 ? v : p, q)));
      is(q, got.every((g, i) => JSON.stringify(g) === (i % 2 ? '[1,3]' : '[2,4]')), true);
    }
    await v.end(); await R('DROP USER w_rs_view, w_rs_def');
  }

  // --- the secret of a mapping, whatever else was granted
  {
    await R("DROP USER IF EXISTS w_rs_all", "CREATE USER w_rs_all IDENTIFIED BY 'p'", 'GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, DROP, ALTER, INDEX, REFERENCES ON *.* TO w_rs_all WITH GRANT OPTION');
    const all = await open('w_rs_all', 'p');
    is('users can be read', await err(all.query('SELECT user FROM nadb_system.users')), 0);
    for (const q of ['SELECT * FROM nadb_system.token_mappings', 'TABLE nadb_system.token_mappings', `CREATE TABLE ${DB}.stolen AS TABLE nadb_system.token_mappings`, `CREATE VIEW ${DB}.stolen AS SELECT * FROM nadb_system.token_mappings`, `RENAME TABLE nadb_system.token_mappings TO ${DB}.stolen`,
      'SHOW CREATE TABLE nadb_system.token_mappings', "UPDATE nadb_system.token_mappings SET key_text = 'x'", 'DELETE FROM nadb_system.token_mappings', 'EXPLAIN SELECT * FROM nadb_system.token_mappings', 'SHOW COLUMNS FROM nadb_system.token_mappings', 'GRANT SELECT ON nadb_system.token_mappings TO w_rs_plain']) is(q, await err(all.query(q)), 1142);
    is('not in the lists', JSON.stringify([(await all.query('SHOW TABLES FROM nadb_system'))[0], (await all.query("SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'nadb_system'"))[0]]).includes('token_mappings'), false);
    await all.end();
  }

  // --- names in policies go with their account
  {
    const pol = async () => (await root.query({ sql: `SHOW POLICIES ON ${DB}.d`, rowsAsArray: true }))[0].map((r) => [r[2], r[5]]);
    await R('DROP USER IF EXISTS w_rs_gone', "CREATE USER w_rs_gone IDENTIFIED BY 'p'", `CREATE TABLE ${DB}.d (id INT PRIMARY KEY)`, `INSERT INTO ${DB}.d VALUES (1)`, `ALTER TABLE ${DB}.d ENABLE ROW SECURITY`, `CREATE POLICY a ON ${DB}.d TO w_rs_gone USING (TRUE)`, `CREATE POLICY b ON ${DB}.d TO w_rs_gone, w_rs_admin USING (TRUE)`,
      'DROP USER w_rs_gone', "CREATE USER w_rs_gone IDENTIFIED BY 'p'", `GRANT SELECT ON ${DB}.* TO w_rs_gone`);
    is('out of the policies', await pol(), [['b', '`w_rs_admin`@`%`']]);
    is('a new one of that name', await col(await open('w_rs_gone', 'p'), 'SELECT id FROM d'), []);
    await R("CREATE TOKEN MAPPING w_rs_m ISSUER 'z' AUDIENCE 'z' ALGORITHM HS256 KEY '0123456789012345678901234567890123' ROLE w_rs_no");
    is('the role of a mapping', await err(root.query('DROP ROLE w_rs_no')), 3628);
    await R('DROP TOKEN MAPPING w_rs_m', 'DROP USER w_rs_gone, w_rs_all');
  }

  // --- a large table against the same with only the allowed rows
  if (ROWS) {
    const def = '(id INT PRIMARY KEY, owner VARCHAR(20) COLLATE utf8mb4_bin, grp INT, n INT, s VARCHAR(30), at DATETIME, KEY ko (owner, n), KEY kg (grp), KEY ks (s))';
    await R(`CREATE TABLE ${DB}.big ${def}`, `CREATE TABLE ${DB}.few ${def}`, `CREATE TABLE ${DB}.wide ${def}`);
    for (let i = 0; i < ROWS; i += 5000) {
      const v = Array.from({ length: Math.min(5000, ROWS - i) }, (_, k) => { const id = i + k, h = (id * 7919) % 1000003; return `(${id},'u${h % 10}',${h % 7},${h % 501},'s${h % 97}','2026-01-01 00:00:00' + INTERVAL ${h % 90} DAY)`; });
      await R(`INSERT INTO ${DB}.big VALUES ${v}`);
    }
    await R(`INSERT INTO ${DB}.wide SELECT * FROM ${DB}.big`);
    await R(`INSERT INTO ${DB}.few SELECT * FROM ${DB}.big WHERE owner = 'u3'`);
    for (const t of ['big', 'wide']) await R(`ALTER TABLE ${DB}.${t} ENABLE ROW SECURITY`);
    await R(`CREATE POLICY own ON ${DB}.big USING (owner = session('user_id'))`, `CREATE POLICY own ON ${DB}.wide USING (owner = session('user_id') OR n = 1000)`);
    const u3 = token({ sub: 'u3' });
    for (const q of [
      'SELECT COUNT(*) FROM $', 'SELECT COUNT(*), SUM(n), MIN(s), MAX(at) FROM $', 'SELECT MIN(id), MAX(id) FROM $', 'SELECT MAX(n) FROM $', 'SELECT * FROM $ ORDER BY id LIMIT 20',
      'SELECT id FROM $ ORDER BY s DESC, id LIMIT 15 OFFSET 40', 'SELECT grp, COUNT(*), SUM(n) FROM $ GROUP BY grp ORDER BY grp', 'SELECT s, MIN(id), MAX(n) FROM $ GROUP BY s ORDER BY s', 'SELECT DISTINCT n FROM $ WHERE n < 50 ORDER BY n',
      'SELECT id FROM $ WHERE grp = 3 AND n > 250 ORDER BY id', "SELECT COUNT(*) FROM $ WHERE s = 's5'", 'SELECT a.id, b.id FROM $ a JOIN $ b ON b.n = a.n AND b.id < 2000 WHERE a.id < 3000 ORDER BY 1, 2',
      'SELECT COUNT(*) FROM open x LEFT JOIN $ a ON a.id > x.id', 'SELECT COUNT(*) FROM $ WHERE id IN (SELECT id FROM $ WHERE n < 100)', 'SELECT n, COUNT(*) c FROM (SELECT * FROM $ WHERE grp < 5) z GROUP BY n ORDER BY c DESC, n LIMIT 10',
      'SELECT id FROM $ WHERE id BETWEEN 100 AND 400 ORDER BY id DESC', 'SELECT COUNT(DISTINCT owner) FROM $', "SELECT id FROM $ WHERE owner = 'u4'", 'SELECT id, RANK() OVER (ORDER BY n, id) r FROM $ ORDER BY r LIMIT 10', 'SELECT id FROM $ UNION SELECT n FROM $ ORDER BY 1 LIMIT 30',
    ]) {
      const get = async (x, t, tok) => (await x.query({ sql: (tok ? hint(tok) : '') + q.replaceAll('$', t), rowsAsArray: true }))[0];
      const want = await get(root, `${DB}.few`).catch(async () => get(p, 'few'));
      is(`big: ${q}`, await get(c, 'big', u3), await get(p, 'few')); is(`wide: ${q}`, await get(c, 'wide', u3), await get(p, 'few')); void want;
    }
    // Speed: the policy against the same condition written out.
    const time = async (x, q, n = 40) => { const t = []; for (let i = 0; i < n; i++) { const a = process.hrtime.bigint(); await x.query(q); t.push(Number(process.hrtime.bigint() - a) / 1e6); } t.sort((a, b) => a - b); return t[n >> 1].toFixed(2); };
    const free = await open('w_rs_free', 'p');
    for (const q of ['SELECT * FROM $ WHERE id = 4711 AND #', 'SELECT SUM(id) FROM $ WHERE #', 'SELECT * FROM $ WHERE # ORDER BY id LIMIT 20', 'SELECT COUNT(*) FROM $ WHERE #', 'SELECT grp, COUNT(*) FROM $ WHERE # GROUP BY grp']) {
      for (const [t, cond] of [['big', "owner = 'u3'"], ['wide', "(owner = 'u3' OR n = 1000)"]]) {
        const by = q.replace('$', t), hand = by.replace('#', cond), pol = by.replace(' AND #', '').replace('WHERE # ', '').replace(' WHERE #', '');
        console.log(`  ms by hand ${await time(free, hand)}  by hand, table under policies ${await time(free, hand + ' ')}  policy ${await time(c, hint(u3) + pol)}   ${t}: ${pol}`);
      }
    }
  }
  // --- what follows an account, and a table
  await R('DROP USER w_rs_free', "CREATE USER w_rs_free IDENTIFIED BY 'p'", `GRANT SELECT ON ${DB}.* TO w_rs_free`);
  is('BYPASS is gone with the account', await ids(await open('w_rs_free', 'p')), []);
  await R(`RENAME TABLE ${DB}.t TO ${DB}.t2`);
  is('renamed', [await col(c, `${hint(ann)}SELECT id FROM t2 ORDER BY id`), await err(c.query('SELECT * FROM t2'))], [[1, 3], 1227]);
  is('a column in use', await err(R(`ALTER TABLE ${DB}.t2 DROP COLUMN owner`)), 3959);
  await R(`CREATE VIEW ${DB}.v AS SELECT id FROM ${DB}.t2`);
  is('a view of an administrator', await col(c, `${hint(ann)}SELECT id FROM v ORDER BY id`), [1, 3]);
  await R(`DROP TABLE ${DB}.t2`, `CREATE TABLE ${DB}.t2 (id INT PRIMARY KEY)`, `INSERT INTO ${DB}.t2 VALUES (5)`);
  is('dropped and made again', await col(p, 'SELECT id FROM t2'), [5]);
  await clean();
  console.log(`${passed} ok, ${failed} failed`);
  process.exit(failed ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
