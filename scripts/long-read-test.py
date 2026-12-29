"""Run with python3 scripts/long-read-test.py BINARY LOOPBACK FIRST_PORT [--cut | --trickle].
Three throwaway nodes, twelve ports and the mysql client. Takes several minutes.
"""
import concurrent.futures
from contextlib import contextmanager, suppress
import ipaddress
import os
import json
import threading
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import zlib

binary, host, port = sys.argv[1:4]
cut = "--cut" in sys.argv[4:]
assert ipaddress.IPv4Address(host).is_loopback
base = int(port)
env = {k: v for k, v in os.environ.items() if not k.startswith(("NADB_", "MYSQL_"))}
env["NADB_CLUSTER"] = ",".join(f"{i}={kind}@{host}:{base+i}:{base+3+i}" for i, kind in enumerate("DDW"))
rows = 240000
columns = ["id"] + [f"c{i}" for i in range(1, 253)]
pad = "z" * 224


# In the cut case, each node binds its own peer port. Connections to
# other voters pass through these three relays. Keep SQL links intact.
isolated = threading.Event()


def copy(src, dst):
    try:
        while data := src.recv(65536):
            if not isolated.is_set():
                dst.sendall(data)
    except OSError:
        pass
    finally:
        src.close()
        dst.close()


def relay(listener, i):
    while True:
        s, _ = listener.accept()
        try:
            peer = socket.create_connection((host, base+i))
        except OSError:
            s.close()
            continue
        for pair in [(s, peer), (peer, s)]:
            threading.Thread(target=copy, args=pair, daemon=True).start()


def node_env(i):
    if not cut:
        return env
    listener = socket.create_server((host, base+9+i))
    threading.Thread(target=relay, args=(listener, i), daemon=True).start()
    peers = ",".join(f"{n}={k}@{host}:{base+n+(0 if n==i else 9)}:{base+3+n}" for n, k in enumerate("DDW"))
    return dict(env, NADB_CLUSTER=peers)


def sql(i, query, offset=6):
    return subprocess.run(["mysql", "--no-defaults", "--ssl-mode=DISABLED", "-BN", "-h", host,
                           "-P", str(base+offset+i), "-uroot"], input=query + ";\n", text=True,
                          capture_output=True, timeout=1200, env=env)


def answer(i, query):
    r = sql(i, query)
    assert r.returncode == 0, r.stderr[:500]
    return r.stdout.strip()


def leader():
    for _ in range(100):
        out = subprocess.run([binary, "status"], capture_output=True, env=env, text=True, timeout=10)
        for line in out.stdout.splitlines():
            f = line.split()
            if len(f) > 2 and f[2] == "peacekeeper":
                return int(f[0]), f[3]
        time.sleep(.25)
    raise AssertionError(out.stdout)


def load(i):
    fields = ", ".join(f"{c} INT DEFAULT 7" for c in columns[1:])
    answer(i, f"CREATE DATABASE d; CREATE TABLE d.t(id INT PRIMARY KEY, {fields})")
    for start in range(1, rows+1, 1000):
        values = ",".join(f"({n})" for n in range(start, start+1000))
        answer(i, "INSERT INTO d.t(id) VALUES " + values)
    assert int(answer(i, "SELECT COUNT(*) FROM d.t")) == rows


def xor(first):
    n = 0
    for i in range(1, rows+1):
        n ^= zlib.crc32(f"{i}:{i if first else 7}{pad}".encode())
    return str(n)


def check(i, label, query, expected):
    start = time.monotonic()
    r = sql(i, query)
    elapsed = time.monotonic()-start
    print(label, i, round(elapsed, 2), "s", r.returncode, r.stderr[:250], r.stdout[:60], flush=True)
    assert r.returncode == 0 and r.stdout.strip().split("\t") == expected
    if label in ("wait", "between"):
        assert elapsed >= 122


def buffered(i):
    # No streaming flag on the SQL protocol. Also exercise the worker's
    # own wait, which used to interrupt SLEEP independently of the port.
    query = b"SELECT SLEEP(123)"
    start = time.monotonic()
    with socket.create_connection((host, base+3+i), timeout=200) as s:
        s.sendall(f"SQL {len(query)} main\n".encode() + query)
        line = s.makefile().readline()
        print("buffered", line[:150], flush=True)
        assert '"ok":true' in line and time.monotonic()-start >= 122


def deadlines():
    for i in (0, 1):
        limited = sql(i, "SET max_execution_time=150; SELECT BIT_XOR(SLEEP(5)) FROM d.t WHERE id<=2")
        assert "3024" in limited.stderr, limited
        print("max_execution_time", i, limited.stderr.strip(), flush=True)


def held(i):
    with socket.create_connection((host, base+3+i), timeout=5) as s:
        s.sendall(b"STATUS\n")
        return json.loads(s.makefile().readline())["answer_bytes"]


@contextmanager
def accepted(listener):
    with listener.accept()[0] as conn:
        try:
            yield conn
        finally:
            with suppress(OSError):
                conn.shutdown(socket.SHUT_RDWR)


def trickle(i):
    # Bound the kernel receive buffer before connect. Otherwise loopback
    # can queue many megabytes before the client's pace affects the writer.
    with socket.create_server((host, base+9+i)) as listener, socket.socket() as peer:
        listener.settimeout(10)
        peer.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 32768)
        peer.settimeout(10)
        peer.connect((host, base+6+i))
        query = "SELECT id,pad FROM d.t ORDER BY id"
        with concurrent.futures.ThreadPoolExecutor(1) as pool:
            client = pool.submit(sql, i, query, 9)
            with accepted(listener) as conn:
                threading.Thread(target=copy, args=(conn, peer), daemon=True).start()
                total = 0
                while total < 65536:
                    block = peer.recv(32768)
                    assert block
                    conn.sendall(block)
                    total += len(block)
                start = time.monotonic()
                # First let the send queue fill. Between early batches
                # there may be no packet reserved on the forwarding node.
                time.sleep(2)
                assert held(i) > 0
                while time.monotonic()-start < 150:
                    # Space for 16 KiB/s, enough to keep making progress.
                    time.sleep(2)
                    block = peer.recv(32768)
                    assert block
                    conn.sendall(block)
                    total += len(block)
                    if not held(i):
                        break
                elapsed = time.monotonic()-start
                print("slow delivery", i, total, "bytes", round(elapsed, 2), "s", flush=True)
                assert 119 <= elapsed < 150
                # Drain the connection. No successful EOF may be waiting.
                try:
                    while block := peer.recv(65536):
                        conn.sendall(block)
                except ConnectionResetError:
                    pass
            assert client.result().returncode != 0


def slow_clients(pk):
    answer(pk, "CREATE DATABASE d; CREATE TABLE d.t(id INT PRIMARY KEY, pad MEDIUMTEXT)")
    for n in range(20):
        answer(pk, f"INSERT INTO d.t VALUES ({n}, REPEAT('x',1000000))")
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        list(pool.map(trickle, (0, 1)))


def partition(pk):
    answer(pk, "CREATE DATABASE d; CREATE TABLE d.t(id INT PRIMARY KEY); INSERT INTO d.t VALUES (1),(2)")
    deadlines()
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        calls = [pool.submit(sql, i, q) for i in (0, 1) for q in (
            "SELECT BIT_XOR(SLEEP(15)) FROM d.t",
            "SELECT id FROM d.t WHERE id=1 OR SLEEP(15)=0 ORDER BY id")]
        time.sleep(2)
        assert all(not call.done() for call in calls)
        isolated.set()
        start = time.monotonic()
        results = [call.result() for call in calls]
        elapsed = time.monotonic()-start
        for j, result in enumerate(results):
            print("isolated", j//2, "stream" if j%2 else "aggregate", result.stderr.strip(), flush=True)
        print("all returned in", round(elapsed, 2), "s", flush=True)
        assert elapsed < 8
        for j, result in enumerate(results):
            detail = "Peacekeeper changed or could not confirm" if j%2 else "no longer the Peacekeeper"
            assert result.returncode and detail in result.stderr, result.stderr


with tempfile.TemporaryDirectory(prefix="nadb-long-read-") as work:
    nodes = []
    try:
        for i in range(3):
            extra = ["--mysql", f"{host}:{base+6+i}"] if i < 2 else []
            with open(Path(work)/f"{i}.log", "w") as log:
                nodes.append(subprocess.Popen([binary, "serve", "--new-cluster", "--id", str(i),
                        "--dir", str(Path(work)/str(i)), "--election-ms", "1200" if not cut else "400", *extra],
                        stdout=log, stderr=log, env=node_env(i)))
        pk, term = leader()
        print("leader", pk, term, flush=True)
        if "--trickle" in sys.argv:
            slow_clients(pk)
            sys.exit(0)
        if cut:
            partition(pk)
            sys.exit(0)
        load(pk)
        deadlines()
        print("loaded", rows, "rows", len(columns), "columns", flush=True)
        sums = [f"BIT_XOR(CRC32(CONCAT(id,':',{c},'{pad}'))) AS a{k}" for k, c in enumerate(columns)]
        expected = [xor(True)] + [xor(False)] * (len(columns)-1)
        query = "SELECT " + ",".join(sums) + " FROM d.t"
        with concurrent.futures.ThreadPoolExecutor(6) as pool:
            calls = [pool.submit(check, i, "wait", "SELECT BIT_XOR(SLEEP(123)) FROM d.t WHERE id=1", ["0"]) for i in (0, 1)]
            # The field list and row 1 go out before row 2 is ready.
            between = "SELECT id FROM d.t WHERE id=1 OR SLEEP(123)=0 ORDER BY id LIMIT 2"
            calls.extend(pool.submit(check, i, "between", between, ["1\n2"]) for i in (0, 1))
            calls.append(pool.submit(buffered, pk))
            calls.append(pool.submit(check, 1-pk, "wide", query, expected))
            for call in calls:
                call.result()
        assert leader() == (pk, term)
        print("same leader and term", pk, term, flush=True)
    finally:
        for node in nodes:
            node.terminate()
        for node in nodes:
            node.wait(timeout=60)
