// What nadb's MySQL protocol and SQL can do, measured.
//
// Two lists: things applications do through mysql2 and Sequelize (below),
// each pass or fail with the reason, and the features of MySQL (features.js),
// each the same answer, a different answer, or refused. With --against (a
// real MySQL) every check must also give the result MySQL gives.
// The percentages are what these lists measured, nothing more: what is not on
// them is not covered.

const mysql = require('mysql2/promise');
const { Sequelize, DataTypes, Op } = require('sequelize');
const { parse, address } = require('./lib/args');
const { probe, coverage } = require('./lib/probe');
const { makeDatabase } = require('./lib/server');

const usage = `node check.js [HOST:PORT] [options]      (default 127.0.0.1:3306)

  --against HOST:PORT  a MySQL to compare with; --user U and MYSQL_PWD for it
  --db NAME            the database to work in, on both (default compat)
  --only drivers|features
  --coverage           what MySQL's own help names and features.js does not
  --json FILE          write the report; ../ui/compat.json shows it in the console

NADB_USER and NADB_PWD: the account on nadb (default root without a password).`;
const { words, opt, stop } = parse(process.argv.slice(2), { values: ['db', 'json', 'against', 'user', 'only'], flags: ['coverage'], usage });
if (words.length > 1) stop('One address is enough; MySQL goes after --against.');
if (opt.only && !['drivers', 'features'].includes(opt.only)) stop('--only takes drivers or features');
const target = words[0] || '127.0.0.1:3306';
const dbName = opt.db || 'compat';
const mineAt = address(target, process.env.NADB_USER, process.env.NADB_PWD);
const refAt = opt.against ? address(opt.against, opt.user, process.env.MYSQL_PWD) : null;

// Each check returns a plain value (compared with MySQL when --against is
// given) or throws. `expect` checks the value on its own.
const checks = [];
const check = (group, name, fn, expect) => checks.push({ group, name, fn, expect });
const eq = (want) => (got) => JSON.stringify(got) === JSON.stringify(want) || `expected ${JSON.stringify(want)}, got ${JSON.stringify(got)}`;

// ---------- mysql2 ----------
check('mysql2', 'connect and SELECT 1', async ({ c }) => (await c.query('SELECT 1 AS one'))[0], eq([{ one: 1 }]));
check('mysql2', 'CREATE TABLE', async ({ c }) => {
  await c.query('DROP TABLE IF EXISTS m_items');
  const [r] = await c.query(`CREATE TABLE m_items (
    id INT NOT NULL AUTO_INCREMENT, sku VARCHAR(40) NOT NULL, qty INT NOT NULL DEFAULT 0,
    price DECIMAL(10,2), note TEXT, made DATETIME(3), data JSON, raw VARBINARY(16), big BIGINT UNSIGNED,
    PRIMARY KEY (id), UNIQUE KEY u_sku (sku), KEY k_qty (qty))`);
  return r.affectedRows;
}, eq(0));
check('mysql2', 'INSERT reports insertId and affectedRows', async ({ c }) => {
  const [r] = await c.query("INSERT INTO m_items (sku, qty, price, note) VALUES ('a', 1, 9.99, 'first'), ('b', 2, 0.50, NULL)");
  return [r.affectedRows, r.insertId];
}, eq([2, 1]));
check('mysql2', 'execute() with parameters (prepared statement)', async ({ c }) => {
  const [r] = await c.execute('INSERT INTO m_items (sku, qty, price, made) VALUES (?, ?, ?, ?)', ['c', 3, '12.34', new Date(Date.UTC(2026, 0, 2, 3, 4, 5, 678))]);
  return [r.affectedRows, r.insertId];
}, eq([1, 3]));
check('mysql2', 'execute() SELECT: number, decimal string, Date, null', async ({ c }) => {
  const [rows] = await c.execute('SELECT id, qty, price, made, note FROM m_items WHERE sku = ?', ['c']);
  const r = rows[0];
  return [typeof r.id, r.qty, r.price, r.made instanceof Date ? r.made.toISOString() : r.made, r.note];
}, eq(['number', 3, '12.34', '2026-01-02T03:04:05.678Z', null]));
check('mysql2', 'query() with ? escaping (quotes, backslashes)', async ({ c }) => {
  await c.query('UPDATE m_items SET note = ? WHERE sku = ?', ["it's \\ \"quoted\"", 'b']);
  return (await c.query('SELECT note FROM m_items WHERE sku = ?', ['b']))[0][0].note;
}, eq("it's \\ \"quoted\""));
check('mysql2', 'UPDATE affectedRows and changedRows', async ({ c }) => {
  const [r] = await c.query('UPDATE m_items SET qty = 5 WHERE qty >= 2');
  const [r2] = await c.query('UPDATE m_items SET qty = 5 WHERE qty >= 2');
  return [r.affectedRows, r.changedRows, r2.affectedRows, r2.changedRows];
}, eq([2, 2, 2, 0]));
check('mysql2', 'duplicate key: ER_DUP_ENTRY 1062', async ({ c }) => {
  try { await c.query("INSERT INTO m_items (sku) VALUES ('a')"); return 'no error'; } catch (e) { return [e.code, e.errno, /Duplicate entry 'a' for key/.test(e.message)]; }
}, eq(['ER_DUP_ENTRY', 1062, true]));
check('mysql2', 'unknown table: ER_NO_SUCH_TABLE 1146', async ({ c }) => {
  try { await c.query('SELECT * FROM no_such_table'); return 'no error'; } catch (e) { return [e.code, e.errno]; }
}, eq(['ER_NO_SUCH_TABLE', 1146]));
check('mysql2', 'syntax error: ER_PARSE_ERROR 1064', async ({ c }) => {
  try { await c.query('SELEC 1'); return 'no error'; } catch (e) { return [e.code, e.errno]; }
}, eq(['ER_PARSE_ERROR', 1064]));
check('mysql2', 'unknown column: ER_BAD_FIELD_ERROR 1054', async ({ c }) => {
  try { await c.query('SELECT nope FROM m_items'); return 'no error'; } catch (e) { return [e.code, e.errno]; }
}, eq(['ER_BAD_FIELD_ERROR', 1054]));
check('mysql2', 'NOT NULL violation: ER_BAD_NULL_ERROR 1048', async ({ c }) => {
  try { await c.execute('INSERT INTO m_items (sku, qty) VALUES (?, ?)', ['n', null]); return 'no error'; } catch (e) { return [e.code, e.errno]; }
}, eq(['ER_BAD_NULL_ERROR', 1048]));
check('mysql2', 'multiple statements in one query', async ({ m }) => {
  const [res] = await m.query('SELECT 1 AS a; SELECT 2 AS b');
  return res;
}, eq([[{ a: 1 }], [{ b: 2 }]]));
check('mysql2', 'binary data round trip (Buffer)', async ({ c }) => {
  const buf = Buffer.from([0, 1, 2, 250, 255, 39, 92]);
  await c.execute('UPDATE m_items SET raw = ? WHERE sku = ?', [buf, 'a']);
  const [rows] = await c.query("SELECT raw FROM m_items WHERE sku = 'a'");
  return Buffer.isBuffer(rows[0].raw) && rows[0].raw.equals(buf);
}, eq(true));
check('mysql2', 'a Buffer as a parameter outside a binary column is a text', async ({ c }) => {
  const [[r]] = await c.execute('SELECT ? AS a, ? = ? AS b, HEX(?) AS c', [Buffer.from('abc'), Buffer.from('ab'), 'AB', Buffer.from([0, 1, 255])]);
  return [r.a, r.b, r.c];
}, eq(['abc', 1, '0001FF']));
check('mysql2', 'foreign keys: ER_NO_REFERENCED_ROW_2 1452 and ER_ROW_IS_REFERENCED_2 1451', async ({ c }) => {
  await c.query('DROP TABLE IF EXISTS m_child');
  await c.query('DROP TABLE IF EXISTS m_parent');
  await c.query('CREATE TABLE m_parent (id INT PRIMARY KEY)');
  await c.query('CREATE TABLE m_child (id INT PRIMARY KEY, p INT, KEY kp (p), CONSTRAINT fk_p FOREIGN KEY (p) REFERENCES m_parent (id))');
  await c.query('INSERT INTO m_parent VALUES (1)');
  await c.query('INSERT INTO m_child VALUES (1, 1)');
  const codes = [];
  try { await c.query('INSERT INTO m_child VALUES (2, 999)'); codes.push('no error'); } catch (e) { codes.push(e.errno); }
  try { await c.query('DELETE FROM m_parent WHERE id = 1'); codes.push('no error'); } catch (e) { codes.push(e.errno); }
  return codes;
}, eq([1452, 1451]));
check('mysql2', 'reset() rolls back an open transaction', async ({ c, open }) => {
  const b = await open();
  try {
    await c.query('DROP TABLE IF EXISTS m_reset');
    await c.query('CREATE TABLE m_reset (id INT PRIMARY KEY, v INT)');
    await c.beginTransaction();
    await c.query('INSERT INTO m_reset VALUES (1, 11)');
    await c.reset();
    const [own] = await c.query('SELECT * FROM m_reset');
    await c.query('COMMIT').catch(() => {});
    const [other] = await b.query('SELECT * FROM m_reset');
    return [own.length, other.length];
  } finally { await b.end(); }
}, eq([0, 0]));
check('mysql2', 'JSON column comes back parsed', async ({ c }) => {
  await c.query(`UPDATE m_items SET data = '{"k":[1,2],"s":"x"}' WHERE sku = 'a'`);
  return (await c.query("SELECT data FROM m_items WHERE sku = 'a'"))[0][0].data;
}, eq({ k: [1, 2], s: 'x' }));
check('mysql2', 'BIGINT UNSIGNED above 2^53 (supportBigNumbers)', async ({ big }) => {
  await big.query("UPDATE m_items SET big = 18446744073709551615 WHERE sku = 'a'");
  return (await big.query("SELECT big FROM m_items WHERE sku = 'a'"))[0][0].big;
}, eq('18446744073709551615'));
check('mysql2', 'utf8mb4 text (emoji, accents)', async ({ c }) => {
  await c.execute('UPDATE m_items SET note = ? WHERE sku = ?', ['héllo ☀️ 🌍', 'a']);
  return (await c.execute('SELECT note FROM m_items WHERE sku = ?', ['a']))[0][0].note;
}, eq('héllo ☀️ 🌍'));
check('mysql2', 'pool: 20 queries in parallel', async ({ pool }) => {
  const r = await Promise.all(Array.from({ length: 20 }, (_, i) => pool.query('SELECT ? AS n', [i])));
  return r.map(([rows]) => rows[0].n).reduce((a, b) => a + b, 0);
}, eq(190));
check('mysql2', 'LAST_INSERT_ID() after an insert', async ({ c }) => {
  await c.query("INSERT INTO m_items (sku) VALUES ('lid')");
  return (await c.query("SELECT id = LAST_INSERT_ID() AS same FROM m_items WHERE sku = 'lid'"))[0][0].same;
}, eq(1)); // (Which number: MySQL uses one up for a refused insert, see features.js.)
check('mysql2', 'EXPLAIN: columns and a key look-up', async ({ c }) => {
  const [r, f] = await c.query("EXPLAIN SELECT note FROM m_items WHERE sku = 'a'");
  return [f.map((x) => x.name).join(), r.length, r[0].id, r[0].select_type, r[0].type, r[0].key, r[0].key_len, r[0].ref, r[0].rows, r[0].Extra];
}, eq(['id,select_type,table,partitions,type,possible_keys,key,key_len,ref,rows,filtered,Extra', 1, 1, 'SIMPLE', 'const', 'u_sku', '162', 'const', 1, null]));
check('mysql2', 'SHOW TABLE STATUS LIKE and WHERE', async ({ c }) => {
  const [a] = await c.query("SHOW TABLE STATUS LIKE 'm\\_item%'");
  const [b] = await c.query("SHOW TABLE STATUS WHERE Name = 'm_items'");
  return [a.map((r) => r.Name), b.map((r) => r.Name), Object.keys(b[0]).join()];
}, eq([['m_items'], ['m_items'], 'Name,Engine,Version,Row_format,Rows,Avg_row_length,Data_length,Max_data_length,Index_length,Data_free,Auto_increment,Create_time,Update_time,Check_time,Collation,Checksum,Create_options,Comment']));
check('mysql2', 'SHOW PROCESSLIST: this connection', async ({ c }) => {
  const mine = (await c.query('SHOW PROCESSLIST'))[0].find((r) => r.Id === c.threadId);
  const [i] = await c.query('SELECT COMMAND, INFO FROM information_schema.PROCESSLIST WHERE ID = CONNECTION_ID()');
  return [Object.keys(mine).join(), mine.Command, mine.Info, i];
}, eq(['Id,User,Host,db,Command,Time,State,Info', 'Query', 'SHOW PROCESSLIST', [{ COMMAND: 'Query', INFO: 'SELECT COMMAND, INFO FROM information_schema.PROCESSLIST WHERE ID = CONNECTION_ID()' }]]));
check('mysql2', 'SHOW TABLES and DESCRIBE', async ({ c }) => {
  const [t] = await c.query('SHOW TABLES');
  const [d] = await c.query('DESCRIBE m_items');
  return [t.some((r) => Object.values(r)[0] === 'm_items'), d.length, d[0].Field, d[0].Key, d[0].Extra];
}, eq([true, 9, 'id', 'PRI', 'auto_increment']));
check('mysql2', 'BEGIN / COMMIT', async ({ c }) => {
  await c.beginTransaction();
  await c.query("INSERT INTO m_items (sku) VALUES ('tx1')");
  await c.commit();
  return (await c.query("SELECT COUNT(*) AS n FROM m_items WHERE sku = 'tx1'"))[0][0].n;
}, eq(1));
check('mysql2', 'ROLLBACK undoes the transaction', async ({ c }) => {
  await c.beginTransaction();
  await c.query("INSERT INTO m_items (sku) VALUES ('tx2')");
  try { await c.rollback(); } catch (e) { /* counted below */ }
  return (await c.query("SELECT COUNT(*) AS n FROM m_items WHERE sku = 'tx2'"))[0][0].n;
}, eq(0));
check('mysql2', 'transaction sees its own writes; others do not until COMMIT', async ({ c, pool }) => {
  await c.beginTransaction();
  await c.query("INSERT INTO m_items (sku, qty) VALUES ('tx3', 7)");
  const inside = (await c.query("SELECT qty FROM m_items WHERE sku = 'tx3'"))[0].length;
  const outside = (await pool.query("SELECT qty FROM m_items WHERE sku = 'tx3'"))[0].length;
  await c.commit();
  const after = (await pool.query("SELECT qty FROM m_items WHERE sku = 'tx3'"))[0].length;
  await c.query("DELETE FROM m_items WHERE sku = 'tx3'");
  return [inside, outside, after];
}, eq([1, 0, 1]));
check('mysql2', 'a transaction that begins with a write sees what is there at its first SELECT', async ({ c, pool }) => {
  await c.query("DELETE FROM m_items WHERE sku LIKE 'snap%'");
  await c.query("INSERT INTO m_items (sku, qty) VALUES ('snap1', 1)");
  // (nadb looks at the connection's account again about now: not in the transaction.)
  await new Promise((r) => setTimeout(r, 1200));
  await c.beginTransaction();
  await c.query("UPDATE m_items SET qty = 9 WHERE sku = 'snap1'");
  await pool.query("INSERT INTO m_items (sku, qty) VALUES ('snap2', 2)");
  const count = async () => (await c.query("SELECT COUNT(*) AS n FROM m_items WHERE sku LIKE 'snap%'"))[0][0].n;
  const n = await count();
  await c.commit();
  await c.query("DELETE FROM m_items WHERE sku LIKE 'snap%'");
  return n;
}, eq(2));
check('mysql2', 'no lost updates: 10 concurrent read-modify-write transactions', async ({ pool }) => {
  await pool.query('DROP TABLE IF EXISTS m_counter');
  await pool.query('CREATE TABLE m_counter (id INT PRIMARY KEY, n INT NOT NULL)');
  await pool.query('INSERT INTO m_counter VALUES (1, 0)');
  const one = async () => {
    for (let attempt = 0; attempt < 50; attempt++) {
      const conn = await pool.getConnection();
      try {
        await conn.beginTransaction();
        const [[row]] = await conn.query('SELECT n FROM m_counter WHERE id = 1 FOR UPDATE');
        await conn.query('UPDATE m_counter SET n = ? WHERE id = 1', [row.n + 1]);
        await conn.commit();
        return;
      } catch (e) {
        await conn.rollback().catch(() => {});
        if (e.errno !== 1213 && e.errno !== 1205) throw e;
      } finally { conn.release(); }
    }
    throw new Error('gave up after 50 tries');
  };
  await Promise.all(Array.from({ length: 10 }, one));
  return (await pool.query('SELECT n FROM m_counter WHERE id = 1'))[0][0].n;
}, eq(10));
check('mysql2', 'execute() reuses a statement 200 times', async ({ c }) => {
  let sum = 0;
  for (let i = 0; i < 200; i++) sum += (await c.execute('SELECT ? + 1 AS n', [i]))[0][0].n;
  return sum;
}, eq(20100));
check('mysql2', 'GROUP BY with COUNT and ORDER BY', async ({ c }) => {
  return (await c.query("SELECT qty, COUNT(*) AS n FROM m_items WHERE sku <> 'tx2' GROUP BY qty ORDER BY qty"))[0];
}, eq([{ qty: 0, n: 2 }, { qty: 1, n: 1 }, { qty: 5, n: 2 }]));
check('mysql2', 'JOIN between two tables', async ({ c }) => {
  await c.query('DROP TABLE IF EXISTS m_tags');
  await c.query('CREATE TABLE m_tags (id INT NOT NULL AUTO_INCREMENT, item_id INT NOT NULL, tag VARCHAR(20), PRIMARY KEY (id), KEY k_item (item_id))');
  await c.query("INSERT INTO m_tags (item_id, tag) VALUES (1, 'x'), (1, 'y'), (3, 'z')");
  return (await c.query('SELECT i.sku, t.tag FROM m_items i JOIN m_tags t ON t.item_id = i.id ORDER BY t.id'))[0];
}, eq([{ sku: 'a', tag: 'x' }, { sku: 'a', tag: 'y' }, { sku: 'c', tag: 'z' }]));
check('mysql2', 'DELETE affectedRows', async ({ c }) => (await c.query("DELETE FROM m_items WHERE sku IN ('tx1', 'lid')"))[0].affectedRows, eq(2));
check('mysql2', 'information_schema.TABLES lookup', async ({ c }) => {
  const [rows] = await c.query("SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'm_items'");
  return rows.length;
}, eq(1));

check('mysql2', 'the statements around the rows of a mysqldump file', async ({ c }) => {
  await c.query('/*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */');
  await c.query('DROP TABLE IF EXISTS m_dump');
  await c.query('CREATE TABLE m_dump (id INT PRIMARY KEY)');
  await c.query('LOCK TABLES `m_dump` WRITE');
  await c.query('/*!40000 ALTER TABLE `m_dump` DISABLE KEYS */');
  await c.query('INSERT INTO `m_dump` VALUES (1),(2)');
  await c.query('/*!40000 ALTER TABLE `m_dump` ENABLE KEYS */');
  await c.query('UNLOCK TABLES');
  await c.query('/*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */');
  const [r] = await c.query('SELECT COUNT(*) AS n, @@foreign_key_checks AS fk FROM m_dump');
  return [Number(r[0].n), Number(r[0].fk)];
}, eq([2, 1]));

check('mysql2', 'LEFT JOIN of joins in brackets', async ({ c }) => {
  await c.query('DROP TABLE IF EXISTS m_ga'); await c.query('DROP TABLE IF EXISTS m_gb'); await c.query('DROP TABLE IF EXISTS m_gc');
  await c.query('CREATE TABLE m_ga (id INT PRIMARY KEY)'); await c.query('CREATE TABLE m_gb (id INT PRIMARY KEY, a INT)'); await c.query('CREATE TABLE m_gc (id INT PRIMARY KEY, b INT)');
  await c.query('INSERT INTO m_ga VALUES (1),(2)'); await c.query('INSERT INTO m_gb VALUES (1,1),(2,2)'); await c.query('INSERT INTO m_gc VALUES (1,1)');
  const [r] = await c.query('SELECT m_ga.id AS a, m_gb.id AS b, m_gc.id AS c FROM m_ga LEFT JOIN (m_gb INNER JOIN m_gc ON m_gc.b = m_gb.id) ON m_gb.a = m_ga.id ORDER BY m_ga.id');
  return r.map((x) => [x.a, x.b, x.c]);
}, eq([[1, 1, 1], [2, null, null]]));

// ---------- Sequelize ----------
let User, Post;
check('sequelize', 'authenticate()', async ({ s }) => { await s.authenticate(); return true; }, eq(true));
check('sequelize', 'define models and sync()', async ({ s }) => {
  User = s.define('User', {
    email: { type: DataTypes.STRING, allowNull: false, unique: true },
    name: DataTypes.STRING,
    age: DataTypes.INTEGER,
    score: { type: DataTypes.DECIMAL(8, 2), defaultValue: 0 },
    active: { type: DataTypes.BOOLEAN, defaultValue: true },
  }, { tableName: 's_users' });
  Post = s.define('Post', { title: DataTypes.STRING, views: { type: DataTypes.INTEGER, defaultValue: 0 } }, { tableName: 's_posts' });
  User.hasMany(Post, { foreignKey: 'userId' });
  Post.belongsTo(User, { foreignKey: 'userId' });
  await s.getQueryInterface().dropTable('s_posts');
  await s.getQueryInterface().dropTable('s_users');
  await s.sync();
  return true;
}, eq(true));
check('sequelize', 'create()', async () => {
  const u = await User.create({ email: 'ann@example.test', name: 'Ann', age: 30 });
  return [u.id, u.name, u.createdAt instanceof Date, u.active];
}, eq([1, 'Ann', true, true]));
check('sequelize', 'bulkCreate()', async () => {
  const r = await User.bulkCreate([{ email: 'bob@example.test', name: 'Bob', age: 25 }, { email: 'cy@example.test', name: 'Cy', age: 41 }, { email: 'di@example.test', name: 'Di', age: 30 }]);
  return r.length;
}, eq(3));
check('sequelize', 'findAll() with where, order, limit', async () => {
  const r = await User.findAll({ where: { age: 30 }, order: [['name', 'DESC']], limit: 5 });
  return r.map((u) => u.name);
}, eq(['Di', 'Ann']));
check('sequelize', 'findByPk() and findOne()', async () => {
  const a = await User.findByPk(2);
  const b = await User.findOne({ where: { email: 'cy@example.test' } });
  return [a.name, b.name, typeof b.score];
}, eq(['Bob', 'Cy', 'string']));
check('sequelize', 'count()', async () => User.count({ where: { age: { [Op.gte]: 30 } } }), eq(3));
check('sequelize', 'operators: in, like, gt, between, or', async () => {
  const r = await User.findAll({ where: { [Op.or]: [{ name: { [Op.in]: ['Ann', 'Bob'] } }, { email: { [Op.like]: 'cy%' } }], age: { [Op.between]: [20, 50] } }, order: [['id', 'ASC']] });
  return r.map((u) => u.id);
}, eq([1, 2, 3]));
check('sequelize', 'update()', async () => (await User.update({ age: 31 }, { where: { name: 'Ann' } }))[0], eq(1));
check('sequelize', 'instance save()', async () => {
  const u = await User.findByPk(4);
  u.name = 'Dee';
  await u.save();
  return (await User.findByPk(4)).name;
}, eq('Dee'));
check('sequelize', 'increment()', async () => {
  await User.increment('age', { by: 2, where: { id: 2 } });
  return (await User.findByPk(2)).age;
}, eq(27));
check('sequelize', 'unique violation → UniqueConstraintError', async () => {
  try { await User.create({ email: 'ann@example.test' }); return 'no error'; } catch (e) { return [e.name, e.fields && Object.keys(e.fields).length > 0]; }
}, eq(['SequelizeUniqueConstraintError', true]));
check('sequelize', 'associations: include (LEFT OUTER JOIN)', async () => {
  await Post.bulkCreate([{ title: 'p1', userId: 1 }, { title: 'p2', userId: 1 }, { title: 'p3', userId: 2 }]);
  const r = await User.findAll({ include: Post, order: [['id', 'ASC'], [Post, 'id', 'ASC']] });
  return r.map((u) => [u.name, u.Posts.map((p) => p.title)]);
}, eq([['Ann', ['p1', 'p2']], ['Bob', ['p3']], ['Cy', []], ['Dee', []]]));
check('sequelize', 'findAndCountAll() with offset', async () => {
  const r = await User.findAndCountAll({ order: [['id', 'ASC']], offset: 1, limit: 2 });
  return [r.count, r.rows.map((u) => u.id)];
}, eq([4, [2, 3]]));
check('sequelize', 'aggregates: max(), sum()', async () => [await User.max('age'), Number(await User.sum('age'))], eq([41, 129]));
check('sequelize', 'GROUP BY via attributes + fn', async ({ s }) => {
  const r = await Post.findAll({ attributes: ['userId', [s.fn('COUNT', s.col('id')), 'n']], group: ['userId'], order: [['userId', 'ASC']], raw: true });
  return r.map((x) => [x.userId, Number(x.n)]);
}, eq([[1, 2], [2, 1]]));
check('sequelize', 'raw query with replacements', async ({ s }) => {
  const [rows] = await s.query('SELECT name FROM s_users WHERE age > :a ORDER BY id', { replacements: { a: 30 } });
  return rows.map((r) => r.name);
}, eq(['Ann', 'Cy']));
check('sequelize', 'raw query with bind parameters', async ({ s }) => {
  const [rows] = await s.query('SELECT name FROM s_users WHERE id = $1', { bind: [3] });
  return rows.map((r) => r.name);
}, eq(['Cy']));
check('sequelize', 'destroy()', async () => Post.destroy({ where: { userId: 2 } }), eq(1));
check('sequelize', 'managed transaction (commit)', async ({ s }) => {
  await s.transaction(async (t) => { await User.create({ email: 'eve@example.test', name: 'Eve' }, { transaction: t }); });
  return User.count();
}, eq(5));
check('sequelize', 'managed transaction (rollback on error)', async ({ s }) => {
  try {
    await s.transaction(async (t) => { await User.create({ email: 'fay@example.test', name: 'Fay' }, { transaction: t }); throw new Error('stop'); });
  } catch (e) { /* expected */ }
  return User.count({ where: { name: 'Fay' } });
}, eq(0));
check('sequelize', 'upsert()', async () => {
  await User.upsert({ id: 2, email: 'bob@example.test', name: 'Robert' });
  return (await User.findByPk(2)).name;
}, eq('Robert'));
check('sequelize', 'sync({ alter: true })', async ({ s }) => {
  s.define('User', { email: DataTypes.STRING, nickname: DataTypes.STRING }, { tableName: 's_alter' });
  await s.sync({ alter: true });
  return true;
}, eq(true));

async function setup(ep) {
  const admin = await mysql.createConnection({ ...ep, database: undefined, multipleStatements: true });
  await admin.query(`CREATE DATABASE IF NOT EXISTS \`${dbName}\``);
  await admin.end();
  const c = await mysql.createConnection({ ...ep, timezone: 'Z' });
  const m = await mysql.createConnection({ ...ep, multipleStatements: true });
  const big = await mysql.createConnection({ ...ep, supportBigNumbers: true, bigNumberStrings: true });
  const pool = mysql.createPool({ ...ep, connectionLimit: 10 });
  const s = new Sequelize(ep.database, ep.user, ep.password, { host: ep.host, port: ep.port, dialect: 'mysql', logging: false, timezone: '+00:00' });
  const open = () => mysql.createConnection({ ...ep, timezone: 'Z' });
  return { c, m, big, pool, s, open, close: async () => { await c.end(); await m.end(); await big.end(); await pool.end(); await s.close(); } };
}

async function runAll(ep) {
  const ctx = await setup(ep);
  const out = [];
  for (const ch of checks) {
    const t0 = Date.now();
    let value, error;
    try {
      value = await Promise.race([ch.fn(ctx), new Promise((_, rej) => setTimeout(() => rej(new Error('timed out after 20 s')), 20000))]);
    } catch (e) { error = (e.original && e.original.message) || e.message; }
    out.push({ group: ch.group, name: ch.name, value, error, ms: Date.now() - t0 });
  }
  await ctx.close().catch(() => {});
  return out;
}

async function runDrivers() {
  const mine = await runAll({ ...mineAt, database: dbName });
  const ref = refAt ? await runAll({ ...refAt, database: dbName }) : null;
  return checks.map((ch, i) => {
    const r = mine[i];
    let pass, why;
    if (r.error) { pass = false; why = r.error; } else {
      const e = ch.expect(r.value);
      pass = e === true; why = pass ? '' : e;
    }
    let mysqlAgrees = null;
    if (ref) {
      const m = ref[i];
      mysqlAgrees = !m.error && !r.error && JSON.stringify(m.value) === JSON.stringify(r.value);
      if (pass && !mysqlAgrees) { pass = false; why = `MySQL gave ${m.error ? 'error: ' + m.error : JSON.stringify(m.value)}`; }
    }
    return { group: ch.group, name: ch.name, pass, why, ms: r.ms, mysql_agrees: mysqlAgrees };
  });
}

function printFeatures(list) {
  const kinds = refAt ? ['same', 'different', 'refused', 'never', 'not asked', 'no mysql'] : ['answered', 'refused'];
  const row = (title, of) => console.log(title.padEnd(26) + kinds.map((k) => String(of.filter((f) => f.status === k).length).padStart(11)).join(''));
  console.log(`\n${'MySQL features'.padEnd(26)}${kinds.map((k) => k.padStart(11)).join('')}`);
  for (const g of new Set(list.map((f) => f.group))) row(g, list.filter((f) => f.group === g));
  row('all', list);
  if (!refAt) console.log('Not compared with a MySQL (--against), so "answered" does not say that the answer is right.');
  for (const f of list) if (!['same', 'answered', 'not asked', 'never'].includes(f.status)) console.log(`  ${f.status.padEnd(10)} ${f.id.padEnd(5)} ${f.group}: ${f.name}\n${' '.repeat(19)}${f.sql}\n${' '.repeat(19)}${f.why}`);
}

(async () => {
  if (opt.coverage) {
    if (!refAt) stop('--coverage asks a MySQL: --against');
    const c = await coverage(refAt);
    console.log(`${c.topics} names in MySQL's help: ${c.lines} are in features.js`);
    for (const [why, n] of Object.entries(c.reasons)) console.log(`${String(n).padStart(5)} not: ${why}`);
    console.log(`${String(c.missing.length).padStart(5)} without a line or a reason${c.missing.length ? ': ' + c.missing.join(', ') : ''}`);
    process.exit(c.missing.length ? 1 : 0);
  }
  const results = opt.only === 'features' ? [] : await runDrivers();
  const groups = {};
  for (const r of results) {
    const g = (groups[r.group] ||= { passed: 0, total: 0 });
    g.total++; if (r.pass) g.passed++;
  }
  for (const [g, v] of Object.entries(groups)) {
    console.log(`${g.padEnd(10)} ${v.passed}/${v.total}  ${(100 * v.passed / v.total).toFixed(1)}%`);
  }
  for (const r of results) console.log(`  ${r.pass ? 'pass' : 'FAIL'}  ${r.group.padEnd(9)} ${r.name}${r.pass ? '' : '  — ' + r.why}`);

  const report = { at: new Date().toISOString(), target, compared_with_mysql: !!refAt, groups, results };
  if (opt.only !== 'drivers') {
    for (const at of [mineAt, refAt]) if (at) await makeDatabase(at, dbName);
    report.features = await probe(mineAt, refAt, dbName);
    printFeatures(report.features);
    // The console shows `results` by group. A feature is right only next to
    // MySQL's answer, so without one there is nothing to show there.
    const g = 'MySQL features', measured = report.features.filter((f) => refAt && !['no mysql', 'not asked', 'never'].includes(f.status));
    if (measured.length) {
      groups[g] = { passed: measured.filter((f) => f.status === 'same').length, total: measured.length };
      for (const f of measured) results.push({ group: g, name: `${f.group}: ${f.name}`, pass: f.status === 'same', why: f.status === 'same' ? '' : `${f.status}: ${f.why}`, ms: f.ms, mysql_agrees: f.status === 'same' });
    }
  }
  if (opt.json) require('fs').writeFileSync(opt.json, JSON.stringify(report, null, 2));
  process.exit(0);
})().catch((e) => { console.error('harness failed:', e.message); process.exit(2); });
