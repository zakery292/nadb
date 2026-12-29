#!/usr/bin/env python3
"""A data node in a later term than its Peacekeeper needs a whole copy: it gets
one. (It dropped the offer of a copy from a term gone by without a word, was
offered it for ever, and could stay behind for good.)

It does NOT fail without that repair: the thread that sends to a peer repeats
the last empty Append, over a new connection too, and an answer to one of those
tells of the later term as well. With that repeat taken out, 5 of 13 rounds
stayed behind without the repair and 0 of 13 with it (29 December 2026). The
test of the repair itself is own_vote.rs.

  scripts/late-term-test.py [ROUNDS]   exits 1 if it stays behind in one

The peer traffic goes through proxies. Node 0 leads and stands still for a
moment; node 1 asks for votes over a slow link, begins a later term, and is cut
off before anybody hears of it. Node 0 goes on in the old term with the
witness, and they confirm so much that the log node 1 needs is gone. Then the
network is back. Nothing is restarted: a start would tell the others the term.

NADB_BIN, PORT (the first of 19, default 18900), WAIT (seconds, default 40).
Needs the mysql client and about 1 GB in /dev/shm.
"""
import os, queue, shutil, signal, socket, subprocess, sys, tempfile, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
BIN = os.path.abspath(os.environ.get("NADB_BIN", HERE + "/../target/release/nadb"))
P, WAIT = int(os.environ.get("PORT", "18900")), int(os.environ.get("WAIT", "40"))
ENV = {k: v for k, v in os.environ.items() if not k.startswith(("NADB_", "MYSQL_"))}


def cluster(me=None):
    via = lambda i: P + i if me in (None, i) else P + 9 + 3 * me + i
    return ENV | {"NADB_CLUSTER": ",".join(f"{i}={'DDW'[i]}@127.0.0.1:{via(i)}:{P + 3 + i}" for i in range(3))}


class Link:
    """What node `a` sends to node `b` over the connection it opened, and back."""

    def __init__(self, a, b):
        self.b, self.cut, self.lost, self.slow, self.open = b, False, False, 0.0, []
        self.s = socket.create_server(("127.0.0.1", P + 9 + 3 * a + b))
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        while True:
            try:
                c = self.s.accept()[0]
            except OSError:
                return
            try:
                assert not self.cut
                u = socket.create_connection(("127.0.0.1", P + self.b), 1)
                u.settimeout(None)
            except (OSError, AssertionError):
                c.close()
                continue
            self.open.append((c, u))
            for x, y in ((c, u), (u, c)):
                q = queue.Queue()
                threading.Thread(target=self.read, args=(x, y, q), daemon=True).start()
                threading.Thread(target=self.write, args=(x, y, q), daemon=True).start()

    def read(self, x, y, q):
        try:
            while b := x.recv(1 << 16):
                q.put((time.time() + self.slow, b))
        except OSError:
            pass
        q.put((0, b""))

    def write(self, x, y, q):
        try:
            while True:
                at, b = q.get()
                if at > time.time():
                    time.sleep(at - time.time())
                if not b or self.cut:
                    break
                if not self.lost:
                    y.sendall(b)
        except OSError:
            pass
        self.end(x, y)

    def end(self, *pair):
        for s in pair:
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            s.close()

    def off(self):
        self.cut = True
        for pair in self.open:
            self.end(*pair)
        self.open = []


def one(n):
    root = tempfile.mkdtemp(prefix="nadb-lateterm-", dir="/dev/shm")
    links = {(a, b): Link(a, b) for a in range(3) for b in range(3) if a != b}
    of1 = [l for k, l in links.items() if 1 in k]
    procs = {}

    def sql(i, q, t=60):
        r = subprocess.run(["mysql", "--no-defaults", "--ssl-mode=DISABLED", "-h127.0.0.1", f"-P{P + 6 + i}", "-uroot", "--connect-timeout=10", "-N", "-e", q], capture_output=True, text=True, timeout=t)
        return r.returncode == 0, (r.stdout + r.stderr).strip()

    def term(i):
        try:
            with socket.create_connection(("127.0.0.1", P + 3 + i), 1) as s:
                s.sendall(b"STATUS\n")
                r = s.makefile().readline()
                return int(r.split('"term":')[1].split(",")[0])
        except (OSError, IndexError, ValueError):
            return 0

    def rows():
        out = subprocess.run([BIN, "status"], env=cluster(), capture_output=True, text=True).stdout
        return {int(w[0]): w for w in map(str.split, out.splitlines()) if w and w[0].isdigit()}

    def until(what, t, every=0.2):
        t0 = time.time()
        while time.time() < t0 + t:
            if what():
                return max(0.1, round(time.time() - t0, 1))
            time.sleep(every)
        return None

    try:
        for i in range(3):
            args = [BIN, "serve", "--new-cluster", "--id", str(i), "--dir", f"{root}/{i}", *(["--mysql", f"127.0.0.1:{P + 6 + i}"] if i < 2 else [])]
            procs[i] = subprocess.Popen(args, env=cluster(i), stdout=subprocess.DEVNULL, stderr=open(f"{root}/{i}.log", "a"))
        assert until(lambda: sql(0, "CREATE DATABASE IF NOT EXISTS f; CREATE TABLE IF NOT EXISTS f.t (id INT PRIMARY KEY, b LONGBLOB)")[0], 40), "no Peacekeeper"
        ahead = False
        for turn in range(40):
            for l in of1:
                l.cut = False
            r = {}
            assert until(lambda: r.update(rows()) or (sorted(r) == [0, 1, 2] and "peacekeeper" in (r[0][2], r[1][2]) and r[0][7] == r[1][7] and r[0][3] == r[1][3]), 60), f"they do not agree: {r}"
            if r[0][2] != "peacekeeper":
                # (Node 1 leads: a pause hands the role to node 0.)
                procs[1].send_signal(signal.SIGSTOP)
                time.sleep(3)
                procs[1].send_signal(signal.SIGCONT)
                continue
            was = term(1)
            for l in of1:
                l.slow = 0.3
            time.sleep(0.5)
            procs[0].send_signal(signal.SIGSTOP)
            began = until(lambda: term(1) > was, 6, 0.01)
            for l in of1:
                l.off()
                l.slow = 0.0
            procs[0].send_signal(signal.SIGCONT)
            if began and until(lambda: sql(0, "REPLACE INTO f.t VALUES (0, 'x')", 15)[0], 15) and term(0) < term(1):
                ahead = True
                break
        assert ahead, "node 1 never was in a later term"
        terms, base, k = (term(0), term(1)), 0, 0
        last = int(rows()[1][4])
        while base <= last:
            assert k < 600, "the log was never cut"
            k += 1
            row = f"REPLACE INTO f.t VALUES ({k}, REPEAT(CHAR({65 + k % 26}), 1000000))"
            assert until(lambda: sql(0, row)[0], 30), f"row {k} is not confirmed: {sql(0, row)[1]}"
            if k % 25 == 0:
                logs = subprocess.run([BIN, "log", "compare"], env=cluster(), capture_output=True, text=True).stdout
                base = next((int(l.split()[2]) for l in logs.splitlines() if l.startswith("0 ")), 0)
        before = (term(0), term(1))
        # The network comes back, breaks once more, and is back. (What node 0
        # still had to send from before the log was cut is lost with that. One
        # old Append is enough to tell it of the later term.)
        for l in of1:
            l.lost, l.cut = True, False
        time.sleep(3)
        for l in of1:
            l.off()
            l.lost = l.cut = False
        took = until(lambda: (lambda r: r[1][7] == r[0][6] != "0")(rows()), WAIT)
        ok = took is not None and sql(1, "SELECT COUNT(*) FROM f.t") == (True, str(k + 1))
        after = rows()
        said = f"has all after {took} s" if ok else f"STILL BEHIND after {WAIT} s"
        print("ok  " if ok else "BAD ", f"round {n} ({turn + 1} tries): terms {before[0]} and {before[1]}, node 1 ends at {last}, the log starts at {base}; node 1 {said}; now terms {after[0][3]} and {after[1][3]}, applied {after[0][7]} and {after[1][7]}", flush=True)
        return ok
    finally:
        for p in procs.values():
            p.send_signal(signal.SIGCONT)
            p.kill()
            p.wait()
        for l in links.values():
            l.off()
            l.end(l.s)
        shutil.rmtree(root, ignore_errors=True)


sys.exit(0 if all([one(n + 1) for n in range(int(sys.argv[1]) if len(sys.argv) > 1 else 3)]) else 1)
