// What `serve` needs for a node of a new cluster: --new-cluster, if this
// binary knows it (one from before 29 December 2026 does not). It does no
// harm to a node that has its data.
const fs = require('fs');
module.exports = (bin) => (fs.readFileSync(bin).includes('--new-cluster') ? ['--new-cluster'] : []);
