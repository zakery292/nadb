"""LOAD DATA failures on a disposable local cluster. Needs PyMySQL.

Run with the nadb binary and a base port (nine consecutive free ports).
"""
import argparse
import json
import signal
import socket
import subprocess
import tempfile
import time
from contextlib import ExitStack, contextmanager
from pathlib import Path

import pymysql
from pymysql.constants import COMMAND


def status(port):
    with socket.create_connection(("localhost", port), 2) as s:
        s.sendall(b"STATUS\n")
        with s.makefile() as f:
            return json.loads(f.readline())


def wait_for(check):
    until = time.monotonic() + 20
    while time.monotonic() < until:
        try:
            if check():
                return
        except OSError:
            pass
        time.sleep(.1)
    raise AssertionError("no progress")


def connect(port):
    return pymysql.connect(host="localhost", port=port, user="root",
                           local_infile=True, autocommit=True, read_timeout=30)


def request(c, columns=""):
    c._execute_command(COMMAND.COM_QUERY, "LOAD DATA LOCAL INFILE 'rows' INTO TABLE f.t CHARACTER SET utf8mb4" + columns)
    assert c._read_packet()._data == b"\xfbrows"


def error(c):
    try:
        c._read_query_result()
    except pymysql.MySQLError as e:
        return e.args[0]
    raise AssertionError("LOAD should have failed")


@contextmanager
def pause(others, port):
    try:
        for p in others:
            p.send_signal(signal.SIGSTOP)
        wait_for(lambda: status(port)["role"] != "peacekeeper")
        yield
    finally:
        for p in others:
            p.send_signal(signal.SIGCONT)


def lost(c, q, others, port):
    q.execute("BEGIN")
    q.execute("INSERT INTO f.t VALUES (0,'earlier')")
    request(c)  # the private SAVEPOINT has been acknowledged
    with pause(others, port):
        # No more writes. The private RELEASE itself cannot reach a majority.
        c.write_packet(b"")
        code = error(c)
    print("LOAD after a failed RELEASE", code)
    assert code == 1213, "the client must learn that the whole transaction was abandoned"
    q.execute("COMMIT")
    q.execute("SELECT COUNT(*) FROM f.t")
    assert q.fetchone() == (0,)


def drain(c, q, others, port):
    request(c)
    c.write_packet(b"".join(b"%d\tok\n" % n for n in range(512)))
    # The small file buffer holds one 64 KiB grant. Wait for the writes too.
    wait_for(lambda: status(port)["memory"]["transactions"] > 64 << 10)
    with pause(others, port):
        c.write_packet(b"513\t\xff\n")
        # The rollback also times out. Its answer cannot take the sequence
        # number of a packet the client has yet to send.
        c.write_packet(b"514\tstill uploading\n")
        c.write_packet(b"")
        code = error(c)
        assert code in (1205, 1300, 1213), code
        print("drained after failed rollback", code)
    q.execute("SELECT COUNT(*) FROM f.t")
    assert q.fetchone() == (0,)


def memory(c, port):
    # Each packet below leaves a field unfinished. Even when this node
    # has no transaction writes yet, STATUS must count both buffers.
    def held():
        return status(port)["memory"]["transactions"]

    with connect(port+3) as second:
        for client in (c, second):
            request(client)
            client.write_packet(b"1\t" + b"x" * (2 << 20))
        wait_for(lambda: held() >= 4 << 20)
        second._force_close()
        wait_for(lambda: 2 << 20 <= held() < 4 << 20)
        c._force_close()
        wait_for(lambda: held() == 0)
    with connect(port+3) as third:
        request(third, " (id, @v)")
        third.write_packet(b"1\t" + b"x" * (2 << 20) + b"\n2\t")
        # A completed variable still needs space alongside the next field.
        third.write_packet(b"x" * (2 << 20))
        wait_for(lambda: held() >= 4 << 20)
        third._force_close()
        wait_for(lambda: held() == 0)
    print("unfinished rows and variables charged and released on disconnect")


def pressure(q, port):
    # More than the largest transaction budget together, but each file
    # alone fits on a normally sized node. Never write a valid long row.
    with ExitStack() as stack:
        clients = [stack.enter_context(connect(port+3)) for _ in range(6)]
        for c in clients:
            request(c)
            c.write_packet(b"1\t")
        chunk = b"x" * (1 << 20)
        for _ in range(44):
            for c in clients:
                c.write_packet(chunk)
        for c in clients:
            c.write_packet(b"\xff\n")
            c.write_packet(b"")
        errors = [error(c) for c in clients]
        assert 1197 in errors and set(errors) <= {1197, 1300}, errors
        for c in clients:
            c.ping(reconnect=False)
        wait_for(lambda: status(port)["memory"]["transactions"] == 0)
        q.execute("SELECT COUNT(*) FROM f.t")
        assert q.fetchone() == (0,)
        print("concurrent uploads share the transaction budget", errors)


def run(binary, base, case, root):
    host = socket.gethostbyname("localhost")
    spec = ",".join(f"{i}=D@{host}:{base+i}:{base+i+3}" for i in range(3))
    nodes = []
    try:
        for i in range(3):
            path = root / str(i)
            path.mkdir()
            nodes.append(subprocess.Popen([
                binary, "serve", "--new-cluster", "--cluster", spec, "--id", str(i),
                "--dir", str(path), "--mysql", f"{host}:{base+i+6}", "--local-infile",
                "--cache-mb", "64", "--election-ms", "500",
            ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        def leader():
            return next((i for i in range(3) if status(base+i+3)["role"] == "peacekeeper"), None)
        wait_for(lambda: leader() is not None)
        i = leader()
        others = [p for j, p in enumerate(nodes) if j != i]
        port = base+i+3
        with connect(port+3) as c, c.cursor() as q:
            q.execute("CREATE DATABASE f")
            q.execute("CREATE TABLE f.t(id INT PRIMARY KEY, v LONGTEXT)")
            if case == "lost":
                lost(c, q, others, port)
            elif case == "memory":
                memory(c, port)
            elif case == "pressure":
                pressure(q, port)
            else:
                assert case == "drain"
                drain(c, q, others, port)
    finally:
        for p in nodes:
            p.kill()
        for p in nodes:
            p.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary")
    parser.add_argument("port", type=int)
    parser.add_argument("cases", nargs="*", metavar="lost|drain|memory|pressure")
    args = parser.parse_args()
    for case in args.cases or ["lost", "drain", "memory", "pressure"]:
        with tempfile.TemporaryDirectory() as d:
            run(args.binary, args.port, case, Path(d))
