"""Wire, rollback and size tests for a disposable local server. Needs PyMySQL.

Run with the MySQL port. On NADB, --schema changes a table mid-upload,
--stall leaves a transfer idle and --large streams 1 GiB.
"""
import argparse
import os
import socket
import tempfile
from pathlib import Path

import pymysql
from pymysql.constants import COMMAND


def connect(port):
    return pymysql.connect(host=socket.gethostbyname("localhost"), port=port,
                           user="root", local_infile=True, autocommit=True,
                           read_timeout=120, write_timeout=120)


def request(c, table):
    text = "LOAD DATA LOCAL INFILE 'rows' INTO TABLE " + table
    c._execute_command(COMMAND.COM_QUERY, text)
    assert c._read_packet()._data == b"\xfbrows"


def refused(action, code):
    try:
        action()
    except pymysql.MySQLError as e:
        assert e.args[0] == code, e
        return e.args[1]
    raise AssertionError("expected error %d" % code)


def check(port, large, stall, schema):
    name = "file_test_%d" % os.getpid()
    table = name + ".t"
    with connect(port) as c, c.cursor() as q, tempfile.TemporaryDirectory() as d:
        q.execute("SET GLOBAL local_infile=ON")
        try:
            q.execute("CREATE DATABASE " + name)
            q.execute("CREATE TABLE " + table + " (id INT PRIMARY KEY, s LONGTEXT)")
            q.execute("BEGIN")
            q.execute("INSERT INTO " + table + " VALUES (0,'kept')")
            # A decode error after a complete batch must undo that batch,
            # drain the rest and leave the user's transaction in place.
            file = Path(d) / "rows"
            good = b"".join(b"%d\ttext\n" % n for n in range(1, 1030))
            file.write_bytes(good + b"1030\t\xff\n" + good * 32)
            load = "LOAD DATA LOCAL INFILE %s INTO TABLE " + table + " CHARACTER SET utf8mb4"
            refused(lambda: q.execute(load, (str(file),)), 1300)
            q.execute("SELECT * FROM " + table)
            assert q.fetchall() == ((0, "kept"),)
            q.execute("COMMIT")
            # The client may still be writing packets when KILL QUERY
            # succeeds. Roll back already processed pages as well.
            for in_tx in (False, True):
                if in_tx:
                    q.execute("BEGIN")
                    q.execute("INSERT INTO " + table + " VALUES (-2,'earlier')")
                request(c, table)
                c.write_packet(good)
                with connect(port) as admin, admin.cursor() as kill:
                    kill.execute("KILL QUERY %d" % c.thread_id())
                c.write_packet(b"1030\tafter kill\n")
                c.write_packet(b"")
                refused(c._read_query_result, 1317)
                q.execute("SELECT id FROM " + table + " ORDER BY id")
                assert q.fetchall() == (((-2,), (0,)) if in_tx else ((0,),))
                if in_tx:
                    q.execute("ROLLBACK")
            print("ok KILL QUERY undoes only the upload and preserves framing")
            # End on a packet boundary, but without an end-of-file packet.
            # Neither a disconnect nor a sequence error may commit a page.
            for wrong in (False, True):
                other = connect(port)
                request(other, table)
                other.write_packet(good)
                if wrong:
                    other._next_seq_id += 1
                    other.write_packet(b"")
                    try:
                        pkt = other._read_packet()
                        assert pkt.is_error_packet()
                    except pymysql.MySQLError:
                        pass
                other._force_close()
            if stall:
                other = connect(port)
                request(other, table)
                other.write_packet(good)
                other._sock.settimeout(45)
                assert other._sock.recv(1) == b""
                other._force_close()
                print("ok inactive file transfer closed")
            file.write_bytes(good)
            assert q.execute(load, (str(file),)) == 1029
            q.execute("SELECT COUNT(*) FROM " + table)
            assert q.fetchone() == (1030,)
            print("ok rollback after a page, disconnect, bad sequence, subsequent import")
            if schema:
                # Add a new first column after the server has asked
                # for the file. It must not reinterpret the bytes or retry.
                changed = name + ".changed"
                q.execute("CREATE TABLE " + changed + " (id INT PRIMARY KEY, n INT)")
                request(c, changed)
                with connect(port) as other, other.cursor() as alter:
                    alter.execute("ALTER TABLE " + changed + " ADD COLUMN first_col INT FIRST")
                c.write_packet(b"2000\t123\n")
                c.write_packet(b"")
                refused(c._read_query_result, 1205)
                q.execute("SELECT COUNT(*) FROM " + changed)
                assert q.fetchone() == (0,)
                print("ok table change during upload refused")
            if large:
                q.execute("BEGIN")
                q.execute("INSERT INTO " + table + " VALUES (-1,'also kept')")
                request(c, table)
                chunk = b"x" * (65536 - 10) + b"\n"
                for i in range(16384):
                    c.write_packet(b"%08d\t" % (i + 2000) + chunk)
                c.write_packet(b"")
                message = refused(c._read_query_result, 1197)
                q.execute("COMMIT")
                q.execute("SELECT COUNT(*), MIN(id), MAX(id) FROM " + table)
                assert q.fetchone() == (1031, -1, 1029)
                print("ok 1 GiB drained, earlier work committed,", message)
        finally:
            q.execute("SET GLOBAL local_infile=OFF")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port", type=int)
    parser.add_argument("--large", action="store_true")
    parser.add_argument("--stall", action="store_true")
    parser.add_argument("--schema", action="store_true")
    args = parser.parse_args()
    check(args.port, args.large, args.stall, args.schema)
