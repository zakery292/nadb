// Runs one part against both servers and keeps the count.
//
// A part is a module in parts/. Random parts only make text; everything that
// touches a server is here:
//   { name, about, tables, perRound, setup(r), next(r, i) }
//        setup: the statements that make and fill the tables of a round
//        next:  number i of the round: one statement, or { sql, params, after: [SELECT ...], ends }, where
//               `after` reads back what a write left behind; ends: an error is the round's last
//   { name, about, tables, file }          a fixed list, fixed/<file>.sql: one
//        statement a line, {db} is the database, `-- with [1]` its parameters
//   { name, about, tables, run(ctx) }      anything else (row locks)
// {db} in any statement is the database; with `second` there is another one
// beside it, {db}_two (or the name it gives: parts run at the same time).
// Optional: tol (for doubles), names (compare column names too).
const { write, inspect, target } = require('./after');
const fs = require('fs');
const path = require('path');
const { Server, makeDatabase, dropDatabase } = require('./server');
const { random } = require('./random');
const { compare, reasons, text } = require('./compare');

const SHOWN = 6; // new differences printed in full for each part

// MySQL's plan can change its answer (a lost row, a trailing space). When a
// value is wrong, MySQL is asked again without its joins by hash, its merged
// subqueries and the like; if it then agrees with nadb, the difference says so.
const PLAIN = "SET optimizer_switch = 'semijoin=off,materialization=off,block_nested_loop=off,derived_merge=off,subquery_to_derived=off,condition_fanout_filter=off,use_index_extensions=off,skip_scan=off,index_condition_pushdown=off,mrr=off'";
const plans = (mysql, sql, params) => async () => {
  if (!/^\(?SELECT\b/.test(sql)) return [];
  await mysql.ask(PLAIN);
  const other = await mysql.ask(sql, params);
  await mysql.ask('SET optimizer_switch = DEFAULT');
  return [other];
};

// The result can be text or binary. Round FLOAT back to its declared
// precision before comparing bits, including the sign of zero.
function bits(v, bytes = 8) {
  const b = Buffer.alloc(bytes);
  if (bytes === 4) b.writeFloatBE(v);
  else b.writeDoubleBE(v);
  return b.toString('hex');
}

class Tally {
  constructor(part, opt) {
    this.part = part; this.opt = opt; this.statements = 0; this.refusedByBoth = 0;
    this.closeFloats = []; this.after = []; this.fresh = []; this.known = {}; this.open = {}; this.planted = 0; this.missed = []; this.excused = [];
  }

  // Keep the write in the report for replay. Its rules cannot justify
  // the contents of the next result set. No current rule specifies the
  // exact rows and cells a write is allowed to change.
  read(sql, look, a, b, where, r) {
    return this.judge(sql, a, b, where, r, undefined, look);
  }

  /** Count one pair of answers; true when they are the same. */
  async judge(sql, a, b, where, r, again, read, orders) {
    // Fail closed for older generators providing only the combined label.
    if (read === undefined && /(?:^|: )\s*(?:INSERT|UPDATE|DELETE|REPLACE)\b/i.test(sql)) {
      read = /;\s*(SELECT \* FROM [^;]+)$/i.exec(sql)?.[1];
    }
    const how = { tol: this.part.tol, names: this.part.names };
    this.statements++;
    const near = [];
    const close = (row, k, v, w) => {
      if (!read && !b.real?.[k].stored) return;
      const nadb = bits(v, a.real?.[k].bytes), mysql = bits(w, b.real?.[k].bytes);
      if (nadb !== mysql) near.push({ row, column: b.names[k], nadb, mysql });
    };
    let d = compare(a, b, { ...how, close });
    if (near.length) this.closeFloats.push({ part: this.part.name, where, sql, cells: near });
    if (this.opt.plant && !d && r.chance(0.1)) await this.plant(sql, a, b, how, where, r, read);
    if (!d) { if (a.error) this.refusedByBoth++; return true; }
    if (d.kind === 'wrong' && again) d.otherPlan = (await again()).some((x) => !compare(a, x, how));
    if (orders?.length) d.orders = orders.map(x => x.done);
    const { cells, lengths, ...found } = { part: this.part.name, where, sql, ...d };
    if (read) {
      // Audit the old classification without running any confirmation
      // query from a write label, even one starting with SELECT.
      const former = this.opt.json && reasons(this.part.name, sql, d).find(k => !k.confirm);
      this.fresh.push({ ...found, read, ...(former && { formerly: former.id }) });
      return false;
    }
    const k = await this.confirmed(d, sql, a, how);
    if (!k) this.fresh.push(found);
    else {
      const list = k.open ? this.open : this.known;
      (list[k.id] ||= { count: 0, example: found }).count++;
    }
    return false;
  }

  /** The first entry that holds: one with `confirm` holds only when MySQL,
   *  asked the statement `confirm` makes of it (written around the MySQL
   *  behaviour the entry names), gives nadb's answer. */
  async confirmed(d, sql, a, how) {
    // A predicate pattern cannot prove which of the six fixture rows
    // matched or what the write count should have been.
    if (this.part.name === 'oneof' && ['wrong', 'digits', 'accepted', 'refused'].includes(d.kind)) return undefined;
    for (const k of reasons(this.part.name, sql, d)) if (await this.holds(k, sql, a, how)) return k;
    return undefined;
  }

  async holds(k, sql, a, how) {
    if (!k.confirm) return true;
    // Never a statement that writes: MySQL's tables would then have the
    // change twice, and all that is read after it would differ.
    if (!/^\s*\(*\s*(SELECT|WITH|VALUES|TABLE)\b/i.test(sql)) return false;
    const other = k.confirm(sql);
    if (!other || other === sql || !this.mysql) return false;
    return !compare(a, await this.mysql.ask(other), how);
  }

  /** --plant: spoil nadb's answer and see that it is noticed, and not
   *  excused by a rule for known differences. */
  async plant(sql, a, b, how, where, r, read) {
    const [what, spoiled] = spoil(a, r);
    this.planted++;
    const d = compare(spoiled, b, how);
    const k = d && !read && await this.confirmed(d, sql, spoiled, how);
    if (!d) this.missed.push({ what, where, sql, why: 'was not noticed' });
    else if (k) this.excused.push({ what, where, sql, read, id: k.id, fault: !!k.open, why: `would pass as ${k.open ? 'the known fault' : 'allowed'}, "${k.id}"` });
  }
}

/** A copy of an answer with one thing wrong in it. */
function spoil(a, r) {
  if (a.done) return ['another count of rows', { done: /\d/.test(a.done) ? a.done.replace(/\d+/, (n) => +n + 1) : 'ok 0 changed 0' }];
  if (a.error) return ['an answer for an error', { rows: [], types: [], names: [] }];
  if (!a.rows.length) return ['a row too many', { ...a, rows: [a.types.map(() => null)] }];
  return r.one(
    () => ['the last row lost', { ...a, rows: a.rows.slice(0, -1) }],
    () => ['a refusal', { error: 1105, message: 'planted' }],
    () => {
      const rows = a.rows.map((x) => [...x]), row = r.pick(rows), i = r.below(row.length), v = row[i];
      row[i] = v === null ? 0 : typeof v === 'number' ? (v === 0 ? 1 : -v) : typeof v === 'string' ? v + 'x' : null;
      return ['one value changed', { ...a, rows }];
    });
}

const fixed = (file) => fs.readFileSync(path.join(__dirname, '..', 'fixed', file + '.sql'), 'utf8')
  .split(/;[ \t]*(?:\n|$)/).map((s) => s.replace(/^\s*(--.*\n\s*)*/, '').trim()).filter((s) => s && !/^--/.test(s));

/** opt: { nadb, mysql, db, seed, seconds, plant, at: [round, number] or null, log } */
async function runPart(part, opt) {
  const tally = new Tally(part, opt), t0 = Date.now();
  // (Its own: parts run side by side, and each drops the one it had. One name
  // for all of them took it from the others, and what both servers refuse
  // counts as the same.)
  const two = `${opt.db}_${part.name}_two`;
  if (part.second) for (const at of [opt.nadb, opt.mysql]) await makeDatabase(at, two);
  const nadb = await new Server('nadb', opt.nadb, opt.db).open();
  const mysql = await new Server('mysql', opt.mysql, opt.db).open().catch((e) => { nadb.close(); throw e; });
  tally.mysql = mysql;
  const named = (sql) => sql.replace(/\{db\}_two/g, two).replace(/\{db\}/g, opt.db);
  const both = (sql, params) => Promise.all([nadb.ask(named(sql), params), mysql.ask(named(sql), params)]);
  const drop = async () => { for (const t of [...(part.tables || [])].reverse()) await both(`DROP TABLE IF EXISTS ${t}`); };
  const say = (sql, a, b) => { if (opt.at) opt.log(`${sql};${a ? `\n  -- nadb:  ${text(a)}\n  -- mysql: ${text(b)}` : ''}`); };
  try {
    if (part.run) await part.run({ tally, opt, named, random, open: async (at) => new Server(at, opt[at], opt.db).open() });
    else if (part.file) {
      const list = fixed(part.file);
      for (let i = 0; i < list.length && (!opt.at || i <= opt.at[1]); i++) {
        const [sql, params] = named(list[i]).split(' -- with ');
        const [a, b] = await both(sql, params && JSON.parse(params));
        say(list[i], a, b);
        await tally.judge(list[i], a, b, `0.${i}`, random(opt.seed, part.name, i, 'plant'), plans(mysql, sql, params && JSON.parse(params)));
      }
    } else await rounds();
    await drop();
    if (part.second) {
      for (const c of [nadb, mysql]) {
        const { rows } = await c.ask(`SELECT COUNT(*) FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = '${two}'`);
        if (Number(rows?.[0]?.[0]) !== 1) throw new Error(`${two} went away while ${part.name} ran (another compare.js with the same --db?): its answers are worth nothing`);
      }
      for (const at of [opt.nadb, opt.mysql]) await dropDatabase(at, two);
    }
  } finally { nadb.close(); mysql.close(); }
  tally.ms = Date.now() - t0;
  return tally;

  async function rounds() {
    const end = Date.now() + opt.seconds * 1000;
    let lost = 0;
    for (let round = opt.at ? opt.at[0] : 0; opt.at ? round === opt.at[0] : Date.now() < end; round++) {
      await drop();
      for (const sql of part.setup(random(opt.seed, part.name, round, 'setup'))) {
        const [a, b] = await both(sql);
        say(sql);
        const good = await tally.judge(sql, a, b, `${round}.0`, random('setup'));
        if (write(sql)) {
          await inspect([target(sql)], both, (look, x, y) => tally.read(`${sql}; ${look}`, look, x, y, `${round}.0`, random('setup', look)));
        }
        if (!good) { tally.incomplete = true; return; } // no use going on without the tables
      }
      for (let i = 0; i < part.perRound && (opt.at ? i <= opt.at[1] : Date.now() < end); i++) {
        const r = random(opt.seed, part.name, round, i);
        const made = part.next(r, i), q = typeof made === 'string' ? { sql: made } : made;
        // A repeat of a read needs its tables only, not the reads before it.
        if (opt.at && !q.after && !write(q.sql) && i < opt.at[1]) continue;
        const orders = await part.joinOrders?.(mysql, q.sql);
        const [a, b] = await both(q.sql, q.params);
        say(q.sql, a, b);
        const shown = q.params ? `${q.sql}   -- with ${JSON.stringify(q.params)}` : q.sql;
        let good = await tally.judge(shown, a, b, `${round}.${i}`, r, plans(mysql, named(q.sql), q.params), undefined, orders);
        let changed = write(q.sql);
        for (const look of (good && q.after) || []) {
          const [x, y] = await both(look);
          changed ||= write(look);
          const read = (changed || /^(ALTER|CREATE|DROP)\b/i.test(q.sql)) && /^SELECT\b/i.test(look) && /\bFROM\b/i.test(look);
          if (!await tally.judge(`${shown}; ${look}`, x, y, `${round}.${i}`, r, undefined, read && look)) { good = false; say(look, x, y); break; }
        }
        // (Last: it ends the warnings, ROW_COUNT() and FOUND_ROWS().)
        if (good && !/^\s*\(*\s*(SELECT|WITH|VALUES|TABLE|SHOW|SET)\b/i.test(q.sql)) {
          const look = 'SELECT LAST_INSERT_ID()', [x, y] = await both(look);
          if (!await tally.judge(`${shown}; ${look}`, x, y, `${round}.${i}`, r)) { good = false; say(look, x, y); }
        }
        // Read warnings and session counters first. A difference in
        // any of those, or even an error, must not hide changed rows.
        if (write(q.sql)) {
          const tables = part.written || part.tables;
          if (!tables?.length) throw new Error('No tables for ' + shown);
          const same = await inspect(tables, both, async (look, x, y) => {
            const where = `${round}.${i}`, sql = `${shown}; ${look}`;
            const ok = await tally.read(sql, look, x, y, where, random(opt.seed, part.name, round, i, look));
            if (!ok) { tally.after.push({ where, sql, earlier: !good }); say(look, x, y); }
            return ok;
          });
          if (!same) break;
        }
        if (a.error === 'no answer' && ++lost >= 3) { tally.incomplete = true; return; }
        if (a.error && q.ends) break;
        if (!good && q.after) break; // the tables are no longer the same: next round
      }
    }
  }
}

module.exports = { runPart, Tally, SHOWN };
