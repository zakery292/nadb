// Release checks use a throwaway MySQL on this machine. A name alone
// never establishes that a schema is abandoned.
const { randomBytes } = require('node:crypto');

function prefix(value = process.env.GATE_PREFIX ?? 'w_') {
  if (!/^[a-z][a-z0-9_]{0,22}_$/.test(value)) throw Error('GATE_PREFIX must be a short lowercase name ending in _');
  return value;
}
function schema(kind, tag) {
  return prefix(tag) + kind + '_' + process.pid + '_' + randomBytes(8).toString('hex');
}

async function clean(c, tag) {
  // Also recognize the previous ord_<pid>_<part>_<nonce> format.
  const ours = new RegExp('^' + prefix(tag) + '(gate|ord|oneof)_([1-9][0-9]{0,9})(_[0-3])?_[a-f0-9]{16}$');
  const [names] = await c.query('SHOW DATABASES');
  for (const [name] of names) {
    const match = ours.exec(name);
    if (!match || (match[3] && match[1] !== 'ord')) continue;
    try { process.kill(Number(match[2]), 0); continue; }
    catch (e) { if (e.code !== 'ESRCH') continue; }
    const [users] = await c.query('SELECT ID FROM information_schema.PROCESSLIST WHERE DB = ? LIMIT 1', [name]);
    if (!users.length) {
      await c.query('DROP DATABASE ' + name);
      console.log('Removed interrupted release schema ' + name);
    }
  }
}

module.exports = { schema, clean };
if (require.main === module) (async () => {
  const port = Number(process.argv[2]);
  if (!Number.isInteger(port) || port < 1 || port > 65535) throw Error('supply a MySQL port');
  const c = await require('mysql2/promise').createConnection({
    host: '127.0.0.1', port, user: 'root', rowsAsArray: true,
  });
  try {
    const [[[version]]] = await c.query('SELECT VERSION()');
    if (!/^(8\.[04]|9)\./.test(version) || /nadb/i.test(version)) throw Error('expected MySQL 8.0, 8.4 or 9');
    await clean(c);
  } finally { await c.end(); }
})().catch(e => { console.error(e.message); process.exitCode = 2; });
