import csv, datetime, glob, hashlib, lzma, os, re, shutil, subprocess, sys
home, extra = sys.argv[1], sys.argv[2]
os.chdir(home)
sh = lambda *c: subprocess.run(c, capture_output=True, text=True, check=True).stdout.strip()
runs = sorted((d for d in glob.glob("store/*/2*") if not os.path.islink(os.path.dirname(d)) and os.path.isdir(d)), key=os.path.basename)
one = lambda pat, s: (re.search(pat, s) or [None, None])[1]
nadb, mysql, harness, rows, broken, order = set(), set(), set(), [], [], []
for d in runs:
    m = open(d + "/manifest.edn").read()
    h = one(r':commit "(\w+)",\s*:changed', m) + ("" if re.search(r":changed \[\]", m) else " with changes")
    harness.add(h); order.append((h, d))
    if ":mysql\n" in m or re.search(r":subject\s*\{:mysql", m): mysql.add((one(r':mysql\s*"([^"]+)"', m), one(r':sha256\s*"(\w+)"', m)))
    else: nadb.add((one(r':nadb\s*\{[^}]*:commit\s*"(\w+)"', m), one(r':sha256\s*"(\w+)"', m), (one(r':built\s*"([^"]+)"', m) or "?") + ("" if ":checked-against-github" in m else "\n                (our own word for commit and build: not a published release)")))
    if os.path.exists(d + "/summary.tsv"):
        rows.append((d, open(d + "/summary.tsv").read().rstrip("\n").split("\t"), os.path.exists(d + "/DISTURBED")))
    else: broken.append(d)
# Repeats of single runs may have a later commit; the MANIFEST names them.
first = [h for h, _ in order][0]
later = [(h, d[6:]) for h, d in order if h != first]
assert not any("with changes" in h for h in harness) and len(later) < 5, later
harness = {first}
assert len(nadb) == 1 and len(mysql) == 1, (nadb, mysql, harness)
(commit, sha, built), (myver, mysha), harness = nadb.pop(), mysql.pop(), harness.pop()
name = "nadb-jepsen-%s-%s" % (datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%d"), commit[:7])
out = name + ("" if not os.path.exists(name + ".tar.gz") else "")
shutil.rmtree(out, ignore_errors=True); os.makedirs(out)
user = os.path.expanduser("~").encode()
key = "".join(open("cluster.key").read().split()).encode()
def put(src, dst):
    b = lzma.open(src).read() if src.endswith(".xz") else open(src, "rb").read()
    b = b.replace(user, b"/home/user")
    for bad in (key, b"PRIVATE KEY", b"192.168."): assert bad not in b, (src, bad[:9])
    os.makedirs(os.path.dirname(dst), exist_ok=True); open(dst, "wb").write(b)
kept = []
for d in runs:
    for r, _, fs in os.walk(d):
        for f in fs:
            g = f[:-3] if f.endswith(".xz") else f
            if g in ("history.txt", "timeline.html", "test.jepsen"): continue
            if f == "data-nodes.tar.xz": # stays here: see README, "What is where"
                kept.append((hashlib.sha256(open(os.path.join(r, f), "rb").read()).hexdigest(), os.path.getsize(os.path.join(r, f)), os.path.relpath(r, "store"))); continue
            put(os.path.join(r, f), os.path.join(out, "runs", os.path.relpath(os.path.join(r, g), "store")))
if kept: open(out + "/DATA-KEPT", "w").write("".join("%s  %d bytes  %s\n" % k for k in kept))
if os.path.exists("store-planted"):
    for r, _, fs in os.walk("store-planted", followlinks=False):
        if "-before-" in r or os.path.islink(r): continue
        for f in fs:
            if re.match(r"(summary\.tsv|manifest\.edn|results\.edn|history\.edn)", f): put(os.path.join(r, f), os.path.join(out, "planted", os.path.relpath(os.path.join(r, f[:-3] if f.endswith(".xz") else f), "store-planted")))
for r, _, fs in os.walk("store/scripts"):
    for f in fs: put(os.path.join(r, f), os.path.join(out, "scripts", os.path.relpath(os.path.join(r, f), "store/scripts")))
for f in ("summary.tsv", "disturbed.txt"):
    if os.path.exists("store/" + f): put("store/" + f, out + "/" + f)
os.makedirs(out + "/harness")
# The source as it was for the runs, without result files of other builds.
subprocess.run("git archive %s | tar -x -C '%s/harness' --exclude='results-*' --exclude=classes" % (harness, out), shell=True, check=True)
since = sh("git", "diff", "--relative", "--name-only", harness, "HEAD", "--", ".").split()
if since:
    os.makedirs(out + "/harness-changes")
    open(out + "/harness-changes/changes.patch", "w").write(sh("git", "log", "--reverse", "-p", "--relative", "--format=commit %H%n%B", harness + "..HEAD", "--", ".") + "\n")
    for f in since:
        if os.path.exists(f) and not f.startswith("results-"): shutil.copy(f, out + "/harness-changes/" + os.path.basename(f))
opts = lambda r: dict(x.split("=", 1) for x in r if re.match(r"[a-z-]+=", x))
def found(d, r):
    f = next((x for x in r if x.startswith("[")), "")
    return ", ".join(x for x in (f.strip("[]"), next((x for x in r if x.startswith("confirmed writes")), "")) if x) or "see results.edn"
bad_mysql = {}
for d, r, _ in rows:
    if r[1].startswith("mysql-"): bad_mysql[r[1][6:].replace("-healthy", "")] = (opts(r)["valid"], found(d, r))
LIES = ("LYING", "OLD-READS", "WRONG-LEVEL")
def why(r):
    n = r[1]
    if any(x in n for x in LIES): return "wanted: the client lies here, or has another isolation level than the run's name says, and the checkers have to see it"
    if n.startswith("mysql-"): return "MySQL itself, the comparison"
    k = re.sub(r"-(healthy|[a-z+]+)$", "", re.sub(r"^nadb-\w+-\w+-", "", n))
    v = bad_mysql.get(k)
    if v and v[0] != "true": return "a failed check of nadb. MySQL fails the same workload at the same level too (%s), which says something about compatibility and does not undo it" % v[1]
    return "**NOT EXPLAINED by the comparison: see below and the run's folder**"
L = ["# Jepsen runs of nadb, commit " + commit, "", open("tests/READING.md").read().strip(), "", "## Results that are not valid", ""]
for d, r, dist in rows:
    if opts(r)["valid"] != "true": L.append("- `%s/%s` checked as %s: %s. %s" % (r[1], os.path.basename(d), opts(r)["checked"], found(d, r), why(r)))
for d in broken: L.append("- `%s`: broke off, has no result" % d[6:])
lie = [r[1] for _, r, _ in rows if any(x in r[1] for x in LIES) and opts(r)["valid"] == "true"]
if lie: L.append("- **The checker did NOT see the lying client in: %s**" % ", ".join(lie))
L += ["", "Disturbed by other work on the machine: " + (", ".join("`%s/%s`" % (r[1], os.path.basename(d)) for d, r, x in rows if x) or "none") + "."]
if os.path.exists("store-planted"): L += ["", "## Can these runs fail? nadb with faults planted in it", "", open("tests/PLANTED.md").read().strip(), "", sh(sys.executable, "-I", "bin/planted-table.py")]
if extra: L += ["", open(extra).read().strip()]
L += ["", "## All runs", "", "The Seconds column shows the longest gaps in successful operations and writes, then waits for a write from a healthy majority and from a connected copy covering the highest sampled commit. The estimate excludes unknown windows. The last number shows the longest wait after the load ended. Peacekeeper hit counts how often a targeted fault hit the leader.", "",
      "| Run | s | Model checked | Attempts | Confirmed | Refused | Unknown | Waiting | Seconds | Peacekeeper hit | Valid | Found | First seen after | Confirmed writes |", "|" + "---|" * 14]
for d, r, dist in rows:
    o = opts(r); cell = lambda p: next((x for x in r if x.startswith(p)), "")
    balance = cell("reads=")
    L.append("| " + " | ".join([r[1] + "/" + os.path.basename(d), r[2], o["checked"], o["ops"], o["ok"], o["fail"], o["info"], o["waiting"],
             "%s / %s / %s / %s (%s unknown) then %s" % (o["no-success"], o["no-write"], o["majority-to-write"], o.get("able-to-write", "-"), o.get("able-unknown", "-"), o["after-load"]), o["peacekeeper-hit"], o["valid"],
             " ".join(x for x in (cell("[").strip("[]"), balance) if x), o["first-evidence"], cell("confirmed writes: ")[18:]]) + " |")
open(out + "/README.md", "w").write("\n".join(L) + "\n")
open(out + "/MANIFEST", "w").write("""nadb commit:    %s
                https://github.com/zakery292/nadb/commit/%s
nadb binary:    sha256 %s
                built with: %s
MySQL:          %s
                mysqld sha256 %s
harness commit: %s (in harness/)
changed since:  %s
Jepsen:         0.3.11; client and four workloads of jepsen-io/mysql d198489
runs:           %d with a result, %d broken off; %s to %s UTC
machine:        one Linux machine, %s; nodes are network namespaces; runner and nodes together 2.5 cores, 4 GB
""" % (commit, commit, sha, built, re.sub(re.escape(user.decode()), "/home/user", myver), mysha, harness, "nothing" if not since else "after the set had ended, up to commit %s: %s\n                (in harness-changes/; README, 'Changed after the start')%s" % (sh("git", "rev-parse", "HEAD"), ", ".join(since), "".join("\n                run with the later commit %s: %s" % x for x in later)), len(rows), len(broken), rows[0][1][0], rows[-1][1][0], " ".join(os.uname()[i] for i in (0, 2, 4))))
sums = []
for r, _, fs in os.walk(out):
    for f in fs:
        p = os.path.join(r, f); sums.append("%s  %s" % (hashlib.sha256(open(p, "rb").read()).hexdigest(), os.path.relpath(p, out)))
open(out + "/SHA256SUMS", "w").write("\n".join(sorted(sums, key=lambda s: s[66:])) + "\n")
subprocess.run(["tar", "--sort=name", "--owner=0", "--group=0", "--numeric-owner", "-czf", name + ".tar.gz.new", out], check=True)
os.replace(name + ".tar.gz.new", name + ".tar.gz"); shutil.rmtree(out)
print(os.path.join(home, name + ".tar.gz"), os.path.getsize(name + ".tar.gz"), sh("sha256sum", name + ".tar.gz").split()[0])
