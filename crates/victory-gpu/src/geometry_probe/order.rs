//! Bounded pilot for the watched backing range only. Keep relay provenance
//! separate from the card's CPU mirror, which is itself a readback baseline.
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::backing::Focus;

const WORDS: usize = 96;
type Bits = [u32; WORDS];
type Key = (usize, u64, u64); // section, lifetime, first byte offset
static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static SUBMIT_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[derive(Default)]
struct State {
    snapshots: VecDeque<Sample>,
    copies: HashMap<(Key, u64), CopyState>,
    landed: HashMap<Key, Landed>,
}

#[derive(Clone)]
struct Sample {
    key: Key,
    copy: u64,
    order: u64,
    bits: Bits,
}

#[derive(Default)]
struct CopyState {
    upload: u64,
    last: Option<Sample>,
    /// Last verified interval (previous end, changed end] per dword.
    changed: Option<Box<[(u64, u64); WORDS]>>,
    submitted: Option<Box<[u64; WORDS]>>,
    /// Not proof of a store: a decoded lane can skip writing its position.
    possible: Option<Box<[u64; WORDS]>>,
}

pub(crate) struct Pending {
    sample: Sample,
    written: [bool; WORDS],
}

struct Landed {
    pending: Pending,
    journal: u64,
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_ORDER_ALIAS_RELAY").is_some_and(|v| v == "1"))
}

/// Separate treatment from the readback-only pilot. A declared UAV view or
/// a possible vertex interval is never a proven overwrite.
pub(crate) fn submit_mode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    on() && *ON.get_or_init(|| std::env::var_os("VICTORY_ORDER_ALIAS_SUBMIT").is_some_and(|v| v == "1"))
}

fn conditional_mode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    submit_mode() && *ON.get_or_init(|| std::env::var_os("VICTORY_ORDER_ALIAS_CONDITIONAL").is_some_and(|v| v == "1"))
}

pub(crate) fn observed_slots(jobs: usize, decoded: usize) {
    SUBMIT_COUNTS[0].fetch_add(jobs as u64, Relaxed);
    SUBMIT_COUNTS[1].fetch_add(decoded as u64, Relaxed);
}

#[derive(Clone)]
pub(crate) struct SkinSubmit {
    pub(crate) shader: &'static str,
    pub(crate) cbv_src: usize,
    pub(crate) cbv_slot: (usize, u32),
    /// Copy ID, title address and width of the two native output views.
    pub(crate) banks: [(u64, u64, u64); 2],
    pub(crate) groups: u32,
}

fn job_ranges(word: u32, vertices: u32, groups: u32, width: u64) -> Option<(u64, u64)> {
    if groups == 0 {
        return None;
    }
    let offset = u64::from((word & 0x00ff_ffff) << 4);
    let positions = offset + 32;
    if positions > width {
        return None;
    }
    let stride = if word & 0x2000_0000 != 0 { 12 } else if word & 0x1000_0000 != 0 { 4 } else { 8 };
    let vertices = u64::from(vertices).min(u64::from(groups) * 32);
    Some((offset, (positions + vertices * stride).min(width)))
}

impl SkinSubmit {
    pub(crate) fn submitted(&self, staged: &[u8; 8], order: u64, submission: u64, list: u64) {
        let word = u32::from_le_bytes(staged[..4].try_into().unwrap());
        let vertices = u32::from_le_bytes(staged[4..].try_into().unwrap());
        let (copy, base, width) = self.banks[usize::from(word & 0x0300_0000 != 0)];
        let Some((offset, end)) = job_ranges(word, vertices, self.groups, width) else { return };
        let from = (base + offset) as usize;
        if super::suppress::active() {
            let bytes = if super::suppress::positions() { (end - offset) as usize } else { 32 };
            super::suppress::submitted(copy, from, bytes, order);
        }
        if !submit_mode() {
            return;
        }
        // Both native versions always write two dwordx4 header records on
        // thread zero, *before* the vertex/count/predicate paths. Position
        // stores below those predicates are only possible writes, and
        // can be used solely by the explicitly speculative treatment.
        for f in super::backing::focus(from, (end - offset) as usize) {
            SUBMIT_COUNTS[2].fetch_add(1, Relaxed);
            let header_bytes = (from + 32).saturating_sub(f.from).min(f.bytes);
            if header_bytes != 0 {
                stamp(f, copy, order, 0, header_bytes, false);
            }
            if conditional_mode() && header_bytes < f.bytes {
                stamp(f, copy, order, header_bytes, f.bytes, true);
            }
            tracing::info!(
                submission, order, list, copy, shader = self.shader, generation = f.generation,
                section = format_args!("{:#x}", f.section), offset = format_args!("{:#x}", f.offset),
                focus_va = format_args!("{:#x}", f.from), possible_bytes = f.bytes, guaranteed_bytes = header_bytes,
                vertices, groups = self.groups, "ordered alias submitted skin job"
            );
        }
    }
}

fn submitted_key(f: Focus) -> Option<Key> {
    (0x1ec0400..0x1ec0580).contains(&f.offset).then_some((f.section, f.generation, 0x1ec0400))
}

fn stamp(f: Focus, copy: u64, order: u64, from: usize, to: usize, conditional: bool) {
    let Some(key) = submitted_key(f) else { return };
    let first = (f.offset - key.2) as usize;
    let lo = (first + from).div_ceil(4);
    let hi = ((first + to) / 4).min(WORDS);
    if lo >= hi { return; }
    let mut s = state();
    let c = s.copies.entry((key, copy)).or_default();
    let notes = if conditional { &mut c.possible } else { &mut c.submitted };
    let notes = notes.get_or_insert_with(|| Box::new([0; WORDS]));
    for last in &mut notes[lo..hi] {
        *last = (*last).max(order);
    }
}

fn key(f: Focus) -> Option<Key> {
    (f.offset == 0x1ec0400 && f.bytes == WORDS * 4).then_some((f.section, f.generation, f.offset))
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn reset(armed: bool) {
    if submit_mode() {
        let [jobs, decoded, overlap] = SUBMIT_COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
        tracing::info!(armed, conditional = conditional_mode(), jobs, decoded, overlap, "ordered alias submit coverage");
    }
    if let Some(s) = STATE.get() {
        *s.lock().unwrap_or_else(|e| e.into_inner()) = State::default();
    }
}

fn words(bytes: &[u8]) -> Option<Bits> {
    (bytes.len() == WORDS * 4).then(|| std::array::from_fn(|i| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())))
}

/// Called only for an actual fetch with the same whole-piece hash as a
/// completed end-of-submission compare, and an unambiguous order tag.
pub(crate) fn sampled(f: Focus, copy: u64, order: u64, bytes: &[u8]) {
    if !on() { return; }
    let (Some(key), Some(bits)) = (key(f), words(bytes)) else { return };
    let sample = Sample { key, copy, order, bits };
    let mut state = state();
    let c = state.copies.entry((key, copy)).or_default();
    if c.last.as_ref().is_none_or(|last| order > last.order) {
        if let Some(last) = &c.last && c.upload <= last.order {
            let changed = c.changed.get_or_insert_with(|| Box::new([(0, 0); WORDS]));
            for (i, (a, b)) in last.bits.iter().zip(&sample.bits).enumerate() {
                if a != b {
                    changed[i] = (last.order, order);
                }
            }
        }
        c.last = Some(sample.clone());
    }
    while state.snapshots.len() >= 256 {
        state.snapshots.pop_front();
    }
    state.snapshots.push_back(sample);
}

/// Any overlapping upload invalidates previously witnessed GPU-only writes.
/// Treat a partial upload conservatively as potentially touching all words.
pub(crate) fn uploaded(f: Focus, copy: u64, order: u64) {
    if !on() { return; }
    if let Some(key) = key(f) {
        let mut state = state();
        let c = state.copies.entry((key, copy)).or_default();
        c.upload = c.upload.max(order);
        c.changed = None;
    }
}

/// Only mark words that actually changed in title memory to these fetched bits.
pub(crate) fn landed(f: Focus, copy: u64, order: u64, before: &[u8], after: &[u8], fetched: &[u8]) -> Option<Pending> {
    let key = key(f)?;
    let (before, after, fetched) = (words(before)?, words(after)?, words(fetched)?);
    let s = state();
    let sample = s.snapshots.iter().rev().find(|p| p.key == key && p.copy == copy && p.order == order && p.bits == fetched)?;
    let written = std::array::from_fn(|i| before[i] != after[i] && after[i] == fetched[i]);
    Some(Pending { sample: sample.clone(), written })
}

/// Publish with the same journal stamp that marked the aliases dirty.
pub(crate) fn publish(pending: Pending, journal: u64) {
    let mut s = state();
    if s.landed.get(&pending.sample.key).is_none_or(|old| old.journal <= journal) {
        s.landed.insert(pending.sample.key, Landed { pending, journal });
    }
}

fn eligible(origin_order: u64, origin_journal: u64, journal: u64, upload: u64, interval: (u64, u64)) -> bool {
    let (previous_end, changed_end) = interval;
    origin_journal == journal && origin_order <= previous_end && previous_end < changed_end && upload <= previous_end
}

fn submitted_eligible(origin: u64, origin_journal: u64, journal: u64, upload: u64, submitted: u64) -> bool {
    origin_journal == journal && origin < submitted && upload <= submitted
}

/// These words have not been edited since the observed relay landing. Leave
/// the actually newer GPU words alone; do not lie about the CPU mirror.
pub(crate) fn skip(copy: u64, from: usize, title: &[u8], journal: u64) -> Vec<(usize, usize)> {
    if !on() || !super::backing::order_active() || journal == 0 {
        return Vec::new();
    }
    let mut skip = Vec::new();
    for f in super::backing::focus(from, title.len()) {
        let Some(key) = key(f) else { continue };
        let (mapping, siblings) = crate::inplace::writer_mapping(f.from, f.bytes);
        if mapping != Some((f.section, f.offset)) || siblings.len() != 7
            || !std::iter::once(f.from).chain(siblings).all(|a| crate::watch::ordered_alias_stamp(a) == Some(journal))
        {
            continue;
        }
        let start = f.from - from;
        let Some(bits) = words(&title[start..start + f.bytes]) else { continue };
        let s = state();
        let (Some(origin), Some(dst)) = (s.landed.get(&key), s.copies.get(&(key, copy))) else { continue };
        let p = &origin.pending;
        if p.sample.copy == copy { continue; }
        let first = skip.len();
        let mut from_submit = 0;
        let mut from_conditional = 0;
        for (i, &bits) in bits.iter().enumerate() {
            if !p.written[i] || bits != p.sample.bits[i] { continue; }
            let by_submit = submit_mode() && dst.submitted.as_ref().is_some_and(|s| {
                submitted_eligible(p.sample.order, origin.journal, journal, dst.upload, s[i])
            });
            let by_conditional = !by_submit && conditional_mode() && dst.possible.as_ref().is_some_and(|s| {
                submitted_eligible(p.sample.order, origin.journal, journal, dst.upload, s[i])
            });
            let by_fetch = !submit_mode() && dst.last.as_ref().zip(dst.changed.as_ref()).is_some_and(|(last, changed)| {
                last.bits[i] != bits && eligible(p.sample.order, origin.journal, journal, dst.upload, changed[i])
            });
            if by_submit || by_conditional || by_fetch {
                skip.push((start + i * 4, start + i * 4 + 4));
                from_submit += usize::from(by_submit);
                from_conditional += usize::from(by_conditional);
            }
        }
        if skip.len() != first {
            tracing::info!(copy, source = p.sample.copy, producer = p.sample.order, generation = f.generation,
                offset = format_args!("{:#x}", f.offset), journal, words = skip.len() - first, from_submit, from_conditional,
                "ordered alias relay eligible words");
        }
    }
    skip
}

#[cfg(test)]
mod tests {
    use super::{eligible, job_ranges, submitted_eligible};
    #[test]
    fn requires_an_ordered_gpu_change_and_untouched_title_bytes() {
        assert!(eligible(10, 77, 77, 9, (10, 12)));
        assert!(!eligible(10, 77, 77, 9, (9, 12))); // could predate origin
        assert!(!eligible(10, 77, 78, 9, (10, 12))); // intervening title edit
        assert!(!eligible(10, 77, 77, 11, (10, 12))); // staged upload could explain change
        assert!(!eligible(10, 77, 77, 9, (12, 12))); // no newer exact change
    }

    #[test]
    fn submitted_header_order_and_bounded_job_range() {
        assert!(submitted_eligible(10, 77, 77, 12, 12));
        assert!(!submitted_eligible(10, 77, 77, 13, 12));
        assert!(!submitted_eligible(12, 77, 77, 9, 12));
        assert!(!submitted_eligible(10, 77, 78, 9, 12));
        assert_eq!(job_ranges(0x2000_0002, 64, 1, 4096), Some((32, 448)));
        assert_eq!(job_ranges(0x2000_0002, 64, 1, 67), Some((32, 67)));
        assert_eq!(job_ranges(0x2000_0002, 64, 0, 4096), None);
        assert_eq!(job_ranges(0x2000_0002, 64, 1, 63), None);
    }
}
