#!/usr/bin/env python3
"""That a cluster went on after a majority had crashed is kept by every node,
over restarts, until somebody says that it was seen (docs/02-write-path.md, 5).

  scripts/went-on-test.py   exits 1 if a step is bad

NADB_BIN, PORT (the first of 9, default 18900). Needs the mysql client.
"""
import os, shutil, signal, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
BIN = os.path.abspath(os.environ.get("NADB_BIN", HERE + "/../target/release/nadb"))
P = int(os.environ.get("PORT", "18900"))
ENV = {k: v for k, v in os.environ.items() if not k.startswith(("NADB_", "MYSQL_"))} | {"NADB_CLUSTER": ",".join(f"{i}={'DDW'[i]}@127.0.0.1:{P + i}:{P + 3 + i}" for i in range(3))}
ROOT = tempfile.mkdtemp(prefix="nadb-went-on-", dir="/dev/shm")
procs, bad = {}, 0


def start(*nodes, more=()):
    for i in nodes:
        sql = ["--mysql", f"127.0.0.1:{P + 6 + i}"] if i < 2 else []
        procs[i] = subprocess.Popen([BIN, "serve", *more, "--id", str(i), "--dir", f"{ROOT}/{i}", *sql], env=ENV, stdout=subprocess.DEVNULL, stderr=open(f"{ROOT}/{i}.log", "a"))


def end(how, *nodes):
    for i in nodes:
        procs[i].send_signal(how)
    for i in nodes:
        procs[i].wait()


def answers(i):
    return subprocess.run(["mysql", "--no-defaults", "--ssl-mode=DISABLED", "-h127.0.0.1", f"-P{P + 6 + i}", "-uroot", "--connect-timeout=5", "-e", "CREATE DATABASE IF NOT EXISTS f"], capture_output=True).returncode == 0


def nadb(*args):
    r = subprocess.run([BIN, *args], env=ENV, capture_output=True, text=True)
    return r.returncode, r.stdout + r.stderr


def until(what, t=40):
    t0 = time.time()
    while time.time() < t0 + t:
        if what():
            return True
        time.sleep(0.2)
    return False


def said():
    return next((l for l in nadb("status")[1].splitlines() if "went on with what was on the disks it had" in l), "")


def marks():
    """The nodes whose file has a crash that nobody has seen."""
    out = []
    for i in range(3):
        try:
            if any(l[0].isdigit() for l in open(f"{ROOT}/{i}/went-on")):
                out.append(i)
        except FileNotFoundError:
            pass
    return out


def check(what, good):
    global bad
    bad += not good
    print("ok  " if good else "BAD ", what, "" if good else f"| status: {said()!r}, files: {marks()}", flush=True)


try:
    start(0, 1, 2, more=["--new-cluster"])
    check("a new cluster says nothing", until(lambda: answers(0) and answers(1)) and not said() and not marks())
    end(signal.SIGKILL, 0)
    start(0)
    check("one node crashed: nothing", until(lambda: answers(0)) and not said() and not marks())
    end(signal.SIGKILL, 0, 1, 2)
    start(0, 2)
    check("all crashed, two are back: both say so", until(lambda: answers(0)) and until(lambda: marks() == [0, 2]) and said().startswith("Nodes 0 and 2 say"))
    start(1)
    check("the third has it from them", until(lambda: marks() == [0, 1, 2]) and said().startswith("Nodes 0, 1 and 2 say, last"))
    end(signal.SIGTERM, 0, 1, 2)
    start(0, 1, 2)
    check("all stopped cleanly and started: they still do", until(lambda: answers(0) and answers(1)) and until(lambda: said().startswith("Nodes 0, 1 and 2 say, last"), 10))
    for i in range(3):
        end(signal.SIGTERM, i)
        start(i)
        until(lambda: answers(0) and answers(1))
    check("one after the other: they still do", until(lambda: said().startswith("Nodes 0, 1 and 2 say, last"), 10))
    end(signal.SIGTERM, 1)
    code, out = nadb("status", "--seen")
    check("seen, while node 1 is down", code == 0 and "node 0: seen" in out and "node 1: not told" in out and marks() == [1] and not said())
    start(1)
    check("node 1 is back and hears of that", until(lambda: marks() == []) and not said())
    time.sleep(5)
    check("and it does not come back", not said() and not marks())
    end(signal.SIGTERM, 0, 1, 2)
    start(0, 1, 2)
    check("nor after a restart of all", until(lambda: answers(0) and answers(1)) and not said() and not marks())
    end(signal.SIGKILL, 0, 1, 2)
    start(0, 1, 2)
    check("the next crash is said again", until(lambda: marks() == [0, 1, 2]) and until(lambda: said().startswith("Nodes 0, 1 and 2 say, last")))
finally:
    for p in procs.values():
        p.kill()
        p.wait()
    shutil.rmtree(ROOT, ignore_errors=True)
sys.exit(1 if bad else 0)
