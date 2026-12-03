# Aggregates Chrome-trace files from VICTORY_TIMELINE (diag build) into per-step ms a frame:
#   python3 linux/tools/timeline-steps.py "logs/tl/prof.*.json" [minimum avg ms]
# Frames are the gaps between "a frame ends" marks; prints the average and p99 of each span name per thread.
import json, glob, sys, bisect, collections

files = sorted(glob.glob(sys.argv[1]))
per = collections.defaultdict(list)      # (thread, name) -> per-frame totals (ms)
frame_ms = []
for f in files:
    d = json.load(open(f))["traceEvents"]
    tname = {e["tid"]: e["args"]["name"] for e in d if e.get("ph") == "M"}
    bounds = sorted(e["ts"] for e in d if e.get("name") == "a frame ends")
    if len(bounds) < 3:
        continue
    n = len(bounds) - 1
    for i in range(n):
        frame_ms.append((bounds[i + 1] - bounds[i]) / 1000)
    sums = [collections.defaultdict(float) for _ in range(n)]
    for e in d:
        if e.get("ph") != "X" or "dur" not in e:
            continue
        i = bisect.bisect_right(bounds, e["ts"]) - 1
        if i < 0 or i >= n:
            continue
        name = e["name"]
        if name == "wait":
            name = "wait: " + str(e["args"].get("what", ""))
        sums[i][(tname.get(e["tid"], str(e["tid"])), name)] += e["dur"] / 1000
    keys = set(k for s in sums for k in s)
    for s in sums:
        for k in keys:
            per[k].append(s.get(k, 0.0))

def pct(v, p):
    v = sorted(v)
    return v[min(len(v) - 1, int(len(v) * p))]

nf = len(frame_ms)
print(f"files {len(files)}, frames {nf}, frame mean {sum(frame_ms)/nf:.1f} ms, p99 {pct(frame_ms, .99):.1f} ms")
rows = sorted(((sum(v) / len(v), pct(v, .99), t, n) for (t, n), v in per.items()), reverse=True)
mn = float(sys.argv[2]) if len(sys.argv) > 2 else 0.3
print(f"{'avg ms':>8} {'p99 ms':>8}  thread / step")
for a, p, t, n in rows:
    if a >= mn:
        print(f"{a:8.2f} {p:8.2f}  [{t[:28]}] {n}")
