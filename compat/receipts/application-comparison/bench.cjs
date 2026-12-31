const fs = require("fs"),
  mysql = require("mysql2/promise"),
  { performance } = require("perf_hooks");
const engines = ["mysql", "nadb"],
  ports = [29306, 29404],
  eq = (x, y) => JSON.stringify(x) === JSON.stringify(y);
const connect = (i) =>
  mysql.createConnection({
    host: "127.0.0.1",
    port: ports[i],
    user: "root",
    charset: "utf8mb4",
    rowsAsArray: true,
    dateStrings: true,
    supportBigNumbers: true,
    bigNumberStrings: true,
  });
const sort = (r) => r.map((x) => JSON.stringify(x)).sort();
const runid = "app" + Date.now();
const control = process.argv.includes("--innodb");
const reports = {};
const pair = async (fn) => Promise.all([0, 1].map(fn));
async function query(c, sql) {
  let t = performance.now();
  try {
    let [r, f] = await c.query({ sql, timeout: 20000 });
    let ms = performance.now() - t;
    return Array.isArray(r)
      ? { ms, rows: r, fields: f.map((x) => x.name) }
      : {
          ms,
          count: r.affectedRows,
          id: r.insertId,
          warnings: r.warningStatus,
        };
  } catch (e) {
    if (!e.errno || e.fatal) throw e;
    return {
      ms: performance.now() - t,
      err: e.errno,
      state: e.sqlState,
      msg: e.message,
    };
  }
}
async function run(app, round) {
  const { setup, trace, mode } = require("./" + app + ".json"),
    name = runid + app + round;
  let c = await pair(connect),
    obs = await pair(connect);
  const tables = setup
    .filter((x) => /^CREATE TABLE/.test(x))
    .map((s) => s.split("`")[1]);
  const info = await pair(async (i) => {
    await c[i].query("CREATE DATABASE " + name + " CHARACTER SET utf8mb4");
    for (let conn of [c[i], obs[i]]) await conn.query("USE " + name);
    await c[i].query("SET sql_mode=''");
    for (let s of setup)
      await c[i].query(
        control && s.startsWith("CREATE TABLE")
          ? s.replace("ENGINE=MyISAM", "ENGINE=InnoDB")
          : s,
      );
    await c[i].query("SET sql_mode=?", [mode]);
    return (
      await c[i].query("SELECT version(),@@sql_mode,@@transaction_isolation")
    )[0][0];
  });
  const events = [],
    checks = [];
  async function check(table, at) {
    let rows = await pair(
      async (i) => (await obs[i].query("SELECT * FROM " + table))[0],
    );
    let [a, b] = rows.map(sort),
      same = eq(a, b);
    checks.push({
      at,
      table,
      same,
      n: [a.length, b.length],
      ...(!same
        ? {
            onlyMy: a.filter((x) => !b.includes(x)).slice(0, 2),
            onlyNa: b.filter((x) => !a.includes(x)).slice(0, 2),
          }
        : {}),
    });
  }
  if (!round) for (let table of tables) await check(table, "start");
  for (let j = 0; j < trace.length; j++) {
    const [phase, raw] = trace[j],
      sql = raw.startsWith("INSERT INTO oc_customer_wishlist ")
        ? raw.replace(/NOW\(\)/g, "'2026-01-15 12:00:00'")
        : raw;
    const op = sql.trim().split(/\s/)[0],
      write = /^(INSERT|UPDATE|DELETE)$/.test(op),
      a = [];
    for (let i of (j + round) % 2 ? [0, 1] : [1, 0])
      a[i] = await query(c[i], sql);
    const [m, n] = a,
      ok = !m.err && !n.err,
      ordered = /\bORDER\s+BY\b/i.test(sql) || op === "SHOW";
    const same =
      ok &&
      (write
        ? m.count === n.count
        : eq(ordered ? m.rows : sort(m.rows), ordered ? n.rows : sort(n.rows)));
    const labels = eq(m.fields, n.fields);
    const compact = (x) => ({ ...x, rows: x.rows?.length, fields: undefined });
    events.push({
      line: j + 1,
      phase,
      op,
      write,
      ok,
      same,
      labels,
      ordered,
      ids: m.id === n.id,
      m: compact(m),
      n: compact(n),
      ...(!write && ok && !same
        ? {
            samples: a.map((x) => x.rows.slice(0, 2)),
            bag: eq(sort(m.rows), sort(n.rows)),
          }
        : {}),
      ...(!labels ? { names: a.map((x) => x.fields) } : {}),
    });
    if (!round && write) {
      let table = sql.match(
        /^(?:INSERT INTO|DELETE FROM|UPDATE)\s+`?(\w+)/i,
      )[1];
      if (!tables.includes(table)) throw Error(table);
      await check(table, j + 1);
    }
  }
  for (let table of tables) await check(table, "end");
  await Promise.all([...c, ...obs].map((x) => x.end()));
  const r = { app, round, info, events, checks };
  reports[app + round] = r;
  fs.writeFileSync(
    control ? "innodb.json" : "results.json",
    JSON.stringify(reports),
  );
  console.log(
    app,
    round,
    events.length,
    events.filter((x) => !x.same).length,
    "different",
    checks.filter((x) => !x.same).length,
    "state mismatches",
    events.filter((x) => !x.labels).length,
    "label differences",
  );
}
(async () => {
  for (let r = 0; r <= Number(process.argv[2] || 0); r++)
    for (let app of control ? ["opencart"] : ["wordpress", "opencart"])
      await run(app, r);
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
