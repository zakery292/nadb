// Console backups of an installed package, with a systemd of its own in a
// throwaway container: what the page says while the service may not write to
// the folder, that its advice helps, that a new installation needs none of it,
// and that an upgrade keeps a changed service file.
//   NADB_BIN=NEW NADB_OLD=0.1.5 node scripts/backup-unit-test.js
// Builds an image (ubuntu with systemd) the first time. Needs Docker 28.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), os = require('node:os'), path = require('node:path');
const { execFileSync, spawnSync } = require('node:child_process');
const P = 26430, BACKUPS = '/var/lib/nadb-backup', OWN = '/etc/systemd/system/nadb.service', PACKAGE = '/usr/lib/systemd/system/nadb.service';

// In the container: one request of the page, as JSON.
async function page(what) {
  process.env.DRILL_PORT = P;
  const { request, otp, password, dir, until } = require('./console-factor');
  fs.rmSync(dir, { recursive: true });
  const keep = '/root/login.json', ask = body => request(0, 'backup', body, JSON.parse(fs.readFileSync(keep)).token);
  if (what === 'account') {
    const c = await until(() => require('../compat/node_modules/mysql2/promise').createConnection({ host: '127.0.0.1', port: P + 30, user: 'root' }).catch(() => null));
    await c.query(`CREATE USER root IDENTIFIED BY '${password}'`);
    await c.end();
    const { token } = await until(async () => { const l = await request(0, 'login', { user: 'root', password }); return l.token && l; });
    const setup = await request(0, 'factor', { password }, token);
    const on = await request(0, 'factor', { ticket: setup.ticket, code: otp(setup.secret, Math.floor(Date.now() / 30000) - 1) }, token);
    const l = await request(0, 'login', { user: 'root', password, code: on.recovery[0] });
    fs.writeFileSync(keep, JSON.stringify({ token: l.token, secret: setup.secret }));
    return { ok: !!l.token };
  }
  const list = () => until(async () => { const l = await ask(); return l.error !== 'connection' && l.error !== 'unavailable' && !l.busy && l; });
  if (what === 'run') {
    const a = await ask({ action: 'backup' });
    if (!a.ticket) return a;
    const r = await ask({ action: 'backup', ticket: a.ticket, code: otp(JSON.parse(fs.readFileSync(keep)).secret, Math.floor(Date.now() / 30000)) });
    if (!r.ok) return r;
  }
  return list();
}

async function test() {
  const here = path.resolve(__dirname, '..'), d = fs.mkdtempSync(path.join(os.tmpdir(), 'nadb-unit-')), name = path.basename(d).toLowerCase();
  const deb = (src, bin, version) => execFileSync('bash', [src + '/scripts/make-deb.sh', bin, version, os.machine(), d], { stdio: ['ignore', 'ignore', 'inherit'] });
  const sh = (line, may) => {
    const r = spawnSync('docker', ['exec', name, 'bash', '-c', line], { encoding: 'utf8', timeout: 120000 });
    if (!may) assert.equal(r.status, 0, line + ': ' + r.stdout + r.stderr);
    return r.stdout;
  };
  const ask = what => JSON.parse(sh('/in/node /src/scripts/backup-unit-test.js page ' + what).trim().split('\n').pop());
  try {
    // (The package as 0.1.5 made it.)
    for (const f of ['scripts/make-deb.sh', 'packaging/nadb.service', 'LICENSE', 'NOTICE']) {
      fs.mkdirSync(path.dirname(path.join(d, 'old', f)), { recursive: true });
      fs.writeFileSync(path.join(d, 'old', f), execFileSync('git', ['-C', here, 'show', 'v0.1.4:' + f]));
    }
    deb(path.join(d, 'old'), process.env.NADB_OLD, '0.1.5');
    deb(here, process.env.NADB_BIN, '0.1.6');
    execFileSync(process.env.NADB_BIN, ['key', 'new', d + '/key']);
    fs.copyFileSync(process.execPath, d + '/node');
    fs.chmodSync(d + '/node', 0o755);
    fs.writeFileSync(d + '/conf', `node.0 = data 127.0.0.1:${P}:${P + 10}\nhttp = 127.0.0.1:${P + 20}\nmysql = 127.0.0.1:${P + 30}\ncache-mb = 64\nmin-free-mb = 100\n`);
    fs.chmodSync(d + '/conf', 0o644);
    fs.chmodSync(d, 0o755);
    execFileSync('docker', ['build', '-q', '-t', 'nadb-unit-test', '-'], { input: 'FROM ubuntu:24.04\nRUN apt-get update -qq && apt-get install -qq -y systemd systemd-sysv > /dev/null\nRUN systemctl mask systemd-udevd systemd-networkd systemd-resolved systemd-logind getty.target\nCMD ["/sbin/init"]\n', stdio: ['pipe', 'ignore', 'inherit'] });
    execFileSync('docker', ['run', '-d', '--rm', '--name', name, '--network', 'none', '--memory', '2g', '--memory-swap', '2g', '--cpus', '3', '--cgroupns=private', '--cap-add', 'SYS_ADMIN', '--cap-add', 'SYS_PTRACE',
      '--security-opt', 'apparmor=unconfined', '--security-opt', 'seccomp=unconfined', '--security-opt', 'writable-cgroups=true', '-e', 'container=docker', '--tmpfs', '/run', '--tmpfs', '/tmp',
      '-v', d + ':/in:ro', '-v', here + ':/src:ro', 'nadb-unit-test'], { stdio: 'ignore' });
    sh('for i in $(seq 100); do systemctl is-system-running 2>/dev/null | grep -qE "running|degraded" && exit; sleep .2; done; exit 1');
    sh('cp /in/key /root/key; chmod 600 /root/key');
    const v = n => `/in/nadb_${n}_*.deb`;

    // A node of 0.1.5 with changes of its own, upgraded.
    sh(`dpkg -i ${v('0.1.5')} && nadb install --new-cluster --id 0 --config /in/conf --key-file /root/key`);
    sh(`echo '# mine' >> ${OWN}; mkdir -p ${OWN}.d; printf '[Service]\\nLimitNOFILE=60000\\n' > ${OWN}.d/mine.conf`);
    const sums = () => sh(`md5sum ${OWN} ${OWN}.d/mine.conf`), had = sums();
    sh(`dpkg -i ${v('0.1.6')}`);
    assert.equal(sums(), had);
    sh(`echo 'console-backup-dir = ${BACKUPS}' >> /etc/nadb/nadb.conf; systemctl daemon-reload; systemctl restart nadb`);
    assert(ask('account').ok);
    let r = ask('list');
    assert(!r.ok && r.detail.includes('StateDirectory=nadb-backup'), JSON.stringify(r));
    // (Made by hand it is there, and the service still sees it read-only.)
    sh(`install -d -o nadb -g nadb -m 700 ${BACKUPS}`);
    r = ask('list');
    assert(r.ok && r.hindrance.includes('StateDirectory=nadb-backup'), JSON.stringify(r));
    assert.equal(ask('run').error, 'hindrance');
    sh(`rmdir ${BACKUPS}; printf '[Service]\\nStateDirectory=nadb-backup\\nStateDirectoryMode=0700\\n' | SYSTEMD_EDITOR=tee systemctl edit --stdin nadb 2>/dev/null || { printf '[Service]\\nStateDirectory=nadb-backup\\nStateDirectoryMode=0700\\n' > ${OWN}.d/override.conf; systemctl daemon-reload; }; systemctl restart nadb`);
    r = ask('run');
    assert.match(r.message, /^Backup made and verified/, JSON.stringify(r));
    assert.equal(sums(), had);
    assert.match(sh('systemctl show nadb -p LimitNOFILE'), /=60000/);
    console.log('Upgraded from 0.1.5: its changed service file stays, the page says what to add, and that helps');

    // A new one.
    sh(`nadb uninstall --data --yes; rm -rf ${OWN}.d; dpkg -P nadb; systemctl daemon-reload`, true);
    assert.equal(sh(`ls ${BACKUPS}/*.backup | wc -l`).trim(), '1', 'an uninstall takes no backup along');
    sh(`rm -rf ${BACKUPS}; cp /in/conf /root/conf; echo 'console-backup-dir = ${BACKUPS}' >> /root/conf; dpkg -i ${v('0.1.6')} && nadb install --new-cluster --id 0 --config /root/conf --key-file /root/key`);
    assert(ask('account').ok);
    r = ask('run');
    assert.match(r.message, /^Backup made and verified/, JSON.stringify(r));
    assert.match(sh(`stat -Lc '%U %a' ${BACKUPS} ${BACKUPS}/*.backup`), /^nadb 700\nnadb 600\n$/);
    for (const [at, may] of [['/var/lib', false], ['/etc/nadb', false], ['/var/lib/nadb', true], [BACKUPS, true]])
      assert.equal(sh(`nsenter -m -t $(systemctl show nadb -p MainPID --value) sh -c 'test -w ${at} && echo yes || echo no'`).trim(), may ? 'yes' : 'no', at);
    console.log('Installed anew: works with the setting alone, and the service may write nowhere else');

    // The unit of the package itself, changed in place.
    sh(`nadb uninstall --data --yes; dpkg -P nadb; rm -rf ${OWN}*; dpkg -i ${v('0.1.5')}; dpkg -i ${v('0.1.6')}`, true);
    assert.equal(sh(`ls ${OWN} 2>/dev/null | wc -l`).trim(), '0', 'not changed, not kept');
    for (const from of ['0.1.5', '0.1.6']) {
      sh(`dpkg -P nadb; rm -f ${OWN}; dpkg -i ${v(from)}; echo '# mine too' >> ${PACKAGE}`, true);
      sh(`dpkg -i ${v('0.1.6')}`);
      assert.match(sh('cat ' + OWN), /# mine too/, from);
    }
    console.log('A unit of the package changed in place is kept too');
  } catch (e) {
    console.error(spawnSync('docker', ['exec', name, 'bash', '-c', 'journalctl -u nadb --no-pager | tail -30'], { encoding: 'utf8' }).stdout);
    throw e;
  } finally {
    spawnSync('docker', ['rm', '-f', name]);
    fs.rmSync(d, { recursive: true, force: true });
  }
}
if (process.argv[2] === 'page') page(process.argv[3]).then(r => console.log(JSON.stringify(r)), e => { console.error(e); process.exit(1); });
else test().catch(e => { console.error(e); process.exit(1); });
