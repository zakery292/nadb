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

Two more kinds change something instead of taking it away:

  "takeover"  node 0 was cut off in the middle of taking over a copy of the
              state, at each of its steps, and that copy is whole or not. It
              runs if a store is left that is whole and goes with the log.
  "aged"      one file is an older one, from before the last writes. It runs
              if that says nothing wrong (`flushed`, which may lag), else it
              stops.

  "promise"   the file `promise` (docs/16-read-lease.md) is lost, damaged or an
              older one. The node runs, and gives no vote for 30 s.

  "beside"    a healthy directory with something in it that does not belong
              there. That is no reason to look at less: the node runs with
              all it has, or stops.

A node that stops has left every byte of its directory as it was.

NADB_BIN, PORT (the first of 9, default 18800), SEED, RANDOM (so many more
subsets, default 10). Needs the mysql client.
"""
import atexit, hashlib, os, random, re, shutil, signal, socket, struct, subprocess, sys, tempfile, time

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
    big = kind in ("big", "old", "takeover", "aged")
    os.makedirs(d)
    new = ["--new-cluster"] if b"--new-cluster" in open(bin, "rb").read() else []
    for i in range(3):
        start(d, i, bin, *new)
    write = lambda q: any(sql(i, q) == "" for i in procs if i < 2)
    assert until(30, lambda: write("CREATE DATABASE IF NOT EXISTS f; CREATE TABLE IF NOT EXISTS f.t (id INT PRIMARY KEY, v LONGTEXT)")), "no cluster"
    assert until(20, lambda: write("REPLACE INTO f.t VALUES (0, REPEAT('0', 10))")), "a write was not confirmed"
    if kind == "takeover":
        # (Node 0 has a store with rows, and then falls behind.)
        assert until(20, lambda: write("REPLACE INTO f.t VALUES (0, REPEAT('0', 10))"))
        time.sleep(0.5)
        stop(0)
    if kind.startswith("aged"):
        assert until(20, lambda: any('"ok":true' in line(i, "PUT instant a b") for i in (0, 1)))
        time.sleep(1)
        stop()
        for i in range(3):
            shutil.copytree(f"{d}/{i}", f"{d}/early/{i}")
        for i in range(3):
            start(d, i, bin)
        assert until(20, lambda: write("REPLACE INTO f.t VALUES (0, REPEAT('0', 10))")), "no write after the second start"
    if big:
        # (More than 50,000 entries: the log's start goes.)
        many = []
        for n in range(8):
            with open(f"{d}/{n}.sql", "w") as f:
                f.write("".join(f"REPLACE INTO f.t VALUES ({n * 1000 + k % 1000 + 1}, REPEAT('{k % 10}', 300));\n" for k in range(9000)))
            many.append(subprocess.Popen(["mysql", "--no-defaults", "--ssl-mode=DISABLED", "-h127.0.0.1", f"-P{P + 6 + (kind == 'takeover')}", "-uroot"], stdin=open(f"{d}/{n}.sql")))
        assert all(c.wait() == 0 for c in many), "writes were not confirmed"
        assert until(40, lambda: write("REPLACE INTO f.t VALUES (0, REPEAT('0', 10))") and all(log_base(f"{d}/{i}") > 0 for i in procs) and all(tables(f"{d}/{i}") for i in procs if i < 2)), "no tables"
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
            p = os.path.join(path, f)
            out.append((p, hashlib.md5(open(p, "rb").read()).hexdigest()))
        out.append((path, "directory"))
    return sorted(out)


def fnv(b):
    h = 0xCBF29CE484222325
    for x in b:
        h = (h ^ x) * 0x100000001B3 % 2**64
    return h


def summed(*words):
    b = struct.pack(f"<{len(words)}Q", *words)
    return b + struct.pack("<Q", fnv(b))


def put(path, b):
    with open(path, "wb") as f:
        f.write(b)


def log_says(d):
    """(base, its term, last, its term) of the log in d."""
    r = subprocess.run([BIN, "log", "--dir", d], capture_output=True, text=True).stdout
    n = [l.split() for l in r.splitlines() if l.startswith(("log base", "last entry"))]
    return tuple(int(x.strip("()")) for l in n for x in (l[2], l[4]))


def checkpoint(store):
    return struct.unpack_from("<Q", open(store + "/MANIFEST", "rb").read(), 16)[0]


def harm(store, how):
    """Damage a copy: how a disk or a person can."""
    first = next((f"{store}/{f}" for f in sorted(os.listdir(store)) if f.endswith(".sst")), None) if os.path.isdir(store) else None
    if how == "gone":
        shutil.rmtree(store)
    elif how == "no-table":
        os.remove(first)
    elif how == "no-MANIFEST":
        os.remove(store + "/MANIFEST")
    elif how == "bad-block":
        b = bytearray(open(first, "rb").read())
        b[7] ^= 1
        put(first, bytes(b))
    elif how == "bad-mark":
        b = bytearray(open(store + "/SNAPSHOT", "rb").read())
        b[2] ^= 1
        put(store + "/SNAPSHOT", bytes(b))
    elif how == "old-MANIFEST":
        put(store + "/MANIFEST", open(NEW_MANIFEST, "rb").read())


STEPS = ["copied", "marked", "emptied", "base", "aside", "swapped", "settled", "removing"]
HARMS = ["whole", "gone", "no-table", "no-MANIFEST", "old-MANIFEST", "bad-block", "bad-mark"]


def took_over(d, step, how):
    """Node 0 was so far with a copy of node 1's state. What must come."""
    at = STEPS.index(step)
    copy, live, old = f"{d}/0/store.incoming", f"{d}/0/store", f"{d}/0/store.old"
    shutil.copytree(f"{d}/1/store", copy)
    index, term = checkpoint(copy), log_says(f"{d}/1")[3]
    assert log_says(f"{d}/0")[2] < index
    # (Before it asks for a copy it has the term of the node it comes from.)
    vote = struct.pack("<QBI", term, 0, 0)
    slot = lambda c: struct.pack("<Q", c) + vote + struct.pack("<Q", fnv(struct.pack("<Q", c) + vote)) + b"allparts"
    put(f"{d}/0/hardstate", slot(1000).ljust(512, b"\0") + slot(1001).ljust(512, b"\0"))
    if at >= 1:
        put(copy + "/SNAPSHOT", summed(index, term))
    if at == 2:
        # (The log goes first, then comes the new base.)
        base, bterm = log_says(f"{d}/0")[:2]
        cuts = struct.unpack_from("<Q", open(f"{d}/0/flushed", "rb").read(), 16)[0]
        put(f"{d}/0/flushed", summed(base, bterm, cuts + 1).ljust(512, b"\0"))
        shutil.rmtree(f"{d}/0/wal")
        os.mkdir(f"{d}/0/wal")
        put(f"{d}/0/wal/seg-{base + 1:020}", b"")
    if at >= 3:
        put(f"{d}/0/logbase", summed(1000, index, term).ljust(512, b"\0") + summed(1001, index, term).ljust(512, b"\0"))
        cuts = struct.unpack_from("<Q", open(f"{d}/0/flushed", "rb").read(), 16)[0]
        put(f"{d}/0/flushed", summed(index, term, cuts + 1).ljust(512, b"\0"))
        shutil.rmtree(f"{d}/0/wal")
        os.mkdir(f"{d}/0/wal")
        put(f"{d}/0/wal/seg-{index + 1:020}", b"")
    if at >= 4:
        os.rename(live, old)
    if at >= 5:
        os.rename(copy, live)
    if at >= 6:
        os.remove(live + "/SNAPSHOT")
    if at >= 7:
        os.remove(old + "/MANIFEST")
    harm(live if at >= 5 else copy, how)
    if at < 3 or how == "whole" or how == "bad-mark" and at >= 5:
        return "runs"
    return "stops"


def went_back(d, how):
    """Node 0 has a copy that says it is at the log's base, and the store before it."""
    base, term = log_says(f"{d}/0")[:2]
    shutil.copytree(f"{d}/0/store", f"{d}/0/store.incoming")
    os.rename(f"{d}/0/store", f"{d}/0/store.old")
    put(f"{d}/0/store.incoming/SNAPSHOT", summed(base, term))
    harm(f"{d}/0/store.incoming", how)
    return "runs"


# Something beside the parts of a healthy node.
BESIDE = {"log": "stops", "incomplete": "runs", "new-cluster": "runs", "node.tmp": "runs", "promise.tmp": "runs", "hardstate.tmp": "runs", "flushed.tmp": "runs", "logbase.tmp": "runs",
          "stopped-clean": "runs", "wal/seg-1": "runs", "wal/seg-x": "runs", "store.incoming/MANIFEST": "runs", "store.incoming/SNAPSHOT": "runs",
          "store.incoming/x": "runs", "store.old/MANIFEST": "runs", "store/000900.sst": "runs", "store/MANIFEST.tmp": "runs", "store/unnamed/000001.sst": "runs"}

# What an older one of each file must lead to, in a node that has tables and
# whose log starts later, and in one without.
# (logbase: the log here is one file still, so from the older base on every
# entry is there. Where the first files are gone it stops: start_tests.rs.)
AGED = {"hardstate": "stops", "logbase": "runs", "flushed": "runs", "node": "runs", "MANIFEST": "stops", "segment": "stops"}
AGED_SMALL = AGED | {"MANIFEST": "runs"}


def case(kind, tmpl, rows, lost):
    """lost: node -> the parts it lost, or "down", or what was done to it."""
    d = f"{ROOT}/c"
    shutil.rmtree(d, ignore_errors=True)
    shutil.copytree(tmpl, d)
    want, had = {}, {}
    for i in range(3):
        had[i] = {p for p in PARTS + CERTS if at(f"{d}/{i}", p)} - ({"logbase"} if kind == "old" else set())
        gone = lost.get(i, [])
        if isinstance(gone, tuple):
            what, *how = gone
            if what == "takeover":
                want[i] = took_over(d, *how)
            elif what == "back":
                want[i] = went_back(d, *how)
            elif what == "harm":
                harm(f"{d}/{i}/store", *how)
                want[i] = "stops"
            elif what == "promise":
                want[i], f = "runs", f"{d}/{i}/promise"
                b = open(f, "rb").read()
                if how[0] == "lost":
                    os.remove(f)
                else:
                    put(f, b[:-1] + bytes([b[-1] ^ 1]) if how[0] == "damaged" else summed(1000))
            elif what == "beside":
                want[i] = BESIDE[how[0]]
                os.makedirs(os.path.dirname(f"{d}/{i}/{how[0]}"), exist_ok=True)
                put(f"{d}/{i}/{how[0]}", b"not of this node")
            else:
                # (A witness has no rows: its MANIFEST says nothing.)
                want[i] = "runs" if i == 2 and how[0] == "MANIFEST" else (AGED if kind == "aged" else AGED_SMALL)[how[0]]
                for f in at(f"{d}/{i}", how[0]):
                    was = f"{tmpl}/early/{i}/" + os.path.relpath(f, f"{d}/{i}")
                    if os.path.exists(was):
                        shutil.copy(was, f)
                    elif how[0] == "segment":
                        want[i] = "runs" # (none of that name)
            continue
        want[i] = expected(had[i], gone)
        if {q for q in PARTS if q not in sum(INSIDE.values(), [])} <= set(gone) and os.path.exists(f"{d}/{i}/promise"):
            os.remove(f"{d}/{i}/promise") # (Else it is not empty, and refused.)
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
    # (The copy ends where node 1 last wrote its tables. What came after that was
    # confirmed by node 1 and the witness, which keeps no rows: only node 1 has it.)
    only_1 = kind == "takeover" and want[1] == "down"
    serves &= not only_1
    all_of = {i for i in (0, 1) if serves and want[i] in ("runs", "waits")}
    bad, full, t0 = [], set(), time.time()
    late = {i for i in up if isinstance(lost.get(i), tuple) and lost[i][0] == "promise"}
    for i in sorted(late):
        s = until(5, lambda: line(i, "STATUS"))
        if not s or int(re.search(r'"votes_in_ms":(\d+)', s)[1]) < 20000:
            bad.append(f"node {i} votes too early: {s}")
    # Every answer counts, from the first one on.
    while time.time() < t0 + (70 if serves and late else 40 if serves else 9 if len(runs) and len(up) > 1 else 4):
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
            if not (isinstance(lost[i], tuple) or any(names.get(p, p) in said(i) for p in whole(lost[i]) & had[i])) or "docs/" not in said(i):
                bad.append(f"node {i} does not say what is missing and what to do: {said(i)[:150]}")
        elif not ran:
            bad.append(f"node {i} stopped: {said(i)[:200]}")
    if serves and full < all_of:
        bad.append(f"every row only from {sorted(full)}")
    if not serves and full:
        bad.append(f"rows from {sorted(full)}, without two whole nodes")
    if only_1 and not bad:
        s = {i: line(i, "STATUS") for i in (0, 2)}
        last = {i: int(re.search(r'"last":(\d+)', s[i])[1]) for i in s if '"last":' in s[i]}
        if len(last) < 2 or last[0] >= last[2] or any('"role":"peacekeeper"' in x for x in s.values()):
            bad.append(f"no answer, and not because the witness knows of later entries: last {last}")
        start(d, 1, BIN)
        if not until(40, lambda: all(sql(i, "SELECT COUNT(*), COALESCE(SUM(LENGTH(v)), 0) FROM f.t") == rows for i in (0, 1))):
            bad.append("node 1 is back, and not every row is there")
    stop()
    return list(dict.fromkeys(bad)), " ".join(f"{i} {want[i]}," for i in range(3)) + (" every row" if serves else " no answer until node 1 is back, then every row" if only_1 else " no answer")


NEW_MANIFEST = ROOT + "/new-MANIFEST" # (as in a new, empty store)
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

cases += [("takeover", {0: ("takeover", step, how)}) for step in STEPS for how in HARMS if not (how == "bad-mark" and step in ("copied", "settled", "removing") or how == "bad-block" and step in ("settled", "removing"))]
# (With node 1 down nobody else has the rows.)
cases += [("takeover", {0: ("takeover", step, "whole"), 1: "down"}) for step in STEPS]
for other in {}, {1: "down"}:
    cases += [("big", {0: ("back", how)} | other) for how in HARMS[1:]] + [("small", {0: ("back", how)} | other) for how in ("gone", "no-MANIFEST", "bad-mark")]
    cases += [("big", {0: ("harm", how)} | other) for how in ("no-table", "no-MANIFEST", "old-MANIFEST")]
for how in "lost", "damaged", "older":
    cases += [("small", {i: ("promise", how) for i in nodes} | other) for nodes, other in (([0], {}), ([2], {0: "down"}), ([1, 2], {0: "down"}), ([0, 1, 2], {}))]
for f in BESIDE:
    cases += [("small", {0: ("beside", f)}), ("small", {0: ("beside", f), 1: "down"}), ("small", {2: ("beside", f)}), ("small", {2: ("beside", f), 1: "down"})]
for f in AGED:
    cases += [(kind, {i: ("older", f) for i in nodes} | other) for kind in ("aged", "aged-small") for nodes, other in (([0], {}), ([0], {1: "down"}), ([1], {0: "down"}), ([2], {}), ([0, 1, 2], {}))]

os.makedirs(ROOT + "/new")
start(ROOT + "/new", 0, BIN, "--new-cluster")
assert until(20, lambda: os.path.exists(ROOT + "/new/0/node")), "a new node does not start"
stop()
shutil.copy(ROOT + "/new/0/store/MANIFEST", NEW_MANIFEST)
templates, count, failed, seen = {}, 0, 0, set()
# A start that is refused makes no directory either, and no file in one.
for why, make in ("alone and not told that it is new", False), ("the same, in an empty directory", True), ("a port in use", False):
    d = f"{ROOT}/none"
    shutil.rmtree(d, ignore_errors=True)
    if make:
        os.makedirs(d)
    with socket.create_server(("127.0.0.1", P + 6)) if "port" in why else open(os.devnull):
        r = subprocess.run([BIN, "serve", *(["--new-cluster"] if "port" in why else []), "--id", "0", "--dir", d, "--mysql", f"127.0.0.1:{P + 6}"], env=ENV | {"NADB_CLUSTER": f"0=D@127.0.0.1:{P}:{P + 3}"}, capture_output=True, text=True, timeout=20)
    good = r.returncode != 0 and os.path.isdir(d) == make and not (make and os.listdir(d))
    count, failed = count + 1, failed + (not good)
    print(f"{'ok  ' if good else 'FAIL'} refused, {why}: {r.stderr.strip()[-100:]}", flush=True)
for kind, lost in cases:
    name = f"{kind}: " + ", ".join(f"node {i} " + ("down" if s == "down" else "empty" if s == EMPTY else "without " + "+".join(s) if s else "whole") if not isinstance(s, tuple) else f"node {i} " + " ".join(s) for i, s in sorted(lost.items()))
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
