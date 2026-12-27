// Command-line options. An unknown option is an error, not silently ignored.
// values: options that take a value; flags: options that do not.
function parse(argv, { values = [], flags = [], usage }) {
  const words = [], opt = {};
  const stop = (why) => { console.error(`${why}\n\n${usage}`); process.exit(2); };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (!a.startsWith('--')) { words.push(a); continue; }
    const name = a.slice(2);
    if (name === 'help') { console.log(usage); process.exit(0); }
    if (flags.includes(name)) { opt[name] = true; continue; }
    if (!values.includes(name)) stop(/pass|pwd/i.test(name) ? 'A password is never an option: use the environment.' : `Unknown option ${a}`);
    if (i + 1 >= argv.length) stop(`${a} needs a value`);
    opt[name] = argv[++i];
  }
  const number = (name, otherwise) => {
    if (opt[name] === undefined) return otherwise;
    const n = Number(opt[name]);
    if (!(n > 0)) stop(`--${name} needs a number above 0`);
    return n;
  };
  return { words, opt, number, stop };
}

/** HOST:PORT to what mysql2 wants. */
function address(hp, user, password) {
  const at = hp.lastIndexOf(':');
  return { host: at < 0 ? hp : hp.slice(0, at), port: at < 0 ? 3306 : Number(hp.slice(at + 1)), user: user || 'root', password: password || '' };
}

module.exports = { parse, address };
