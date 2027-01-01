// Part D of docs/19-fulltext.md. Run against two disposable local servers
// with node compat/fulltext.js NADB_PORT MYSQL_PORT. Create a fresh database
// on each and compare the page and count together over separate connections.
'use strict';
const mysql = require('mysql2/promise');
const assert = require('node:assert/strict');
const name = 'ft_join_' + process.pid;
const many = (n, f) => Array.from({length: n}, (_, i) => f(i));

// Deliberate differences from InnoDB. Check normal transaction visibility
// on NADB separately, outside the comparison (doc 19).
async function own_writes(a, hits) {
  await a.beginTransaction();
  await a.query("INSERT INTO messages(id,txt) VALUES(2000,'orchard')");
  assert.equal(await hits(), 1);
  await a.query("UPDATE messages SET txt='orchard' WHERE id=1");
  assert.equal(await hits(), 2);
  await a.query('DELETE FROM messages WHERE id=2000');
  assert.equal(await hits(), 1);
  await a.rollback();
  assert.equal(await hits(), 0);
}

async function repeatable_read_external_change(a, b, hits) {
  await b.query("UPDATE messages SET txt='orchard' WHERE id=1");
  await a.query('SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ');
  await a.beginTransaction();
  assert.equal(await hits(), 1);
  await b.query("UPDATE messages SET txt=NULL WHERE id=1");
  assert.equal(await hits(), 1);
  await a.commit();
  assert.equal(await hits(), 0);
}

async function run(port, password, local) {
  const connect = () => mysql.createConnection({host: '127.0.0.1', port, user: 'root', password, rowsAsArray: true});
  const a = await connect();
  let b, made = false;
  try {
    await a.query('CREATE DATABASE ' + name);
    made = true;
    b = await connect();
    for (const c of [a, b]) await c.query('USE ' + name);
    await a.query('CREATE TABLE members(channel INT, user_id INT, left_at INT, PRIMARY KEY(channel,user_id))');
    await a.query('CREATE TABLE channels(id INT PRIMARY KEY)');
    await a.query('CREATE TABLE people(id INT PRIMARY KEY, name VARCHAR(40))');
    await a.query(`CREATE TABLE messages(id BIGINT PRIMARY KEY, org INT, channel INT, author INT,
      deleted_at INT, created_at BIGINT, txt TEXT NULL, title VARCHAR(40), KEY recent(org,deleted_at,created_at),
      KEY by_channel(org,channel,deleted_at,created_at))`);
    await a.query('INSERT INTO members VALUES ?', [many(10, i => [i, 7, i === 3 ? 1 : null])]);
    await a.query('INSERT INTO channels VALUES ?', [many(9, i => [i])]);
    await a.query('INSERT INTO people VALUES ?', [many(16, i => [i, 'Person ' + i])]);
    const words = ['node nodes', 'node.js', 'thé', 'fox quick food', 'the', null, 'barrel', 'fröm', 'foo bar', 'a\u0301b', 'red fox'];
    await a.query('INSERT INTO messages VALUES ?', [many(1100, i =>
      [i, i % 13 ? 1 : 2, i % 10, i % 19, i % 31 ? null : 1, i * 941 % 1100, words[i % words.length], words[i * 7 % words.length]])]);
    // (Both in one ALTER, which MySQL does by COPY only: a second one that it
    // adds to a table with rows keeps the stop words, doc 19.)
    await a.query('ALTER TABLE messages ADD FULLTEXT words(txt), ADD FULLTEXT titles(title), ALGORITHM=COPY');
    const rows = [];
    rows.push((await a.query('SHOW INDEX FROM messages')).slice(0, 1)[0].filter(r => r[10] === 'FULLTEXT').map(r => [r[1], r[2], r[3], r[4], r[5], r[7], r[9], r[10]]));
    for (const bound of [false, true]) {
      for (const channel of [null, 2]) {
        const from = ` FROM messages m INNER JOIN members x ON x.channel=m.channel
          AND x.user_id=? AND x.left_at IS NULL INNER JOIN channels c ON c.id=m.channel
          LEFT JOIN people p ON p.id=m.author WHERE m.org=? AND m.deleted_at IS NULL
          AND MATCH(m.txt) AGAINST(? IN BOOLEAN MODE)` + (channel === null ? '' : ' AND m.channel=?');
        const execute = async (c, q, args) => (await (bound ? c.execute(q, args) : c.query(q, args)))[0];
        for (const term of ['node.js*', 'fox b*', 'the fr*', 'red foo f*', 'ab', null, 'red\tfo*', 'foo%re*', 're*.']) {
          const args = [7, 1, term];
          if (channel !== null) args.push(channel);
          rows.push(await Promise.all([
            execute(a, 'SELECT m.id,m.txt,p.name' + from + ' ORDER BY m.created_at DESC LIMIT 20 OFFSET 3', args),
            execute(b, 'SELECT COUNT(*)' + from, args),
          ]));
        }
      }
      await a.query("UPDATE messages SET txt='quick fox' WHERE id=2");
      await a.query('UPDATE messages SET deleted_at=1 WHERE id=12');
    }
    for (const term of ['node.js*', 'the fr*', 'red foo f*', 'ab', null, 'barrel']) {
      const found = async column => (await b.query(`SELECT id FROM messages WHERE MATCH(${column}) AGAINST(? IN BOOLEAN MODE) ORDER BY id`, [term]))[0];
      rows.push([await found('title'), await found('txt')]);
      await a.query("UPDATE messages SET title='barrel' WHERE id=3");
    }
    if (local) {
      const hits = async () => Number((await a.execute("SELECT COUNT(*) FROM messages WHERE MATCH(txt) AGAINST(? IN BOOLEAN MODE)", ['orchard']))[0][0][0]);
      await own_writes(a, hits);
      await repeatable_read_external_change(a, b, hits);
    }
    return rows;
  } finally {
    if (b) await b.end();
    try { if (made) await a.query('DROP DATABASE ' + name); } finally { await a.end(); }
  }
}

(async () => {
  const ports = process.argv.slice(2).map(Number);
  assert(ports.length === 2 && ports.every(p => Number.isInteger(p) && p > 0 && p <= 65535));
  const expected = await run(ports[1], process.env.MYSQL_PWD);
  const actual = await run(ports[0], undefined, true);
  assert.deepEqual(actual, expected);
  console.log(actual.length, 'answers agreed: joined pages and counts, two indexes');
})().catch(e => { console.error(e); process.exitCode = 1; });
