// A random source that is the same for the same key on every machine. Every
// statement has a source of its own, made from seed, part, round and number,
// so one statement can be made again without those before it.
function random(...key) {
  let h = 2166136261;
  for (const ch of key.join('/')) h = Math.imul(h ^ ch.charCodeAt(0), 16777619);
  let s = h >>> 0;
  const next = () => { // mulberry32
    s = (s + 0x6D2B79F5) | 0;
    let t = Math.imul(s ^ (s >>> 15), 1 | s);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return (t ^ (t >>> 14)) >>> 0;
  };
  const below = (n) => Math.floor(next() / 4294967296 * n);
  return {
    below,                                        // 0 .. n-1
    pick: (list) => list[below(list.length)],
    one: (...makers) => makers[below(makers.length)](), // call one of them
    times: (n, make) => Array.from({ length: n }, (_, i) => make(i)),
    chance: (p) => next() / 4294967296 < p,
    shuffle: (list) => { const a = [...list]; for (let i = a.length - 1; i > 0; i--) { const j = below(i + 1); [a[i], a[j]] = [a[j], a[i]]; } return a; },
  };
}
module.exports = { random };
