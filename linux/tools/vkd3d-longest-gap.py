#!/usr/bin/env python3
"""Per frame: the longest DIRECT-queue gap, where it starts, and what is either side.

usage: vkd3d-longest-gap.py <profile.json> [--from-ms MS] [--to-ms MS] [--examples N]

Frames are spans between `IDXGISwapChain::Present()` events, as in
vkd3d-queue-summary.py. The window is in milliseconds after the first present.
"""
import argparse
import bisect
import collections
import json
import statistics


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("path")
    ap.add_argument("--from-ms", type=float, default=420000.0)
    ap.add_argument("--to-ms", type=float, default=840000.0)
    ap.add_argument("--examples", type=int, default=5)
    a = ap.parse_args()

    presents, direct = [], []
    with open(a.path) as f:
        for line in f:
            s = line.strip().rstrip(",")
            if not s.startswith("{"):
                continue
            try:
                e = json.loads(s)
            except ValueError:
                continue
            name = e.get("name", "")
            pid = str(e.get("pid", ""))
            tid = str(e.get("tid", ""))
            ts = float(e.get("ts", 0.0))
            if pid.startswith("IDXGISwapChain") and name.startswith("PRESENT"):
                presents.append(ts)
            elif tid.startswith("family") and "DIRECT" in tid:
                direct.append((ts, float(e.get("dur", 0.0)), name))
    presents.sort()
    t0 = presents[0]
    lo, hi = t0 + a.from_ms * 1000, t0 + a.to_ms * 1000
    direct.sort()
    direct = [d for d in direct if lo <= d[0] < hi]

    frames = []  # per frame: (start, end, longest gap, gap start, gap end, before, after)
    cur = None
    gaps_by_frame = collections.defaultdict(list)
    pidx = [p for p in presents]
    prev_end, prev_name = None, None
    for ts, dur, name in direct:
        i = bisect.bisect_right(pidx, ts) - 1
        if prev_end is not None and ts > prev_end:
            gaps_by_frame[i].append((ts - prev_end, prev_end, ts, prev_name, name))
        if prev_end is None or ts + dur > prev_end:
            prev_end, prev_name = ts + dur, name

    rows = []
    for i in sorted(gaps_by_frame):
        if i + 1 >= len(presents):
            continue
        start, end = presents[i], presents[i + 1]
        if not (lo <= start < hi):
            continue
        g = max(gaps_by_frame[i], key=lambda x: x[0])
        rows.append((i, (end - start) / 1000, g[0] / 1000, (g[1] - start) / 1000, g[3], g[4], len(gaps_by_frame[i])))

    if not rows:
        raise SystemExit("no frames with gaps in the window")
    frame_ms = [r[1] for r in rows]
    longest = [r[2] for r in rows]
    starts = [r[3] for r in rows]
    print(f"frames with a gap: {len(rows)}")
    print(f"frame ms median {statistics.median(frame_ms):.1f}")
    print(f"longest gap per frame, ms: median {statistics.median(longest):.2f}, p90 {sorted(longest)[int(0.9*(len(longest)-1))]:.2f}, max {max(longest):.2f}")
    print(f"longest gap start, ms after PRESENT: median {statistics.median(starts):.1f}, p10 {sorted(starts)[int(0.1*(len(starts)-1))]:.1f}, p90 {sorted(starts)[int(0.9*(len(starts)-1))]:.1f}")
    print("longest gap length histogram (count):")
    for lbl, lim in [("<2 ms", 2), ("2-5 ms", 5), ("5-10 ms", 10), ("10-20 ms", 20), (">20 ms", 1e9)]:
        n = sum(1 for g in longest if g < lim and (lim == 2 or g >= {5: 2, 10: 5, 20: 10, 1e9: 20}[lim]))
        print(f"  {lbl:>8}: {n}")
    kinds = collections.Counter()
    for r in rows:
        kinds[(r[4].split(" ")[0] if r[4] else "(none)", r[5].split(" ")[0] if r[5] else "(none)")] += 1
    print("before | after (first word), count:")
    for (b, aft), n in kinds.most_common(6):
        print(f"  {b:>10} | {aft:<10} {n}")
    print(f"{'frame':>7} {'frame ms':>9} {'gap ms':>7} {'at ms':>7}  before -> after")
    for r in sorted(rows, key=lambda r: -r[2])[: a.examples]:
        print(f"{r[0]:7d} {r[1]:9.1f} {r[2]:7.2f} {r[3]:7.1f}  {r[4][:52]} -> {r[5][:52]}")


if __name__ == "__main__":
    main()
