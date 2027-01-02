#!/usr/bin/env python3
"""A block of a table goes bad under a running Peacekeeper (P342): the query
that meets it must stop the node, another one must take over with every row,
and the bad node must not come back as a healthy one.

  scripts/damaged-block.py       about half a minute; exits 1 if it did not

Needs the mysql client, and systemd-run to hold the nodes to 512 MiB: the row
of 9 MiB is then too large for the block cache, so it is read from the file.
NADB_BIN: the binary; DRILL_PORT: first of the ports it uses (default 18450).
"""
import atexit, glob, os, shutil, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
BIN = os.environ.get("NADB_BIN", HERE + "/../target/release/nadb")
P = int(os.environ.get("DRILL_PORT", "18450"))
DIR = tempfile.mkdtemp(prefix="nadb-damaged.")
SPEC = ",".join(f"{i}={'DDW'[i]}@127.0.0.1:{P + i}:{P + 10 + i}" for i in range(3))
env = {k: v for k, v in os.environ.items() if not k.startswith(("NADB_", "MYSQL_"))} | {"NADB_CLUSTER": SPEC}
procs, fails = {}, []


def ok(what, good, seen=""):
    print("   ok:" if good else "   FAILED:", what, f"({seen})" if seen != "" else "", flush=True)
    if not good: fails.append(what)

def start(i, sure=True):
    a = ["systemd-run", "--user", "--scope", "-q", "-p", "MemoryMax=512M", BIN, "serve", "--new-cluster", "--id", str(i), "--dir", f"{DIR}/{i}"]
    if i < 2: a += ["--mysql", f"127.0.0.1:{P + 20 + i}"]
    procs[i] = subprocess.Popen(a, env=env, stdout=subprocess.DEVNULL, stderr=open(f"{DIR}/{i}.log", "a"))
    ports = [P + i, P + 10 + i, *([P + 20 + i] if i < 2 else [])]
    if sure and subprocess.run([HERE + "/running.sh", str(i), str(procs[i].pid), f"{DIR}/{i}.log", *map(str, ports)]).returncode: sys.exit(1)

def finish():
    for p in procs.values():
        p.kill(); p.wait()
    shutil.rmtree(DIR, ignore_errors=True)
atexit.register(finish)

def leader():
    for l in subprocess.run([BIN, "status"], env=env, capture_output=True, text=True, timeout=30).stdout.splitlines():
        w = l.split()
        if len(w) > 3 and w[2] == "peacekeeper": return int(w[0])

def sql(i, q):
    r = subprocess.run(["mysql", "--ssl-mode=DISABLED", "-h127.0.0.1", f"-P{P + 20 + i}", "-uroot", "-N", "-e", q], env=env, capture_output=True, text=True, timeout=60)
    return r.returncode == 0, (r.stdout + r.stderr).strip()

def until(f, seconds=30):
    end = time.time() + seconds
    while time.time() < end:
        v = f()
        if v is not None and v is not False: return v
        time.sleep(0.2)


for i in range(3): start(i)
at = until(leader)
if at is None: sys.exit("no Peacekeeper")
until(lambda: sql(at, "SELECT 1")[0])
good, said = sql(at, "CREATE DATABASE t; CREATE TABLE t.few (id INT PRIMARY KEY, v INT); INSERT INTO t.few VALUES (1, 10), (2, 20); CREATE TABLE t.big (id INT PRIMARY KEY, v LONGBLOB); INSERT INTO t.big VALUES (1, REPEAT('x', 9437184))")
ok("rows written", good, said)
large = lambda i: [f for f in glob.glob(f"{DIR}/{i}/store/*.sst") if os.path.getsize(f) > 20_000]
files = until(lambda: bool(large(at) and large(1 - at)))
ok("both data nodes have the row in a table file", files is True)
if fails: sys.exit(1)
time.sleep(1)
ok("it is read before the damage", sql(at, "SELECT LENGTH(v) FROM t.big")[1] == "9437184")

# (In the middle, where the large row is: the first block has other rows, which this query does not read.)
for f in large(at):
    with open(f, "r+b") as h:
        m = os.path.getsize(f) // 2; h.seek(m); b = h.read(1); h.seek(m); h.write(bytes([b[0] ^ 0x40]))
good, said = sql(at, "SELECT LENGTH(v) FROM t.big")
ok("the damaged row is not answered", not good, said[:90])
t = time.time()
ok("the node stopped", until(lambda: procs[at].poll() is not None, 10) is True, f"exit {procs[at].poll()}")
ok("its log says why", "checksum mismatch" in open(f"{DIR}/{at}.log").read())
now = until(lambda: (lambda l: l if l not in (None, at) else None)(leader()))
ok("the other data node leads", now == 1 - at, f"after {time.time() - t:.1f} s")
if now is not None:
    until(lambda: sql(now, "INSERT IGNORE INTO t.few VALUES (3, 30)")[0])
    ok("with every row, and it writes", sql(now, "SELECT SUM(v), (SELECT LENGTH(v) FROM t.big) FROM t.few")[1] == "60\t9437184")

start(at, sure=False)  # (it may well stop again)
time.sleep(4)
back = procs[at].poll() is None
ok("started again it does not lead with the damaged file", leader() != at, "stopped again" if not back else "follows")
ok("the good node still has every row", sql(1 - at, "SELECT SUM(v), (SELECT LENGTH(v) FROM t.big) FROM t.few")[1] == "60\t9437184")
print("\nall held" if not fails else f"\n{len(fails)} FAILED")
sys.exit(1 if fails else 0)
