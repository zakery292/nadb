"""Run with Python 3. Only the standard library is required."""
import csv
from pathlib import Path
from statistics import mean

with Path(__file__).with_name("samples.csv").open() as source:
    rows = list(csv.DictReader(source))
assert len(rows) == 1816
for label, start, end, count in [
    ("0.1.4, evening", "2026-12-31T22:00", "2027-01-01T00:00", 240),
    ("0.1.4, night", "2027-01-01T01:30", "2027-01-01T04:38", 376),
    ("0.1.5", "2027-01-01T05:09", "2027-01-01T11:51", 804),
]:
    sample = [r for r in rows if start <= r["utc"][:16] < end]
    assert len(sample) == count
    assert all(r["nadb_original_vm_leads"] == "1" for r in sample)
    print(label, len(sample), "observations")
    for key in sample[0]:
        known = [float(r[key]) for r in sample if r[key]] if key != "utc" else []
        if known:
            print(f"{key:32s} {mean(known):.5f}")
    for db in ("mysql", "nadb"):
        if not all(r[db + "_over_1s_s"] for r in sample):
            continue
        slow = sum(float(r[db + "_over_1s_s"]) for r in sample)
        total = sum(float(r[db + "_statements_s"]) for r in sample)
        print(db, "over 1 second per 10,000 statements", round(10000 * slow / total, 2))
