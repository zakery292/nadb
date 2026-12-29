// What `serve` needs for a node of a new cluster: --new-cluster, if this
// binary knows it (one from before 29 December 2026 does not). It does no
// harm to a node that has its data.
const fs = require('fs');
module.exports = (bin) => (fs.readFileSync(bin).includes('--new-cluster') ? ['--new-cluster'] : []);
// For a node that is to join later than the others: started once BEFORE them,
// it is a new one. One that starts first when they have a log already gets a
// copy, and gives no vote for 30 s: `start` starts it and gives the process.
module.exports.before = async (bin, dir, start) => {
  if (!module.exports(bin).length) return;
  const node = start(), wait = (ms) => new Promise((r) => setTimeout(r, ms));
  for (let i = 0; i < 300 && !fs.existsSync(`${dir}/node`) && node.exitCode == null; i++) await wait(100);
  if (!fs.existsSync(`${dir}/node`)) throw new Error('a new node did not start');
  if (node.exitCode == null) { node.kill('SIGKILL'); await new Promise((r) => (node.signalCode ? r() : node.once('exit', r))); }
};
