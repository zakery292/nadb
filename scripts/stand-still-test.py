#!/usr/bin/env python3
"""One node has crashed, as many as may be lost lose their files meanwhile, and
the Peacekeeper was up all the time (docs/02-write-path.md, 5). When all are
back, does the cluster go on, with every confirmed write?

  scripts/stand-still-test.py            by itself; exits 1 if not
  WAYOUT=1 scripts/stand-still-test.py   it stands still for 60 s, also after a
                                         clean stop and start of the healthy
                                         nodes, and goes on after kill -9 of them

NADB_BIN, PORT (the first of 15, default 19000), NODES (a letter for each, D or
W, default DDD; with four the healthy ones are enough, so no WAYOUT), LEVEL (default, instant), WHO (led, followed: was the healthy
node the Peacekeeper? only for three nodes). Needs the mysql client.

Not counted as bad: with five nodes the two that lost their files wait for each
other, for each wants to hear all others first (crates/nadb/src/rebuild.rs).
"""
import os, shutil, signal, subprocess, sys, tempfile, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
E = os.environ.get
BIN = os.path.abspath(E("NADB_BIN", HERE + "/../target/release/nadb"))
P, NODES, LEVEL, WHO, WAYOUT = int(E("PORT", "19000")), E("NODES", "DDD"), E("LEVEL", "default"), E("WHO", "led"), E("WAYOUT") == "1"
N = len(NODES)
ALL, DATA = range(N), [i for i in range(N) if NODES[i] == "D"]
ENV = {k: v for k, v in os.environ.items() if not k.startswith(("NADB_", "MYSQL_"))} | {"NADB_CLUSTER": ",".join(f"{i}={NODES[i]}@127.0.0.1:{P + i}:{P + N + i}" for i in ALL)}
ROOT = tempfile.mkdtemp(prefix="nadb-stand-still-", dir="/dev/shm")
if WAYOUT and N == 4:
    sys.exit("four nodes do not stand still by this")
procs, confirmed, bad, stop = {}, [], 0, False


def start(*nodes, more=()):
    for i in nodes:
        sql = ["--mysql", f"127.0.0.1:{P + 2 * N + i}"] if i in DATA else []
        procs[i] = subprocess.Popen([BIN, "serve", *more, "--id", str(i), "--dir", f"{ROOT}/{i}", "--durability", LEVEL, *sql], env=ENV, stdout=subprocess.DEVNULL, stderr=open(f"{ROOT}/{i}.log", "a"))


def end(how, *nodes):
    for i in nodes:
        procs[i].send_signal(how)
    for i in nodes:
        procs[i].wait()


def client(i):
    return ["mysql", "--no-defaults", "--ssl-mode=DISABLED", "-h127.0.0.1", f"-P{P + 2 * N + i}", "-uroot", "--connect-timeout=4", "-N", "-B"]


def sql(i, text, wait=8):
    try:
        r = subprocess.run([*client(i), "-e", text], capture_output=True, text=True, timeout=wait)
        return r.stdout if r.returncode == 0 else None
    except subprocess.TimeoutExpired:
        return None


def status():
    return subprocess.run([BIN, "status"], env=ENV, capture_output=True, text=True).stdout


def until(what, wait):
    t0 = time.time()
    while time.time() < t0 + wait:
        if what():
            return time.time() - t0 + 0.001
        time.sleep(0.3)
    return None


def writes():
    return any(sql(i, "INSERT INTO d.t VALUES (NULL, 'later')") is not None for i in DATA if procs[i].poll() is None)


def writer(i):
    """One row after the other over one connection; a row counts once the statement after it is answered."""
    p = subprocess.Popen([*client(i), "-n"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    try:
        while not stop:
            n = len(confirmed) + 1
            p.stdin.write(f"INSERT INTO d.t VALUES (NULL, 'w{n}'); SELECT {n};\n")
            p.stdin.flush()
            if p.stdout.readline().strip() != str(n):
                break
            confirmed.append(n)
    except BrokenPipeError:
        pass
    p.kill()


def check(what, good):
    global bad
    bad += not good
    print("ok  " if good else "BAD ", what, flush=True)


def after(what, t, most):
    return f"{what}: " + (f"it stands still for {most} s" if t is None else f"it goes on after {t:.1f} s")


try:
    start(*ALL, more=["--new-cluster"])
    made = until(lambda: sql(0, "CREATE DATABASE IF NOT EXISTS d; CREATE TABLE IF NOT EXISTS d.t (id INT AUTO_INCREMENT PRIMARY KEY, w VARCHAR(20))") is not None, 30)
    led = [int(f[0]) for f in map(str.split, status().splitlines()) if len(f) > 2 and f[2] == "peacekeeper"]
    if not made or not led:
        sys.exit("the cluster does not start:\n" + status())
    others = [i for i in ALL if i != led[0]]
    crashed = next(i for i in others if i in DATA)
    lost = [i for i in reversed(others) if i != crashed][: (N - 1) // 2]
    if WHO == "followed":
        lost = led[:]
    healthy = [i for i in ALL if i != crashed and i not in lost]
    print(f"{NODES} at {LEVEL}: node {led[0]} leads, {crashed} crashes, {lost} lose their files, {healthy} stay up", flush=True)
    w = threading.Thread(target=writer, args=(led[0],))
    w.start()
    time.sleep(2)
    end(signal.SIGKILL, crashed)
    time.sleep(2)
    end(signal.SIGKILL, *lost)
    time.sleep(6)
    stop = True
    w.join(15)
    for i in lost:
        shutil.rmtree(f"{ROOT}/{i}")
    start(crashed, *lost)
    t = until(writes, 60)
    if WAYOUT:
        check(after("all are back", t, 60), t is None)
        end(signal.SIGTERM, *healthy)
        start(*healthy)
        t = until(writes, 60)
        check(after("the healthy ones were stopped cleanly and started", t, 60), t is None)
        end(signal.SIGKILL, *healthy)
        start(*healthy)
        t = until(writes, 90)
        check(after("they were killed and started", t, 90), t is not None)
    else:
        check(after("all are back", t, 60), t is not None)
    if t is None:
        print(status())
    else:
        here = DATA if len(lost) == 1 else [i for i in DATA if i not in lost]
        everybody = lambda: all(sql(i, "SELECT 1") for i in here)
        check(f"nodes {here} answer", until(everybody, 60) is not None)
        if bad:
            print(status(), end="")
        time.sleep(3)
        for i in [i for i in DATA if i not in here]:
            print(f"--    node {i} lost its files and " + ("is back" if sql(i, "SELECT 1") else "still waits"), flush=True)
        for i in here:
            have = set((sql(i, "SELECT w FROM d.t", 30) or "").split())
            gone = [n for n in confirmed if f"w{n}" not in have]
            check(f"node {i} has all of {len(confirmed)} confirmed rows" + (f", but {len(gone)}, the first w{gone[0]}" if gone else ""), not gone and len(confirmed) > 100)
finally:
    stop = True
    for p in procs.values():
        p.kill()
        p.wait()
    for i in ALL if bad else []:
        print(f"-- the last lines of node {i}:\n" + "".join(open(f"{ROOT}/{i}.log").readlines()[-8:]), end="")
    shutil.rmtree(ROOT, ignore_errors=True)
sys.exit(1 if bad else 0)
