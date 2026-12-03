"""Summarize submit-side refresh batch spans: refresh-batches.py trace.json [...]"""

import argparse
from bisect import bisect_right
from collections import defaultdict
import json
from pathlib import Path


BUCKETS = (
    "1 range",
    "2-3 ranges",
    "4-32 ranges",
    "33-256 ranges",
    "257+ ranges",
)
PREFIX = "refresh batch: "
CHILDREN = {
    PREFIX + "filter unchanged ranges": "filter",
    PREFIX + "coalesced write-watch": "ask",
    "work spread over threads": "wide",
    "wide work: wait for remaining jobs": "tail",
}


def summarize(events, totals):
    """Count completed batches and their nested spans on the same thread."""
    frames = sorted({e["ts"] for e in events if e.get("name") == "a frame ends"})
    if len(frames) < 2:
        return 0

    batches = defaultdict(list)
    children = []
    for e in events:
        if e.get("ph") != "X" or "dur" not in e:
            continue
        start, end = e["ts"], e["ts"] + e["dur"]
        if not frames[0] <= start <= end <= frames[-1]:
            continue
        name = e["name"]
        thread = e.get("pid"), e["tid"]
        bucket = name.removeprefix(PREFIX)
        if name.startswith(PREFIX) and bucket in BUCKETS:
            batches[thread].append((start, end, bucket))
            total = totals[bucket]
            total["count"] += 1
            total["wall"] += e["dur"]
            total["max"] = max(total["max"], e["dur"])
        elif name in CHILDREN:
            children.append((thread, start, end, CHILDREN[name]))

    starts = {}
    for thread, spans in batches.items():
        spans.sort()
        starts[thread] = [span[0] for span in spans]
    intervals = defaultdict(list)
    for thread, start, end, stage in children:
        pos = bisect_right(starts.get(thread, ()), start) - 1
        if pos >= 0:
            _, batch_end, _ = batches[thread][pos]
            if end <= batch_end:
                intervals[thread, pos, stage].append((start, end))

    # Work spread over threads can itself run another parallel job. Count
    # the union of spans for a stage, not the same wall time twice.
    for (thread, pos, stage), spans in intervals.items():
        _, _, bucket = batches[thread][pos]
        until = float("-inf")
        for start, end in sorted(spans):
            totals[bucket][stage] += max(0, end - max(start, until))
            until = max(end, until)

    return len(frames) - 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("traces", nargs="+", type=Path)
    args = parser.parse_args()
    totals = defaultdict(lambda: defaultdict(float))
    frames = 0
    for trace in args.traces:
        with trace.open(encoding="utf-8") as stream:
            frames += summarize(json.load(stream)["traceEvents"], totals)
    if not frames or not totals:
        parser.exit(1, "No complete frames with refresh batches in these traces.\n")

    print(f"{frames} complete frames; all times ms/frame except max batch (ms)")
    print(f"{'batch ranges':>14} {'batches/frame':>13} {'wall':>7} {'filter':>7} "
          f"{'ask':>7} {'wide':>7} {'tail':>7} {'max batch':>10}")
    for bucket in BUCKETS:
        if bucket not in totals:
            continue
        t = totals[bucket]
        times = " ".join(f"{t[k] / frames / 1000:7.2f}" for k in ("wall", "filter", "ask", "wide", "tail"))
        print(f"{bucket:>14} {t['count'] / frames:13.1f} {times} {t['max'] / 1000:10.2f}")
    print("Filter, ask and wide are parts of wall; tail is part of wide. Do not add them.")


if __name__ == "__main__":
    main()
