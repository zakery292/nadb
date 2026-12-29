// One connection to nadb or MySQL, and an answer in a form that compares.
//
// An answer is one of
//   { rows, types, names }        a result set
//   { done: 'ok 2 changed 1 id 7' }   a write, with the insert id of its packet
//   { error: 1146, message }      refused, with MySQL's number
//   { error: 'no answer', ... }   lost, or longer than the time limit
const mysql = require('mysql2/promise');

const TIMEOUT_MS = 30000;
const asText = { dateStrings: true, supportBigNumbers: true, bigNumberStrings: true, decimalNumbers: false, charset: 'utf8mb4', timezone: 'Z' };
// JSON as the text sent, marked: a driver that parses it would hide the
// order of names, 1 against 1.0, and JSON against a string.
const typeCast = (field, next) => (field.type === 'JSON' ? jsonText(field.string('utf8')) : next());
const jsonText = (s) => (s === null ? null : 'JSON ' + s);

class Server {
  constructor(name, at, database) { this.name = name; this.at = at; this.database = database; }

  async open() {
    this.conn = await mysql.createConnection({ ...asText, typeCast, maxPreparedStatements: 500, ...this.at, database: this.database });
    this.conn.on('error', () => {}); // the statement under way gets the error
    await this.conn.query("SET time_zone = '+00:00'");
    // What is asked here would fill the disk of a small MySQL with its log.
    if (this.name === 'mysql') await this.conn.query('SET SESSION sql_log_bin = 0').catch(() => {});
    return this;
  }

  /** Run one statement; `params` makes it a prepared one. Never throws. */
  async ask(sql, params) {
    return this.answered(() => (params ? this.conn.execute({ sql, rowsAsArray: true }, params) : this.conn.query({ sql, rowsAsArray: true })));
  }

  /** Run what `conn.prepare` gave. (`ask` leaves it to the driver whether it
   *  prepares again.) */
  async run(statement, params) {
    // (Its rows come by name.)
    const listed = ([r, fields]) => [Array.isArray(r) ? r.map((x) => fields.map((f) => x[f.name])) : r, fields];
    return this.answered(() => statement.execute(params).then(listed));
  }

  async answered(start) {
    if (!this.conn) { try { await this.open(); } catch (e) { return { error: 'no answer', message: `cannot connect: ${e.code || e.message}` }; } }
    let timer;
    const late = new Promise((_, no) => { timer = setTimeout(() => no(Object.assign(new Error(`no answer in ${TIMEOUT_MS / 1000} s`), { fatal: true })), TIMEOUT_MS); });
    try {
      const work = start();
      work.catch(() => {});
      return answer(await Promise.race([work, late]));
    } catch (e) {
      if (e.fatal || !e.errno || e.errno < 0) { this.close(); return { error: 'no answer', message: e.message }; }
      return { error: e.errno, message: e.message };
    } finally { clearTimeout(timer); }
  }

  close() { if (this.conn) this.conn.destroy(); this.conn = null; }
}

function answer([r, fields]) {
  if (!Array.isArray(r)) return { done: `ok ${r.affectedRows} changed ${r.changedRows} id ${r.insertId}` };
  const columns = fields || [];
  const result = { rows: r, types: columns.map(typeName), names: columns.map(f => f.name) };
  // Keep the wire precision for diagnostics without changing the public
  // type categories. A base column also has an original table and name.
  if (result.types.includes('double')) {
    result.real = columns.map(f => ({ bytes: f.columnType === 4 ? 4 : 8, stored: !!(f.orgTable && f.orgName) }));
  }
  return result;
}

const INTS = { 1: 'int', 2: 'int', 3: 'int', 8: 'int', 9: 'int', 13: 'year', 16: 'bit' };
/** The kind of a column, as far as a program can notice it. */
function typeName(f) {
  const t = f.columnType;
  if (INTS[t]) return INTS[t] + (INTS[t] === 'int' && f.flags & 32 ? ' unsigned' : '');
  if (t === 246 || t === 0) return `decimal(${f.decimals})`;
  if (t === 4 || t === 5) return 'double';
  if (t === 6) return 'null';
  if (t === 10) return 'date';
  if (t === 11) return `time(${f.decimals})`;
  if (t === 12 || t === 7) return `datetime(${f.decimals})`;
  if (t === 245) return 'json';
  return 'text';
}

/** Make the database on a server (nadb keeps none without tables). */
async function makeDatabase(at, name) {
  const c = await mysql.createConnection(at);
  try { await c.query(`CREATE DATABASE IF NOT EXISTS \`${name}\``); } finally { await c.end(); }
}

/** The one a part had beside it. */
async function dropDatabase(at, name) {
  const c = await mysql.createConnection(at);
  try { await c.query(`DROP DATABASE IF EXISTS \`${name}\``); } finally { await c.end(); }
}

module.exports = { Server, makeDatabase, dropDatabase };
