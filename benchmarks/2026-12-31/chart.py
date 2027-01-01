"""Draws overview.svg from samples.csv. Only the standard library is required."""
import csv
from datetime import datetime, timedelta
from html import escape
from pathlib import Path
from statistics import median

HERE = Path(__file__).parent
with (HERE / "samples.csv").open() as source:
    rows = list(csv.DictReader(source))
at = lambda text: datetime.strptime(text, "%Y-%m-%dT%H:%M:%SZ")
first, last = at(rows[0]["utc"]), at(rows[-1]["utc"])
UPGRADE = (at("2027-01-01T04:38:00Z"), at("2027-01-01T05:08:30Z"))
CACHE = at("2027-01-01T01:26:30Z")
W, LEFT, RIGHT, TOP, H, GAP = 1200, 175, 30, 130, 130, 56
INK, SOFT, GRID = "#191919", "#666666", "#e4e4e4"
COLOUR = {"mysql": "#f47230", "nadb": "#257de0"}
PANELS = [
    ("Statements", "per second", 600, 200, {"mysql": "mysql_statements_s", "nadb": "nadb_statements_s"}),
    ("95 % answered", "within (ms)", 400, 100, {"mysql": "mysql_p95_ms", "nadb": "nadb_p95_ms"}),
    ("Disk reads of the", "machine (MB/s)", 15, 5, {"mysql": "mysql_host_read_MB_s", "nadb": "nadb_host_read_MB_s"}),
    ("Blocks found in", "memory (%)", 100, 10, {"mysql": "mysql_cache_hit_pct", "nadb": "nadb_cache_hit_pct"}),
]
FROM = {3: 70}


def x(t):
    return LEFT + (t - first) / (last - first) * (W - LEFT - RIGHT)


def medians(key):
    """Five-minute medians; None where nothing was measured or nadb was being upgraded."""
    groups = {}
    for r in rows:
        t = at(r["utc"])
        groups.setdefault(t - timedelta(minutes=t.minute % 5, seconds=t.second), []).append(r[key])
    for t, values in groups.items():
        middle = t + timedelta(minutes=2.5)
        known = [float(v) for v in values if v != ""]
        away = key.startswith("nadb") and t < UPGRADE[1] and t + timedelta(minutes=5) > UPGRADE[0]
        yield min(max(middle, first), last), None if away or not known else median(known)


out = []
text = lambda px, py, s, size=15, fill=SOFT, anchor="start", weight=400: out.append(
    f'<text x="{px:.1f}" y="{py:.1f}" font-size="{size}" fill="{fill}" text-anchor="{anchor}" font-weight="{weight}">{escape(s)}</text>')
height = TOP + len(PANELS) * (H + GAP) + 20
bottom = TOP + len(PANELS) * (H + GAP) - GAP
text(LEFT, 36, "Interim results from the 48-hour test: nadb and MySQL 8.0 under the same load", 22, INK, weight=600)
text(LEFT, 62, "31 December 2026 to 1 January 2027, UTC. Five-minute medians of readings 30 seconds apart.")
for i, (name, label) in enumerate([("nadb", "nadb (three nodes)"), ("mysql", "MySQL (one server)")]):
    out.append(f'<line x1="{LEFT + i * 190}" x2="{LEFT + 22 + i * 190}" y1="85" y2="85" stroke="{COLOUR[name]}" stroke-width="3" stroke-linecap="round"/>')
    text(LEFT + 30 + i * 190, 90, label, 15, INK)
a, b = x(UPGRADE[0]), x(UPGRADE[1])
out.append(f'<rect x="{a:.1f}" y="{TOP - 6}" width="{b - a:.1f}" height="{bottom - TOP + 6}" fill="#efefef"/>')
text((a + b) / 2, TOP - 12, "nadb 0.1.4 to 0.1.5", 13, anchor="middle")
c = x(CACHE)
out.append(f'<line x1="{c:.1f}" x2="{c:.1f}" y1="{TOP - 6}" y2="{bottom}" stroke="{SOFT}" stroke-width="1.5" stroke-dasharray="6 4"/>')
text(c, TOP - 12, "MySQL cache 2.5 to 2 GB", 13, anchor="middle")
for i, (one, two, high, step, series) in enumerate(PANELS):
    top, low = TOP + i * (H + GAP), FROM.get(i, 0)
    y = lambda v: top + H - (v - low) / (high - low) * H
    text(LEFT - 48, top + H / 2 - 4, one, 14, INK, "end")
    text(LEFT - 48, top + H / 2 + 14, two, 14, INK, "end")
    for v in range(low, high + 1, step):
        out.append(f'<line x1="{LEFT}" x2="{W - RIGHT}" y1="{y(v):.1f}" y2="{y(v):.1f}" stroke="{GRID}"/>')
        text(LEFT - 8, y(v) + 5, str(v), 13, anchor="end")
    for name, key in series.items():
        path, pen = [], "M"
        for t, v in medians(key):
            if v is None:
                pen = "M"
                continue
            path.append(f"{pen}{x(t):.1f} {y(v):.1f}")
            pen = "L"
        out.append(f'<path d="{"".join(path)}" fill="none" stroke="{COLOUR[name]}" stroke-width="2" stroke-linejoin="round" stroke-linecap="round"/>')
hour = first.replace(minute=0, second=0) + timedelta(hours=1)
while hour <= last:
    text(x(hour), bottom + 24, hour.strftime("%H:%M"), 13, anchor="middle")
    hour += timedelta(hours=1)
(HERE / "overview.svg").write_text(
    f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {height}" font-family="system-ui, sans-serif" role="img" '
    f'aria-label="Statement rate, latency, disk reads and cache hits of nadb and MySQL over 15 hours">'
    f'<rect width="{W}" height="{height}" fill="#ffffff"/>{"".join(out)}</svg>\n')
