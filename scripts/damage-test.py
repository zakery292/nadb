#!/usr/bin/env python3
"""One node's files are damaged, or gone, while every node is down: a confirmed
row must never be missing from an answer (docs/ROADMAP.md, R10).

  scripts/damage-test.py [WORD...]   only cases with every WORD in their name;
                                     about 10 s a case; exits 1 if one is bad

Node B ("behind") is off while rows are confirmed by the others. All are
killed, node 0's files are damaged, 0 and B start and are asked for the rows;
at last the node that was left out comes back too. Good answers: every row, or
none at all. A damaged log must also stay as it is (what was cut cannot be
looked at or repaired) and its node must not run with it. "none" does no
damage: the control.

What nadb does not see (docs/02, 5): the power goes, AND the disk has lost or
damaged what it had confirmed as synced, AND that is in the last batch. It
looks like a write that was torn, or like a log that ends there. "known-miss"
plays it; its rows are lost, and it is not counted as bad.

NADB_BIN: the binary; PORT: the first of 9 it uses (default 18700); SEED.
Needs the mysql client.
"""
import atexit, hashlib, os, random, shutil, signal, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
BIN = os.path.abspath(os.environ.get("NADB_BIN", HERE + "/../target/release/nadb"))
P = int(os.environ.get("PORT", "18700"))
SEED = int(os.environ.get("SEED", "1"))
ROOT = tempfile.mkdtemp(prefix="nadb-damage-", dir="/dev/shm")
BASE = {k: v for k, v in os.environ.items() if not k.startswith(("NADB_", "MYSQL_"))}
PAGE, procs = 4096, {}
# (To run it against a version that has no such option.)
NEW = [] if os.environ.get("OLD") else ["--new-cluster"]


def finish():
    for p in procs.values():
        p.kill()
        p.wait()
    procs.clear()
    shutil.rmtree(ROOT, ignore_errors=True)
atexit.register(finish)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))


class Case:
    def __init__(self, shape, level, how, behind, other):
        self.shape, self.level, self.how, self.behind, self.other = shape, level, how, behind, other
        self.out = ({1, 2} - {behind}).pop()  # it stays down
        self.name = f"{shape} {level} {how}, node {behind}{'W' if shape[behind] == 'W' else ''} {other}"
        self.dir = f"{ROOT}/c"
        self.env = BASE | {"NADB_CLUSTER": ",".join(f"{i}={shape[i]}@127.0.0.1:{P + i}:{P + 3 + i}" for i in range(3))}

    def start(self, i, *new):
        a = [BIN, "serve", *new, "--id", str(i), "--dir", f"{self.dir}/{i}", "--durability", self.level]
        if self.shape[i] == "D":
            a += ["--mysql", f"127.0.0.1:{P + 6 + i}"]
        with open(f"{self.dir}/{i}.log", "a") as log:
            procs[i] = subprocess.Popen(a, env=self.env, stdout=subprocess.DEVNULL, stderr=log)

    def stop(self, i, how):
        procs[i].send_signal(how)
        procs.pop(i).wait(15)

    def sql(self, i, q):
        try:
            r = subprocess.run(["mysql", "--ssl-mode=DISABLED", "-h127.0.0.1", f"-P{P + 6 + i}", "-uroot", "--connect-timeout=2", "-N", "-e", q], env=self.env, capture_output=True, text=True, timeout=12)
        except subprocess.TimeoutExpired:
            return None
        return r.stdout.strip() if r.returncode == 0 else None

    def ask(self, i, q, seconds):
        end = time.time() + seconds
        while time.time() < end:
            v = self.sql(i, q)
            if v is not None:
                return v
            time.sleep(0.2)

    def run(self, rng):
        os.makedirs(self.dir)
        for i in range(3):
            self.start(i, *NEW)
        assert self.ask(0, "CREATE DATABASE f; CREATE TABLE f.t (id INT PRIMARY KEY, v VARCHAR(200), KEY (v))", 20) is not None, "no cluster"
        time.sleep(1)
        if self.other != "in step":
            self.stop(self.behind, signal.SIGTERM if self.other == "stopped" else signal.SIGKILL)
        for k in range(30):
            rows = ",".join(f"({k * 100 + n}, REPEAT('v{k * 100 + n}', 20))" for n in range(100))
            assert self.ask(0, f"REPLACE INTO f.t VALUES {rows}", 15) is not None, "a write was not confirmed"
        rows = "SELECT COUNT(*), SUM(CRC32(CONCAT(id, v))) FROM f.t"
        want = self.ask(0, rows, 10)
        assert want and want.startswith("3000\t"), want
        time.sleep(0.3)
        for i in list(procs):
            self.stop(i, signal.SIGKILL)
        damage(f"{self.dir}/0", "wipe" if self.how.startswith("wipe") else self.how, rng)
        if self.how == "wipe-all":
            for i in 1, 2:
                damage(f"{self.dir}/{i}", "wipe", rng)
        if self.how == "wipe+torn":  # the last rows are nowhere now, but 0 and the other one confirmed them
            damage(f"{self.dir}/{self.out}", "torn", rng)
        before, mark = files(f"{self.dir}/0/wal"), os.path.getsize(f"{self.dir}/0.log")
        self.start(0)
        self.start(self.behind)
        bad, saw = [], []

        def look(i, seconds):
            v = self.ask(i, rows, seconds)
            if v is None and self.sql(i, "SHOW DATABASES LIKE 'f'") == "":
                bad.append("AN EMPTY CLUSTER WAS FOUNDED")
                return "a cluster without the database"
            if v is None:
                return "no answer"
            if v != want:
                bad.append("ROWS LOST")
                return f"{v.split()[0]} of 3000 rows" if v.split()[0] != "3000" else "other rows"
            return "every row"

        saw.append(look(0, 7))
        if saw[0] == "no answer" and self.shape[self.behind] == "D":
            saw[0] = look(self.behind, 3)
        ran = procs[0].poll() is None
        if self.how != "none" and not self.how.startswith("wipe"):
            if ran:
                bad.append("RAN WITH IT")
            if files(f"{self.dir}/0/wal") != before:
                bad.append("LOG CHANGED")
            says = open(f"{self.dir}/0.log").read()[mark:].splitlines()
            if not ran:
                saw.append("said: " + (says[-1] if says else "nothing")[:150])
        # The one that has every row comes too. (A witness has no rows to give.)
        self.start(self.out)
        with_it = self.shape[self.out] == "D"
        saw.append("then node %d too: %s" % (self.out, look(self.out if with_it else 0, 15)))
        # One killed and one stopped cleanly wait for the third, which has nothing:
        # the killed one may have forgotten what it confirmed from memory, and
        # the other one was not there. A kill of that one too gets them going.
        if with_it and self.other == "stopped" and (procs[0].poll() is not None or self.how == "wipe") and saw[-1].endswith("no answer"):
            self.stop(self.behind, signal.SIGKILL)
            self.start(self.behind)
            saw.append("they wait for it; node %d killed too: %s" % (self.behind, look(self.out, 15)))
        lost = self.how in ("wipe-all", "wipe+torn")  # (then waiting is all it can do)
        if (with_it or self.how == "none") and not lost and not saw[-1].endswith("every row") and "ROWS LOST" not in bad:
            bad.append("NEVER CAME BACK")
        # Without files it has asked for a copy, and serves it.
        if self.how == "wipe" and with_it and saw[-1].endswith("every row"):
            saw.append("then node 0 itself: " + look(0, 30))
            if not saw[-1].endswith("every row"):
                bad.append("GOT NO COPY")
        return bad, saw


def files(d):
    return {f: hashlib.sha1(open(f"{d}/{f}", "rb").read()).hexdigest() for f in sorted(os.listdir(d))} if os.path.isdir(d) else None


def damage(d, how, rng):
    if how == "wipe":
        shutil.rmtree(d)
        os.mkdir(d)
    if how == "no-wal":
        shutil.rmtree(d + "/wal")
    if how in ("none", "wipe", "no-wal"):
        return
    path = max((f"{d}/wal/{f}" for f in os.listdir(d + "/wal")), key=lambda f: len(open(f, "rb").read().rstrip(b"\0")))
    b = bytearray(open(path, "rb").read())
    used = len(b.rstrip(b"\0"))  # zeros after it are only room
    pages = used // PAGE
    if how == "known-miss":  # the last record gone, and a mark file from before it
        at = next_ = 0
        while next_ < used:
            at, next_ = next_, next_ + 12 + int.from_bytes(b[next_:next_ + 4], "little")
        term, index = (int.from_bytes(b[at + n:at + n + 8], "little") for n in (4, 12))
        del b[at:]
        if os.path.exists(d + "/flushed"):
            mark = bytearray(open(d + "/flushed", "rb").read())
            mark[:16] = (index - 1).to_bytes(8, "little") + term.to_bytes(8, "little")
            h = 0xCBF29CE484222325
            for x in mark[:24]:
                h = (h ^ x) * 0x100000001B3 % 2**64
            mark[24:32] = h.to_bytes(8, "little")
            with open(d + "/flushed", "wb") as f:
                f.write(mark)
    elif how == "torn":  # the end of its last write
        b[used - 30:] = bytes(len(b) - used + 30)
    else:
        assert pages > 20, "a small log"
    if how == "flip":
        for _ in range(2):
            b[rng.randrange(used)] ^= 1 << rng.randrange(8)
    if how == "swap":
        x, y = rng.sample(range(pages), 2)
        x, y = x * PAGE, y * PAGE
        b[x:x + PAGE], b[y:y + PAGE] = b[y:y + PAGE], b[x:x + PAGE]
    if how == "zero":
        x = rng.randrange(pages) * PAGE
        b[x:x + PAGE] = bytes(PAGE)
    if how == "cut":
        del b[used * 6 // 10:]
    with open(path, "wb") as f:
        f.write(b)


cases = [Case("DDD", "instant", "known-miss", 2, "killed")]
for level in ("instant", "default"):
    for how in ("none", "flip", "swap", "zero", "cut", "no-wal", "wipe", "wipe-all", "wipe+torn"):
        # Who is behind, and how it went down. In step: nobody is, all are killed at once.
        for shape, behind, other in (("DDD", 2, "killed"), ("DDD", 2, "stopped"), ("DDW", 1, "killed"), ("DDW", 1, "stopped"), ("DDW", 2, "in step")):
            cases.append(Case(shape, level, how, behind, other))
failed = count = missed = 0
for n, c in enumerate(cases):
    if not all(w in c.name.replace(",", "").split() for w in sys.argv[1:]):
        continue
    count += 1
    try:
        bad, saw = c.run(random.Random(f"{SEED}/{c.name}"))
    except AssertionError as e:
        bad, saw = ["DID NOT GET THAT FAR"], [str(e)]
    finally:
        for i in list(procs):
            c.stop(i, signal.SIGKILL)
        shutil.rmtree(c.dir, ignore_errors=True)
    if c.how == "known-miss" and "DID NOT GET THAT FAR" not in bad:
        print(f"{'miss' if bad else 'ok  '} {c.name}: {'; '.join(saw)}", flush=True)
        count, missed = count - 1, missed + bool(bad)
        continue
    failed += bool(bad)
    print(f"{'FAIL' if bad else 'ok  '} {c.name}: {', '.join(dict.fromkeys(bad)) + '; ' if bad else ''}{'; '.join(saw)}", flush=True)
print(f"{count - failed} of {count} cases are good" + ", and the known miss is one" * missed)
sys.exit(1 if failed else 0)
