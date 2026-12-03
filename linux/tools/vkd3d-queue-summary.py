#!/usr/bin/env python3
"""Per-frame summary of a vkd3d-proton queue profile (VKD3D_QUEUE_PROFILE).

usage: vkd3d-queue-summary.py <profile.json> [--from-ms MS] [--to-ms MS]

Lanes (the `tid` field):
  family ... DIRECT / COPY   the queue's GPU-side execution (busy time)
  submit / overhead / cpu    the submitting thread's calls (cpu = instants)
  event                      CPU waits on a fence
  regions                    EXECUTE ranges (not used here)

Frames are the spans between consecutive `PRESENT` events. Medians are over
frames whose start is at least --from-ms after the first present (default
414 ms, roughly when the city run was parked, 7 min after launch).
"""
import argparse
import bisect
import collections
import json
import statistics


def load(path):
    presents, cpu, direct, copy, submit, wait = [], [], [], [], [], []
    queue_starts = collections.defaultdict(list)  # (pid, N) -> [ts]
    with open(path) as f:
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
            elif tid.startswith("family"):
                kind = "direct" if "DIRECT" in tid else "copy"
                if kind == "direct":
                    direct.append((ts, dur, name, pid))
                else:
                    copy.append((ts, dur, name, pid))
                if name.startswith("SUBMIT #"):
                    n = name.split()[1]
                    queue_starts[(pid, n)].append(ts)
            elif tid == "cpu" and name.startswith("SUBMIT #"):
                cpu.append((ts, name.split()[1], pid))
            elif tid == "submit":
                submit.append((ts, dur))
            elif tid == "event":
                wait.append((ts, dur))
    presents.sort()
    return presents, cpu, direct, copy, submit, wait, queue_starts


def union(intervals):
    """Total length and the gaps (start, end) between merged intervals."""
    total, gaps = 0.0, []
    cur_s = cur_e = None
    for s, e in sorted(intervals):
        if cur_e is None:
            cur_s, cur_e = s, e
        elif s <= cur_e:
            cur_e = max(cur_e, e)
        else:
            total += cur_e - cur_s
            gaps.append((cur_e, s))
            cur_s, cur_e = s, e
    if cur_e is not None:
        total += cur_e - cur_s
    return total, gaps


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("path")
    ap.add_argument("--from-ms", type=float, default=414.0)
    ap.add_argument("--to-ms", type=float, default=None)
    a = ap.parse_args()

    presents, cpu, direct, copy, submit, wait, queue_starts = load(a.path)
    if len(presents) < 3:
        raise SystemExit("not enough presents")
    nframes = len(presents) - 1
    t0 = presents[0]

    def frame_of(ts):
        i = bisect.bisect_right(presents, ts) - 1
        return i if 0 <= i < nframes else None

    per = [dict(d_sub=0, d_sig=0, d_busy=0.0, d_gaps=[], c_sub=0, c_sub_us=0.0,
                c_wait=0, c_wait_us=0.0, cp_busy=0.0, delays=[]) for _ in range(nframes)]

    dgroups = [[] for _ in range(nframes)]
    for ts, dur, name, pid in direct:
        i = frame_of(ts)
        if i is None:
            continue
        dgroups[i].append((ts, ts + dur, name))
        if name.startswith("SUBMIT"):
            per[i]["d_sub"] += 1
        elif name.startswith("SIGNAL"):
            per[i]["d_sig"] += 1

    cgroups = collections.defaultdict(lambda: [[] for _ in range(nframes)])
    for ts, dur, name, pid in copy:
        i = frame_of(ts)
        if i is not None:
            cgroups[pid][i].append((ts, ts + dur))

    for ts, dur in submit:
        i = frame_of(ts)
        if i is not None:
            per[i]["c_sub"] += 0  # counted below from cpu instants
            per[i]["c_sub_us"] += dur
    for ts, n, pid in cpu:
        i = frame_of(ts)
        if i is not None:
            per[i]["c_sub"] += 1
    for ts, dur in wait:
        i = frame_of(ts)
        if i is not None:
            per[i]["c_wait"] += 1
            per[i]["c_wait_us"] += dur

    # Submit -> start delay: pair each CPU SUBMIT instant with the queue's
    # SUBMIT of the same number, in order.
    cpu_by_key = collections.defaultdict(list)
    for ts, n, pid in cpu:
        cpu_by_key[(pid, n)].append(ts)
    for key, sent in cpu_by_key.items():
        started = queue_starts.get(key, [])
        for s_ts, q_ts in zip(sorted(sent), sorted(started)):
            i = frame_of(s_ts)
            if i is not None and q_ts >= s_ts:
                per[i]["delays"].append(q_ts - s_ts)

    # The next DIRECT submission after each gap: sent before the gap began
    # (the card idled with work already sent) or only after (starved).
    direct_pairs = []
    for key, sent in cpu_by_key.items():
        if key[0] != "0x01f0":
            continue
        for s_ts, q_ts in zip(sorted(sent), sorted(queue_starts.get(key, []))):
            if q_ts >= s_ts:
                direct_pairs.append((q_ts, s_ts))
    direct_pairs.sort()
    direct_q = [q for q, _ in direct_pairs]

    gap_rows = []
    for i in range(nframes):
        busy, gaps = union([(s, e) for s, e, _ in dgroups[i]])
        per[i]["d_busy"] = busy
        per[i]["d_gaps"] = [(g0, g1) for g0, g1 in gaps]
        for g0, g1 in gaps:
            gap_rows.append((g1 - g0, i, g0, g1))
        cp = 0.0
        for pid in cgroups:
            b, _ = union(cgroups[pid][i])
            cp += b
        per[i]["cp_busy"] = cp

    lo = a.from_ms * 1000.0
    hi = (a.to_ms * 1000.0) if a.to_ms is not None else float("inf")
    sel = [i for i in range(nframes) if lo <= presents[i] - t0 < hi]
    if not sel:
        raise SystemExit("no frames in the selected window")

    def med(vals):
        return statistics.median(vals) if vals else 0.0

    frame_ms = [(presents[i + 1] - presents[i]) / 1000.0 for i in sel]
    print(f"frames {len(sel)} of {nframes} (window from {a.from_ms} ms)")
    print(f"frame ms median {med(frame_ms):.1f}")
    print(f"DIRECT queue busy ms median {med([per[i]['d_busy']/1000 for i in sel]):.1f}")
    print(f"DIRECT SUBMIT per frame median {med([per[i]['d_sub'] for i in sel]):.0f}, SIGNAL {med([per[i]['d_sig'] for i in sel]):.0f}")
    gaps_ms = [sum(g1 - g0 for g0, g1 in per[i]["d_gaps"]) / 1000 for i in sel]
    print(f"DIRECT idle gaps ms median {med(gaps_ms):.1f}; gaps per frame median {med([len(per[i]['d_gaps']) for i in sel]):.0f}")
    longest = [max((g1 - g0 for g0, g1 in per[i]["d_gaps"]), default=0) / 1000 for i in sel]
    print(f"DIRECT longest gap ms median {med(longest):.2f}")
    print(f"COPY queues busy ms median {med([per[i]['cp_busy']/1000 for i in sel]):.1f}")
    print(f"CPU submit calls per frame median {med([per[i]['c_sub'] for i in sel]):.0f}; submit lane ms median {med([per[i]['c_sub_us']/1000 for i in sel]):.1f}")
    print(f"CPU fence waits per frame median {med([per[i]['c_wait'] for i in sel]):.0f}; wait ms median {med([per[i]['c_wait_us']/1000 for i in sel]):.1f}")
    d = [x / 1000 for i in sel for x in per[i]["delays"]]
    if d:
        d.sort()
        p90 = d[int(0.9 * (len(d) - 1))]
        print(f"submit->start delay ms: median {statistics.median(d):.2f}, p90 {p90:.2f}, n {len(d)}")

    cls = {"sent before gap (card idle, work queued)": [0, 0.0],
           "sent during gap (card starved)": [0, 0.0],
           "no next submission found": [0, 0.0]}
    for i in sel:
        for g0, g1 in per[i]["d_gaps"]:
            j = bisect.bisect_left(direct_q, g1)
            if j >= len(direct_q):
                k = "no next submission found"
            elif direct_pairs[j][1] <= g0:
                k = "sent before gap (card idle, work queued)"
            else:
                k = "sent during gap (card starved)"
            cls[k][0] += 1
            cls[k][1] += (g1 - g0) / 1000
    total_gap_ms = sum(v[1] for v in cls.values())
    print("\nDIRECT gap time by cause (window total):")
    for k, (n, ms) in cls.items():
        share = 100 * ms / total_gap_ms if total_gap_ms else 0
        print(f"  {k}: {n} gaps, {ms:.0f} ms ({share:.0f}%)")

    print("\n10 longest DIRECT gaps in the window (ms, frame, gap start from first present ms):")
    in_sel = set(sel)
    rows = sorted([r for r in gap_rows if r[1] in in_sel], reverse=True)[:10]
    for g, i, g0, g1 in rows:
        before = [n for s, e, n in dgroups[i] if e <= g0 + 1e-6]
        after = [n for s, e, n in dgroups[i] if s >= g1 - 1e-6]
        b = before[-1][:70] if before else "(none)"
        f = after[0][:70] if after else "(none)"
        print(f"{g/1000:7.2f}  frame {i}  at {(g0 - t0)/1000:9.1f} ms  before: {b}  |  after: {f}")


if __name__ == "__main__":
    main()
