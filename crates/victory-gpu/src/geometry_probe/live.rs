//! Observer only: windows are selected by sampled producers, then verified
//! against after-skinning / before-draw GPU rows. Never authorize an upload
//! decision from these windows or from a UAV binding.
use std::sync::{Mutex, OnceLock};

use super::backing::{self, Focus};

const LIMIT: usize = 384;
const FRAMES: u64 = 4;
static WINDOWS: Mutex<Vec<(u64, Focus)>> = Mutex::new(Vec::new());

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GEOMETRY_LIVE").is_some_and(|v| v == "1"))
}

pub(crate) fn active() -> bool {
    enabled() && crate::draw::GeometryJob::armed()
}

pub(super) fn reset() {
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    super::values::reset();
}

pub(super) fn seed(copy: u64, from: usize, bytes: usize, submission: u64, list: u64, index: usize) {
    let frame = crate::frame::current();
    let parts = backing::mapped(from, bytes);
    for part in parts {
        track(part, frame);
        tracing::info!(
            submission, list, index, copy, from = part.from, bytes = part.bytes,
            section = part.section, generation = part.generation, offset = part.offset, "geometry live seed"
        );
    }
}

pub(super) fn track(part: Focus, frame: u64) {
    let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    windows.retain(|(at, _)| at.saturating_add(FRAMES) >= frame);
    windows.retain(|(_, p)| (p.section, p.generation, p.offset, p.bytes) != (part.section, part.generation, part.offset, part.bytes));
    let limit = if super::suppress::active() && super::suppress::positions() { 2048 } else { LIMIT };
    if windows.len() >= limit {
        windows.remove(0);
    }
    windows.push((frame, part));
}

/// Clip by backing identity, not title VA or object copy. Merge overlapping
/// sampled windows so a single actual write is not reported more than once.
pub(crate) fn intersect(part: Focus) -> Vec<Focus> {
    let frame = crate::frame::current();
    let windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    let mut hits: Vec<_> = windows.iter().filter_map(|&(at, win)| {
        if at.saturating_add(FRAMES) < frame || (part.section, part.generation) != (win.section, win.generation) {
            return None;
        }
        let a = part.offset.max(win.offset);
        let b = (part.offset + part.bytes as u64).min(win.offset + win.bytes as u64);
        (a < b).then_some((a, b))
    }).collect();
    drop(windows);
    hits.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (a, b) in hits {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    merged.into_iter().map(|(offset, end)| Focus {
        offset, bytes: (end - offset) as usize, from: part.from + (offset - part.offset) as usize, ..part
    }).collect()
}
