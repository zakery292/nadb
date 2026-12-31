#!/usr/bin/env python3
"""Plants one bug at a time in the consensus core and in what decides that a write is confirmed, in places that nobody
chose, and asks the tests whether they notice (P558).

  core-mutants.py list  SEED N        the N places that SEED picks, with each change; runs nothing
  core-mutants.py list-answer SEED N  N sites in client answers and read gates, for a seeded regression exam
  core-mutants.py run   LIST OUT      each change of LIST: (a) the unit tests of its crate, (b) for nadb-core the
                                      simulator on the five set-ups of CI, SIM_SEEDS seeds each from SIM_START; a line
                                      of JSON in OUT for each. Those already in OUT are not run again.
  core-mutants.py one   LIST ID       one of them
  core-mutants.py score OUT           (a), (b) and (a)+(b), apart

Places are found by rule, in the source without its comments, texts and tests (edge, turn, logic, if-true, if-false,
drop, by-one, constant). Groups: `consensus`, nadb-core/src/node.rs, the votes, the commit, the
lease, the log; `answer`, the parts of the server that answer a client from what the node says (the handling of the
node's outputs in serve(), and `leave`, the gate an answer passes); `wal`, the write-ahead log.

What each judge says: `caught` (with the tests or set-ups that failed), `hangs` (did not end in time: undecided),
`missed`, `no build`; the simulator says `not reached` for a file outside nadb-core (it runs nadb-core alone). Whether
a missed one changes anything at all is for a reader to say, with the reason in words.
Works on its own worktree: the files are put back from Git after each change, so commit first.
JOBS (default 2) threads for cargo and the simulator; run it under nice.
"""
import json, os, random, re, subprocess, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# File, and the lines between which (a pattern for the first, and one for where it stops); None: all but the tests.
GROUPS = [
    ("consensus", 14, [("crates/nadb-core/src/node.rs", (r"^    fn majority\b", r"\Z"))]),
    # (The first set fell into the apply loop only; these are where a client is told yes or no.)
    ("answer", 14, [("crates/nadb/src/server.rs", (r"^ +// Answers held for proof:", r"^            while applied \{")),
                    ("crates/nadb/src/server.rs", (r"^ +Output::Ack \{ req, index, \.\. \} if", r"^ +Output::Apply \{ entry \} =>")),
                    ("crates/nadb/src/server.rs", (r"^fn leave\b", r"^struct Proving\b"))]),
    ("wal", 12, [("crates/nadb/src/wal.rs", None)]),
]
# Client answers and read gates for the answer-rule regression exam. Keep the
# original list command's historical scope unchanged.
ANSWER_EXAM = [("answer", 12, [
    ("crates/nadb/src/server.rs", (r"^            Some\(Ev::Client \{", r"^            Some\(Ev::Stopped\b")),
    ("crates/nadb/src/server.rs", (r"^            // Reads \(SELECT, SHOW\)", r"^            while applied \{")),
    ("crates/nadb/src/server.rs", (r"^                let depends_on =", r"^                // Rows it wants")),
    ("crates/nadb/src/server.rs", (r"^ +Output::Ack \{ req, index, \.\. \} if", r"^ +Output::Apply \{ entry \} =>")),
    ("crates/nadb/src/server.rs", (r"^fn leave\b", r"^struct Proving\b")),
])]
KINDS = ["edge", "turn", "logic", "if-true", "if-false", "drop", "by-one", "constant"]
SETUPS = [[], ["--topology", "3d"], ["--topology", "4d1w"], ["--mode", "chaos"], ["--mode", "chaos", "--topology", "3d"]]
JOBS = os.environ.get("JOBS", "2")


def masked(s):
    """The source with its comments, texts and characters blanked, each place where it was."""
    out, i = list(s), 0
    token = re.compile(r'//[^\n]*|/\*.*?\*/|b?r(#*)".*?"\1|b?"(?:\\.|[^"\\])*"|b?\'(?:\\[^\n\']+|\\\'|[^\\\'\n])\'', re.S)
    while m := token.search(s, i):
        if m.start() and re.match(r"\w", s[m.start() - 1]) and s[m.start()] in "br":
            i = m.start() + 1
            continue
        for k in range(m.start(), m.end()):
            if out[k] != "\n":
                out[k] = " " if m.group().startswith("/") else "\x01"
        i = m.end()
    return "".join(out)


def close(m, i):
    """Where the bracket that opens at i closes."""
    depth = 0
    for k in range(i, len(m)):
        depth += (m[k] in "([{") - (m[k] in ")]}")
        if depth == 0:
            return k
    return len(m)


def points(file, span):
    """(kind, from, to, new text) of each place."""
    s = open(os.path.join(ROOT, file)).read()
    m = masked(s)
    lo, hi = 0, len(s)
    if t := re.search(r"^#\[cfg\(test\)\]\n(#\[.*\]\n)?mod ", s, re.M):
        hi = t.start()
    if span:
        at = [re.search(f, s, re.M).start() for f in span]
        lo, hi = at[0], at[1]
    out = []
    add = lambda kind, a, b, new: lo <= a < hi and s[a:b] != new and out.append((kind, a, b, new))
    for x in re.finditer(r"(?<= )(==|!=|<=|>=|<|>)(?= )", m):
        o = x.group()
        if o not in ("==", "!="):
            add("edge", *x.span(), {"<": "<=", "<=": "<", ">": ">=", ">=": ">"}[o])
        add("turn", *x.span(), {"==": "!=", "!=": "==", "<": ">", ">": "<", "<=": ">=", ">=": "<="}[o])
    for x in re.finditer(r"(?<=\s)(&&|\|\|)(?= )", m):
        before = m[: x.start()].rstrip()[-1:]
        if before not in "(,={|" and not m[x.end():].startswith(" let "):
            add("logic", *x.span(), "||" if x.group() == "&&" else "&&")
    for x in re.finditer(r"\bif (?!let\b)", m):
        k, depth = x.end(), 0
        while k < len(m) and not (depth == 0 and (m.startswith(" {", k) or m.startswith(" =>", k))) and depth >= 0:
            depth += (m[k] in "([{") - (m[k] in ")]}")
            k += 1
        if depth < 0 or k >= len(m):
            continue
        add("if-true", x.end(), k, "true || (%s)" % s[x.end():k])
        add("if-false", x.end(), k, "false && (%s)" % s[x.end():k])
        # The whole of `if .. { return ..; }`, with no else.
        if m.startswith(" {", k) and re.search(r"[;{}]\s*$", m[: x.start()]):
            e = close(m, k + 1)
            if re.fullmatch(r"\s*(return\b[^;]*|continue|break);\s*", m[k + 2:e]) and not re.match(r"\s*else\b", m[e + 1:]):
                add("drop", x.start(), e + 1, "")
    for x in re.finditer(r"(?<=[;{}\n])(\s*\n)( +)([a-z][^\n]*\)\?;)(?=\s*\n)", m):
        line = x.group(3)
        before = m[: x.start(2)].rstrip()[-1:]
        if before in ";{}" and not re.match(r"(let|return|if|match|for|while|use|Ok|Err)\b", line) and not re.search(r" [-+*/|&]?= ", line):
            add("drop", *x.span(3), "")
    for x in re.finditer(r" [+-] 1\b(?!\.\d|\w)", m):
        add("by-one", *x.span(), "")
    for x in re.finditer(r"(?<![\w.\x01])\d+(?![\w.\x01])", m):
        if not re.search(r"[+-] $", m[: x.start()][-2:]) or x.group() != "1":
            add("constant", *x.span(), str(int(x.group()) + 1))
    for x in re.finditer(r"\b(true|false)\b", m):
        add("constant", *x.span(), "false" if x.group() == "true" else "true")
    return [(file, *p) for p in out]


def pick(seed, n):
    rng, chosen, total = random.Random(seed), [], sum(g[1] for g in GROUPS)
    want = [n * w // total for _, w, _ in GROUPS]
    want[0] += n - sum(want)
    for (group, _, files), count in zip(GROUPS, want):
        by = {k: [] for k in KINDS}
        for f, span in files:
            for p in points(f, span):
                by[p[1]].append(p)
        print("# %s: %s" % (group, ", ".join("%d %s" % (len(v), k) for k, v in by.items())), file=sys.stderr)
        order, taken = [], 0
        while taken < count and any(by.values()):
            if not order:
                order = KINDS[:]
                rng.shuffle(order)
            k = order.pop()
            if by[k]:
                chosen.append((group, by[k].pop(rng.randrange(len(by[k])))))
                taken += 1
    out = []
    for i, (group, (file, kind, a, b, new)) in enumerate(chosen, 1):
        s = open(os.path.join(ROOT, file)).read()
        line = s.count("\n", 0, a) + 1
        text = s.split("\n")[line - 1].strip()
        out.append({"id": i, "group": group, "kind": kind, "file": file, "line": line, "from": a, "to": b, "old": s[a:b], "new": new, "text": text[:220]})
    return out


def run(cmd, secs):
    env = dict(os.environ, PATH=os.path.expanduser("~/.cargo/bin") + ":" + os.environ["PATH"])
    p = subprocess.run(["timeout", "-k", "5", str(secs)] + cmd, cwd=ROOT, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
    return p.returncode, p.stdout


def crate(file):
    return file.split("/")[1]


def unit(file):
    """(a): all tests of the crate the file is in."""
    c = crate(file)
    code, out = run(["cargo", "test", "--release", "--locked", "-q", "-j", JOBS, "-p", c, "--no-run"], 2400)
    if code:
        return {"result": "no build", "why": "\n".join(re.findall(r"^error.*(?:\n.*){0,3}", out, re.M)[:1])}
    t = time.time()
    code, out = run(["cargo", "test", "--release", "--locked", "-q", "-j", JOBS, "-p", c, "--no-fail-fast", "--", "--test-threads", JOBS],
                    int(os.environ.get("CHECK_SECS", "2400")))
    failed = sorted(set(re.findall(r"^    (\S+)$", out, re.M)))
    said = re.findall(r"panicked at ([^\n]*)\n([^\n]*)", out)[:2]
    if failed:
        r = {"result": "caught", "by": failed, "said": [" ".join(x)[:240] for x in said]}
    elif code == 124:
        r = {"result": "hangs", "by": re.findall(r"test (\S+) has been running", out)}
    elif code:
        r = {"result": "died", "said": out[-600:]}
    else:
        r = {"result": "missed"}
    r["secs"] = round(time.time() - t)
    return r


def sim(file):
    """(b): the simulator, on the set-ups of CI."""
    if crate(file) != "nadb-core":
        return {"result": "not reached"}
    code, out = run(["cargo", "build", "--release", "--locked", "-q", "-j", JOBS, "-p", "nadb-sim"], 2400)
    if code:
        return {"result": "no build"}
    t, by, hung = time.time(), [], []
    exe = os.path.join(os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target")), "release", "nadb-sim")
    for how in SETUPS:
        code, out = run([exe, "--seeds", os.environ.get("SIM_SEEDS", "500"), "--start", os.environ.get("SIM_START", "558000"), "--threads", JOBS] + how,
                        int(os.environ.get("SIM_SECS", "900")))
        name = " ".join(how) or "2d1w single"
        if code == 1:
            first = re.search(r"^  seed (\d+): (.*)$", out, re.M)
            n = re.search(r": (\d+) failed", out)
            by.append("%s: %s seeds, first %s (%s)" % (name, n.group(1) if n else "?", first.group(1) if first else "?", (first.group(2) if first else "")[:160]))
        elif code == 124:
            hung.append(name)
        elif code:
            by.append("%s: died (%s)" % (name, out[-200:].replace("\n", " ")))
    r = {"result": "caught", "by": by} if by else {"result": "hangs", "by": hung} if hung else {"result": "missed"}
    if by and hung:
        r["hung"] = hung
    r["secs"] = round(time.time() - t)
    return r


def attempt(p):
    path = os.path.join(ROOT, p["file"])
    s = open(path).read()
    assert s[p["from"]:p["to"]] == p["old"], "the source is not the one of the list: %s:%s" % (p["file"], p["line"])
    try:
        with open(path, "w") as f:
            f.write(s[: p["from"]] + p["new"] + s[p["to"]:])
        a = unit(p["file"])
        b = sim(p["file"]) if a["result"] != "no build" else {"result": "no build"}
        both = "no build" if a["result"] == "no build" else "caught" if "caught" in (a["result"], b["result"]) else \
            "hangs" if "hangs" in (a["result"], b["result"]) else "missed"
        return {"unit": a, "sim": b, "result": both}
    finally:
        with open(path, "w") as f:
            f.write(s)


def show(p, r):
    print("%3d %-8s unit %-8s sim %-11s %s:%d %s [%s -> %s]" % (p["id"], r["result"], r["unit"]["result"], r["sim"]["result"],
          p["file"].split("/")[-1], p["line"], p["kind"], p["old"][:50], p["new"][:50]), flush=True)


def main():
    a = sys.argv[1:]
    if not a or a[0] not in ("list", "list-answer", "run", "one", "score"):
        sys.exit(__doc__)
    if a[0] == "list-answer":
        global GROUPS
        GROUPS = ANSWER_EXAM
        for p in pick(int(a[1]), int(a[2])):
            print(json.dumps(p))
        return
    if a[0] == "list":
        for p in pick(int(a[1]), int(a[2])):
            print(json.dumps(p))
        return
    read = lambda f: [json.loads(l) for l in open(f) if l.startswith("{")]
    if a[0] == "score":
        rs = read(a[1])
        for what, get in (("(a) unit tests", lambda r: r["unit"]["result"]), ("(b) simulator", lambda r: r["sim"]["result"]), ("(a)+(b)", lambda r: r["result"])):
            for g in sorted({r["group"] for r in rs}) + ["all"]:
                n = {}
                for r in rs:
                    if g in ("all", r["group"]):
                        n[get(r)] = n.get(get(r), 0) + 1
                print("%-15s %-10s %s" % (what, g, ", ".join("%d %s" % (v, k) for k, v in sorted(n.items()))))
        return
    if subprocess.run(["git", "diff", "--quiet", "--", "crates"], cwd=ROOT).returncode:
        sys.exit("commit what is changed in crates/ first")
    todo = read(a[1])
    if a[0] == "one":
        p = next(p for p in todo if p["id"] == int(a[2]))
        show(p, attempt(p))
        return
    done = {r["id"] for r in read(a[2])} if os.path.exists(a[2]) else set()
    # Without a change they have to pass, or nothing said here means anything.
    for c in sorted({crate(p["file"]) for p in todo}):
        code, out = run(["cargo", "test", "--release", "--locked", "-q", "-j", JOBS, "-p", c, "--", "--test-threads", JOBS], 3600)
        if code:
            sys.exit("the tests of %s fail without any change:\n%s" % (c, out[-1500:]))
    if any(crate(p["file"]) == "nadb-core" for p in todo):
        r = sim("crates/nadb-core/src/node.rs")
        if r["result"] != "missed":
            sys.exit("the simulator fails without any change: %s" % r)
    for p in todo:
        if p["id"] not in done:
            r = attempt(p)
            with open(a[2], "a") as f:
                f.write(json.dumps({**p, **r}) + "\n")
            show(p, r)


main()
