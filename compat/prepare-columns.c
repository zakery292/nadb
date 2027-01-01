/* A program of the C client library that decides by the answer to its prepare whether it fetches rows, as sysbench does.
 * It runs two prepared SELECTs in turn; told 0 columns, the second finds the rows of the first in its way. Then one with a cursor.
 *   cc prepare-columns.c -o prepare-columns $(mysql_config --cflags --libs) && ./prepare-columns HOST PORT [USER [PASSWORD]]
 * Ends with 0 if all is well. It makes and drops the database prepare_columns_c: throwaway servers only. */
#include <mysql.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static MYSQL *db;
static int bad;

static void sql(const char *q) {
    if (mysql_query(db, q)) { printf("%s: %u %s\n", q, mysql_errno(db), mysql_error(db)); exit(2); }
}

static MYSQL_STMT *prepared(const char *q, unsigned columns) {
    MYSQL_STMT *st = mysql_stmt_init(db);
    if (mysql_stmt_prepare(st, q, strlen(q))) { printf("prepare %s: %u %s\n", q, mysql_stmt_errno(st), mysql_stmt_error(st)); exit(2); }
    MYSQL_RES *meta = mysql_stmt_result_metadata(st);
    unsigned n = mysql_stmt_field_count(st);
    if (n != columns || (meta ? mysql_num_fields(meta) : 0) != columns) { printf("WRONG %s: %u columns, expected %u\n", q, n, columns); bad = 1; }
    if (meta) mysql_free_result(meta);
    return st;
}

/* Runs it with the number 1 for each parameter; `rows`: what the prepare said of rows to fetch. Their number, -1: an error. */
static long run(MYSQL_STMT *st, int rows, const char *name) {
    MYSQL_BIND b[2];
    int one = 1;
    memset(b, 0, sizeof b);
    for (int i = 0; i < 2; i++) { b[i].buffer_type = MYSQL_TYPE_LONG; b[i].buffer = &one; }
    if (mysql_stmt_param_count(st) && mysql_stmt_bind_param(st, b)) return -1;
    if (mysql_stmt_execute(st)) { printf("WRONG %s: execute %u \"%s\", connection: %u\n", name, mysql_stmt_errno(st), mysql_stmt_error(st), mysql_errno(db)); bad = 1; return -1; }
    if (!rows) return 0;
    if (mysql_stmt_store_result(st)) return -1;
    return (long)mysql_stmt_num_rows(st);
}

int main(int n, char **a) {
    if (n < 3) { puts("prepare-columns HOST PORT [USER [PASSWORD]]"); return 2; }
    db = mysql_init(NULL);
    if (!mysql_real_connect(db, a[1], n > 3 ? a[3] : "root", n > 4 ? a[4] : "", NULL, atoi(a[2]), NULL, 0)) { puts(mysql_error(db)); return 2; }
    sql("DROP DATABASE IF EXISTS prepare_columns_c"); sql("CREATE DATABASE prepare_columns_c"); sql("USE prepare_columns_c");
    sql("CREATE TABLE t (id INT PRIMARY KEY, c VARCHAR(20))"); sql("INSERT INTO t VALUES (1, 'a'), (2, 'b')");
    MYSQL_STMT *x = prepared("SELECT c FROM t WHERE id = ?", 1), *y = prepared("SELECT id, c FROM t WHERE id BETWEEN ? AND ?", 2), *w = prepared("UPDATE t SET c = 'z' WHERE id = ?", 0);
    int rx = mysql_stmt_field_count(x) > 0, ry = mysql_stmt_field_count(y) > 0;
    for (int i = 0; i < 3; i++) {
        long p = run(x, rx, "the first SELECT"), q = run(y, ry, "the second SELECT");
        if (p != 1 || q != 1) { printf("WRONG: %ld and %ld rows, expected 1 and 1\n", p, q); bad = 1; break; }
        mysql_stmt_free_result(x); mysql_stmt_free_result(y);
        run(w, 0, "the UPDATE");
    }
    /* A column more since the prepare: the library itself says 2057, whoever the server is. */
    if (!bad) {
        MYSQL_STMT *all = prepared("SELECT * FROM t", 2);
        sql("ALTER TABLE t ADD COLUMN more INT");
        int e = mysql_stmt_execute(all) ? (int)mysql_stmt_errno(all) : 0;
        printf("after ALTER TABLE: %d\n", e);
        if (e != 2057) bad = 1;
        mysql_stmt_close(all);
    }
    /* A cursor: 20,000 rows, 100 at a time, with other statements in between; then again, left before its end. */
    sql("CREATE TABLE many (id INT PRIMARY KEY, c VARCHAR(50))");
    sql("SET SESSION cte_max_recursion_depth = 30000");
    sql("INSERT INTO many WITH RECURSIVE n AS (SELECT 1 i UNION ALL SELECT i + 1 FROM n WHERE i < 20000) SELECT i, REPEAT('x', i % 50) FROM n");
    MYSQL_STMT *cur = prepared("SELECT id, c FROM many WHERE id > ? ORDER BY id", 2);
    unsigned long type = CURSOR_TYPE_READ_ONLY, few = 100;
    mysql_stmt_attr_set(cur, STMT_ATTR_CURSOR_TYPE, &type);
    mysql_stmt_attr_set(cur, STMT_ATTR_PREFETCH_ROWS, &few);
    for (int round = 0; round < 3; round++) {
        int id = 0, after = 0, got = 0, r = 0;
        char text[60];
        unsigned long length = 0;
        MYSQL_BIND in[1], out[2];
        memset(in, 0, sizeof in); memset(out, 0, sizeof out);
        in[0].buffer_type = MYSQL_TYPE_LONG; in[0].buffer = &after;
        out[0].buffer_type = MYSQL_TYPE_LONG; out[0].buffer = &id;
        out[1].buffer_type = MYSQL_TYPE_STRING; out[1].buffer = text; out[1].buffer_length = sizeof text; out[1].length = &length;
        if (mysql_stmt_bind_param(cur, in) || mysql_stmt_execute(cur) || mysql_stmt_bind_result(cur, out)) { printf("WRONG: cursor %s\n", mysql_stmt_error(cur)); bad = 1; break; }
        while ((r = mysql_stmt_fetch(cur)) == 0) {
            got++;
            if (id != got || length != (unsigned long)(got % 50)) { printf("WRONG: row %d has id %d, length %lu\n", got, id, length); bad = 1; break; }
            if (got % 5000 == 0) sql("UPDATE many SET c = 'changed' WHERE id = 19999"), sql("UPDATE many SET c = REPEAT('x', 49) WHERE id = 19999");
            if (round == 1 && got == 150) break;
        }
        if (got != (round == 1 ? 150 : 20000)) { printf("WRONG: %d rows of a cursor, %s\n", got, mysql_stmt_error(cur)); bad = 1; }
        mysql_stmt_free_result(cur);
    }
    mysql_stmt_close(cur);
    mysql_stmt_close(x); mysql_stmt_close(y); mysql_stmt_close(w);
    sql("DROP DATABASE prepare_columns_c");
    mysql_close(db);
    puts(bad ? "FAILED" : "ok");
    return bad;
}
