// A backup leaves room for the data: on a disk of its own size, in a
// throwaway container without a network.
//   NADB_BIN=... [NADB_IMAGE=an image with node] node scripts/backup-room-test.js
// Three nodes with their data on one small disk. Beside them a backup of
// `nadb backup` and one of the page stop in time, remove their unfinished
// file and say why, and writes go on; to another disk both are made. A folder
// the node may not write to is named before a backup starts. The log says who
// started one, on which node, and how it ended.
'use strict';
const { spawnSync } = require('node:child_process');
const assert = require('node:assert/strict');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path');
if (process.argv[2] !== 'inside') {
  const bin = fs.realpathSync(process.env.NADB_BIN), none = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-none-'));
  const r = spawnSync('docker', ['run', '--rm', '--init', '--network', 'none', '--memory', '4g', '--memory-swap', '4g', '--cpus', '3', '-u', '0',
    '--tmpfs', '/data:size=900m', '--tmpfs', '/other:size=700m', '-v', none + ':/none:ro', '-v', bin + ':/nadb:ro', '-v', path.resolve(__dirname, '..') + ':/src:ro',
    '-e', 'NADB_BIN=/nadb', '-e', 'TMPDIR=/data', process.env.NADB_IMAGE || 'node:24-trixie', 'node', '/src/scripts/backup-room-test.js', 'inside'], { stdio: 'inherit' });
  fs.rmdirSync(none);
  process.exit(r.status ?? 1);
}
const { dir, bin, p, ids, env, password, start, stop, until, request, login, otp, sleep } = require('./console-factor');
const driver = require('../compat/node_modules/mysql2/promise');
const MB = 1 << 20, LEAST = 20, KEPT = LEAST + 2 + 64;
const folders = ['/data/here', '/other/there', '/none'], names = d => fs.readdirSync(d).sort();
const free = () => { const s = fs.statfsSync('/data'); return Math.floor(s.bavail * s.bsize / MB); };
async function sql(text, values = [], pw = password) {
  const c = await driver.createConnection({ host: '127.0.0.1', port: p + 30, user: 'root', password: pw, ssl: { rejectUnauthorized: false } });
  try { return (await c.query(text, values))[0]; } finally { await c.end(); }
}
const cli = (...a) => { const r = spawnSync(bin, a, { env, encoding: 'utf8', timeout: 120000 }); return { status: r.status, text: r.stdout + r.stderr }; };
// Leaves about `mb` free beside the data.
async function leave(mb) {
  fs.rmSync('/data/ballast', { force: true });
  const fd = fs.openSync('/data/ballast', 'w'), block = Buffer.alloc(MB, 1);
  while (free() > mb) fs.writeSync(fd, block);
  fs.closeSync(fd);
  await sleep(2500); // (The nodes look at it every second.)
}
async function test() {
  spawnSync(bin, ['key', 'new', dir + '/key']);
  for (const i of ids) {
    if (i < 2) fs.mkdirSync(folders[i], { mode: 0o700 });
    start(i, bin, true, ['--min-free-mb', LEAST, '--console-backup-dir', folders[i]]);
  }
  await until(() => sql('SELECT 1', [], '').catch(() => null));
  await sql('CREATE DATABASE d', [], '');
  await sql('CREATE TABLE d.t (id INT AUTO_INCREMENT PRIMARY KEY, v LONGBLOB)', [], '');
  for (let n = 0; n < 60; n++) await sql('INSERT INTO d.t (v) VALUES (?)', [require('node:crypto').randomBytes(MB)], '');
  await sql(`CREATE USER root IDENTIFIED BY '${password}'`, [], '');
  const writes = async () => { await sleep(1500); await sql("INSERT INTO d.t (v) VALUES ('goes on')"); };

  assert.equal(cli('backup', '--to', '/data').status, 0);
  const first = names('/data').filter(n => n.endsWith('.backup'));
  assert.equal(first.length, 1);
  await leave(KEPT + 25);
  const before = names('/data');
  let r = cli('backup', '--to', '/data');
  assert.notEqual(r.status, 0, 'it was made: ' + free() + ' MiB free');
  assert.match(r.text, new RegExp(`unfinished file was removed: .*same disk.* ${KEPT} MiB stay free`));
  assert.equal(r.text.split('no backup').length, 2, 'once, not from every node: ' + r.text);
  assert.deepEqual(names('/data'), before, 'nothing of it left, and the finished one is there');
  await writes();
  r = cli('backup', '--to', '/other');
  assert.equal(r.status, 0, r.text);
  await leave(KEPT - 5);
  assert.match(cli('backup', '--to', '/data').text, /no backup was started: /);
  assert.equal(cli('backup', '--to', '/other/second.backup').status, 0);
  await writes();
  console.log('nadb backup: stops in time beside the data, and is made on another disk');

  const before2 = await until(async () => (await login(0)).token);
  const setup = await request(0, 'factor', { password }, before2);
  let step = Math.floor(Date.now() / 30000) - 1;
  const on = await request(0, 'factor', { ticket: setup.ticket, code: otp(setup.secret, step) }, before2);
  assert(on.ok, on.error);
  const { token } = await login(0, on.recovery[0]);
  const list = i => request(i, 'backup', null, token);
  const ready = i => until(async () => { const l = await list(i); return l.ok && !l.busy && l; });
  const run = async i => {
    const action = 'backup', a = await request(i, 'backup', { action }, token);
    if (!a.ticket) return a;
    while (step >= Math.floor(Date.now() / 30000) + 1) await sleep(300);
    step = Math.max(step + 1, Math.floor(Date.now() / 30000));
    return request(i, 'backup', { action, ticket: a.ticket, code: otp(setup.secret, step) }, token);
  };
  assert.match((await ready(0)).hindrance, /on the same disk/);
  r = await run(0);
  assert.equal(r.error, 'hindrance');
  assert.match(r.detail, /No backup can start now/);
  assert.equal((await ready(1)).hindrance, null, 'its folder is on another disk');
  assert((await run(1)).ok);
  assert.match((await ready(1)).message, /^Backup made and verified/);
  await leave(KEPT + 25);
  assert.equal((await ready(0)).hindrance, null);
  assert((await run(0)).ok);
  r = await ready(0);
  assert.match(r.message, /^The backup failed: .*unfinished file was removed: .*stay free/);
  assert.deepEqual(names(folders[0]), []);
  await writes();
  console.log('The page: the same, and said before a start if it is known then');

  r = await ready(2);
  assert.match(r.hindrance, /may not write to the backup folder.*StateDirectory=nadb-backup/);
  assert.equal((await run(2)).error, 'hindrance');
  console.log('A folder it may not write to: said before a start, with what to do');

  const log = i => fs.readFileSync(path.join(dir, i + '.log'), 'utf8');
  for (const [i, end] of [[1, /: Backup made and verified: nadb-\S+\.backup\.$/], [0, /: The backup failed: /]]) {
    const said = log(i).split('\n').filter(l => l.includes(': backup '));
    assert.equal(said.length, 2, said.join('\n'));
    const id = said[0].match(/^nadb: console: `root`@`%` from 127\.0\.0\.1: backup (\S+) started on node (\d)$/);
    assert(id && id[2] === String(i), said[0]);
    assert(said[1].startsWith('nadb: console: `root`@`%` from 127.0.0.1: backup ' + id[1] + ' on node ' + i + ' ended') && end.test(said[1]), said[1]);
  }
  assert(!log(0).includes(password) && !log(0).includes(token));
  console.log('The log says who, where and how it ended');
}
test().catch(e => { console.error(e.message, e.stack.split('\n').find(x => x.includes('room-test') && x.includes('at '))); process.exitCode = 1; })
  .finally(() => Promise.all(ids.map(i => stop(i, 'SIGKILL'))));
