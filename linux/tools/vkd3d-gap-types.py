#!/usr/bin/env python3
"""Histogram and classification of DIRECT-queue gaps in a vkd3d queue profile.

usage: vkd3d-gap-types.py <profile.json> [--from-ms MS] [--to-ms MS] [--top N]

For each idle gap on the DIRECT queue inside the window:
  - the gap length goes into a histogram bucket
  - the event on the DIRECT queue before the gap and after it are named
    (hex ids and numbers stripped), and the submitting thread's last event
    before the next SUBMIT is named (fence wait, overhead, submit, ...)
"""
import argparse
import bisect
import collections
import json
import re

BUCKETS = [(0.5, "<0.5 ms"), (2, "0.5-2 ms"), (5, "2-5 ms"), (10, "5-10 ms"), (1e18, ">10 ms")]


def norm(name):
    name = re.sub(r"[0-9a-f]{16}", "<h>", name)
    name = re.sub(r"\d+", "N", name)
    return name[:48]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("path")
    ap.add_argument("--from-ms", type=float, default=420000.0)
    ap.add_argument("--to-ms", type=float, default=840000.0)
    ap.add_argument("--top", type=int, default=20)
    a = ap.parse_args()

    presents = []
    direct = []
    host = []  # DIRECT-side submitting thread events for pid 0x01f0 (non-DIRECT lanes)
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
            tid = str(e.get("tid", ""))
            pid = str(e.get("pid", ""))
            ts = float(e.get("ts", 0.0))
            dur = float(e.get("dur", 0.0))
            if pid.startswith("IDXGISwapChain") and name.startswith("PRESENT"):
                presents.append(ts)
            elif tid.startswith("family") and "DIRECT" in tid:
                direct.append((ts, dur, name))
            elif pid == "0x01f0" and tid in ("cpu", "submit", "overhead", "event"):
                host.append((ts + dur, tid, name, ts))
    presents.sort()
    t0 = presents[0]
    lo, hi = t0 + a.from_ms * 1000.0, t0 + a.to_ms * 1000.0
    direct = [d for d in direct if lo <= d[0] < hi]
    direct.sort()
    host = sorted(h for h in host if lo <= h[3] < hi)
    host_ends = [h[0] for h in host]

    # Group DIRECT events by frame, then find gaps inside each frame's span
    # (same rule as the summary script: gaps are between merged intervals).
    gaps = []
    cur_e = None
    prev_name = "(none)"
    for ts, dur, name in direct:
        if cur_e is None:
            cur_e = ts + dur
            prev_name = name
            continue
        if ts > cur_e:
            gaps.append((ts - cur_e, prev_name, name, cur_e, ts))
            cur_e = ts + dur
            prev_name = name
        elif ts + dur > cur_e:
            cur_e = ts + dur
            prev_name = name

    hist = collections.Counter()
    hist_ms = collections.Counter()
    types = collections.defaultdict(lambda: [0, 0.0])
    for g, before, after, g0, g1 in gaps:
        gms = g / 1000.0
        bucket = next(lbl for lim, lbl in BUCKETS if gms < lim)
        hist[bucket] += 1
        hist_ms[bucket] += gms
        # Last submitting-thread event that ended before the next SUBMIT was sent.
        j = bisect.bisect_right(host_ends, g1)
        pre = "(none)"
        if j > 0:
            _, tid, hname, _ = host[j - 1]
            pre = f"{tid}: {norm(hname)}"
        key = (norm(before), norm(after), pre)
        types[key][0] += 1
        types[key][1] += gms

    cover = collections.Counter()
    host_sorted = sorted(host, key=lambda h: h[3])
    host_starts = [h[3] for h in host_sorted]
    for g, _, _, g0, g1 in gaps:
        seen = set()
        j = bisect.bisect_left(host_starts, g1) - 1
        while j >= 0 and host_sorted[j][0] > g0:
            if host_sorted[j][3] < g1:
                seen.add(host_sorted[j][1])
            j -= 1
            if j < 0 or host_sorted[j][3] < g0 - 50000.0:
                break
        cover["any submitting-thread span"] += 1 if seen else 0
        for tid in seen:
            cover[tid] += 1
        if not seen:
            cover["no submitting-thread span (unnamed CPU work)"] += 1
    total = sum(hist_ms.values())
    print(f"gaps in window {len(gaps)}; total gap ms {total:.0f}")
    print("gaps overlapped by a submitting-thread span (count of gaps):")
    for k, v in cover.most_common():
        print(f"  {v:7d}  {k}")
    print("histogram (count, share of gap ms):")
    for _, lbl in BUCKETS:
        c = hist[lbl]
        share = 100 * hist_ms[lbl] / total if total else 0
        print(f"  {lbl:>9}: {c:7d}  {share:5.1f}%")

    print(f"\ntop {a.top} gap types by count (before | after | submitting thread before the next send):")
    for (before, after, pre), (n, ms) in sorted(types.items(), key=lambda kv: -kv[1][0])[: a.top]:
        print(f"  {n:6d}  {ms:9.0f} ms  {before}  |  {after}  |  {pre}")


if __name__ == "__main__":
    main()
