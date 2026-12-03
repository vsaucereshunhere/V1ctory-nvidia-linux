#!/usr/bin/env python3
"""Join exact skinning samples to the CPU landing, dirty and staging logs."""

import argparse
from bisect import bisect_left, bisect_right
from collections import Counter, defaultdict
import re
import struct


ANSI = re.compile(r"\x1b\[[0-9;]*m")
FIELDS = re.compile(r'(\w+)=("[^"]*"|\[[^\n]*?\](?= \w+=|$)|\S+)')
PAGE = 4096


def fields(line):
    return {k: v.strip('"') for k, v in FIELDS.findall(ANSI.sub("", line).strip())}


def read_word(data, offset):
    if data is None:
        return "unreadable"
    if offset < 0 or offset + 4 > len(data):
        part = data[max(offset, 0):max(offset + 4, 0)]
        return f"partial:{part.hex()}" if part else "not sampled"
    bits, = struct.unpack_from("<I", data, offset)
    value, = struct.unpack_from("<f", data, offset)
    return f"0x{bits:08x} ({value:.9g})"


def load(log, events_enabled=True):
    lists, meta, gpu = {}, {}, {}
    events = defaultdict(list)
    keys = {
        "landing": ("fetched", "title_before", "shadow_before", "title_after", "shadow_after"),
        "queued": ("title", "shadow"),
        "staged": ("data",),
    }
    for ordinal, line in enumerate(log):
        if "geometry " not in line:
            continue
        if "geometry GPU probe submitted" in line:
            d = fields(line)
            lists[int(d["list"])] = (int(d["tag"]), int(d["submission"]), ordinal)
        elif "geometry GPU probe" in line and "nonfinite" in line:
            d = fields(line)
            meta[int(d["list"]), int(d["index"])] = d
        elif "geometry value GPU" in line:
            d = fields(line)
            gpu[int(d["list"]), int(d["index"])] = bytes.fromhex(d["data"])
        elif events_enabled:
            kind = next((kind for kind in keys if f"geometry value {kind}" in line), None)
            if kind is None:
                continue
            d = fields(line)
            copy, start = int(d["copy"]), int(d["from"])
            payload = {k: None if d[k] == "-" else bytes.fromhex(d[k]) for k in keys[kind]}
            size = max(len(v) for v in payload.values() if v is not None)
            record = kind, ordinal, start, size, d, payload
            for page in range(start // PAGE, (start + size - 1) // PAGE + 1):
                events[copy, page].append(record)
    return lists, meta, gpu, events


def analyze(lists, meta, gpu, events, limit):
    last = {}
    stats = Counter()
    for list_id, index in sorted(gpu, key=lambda k: (lists.get(k[0], (0,))[0], k[1])):
        if list_id not in lists or (list_id, index) not in meta:
            continue
        d = meta[list_id, index]
        copy, start = int(d["copy"]), int(d["header"], 16) + 32
        key = d["recorded"], copy, start, d["word"], d["checked"], d["stride"]
        data = gpu[list_id, index]
        _, submission, submit_line = lists[list_id]
        if d["role"] == "after-skinning":
            last[key] = submission, submit_line, d["digest"], data
            continue
        if key not in last:
            stats["unpaired draws"] += 1
            continue
        producer, producer_line, digest, before = last[key]
        if len(before) != len(data):
            stats["unequal coverage"] += 1
            continue
        stats["paired draws"] += 1
        different = [i for i in range(0, len(data), 4) if before[i:i + 4] != data[i:i + 4]]
        if not different and digest != d["digest"]:
            stats["digest differs outside exact sample or in an unpaired observation"] += 1
        for i in different:
            stats["changed words"] += 1
            if limit is not None and stats["changed words"] > limit:
                continue
            addr = start + i
            rows = [r for r in events.get((copy, addr // PAGE), ()) if r[2] < addr + 4 and r[2] + r[3] > addr]
            staged = [r for r in rows if r[0] == "staged" and producer < int(r[4]["submission"]) <= submission]
            stage_ids = {r[4]["submission"] for r in staged}
            queue = [r for r in rows if r[0] == "queued" and
                     (r[4]["preparing"] in stage_ids or producer < int(r[4]["preparing"]) <= submission)]
            # The last upload runs in the draw submission's prelude or earlier.
            # A host landing observed after that cannot explain how it was staged.
            cutoff = max((r[1] for r in staged), default=submit_line)
            landing = [r for r in rows if r[0] == "landing" and r[1] < cutoff]
            earlier = [r for r in landing if r[1] < producer_line]
            during = [r for r in landing if r[1] >= producer_line]
            # Include the last observed state before enqueue as a reference,
            # not as a GPU ordering bound.
            landing = earlier[-1:] + during
            print(f"\nframe {key[0]} copy {copy} word {addr:#x} stride {key[-1]} "
                  f"{d['shader']} submissions {producer}->{submission}")
            print(f"  GPU skinning {read_word(before, i)} -> color {read_word(data, i)}")
            for kind, line, base, _, fields_, values in sorted(landing + queue + staged, key=lambda r: r[1]):
                source = fields_.get("kind", kind)
                order = fields_.get("fetched_after", fields_.get("submission", fields_.get("preparing")))
                state = " ".join(f"{k}={read_word(v, addr - base)}" for k, v in values.items())
                accepted = ""
                if kind == "landing":
                    ranges = re.findall(r"\((\d+), (\d+)\)", fields_["accepted"])
                    covered = sum(max(0, min(addr - base + 4, int(b)) - max(addr - base, int(a))) for a, b in ranges)
                    accepted = f" eligible={covered}/4"
                print(f"  {source} #{order} [log line {line + 1}]{accepted}: {state}")
            if not staged:
                print("  No captured staging payload for this word between the paired submissions.")
            if not landing:
                print("  No captured relay landing for this word before staging/draw.")
    print("\n" + ", ".join(f"{k}: {v}" for k, v in stats.items()))


def live_index(log):
    pages = defaultdict(list)
    staged_pages = defaultdict(list)
    verified_pages = defaultdict(list)
    seeds = defaultdict(list)
    counts = Counter()
    for line_no, line in enumerate(log, 1):
        kinds = ("seed", "staged", "merge queued", "UAV candidate", "picked UAV candidate", "verified fetch")
        kind = next((k for k in kinds if f"geometry live {k}" in line), None)
        if kind is None and "geometry backing write" not in line:
            if "geometry alias UAV candidate limit" in line:
                counts["dropped binding records"] += int(fields(line)["dropped"])
            continue
        d = fields(line)
        if kind is None:
            if d.get("live") != "true" or d.get("path") != "relay merge into title":
                continue
            context = fields(d["context"])
            if any(context.get(k) != "true" for k in ("mapping_same", "mapped", "beside")):
                continue
            d.update(context)
            kind = "relay"
            d["from"] = str(int(d["title"], 0) + int(d["sample_from"]))
        if d.get("mapping_same") == "false":
            counts["bindings with changed mapping"] += 1
            continue
        identity = (int(d["section"], 0), int(d["generation"]))
        start = int(d["offset"], 0)
        payload = {key: bytes.fromhex(d[key]) for key in
                   {"relay": ("before", "after", "input"), "merge queued": ("title",),
                    "staged": ("data",), "verified fetch": ("data",)}.get(kind, ())
                   if d.get(key, "-") != "-"}
        size = int(d["bytes"]) if "bytes" in d else len(next(iter(payload.values())))
        counts[kind] += 1
        if kind == "seed":
            seeds[int(d["list"]), int(d["index"])].append((identity, start, int(d["from"]), size))
            continue
        record = kind, line_no, start, size, d, payload
        for page in range(start // PAGE, (start + size - 1) // PAGE + 1):
            if kind == "staged":
                staged_pages[identity, page, int(d["copy"])].append((int(d["submission"]), line_no, record))
            elif kind == "verified fetch":
                verified_pages[identity, page, d["copy"], d["sent_as"]].append(record)
            else:
                pages[identity, page].append(record)
    for records in staged_pages.values():
        records.sort()
    return pages, staged_pages, verified_pages, seeds, counts


def live_analyze(lists, meta, gpu, pages, staged_pages, verified_pages, seeds, counts, limit):
    producers = {}
    results = Counter()

    def value(record, key, at):
        base = at - record[2]
        data = record[5].get(key, b"")
        return data[base:base + 4] if 0 <= base <= len(data) - 4 else None

    for tag in sorted(gpu, key=lambda k: (lists.get(k[0], (0,))[0], k[1])):
        if tag not in meta or tag[0] not in lists:
            continue
        d = meta[tag]
        copy = int(d["copy"])
        addr = int(d["header"], 16) + 32
        key = copy, addr, d["word"], d["checked"], d["stride"]
        sub = lists[tag[0]][1]
        if d["role"] == "after-skinning":
            producers[key] = (sub, tag)
            continue
        if key not in producers:
            results["unpaired draws"] += 1
            continue
        producer, ptag = producers[key]
        data, before = gpu[tag], gpu[ptag]
        # Do not join across a long gap (the allocator can reuse the VA).
        if not 0 <= int(d["recorded"]) - int(meta[ptag]["recorded"]) <= 2 or len(data) != len(before):
            results["stale or unequal pairs"] += 1
            continue
        results["paired draws"] += 1
        pair_pages = {}
        pair_seeds = seeds.get(ptag, ())
        if not pair_seeds:
            results["pairs without backing seed"] += 1
        for i in range(0, len(data), 4):
            want = data[i:i + 4]
            if want == before[i:i + 4]:
                continue
            results["changed words"] += 1
            va = addr + i
            physical = [(identity, offset + va - start) for identity, offset, start, n in pair_seeds
                        if start <= va and va + 4 <= start + n]
            if len(physical) != 1:
                results["changes outside producer seed"] += 1
                continue
            identity, at = physical[0]
            page = identity, at // PAGE
            if page not in pair_pages:
                packed = staged_pages.get((*page, copy), ())
                lo = bisect_left(packed, (producer + 1,))
                hi = bisect_left(packed, (sub + 1,))
                pair_pages[page] = [
                    r for _, _, r in reversed(packed[lo:hi]) if int(r[4]["from"]) - r[2] == va - at
                ]
            stage = next((r for r in pair_pages[page] if r[2] <= at and at + 4 <= r[2] + r[3]), None)
            if stage is None or value(stage, "data", at) != want:
                results["no matching last staged word"] += 1
                continue
            results["last staged word matches draw"] += 1
            sent_as = stage[4]["sent_as"]
            rows = pages.get(page, ())
            cutoff = bisect_right(rows, stage[1] - 1, key=lambda r: r[1])
            merge = next((r for j in range(cutoff - 1, -1, -1) if
                          (r := rows[j])[0] == "merge queued" and r[4]["preparing"] == sent_as and
                          r[2] <= at and at + 4 <= r[2] + r[3] and int(r[4]["copy"]) == copy and
                          int(r[4]["from"]) + at - r[2] == va), None)
            if merge is None or value(merge, "title", at) != want:
                continue
            results["matching merge, staged and draw"] += 1
            # The most recent observed value transition, not a guarantee
            # that an unobserved title write did not intervene.
            cutoff = bisect_left(rows, merge[1], hi=cutoff, key=lambda r: r[1])
            relay = next((r for j in range(cutoff - 1, -1, -1) if (r := rows[j])[0] == "relay" and
                          (old := value(r, "before", at)) is not None and
                          (new := value(r, "after", at)) is not None and old != new), None)
            if relay is None or int(relay[4]["copy"]) in (0, copy) or not (
                value(relay, "after", at) == want == value(relay, "input", at)
            ):
                continue
            results["matching observed sibling relay transition"] += 1
            verifications = verified_pages.get((*page, relay[4]["copy"], relay[4]["fetched_after"]), ())
            verified = next((r for r in reversed(verifications) if r[1] < relay[1]
                             and int(r[4]["from"]) - r[2] == int(relay[4]["from"]) - relay[2]
                             and value(r, "data", at) == want), None)
            sibling_order = int(verified[4]["submission"]) if verified else None
            if sibling_order is not None:
                results["sibling word matched end-of-submission hash"] += 1
                if sibling_order < producer:
                    results["sibling end-state before skinning sample"] += 1
                else:
                    results["sibling end-state not before skinning sample"] += 1
            # Position candidates within the observed command-list interval.
            # next_probe is the index of the next snapshot in that list.
            if limit is None or results["matching observed sibling relay transition"] <= limit:
                candidates = []
                for r in rows:
                    if r[0] != "UAV candidate" or not r[2] <= at < r[2] + r[3]:
                        continue
                    w = r[4]
                    ws, wl, wi = (int(w[k]) for k in ("submission", "list", "next_probe"))
                    if (producer < ws < sub or (ws == producer and wl == ptag[0] and wi > ptag[1]) or
                            (ws == sub and wl == tag[0] and wi <= tag[1])):
                        candidates.append(w["shader"])
                print(f"copy {copy} VA {va:#x} backing {identity[0]:#x}/{identity[1]}/{at:#x} "
                      f"skin #{producer} -> color #{sub}: {before[i:i + 4].hex()} -> {want.hex()} "
                      f"sibling copy {relay[4]['copy']} fetched_after>={relay[4]['fetched_after']} "
                      f"hash-matched sibling end submission={sibling_order if sibling_order is not None else '-'} "
                      f"landing/merge/stage log lines {relay[1]}/{merge[1]}/{stage[1]} "
                      f"intervening explicit UAV candidates (not stores): {', '.join(sorted(set(candidates))) or '-'}")
    print("Records: " + ", ".join(f"{k}: {v}" for k, v in sorted(counts.items())))
    print("Pairs: " + ", ".join(f"{k}: {v}" for k, v in sorted(results.items())))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log")
    parser.add_argument("--limit", type=int, help="maximum number of changed words to print")
    parser.add_argument("--live", action="store_true", help="join live backing windows and sibling relay transitions")
    args = parser.parse_args()
    with open(args.log, encoding="utf-8", errors="replace") as log:
        if args.live:
            lists, meta, gpu, _ = load(log, events_enabled=False)
            log.seek(0)
            live_analyze(lists, meta, gpu, *live_index(log), args.limit)
        else:
            analyze(*load(log), args.limit)


if __name__ == "__main__":
    main()
