// node compat/databases.js MYSQL_PORT NADB_PORT [seed] [rounds]
// Two disposable local servers, root without a password. Each round owns
// both spellings of one new name. Test an empty name, then the same schema
// with dependent objects, then drop it while another session has it selected.
'use strict';
const assert = require('node:assert/strict');
const mysql = require('mysql2/promise');
const [my, nadb, seed = 1152, rounds = 12] = process.argv.slice(2).map(Number);
assert(my && nadb && my !== nadb && Number.isInteger(seed) && rounds > 0);
let state = seed >>> 0, checks = 0;
const pick = xs => {
  state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
  return xs[Math.floor(state / 2 ** 32 * xs.length)];
};
const connect = (port, database) => mysql.createConnection({ host: '127.0.0.1', port, database, user: 'root', rowsAsArray: true });

async function answer(c, sql) {
  try {
    const [r, fields] = await c.query(sql);
    return fields ? { names: fields.map(f => f.name), rows: r } : { affected: r.affectedRows, warnings: r.warningStatus };
  } catch (e) {
    if (!e.errno || e.fatal) throw e;
    return { error: e.errno, state: e.sqlState };
  }
}

async function run() {
  const roots = await Promise.all([my, nadb].map(p => connect(p)));
  async function compare(sql, pair = roots) {
    const [expected, got] = await Promise.all(pair.map(c => answer(c, sql)));
    assert.deepStrictEqual(got, expected, 'seed ' + seed + ' ' + sql + '\n' + JSON.stringify({ expected, got }));
    checks++;
    return expected;
  }
  try {
    assert.match((await roots[0].query('SELECT VERSION()'))[0][0][0], /^9\.7\.4\b/);
    const long = 'd'.repeat(65);
    await compare('USE ' + long);
    await compare('CREATE DATABASE ' + long);
    await compare('ALTER DATABASE ' + long + ' CHARACTER SET ascii');
    await compare('DROP DATABASE ' + long);
    await compare('SHOW CREATE DATABASE ' + long);
    await compare('CREATE DATABASE mysql');
    await compare('CREATE DATABASE IF NOT EXISTS mysql');
    await compare('CREATE DATABASE information_schema');
    for (let i = 0; i < rounds; ++i) {
      const name = 'dbtest' + (seed >>> 0) + 'x' + i + 'A', lower = name.toLowerCase();
      const kind = pick(['DATABASE', 'SCHEMA']);
      const option = () => pick(['CHARACTER SET latin1', 'CHARSET=ascii', 'COLLATE utf8mb4_bin', 'DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci']);
      const info = "SELECT * FROM information_schema.SCHEMATA WHERE SCHEMA_NAME='" + name + "'";
      const made = [];
      let others = [];
      try {
        await compare('USE ' + name);
        const created = await compare('CREATE ' + kind + ' ' + name + ' ' + option() + " ENCRYPTION='N'");
        assert.equal(created.affected, 1);
        made.push(name);
        await compare('USE ' + lower);
        assert.equal((await compare('CREATE DATABASE ' + lower)).affected, 1);
        made.push(lower);
        await compare('CREATE DATABASE ' + name);
        await compare('CREATE DATABASE IF NOT EXISTS ' + name + ' ' + option());
        await compare('SHOW CREATE DATABASE IF NOT EXISTS ' + name);
        await compare("SHOW DATABASES LIKE '" + lower + "'");
        await compare("SHOW DATABASES WHERE `Database`='" + name + "'");
        await compare(info);
        await compare('USE ' + name);
        others = await Promise.all([my, nadb].map(p => connect(p, name)));
        await compare('CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(10))');
        await compare('ALTER ' + kind + ' ' + pick([name, '']) + ' ' + option());
        await compare('SELECT @@character_set_database, @@collation_database');
        await compare('CREATE TABLE u (s TEXT)');
        await compare('ALTER DATABASE ' + name + ' CHARACTER SET bogus');
        await compare('ALTER DATABASE ' + name + ' CHARACTER SET ascii COLLATE utf8mb4_bin');
        await compare("ALTER DATABASE " + name + " ENCRYPTION='Z'");
        await compare("SELECT TABLE_NAME,TABLE_COLLATION FROM information_schema.TABLES WHERE TABLE_SCHEMA='" + name + "' ORDER BY TABLE_NAME");
        await compare('SHOW CREATE DATABASE ' + name);
        await compare('CREATE VIEW v AS SELECT id FROM t');
        await compare('CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW SET NEW.id = NEW.id + 1');
        await compare('CREATE PROCEDURE p() SELECT 1');
        await compare("ALTER DATABASE " + name + " DEFAULT ENCRYPTION='Y'");
        await compare(info);
        await compare('CREATE TABLE no_key (id INT)');
        await compare('CREATE TABLE no_key_like LIKE t');
        assert.equal((await compare('DROP DATABASE ' + name)).affected, 3);
        made.shift();
        await compare('SHOW TABLES');
        await compare('SELECT * FROM t');
        await compare('SELECT DATABASE()');
        await compare('SELECT DATABASE(), @@character_set_database, @@collation_database', others);
        await compare('USE ' + name, others);
        await compare('SELECT DATABASE()', others);
        await compare('DROP DATABASE ' + name);
        await compare('DROP DATABASE IF EXISTS ' + name);
        await compare('ALTER DATABASE ' + name + ' ' + option());
        await compare('SHOW CREATE DATABASE ' + name);
        await compare('SHOW CREATE DATABASE ' + lower);
        await compare('DROP DATABASE IF EXISTS ' + name, others);
        await compare('SELECT DATABASE(), @@character_set_database', others);
      } finally {
        await Promise.all(others.map(c => c.end()));
        for (const db of made) await Promise.all(roots.map(c => c.query('DROP DATABASE IF EXISTS ' + db)));
      }
    }
    console.log('seed ' + seed + ', ' + checks + ' matching answers');
  } finally { await Promise.all(roots.map(c => c.end())); }
}
run().catch(e => { console.error(e); process.exitCode = 1; });
