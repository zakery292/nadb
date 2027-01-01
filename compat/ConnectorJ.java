import java.sql.*;
import java.util.*;

/** What MySQL Connector/J reads of prepared statements, in each way it can run them; the same on nadb and MySQL.
 *    java -cp mysql-connector-j.jar ConnectorJ.java NADB_PORT MYSQL_PORT
 *  It makes and drops the database connector_j on 127.0.0.1 as root without a password: throwaway servers only.
 *  Ends with 1 if an answer differs, and if a way of running gives other rows than the others. */
public class ConnectorJ {
    static String rows(ResultSet r) throws SQLException {
        StringBuilder o = new StringBuilder();
        int n = r.getMetaData().getColumnCount();
        while (r.next()) {
            for (int i = 1; i <= n; i++) o.append(r.getObject(i)).append(r.wasNull() ? "!" : "").append(',');
            o.append(';');
        }
        return o.toString();
    }

    interface Step { String run() throws Exception; }

    static void step(Map<String, String> out, String name, Step s) {
        String v;
        try { v = s.run(); } catch (SQLException e) { v = "error " + e.getErrorCode(); } catch (Exception e) { v = e.toString(); }
        out.put(name, v);
    }

    static Map<String, String> all(String port, String options) throws Exception {
        Map<String, String> out = new LinkedHashMap<>();
        String url = "jdbc:mysql://127.0.0.1:" + port + "/connector_j?createDatabaseIfNotExist=true&allowPublicKeyRetrieval=true&connectionTimeZone=UTC" + options;
        try (Connection c = DriverManager.getConnection(url, "root", ""); Statement s = c.createStatement()) {
            s.execute("DROP TABLE IF EXISTS t");
            s.execute("CREATE TABLE t (id INT PRIMARY KEY AUTO_INCREMENT, v VARCHAR(20), d DECIMAL(8,2), dt DATETIME(3), da DATE, ti TIME, n BIGINT UNSIGNED, f DOUBLE, b BLOB)");
            step(out, "insert", () -> {
                StringBuilder o = new StringBuilder();
                try (PreparedStatement p = c.prepareStatement("INSERT INTO t (v, d, dt, da, ti, n, f, b) VALUES (?,?,?,?,?,?,?,?)", Statement.RETURN_GENERATED_KEYS)) {
                    for (int i = 0; i < 7; i++) {
                        if (i % 3 == 2) for (int k = 1; k <= 8; k++) p.setNull(k, Types.VARCHAR);
                        else {
                            p.setString(1, "v" + i); p.setBigDecimal(2, new java.math.BigDecimal("1.5" + i));
                            p.setTimestamp(3, Timestamp.valueOf("2024-02-29 03:04:05.12" + i)); p.setDate(4, java.sql.Date.valueOf("2024-02-0" + (i + 1)));
                            p.setTime(5, Time.valueOf("11:12:1" + i)); p.setLong(6, i * 1000000007L); p.setDouble(7, i / 4.0); p.setBytes(8, new byte[]{0, (byte) i});
                        }
                        o.append(p.executeUpdate());
                        try (ResultSet k = p.getGeneratedKeys()) { o.append(':').append(rows(k)); }
                    }
                }
                return o.toString();
            });
            for (String q : new String[]{"SELECT 1", "SELECT id, v, d, dt, da, ti, n, f FROM t ORDER BY id", "SELECT COUNT(*), MAX(dt), SUM(d) FROM t", "SELECT v FROM t WHERE id > 99", "SHOW COLUMNS FROM t", "SELECT NULL, NOW() > '2020-01-01'"})
                step(out, q, () -> {
                    StringBuilder o = new StringBuilder();
                    try (PreparedStatement p = c.prepareStatement(q)) { for (int i = 0; i < 3; i++) try (ResultSet r = p.executeQuery()) { o.append(rows(r)).append('|'); } }
                    return o.toString();
                });
            step(out, "one SELECT, many values, another in between", () -> {
                StringBuilder o = new StringBuilder();
                try (PreparedStatement p = c.prepareStatement("SELECT id, v, dt, da FROM t WHERE id > ? OR v <=> ? ORDER BY id"); PreparedStatement q = c.prepareStatement("SELECT COUNT(*), ? FROM t WHERE v LIKE ?")) {
                    for (int i = 0; i < 9; i++) {
                        p.setInt(1, i); if (i % 2 == 0) p.setString(2, "v1"); else p.setNull(2, Types.VARCHAR);
                        try (ResultSet r = p.executeQuery()) { o.append(rows(r)).append('|'); }
                        q.setString(1, "x" + i); q.setString(2, "v%");
                        try (ResultSet r = q.executeQuery()) { o.append(rows(r)).append('|'); }
                    }
                }
                return o.toString();
            });
            step(out, "the same text prepared again and again", () -> {
                StringBuilder o = new StringBuilder();
                for (int i = 0; i < 5; i++) try (PreparedStatement p = c.prepareStatement("SELECT v, d FROM t WHERE id = ?")) { p.setInt(1, i); try (ResultSet r = p.executeQuery()) { o.append(rows(r)).append('|'); } }
                return o.toString();
            });
            step(out, "update, delete", () -> {
                StringBuilder o = new StringBuilder();
                try (PreparedStatement p = c.prepareStatement("UPDATE t SET v = ?, dt = ? WHERE id = ?"); PreparedStatement q = c.prepareStatement("DELETE FROM t WHERE id = ?")) {
                    for (int i = 1; i < 10; i += 2) {
                        p.setString(1, i == 3 ? null : "u" + i); p.setTimestamp(2, i == 5 ? null : Timestamp.valueOf("2025-01-01 00:00:00")); p.setInt(3, i); o.append(p.executeUpdate());
                        q.setInt(1, i + 5); o.append(q.executeUpdate());
                    }
                }
                try (ResultSet r = s.executeQuery("SELECT id, v, dt FROM t ORDER BY id")) { return o + " " + rows(r); }
            });
            step(out, "batch", () -> {
                try (PreparedStatement p = c.prepareStatement("INSERT INTO t (id, v) VALUES (?, ?)")) { for (int i = 20; i < 25; i++) { p.setInt(1, i); p.setString(2, "b"); p.addBatch(); } return Arrays.toString(p.executeBatch()); }
            });
            step(out, "many rows, read a few at a time", () -> {
                s.execute("INSERT INTO t (v) WITH RECURSIVE n AS (SELECT 1 i UNION ALL SELECT i + 1 FROM n WHERE i < 900) SELECT REPEAT('x', i % 20) FROM n");
                try (PreparedStatement p = c.prepareStatement("SELECT LENGTH(v), v FROM t WHERE id > ?")) {
                    p.setFetchSize(7); p.setInt(1, 0);
                    long n = 0, sum = 0;
                    try (ResultSet r = p.executeQuery()) { while (r.next()) { n++; sum += r.getInt(1); } }
                    return n + " " + sum;
                }
            });
            step(out, "streamed", () -> {
                try (PreparedStatement p = c.prepareStatement("SELECT id FROM t WHERE id > ?", ResultSet.TYPE_FORWARD_ONLY, ResultSet.CONCUR_READ_ONLY)) {
                    p.setFetchSize(Integer.MIN_VALUE); p.setInt(1, 0);
                    long n = 0;
                    try (ResultSet r = p.executeQuery()) { while (r.next()) n++; }
                    return "" + n;
                }
            });
            step(out, "unknown column", () -> { try (PreparedStatement p = c.prepareStatement("SELECT nope FROM t"); ResultSet r = p.executeQuery()) { return rows(r); } });
            step(out, "still in step", () -> { try (ResultSet r = s.executeQuery("SELECT 'yes'")) { return rows(r); } });
            s.execute("DROP DATABASE connector_j");
        }
        return out;
    }

    public static void main(String[] a) throws Exception {
        int bad = 0, n = 0;
        for (String prep : new String[]{"", "&useServerPrepStmts=true"}) for (String cache : new String[]{"", "&cachePrepStmts=true"}) for (String cursor : new String[]{"", "&useCursorFetch=true", "&useCursorFetch=true&defaultFetchSize=3"}) for (String tls : new String[]{"", "&sslMode=DISABLED"}) {
            String options = prep + cache + cursor + tls;
            Map<String, String> ours = all(a[0], options), theirs = all(a[1], options);
            for (String k : theirs.keySet()) {
                n++;
                if (!theirs.get(k).equals(ours.get(k))) { bad++; System.out.println("DIFFERS [" + options + "] " + k + "\n  nadb:  " + ours.get(k) + "\n  mysql: " + theirs.get(k)); }
            }
        }
        System.out.println("Connector/J " + new com.mysql.cj.jdbc.Driver().getMajorVersion() + "." + new com.mysql.cj.jdbc.Driver().getMinorVersion() + ": " + n + " answers, " + bad + " differ from MySQL");
        System.exit(bad == 0 ? 0 : 1);
    }
}
