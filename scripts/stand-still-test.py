#!/usr/bin/env python3
"""One node has crashed, as many as may be lost lose their files meanwhile, and
the Peacekeeper was up all the time (docs/02-write-path.md, 5). When all are
back, does the cluster go on, with every confirmed write?

  scripts/stand-still-test.py            by itself; exits 1 if not
  WAYOUT=1 scripts/stand-still-test.py   it stands still for 60 s, also after a
                                         clean stop and start of the healthy
                                         nodes, and goes on after kill -9 of them
  GOON=1 WHO=followed scripts/stand-still-test.py
                                         it stands still, `nadb go-on` says what
                                         can be lost, a wrong or an old code does
                                         nothing, and the right one gets it going
  NODES=DDW LEVEL=instant GOON=1 WHO=followed scripts/stand-still-test.py
                                         if the witness is ahead, it must
                                         refuse and give no code

NADB_BIN, PORT (the first of 15, default 19000), NODES (a letter for each, D or
W, default DDD; with four the healthy ones are enough, so no WAYOUT), LEVEL (default, instant), WHO (led, followed: was the healthy
node the Peacekeeper? three nodes, or five with GOON). Needs the mysql client.

Not counted as bad: with five nodes the two that lost their files wait for each
other, for each wants to hear all others first (crates/nadb/src/rebuild.rs).
"""
import json, os, shutil, signal, socket, subprocess, sys, tempfile, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
E = os.environ.get
BIN = os.path.abspath(E("NADB_BIN", HERE + "/../target/release/nadb"))
P, NODES, LEVEL, WHO, WAYOUT = int(E("PORT", "19000")), E("NODES", "DDD"), E("LEVEL", "default"), E("WHO", "led"), E("WAYOUT") == "1"
GOON = E("GOON") == "1"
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


def go_on(*more):
    r = subprocess.run([BIN, "go-on", *more], env=ENV, capture_output=True, text=True)
    return r.returncode, (r.stdout + r.stderr).strip()


def witness_ahead():
    """A witness can have the last entries without knowing if they committed."""
    if (NODES, LEVEL, WHO) != ("DDW", "instant", "followed"):
        return False

    def last(i):
        addr = ENV["NADB_CLUSTER"].split(",")[i].split("@")[1].split(":")[0]
        with socket.create_connection((addr, P + N + i), timeout=3) as link:
            link.sendall(b"STATUS\n")
            s = json.loads(link.makefile().readline())
            return s["last_term"], s["last"]

    witness = last(2)
    if witness <= last(crashed):
        return False
    code, said = go_on()
    print(said, flush=True)
    why = (f"The witness knows of entries up to {witness[1]}, and no data node that answers has them: "
           f"they may have been confirmed, and a node that does not answer (node {lost[0]}) may have their rows. "
           "This command does not give them up. See nadb log compare, and docs/02-write-path.md, part 5.")
    check("the witness is ahead and go-on refuses without a code",
          code == 1 and said.splitlines()[-1:] == [why] and "--code" not in said)
    check("it still refuses writes", not writes())
    return True


def with_a_person():
    """`nadb go-on` as a person uses it, and as nobody should."""
    code, said = go_on()
    print(said, flush=True)
    words = said.split()
    if code or "--code" not in words:
        check("nadb go-on says how to go on", False)
        return None
    give, key = words[words.index("--give-up-node") + 1], words[words.index("--code") + 1]
    check("it gives up those without files", sorted(give.split(",")) == sorted(map(str, lost)))
    again, preview = go_on()
    check("the preview describes the risk at each level", all(f"`{level}`" in said for level in ("fast", "default", "instant")))
    check("another look gives the same code and nothing has changed",
          again == 0 and key in preview.split() and not writes() and "somebody gave a node up" not in status())
    check("not with a wrong code", go_on("--give-up-node", give, "--code", "0000-0000-00")[0] != 0)
    check("not another node", go_on("--give-up-node", str(crashed), "--code", key)[0] != 0)
    end(signal.SIGKILL, crashed)
    check("not one that a majority would need", go_on()[0] != 0)
    start(crashed)
    time.sleep(6)
    code, said = go_on("--give-up-node", give, "--code", key)
    check(f"not with the code from before a restart: {said}", code != 0)
    check("and it still stands still", not writes())
    key = go_on()[1].split()
    key = key[key.index("--code") + 1]
    print(f"nadb go-on --give-up-node {give} --code {key}", flush=True)
    code, said = go_on("--give-up-node", give, "--code", key)
    print(said, flush=True)
    check("with the right code", code == 0)
    if len(lost) == 1:
        check("copy the old directory before starting empty",
              f"Copy the old directory of node {lost[0]} first if it still exists. Then start node {lost[0]} with an empty directory." in said)
    else:
        check("no promise to rebuild two empty nodes",
              "Copy each old directory first if it still exists. With two or more empty directories, each node waits for the others and none can rebuild." in said)
    t = until(writes, 30)
    check("the decision appears in status", until(lambda: "somebody gave a node up" in status(), 10) is not None)
    return t


def check_notice(nodes):
    """All three answering nodes report the decision until it is acknowledged."""
    def notice():
        return next((line for line in status().splitlines() if "somebody gave a node up" in line), "")

    def all_say():
        return notice().startswith(f"Nodes {nodes[0]}, {nodes[1]} and {nodes[2]} say")

    def restart():
        end(signal.SIGTERM, *nodes)
        start(*nodes)
        check("writes resume after a clean restart", until(writes, 30) is not None)

    check("all three report the decision", until(all_say, 15) is not None)
    print(notice(), flush=True)
    restart()
    check("the decision is still in status", until(all_say, 15) is not None)
    seen = subprocess.run([BIN, "status", "--seen"], env=ENV, capture_output=True, text=True)
    check("a person clears it on every answering node", seen.returncode == 0 and all(f"node {i}: seen" in seen.stdout for i in nodes) and not notice())
    restart()
    check("it stays cleared on every answering node", until(lambda: all(sql(i, "SELECT 1") for i in nodes), 30) is not None and not notice())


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
        # With five nodes a second one must lose its files to leave just
        # two healthy followers and the node that crashed.
        lost = led + lost[:1] if GOON and N == 5 else led[:]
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
    if GOON:
        check(after("all are back", t, 60), t is None)
        if witness_ahead():
            sys.exit(1 if bad else 0)
        t = with_a_person()
        check(after("a person gave them up", t, 30), t is not None)
    elif WAYOUT:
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
        if GOON and NODES in ("DDD", "DDDDD") and not bad:
            check_notice(here)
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
