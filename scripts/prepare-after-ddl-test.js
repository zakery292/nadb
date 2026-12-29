// A column changes its type through one node, and a statement with a
// parameter is prepared on the other one right after: it must be typed by the
// new column. One that was prepared before keeps its type, as in MySQL.
//   node scripts/prepare-after-ddl-test.js BINARY [PORT [ROUNDS]]
// And a statement whose run failed on the way (no right, no Peacekeeper) means
// the database it was prepared in when it is run again, not the one chosen now.
// With OLD=<binary of an older version> that one is the Peacekeeper and the
// witness, and BINARY the other node, whose answers count then.
// Needs compat/node_modules (mysql2). Its own three nodes, with a cluster key.
const { spawn, spawnSync, execFileSync } = require('child_process');
const fresh = require('./new-cluster');
const fs = require('fs'), os = require('os'), path = require('path');
const mysql = require('../compat/node_modules/mysql2/promise');
const [bin, p0 = '18690', rounds = '40'] = process.argv.slice(2), P = +p0, N = +rounds;
const dir = fs.mkdtempSync(path.join(fs.existsSync('/dev/shm') ? '/dev/shm' : os.tmpdir(), 'nadb-typed-'));
fs.writeFileSync(`${dir}/key`, require('crypto').randomBytes(32).toString('hex') + '\n', { mode: 0o600 });
const env = { ...process.env, NADB_KEY_FILE: `${dir}/key`, NADB_CLUSTER: `0=D@127.0.0.1:${P}:${P + 3},1=D@127.0.0.1:${P + 1}:${P + 4},2=W@127.0.0.1:${P + 2}:${P + 5}` };
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const old = process.env.OLD;
const nodes = [];
const start = (i) => (nodes[i] = spawn(old && i !== 1 ? old : bin, ['serve', ...fresh(old && i !== 1 ? old : bin), '--id', i, '--dir', `${dir}/${i}`, '--mysql', `127.0.0.1:${P + 6 + i}`].map(String), { env, stdio: ['ignore', 'ignore', fs.openSync(`${dir}/${i}.log`, 'a')] }));
const leader = () => { const l = execFileSync(bin, ['status'], { env }).toString().split('\n').find((x) => x.includes('peacekeeper')); return l ? +l.trim().split(/\s+/)[0] : null; };
(async () => {
  let bad = 0, lead = null;
  const say = (ok, what) => { if (!ok) bad++; console.log(ok ? 'ok   ' : 'BAD  ', what); };
  // (The old ones first: one of them leads then.)
  // (Node 1 starts once before them: an empty node of a later version gets no
  // copy from old ones.)
  if (old) await fresh.before(bin, `${dir}/1`, () => start(1));
  for (const some of old ? [[0, 2], [1]] : [[0, 1, 2]]) {
    some.forEach(start);
    for (const i of some) if (spawnSync(path.join(__dirname, 'running.sh'), [i, nodes[i].pid, `${dir}/${i}.log`, P + i, P + 3 + i, P + 6 + i].map(String), { stdio: 'inherit' }).status) throw new Error('not started');
    for (let i = 0; i < 50 && lead == null; i++) { await wait(200); lead = leader(); }
    if (lead == null) throw new Error('no Peacekeeper');
  }
  const open = (n) => mysql.createConnection({ host: '127.0.0.1', port: P + 6 + n, user: 'root', connectTimeout: 9000 });
  const c = [await open(0), await open(1)];
  await c[lead].query('CREATE DATABASE f');
  const ids = (r) => (Array.isArray(r) ? `ids [${r.map((x) => x.id)}]` : `${r.affectedRows} rows`);
  const prepared = (x) => async (q) => { const s = await x.prepare(q), r = (await s.execute(['007']))[0]; await s.close(); return ids(r); };
  const text = (x) => async (q) => { await x.query("SET @p = '007'"); await x.query(`PREPARE p FROM '${q}'`); return ids((await x.query('EXECUTE p USING @p'))[0]); };
  const inside = (x) => async (q) => { await x.beginTransaction(); try { return await prepared(x)(q); } finally { await x.commit(); } };
  const kinds = [
    ['SELECT', prepared, (t) => `SELECT id FROM ${t} WHERE v = ?`, 'ids []'], ['UPDATE', prepared, (t) => `UPDATE ${t} SET hit = hit + 1 WHERE v = ?`, '0 rows'],
    ['DELETE', prepared, (t) => `DELETE FROM ${t} WHERE v = ?`, '0 rows'], ['PREPARE and EXECUTE', text, (t) => `SELECT id FROM ${t} WHERE v = ?`, 'ids []'],
    ['UPDATE in a transaction', inside, (t) => `UPDATE ${t} SET hit = hit + 1 WHERE v = ?`, '0 rows'],
    ['SELECT prepared before the change', null, (t) => `SELECT id FROM ${t} WHERE v = ?`, 'ids [1]'],
    // (Another table changes, not its own: the parameter stays the number it was, and 7 is '7'.)
    ['DELETE, another table made in between', 'other', (t) => `DELETE FROM ${t} WHERE COALESCE(NULLIF(v, 7), ?) = '7'`, '1 rows'],
    ['EXECUTE of a DELETE, another table made in between', 'other', (t) => `DELETE FROM ${t} WHERE COALESCE(NULLIF(v, 7), ?) = '7'`, '1 rows'],
    // (Between two executions its view is without the column: the parameter stays a number.)
    ['DELETE through a view, its column gone and back', 'back', (t) => `DELETE FROM ${t}w WHERE v <> ?`, '1 rows'],
    // (A kept TIME beside a text is '01:02:03.000000', also after a change of another table; '1:2:3' as it was sent takes both rows.)
    ['DELETE beside a TIME made a text, then another table made', 'time', (t) => `DELETE FROM ${t}h WHERE h <= ?`, '1 rows'],
  ];
  let k = 0;
  for (const on of old ? [1] : [1 - lead, lead]) {
    const role = on === lead ? 'the Peacekeeper' : 'the other node', x = c[on], ddl = c[1 - on];
    for (const [name, how, q, right] of kinds) {
      const got = {};
      for (let i = 0; i < N; i++) {
        const t = `f.t${k++}`, change = () => ddl.query(`ALTER TABLE ${t} MODIFY v VARCHAR(16)`);
        await ddl.query(`CREATE TABLE ${t} (id INT PRIMARY KEY, v INT, hit INT DEFAULT 0)`);
        await ddl.query(`INSERT INTO ${t} (id, v) VALUES (1, 7), (2, 8)`);
        let a;
        try {
          if (how === 'back') {
            await ddl.query(`CREATE VIEW ${t}w AS SELECT id, v FROM ${t}`);
            const s = await x.prepare(q(t)); await change(); await ddl.query(`ALTER TABLE ${t} RENAME COLUMN v TO w`);
            const none = await s.execute(['007']).then(() => 'accepted', (e) => e.errno);
            await ddl.query(`ALTER TABLE ${t} RENAME COLUMN w TO v`);
            a = none === 1356 ? ids((await s.execute(['007']))[0]) : `${none} without the column`; await s.close();
          } else if (how === 'time') {
            await ddl.query(`CREATE TABLE ${t}h (id INT PRIMARY KEY, h TIME)`); await ddl.query(`INSERT INTO ${t}h VALUES (1, '01:02:03'), (2, '05:00:00')`);
            const s = await x.prepare(q(t));
            await ddl.query(`ALTER TABLE ${t}h MODIFY h VARCHAR(20)`);
            await x.beginTransaction(); await s.execute(['1:2:3']); await x.rollback();
            await ddl.query(`CREATE TABLE ${t}o (id INT)`);
            a = ids((await s.execute(['1:2:3']))[0]); await s.close();
          } else if (how === 'other') {
            const named = name.startsWith('EXECUTE');
            const s = named ? await x.query(`PREPARE p FROM ${JSON.stringify(q(t))}`) : await x.prepare(q(t));
            await ddl.query(`CREATE TABLE ${t}o (id INT)`);
            if (named) await x.query("SET @p = '007'");
            a = ids((named ? await x.query('EXECUTE p USING @p') : await s.execute(['007']))[0]);
            if (!named) await s.close();
          } else if (how) { await change(); a = await how(x)(q(t)); }
          else { const s = await x.prepare(q(t)); await change(); a = ids((await s.execute(['007']))[0]); await s.close(); }
        } catch (e) { a = `error ${e.errno}: ${e.message}`; }
        got[a] = (got[a] || 0) + 1;
      }
      say(got[right] === N, `${name} on node ${on}, ${role}: ${got[right] || 0} of ${N} right${got[right] === N ? '' : ' ' + JSON.stringify(got)}`);
    }
  }
  say(leader() === lead, 'the Peacekeeper stayed the same');
  // Four statements, named and binary, with and without a parameter, that were
  // prepared in one database and run in another one with the same table.
  const HERE = ['named', 'named with a value', 'binary', 'binary with a value'];
  const four = async (x) => {
    await x.query('USE here');
    await x.query("PREPARE a FROM 'UPDATE t SET v = v + 1'"); await x.query("PREPARE b FROM 'UPDATE t SET v = v + ?'"); await x.query('SET @one = 1');
    const s = [await x.prepare('UPDATE t SET v = v + 1'), await x.prepare('UPDATE t SET v = v + ?')];
    await x.query('USE there');
    return [() => x.query('EXECUTE a'), () => x.query('EXECUTE b USING @one'), () => s[0].execute([]), () => s[1].execute([1])];
  };
  const each = async (l) => { const out = []; for (const f of l) out.push(await f().then(() => 'ok', (e) => e.errno || e.code)); return out; };
  const boss = c[lead], both = async (x) => (await x.query('SELECT (SELECT v FROM here.t) a, (SELECT v FROM there.t) b'))[0][0];
  for (const d of ['here', 'there']) { await boss.query(`CREATE DATABASE ${d}`); await boss.query(`CREATE TABLE ${d}.t (v INT)`); await boss.query(`INSERT INTO ${d}.t VALUES (0)`); }
  const mine = 1 - lead, far = await open(mine), runs = await four(far);
  const stop = [lead, 2];
  await Promise.all(stop.map((i) => { nodes[i].kill('SIGKILL'); return new Promise((done) => nodes[i].on('exit', done)); }));
  const none = await each(runs);
  stop.forEach(start);
  say(none.every((e) => e !== 'ok'), `${HERE.join(', ')} without a Peacekeeper: ${none.join(' ')}`);
  for (let i = 0; i < 100 && leader() == null; i++) await wait(200);
  await wait(1000);
  const was = await both(far), again = await each(runs), is = await both(far);
  say(again.join() === 'ok,ok,ok,ok' && was.b === 0 && is.b === 0 && is.a === was.a + 4, `... and run again with one: ${again.join(' ')}, ${is.a - was.a} of 4 where they were prepared, ${is.b} in the database chosen now`);
  // Without a Peacekeeper it fails, and is not typed by guess.
  lead = leader();
  const x = await open(1 - lead), t0 = Date.now();
  nodes[lead].kill('SIGKILL'); nodes[2].kill('SIGKILL');
  const e = await x.prepare('SELECT id FROM f.t0 WHERE v = ?').then(() => null, (e) => e);
  // (1105: when the accounts were to be looked at again first.)
  say(e && [1205, 1105].includes(e.errno), `a prepare without a Peacekeeper: ${e ? `error ${e.errno} (${e.message})` : 'accepted'} after ${Date.now() - t0} ms`);
  console.log(bad ? `BAD: ${bad}` : 'all right');
  return bad ? 1 : 0;
})().catch((e) => { console.error(e); return 2; }).then((code) => {
  for (const n of nodes) n.kill('SIGKILL');
  fs.rmSync(dir, { recursive: true, force: true });
  process.exit(code);
});
