"""Were the runs good? One answer for a whole set, from the summary.tsv of each list.
   python3 -I bin/judge.py DIR [COUNT.json]     DIR/LIST/summary.tsv for each LIST of tests/
Ends with 1 if a run is missing, a confirmed write is gone, a read was old, or a check failed with
anything but the limits in KNOWN: those are shown and do not count, unless a write is gone. The lying clients have to be caught. by-design may lose writes: shown apart."""
import json, os, re, sys
top, lists = sys.argv[1], ["healthy", "baseline", "lying", "bank", "linear", "aimed", "faults-single", "faults-mixed", "deadlink", "by-design"]
tests = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tests")
lies = ("LYING", "OLD-READS", "WRONG-LEVEL")
# What nadb is known not to keep at REPEATABLE READ, by check, in Elle's names. Anything else counts, and at
# SERIALIZABLE and READ COMMITTED everything does. Adding to it takes a reason, written in README.md.
KNOWN = {"append-RR": {":G-nonadjacent-item", ":G-single-item", ":G2-item", ":lost-update"}, "wr-RR": {":G2-item", ":lost-update"},
         "closed-predicate-RR": {":G2-item"}, "mav-RR": {"bad reads"}, "nonrepeatable-read-RR": {"bad reads"}}
rows, bad, notes = [], [], []
for l in lists:
    want = sum(1 for x in open(f"{tests}/{l}.txt") if x.strip() and not x.startswith("#"))
    f = f"{top}/{l}/summary.tsv"
    got = [x.rstrip("\n").split("\t") for x in open(f)] if os.path.exists(f) else []
    if len(got) != want: bad.append(f"{l}: {len(got)} of {want} runs have a result")
    rows += [(l, r[1], dict(found=next((b for a, b in zip(r, r[1:]) if a == "workload=false"), ""), **dict(x.split("=", 1) for x in r if re.match(r"[a-z-]+=", x))), next((x for x in r if x.startswith("confirmed writes: ")), "")) for r in got]
kind = lambda n: re.sub(r"-(healthy|[a-z]+(\+[a-z]+)*)$", "", re.sub(r"^(mysql|nadb-\w+-\w+)-", "", n))
def beyond(n, found):
    """What a failed check found that is not a known limit; a text that cannot be read is one."""
    names = set(found[1:-1].split()) if re.fullmatch(r"\[:[^\]]+\]", found) else {"bad reads"} if re.fullmatch(r'\["\d+ bad reads"\]', found) else {found or "no reason given"}
    return sorted(names - KNOWN.get(kind(n), set()))
sum_ = dict(runs=0, confirmed=0, lost=0, old=0, unchecked=0, lost_by_design=0)
for l, n, o, w in rows:
    if n.startswith("mysql-"): continue
    if any(x in n for x in lies):
        if o["valid"] == "true": bad.append(f"{n}: the checker did not see that the client lies")
        continue
    sum_["runs"] += 1
    c = dict(re.findall(r"(\S+)=(\S+)", w)); num = lambda k: int(c[k]) if c.get(k, "").isdigit() else 0
    if w: sum_["confirmed"] += int(re.search(r"confirmed writes: (\d+)", w)[1])
    gone, old = num("absent"), num("old-at-first") + num("refused-but-there")
    sum_["old"] += num("old-at-first"); sum_["unchecked"] += num("never-checked")
    if l == "by-design":
        sum_["lost_by_design"] += gone
        if gone: notes.append(f"{n}: {gone} writes gone with all nodes killed at once, which `default` allows")
        if old or o.get("fell", "0") != "0": bad.append(f"{n}: {w}, nodes that ended by themselves: {o.get('fell')}")
        elif o["valid"] != "true" and not gone: bad.append(f"{n}: a check failed: see results.edn")
        continue
    sum_["lost"] += gone
    if gone or old or num("never-checked") or "not-looked" in w or o.get("fell", "0") != "0": bad.append(f"{n}: {w or 'no count'}, nodes that ended by themselves: {o.get('fell')}")
    elif "NOT-SO" in o.get("level", ""): bad.append(f"{n}: a connection had another isolation level than the one asked for")
    elif not w and re.match(r"(append|wr|set|linear)-", kind(n)): bad.append(f"{n}: its confirmed writes were not counted")
    elif o["valid"] != "true":
        if new := beyond(n, o["found"]): bad.append(f"{n}: a check failed: {' '.join(new)}: see results.edn")
        else: notes.append(f"{n}: known limit of nadb at `REPEATABLE READ`: {o['found']}")
sum_["bad"] = len(bad)
print("## Jepsen's tests on nadb, run by us\n")
print(f"{sum_['runs']} runs, {sum_['confirmed']:,} confirmed writes: **{sum_['lost']} lost, {sum_['old']} answered with old data**, {sum_['unchecked']} not checked.\n")
print("**" + ("GOOD" if not bad else "NOT GOOD") + "**\n")
for t, xs in (("What is wrong", bad), ("Shown, does not count", notes)):
    if xs: print(f"{t}:\n\n" + "\n".join("- " + x for x in xs) + "\n")
if len(sys.argv) > 2: json.dump(sum_, open(sys.argv[2], "w"))
sys.exit(1 if bad else 0)
