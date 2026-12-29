#!/usr/bin/env python3
"""Which restarts leave a cluster with a Peacekeeper while one data node is
gone (two data nodes and a witness, real processes).

  python3 scripts/restart-test.py [path/to/nadb] [first port] [rounds]
"""
import os, re, shutil, signal, subprocess, sys, tempfile, time

BIN = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "target/release/nadb")
PORT = int(sys.argv[2]) if len(sys.argv) > 2 else 18600
ROUNDS = int(sys.argv[3]) if len(sys.argv) > 3 else 3
DIR = tempfile.mkdtemp(prefix="nadb-restart-")
CLUSTER = ",".join(f"{i}={'W' if i == 2 else 'D'}@127.0.0.1:{PORT + i}:{PORT + 10 + i}" for i in range(3))
ENV = {k: v for k, v in os.environ.items() if not k.startswith("NADB_")} | {"NADB_CLUSTER": CLUSTER}
procs, failed = {}, 0


def start(i):
    log = open(f"{DIR}/{i}.log", "a")
    procs[i] = subprocess.Popen([BIN, "serve", "--new-cluster", "--id", str(i), "--dir", f"{DIR}/{i}"], env=ENV, stdout=log, stderr=log)
    here = os.path.dirname(os.path.abspath(__file__))
    if subprocess.run([here + "/running.sh", str(i), str(procs[i].pid), f"{DIR}/{i}.log", str(PORT + i), str(PORT + 10 + i)]).returncode:
        global failed
        failed += 1
        sys.exit(1)


def stop(i, how):
    procs[i].send_signal(how)
    code = procs.pop(i).wait(15)
    assert how == signal.SIGKILL or code == 0, f"node {i} ended with {code}"


def run(*args):
    return subprocess.run([BIN, *args], env=ENV, capture_output=True, text=True, timeout=20)


def leader(within):
    end = time.time() + within
    while time.time() < end:
        m = re.search(r"^(\d)\s+data\s+peacekeeper", run("status").stdout, re.M)
        if m and int(m[1]) in procs:
            return int(m[1])
        time.sleep(0.1)
    return None


def check(what, ok):
    global failed
    failed += not ok
    print(("ok   " if ok else "FAIL ") + what, flush=True)


def put(k):
    for _ in range(20):
        if '"ok":true' in run("put", k, "v" + k).stdout.replace(" ", ""):
            return True
        time.sleep(0.2)
    return False


KILL, TERM = signal.SIGKILL, signal.SIGTERM
try:
    for i in range(3):
        start(i)
    n = 0
    for r in range(ROUNDS):
        first = leader(15)
        check(f"round {r}: a Peacekeeper with all three", first is not None)
        if first is None:
            break
        stop(first, KILL)
        left = 1 - first
        check(f"round {r}: node {left} takes over", leader(8) == left)
        stop(2, KILL); time.sleep(1); start(2)
        check(f"round {r}: the witness was killed and started", leader(8) == left)
        stop(left, KILL); stop(2, KILL); start(left); time.sleep(0.3 * r); start(2)
        check(f"round {r}: both were killed and started", leader(20) == left)  # (they ask the third one for 10 s)
        n += 1
        check(f"round {r}: a write is taken", put(f"k{n}"))
        stop(left, TERM); start(left)
        check(f"round {r}: the data node was stopped and started", leader(8) == left)
        stop(left, KILL); start(left)
        check(f"round {r}: the data node was killed: it waits for the one that may know more", leader(3) is None)
        start(first)
        check(f"round {r}: which is back", leader(15) is not None)
        check(f"round {r}: every write is there", all(f"vk{i}" in run("get", f"k{i}").stdout for i in range(1, n + 1)))
        for i in (0, 1, 2):
            stop(i, TERM)
        for i in (0, 1, 2):
            start(i)
        check(f"round {r}: all were stopped and started", leader(8) is not None)
finally:
    for p in procs.values():
        p.kill()
    if failed:
        print("logs:", DIR)
    else:
        shutil.rmtree(DIR, ignore_errors=True)
print("restart-test:", f"{failed} failed" if failed else "all held")
sys.exit(1 if failed else 0)
