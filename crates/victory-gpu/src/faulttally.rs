//! Diagnostics: which view-memory blocks the title's write faults hit and
//! from which instructions, per frame, in the frame lines. Fixed tables of
//! atomics (no lock, no allocation: it is called from the fault handler).
#![cfg(feature = "diagnostics")]

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const SLOTS: usize = 512;
/// A region is this many 64 KiB blocks (4 MiB).
const REGION_BLOCKS: usize = 64;

struct Table {
    keys: [AtomicU64; SLOTS],
    faults: [AtomicU64; SLOTS],
    /// Faults we only emulated (the store was done for the title, the block
    /// stayed read-only).
    stored: [AtomicU64; SLOTS],
    waited_ns: [AtomicU64; SLOTS],
}

impl Table {
    const fn new() -> Table {
        Table {
            keys: [const { AtomicU64::new(0) }; SLOTS],
            faults: [const { AtomicU64::new(0) }; SLOTS],
            stored: [const { AtomicU64::new(0) }; SLOTS],
            waited_ns: [const { AtomicU64::new(0) }; SLOTS],
        }
    }

    fn hit(&self, key: u64, stored: bool, waited_ns: u64) {
        let key = key.max(1);
        let mut i = (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize % SLOTS;
        for _ in 0..SLOTS {
            match self.keys[i].compare_exchange(0, key, Relaxed, Relaxed) {
                Ok(_) => break,
                Err(k) if k == key => break,
                Err(_) => i = (i + 1) % SLOTS,
            }
        }
        if self.keys[i].load(Relaxed) != key {
            return;
        }
        if stored {
            self.stored[i].fetch_add(1, Relaxed);
        } else {
            self.faults[i].fetch_add(1, Relaxed);
        }
        self.waited_ns[i].fetch_add(waited_ns, Relaxed);
    }

    /// Everything counted since the last call: (key, faults, stored, waited ns).
    fn take(&self) -> Vec<(u64, u64, u64, u64)> {
        let mut out = Vec::new();
        for i in 0..SLOTS {
            let key = self.keys[i].swap(0, Relaxed);
            let row = (key, self.faults[i].swap(0, Relaxed), self.stored[i].swap(0, Relaxed), self.waited_ns[i].swap(0, Relaxed));
            if key != 0 {
                out.push(row);
            }
        }
        out
    }
}

static REGIONS: Table = Table::new();
static SITES: Table = Table::new();

/// A write fault on `block` (of 64 KiB) from the instruction at `rip`:
/// `stored` if it was emulated, else the block was opened after waiting
/// `waited_ns` for the guards' lock.
pub(crate) fn fault(block: usize, rip: usize, stored: bool, waited_ns: u64) {
    REGIONS.hit((block / REGION_BLOCKS) as u64 + 1, stored, waited_ns);
    SITES.hit(rip as u64, stored, waited_ns);
}

/// The lines of the frame line: the regions and instructions with the most
/// faults, per frame.
pub(crate) fn line(frames: f64) {
    let f = frames.max(1.0);
    let holes = crate::watch::HOLES_COUNTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / f);
    tracing::info!(
        "  holes known (VICTORY_HOLE_CACHE_MS), per frame: {:.0} hits, {:.0} misses, {:.0} dropped by the runtime's changes",
        holes[0], holes[1], holes[2]
    );
    for (name, table) in [("region", &REGIONS), ("instruction", &SITES)] {
        let mut rows = table.take();
        let total: u64 = rows.iter().map(|r| r.1 + r.2).sum();
        rows.sort_unstable_by_key(|r| std::cmp::Reverse(r.1 + r.2));
        let top: u64 = rows.iter().take(8).map(|r| r.1 + r.2).sum();
        tracing::info!(
            "  title write faults on view memory by {name}, per frame: {:.0} in {} {name}s; the 8 most: {:.0} ({:.0}%)",
            total as f64 / f,
            rows.len(),
            top as f64 / f,
            100.0 * top as f64 / total.max(1) as f64
        );
        for (key, faults, stored, waited) in rows.into_iter().take(8) {
            let at = if name == "region" { (key - 1) * (REGION_BLOCKS as u64) * 0x1_0000 } else { key };
            tracing::info!(
                "    {name} {at:#x}{}: {:.1} opened, {:.1} emulated, {:.2} ms waiting for the guards",
                if name == "region" { "+0x400000" } else { "" },
                faults as f64 / f,
                stored as f64 / f,
                waited as f64 / 1e6 / f
            );
        }
    }
}
