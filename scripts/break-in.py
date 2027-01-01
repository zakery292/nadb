#!/usr/bin/env python3
"""Tries to get into a scratch cluster without the right to (doc 06, section 6).

  scripts/break-in.py            about two minutes; exits 1 if anything got in

Starts its own three nodes on 127.0.0.1 with a cluster key: wrong, replayed
and reflected handshakes (without TLS, to see what is said), then with TLS:
somebody on the path, hundreds of half-open connections on every port under load, forged and
outdated tokens, accounts without grants, statements sent to the console's
POST /api/access by all who may not, a change of keys without a stop, a
killed Peacekeeper. Needs the mysql client and openssl.
NADB_BIN: the binary; DRILL_PORT: first of the ports it uses (default 18150);
DRILL_DIR: where (default: a new directory, removed at the end); DRILL_OTHER:
another address of this machine, to be somebody who is not local (default: one
of a container bridge, else any; for a few seconds a node listens there).
"""
import atexit, hashlib, hmac, http.client, json, os, re, select, shutil, socket, ssl, statistics, struct, subprocess, sys, tempfile, threading, time, urllib.request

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

TLS = "off"  # until the step that turns it on
def start(i, keys, more=[], at="127.0.0.1"):
    a = [BIN, "serve", "--new-cluster", "--id", str(i), "--dir", f"{DIR}/{i}"]
    for k in keys: a += ["--key-file", k]
    a += [*more, "--tls", TLS] if TLS != "on" else more
    if i < 2: a += ["--mysql", f"{at}:{MYSQL[i]}", "--http", f"{at}:{HTTP[i]}", "--ui", HERE + "/../ui"]
    procs[i] = subprocess.Popen(a, env=env, stderr=open(f"{DIR}/{i}.log", "a"))
    ports = [PEER[i], CLIENT[i], *([MYSQL[i], HTTP[i]] if i < 2 else [])]
    if subprocess.run([HERE + "/running.sh", str(i), str(procs[i].pid), f"{DIR}/{i}.log", *map(str, ports)]).returncode: sys.exit(1)

def kill(i):
    procs[i].kill(); procs[i].wait()

def finish():
    for p in procs.values():
        p.kill(); p.wait()
    if not os.environ.get("DRILL_DIR"): shutil.rmtree(DIR, ignore_errors=True)
atexit.register(finish)

def tool(*a, key=None, timeout=60, e={}):
    r = subprocess.run([BIN, *a], env=env | {"NADB_TLS": "off" if TLS == "off" else "on"} | ({"NADB_KEY_FILE": key} if key else {}) | e, capture_output=True, text=True, timeout=timeout)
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

def sql(text, user="root", password="", node=0, db=None, tls=("--ssl-mode=DISABLED",), host="127.0.0.1"):
    r = subprocess.run(["mysql", "--no-defaults", *tls, f"-h{host}", f"-P{MYSQL[node]}", f"-u{user}", "-N", "-B", *([db] if db else [])], input=text, env=os.environ | {"MYSQL_PWD": password}, capture_output=True, text=True)
    return r.returncode == 0, (r.stdout + r.stderr).strip()


# ---------- the handshake and the token, written a second time ----------

def subkey(file, what):
    prk = hmac.digest(b"nadb cluster key 1", bytes.fromhex(open(file).read().strip()), "sha256")
    return hmac.digest(prk, what + b"\x01", "sha256")

# The last byte is the version: 1, and one more for each order of texts.
ORDER = int(re.search(r"const VERSION: \w+ = (\d+)", open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../crates/nadb-sql/src/collate.rs")).read())[1])
MAGIC, ROLE = b"\xdbnad" + bytes([1 + ORDER]), {"peer": 1, "client": 2}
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

def token(file, user, password_hash, created, id, expires, host="%"):
    k, h = subkey(file, b"token"), lambda s: s.encode().hex()
    stamp = hmac.digest(k, f"account.{h(user)}.{h(host)}.{h(password_hash)}.{h(created)}.{h(id)}".encode(), "sha256").hex()
    t = f"nadb1.{expires}.{h(user)}.{h(host)}.{stamp}"
    return t + "." + hmac.digest(k, t.encode(), "sha256").hex()

def cert(node): return f"{DIR}/{node}/tls-cert.pem"
class Stay(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a): return None
def web(path, tok=None, node=0, body=None, headers={}, plain=False, host="127.0.0.1"):
    """(status, JSON, headers); over HTTPS, trusting that node's certificate only, once TLS is on"""
    s = TLS != "off" and not plain
    h = ({"Content-Type": "application/json"} if body is not None else {}) | ({"Authorization": "Bearer " + tok} if tok else {}) | headers
    q = urllib.request.Request(f"http{'s' if s else ''}://{host}:{HTTP[node]}{path}", data=None if body is None else json.dumps(body).encode(), headers=h)
    o = urllib.request.build_opener(Stay, *([urllib.request.HTTPSHandler(context=ssl.create_default_context(cafile=cert(node)))] if s else []))
    try: r = o.open(q, timeout=15)
    except urllib.error.HTTPError as e: r = e
    t = r.read().decode()
    return r.status, (json.loads(t) if t.startswith("{") else t), r.headers

RECOVERY = {}  # unused recovery codes of an account that has an authenticator
def login(user, password, node=0):
    """As the console does: the code is asked for when the password was right."""
    s, j, _ = web("/api/login", node=node, body={"user": user, "password": password})
    if (s, j.get("error")) == (401, "code") and RECOVERY.get(user):
        s, j, _ = web("/api/login", node=node, body={"user": user, "password": password, "code": RECOVERY[user].pop()})
    return j.get("token") if s == 200 else (s, j.get("error"))

def totp(secret, step):
    h = hmac.digest(__import__("base64").b32decode(secret), struct.pack(">Q", step), "sha1"); i = h[19] & 15
    return f"{(struct.unpack('>I', h[i:i + 4])[0] & 0x7fffffff) % 1000000:06}"

class Person:
    """Somebody at the console, logged in, with an authenticator: every change
    is reviewed and then approved with a code. A code counts once and there is
    one in 30 s, so a new authenticator comes before the codes run out, set up
    as on the page: that takes a code too and ends the login."""
    def __init__(self, user, password, node=0):
        self.user, self.password, self.node, self.secret = user, password, node, None
        self.token = login(user, password, node)
        if isinstance(self.token, str): self.set_up()
    def set_up(self):
        if time.time() % 30 > 24: time.sleep(30.1 - time.time() % 30)  # (all of it in one step)
        s, j, _ = web("/api/factor", self.token, self.node, {"password": self.password})
        assert s == 200, (self.user, s, j)
        step = int(time.time()) // 30; end = {"ticket": j["ticket"], "code": totp(j["secret"], step - 1)}
        if self.secret is None: s, r, _ = web("/api/factor", self.token, self.node, end)
        else: s, r, _ = self.approve("/api/factor", json.dumps(end))
        assert s == 200, (self.user, s, r)
        self.secret, self.used, RECOVERY[self.user] = j["secret"], step - 1, r["recovery"]
        self.token = login(self.user, self.password, self.node)
        assert isinstance(self.token, str), (self.user, self.token)
    def code(self):
        self.used = max(self.used + 1, int(time.time()) // 30 - 1)
        while self.used > int(time.time()) // 30 + 1: time.sleep(0.5)
        return totp(self.secret, self.used)
    def review(self, path, action, node=None):
        """(None, what approves it) or (the refusal, None)"""
        node = self.node if node is None else node
        r = web(path, self.token, node, {"action": action})
        if r[0] == 200 and path != "/api/factor" and self.used >= int(time.time()) // 30:  # (the next code is for the new authenticator)
            self.set_up(); r = web(path, self.token, node, {"action": action})
        if r[0] != 200: return r, None
        body = {"action": action, "ticket": r[1]["ticket"], "code": self.code()}
        return None, lambda: web(path, self.token, node, body)
    def approve(self, path, action, node=None):
        refused, go = self.review(path, action, node)
        return refused or go()
    def again(self):
        """Logged in anew, with a code left."""
        self.token = login(self.user, self.password, self.node)
        if isinstance(self.token, str) and self.used >= int(time.time()) // 30: self.set_up()
        return self


step("without a key")
def other_address():
    a = [l.split() for l in subprocess.run(["ip", "-4", "-o", "addr"], capture_output=True, text=True).stdout.splitlines()]
    a = sorted((not re.match(r"docker|br-|cni|virbr", w[1]), w[3].split("/")[0]) for w in a if not w[3].startswith("127."))
    return os.environ.get("DRILL_OTHER") or (a[0][1] if a else None)
OTHER = other_address()
def refused(what, words, *a, e=env):
    # (A new cluster, or an empty directory would be the reason, not `what`.)
    r = subprocess.run([BIN, "serve", "--new-cluster", "--id", "0", "--dir", f"{DIR}/none", *a], env=e, capture_output=True, text=True, timeout=10)
    ok(what, r.returncode == 1 and words in r.stderr, r.stderr.strip()[-110:])
refused("a node on the network does not start", "--insecure-lan", e=env | {"NADB_CLUSTER": f"0=D@192.0.2.1:{P}:{P + 100}"})
refused("nor a console or a MySQL port there", "takes a cluster key", "--http", f"0.0.0.0:{HTTP[0]}")
A, B = key_file("a"), key_file("b")
os.chmod(A, 0o644); refused("a key others can read is not taken", "chmod 600", "--key-file", A); os.chmod(A, 0o600)

step("a cluster with a key, without TLS for now, and no accounts yet")
for i in range(3): start(i, [A])
lead, term = up(A)
s, j, _ = web("/api/status"); ok("the console works from this machine and says the cluster is open", s == 200 and j["open"] == "no_accounts")
s, _, _ = web("/api/status", headers={"Host": "evil.example"}); ok("but not under another name (DNS rebinding)", s == 403)
def from_outside(what, more, want):
    """Node 1 at OTHER, asked from there: a caller who is not local, as far as it can tell."""
    kill(1); start(1, [A], more, at=OTHER); up(A)
    for name, tls in (("", "--ssl-mode=DISABLED"), (" with TLS", "--ssl-mode=REQUIRED")):
        if TLS == "off" and name: continue
        good, out = sql("CREATE USER thief IDENTIFIED BY 'x'" if not want else "SELECT 1", node=1, host=OTHER, tls=(tls,)); ok(f"{what}: MySQL{name}", good == want and (want or "there are no accounts yet" in out), out[:90])
    s, j, _ = web("/api/tables", node=1, host=OTHER, plain=True); ok(f"{what}: the API", (s == 200) == want, s)
if OTHER:
    TLS = "on"
    for i in range(3): kill(i)
    for i in range(3): start(i, [A])
    up(A)
    from_outside("before the first account, somebody not on this machine", [], False)
    ok("meanwhile this machine gets in", sql("SELECT 1")[0])
    from_outside("with --insecure-lan", ["--insecure-lan"], True)
    TLS = "off"
    for i in range(3): kill(i)
    for i in range(3): start(i, [A])
    lead, term = up(A)
else: print("   (this machine has no other address: not tried from outside)")
good, out = sql("CREATE DATABASE shop; CREATE TABLE shop.items (id INT PRIMARY KEY, n VARCHAR(20)); INSERT INTO shop.items VALUES (1,'a'),(2,'b'); CREATE TABLE shop.wages (id INT PRIMARY KEY, n INT); INSERT INTO shop.wages VALUES (1, 5000);")
ok("tables", good, out)
sql("CREATE USER root IDENTIFIED BY 'root-pw'")
good, out = sql("CREATE USER app IDENTIFIED BY 'app-pw'; CREATE USER reader IDENTIFIED BY 'reader-pw'; GRANT SELECT ON shop.items TO reader", password="root-pw")
ok("accounts", good, out)
if OTHER:
    kill(1); start(1, [A], at=OTHER); up(A)
    ok("with an account it opens to others", sql("SELECT 1", password="root-pw", node=1, host=OTHER)[0] and not sql("SELECT 1", password="x", node=1, host=OTHER)[0])
    kill(1); start(1, [A]); lead, term = up(A)

step("the nodes' own ports")
for name, port in (("client", CLIENT[lead]), ("peer", PEER[lead])):
    s = conn(port); s.sendall(b"STATUS\n" if name == "client" else struct.pack("<II", 4, 1 - lead)); r = take(s, 500)
    ok(f"{name} port, no key", r == b"" or b'"error":"key"' in r, r[:60].decode(errors="replace"))
    good, said = shake(port, name, A, 1 - lead); ok(f"{name} port, the right key gets in", good is not None)
    s = conn(port); s.sendall(b"\xdbnad\x01" + hello(name, 1 - lead, os.urandom(32))[5:]); r = take(s, 500)
    ok(f"{name} port, an older version hears which one this is and no more", r == MAGIC + bytes(36), r[:60].hex())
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

step("a node that says that another one has lost its files")
for line in ("REBUILD 2 5", "rebuild  2 5"):
    s, _ = shake(CLIENT[lead], "client", A, 1 - lead); s.sendall(line.encode() + b"\n"); r = take(s, 500)
    ok(f"{line!r} from node {1 - lead}", b"for the node itself" in r, r[:80].decode(errors="replace"))
kill(1 - lead); shutil.rmtree(f"{DIR}/{1 - lead}"); start(1 - lead, [A]); up(A)
said = open(f"{DIR}/{1 - lead}.log").read()
ok("one that has lost its own gets a copy, also if told that the cluster is new", "getting a copy from the others" in said and "has all data up to entry" in said, said.splitlines()[-1][-120:])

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

step("TLS: all nodes start again with it")
for i in range(3): kill(i)
TLS = "on"
for i in range(3): start(i, [A])
up(A); lead, term = state(A)
def tls_conn(port, first=b""):
    c = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT); c.check_hostname = False; c.verify_mode = ssl.CERT_NONE
    s = conn(port); s.sendall(first); return c.wrap_socket(s)
for name, port in (("client", CLIENT[lead]), ("peer", PEER[lead])):
    s = conn(port); s.sendall(hello(name, 1 - lead, os.urandom(32))); r = take(s, 500); ok(f"{name} port, a handshake without TLS", b"only TLS" in r)
    s = conn(port); s.sendall(b"STATUS\n"); r = take(s, 500); ok(f"{name} port, no key and no TLS", r == b"" or b'"error":"key"' in r)
    s = tls_conn(port); s.sendall(b"STATUS\n" if name == "client" else struct.pack("<II", 4, 1 - lead)); r = take(s, 500); ok(f"{name} port, TLS and no key", r == b"" or b'"error":"key"' in r)
    s, n = tls_conn(port), os.urandom(32); s.sendall(hello(name, 1 - lead, n)); c = take(s, 41)
    s.sendall(mac(subkey(A, b"link"), b"c", name, 1 - lead, lead, n, c[9:])); ok(f"{name} port, the right key but not tied to this TLS session", take(s, 33) == bytes(33))
code, out = tool("status", key=A, e={"NADB_TLS": "off"}); ok("a command with TLS off says why", "only TLS" in out)

step("TLS: somebody on the path")
subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-keyout", f"{DIR}/his.key", "-out", f"{DIR}/his.pem", "-subj", "/CN=nadb node 0", "-days", "2"], check=True, capture_output=True)
MID = P + 90
def between(port, tls, n=1):
    """Takes n callers at MID, passes everything on to `port`; `tls`: with a session to each end. Returns what it saw."""
    l = socket.socket(); l.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); l.bind(("127.0.0.1", MID)); l.listen(); l.settimeout(10); saw = bytearray()
    def pump(a, b):  # (one thread for both ways: a TLS session is not for two)
        other = {a: b, b: a}
        try:
            for x in other: x.settimeout(10)
            while True:
                for x in [x for x in other if tls and x.pending()] or select.select([a, b], [], [], 10)[0]:
                    got = x.recv(65536)
                    if not got: return
                    saw.extend(got); other[x].sendall(got)
        except OSError: pass
        finally: a.close(); b.close()
    def run():
        for _ in range(n):
            try:
                a = l.accept()[0]
                if tls:
                    c = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); c.load_cert_chain(f"{DIR}/his.pem", f"{DIR}/his.key")
                    a = c.wrap_socket(a, server_side=True)
                b = tls_conn(port) if tls else conn(port)
                threading.Thread(target=pump, args=(a, b), daemon=True).start()
            except OSError: break
        l.close()
    threading.Thread(target=run, daemon=True).start(); return saw
via = {"NADB_CLUSTER": f"{lead}=D@127.0.0.1:{PEER[lead]}:{MID}"}
saw = between(CLIENT[lead], False, 2); code, out = tool("put", "k", "SEEN-ON-THE-WAY", key=A, e=via); time.sleep(0.3)
ok("who listens sees nothing", '"ok":true' in out and len(saw) > 1000 and b"SEEN" not in saw and b"STATUS" not in saw and b"put" not in saw.lower(), f"{len(saw)} bytes")
time.sleep(10.5)  # (a line of the log every 10 s)
saw = between(CLIENT[lead], True); code, out = tool("sql", "SELECT 1", key=A, e=via); time.sleep(0.3)
ok("who has a TLS session with each end is found out by the caller", code == 1 and "does not accept this cluster key" in out, out.strip()[-120:])
ok("and got no further than the proof", len(saw) == 43 + 41 + 32 + 33, f"{len(saw)} bytes")
ok("and by the node", "client port: wrong cluster key" in open(f"{DIR}/{lead}.log").read())

step("TLS on the MySQL port and the console")
strict = lambda ca: ("--ssl-mode=VERIFY_IDENTITY", f"--ssl-ca={ca}")
cipher = "SELECT 1"
ok("a client that checks the certificate", sql(cipher, password="root-pw", tls=strict(cert(0)))[0])
good, out = sql(cipher, password="root-pw", tls=strict(cert(1))); ok("refuses another node's", not good and "certificate verify failed" in out)
said = [sql("SHOW STATUS LIKE 'Ssl_cipher'; SELECT @@have_ssl", password="root-pw", tls=(m,))[1].split() for m in ("--ssl-mode=REQUIRED", "--ssl-mode=DISABLED")]
ok("a client can ask whether it is encrypted", said[0][1:] == ["TLS_AES_256_GCM_SHA384", "YES"] and said[1] == ["Ssl_cipher", "YES"], said[0][1])
def packet(seq, b): return struct.pack("<I", len(b))[:3] + bytes([seq]) + b
ask = packet(1, struct.pack("<IIB23x", 0x0800 | 0x0200 | 0x8000, 1 << 24, 45))
def upgrade(after):
    """Asks for TLS and sends `after(hello)` with it in one piece; the TLS session or None."""
    c = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT); c.check_hostname = False; c.verify_mode = ssl.CERT_NONE
    i, o = ssl.MemoryBIO(), ssl.MemoryBIO(); t = c.wrap_bio(i, o); s = conn(MYSQL[0]); s.recv(4096)
    try: t.do_handshake()
    except ssl.SSLWantReadError: pass
    s.sendall(ask + after(o.read()))
    while True:
        try: t.do_handshake(); s.sendall(o.read()); return t.version()
        except ssl.SSLWantReadError:
            s.sendall(o.read()); x = s.recv(65536)
            if not x: return None
            i.write(x)
        except (ssl.SSLError, OSError): return None
ok("TLS that starts in the same piece as the wish for it", upgrade(lambda h: h) == "TLSv1.3")
ok("a packet slipped in before TLS ends the connection", upgrade(lambda h: packet(2, b"\0" * 40) + h) is None)
kill(1); TLS = "require"; start(1, [A]); up(A)
good, out = sql("SELECT 1", password="root-pw", node=1); ok("--tls require: a MySQL client without", not good and "3159" in out, out)
ok("one with", sql("SELECT 1", password="root-pw", node=1, tls=("--ssl-mode=REQUIRED",))[0])
s, j, _ = web("/api/status", node=1, plain=True); ok("the API over HTTP", s == 403 and j["error"] == "tls")
ok("health is answered", web("/api/health", node=1, plain=True)[0] == 200)
s, _, h = web("/", node=1, plain=True); ok("the page sends to HTTPS", s == 307 and h["Location"] == f"https://127.0.0.1:{HTTP[1]}/")
for c in (["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-subj", "/CN=an authority", "-days", "2"],
          ["req", "-newkey", "rsa:2048", "-nodes", "-keyout", "own.key", "-out", "own.csr", "-subj", "/CN=db", "-addext", "subjectAltName=IP:127.0.0.1"],
          ["x509", "-req", "-in", "own.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-out", "own.pem", "-days", "2", "-copy_extensions", "copy"]):
    subprocess.run(["openssl", *c], cwd=DIR, check=True, capture_output=True)
kill(1); start(1, [A], ["--tls-cert", f"{DIR}/own.pem", "--tls-key", f"{DIR}/own.key"]); up(A)
ok("a certificate from an authority", sql("SELECT 1", password="root-pw", node=1, tls=strict(f"{DIR}/ca.pem"))[0])
# (On ports of its own: node 0 runs, and its ports in use would be the reason.)
alone = env | {"NADB_CLUSTER": f"0=D@127.0.0.1:{P + 60}:{P + 61}"}
refused("one with another's key", "KeyMismatch", "--key-file", A, "--tls-cert", f"{DIR}/own.pem", "--tls-key", f"{DIR}/ca.key", e=alone)
os.chmod(f"{DIR}/own.key", 0o644); refused("a key others can read", "chmod 600", "--key-file", A, "--tls-cert", f"{DIR}/own.pem", "--tls-key", f"{DIR}/own.key", e=alone)
kill(1); TLS = "on"; start(1, [A]); up(A)

step("600 half-open connections on each of the four ports of the Peacekeeper, for 12 s, under load")
lead, term = state(A)
load = subprocess.Popen([BIN, "bench", "--n", "1000000", "--conc", "4"], env=env | {"NADB_KEY_FILE": A}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
held, until = [], time.time() + 12
def flood(port, first):
    while time.time() < until:
        for _ in range(100):
            try:
                s = conn(port); s.sendall(first); held.append(s)
            except OSError: pass
        while len(held) > 2400: held.pop(0).close()
        time.sleep(0.2)
ts = [threading.Thread(target=flood, args=a) for a in ((MYSQL[lead], b""), (PEER[lead], b"\x16\x03\x01\x02"), (CLIENT[lead], b""), (HTTP[lead], b"GET /api/status HT"))]
[t.start() for t in ts]
def fds(): return len(os.listdir(f"/proc/{procs[lead].pid}/fd")), int(re.search(r"Threads:\s+(\d+)", open(f"/proc/{procs[lead].pid}/status").read())[1]), int(re.search(r"VmRSS:\s+(\d+)", open(f"/proc/{procs[lead].pid}/status").read())[1]) >> 10
lat, bad, most = [], 0, (0, 0, 0)
while time.time() < until:
    t = time.time(); r = tool("put", "k", "v", key=A)[1]; lat.append((time.time() - t) * 1000); bad += '"ok":true' not in r
    if not sql("SELECT COUNT(*) FROM shop.items", password="root-pw", node=lead)[0]: bad += 1
    most = tuple(map(max, most, fds())); time.sleep(0.05)
[t.join() for t in ts]; load.kill(); load.wait()
ok("honest commands and MySQL logins got through", bad <= len(lat) // 20 and len(lat) > 10, f"{len(lat)} rounds, {bad} failed; a put with its handshakes: median {statistics.median(lat):.0f} ms, worst {max(lat):.0f} ms")
ok("the node held a bounded number", most[0] < 2200, f"at most {most[0]} files, {most[1]} threads, {most[2]} MiB")
ok("the same Peacekeeper and term", state(A) == (lead, term), f"{(lead, term)}")
for s in held: s.close()
s = conn(CLIENT[lead]); s.sendall(b"\x16\x03\x01"); t = time.time(); take(s, 1); ok("one that says nothing more is dropped", time.time() - t < 7, f"{time.time() - t:.1f} s")

step("the 1,000 places of the MySQL port")
def silent(port): return conn(port)
def half_tls(port): s = conn(port); s.sendall(ask + b"\x16\x03\x01\x02"); return s
def half_login(port):  # an answer for another way to log in: asked for the right one, he says nothing
    s = conn(port); s.sendall(packet(1, struct.pack("<IIB23x", 0x0200 | 0x8000 | 0x80000, 1 << 24, 45) + b"root\0" + b"\x20" + bytes(32) + b"caching_sha2_password\0")); return s
for what, how in (("say nothing", silent), ("stop in the middle of TLS", half_tls), ("stop in the middle of the login", half_login)):
    held, n, bad, done = [], 0, 0, threading.Event()
    def more():
        while not done.is_set():
            while len(held) > 1500: held.pop(0).close()
            try: held.append(how(MYSQL[lead]))
            except OSError: pass
            time.sleep(0.002)
    ts = [threading.Thread(target=more) for _ in range(4)]; [t.start() for t in ts]; began = time.time()
    while len(held) <= 1100 and time.time() - began < 60: time.sleep(0.1)
    # (Failures are what counts: a busy machine gets the time it needs for six.)
    began = time.time()
    while time.time() - began < 7 or n < 6 and time.time() - began < 90: n += 1; bad += not sql("SELECT 1", password="root-pw", node=lead)[0]
    done.set(); [t.join() for t in ts]
    ok(f"1,100 and more connections that {what}: others log in", len(held) > 1100 and bad <= n // 20, f"{len(held)} open, {n} logins, {bad} failed")
    for s in held: s.close()
s = conn(MYSQL[lead]); s.recv(500); t = time.time(); gone = False
while not gone and time.time() - t < 30:
    try: s.sendall(b"\1"); time.sleep(0.5); s.setblocking(False); gone = s.recv(1) == b""
    except BlockingIOError: s.setblocking(True)
    except OSError: gone = True
ok("one that sends a byte now and then is dropped", time.time() - t < 12, f"{time.time() - t:.1f} s")

step("accounts of one name")
sql("CREATE USER bob@'%' IDENTIFIED BY 'broad-pw'; CREATE USER bob@'127.0.0.1' IDENTIFIED BY 'narrow-pw'; CREATE USER bob@'127.0.5.%' IDENTIFIED BY 'five-pw'; CREATE USER bob@'127.0.0.0/255.255.0.0' IDENTIFIED BY 'mask-pw';"
    "CREATE USER bob@'127.0.6.0/24' IDENTIFIED BY 'net-pw'; CREATE USER bob@'192.0.2.%' IDENTIFIED BY 'far-pw'; CREATE USER bob@'app.example.org' IDENTIFIED BY 'name-pw'; CREATE USER lost@'app.example.org' IDENTIFIED BY 'lost-pw';"
    "GRANT SELECT ON shop.* TO bob@'%'; GRANT SELECT ON shop.items TO bob@'127.0.0.1'; GRANT SELECT ON *.* TO bob@'192.0.2.%', bob@'app.example.org', lost@'app.example.org'", password="root-pw")
def at(frm, password, user="bob"):
    r = subprocess.run(["mysql", "--no-defaults", "--ssl-mode=REQUIRED", f"--bind-address={frm}", "-h127.0.0.1", f"-P{MYSQL[0]}", f"-u{user}", "-N", "-B", "-e", "SELECT CURRENT_USER()"], env=os.environ | {"MYSQL_PWD": password}, capture_output=True, text=True)
    return r.stdout.strip() if r.returncode == 0 else re.sub(r".*(ERROR \d+).*", r"\1", r.stderr.strip().splitlines()[-1])
def web_at(frm, path, tok=None, body=None):
    c = http.client.HTTPSConnection("127.0.0.1", HTTP[0], timeout=15, source_address=(frm, 0), context=ssl.create_default_context(cafile=cert(0)))
    c.request("GET" if body is None else "POST", path, None if body is None else json.dumps(body), ({"Authorization": "Bearer " + tok} if tok else {}) | ({"Content-Type": "application/json"} if body is not None else {}))
    r = c.getresponse(); return r.status, json.loads(r.read())
bobs = {"127.0.0.1": ("narrow-pw", "bob@127.0.0.1"), "127.0.5.9": ("mask-pw", "bob@127.0.0.0/255.255.0.0"), "127.0.6.9": ("net-pw", "bob@127.0.6.0/24"), "127.0.7.9": ("mask-pw", "bob@127.0.0.0/255.255.0.0"), "127.9.9.9": ("broad-pw", "bob@%")}
for frm, (pw, who) in bobs.items():  # (a mask goes before a pattern)
    seen = [(p, at(frm, p)) for p in ("broad-pw", "narrow-pw", "five-pw", "mask-pw", "net-pw", "far-pw", "name-pw")]
    ok(f"from {frm} only the password of {who} is taken", all(s == (who if p == pw else "ERROR 1045") for p, s in seen), "; ".join(f"{p}: {s}" for p, s in seen if s != "ERROR 1045"))
ok("an account that no address can fit lets nobody in", all(at(f, "lost-pw", "lost") == "ERROR 1045" for f in ("127.0.0.1", "127.0.5.9")))
sql("DROP USER bob@'127.0.0.0/255.255.0.0'", password="root-pw")
ok("... and with that gone, the pattern", at("127.0.5.9", "five-pw") == "bob@127.0.5.%" and at("127.0.7.9", "broad-pw") == "bob@%" and at("127.0.7.9", "mask-pw") == "ERROR 1045")
_, j = web_at("127.0.0.1", "/api/login", body={"user": "bob", "password": "narrow-pw"}); narrow = j.get("token")
_, j = web_at("127.9.9.9", "/api/login", body={"user": "bob", "password": "broad-pw"}); broad = j.get("token")
ok("the same for the API", narrow and broad and web_at("127.0.0.1", "/api/login", body={"user": "bob", "password": "broad-pw"})[0] == 401 and web_at("127.9.9.9", "/api/login", body={"user": "bob", "password": "narrow-pw"})[0] == 401
   and web_at("127.0.0.1", "/api/login", body={"user": "lost", "password": "lost-pw"})[0] == 401)
rows = lambda frm, t, tok: web_at(frm, f"/api/rows?table=shop.{t}", tok)[0]
ok("each token has the rights of its own account", [rows("127.0.0.1", "items", narrow), rows("127.0.0.1", "wages", narrow), rows("127.9.9.9", "wages", broad)] == [200, 403, 200])
s, j = web_at("127.9.9.9", "/api/status", narrow); ok("a token goes nowhere that its account may not", (s, j["error"]) == (401, "elsewhere"), j.get("detail", ""))

# Opened with the broad account, where a narrower one is the one.
class Open:
    def __init__(s, frm, password, user="bob", node=0):
        s.p = subprocess.Popen(["mysql", "--no-defaults", "--ssl-mode=REQUIRED", f"--bind-address={frm}", "-h127.0.0.1", f"-P{MYSQL[node]}", f"-u{user}", "-N", "-B", "--unbuffered", "--force", "shop"], env=os.environ | {"MYSQL_PWD": password}, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    def ask(s, text):
        s.p.stdin.write(text + ";\n\\! echo done\n"); s.p.stdin.flush(); out = []
        while (l := s.p.stdout.readline().strip()) not in ("done", ""): out.append(re.sub(r"(ERROR \d+).*", r"\1", l))
        return " ".join(out)
ok("a token from another address has nothing of the broad account", [web_at(f, "/api/status", broad)[1].get("error") for f in ("127.0.0.1", "127.0.6.9")] == ["elsewhere"] * 2 and [rows(f, "wages", broad) for f in ("127.0.0.1", "127.0.6.9", "127.9.9.9")] == [401, 401, 200])
c, t = Open("127.9.9.9", "broad-pw"), broad
ok("(a connection of the broad account reads)", "ERROR" not in c.ask("SELECT COUNT(*) FROM wages"))
c.ask("BEGIN; SELECT COUNT(*) FROM wages")
for host in ("127.9.9.9", "127.9.0.0/16", "127.9.%"):
    sql(f"CREATE USER bob@'{host}' IDENTIFIED BY 'new-pw'", password="root-pw")
    mine = [c.ask(q) for q in ("SELECT COUNT(*) FROM wages", "SELECT COUNT(*) FROM items", "SHOW GRANTS", "SHOW TABLES", "DO (SELECT 1 FROM wages LIMIT 1)", "SET @a = (SELECT 1 FROM wages LIMIT 1)", "SET PASSWORD = 'mine'", "SELECT 1", "SHOW PROCESSLIST", "SET @x = 1", "SELECT GET_LOCK('bob', 0)", "PREPARE p FROM 'SELECT 1'", "KILL QUERY 1")]
    there = web_at("127.9.9.9", "/api/status", t)[1].get("error")
    ok(f"once bob@{host} is made, an open connection and a token of bob@% end", mine == ["ERROR 1045"] * len(mine) and there == "elsewhere", (mine, there))
    sql(f"DROP USER bob@'{host}'", password="root-pw")
    ok("... and go on when it is dropped", "ERROR" not in c.ask("SELECT COUNT(*) FROM wages") and web_at("127.9.9.9", "/api/status", t)[0] == 200)
sql("CREATE ROLE bob@'127.9.9.9'", password="root-pw")
ok("a role of that name lets nobody in either", at("127.9.9.9", "broad-pw") == "ERROR 3118" and c.ask("SELECT COUNT(*) FROM wages") == "ERROR 1045" and web_at("127.9.9.9", "/api/status", t)[0] == 401)
sql("DROP ROLE bob@'127.9.9.9'", password="root-pw"); c.p.stdin.close(); c.p.wait()

step("a change of accounts counts at once")
def fast(node):  # (a token of eve@'%' at the address of eve@'127.0.0.1': 60 times made, looked at, dropped)
    j = web("/api/login", node=node, body={"user": "eve", "password": "eve-pw"})[1]["token"]; bad = []
    for i in range(60):
        for q, want in ((f"CREATE USER eve@'127.0.0.{'1' if i % 2 else '%'}' IDENTIFIED BY 'x'", 401), (f"DROP USER eve@'127.0.0.{'1' if i % 2 else '%'}'", 200)):
            r.stdin.write(q + ";\nSELECT 'done';\n"); r.stdin.flush()
            while (l := r.stdout.readline().strip()) not in ("done", ""): bad.append(l)
            got = web("/api/rows?table=shop.wages", j, node=node)[0]
            if got != want: bad.append((i, q, got))
            other = time.time()
            while web("/api/rows?table=shop.wages", j, node=1 - node)[0] != want and time.time() - other < 3: pass
            late.append(time.time() - other)
    return bad
sql("CREATE USER eve@'%' IDENTIFIED BY 'eve-pw'; GRANT SELECT ON shop.* TO eve@'%'", password="root-pw"); late = []
for node in (0, 1):
    r = subprocess.Popen(["mysql", "--no-defaults", "--ssl-mode=REQUIRED", "-h127.0.0.1", f"-P{MYSQL[node]}", "-uroot", "-N", "-B", "--unbuffered", "--force"], env=os.environ | {"MYSQL_PWD": "root-pw"}, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    bad = fast(node); r.stdin.close(); r.wait()
    ok(f"for a request right after the answer, on node {node}{' (the Peacekeeper)' if state(A)[0] == node else ''}", not bad, bad[:3])
ok("on the other node as soon as it has it", max(late) < 1, f"at most {max(late) * 1000:.0f} ms later, half of them within {sorted(late)[len(late) // 2] * 1000:.0f} ms")
hand = {"INSERT": "INSERT INTO nadb_system.users (user, host, auth_string, created, id) SELECT user, '127.0.0.1', auth_string, created, 'by-hand' FROM nadb_system.users WHERE user = 'eve' AND host = '%'",
        "DELETE": "DELETE FROM nadb_system.users WHERE user = 'eve' AND host = '127.0.0.1'"}
# (By the tool with the cluster key: no client may, whatever its rights.)
ok("no client writes to the tables of accounts", [t for t in hand.values() if "3554" not in sql(t, password="root-pw")[1]] == [])
for node in (0, 1):
    t, got = login("eve", "eve-pw", node=node), []
    for text in hand.values(): tool("sql", text, key=A); time.sleep(0.5); got.append(web("/api/rows?table=shop.wages", t, node=node)[0])
    ok(f"also what is written to the tables by hand, on node {node}", got == [401, 200], got)
sql("DROP USER eve@'%'", password="root-pw")

step("what an open connection is bound to")
# Each kind of statement, also those that the connection answers by itself.
KINDS = ["SELECT COUNT(*) FROM items", "SELECT 1", "SELECT GET_LOCK('mine', 0)", "SELECT IS_USED_LOCK('mine')", "SELECT RELEASE_LOCK('mine')", "SHOW PROCESSLIST", "SHOW GRANTS", "SHOW WARNINGS", "SHOW VARIABLES LIKE 'version'", "SET @x = 1", "SET autocommit = 1",
         "DO SLEEP(0)", "PREPARE p FROM 'SELECT 1'", "EXECUTE q", "DEALLOCATE PREPARE q", "KILL QUERY 1", "BEGIN", "SAVEPOINT s", "INSERT INTO items VALUES (77, 'x')", "SET PASSWORD = 'mine'", "SET ROLE NONE", "ROLLBACK AND CHAIN", "DO (SELECT 1 FROM items LIMIT 1)"]
def refused(c): return [q for q in KINDS if c.ask(q) != "ERROR 1045"]
def lock_free(name): return sql(f"SELECT IS_FREE_LOCK('{name}')", password="root-pw")[1]
for node in (0, 1):
    make = lambda pw, grant: sql(f"CREATE USER dan IDENTIFIED BY '{pw}'; GRANT {grant} ON shop.* TO dan", password="root-pw", node=1 - node)
    make("dan-pw", "SELECT, INSERT")
    c, t = Open("127.0.0.1", "dan-pw", "dan", node), Open("127.0.0.1", "dan-pw", "dan", node)
    tok = web("/api/login", node=node, body={"user": "dan", "password": "dan-pw"})[1]["token"]
    c.ask("SELECT GET_LOCK('dan', 0)"); c.ask("PREPARE q FROM 'SELECT COUNT(*) FROM items'"); t.ask("BEGIN"); t.ask("INSERT INTO items VALUES (100, 'in a transaction')"); held = lock_free("dan")
    sql("ALTER USER dan IDENTIFIED BY 'dan-2'", password="root-pw", node=node)
    ok(f"a new password: the token ends at once, a connection goes on (node {node})", web("/api/status", tok, node=node)[0] == 401 and "ERROR" not in c.ask("SELECT COUNT(*) FROM items") + c.ask("EXECUTE q") + t.ask("SELECT COUNT(*) FROM items"))
    sql("DROP USER dan; CREATE USER dan IDENTIFIED BY 'dan-3'; GRANT ALL ON shop.* TO dan", password="root-pw", node=node)
    left = refused(c)
    ok(f"an account made again under the name is another one: 1045 for all of the old connection's (node {node})", not left, left)
    ok("... which holds its named locks no more", (held, lock_free("dan")) == ("0", "1"), (held, lock_free("dan")))
    left = refused(t); end = t.ask("ROLLBACK")
    ok("... also in a transaction, which it may end", not left and "ERROR" not in end and refused(t) == [] and sql("SELECT COUNT(*) FROM shop.items WHERE id = 100", password="root-pw")[1] == "0", (left, end))
    n = Open("127.0.0.1", "dan-3", "dan", node); ok("... and a new one has the new account's rights", "ERROR" not in n.ask("SELECT COUNT(*) FROM wages"))
    sql("DROP USER dan", password="root-pw", node=node); ok("dropped: the same", refused(n) == [])
    for x in (c, t, n): x.p.stdin.close(); x.p.wait()
    r = Open("127.0.0.1", "root-pw", "root", node); r.ask("BEGIN"); r.ask("INSERT INTO items VALUES (200, 'first')")
    sql("CREATE USER passer IDENTIFIED BY 'x'; INSERT INTO shop.items VALUES (201, 'meanwhile')", password="root-pw", node=node); time.sleep(0.2)
    seen = r.ask("SELECT COUNT(*) FROM items WHERE id IN (200, 201)"); r.ask("ROLLBACK")
    ok(f"a look at the accounts is not in a client's transaction: that sees what is there at its first SELECT (node {node})", seen == "2", seen)
    r.ask("SET max_execution_time = 1"); r.ask("SELECT 1"); sql("DROP USER passer; DELETE FROM shop.items WHERE id = 201", password="root-pw", node=node); time.sleep(0.2)
    seen = r.ask("SET @x = 1"); ok("... nor within the time its SELECTs may take", seen == "", seen); r.p.stdin.close(); r.p.wait()

step("changing accounts from the console")
def change(text, who, password=None, node=0, **more):
    """By a person, who approves it with a code; or with a bare token, which gets as far as it gets."""
    action = json.dumps({"sql": text} | ({} if password is None else {"password": password}))
    s, j, _ = who.approve("/api/access", action, node) if isinstance(who, Person) else web("/api/access", who, node, {"action": action}, **more)
    return s, j.get("error") if isinstance(j, dict) else j, j.get("mysql") if isinstance(j, dict) else None
def all_accounts(): return sql("SELECT * FROM nadb_system.users ORDER BY user, host; SELECT * FROM nadb_system.grants ORDER BY user, host, db, tbl; SELECT * FROM nadb_system.role_grants ORDER BY user; SELECT * FROM nadb_system.account_options ORDER BY user, name", password="root-pw")[1]
all_as_told = all_accounts
def all_accounts():
    """Without which authenticator it is: a new one changes its mark and the second half of the account's id, the first half stays."""
    return re.sub(r"(\tnadb_web\t)~[\w-]{22}(\*.*\t[0-9a-f]{16})[0-9a-f]{16}(?=\n|$)", r"\1\2", all_as_told())
bare = login("root", "root-pw")
ok("nor anything without an authenticator", [change(k, bare)[:2] for k in ("DROP USER app", "SELECT 1", "GRANT ALL ON *.* TO app")] == [(403, "factor_required")] * 3)
root, app, reader = Person("root", "root-pw"), Person("app", "app-pw"), Person("reader", "reader-pw", node=1)
before = all_accounts(); evil = {"Origin": "http://evil.example"}
ok("nothing without a login, or with a bad one", [change("DROP USER app", t)[0] for t in (None, "x", app.token[:-2])] == [401] * 3)
ok("nor with name and password in the header (a browser may send that by itself)", change("DROP USER app", None, headers={"Authorization": "Basic " + __import__("base64").b64encode(b"root:root-pw").decode()})[0] == 401)
ok("nor from a page elsewhere, with a good login", change("DROP USER app", root.token, headers=evil)[:2] == (403, "origin"))
o = http.client.HTTPSConnection("127.0.0.1", HTTP[0], context=ssl.create_default_context(cafile=cert(0))); o.request("OPTIONS", "/api/access", headers=evil | {"Access-Control-Request-Method": "POST", "Access-Control-Request-Headers": "authorization"}); r = o.getresponse()
ok("which its browser is told before", r.headers["Access-Control-Allow-Origin"] is None)
ok("nor as a form or as text (what a page may send without asking)", [change("DROP USER app", root.token, headers={"Content-Type": t})[0] for t in ("application/x-www-form-urlencoded", "text/plain", "multipart/form-data")] == [400] * 3)
ok("nor with the statement in the address", web("/api/access?sql=DROP%20USER%20app", root.token)[0] == 200 and web("/api/access?sql=DROP%20USER%20app", root.token, body={"action": '{"sql": "DROP USER app"}'})[0] == 400)
def method(m): o = http.client.HTTPSConnection("127.0.0.1", HTTP[0], context=ssl.create_default_context(cafile=cert(0))); o.request(m, "/api/access", json.dumps({"action": '{"sql": "DROP USER app"}'}), {"Authorization": "Bearer " + root.token, "Content-Type": "application/json"}); return o.getresponse().status
ok("nor by another method", [method(m) for m in ("PUT", "DELETE", "PATCH")] == [405] * 3)
def big():
    try: return change("DROP USER app" + " " * (1 << 20), root.token)[0]
    except OSError: return "cut"  # (answered, and hung up on, before all of it was sent)
ok("nor with a body of 1 MiB", big() in (400, "cut"))
NO_TEXT = ([], {}, {"sql": 1}, {"sql": ["DROP USER app"]}, {"sql": "DROP USER app", "password": 1}, "DROP USER app")
ok("nor what is no text", [web("/api/access", root.token, body=b)[0] for b in NO_TEXT] == [400] * 6)
ok("nor that with an approval", [root.approve("/api/access", json.dumps(b))[0] for b in NO_TEXT] == [400] * 6)
KIND = ["SELECT 1", "DROP TABLE shop.items", "DROP DATABASE shop", "INSERT INTO nadb_system.users (user) VALUES ('x')", "UPDATE nadb_system.users SET auth_string = ''", "DELETE FROM nadb_system.grants", "SET GLOBAL mandatory_roles = 'x'", "SET ROLE NONE", "SHOW GRANTS FOR app", "SHOW TOKEN MAPPINGS", "CREATE TOKEN MAPPING m ISSUER 'i' AUDIENCE 'a' ALGORITHM HS256 KEY 'k'", "CREATE TABLE shop.x (a INT)", "ALTER TABLE shop.items ADD x INT", "KILL 1", "BEGIN", "", ";",
        "DROP USER app; DROP TABLE shop.items", "DROP USER app; DROP USER reader", "DROP USER app -- x", "/* x */ DROP USER app", "DROP USER app\nSELECT 1", "GRANT SELECT ON shop.* TO app; SELECT 1"]
ok(f"{len(KIND)} other statements, or two at once", [k for k in KIND if change(k, root)[:2] != (400, "statement")] == [])
ok("a password in the statement, two places for it, none, or an empty one", [change(*a)[:2] for a in (("ALTER USER app IDENTIFIED BY 'seen'", root), ("ALTER USER app IDENTIFIED BY 'seen'", root, "seen"), ("CREATE USER x", root), ("ALTER USER app IDENTIFIED BY ?", root), ("ALTER USER app IDENTIFIED BY ?", root, ""), ("CREATE USER ? IDENTIFIED BY ?", root, "p"), ("DROP USER ?", root, "app"), ("ALTER USER app IDENTIFIED BY ?'x'", root, "p"))] == [(400, "statement")] * 8)
MAY_NOT = ["CREATE USER x IDENTIFIED BY ?", "ALTER USER root IDENTIFIED BY ?", "SET PASSWORD FOR root = ?", "DROP USER root", "ALTER USER root ACCOUNT LOCK", "ALTER USER CURRENT_USER() ACCOUNT UNLOCK", "CREATE ROLE x", "GRANT ALL ON *.* TO reader", "GRANT SELECT ON shop.wages TO reader", "GRANT SELECT ON shop.items TO app", "GRANT root TO reader", "REVOKE SELECT ON shop.items FROM reader", "REVOKE ALL PRIVILEGES, GRANT OPTION FROM root", "SET DEFAULT ROLE NONE TO root", "ALTER TABLE shop.items DISABLE ROW SECURITY", "ALTER TABLE shop.items ENABLE ROW SECURITY", "CREATE POLICY p ON shop.items USING (1 = 1)", "DROP POLICY p ON shop.items", "ALTER USER reader BYPASS ROW SECURITY"]
for who, t in (("one without grants", app), ("one that may read a table", reader)):
    got = {k: change(k, t, "x-pw" if "?" in k else None)[:2] for k in MAY_NOT}
    ok(f"{len(MAY_NOT)} statements by {who}", set(got.values()) == {(409, "refused")}, {k: v for k, v in got.items() if v != (409, "refused")} or "409")
ok("all of that changed nothing", all_accounts() == before)
j = web("/api/access", reader.token)[1]; r = web("/api/access", root.token)[1]; hashes = re.findall(r"\*[0-9A-F]{40}", before)
ok("who may not see other accounts is told of himself only", "accounts" not in j and "security" not in j and "tokens" not in j and "root" not in json.dumps(j) and j["me"]["user"] == "reader")
ok("no password's hash is told to anybody", len(hashes) > 2 and not any(h in json.dumps(x) for h in hashes for x in (j, r)) and any(a["user"] == "app" for a in r["accounts"]))
odd = "it's \\' OR ''='; DROP USER app; -- ?"
ok("a password that looks like SQL is a password", change("CREATE USER odd IDENTIFIED BY ?", root, odd)[0] == 200 and isinstance(login("odd", odd), str) and sql("SELECT 1", "odd", odd)[0] and sql("SELECT COUNT(*) FROM nadb_system.users WHERE user = 'app'", password="root-pw")[1] == "1")
logs = "".join(open(f"{DIR}/{i}.log", errors="replace").read() for i in range(3))
ok("it is in no log, and what ran is", "OR ''=" not in logs and "CREATE USER odd IDENTIFIED BY ?" in logs)
ok("the last who can administer cannot be dropped, locked or stripped", [change(k, root)[:2] for k in ("DROP USER root", "DROP USER CURRENT_USER()", "ALTER USER root ACCOUNT LOCK", "REVOKE ALL PRIVILEGES, GRANT OPTION FROM root", "REVOKE CREATE USER ON *.* FROM root", "REVOKE GRANT OPTION ON *.* FROM root", "DROP USER odd, root")] == [(409, "last_administrator")] * 7)
change("GRANT ALL ON *.* TO odd WITH GRANT OPTION", root); change("ALTER USER odd ACCOUNT LOCK", root)
ok("nor if the other one is locked", change("DROP USER root", root)[1] == "last_administrator" and login("odd", odd) == (403, "locked"))
both, other = [], None
for i in range(20):  # (each locks the other, on two nodes at the same moment)
    sql("ALTER USER odd ACCOUNT UNLOCK; ALTER USER root ACCOUNT UNLOCK", password="root-pw") if i == 0 or both[-1][1] != 200 else sql("ALTER USER odd ACCOUNT UNLOCK; ALTER USER root ACCOUNT UNLOCK", "odd", odd)
    a, b = root.again(), other.again() if other else Person("odd", odd, node=1); other, got = b, [None, None]
    go = [t.review("/api/access", json.dumps({"sql": f"ALTER USER {name} ACCOUNT LOCK"}))[1] for t, name in ((a, "odd"), (b, "root"))]  # (only the last step is left)
    def lock(k): got[k] = go[k]()[0]
    ts = [threading.Thread(target=lock, args=(k,)) for k in (0, 1)]; [t.start() for t in ts]; [t.join() for t in ts]
    both.append(got)
ok("two that lock each other at the same moment: one of them is left", all(sorted(g)[0] == 200 and sorted(g)[1] in (401, 409) for g in both), both)
left = ("root", "root-pw") if both[-1][0] == 200 else ("odd", odd)
sql("ALTER USER root ACCOUNT UNLOCK; ALTER USER odd ACCOUNT UNLOCK", *left); root, t = root.again(), other.again()
ok("a login counts with its rights of now, on both nodes", isinstance(t.token, str) and change("CREATE ROLE r1", t, node=1)[0] == 200 and change("REVOKE ALL PRIVILEGES, GRANT OPTION FROM odd", root)[0] == 200 and change("CREATE ROLE r2", t, node=1)[1:] == ("refused", 1227) and change("CREATE ROLE r2", t)[1:] == ("refused", 1227))
ok("and ends with the lock", change("ALTER USER odd ACCOUNT LOCK", root)[0] == 200 and [change("DROP ROLE r1", t, node=n)[:2] for n in (0, 1)] == [(401, "ended")] * 2 and "3118" in sql("SELECT 1", "odd", odd)[1])
change("DROP USER odd", root); change("CREATE USER odd IDENTIFIED BY ?", root, odd)
ok("an account made again with the same password is another one", change("SET PASSWORD = ?", t, "x")[:2] == (401, "ended"))
ok("what was there is there again", [change(k, root)[0] for k in ("DROP USER odd", "DROP ROLE r1")] == [200, 200] and re.sub(r"\S+\t%\tchanged.*\n?", "", all_accounts()).strip() == re.sub(r"\S+\t%\tchanged.*\n?", "", before).strip())

step("the HTTP API")
for path in ("/api/status", "/api/tables", "/api/statements", "/api/count?table=shop.items", "/api/rows?table=shop.items"):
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
ok("nor does it, or one with SELECT on one table, see which statements read most; one that may read all does", [web("/api/statements", t)[0] for t in (app, reader, root)] == [403, 403, 200])
ok("its list of tables is empty", web("/api/tables", app)[1]["tables"] == [])
ok("one with SELECT on a table sees that one", [t["name"] for t in web("/api/tables", reader)[1]["tables"]] == ["shop.items"] and len(web("/api/rows?table=shop.items", reader)[1]["rows"]) == 2 and web("/api/count?table=shop.items", reader)[1]["rows"] == 2 and web("/api/rows?table=shop.wages", reader)[0] == 403)
for odd in ("shop.items%20", "SHOP.wages", "shop.items%0aSTATUS", "%60shop%60.wages"): ok(f"nor by an odd name ({odd})", web(f"/api/rows?table={odd}", reader)[0] in (400, 403))
row = web("/api/rows?table=nadb_system.users", root)[1]; col = [c["name"] for c in row["columns"]]
me = dict(zip(col, next(r for r in row["rows"] if r[0] == "root"))); made = sql("SELECT created FROM nadb_system.users WHERE user = 'root'", password="root-pw")[1]
now = int(time.time())
ok("(a token made here with the key is taken: the next ones are real tries)", web("/api/status", token(A, "root", me["auth_string"], made, me["id"], now + 60))[0] == 200)
ok("an expired token", web("/api/status", token(A, "root", me["auth_string"], made, me["id"], now - 1))[1]["error"] == "expired")
ok("another cluster's token", web("/api/status", token(B, "root", me["auth_string"], made, me["id"], now + 60))[0] == 401)
ok("a changed user name", web("/api/status", app.replace(b"app".hex(), b"root".hex()))[0] == 401)
ok("a later expiry", web("/api/status", re.sub(r"^nadb1\.\d+", f"nadb1.{now + 10**6}", app))[0] == 401)
ok("a cut mac", web("/api/status", app[:-2])[0] == 401 and web("/api/status", app[:app.rindex(".") + 1])[0] == 401)
h = web("/api/status", root, headers={"Origin": "http://evil.example"})[2]; ok("a page from elsewhere may not read answers", h["Access-Control-Allow-Origin"] is None)
h = web("/api/status", root, headers={"Origin": f"https://127.0.0.1:{HTTP[1]}"})[2]; ok("another node's page may", h["Access-Control-Allow-Origin"] == f"https://127.0.0.1:{HTTP[1]}")
s = conn(HTTP[0]); 
try: s.sendall(b"GET / HTTP/1.1\r\nX: " + b"x" * (8 << 20))
except ConnectionError: pass
ok("8 MiB of headers", take(s, 100) == b"")
sql("ALTER USER app IDENTIFIED BY 'other-pw'; DROP USER reader", password="root-pw"); time.sleep(0.3)  # (the other node follows)
ok("a token from before a password change", [web("/api/status", app, node=n)[1]["error"] for n in (0, 1)] == ["ended"] * 2)
ok("a token of a dropped account", web("/api/status", reader)[1]["error"] == "ended")
sql("CREATE USER reader IDENTIFIED BY 'reader-pw'; GRANT SELECT ON shop.items TO reader", password="root-pw")
ok("also when it is made again with the same password", web("/api/status", reader)[1]["error"] == "ended")
for _ in range(20):  # (until all of it falls into one second)
    drop = "DROP USER IF EXISTS twin; CREATE USER twin IDENTIFIED BY 'twin-pw'; SELECT created FROM nadb_system.users WHERE user = 'twin'"
    a = sql(drop, password="root-pw")[1]; old = login("twin", "twin-pw"); b = sql(drop, password="root-pw")[1]
    if a == b: break
ok("also when all of that is within the same second", a == b and web("/api/status", old)[1]["error"] == "ended" and isinstance(login("twin", "twin-pw"), str), a)
t = login("twin", "twin-pw"); sql("ALTER USER twin IDENTIFIED BY 'other'; ALTER USER twin IDENTIFIED BY 'twin-pw'", password="root-pw")
ok("a password changed and changed back ends it as well", web("/api/status", t)[1]["error"] == "ended" and isinstance(login("twin", "twin-pw"), str))
# (By who holds the key, as no client may. Accounts of then had no authenticator either: root's goes first.)
plain = re.search(r"\*[0-9A-F]{40}", sql("SELECT auth_string FROM nadb_system.users WHERE user = 'root'", password="root-pw")[1])[0]
tool("sql", f"UPDATE nadb_system.users SET plugin = 'mysql_native_password', auth_string = '{plain}' WHERE user = 'root'", key=A); del RECOVERY["root"]
made = tool("sql", "ALTER TABLE nadb_system.users DROP COLUMN id", key=A); time.sleep(0.5)
ok("(accounts as they were before they had ids)", '"ok":true' in made[1], made[1].strip()[:80])
old = login("reader", "reader-pw", node=1); good = isinstance(old, str) and web("/api/status", old)[0] == 200
ok("accounts from before they had ids log in", good and sql("SELECT 1", "reader", "reader-pw")[0])
sql("ALTER USER reader IDENTIFIED BY 'reader-pw'; DROP USER twin; CREATE USER twin IDENTIFIED BY 'twin-pw'", password="root-pw")
ok("a new password (or CREATE USER) gives them, and an old token ends", web("/api/status", old)[1]["error"] == "ended" and sql("SELECT COUNT(DISTINCT id) FROM nadb_system.users WHERE id <> ''", password="root-pw")[1] == "2")
root = login("root", "root-pw")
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
ok("then the old key opens nothing", tool("status", key=A)[1].count("DOWN") == 3 and web("/api/status", root)[0] == 401)
r = subprocess.Popen([BIN, "bench", "--n", "40000", "--conc", "8", "--verify"], env=env | {"NADB_KEY_FILE": B}, stdout=subprocess.PIPE, text=True)
time.sleep(1); lead, term = state(B); kill(lead); time.sleep(2); start(lead, [B]); out = r.communicate(timeout=120)[0]
ok("the Peacekeeper killed under load: nothing lost", " 0 missing" in out, " ".join(l.strip() for l in out.splitlines()[1:]))
up(B); ok("a node that comes back is taken in", tool("status", key=B)[1].count("DOWN") == 0)

secrets = [open(f).read().strip() for f in (A, B)] + [root, "root-pw"]
ok("no key, token or password in a log", not any(x in open(f"{DIR}/{i}.log").read() for i in range(3) for x in secrets))
print("\nall held" if not fails else f"\n{len(fails)} FAILED: " + "; ".join(fails))
sys.exit(1 if fails else 0)
