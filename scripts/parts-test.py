#!/usr/bin/env python3
"""Parts of nodes' directories are gone: which nodes start, and what they
answer. The rule (docs/02-write-path.md, 5): a directory is whole, or empty,
or its node does not start and says what is missing. No confirmed row is ever
answered as "not there".

  scripts/parts-test.py [WORD...]   only cases with every WORD in their name;
                                    about 8 s a case; exits 1 if one is bad

Two data nodes and a witness confirm rows and are killed. Parts of some
directories are taken away, and the nodes start again WITHOUT --new-cluster.
What has to come, for each node, by what it has left (`expected`, below):

  all parts                       it runs
  none (perhaps the certificate)  it waits for a copy, and has one once the
                                  other two run; until then it does not count
  anything between                it stops, names a part that is missing, and
                                  has changed nothing

and for the cluster: every row if two nodes run and one of them is a data
node that had the last write, else no answer at all.

The parts: node, hardstate, logbase, flushed, wal (the directory), segment
(all files in it), store (the directory), MANIFEST, table (one of the files it
names), key and certificate (made anew if one is gone: they are not data).
Kinds of cases: "small" (one row, nothing in tables yet), "big" (tables, and a
log that starts later), "stale" (node 0 was down when the last write was
confirmed) and "old": a directory that a version without the file `node`
wrote. OLD_BIN=FILE is such a version, without it these are left out. Such a
directory is whole without `node`, `flushed` and `logbase`.

NADB_BIN, PORT (the first of 9, default 18800), SEED, RANDOM (so many more
subsets, default 10). Needs the mysql client.
"""
import atexit, hashlib, os, random, shutil, signal, socket, struct, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
BIN = os.path.abspath(os.environ.get("NADB_BIN", HERE + "/../target/release/nadb"))
OLD = os.environ.get("OLD_BIN")
P = int(os.environ.get("PORT", "18800"))
ROOT = tempfile.mkdtemp(prefix="nadb-parts-", dir="/dev/shm")
ENV = {k: v for k, v in os.environ.items() if not k.startswith(("NADB_", "MYSQL_"))} | {"NADB_CLUSTER": ",".join(f"{i}={'DDW'[i]}@127.0.0.1:{P + i}:{P + 3 + i}" for i in range(3))}
PARTS = ["node", "hardstate", "logbase", "flushed", "wal", "segment", "store", "MANIFEST", "table"]
CERTS = ["key", "certificate"]
INSIDE = {"wal": ["segment"], "store": ["MANIFEST", "table"]}
procs = {}


def stop(i=None):
    for n in [i] if i is not None else list(procs):
        procs[n].kill()
        procs.pop(n).wait(20)


def finish():
    stop()
    shutil.rmtree(ROOT, ignore_errors=True)
atexit.register(finish)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))


def start(d, i, bin, *new):
    a = [bin, "serve", *new, "--id", str(i), "--dir", f"{d}/{i}"] + (["--mysql", f"127.0.0.1:{P + 6 + i}"] if i < 2 else [])
    with open(f"{d}/{i}.log", "a") as log:
        procs[i] = subprocess.Popen(a, env=ENV, stdout=subprocess.DEVNULL, stderr=log)


def sql(i, q):
    r = subprocess.run(["mysql", "--no-defaults", "--ssl-mode=DISABLED", "-h127.0.0.1", f"-P{P + 6 + i}", "-uroot", "--connect-timeout=2", "-N", "-e", q], capture_output=True, text=True)
    return r.stdout.strip() if r.returncode == 0 else "ERROR " + r.stderr.strip()[-150:]


def line(i, q):
    try:
        with socket.create_connection(("127.0.0.1", P + 3 + i), 2) as s:
            s.settimeout(3)
            s.sendall(q.encode() + b"\n")
            return s.makefile().readline()
    except OSError:
        return ""


def until(seconds, f):
    end = time.time() + seconds
    while time.time() < end:
        v = f()
        if v:
            return v
        time.sleep(0.1)


def tables(d):
    return sorted(f for f in os.listdir(d + "/store") if f.endswith(".sst")) if os.path.isdir(d + "/store") else []


def log_base(d):
    b = open(d + "/logbase", "rb").read() if os.path.exists(d + "/logbase") else b""
    return max([struct.unpack_from("<Q", b, at + 8)[0] for at in (0, 512) if len(b) >= at + 16] + [0])


def template(kind):
    """Directories of three killed nodes with confirmed rows."""
    d, bin = f"{ROOT}/{kind}", OLD if kind == "old" else BIN
    big = kind in ("big", "old")
    os.makedirs(d)
    new = ["--new-cluster"] if b"--new-cluster" in open(bin, "rb").read() else []
    for i in range(3):
        start(d, i, bin, *new)
    write = lambda q: any(sql(i, q) == "" for i in procs if i < 2)
    assert until(30, lambda: write("CREATE DATABASE IF NOT EXISTS f; CREATE TABLE IF NOT EXISTS f.t (id INT PRIMARY KEY, v LONGTEXT)")), "no cluster"
    assert until(20, lambda: write("REPLACE INTO f.t VALUES (0, REPEAT('0', 10))")), "a write was not confirmed"
    if big:
        # (More than 50,000 entries: the log's start goes.)
        many = []
        for n in range(8):
            with open(f"{d}/{n}.sql", "w") as f:
                f.write("".join(f"REPLACE INTO f.t VALUES ({n * 1000 + k % 1000 + 1}, REPEAT('{k % 10}', 300));\n" for k in range(9000)))
            many.append(subprocess.Popen(["mysql", "--no-defaults", "--ssl-mode=DISABLED", "-h127.0.0.1", f"-P{P + 6}", "-uroot"], stdin=open(f"{d}/{n}.sql")))
        assert all(c.wait() == 0 for c in many), "writes were not confirmed"
        assert until(40, lambda: write("REPLACE INTO f.t VALUES (0, REPEAT('0', 10))") and all(log_base(f"{d}/{i}") > 0 for i in range(3)) and tables(d + "/0") and tables(d + "/1")), "no tables"
    if kind == "stale":
        time.sleep(1)
        stop(0)
        assert until(20, lambda: write("REPLACE INTO f.t VALUES (7, REPEAT('7', 10))")), "the last write was not confirmed"
    assert until(20, lambda: any('"ok":true' in line(i, "PUT instant k v") for i in procs if i < 2)), "no PUT"
    time.sleep(0.5)
    stop()
    return d, "8001\t2400010" if big else "2\t20" if kind == "stale" else "1\t10"


def at(d, part):
    """The files that are this part."""
    if part == "segment":
        return [f"{d}/wal/{f}" for f in os.listdir(d + "/wal")] if os.path.isdir(d + "/wal") else []
    if part == "table":
        return [f"{d}/store/{f}" for f in tables(d)[:1]]
    p = {"MANIFEST": "store/MANIFEST", "key": "tls-key.pem", "certificate": "tls-cert.pem"}.get(part, part)
    return [f"{d}/{p}"] if os.path.exists(f"{d}/{p}") else []


def whole(gone):
    """With what goes with a directory."""
    return set(gone) | {x for g in gone for x in INSIDE.get(g, [])}


def expected(had, gone):
    """What a node must do that had these parts, and lost some."""
    if gone == "down":
        return "down"
    gone, had = whole(gone) & had - set(CERTS), had - set(CERTS)
    if not gone:
        return "runs"
    return "waits" if gone == had else "stops"


def state(d):
    out = []
    for path, _, fs in os.walk(d):
        for f in fs:
            if f not in ("running.lock", "tls-key.pem", "tls-cert.pem"):
                p = os.path.join(path, f)
                out.append((p, hashlib.md5(open(p, "rb").read()).hexdigest()))
    return sorted(out)


def case(kind, tmpl, rows, lost):
    """lost: node -> the parts it lost, or "down"."""
    d = f"{ROOT}/c"
    shutil.rmtree(d, ignore_errors=True)
    shutil.copytree(tmpl, d)
    want, had = {}, {}
    for i in range(3):
        had[i] = {p for p in PARTS + CERTS if at(f"{d}/{i}", p)} - ({"logbase"} if kind == "old" else set())
        gone = lost.get(i, [])
        want[i] = expected(had[i], gone)
        for p in gone if gone != "down" else []:
            for f in at(f"{d}/{i}", p):
                shutil.rmtree(f) if os.path.isdir(f) else os.remove(f)
    before = {i: state(f"{d}/{i}") for i in range(3)}
    logs = {i: os.path.getsize(f"{d}/{i}.log") for i in range(3)}
    said = lambda i: (open(f"{d}/{i}.log").read()[logs[i]:].splitlines() or [""])[-1]
    up = [i for i in range(3) if want[i] != "down"]
    for i in up:
        start(d, i, BIN)
    runs = [i for i in up if want[i] == "runs"]
    serves = len(runs) >= 2 and any(i in runs for i in ([1] if kind == "stale" else [0, 1]))
    all_of = {i for i in (0, 1) if serves and want[i] in ("runs", "waits")}
    bad, full, t0 = [], set(), time.time()
    # Every answer counts, from the first one on.
    while time.time() < t0 + (40 if serves else 9 if len(runs) and len(up) > 1 else 4):
        for i in [i for i in up if i < 2]:
            v, g = sql(i, "SELECT COUNT(*), COALESCE(SUM(LENGTH(v)), 0) FROM f.t"), line(i, "GET k")
            if not v.startswith("ERROR") and v != rows or "Unknown database" in v or "doesn't exist" in v:
                bad.append(f"node {i} answers {v[-60:]!r} for {rows!r}")
            # (A node that is still catching up says so with its role.)
            if '"found":false' in g and '"role":"peacekeeper"' in g:
                bad.append(f"node {i} leads and says that the key is not there")
            if v == rows and '"found":true' in g:
                full.add(i)
        if bad or serves and full >= all_of:
            break
        time.sleep(0.2)
    time.sleep(0.3)
    for i in up:
        ran = procs[i].poll() is None
        if want[i] == "stops" and ran:
            bad.append(f"node {i} runs")
        elif want[i] == "stops":
            if state(f"{d}/{i}") != before[i]:
                bad.append(f"node {i} changed its directory")
            names = {"segment": "wal", "table": ".sst"}
            if not any(names.get(p, p) in said(i) for p in whole(lost[i]) & had[i]) or "docs/" not in said(i):
                bad.append(f"node {i} does not say what is missing and what to do: {said(i)[:150]}")
        elif not ran:
            bad.append(f"node {i} stopped: {said(i)[:200]}")
    if serves and full < all_of:
        bad.append(f"every row only from {sorted(full)}")
    if not serves and full:
        bad.append(f"rows from {sorted(full)}, without two whole nodes")
    stop()
    return list(dict.fromkeys(bad)), " ".join(f"{i} {want[i]}," for i in range(3)) + (" every row" if serves else " no answer")


rng = random.Random(int(os.environ.get("SEED", "1")))
EMPTY = PARTS
sets = [[p] for p in PARTS + CERTS] + [[q for q in PARTS if q != p and p not in INSIDE.get(q, [])] for p in PARTS]
sets += [["wal", "flushed"], ["wal", "flushed", "node"], ["segment", "flushed", "node"], ["hardstate", "node"], ["store", "node"], ["logbase", "node"], ["flushed", "node"], ["hardstate", "wal", "flushed", "logbase", "node"], EMPTY, PARTS + CERTS]
sets += [rng.sample(PARTS, rng.randint(2, len(PARTS) - 2)) for _ in range(int(os.environ.get("RANDOM", "10")))]
cases = []
# One set, on one node, on two, on all.
for s in sets:
    cases += [("small", {i: s for i in nodes}) for nodes in ([1], [2], [0, 1], [1, 2], [0, 1, 2])]
    cases += [("big", {i: s for i in nodes}) for nodes in ([0], [0, 1, 2])]
# Every partial state of one node beside every state of the second.
second = [[], EMPTY, ["wal", "flushed"], ["hardstate"], "down"]
for s in [[p] for p in PARTS] + [["wal", "flushed"], ["wal", "flushed", "node"], ["hardstate", "node"]]:
    cases += [("stale", {a: s, b: t}) for a, b in ((1, 2), (2, 1)) for t in second]
    cases += [("small", {1: s, b: t}) for b in (0, 2) for t in second[1:]]
cases += [("stale", {a: t, b: u}) for a, b in ((1, 2),) for t in (EMPTY, "down") for u in second]
for s in [], ["hardstate"], ["wal"], ["segment"], ["store"], ["MANIFEST"], ["table"], ["wal", "logbase"], ["logbase", "segment"], EMPTY:
    cases += [("old", {i: s for i in nodes}) for nodes in ([0], [2], [0, 1, 2])]

templates, count, failed, seen = {}, 0, 0, set()
for kind, lost in cases:
    name = f"{kind}: " + ", ".join(f"node {i} " + ("down" if s == "down" else "empty" if s == EMPTY else "without " + "+".join(s) if s else "whole") for i, s in sorted(lost.items()))
    if name in seen or not all(w in name for w in sys.argv[1:]) or kind == "old" and not OLD:
        continue
    seen.add(name)
    if kind not in templates:
        templates[kind] = template(kind)
    bad, want = case(kind, *templates[kind], lost)
    count, failed = count + 1, failed + bool(bad)
    print(f"{'FAIL' if bad else 'ok  '} {name}: expected {want}{'; got: ' if bad else ''}{'; '.join(bad)}", flush=True)
print(f"{count - failed} of {count} cases are good")
sys.exit(1 if failed else 0)
