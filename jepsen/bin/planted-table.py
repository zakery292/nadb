#!/usr/bin/env python3
"""How often each line noticed each planted fault: a table of store-planted/*/summary.tsv."""
import os, re, statistics
d = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "store-planted")
names = [n for n in sorted(os.listdir(d), key=lambda n: (n != "none", n)) if "-before-" not in n and os.path.exists(f"{d}/{n}/summary.tsv")]
cells, rows, dirs = {}, [], names
names = [n for n in names if "+" not in n] # (NAME+TEXT: more lines of NAME)
for dd in dirs:
    n = dd.split("+")[0]
    for l in open(f"{d}/{dd}/summary.tsv"):
        f = l.rstrip("\n").split("\t"); o = dict(x.split("=", 1) for x in f if re.match(r"[a-z-]+=", x))
        row = re.sub(r"^nadb-\w+-\w+-", "", f[1])
        if row not in rows: rows.append(row)
        c = next((x for x in f if x.startswith("confirmed writes")), "")
        num = lambda k, s: int((re.search(k + r"[=:](\d+)", s) or [0, 0])[1])
        cells.setdefault((row, n), []).append(dict(valid=o["valid"], at=o["first-evidence"], Elle=o["workload"] == "false", absent=num("absent", c) > 0, old=num("old-at-first", c) > 0,
            served=any(num(k, o["served"]) for k in ("old-term", "behind", "two-nodes", "different")), fell=o.get("fell", "0") != "0"))
def cell(rs):
    if not rs: return "-"
    k = [r for r in rs if r["valid"] == "false"]; u = sum(r["valid"] not in ("true", "false") for r in rs)
    t = "%s%d of %d%s" % ("**" if k else "", len(k), len(rs), "**" if k else "")
    if u: t += ", %d undecided" % u
    how = ["%s %d" % (w, sum(r[x] for r in k)) for x, w in (("Elle", "the workload's checker"), ("absent", "absent after the load"), ("old", "old at first"), ("served", "who served"), ("fell", "a node fell")) if any(r[x] for r in k)]
    at = [float(r["at"]) for r in k if r["at"] != "-"]
    return t + (" (%s%s)" % (", ".join(how), "; first shown after %.1f to %.1f s" % (min(at), max(at)) if at else "") if k else "")
print("| Line | " + " | ".join(names) + " |\n|" + "---|" * (len(names) + 1))
for r in rows: print("| %s | %s |" % (r, " | ".join(cell(cells.get((r, n))) for n in names)))
