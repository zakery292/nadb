#!/usr/bin/env python3
"""Tries to get into a scratch cluster without the right to (doc 06, section 6).

  scripts/break-in.py            about two minutes; exits 1 if anything got in

Starts its own three nodes on 127.0.0.1 with a cluster key: wrong, replayed
and reflected handshakes, hundreds of half-open connections under load, forged
and outdated tokens, accounts without grants, a change of keys without a stop,
a killed Peacekeeper. Needs the mysql client.
NADB_BIN: the binary; DRILL_PORT: first of the ports it uses (default 18150);
DRILL_DIR: where (default: a new directory, removed at the end).
"""
import atexit, hashlib, hmac, json, os, re, shutil, socket, statistics, struct, subprocess, sys, tempfile, threading, time, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
BIN = os.environ.get("NADB_BIN", HERE + "/../target/release/nadb")
P = int(os.environ.get("DRILL_PORT", "18150"))
DIR = os.environ.get("DRILL_DIR") or tempfile.mkdtemp(prefix="nadb-break-in.")
PEER, CLIENT = [P, P + 1, P + 2], [P + 100, P + 101, P + 102]
MYSQL, HTTP = [P + 206, P + 207], [P + 166, P + 167]
SPEC = ",".join(f"{i}={'DDW'[i]}@127.0.0.1:{PEER[i]}:{CLIENT[i]}" for i in range(3))
env = {k: v for k, v in os.environ.items() if not k.startswith("NADB_")} | {"NADB_CLUSTER": SPEC}
os.makedirs(DIR, exist_ok=True)
procs, fails = {}, []


def step(t): print("\n==", t, flush=True)
def ok(what, good, seen=""):
    print("   ok:" if good else "   FAILED:", what, f"({seen})" if seen != "" else "", flush=True)
    if not good: fails.append(what)


# ---------- the cluster ----------

def key_file(name):
    f = f"{DIR}/{name}.key"
    subprocess.run([BIN, "key", "new", f], check=True, stdout=subprocess.DEVNULL)
    return f

def start(i, keys):
    a = [BIN, "serve", "--id", str(i), "--dir", f"{DIR}/{i}"]
    for k in keys: a += ["--key-file", k]
    if i < 2: a += ["--mysql", f"127.0.0.1:{MYSQL[i]}", "--http", f"127.0.0.1:{HTTP[i]}", "--ui", HERE + "/../ui"]
    procs[i] = subprocess.Popen(a, env=env, stderr=open(f"{DIR}/{i}.log", "a"))

def kill(i):
    procs[i].kill(); procs[i].wait()

def finish():
    for p in procs.values():
        p.kill(); p.wait()
    if not os.environ.get("DRILL_DIR"): shutil.rmtree(DIR, ignore_errors=True)
atexit.register(finish)

def tool(*a, key=None, timeout=60):
    r = subprocess.run([BIN, *a], env=env | ({"NADB_KEY_FILE": key} if key else {}), capture_output=True, text=True, timeout=timeout)
    return r.returncode, r.stdout + r.stderr

def state(key):
    """(leader, term) or None."""
    for l in tool("status", key=key)[1].splitlines():
        w = l.split()
        if len(w) > 3 and w[2] == "peacekeeper": return int(w[0]), int(w[3])

def up(key, nodes=3):
    for _ in range(150):
        s = state(key)
        if s and tool("status", key=key)[1].count("DOWN") <= 3 - nodes and '"ok":true' in tool("put", "up", "1", key=key)[1]: return s
        time.sleep(0.2)
    ok("the cluster is up", False, tool("status", key=key)[1]); sys.exit(1)

def sql(text, user="root", password="", node=0, db=None):
    r = subprocess.run(["mysql", "--no-defaults", "--ssl-mode=DISABLED", "-h127.0.0.1", f"-P{MYSQL[node]}", f"-u{user}", "-N", "-B", *([db] if db else [])], input=text, env=os.environ | {"MYSQL_PWD": password}, capture_output=True, text=True)
    return r.returncode == 0, (r.stdout + r.stderr).strip()


# ---------- the handshake and the token, written a second time ----------

def subkey(file, what):
    prk = hmac.digest(b"nadb cluster key 1", bytes.fromhex(open(file).read().strip()), "sha256")
    return hmac.digest(prk, what + b"\x01", "sha256")

MAGIC, ROLE = b"\xdbnad\x01", {"peer": 1, "client": 2}
def hello(role, frm, nonce): return MAGIC + bytes([ROLE[role]]) + struct.pack("<I", frm) + nonce + b"\n"
def mac(key, by, role, frm, to, a, b): return hmac.digest(key, b"nadb link 1" + by + bytes([ROLE[role]]) + struct.pack("<II", frm, to) + a + b, "sha256")

def conn(port):
    s = socket.create_connection(("127.0.0.1", port)); s.settimeout(8); return s

def take(s, n):
    b = b""
    try:
        while len(b) < n:
            x = s.recv(n - len(b))
            if not x: break
            b += x
    except (ConnectionError, socket.timeout): pass
    return b

def shake(port, role, file, frm):
    """A whole handshake: (socket, what was sent) or (None, ...)."""
    s, n, key = conn(port), os.urandom(32), subkey(file, b"link")
    s.sendall(hello(role, frm, n))
    c = take(s, 41)
    to = struct.unpack("<I", c[5:9])[0]
    proof = mac(key, b"c", role, frm, to, n, c[9:])
    s.sendall(proof)
    r = take(s, 33)
    good = r[:1] == b"\x01" and r[1:] == mac(key, b"n", role, frm, to, n, c[9:])
    return (s if good else None), hello(role, frm, n) + proof

def wrong_port(port, role):
    s = conn(port); s.sendall(hello(role, 0, os.urandom(32))); return take(s, 41) == b""

def token(file, user, password_hash, created, expires, host="%"):
    k, h = subkey(file, b"token"), lambda s: s.encode().hex()
    stamp = hmac.digest(k, f"account.{h(user)}.{h(host)}.{h(password_hash)}.{h(created)}".encode(), "sha256").hex()
    t = f"nadb1.{expires}.{h(user)}.{h(host)}.{stamp}"
    return t + "." + hmac.digest(k, t.encode(), "sha256").hex()

def web(path, tok=None, node=0, body=None, headers={}):
    """(status, JSON, headers)"""
    h = dict(headers) | ({"Authorization": "Bearer " + tok} if tok else {}) | ({"Content-Type": "application/json"} if body is not None else {})
    q = urllib.request.Request(f"http://127.0.0.1:{HTTP[node]}{path}", data=None if body is None else json.dumps(body).encode(), headers=h)
    try: r = urllib.request.urlopen(q, timeout=15)
    except urllib.error.HTTPError as e: r = e
    t = r.read().decode()
    return r.status, (json.loads(t) if t.startswith("{") else t), r.headers

def login(user, password, node=0):
    s, j, _ = web("/api/login", node=node, body={"user": user, "password": password})
    return j.get("token") if s == 200 else (s, j.get("error"))


step("without a key")
def refused(what, words, *a, e=env):
    r = subprocess.run([BIN, "serve", "--id", "0", "--dir", f"{DIR}/none", *a], env=e, capture_output=True, text=True, timeout=10)
    ok(what, r.returncode == 1 and words in r.stderr, r.stderr.strip()[-110:])
refused("a node on the network does not start", "--insecure-lan", e=env | {"NADB_CLUSTER": f"0=D@192.0.2.1:{P}:{P + 100}"})
refused("nor a console or a MySQL port there", "takes a cluster key", "--http", f"0.0.0.0:{HTTP[0]}")
A, B = key_file("a"), key_file("b")
os.chmod(A, 0o644); refused("a key others can read is not taken", "chmod 600", "--key-file", A); os.chmod(A, 0o600)

step("a cluster with a key, and no accounts yet")
for i in range(3): start(i, [A])
lead, term = up(A)
s, j, _ = web("/api/status"); ok("the console works from this machine and says the cluster is open", s == 200 and j["open"] == "no_accounts")
s, _, _ = web("/api/status", headers={"Host": "evil.example"}); ok("but not under another name (DNS rebinding)", s == 403)
good, out = sql("CREATE DATABASE shop; CREATE TABLE shop.items (id INT PRIMARY KEY, n VARCHAR(20)); INSERT INTO shop.items VALUES (1,'a'),(2,'b'); CREATE TABLE shop.wages (id INT PRIMARY KEY, n INT); INSERT INTO shop.wages VALUES (1, 5000);")
ok("tables", good, out)
sql("CREATE USER root IDENTIFIED BY 'root-pw'")
good, out = sql("CREATE USER app IDENTIFIED BY 'app-pw'; CREATE USER reader IDENTIFIED BY 'reader-pw'; GRANT SELECT ON shop.items TO reader", password="root-pw")
ok("accounts", good, out); time.sleep(1.2)

step("the nodes' own ports")
for name, port in (("client", CLIENT[lead]), ("peer", PEER[lead])):
    s = conn(port); s.sendall(b"STATUS\n" if name == "client" else struct.pack("<II", 4, 1 - lead)); r = take(s, 500)
    ok(f"{name} port, no key", r == b"" or b'"error":"key"' in r, r[:60].decode(errors="replace"))
    good, said = shake(port, name, A, 1 - lead); ok(f"{name} port, the right key gets in", good is not None)
    ok(f"{name} port, wrong key", shake(port, name, B, 1 - lead)[0] is None)
    s = conn(port); s.sendall(said); r = take(s, 74); ok(f"{name} port, a recorded handshake sent again", r[41:] == bytes(33), "answer: no")
    other = "peer" if name == "client" else "client"
    ok(f"{name} port, the {other} port's handshake", wrong_port(port, other))
    s = conn(port); s.sendall(struct.pack("<I", 0xffffffff) + b"x" * 1000); ok(f"{name} port, a frame of 4 GiB announced", len(take(s, 500)) < 200)
    s = conn(port)
    try:
        s.sendall(MAGIC + b"\x00" * (8 << 20)); r = take(s, 500)
    except ConnectionError: r = b""
    ok(f"{name} port, 8 MiB before proving anything", r == b"")
code, out = tool("status"); ok("the command line without the key says why", "--key-file" in out, out.splitlines()[1][-120:])
code, out = tool("sql", "SELECT 1", key=B); ok("and with a wrong one", code == 1 and "does not accept this cluster key" in out, out.strip())

step("reflection: in the place of a dead node, use its callers' proofs against them")
dead = 1 - lead; kill(dead)
fake = socket.socket(); fake.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); fake.bind(("127.0.0.1", PEER[dead])); fake.listen(); fake.settimeout(10)
def called():
    while True:  # (the witness calls too)
        c, _ = fake.accept(); c.settimeout(8); h = take(c, 43)
        if struct.unpack("<I", h[6:10])[0] == lead: return c, h
c, h = called(); mine = conn(PEER[lead]); mine.sendall(hello("peer", dead, h[10:42])); ch = take(mine, 41)
c.sendall(MAGIC + struct.pack("<I", dead) + ch[9:]); proof = take(c, 32); mine.sendall(proof)
ok("its proof opens no connection back to it", len(proof) == 32 and take(mine, 33) == bytes(33))
c, h = called(); c.sendall(MAGIC + struct.pack("<I", dead) + os.urandom(32)); proof = take(c, 32); c.sendall(b"\x01" + proof)
ok("its own proof sent back does not convince it", take(c, 1) == b"")
c, h = called(); c.sendall(MAGIC + struct.pack("<I", 2) + os.urandom(32)); ok("nor does another node's name", take(c, 32) == b"")
fake.close(); start(dead, [A]); up(A)
ok("the node said so", "did not prove that it holds the cluster key" in open(f"{DIR}/{lead}.log").read())

step("600 half-open connections on each port of the Peacekeeper, for 12 s, under load")
lead, term = state(A)
load = subprocess.Popen([BIN, "bench", "--n", "1000000", "--conc", "4"], env=env | {"NADB_KEY_FILE": A}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
held, until = [], time.time() + 12
def flood(port, first):
    while time.time() < until:
        for _ in range(100):
            try:
                s = conn(port); s.sendall(first); held.append(s)
            except OSError: pass
        while len(held) > 1800: held.pop(0).close()
        time.sleep(0.2)
ts = [threading.Thread(target=flood, args=a) for a in ((PEER[lead], MAGIC), (CLIENT[lead], b""), (HTTP[lead], b"GET /api/status HT"))]
[t.start() for t in ts]
def fds(): return len(os.listdir(f"/proc/{procs[lead].pid}/fd")), int(re.search(r"Threads:\s+(\d+)", open(f"/proc/{procs[lead].pid}/status").read())[1]), int(re.search(r"VmRSS:\s+(\d+)", open(f"/proc/{procs[lead].pid}/status").read())[1]) >> 10
lat, bad, most = [], 0, (0, 0, 0)
while time.time() < until:
    t = time.time(); r = tool("put", "k", "v", key=A)[1]; lat.append((time.time() - t) * 1000); bad += '"ok":true' not in r
    if not sql("SELECT COUNT(*) FROM shop.items", password="root-pw", node=lead)[0]: bad += 1
    most = tuple(map(max, most, fds())); time.sleep(0.05)
[t.join() for t in ts]; load.kill(); load.wait()
ok("honest commands and MySQL logins got through", bad <= len(lat) // 20 and len(lat) > 10, f"{len(lat)} rounds, {bad} failed; a put with its handshakes: median {statistics.median(lat):.0f} ms, worst {max(lat):.0f} ms")
ok("the node held a bounded number", most[0] < 1100, f"at most {most[0]} files, {most[1]} threads, {most[2]} MiB")
ok("the same Peacekeeper and term", state(A) == (lead, term), f"{(lead, term)}")
for s in held: s.close()
s = conn(CLIENT[lead]); s.sendall(MAGIC); t = time.time(); take(s, 1); ok("one that says nothing more is dropped", time.time() - t < 7, f"{time.time() - t:.1f} s")

step("the HTTP API")
for path in ("/api/status", "/api/tables", "/api/count?table=shop.items", "/api/rows?table=shop.items"):
    ok(f"{path} without a login", web(path)[0] == 401)
ok("health and the page need none", web("/api/health")[0] == 200 and web("/")[0] == 200)
a, b = web("/api/login", body={"user": "root", "password": "x"}), web("/api/login", body={"user": "nobody", "password": "x"})
ok("a wrong password and an unknown user: the same answer", a[:2] == b[:2] and a[0] == 401, a[1]["detail"])
root, app, reader = login("root", "root-pw"), login("app", "app-pw"), login("reader", "reader-pw", node=1)
ok("three logins", all(isinstance(t, str) for t in (root, app, reader)))
ok("both nodes take a login given by one", web("/api/status", root)[0] == 200 and web("/api/status", root, node=1)[0] == 200)
for t in ("wages", "items", "nothing"):
    ok(f"an account without grants reads shop.{t}", (web(f"/api/rows?table=shop.{t}", app)[0], web(f"/api/count?table=shop.{t}", app)[0]) == (403, 403), "403")
ok("nor the password hashes", web("/api/rows?table=nadb_system.users", reader)[0] == 403)
ok("its list of tables is empty", web("/api/tables", app)[1]["tables"] == [])
ok("one with SELECT on a table sees that one", [t["name"] for t in web("/api/tables", reader)[1]["tables"]] == ["shop.items"] and len(web("/api/rows?table=shop.items", reader)[1]["rows"]) == 2 and web("/api/count?table=shop.items", reader)[1]["rows"] == 2 and web("/api/rows?table=shop.wages", reader)[0] == 403)
for odd in ("shop.items%20", "SHOP.wages", "shop.items%0aSTATUS", "%60shop%60.wages"): ok(f"nor by an odd name ({odd})", web(f"/api/rows?table={odd}", reader)[0] in (400, 403))
row = web("/api/rows?table=nadb_system.users", root)[1]; col = [c["name"] for c in row["columns"]]
me = dict(zip(col, next(r for r in row["rows"] if r[0] == "root"))); made = sql("SELECT created FROM nadb_system.users WHERE user = 'root'", password="root-pw")[1]
now = int(time.time())
ok("(a token made here with the key is taken: the next ones are real tries)", web("/api/status", token(A, "root", me["auth_string"], made, now + 60))[0] == 200)
ok("an expired token", web("/api/status", token(A, "root", me["auth_string"], made, now - 1))[1]["error"] == "expired")
ok("another cluster's token", web("/api/status", token(B, "root", me["auth_string"], made, now + 60))[0] == 401)
ok("a changed user name", web("/api/status", app.replace(b"app".hex(), b"root".hex()))[0] == 401)
ok("a later expiry", web("/api/status", re.sub(r"^nadb1\.\d+", f"nadb1.{now + 10**6}", app))[0] == 401)
ok("a cut mac", web("/api/status", app[:-2])[0] == 401 and web("/api/status", app[:app.rindex(".") + 1])[0] == 401)
h = web("/api/status", root, headers={"Origin": "http://evil.example"})[2]; ok("a page from elsewhere may not read answers", h["Access-Control-Allow-Origin"] is None)
h = web("/api/status", root, headers={"Origin": f"http://127.0.0.1:{HTTP[1]}"})[2]; ok("another node's page may", h["Access-Control-Allow-Origin"] == f"http://127.0.0.1:{HTTP[1]}")
s = conn(HTTP[0]); 
try: s.sendall(b"GET / HTTP/1.1\r\nX: " + b"x" * (8 << 20))
except ConnectionError: pass
ok("8 MiB of headers", take(s, 100) == b"")
sql("ALTER USER app IDENTIFIED BY 'other-pw'; DROP USER reader", password="root-pw"); time.sleep(1.3)
ok("a token from before a password change", [web("/api/status", app, node=n)[1]["error"] for n in (0, 1)] == ["ended"] * 2)
ok("a token of a dropped account", web("/api/status", reader)[1]["error"] == "ended")
sql("CREATE USER reader IDENTIFIED BY 'reader-pw'; GRANT SELECT ON shop.items TO reader", password="root-pw"); time.sleep(1.3)
ok("also when it is made again with the same password", web("/api/status", reader)[1]["error"] == "ended")
times = {"root": [], "nobody": []}
for i in range(4):
    for u in times:
        t = time.perf_counter(); login(u, "x", node=1); times[u].append((time.perf_counter() - t) * 1000)
print("   (time for a wrong password, for an unknown user:", *(f"{statistics.median(v):.1f} ms" for v in times.values()), end=")\n")
seen = [login("root", "guess") for _ in range(12)]
ok("guessing stops", (429, "too_often") in seen and login("root", "root-pw") == (429, "too_often"), f"after {seen.index((429, 'too_often')) if (429, 'too_often') in seen else '-'} more; also with the right password, for a minute")

step("a change of keys without a stop, and the Peacekeeper killed, under load")
load = subprocess.Popen([BIN, "bench", "--n", "2000000", "--conc", "2"], env=env | {"NADB_KEY_FILE": A}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
for what, keys, tkey in (("both, the old one used", [A, B], A), ("both, the new one used", [B, A], B), ("the new one only", [B], B)):
    if keys == [B]: load.kill(); load.wait()
    for i in (2, 1, 0):
        kill(i); start(i, keys); up(keys[0] if keys != [B] else B, 3)
        good = '"ok":true' in tool("put", "r", what, key=tkey)[1] and web("/api/status", root, node=1)[0] == (200 if len(keys) == 2 or i == 2 else 401)
        ok(f"node {i} with {what}: writes and logins go on", good)
ok("then the old key opens nothing", shake(CLIENT[0], "client", A, 9)[0] is None and web("/api/status", root)[0] == 401)
r = subprocess.Popen([BIN, "bench", "--n", "40000", "--conc", "8", "--verify"], env=env | {"NADB_KEY_FILE": B}, stdout=subprocess.PIPE, text=True)
time.sleep(1); lead, term = state(B); kill(lead); time.sleep(2); start(lead, [B]); out = r.communicate(timeout=120)[0]
ok("the Peacekeeper killed under load: nothing lost", " 0 missing" in out, " ".join(l.strip() for l in out.splitlines()[1:]))
up(B); ok("a node that comes back is taken in", tool("status", key=B)[1].count("DOWN") == 0)

secrets = [open(f).read().strip() for f in (A, B)] + [root, "root-pw"]
ok("no key, token or password in a log", not any(x in open(f"{DIR}/{i}.log").read() for i in range(3) for x in secrets))
print("\nall held" if not fails else f"\n{len(fails)} FAILED: " + "; ".join(fails))
sys.exit(1 if fails else 0)
