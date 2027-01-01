// Every kind of number the binary protocol can carry, bound into a column of
// every type: INSERT, UPDATE, ON DUPLICATE KEY UPDATE and comparisons in
// WHERE, strict and not, on MySQL 9.7.4 and on nadb. The value, the warnings,
// the error and the rows found are to be the same.
//   node compat/number-binds.js MYSQL_PORT NADB_PORT [--before PORT] [--only COLUMN_TYPE] [--kept] [-v]
// It speaks the protocol itself, for a program's own library sends only some
// of the types (mysql2 sends a JavaScript number as a DOUBLE). Each statement
// is prepared anew; --kept: once for all values of a column. --before: an nadb
// of an earlier build; what was right there and is wrong now is a fault, known
// or not. --random: that many statements by chance instead, with and without an
// index, one value or several of any type in turn; there only what --before had
// right is a fault. All on this machine, root without a password. Makes the database
// w_number_binds and drops it.
'use strict';
const net = require('node:net');

const arg = (n, d) => { const i = process.argv.indexOf(n); return i < 0 ? d : process.argv[i + 1]; };
const [MY, NADB] = process.argv.slice(2, 4).map(Number);
const BEFORE = Number(arg('--before', 0)), ONLY = arg('--only'), KEPT = process.argv.includes('--kept'), ALL = process.argv.includes('-v');
const RANDOM = Number(arg('--random', 0)), SEED = Number(arg('--seed', 1));
const DB = `w_number_binds${RANDOM ? SEED : KEPT ? '_kept' : ''}`;
if (!MY || !NADB) throw Error('expected MYSQL_PORT NADB_PORT');

// As much of a client as this needs.
class Client {
  static open(port) {
    const c = new Client();
    c.left = Buffer.alloc(0); c.packets = []; c.wait = null;
    c.socket = net.connect(port, '127.0.0.1');
    c.socket.setNoDelay(true);
    c.socket.on('data', (d) => {
      c.left = Buffer.concat([c.left, d]);
      while (c.left.length >= 4 && c.left.length >= 4 + c.left.readUIntLE(0, 3)) {
        const n = c.left.readUIntLE(0, 3);
        c.seq = c.left[3];
        c.packets.push(c.left.subarray(4, 4 + n));
        c.left = c.left.subarray(4 + n);
      }
      if (c.packets.length && c.wait) { const w = c.wait; c.wait = null; w[0](); }
    });
    const end = (e) => { c.dead = e || Error(`port ${port} closed the connection`); if (c.wait) c.wait[1](c.dead); };
    c.socket.on('error', end); c.socket.on('close', () => end());
    return c.login().then(() => c);
  }
  async next() {
    if (!this.packets.length) { if (this.dead) throw this.dead; await new Promise((...f) => { this.wait = f; }); }
    return this.packets.shift();
  }
  send(body, seq = 0) {
    const head = Buffer.alloc(4);
    head.writeUIntLE(body.length, 0, 3); head[3] = seq;
    this.socket.write(Buffer.concat([head, body]));
  }
  async login() {
    await this.next();
    // Long password, protocol 4.1, transactions, secure connection, plugins.
    const head = Buffer.alloc(32);
    head.writeUInt32LE(0x1 | 0x200 | 0x2000 | 0x8000 | 0x80000, 0); head.writeUInt32LE(1 << 24, 4); head[8] = 255;
    this.send(Buffer.concat([head, Buffer.from('root\0\0caching_sha2_password\0')]), 1);
    for (;;) {
      const p = await this.next();
      if (p[0] === 0) return;
      if (p[0] === 255) throw Error(p.toString('utf8', 9));
      if (p[0] === 254) this.send(Buffer.alloc(0), this.seq + 1);
    }
  }
  static number(p, at) {
    const k = p[at];
    return k < 251 ? [k, at + 1] : k === 251 ? [null, at + 1] : k === 252 ? [p.readUInt16LE(at + 1), at + 3] : [p.readUIntLE(at + 1, 3), at + 4];
  }
  // The answer: an error, a count, or rows (of a text query their values).
  async answer(text) {
    let p = await this.next();
    if (p[0] === 255) return { error: [p.readUInt16LE(1), p.toString('utf8', 9)] };
    if (p[0] === 0) return { rows: Client.number(p, 1)[0] };
    for (let n = p[0]; n >= 0; n--) await this.next();
    const rows = [];
    while ((p = await this.next())[0] !== 254 || p.length > 8) {
      if (p[0] === 255) return { error: [p.readUInt16LE(1), p.toString('utf8', 9)] };
      const row = [];
      if (text) for (let at = 0, n; at < p.length;) { [n, at] = Client.number(p, at); row.push(n === null ? null : p.toString('latin1', at, at + n)); at += n || 0; }
      else row.push(p.toString('hex', 2));
      rows.push(row);
    }
    return { rows };
  }
  query(sql) { this.send(Buffer.concat([Buffer.from([3]), Buffer.from(sql)])); return this.answer(true); }
  async ok(sql) { const r = await this.query(sql); if (r.error) throw Error(`${r.error[1]}: ${sql}`); return r.rows; }
  async prepare(sql) {
    this.send(Buffer.concat([Buffer.from([22]), Buffer.from(sql)]));
    const p = await this.next();
    if (p[0] === 255) throw Error(`${p.toString('utf8', 9)}: ${sql}`);
    const columns = p.readUInt16LE(5), params = p.readUInt16LE(7);
    for (const n of [params, columns]) if (n) for (let i = 0; i <= n; i++) await this.next();
    return { id: p.readUInt32LE(1), params };
  }
  execute({ id, params }, b) {
    const head = Buffer.alloc(10);
    head[0] = 23; head.writeUInt32LE(id, 1); head.writeUInt32LE(1, 6);
    const none = b.data === null, one = Buffer.from([b.type, b.unsigned ? 128 : 0]);
    this.send(Buffer.concat([head, Buffer.from([none ? (1 << params) - 1 : 0, 1]), ...Array(params).fill(one), ...(none ? [] : Array(params).fill(b.data))]));
    return this.answer(false);
  }
  close({ id }) { const b = Buffer.alloc(5); b[0] = 25; b.writeUInt32LE(id, 1); this.send(b); }
}

const COLUMNS = {
  'BIT(1)': ["b'0'", "b'1'"], 'BIT(8)': ['0', '1', '48', '255'], 'BIT(64)': ['0', '1', '48', '18446744073709551615'],
  "ENUM('a','b','1','0')": ["'a'", "'b'", "'1'", "'0'"], "SET('a','b','1')": ["''", "'a'", "'a,b'", "'1'"],
  YEAR: ['0', '2000', '2001', '2024'], DATE: ["'2024-02-03'", "'2001-01-01'", "'0000-00-00'"], TIME: ["'00:00:00'", "'00:00:01'", "'12:10:11'"], DATETIME: ["'2024-02-03 00:00:00'", "'2024-02-03 04:05:06'", "'0000-00-00 00:00:00'"], TIMESTAMP: ["'2024-02-03 00:00:00'", "'2001-01-01 00:00:00'"],
  JSON: ["'0'", "'1'", "'1.5'", "'\"1\"'", "'true'"], 'CHAR(4)': ["'0'", "'1'", "'1.5'", "'a'", "''"], 'VARCHAR(20)': ["'0'", "'1'", "'01'", "'1.0'", "'a'"], TEXT: ["'0'", "'1'", "'1.50'"], 'BINARY(3)': ["'0'", "'1'", "'1.5'"], 'VARBINARY(20)': ["'0'", "'1'", "'1.0'"], BLOB: ["'0'", "'1'", "'a'"],
  'DECIMAL(5,2)': ['0', '1', '1.5', '-1'], 'DECIMAL(30,10)': ['0', '1', '1.5', '18446744073709551615'], DOUBLE: ['0', '1', '1.5', '-1'], FLOAT: ['0', '1', '1.5', '0.1'],
  TINYINT: ['0', '1', '-1', '127'], 'TINYINT UNSIGNED': ['0', '1', '255'], SMALLINT: ['0', '1', '-1'], 'SMALLINT UNSIGNED': ['0', '1', '65535'], MEDIUMINT: ['0', '1', '-1'], 'MEDIUMINT UNSIGNED': ['0', '1'], INT: ['0', '1', '-1', '48'], 'INT UNSIGNED': ['0', '1', '4294967295'], BIGINT: ['0', '1', '-1', '9223372036854775807'], 'BIGINT UNSIGNED': ['0', '1', '18446744073709551615'],
};

const BINDS = [{ name: 'NULL', type: 6, data: null }, { name: 'NULL as LONG', type: 3, data: null }];
const whole = (name, type, bytes, l) => {
  for (const unsigned of [false, true]) for (const v of l) {
    const n = BigInt(v), bits = BigInt(bytes * 8);
    if (unsigned ? n < 0n || n >> bits : n < -(1n << (bits - 1n)) || n >> (bits - 1n)) continue;
    const data = Buffer.alloc(8);
    data.writeBigUInt64LE(BigInt.asUintN(64, n));
    BINDS.push({ name: `${name}${unsigned ? ' UNSIGNED' : ''} ${v}`, type, unsigned, data: data.subarray(0, bytes) });
  }
};
whole('TINY', 1, 1, [0, 1, 2, -1, 24, 48, 127, 255]);
whole('SHORT', 2, 2, [0, 1, 2024, -1, 300]);
whole('LONG', 3, 4, [0, 1, 20240203, 121011, -5, 4294967295]);
whole('LONGLONG', 8, 8, ['0', '1', '-1', '48', '2024', '20240203040506', '9223372036854775807', '18446744073709551615']);
for (const v of [0, -0, 1, 2, -1, 0.5, 1.5, 2.5, -0.4, 48, 255, 2024, 20240203, 121011, 20240203040506, 1e10, 1e20, 1e300, 0.1]) {
  const d = Buffer.alloc(8), f = Buffer.alloc(4);
  d.writeDoubleLE(v); BINDS.push({ name: `DOUBLE ${Object.is(v, -0) ? '-0' : v}`, type: 5, data: d });
  if (Math.abs(v) < 1e30) { f.writeFloatLE(v); BINDS.push({ name: `FLOAT ${Object.is(v, -0) ? '-0' : v}`, type: 4, data: f }); }
}
const words = (name, type, l) => l.forEach((v) => BINDS.push({ name: `${name} ${JSON.stringify(v)}`, type, data: Buffer.concat([Buffer.from([v.length]), Buffer.from(v)]) }));
words('NEWDECIMAL', 246, ['0', '0.00', '1', '1.5', '2.50', '-1', '48', '2024', '20240203', '20240203040506', '18446744073709551615', '99999999999999999999']);
words('VAR_STRING', 253, ['0', '1', '48', '2024', '1.5']);
words('NEWDECIMAL', 246, ['2000.4', '2000.5', '2000.6', '0.1']);
for (const v of [2000.4, 2000.5, 2000.6, 2001.5]) { const d = Buffer.alloc(8); d.writeDoubleLE(v); BINDS.push({ name: `DOUBLE ${v}`, type: 5, data: d }); }
// Texts that are no number and bytes (in mysql2 a Buffer, as it reads a BIT).
if (RANDOM) {
  words('VAR_STRING', 253, ['\0', '\x01', '\0\x01', '\0\0\0\0\0\0\0\x01', '', '01', 'a']);
  words('BLOB', 252, ['\0', '\x01', '1', '0', '\0\0\0\0\0\0\0\x01']);
  BINDS.push({ name: 'BLOB ff', type: 252, data: Buffer.from([1, 255]) }, { name: 'VAR_STRING ff', type: 253, data: Buffer.from([1, 255]) });
}

const FORMS = [
  ['INSERT', 'INSERT INTO t (id, v) VALUES (1, ?)'], ['INSERT IGNORE', 'INSERT IGNORE INTO t (id, v) VALUES (1, ?)'],
  ['UPDATE', 'UPDATE t SET v = ? WHERE id = 1', 'INSERT INTO t VALUES (1, NULL)'],
  ['ON DUPLICATE', 'INSERT INTO t (id) VALUES (1) ON DUPLICATE KEY UPDATE v = ?', 'INSERT INTO t VALUES (1, NULL)'],
  ['=', 'SELECT id FROM f WHERE v = ? ORDER BY id'], ['<', 'SELECT id FROM f WHERE v < ? ORDER BY id'], ['>', 'SELECT id FROM f WHERE v > ? ORDER BY id'], ['>=', 'SELECT id FROM f WHERE v >= ? ORDER BY id'], ['IN', 'SELECT id FROM f WHERE v IN (?, ?) ORDER BY id'],
  ['UPDATE WHERE', 'UPDATE f SET n = n + 1 WHERE v = ?'],
];

// What nadb does otherwise and says so in docs/known-faults.md.
const MOMENT = ['DATE', 'TIME', 'DATETIME', 'TIMESTAMP'], READS = ['=', '<', '>', '>=', 'IN'];
const DATES = / "?(-?0|20240203|121011|20240203040506)"?$/;
const less = (r) => JSON.stringify({ ...r, told: r.told?.length ? 'some' : 'none' });
const KNOWN = [
  { name: 'the same warning twice, or another number of them in a SELECT', is: (x, want, got) => want.told && got.told && less(want) === less(got) && (READS.includes(x.form) || x.op || x.form === 'UPDATE WHERE' || new Set(want.told.map(String)).size === new Set(got.told.map(String)).size) },
  { name: 'words of an error or warning', is: (x, want, got) => want.error && want.error[0] === got.error?.[0] },
  { name: 'a number that is no date or time in WHERE gives no row, or 1292', is: (x, want, got) => MOMENT.includes(x.type) && !DATES.test(x.bind) && (got.error ? got.error[0] === 1292 && x.form === 'UPDATE WHERE' : READS.includes(x.form) || x.form === 'UPDATE WHERE' && got.rows === 0) },
  { name: 'a date or time IN (0) does not find the zero date', is: (x) => MOMENT.includes(x.type) && x.form === 'IN' && / "?-?0"?$/.test(x.bind) },
  { name: 'a FLOAT of 14 digits is no date', is: (x) => MOMENT.includes(x.type) && x.bind === 'FLOAT 20240203040506' },
  { name: 'a TIME beside a number that is a date', is: (x) => x.type === 'TIME' && /20240203/.test(x.bind) },
  { name: 'a BIGINT UNSIGNED past 2^63 for a TIME is below zero in MySQL', is: (x) => x.type === 'TIME' && x.bind === 'LONGLONG UNSIGNED 18446744073709551615' },
  { name: '-0 is stored as 0', is: (x) => /^(DOUBLE|FLOAT) -0$/.test(x.bind) },
  { name: 'a DOUBLE too long for a short text is not written shorter', is: (x, want, got) => /CHAR|BINARY/.test(x.type) && /^(DOUBLE|FLOAT)/.test(x.bind) && (got.error?.[0] === 1406 || got.told?.some((w) => w[1] === '1265')) },
  { name: 'a DECIMAL out of range for a BIT: another code, and -1 fits a BIT(64)', is: (x) => /^BIT/.test(x.type) && /^NEWDECIMAL "(-1|9{20})"/.test(x.bind) },
  { name: 'the text 1.5 beside a BIT or YEAR', is: (x) => /^BIT|^YEAR/.test(x.type) && x.bind === 'VAR_STRING "1.5"' },
  { name: 'YEAR > or <> 1 to 99 is that year of this century, in MySQL only by an index', is: (x) => x.type === 'YEAR' && /^[<>]?[>=]/.test((x.op || x.form).replace('? =', '-')) && !['=', '<='].includes(x.op || x.form) && / "?\d\d?(\.\d+)?"?$/.test(x.bind) },
  { name: 'an integer past 32767 beside a YEAR, which MySQL wraps', is: (x) => x.type === 'YEAR' && /^(LONG|VAR)/.test(x.bind) && Number(x.bind.match(/(\d+)"?$/)?.[1]) > 32767 },
  { name: 'a DOUBLE too big for a TIME finds a row in a lax UPDATE', is: (x) => x.type === 'TIME' && x.form === 'UPDATE WHERE' && x.mode === '' && /^(DOUBLE|FLOAT) 1e?[+0]/.test(x.bind) },
  { name: "the text '0' = a YEAR is 2000 in MySQL, 0000 in an IN", is: (x) => x.type === 'YEAR' && x.bind === 'VAR_STRING "0"' },
];

async function run(c, form, kept, b) {
  const [, sql, before] = form, reads = sql.includes(' f ');
  if (!reads) { await c.ok('DELETE FROM t'); if (before) await c.ok(before); }
  const s = kept || await c.prepare(sql);
  const r = await c.execute(s, b);
  if (!kept) c.close(s);
  if (!r.error) r.told = await c.ok('SHOW WARNINGS');
  if (!reads) r.value = (await c.ok('SELECT v FROM t'))[0];
  return r;
}

// Statements by chance, each given one value or (every other one) several of
// any type in turn, on a column with an index and one without.
async function random(each, judge) {
  let seed = SEED >>> 0, done = 0;
  const pick = (l) => { seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0; return l[Math.floor(seed / 2 ** 32 * l.length)]; };
  const types = Object.keys(COLUMNS).filter((t) => !ONLY || ONLY === t);
  await each((c) => c.ok("SET sql_mode = ''"));
  for (const [n, t] of types.entries()) for (const k of ['f', 'k']) await each(async (c) => {
    await c.ok(`CREATE TABLE ${k}${n} (id INT PRIMARY KEY, v ${t} NULL, n INT NOT NULL DEFAULT 0${k === 'k' && !/TEXT|BLOB|JSON/.test(t) ? ', KEY (v)' : ''})`);
    await c.ok(`INSERT INTO ${k}${n} (id, v) VALUES ${[...COLUMNS[t], 'NULL'].map((v, i) => `(${i + 1}, ${v})`).join(', ')}`);
  });
  while (done < RANDOM) {
    const type = pick(types), t = pick(['f', 'k']) + types.indexOf(type), mode = pick(['STRICT_TRANS_TABLES', '']);
    const form = pick(['=', '<>', '<', '<=', '>', '>=', 'IN', 'NOT IN', 'BETWEEN', '? =', 'SET', 'INSERT']), verb = form === 'SET' ? 'UPDATE' : form === 'INSERT' ? form : pick(['SELECT', 'UPDATE', 'DELETE']);
    const where = { IN: 'v IN (?, ?)', 'NOT IN': 'v NOT IN (?, ?)', BETWEEN: 'v BETWEEN ? AND ?', '? =': '? = v' }[form] || `v ${form} ?`;
    const sql = form === 'SET' ? `UPDATE ${t} SET v = ? WHERE id = 1` : form === 'INSERT' ? `INSERT INTO ${t} (id, v) VALUES (99, ?)` : { SELECT: `SELECT id FROM ${t} WHERE ${where} ORDER BY id`, UPDATE: `UPDATE ${t} SET n = n + 1 WHERE ${where}`, DELETE: `DELETE FROM ${t} WHERE ${where}` }[verb];
    await each((c) => c.ok(`SET sql_mode = '${mode}'`));
    const kept = await each((c) => c.prepare(sql)), told = [];
    for (let k = pick([1, 1, 1, 4, 5, 6]); k > 0; k--) {
      const b = pick(BINDS);
      told.push(b.name);
      const r = await each(async (c, i) => {
        if (verb !== 'SELECT') await c.ok('BEGIN');
        const r = await c.execute(kept[i], b);
        if (!r.error) r.told = await c.ok('SHOW WARNINGS');
        if (['SET', 'INSERT'].includes(form)) r.value = (await c.ok(`SELECT v FROM ${t} WHERE id IN (1, 99) ORDER BY id DESC LIMIT 1`))[0];
        else if (verb !== 'SELECT' && !r.error) r.left = (await c.ok(`SELECT id, n FROM ${t} ORDER BY id`)).join(' ');
        if (verb !== 'SELECT') await c.ok('ROLLBACK');
        return r;
      });
      judge({ type, mode, form: verb === 'SELECT' || verb === 'INSERT' ? form : form === 'SET' ? 'UPDATE' : 'UPDATE WHERE', op: form, bind: b.name, before: told.slice(0, -1) }, r, ` ${sql} after [${told.slice(0, -1).join(', ')}]`);
      done++;
    }
    await each((c, i) => c.close(kept[i]));
  }
}

(async () => {
  const all = await Promise.all([MY, NADB, ...(BEFORE ? [BEFORE] : [])].map(Client.open));
  const each = (f) => Promise.all(all.map(f));
  await each(async (c) => { await c.ok(`DROP DATABASE IF EXISTS ${DB}`); await c.ok(`CREATE DATABASE ${DB}`); await c.ok(`USE ${DB}`); });
  const known = new Map();
  let wrong = 0, worse = 0, same = 0;
  const judge = (x, [want, got, was], note = '') => {
    const [a, b, z] = [want, got, was].map((r) => JSON.stringify(r));
    if (a === b) { same++; return; }
    const why = KNOWN.find((k) => k.is(x, want, got)), lost = BEFORE && a === z;
    if (lost) worse++;
    if (why) known.set(why.name, (known.get(why.name) || 0) + 1); else wrong++;
    if (!why || lost || ALL) console.log(`${lost ? 'WORSE ' : ''}${why ? `known (${why.name})` : 'DIFFERENT'} | ${x.type} | ${x.form} | ${x.bind} | '${x.mode}'${note}\n  MySQL  ${a}\n  nadb   ${b}${z && z !== b ? `\n  before ${z}` : ''}`);
  };
  if (RANDOM) await random(each, judge);
  for (const [type, rows] of RANDOM ? [] : Object.entries(COLUMNS)) {
    if (ONLY && ONLY !== type) continue;
    await each(async (c) => {
      await c.ok("SET sql_mode = ''");
      await c.ok('DROP TABLE IF EXISTS t, f');
      await c.ok(`CREATE TABLE t (id INT PRIMARY KEY, v ${type} NULL)`);
      await c.ok(`CREATE TABLE f (id INT PRIMARY KEY, v ${type} NULL, n INT NOT NULL DEFAULT 0)`);
      await c.ok(`INSERT INTO f (id, v) VALUES ${rows.map((v, i) => `(${i + 1}, ${v})`).join(', ')}`);
    });
    for (const mode of ['STRICT_TRANS_TABLES', '']) {
      await each((c) => c.ok(`SET sql_mode = '${mode}'`));
      for (const form of FORMS) {
        const kept = KEPT ? await each((c) => c.prepare(form[1])) : [];
        for (const b of BINDS) {
          judge({ type, mode, form: form[0], bind: b.name }, await each((c, i) => run(c, form, kept[i], b)));
        }
        kept.forEach((s, i) => all[i].close(s));
      }
    }
  }
  await each(async (c) => { await c.ok(`DROP DATABASE ${DB}`); c.socket.destroy(); });
  for (const [n, k] of known) console.log(`known: ${n}: ${k}`);
  console.log(`${same} of ${same + wrong + [...known.values()].reduce((a, b) => a + b, 0)} the same, ${wrong} different and not known${BEFORE ? `, ${worse} right before and wrong now` : ''}`);
  process.exit(worse || wrong && !RANDOM ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
