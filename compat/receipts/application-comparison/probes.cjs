const mysql = require("mysql2/promise"),
  fs = require("fs"),
  wp = require("./wordpress.json"),
  oc = require("./opencart.json");
const probes = [];
async function run(port) {
  const connect = () =>
    mysql.createConnection({
      host: "127.0.0.1",
      user: "root",
      port,
      rowsAsArray: true,
      dateStrings: true,
    });
  const a = await connect(),
    b = await connect(),
    name = "probe" + Date.now();
  await a.query("CREATE DATABASE " + name);
  for (const c of [a, b]) await c.query("USE " + name);
  const res = [];
  async function step(label, c, sql, expected) {
    let got, state;
    try {
      const [r] = await c.query(sql);
      got = Array.isArray(r) ? r : r.affectedRows;
    } catch (e) {
      if (!e.errno) throw e;
      got = e.errno;
      state = e.sqlState;
    }
    res.push({
      label,
      sql,
      got,
      state,
      expected,
      pass: JSON.stringify(got) === JSON.stringify(expected),
    });
  }
  await a.query("SET sql_mode=''");
  for (let s of wp.setup) await a.query(s);
  const schema =
    "SELECT DISTINCT t.term_id FROM wp_terms AS t ORDER BY t.name ASC";
  for (let mode of [wp.mode, wp.mode + ",ONLY_FULL_GROUP_BY"]) {
    await a.query("SET sql_mode=?", [mode]);
    for (const sql of [schema, wp.trace[76][1]])
      await step(
        "mode " + mode,
        a,
        sql,
        mode.includes("ONLY_FULL") ? 3065 : [],
      );
  }
  for (let c of [a, b]) await c.query("SET sql_mode=?", [wp.mode]);
  const read = "SELECT option_value FROM wp_options WHERE option_name='test'";
  const upd = (v) =>
    "UPDATE wp_options SET option_value='" + v + "' WHERE option_name='test'";
  const ins =
    "INSERT INTO wp_options (option_name,option_value) VALUES ('test','start')";
  await a.query(ins);
  await a.beginTransaction();
  await step("write", a, upd("pending"), 1);
  await step("own write", a, read, [["pending"]]);
  await step("other connection before commit", b, read, [["start"]]);
  await a.query("SAVEPOINT phase1");
  await a.query("DELETE FROM wp_options WHERE option_name='test'");
  await step("temporary delete", a, read, []);
  await a.query("ROLLBACK TO SAVEPOINT phase1");
  await step("savepoint restored", a, read, [["pending"]]);
  await a.commit();
  await step("visible after commit", b, read, [["pending"]]);
  await a.beginTransaction();
  await a.query(upd("temporary"));
  await a.rollback();
  await step("rollback", b, read, [["pending"]]);
  await b.beginTransaction();
  await step("snapshot before", b, read, [["pending"]]);
  await a.query(upd("second"));
  await step("repeatable read", b, read, [["pending"]]);
  await b.commit();
  await step("fresh read", b, read, [["second"]]);
  await a.beginTransaction();
  await step("duplicate key", a, ins, 1062);
  await step("after duplicate", a, read, [["second"]]);
  await a.rollback();
  await step("missing column", a, "SELECT unknown_field FROM wp_options", 1054);
  await step("missing table", a, "SELECT * FROM absent_table", 1146);
  await step("invalid SQL", a, "SELECT FROM wp_options", 1064);
  await step("after errors", b, read, [["second"]]);
  await a.query("SET sql_mode=''");
  for (let s of oc.setup)
    if (s.includes("`oc_product_image`")) await a.query(s);
  for (let i of [14, 21, 28, 35]) {
    const sql = oc.trace[i][1],
      [rows] = await a.query(sql);
    res.push({
      label: "image order",
      sql,
      rows,
      sorted: rows.every((r, j) => j === 0 || r[3] >= rows[j - 1][3]),
      tieBreak: (await a.query(sql + ", product_image_id ASC"))[0],
    });
  }
  await a.end();
  await b.end();
  return res;
}
(async () => {
  for (let p of [29306, 29404]) probes.push(await run(p));
  fs.writeFileSync("probes.json", JSON.stringify(probes, null, 2));
  for (let i in probes[0])
    console.log(
      probes[0][i].label,
      ...probes.map((r) =>
        JSON.stringify(r[i].got ?? r[i].rows.map((x) => x[3])),
      ),
    );
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
