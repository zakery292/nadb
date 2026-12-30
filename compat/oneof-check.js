// Release comparison of the ONEOF workload, including reads after writes.
// node oneof-check.js OLD_PORT NEW_PORT MYSQL_PORT[,PORT,PORT]
// (Several of MySQL: the first decides, scorecard.js counts all of them.)
const { schema } = require('./lib/gate-db');
const { random } = require('./lib/random');
const { compare, text } = require('./lib/compare');
const { Server } = require('./lib/server');
const { assess } = require('./lib/severity');
const { listed } = require('./inconsistent');
const { versions, publish: score } = require('./scorecard');
const seeds = ['1234', '1235', '1236'];
const rounds = 21000;
const trouble = new Set([1021, 1030, 1037, 1038, 1040, 1041, 1053, 1114, 1158, 1159, 1160, 1161, 1180, 1203, 1205, 1213, 1226, 1290, 1317, 1461, 1792, 1836, 3024, 3572]);

function measured(answer) {
  if (!answer || answer.error === 'no answer' || trouble.has(answer.error) || (answer.error && /\bbusy\b/i.test(answer.message))) {
    throw new Error('missing or interrupted answer: ' + JSON.stringify(answer));
  }
  return answer;
}

// Use the same generator and result comparison as compare.js. An existing
// allowance cannot justify a new mismatch in a release comparison.
async function sample(part, seed, open, at) {
  const results = new Map(), connections = [];
  const tally = {
    async judge(sql, answer, mysql, where) {
      if (results.has(where)) throw new Error('duplicate result ' + where);
      const difference = compare(measured(answer), measured(mysql));
      results.set(where, { sql, answer, mysql, difference });
      return !difference;
    },
  };
  try {
    await part.run({ tally, random, opt: { seed, at, log() {} }, open: async name => {
      const c = await open(name);
      connections.push(c);
      return c;
    } });
    return results;
  } finally {
    for (const c of connections) c.close();
  }
}

async function regressions(old, candidate, count, replay) {
  if (old.size !== candidate.size) throw new Error('different numbers of answers');
  for (let n = 0; n < count; n++) {
    const first = old.get(n + '.0');
    if (!first) throw new Error('missing round ' + n);
    if (/^(strict|lax): (UPDATE|DELETE) /.test(first.sql) && !old.has(n + '.1')) throw Error('missing read at ' + n);
  }
  const worse = [];
  for (const [where, b] of candidate) {
    const a = old.get(where);
    if (!a || a.sql !== b.sql) throw new Error('different statements for ' + where);
    if (compare(a.mysql, b.mysql)) throw Error('different MySQL answers at ' + where);
    const { before, after, worse: regression } = assess(a.answer, b.answer, b.mysql, a.sql);
    if (!regression) continue;
    const again = await replay(where);
    if (!again || again.sql !== b.sql || compare(again.mysql, b.mysql) || compare(again.answer, a.answer)) {
      throw new Error('could not confirm the old answer at ' + where);
    }
    worse.push({ where, sql: b.sql, kind: b.difference.kind, before, after,
      old: text(again.answer), candidate: b.difference.nadb, mysql: b.difference.mysql });
  }
  return worse;
}

// Keep this example independent of the random stream. The second bound
// UPDATE must use the statement prepared before the table was altered.
const fixed = {
  async run({ tally, open }) {
    const c = [await open('nadb'), await open('mysql')];
    const both = (sql, params) => Promise.all(c.map(x => x.ask(sql, params)));
    const need = async sql => {
      for (const r of await both(sql)) if (r.error) throw Error(sql + ': ' + r.error);
    };
    await need("SET sql_mode = ''");
    await need('DROP TABLE IF EXISTS mix');
    await need("CREATE TABLE mix (id INT PRIMARY KEY, o INT, d DATE, j JSON, n DECIMAL(8,2), e ENUM('x','0','abc'))");
    await need("INSERT INTO mix VALUES (3,0,'2020-01-01','[1]',9.50,'abc')");
    const predicate = 'GREATEST(d,j) BETWEEN n AND e';
    const update = 'UPDATE mix SET o=o+1 WHERE ';
    const kept = update + 'GREATEST(d,j) BETWEEN ? AND ?';
    const queries = ['SELECT id, ' + predicate + ' AS hit FROM mix', update + predicate,
      'DELETE FROM mix WHERE ' + predicate, kept, kept];
    for (const [n, sql] of queries.entries()) {
      if (n === 4) await need('ALTER TABLE mix ADD COLUMN zz INT');
      if (n) await need('BEGIN');
      const params = sql === kept ? [9.5, 'abc'] : undefined;
      const label = 'lax: ' + sql + (params ? '   -- with ' + JSON.stringify(params) + (n === 4 ? ' after ALTER' : ' before ALTER') : '');
      await tally.judge(label, ...await both(sql, params), n + '.0');
      if (n) {
        const read = 'SELECT * FROM mix ORDER BY id';
        await tally.judge(label + '; ' + read, ...await both(read), n + '.1');
        await need('ROLLBACK');
      }
    }
  },
};

async function check(ports, others = [], primary = 'MySQL') {
  if (ports.length !== 3 || new Set(ports).size !== 3 || ports.some(p => !Number.isInteger(p) || p < 1 || p > 65535)) {
    throw new Error('supply three different ports: OLD NEW MYSQL');
  }
  process.env.ONEOF = 'all';
  process.env.ONEOF_ROUNDS = String(rounds);
  delete process.env.ONEOF_KINDS;
  const oneof = require('./parts/oneof');
  const hosts = [...ports, ...others.map(x => x[1])].map(port => ({ host: '127.0.0.1', port, user: 'root' }));
  const db = schema('oneof');
  const created = [];
  let total = 0;
  const cases = [];
  try {
    for (const [i, host] of hosts.entries()) {
      const c = await require('mysql2/promise').createConnection(host);
      try {
        const [[{ v }]] = await c.query('SELECT VERSION() v');
        if (i >= 2 ? !/^[89]\./.test(v) || /nadb/i.test(v) : !/nadb/i.test(v)) throw new Error('unexpected server version ' + v);
        await c.query('CREATE DATABASE ' + db);
        created.push(host);
      } finally { await c.end(); }
    }
    for (const seed of ['mixed', ...seeds]) {
      const part = seed === 'mixed' ? fixed : oneof;
      const count = part === fixed ? 5 : rounds;
      const run = (index, at, my = 2) => sample(part, seed,
        name => new Server(name, hosts[name === 'mysql' ? my : index], db).open(), at);
      const a = await run(0), b = await run(1);
      const more = [];
      for (const [i, [v]] of others.entries()) more.push([v, await run(1, undefined, 3 + i)]);
      for (const [where, x] of b) {
        const mysql = new Map([[primary, x.mysql]]);
        for (const [v, m] of more) {
          if (m.get(where)?.sql !== x.sql || compare(m.get(where).answer, x.answer)) throw Error('nadb answered otherwise the second time at ' + where);
          mysql.set(v, m.get(where).mysql);
        }
        cases.push([`oneof/${seed}/${where} ${x.sql}`, /^(strict|lax): (UPDATE|DELETE) /.test(x.sql) ? 'writes' : 'reads', a.get(where).answer, x.answer, mysql]);
      }
      const worse = await regressions(a, b, count, async where => {
        const at = where.split('.').map(Number);
        return (await run(0, at)).get(where);
      });
      // One exact line to which MySQL itself has several answers (inconsistent.md), as long as nadb refused it and wrote nothing.
      // It is printed each time and never counted as right.
      const own = r => listed(String(seed), r.where, r.sql, b.get(r.where.split('.')[0] + '.0')?.answer);
      const open = worse.filter(r => !own(r));
      for (const r of worse) console.log((own(r) ? 'MYSQL INCONSISTENT, not a pass: ' : 'WORSE ') + 'oneof/' + seed + '/' + r.where, JSON.stringify(r));
      const differences = m => [...m.values()].filter(x => x.difference).length;
      console.log(`oneof/${seed}: ${count} rounds, ${a.size} answers, OLD differs ${differences(a)}, NEW differs ${differences(b)}, ${open.length} replayed and worse, ${open.filter(r => r.before.level).length} both wrong, but worse${worse.length > open.length ? `, ${worse.length - open.length} where MySQL is inconsistent` : ''}`);
      total += open.length;
    }
  } finally {
    const cleanup = await Promise.allSettled(created.map(async host => {
      const c = await require('mysql2/promise').createConnection(host);
      try { await c.query('DROP DATABASE ' + db); } finally { await c.end(); }
    }));
    for (const r of cleanup) if (r.status === 'rejected') throw r.reason;
  }
  score(cases, (x, y) => !compare(x, y), text);
  return total ? 1 : 0;
}

module.exports = { sample, regressions, fixed };
if (require.main === module) (async () => {
  const [[primary, port], ...others] = await versions(process.argv[4]);
  return check([...process.argv.slice(2, 4).map(Number), port], others, primary);
})().then(code => {
  process.exitCode = code;
}).catch(e => {
  console.error('NOT MEASURED:', e.message);
  process.exitCode = 2;
});
