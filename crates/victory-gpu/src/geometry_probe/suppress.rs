//! Bounded submission-order treatment, independent of GPU value snapshots.
//! Guaranteed header stores by default; a separate switch tests decoded
//! conditional position coverage. A bound UAV alone is never sufficient.
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use super::backing::Focus;

type Key = (usize, u64, u64);
const PROOF_LIMIT: usize = 262144;
const RANGE_LIMIT: usize = 2048;
const UPLOAD_LIMIT: usize = 32768;
const AGE: u64 = 4;
static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static BYTES: AtomicU64 = AtomicU64::new(0);
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static LAND: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(super) enum Landing {
    Mapping,
    Missing,
    Beside,
    LightOff,
    Unequal,
    Changed,
    AliasCount,
    Provenance,
    Verified,
    Published,
}

pub(super) fn landing(reason: Landing, words: usize) {
    LAND[reason as usize].fetch_add(words as u64, Relaxed);
}

#[derive(Debug, PartialEq, Eq)]
#[repr(usize)]
enum Gate {
    Mapping,
    Coverage,
    Provenance,
    Order,
    Journal,
    Upload,
    Eligible,
    Budget,
}

#[derive(Default)]
struct State {
    words: HashMap<Key, Word>,
    ranges: HashMap<u64, VecDeque<Target>>,
    uploads: HashMap<u64, VecDeque<Upload>>,
    forgot_upload: u64,
    uploads_len: usize,
    ranges_len: usize,
    pruned_frame: u64,
}

struct Target {
    f: Focus,
    frame: u64,
    order: u64,
}

struct Upload {
    from: usize,
    to: usize,
    order: u64,
}

#[derive(Default)]
struct Word {
    frame: u64,
    verified: Option<Origin>,
    landed: Option<(Origin, u64, Arc<AliasSnapshot>)>,
}

#[derive(Clone, Copy)]
struct Origin {
    copy: u64,
    order: u64,
    bits: [u8; 4],
}

pub(crate) struct Pending(Key, Origin, usize, Arc<AliasSnapshot>);

#[derive(Debug, PartialEq, Eq)]
pub(super) struct AliasSnapshot(Vec<(usize, u64)>);

pub(super) fn alias_snapshot(f: Focus) -> Result<AliasSnapshot, Landing> {
    let (mapping, siblings) = crate::inplace::writer_mapping(f.from, f.bytes);
    if mapping != Some((f.section, f.offset)) {
        return Err(Landing::Mapping);
    }
    let mut blocks: Vec<_> = std::iter::once(f.from).chain(siblings)
        .map(|a| a / crate::watch::PAGE).collect();
    blocks.sort_unstable();
    blocks.dedup();
    if blocks.len() < 2 {
        return Err(Landing::AliasCount);
    }
    let stamps = blocks.into_iter().map(|block| {
        use crate::watch::AliasStampError;
        match crate::watch::alias_stamp(block * crate::watch::PAGE) {
            Ok(stamp) => Ok((block, stamp)),
            Err(AliasStampError::Missing) => Err(Landing::Missing),
            Err(AliasStampError::Beside) => Err(Landing::Beside),
            Err(AliasStampError::LightOff) => Err(Landing::LightOff),
        }
    }).collect::<Result<Vec<_>, _>>()?;
    Ok(AliasSnapshot(stamps))
}

impl AliasSnapshot {
    /// Different *initial* stamps are allowed, never a missing stamp.
    pub(super) fn unequal(&self) -> bool {
        self.0.iter().any(|&(_, stamp)| stamp != self.0[0].1)
    }

    fn same_blocks(&self, other: &Self) -> bool {
        self.0.iter().map(|&(block, _)| block).eq(other.0.iter().map(|&(block, _)| block))
    }

    fn published_as(&self, previous: &Self, journal: u64) -> bool {
        journal != 0 && self.same_blocks(previous) && self.0.iter().all(|&(_, stamp)| stamp == journal)
    }

    fn before_note(&self, before: &HashMap<usize, u64>) -> bool {
        self.0.iter().all(|&(block, stamp)| before.get(&block) == Some(&stamp))
    }
}

impl Pending {
    pub(crate) fn still_guarded(&self) -> bool {
        let (section, generation, offset) = self.0;
        let f = Focus { section, generation, offset, from: self.2, bytes: 4 };
        if !super::backing::mapped(f.from, f.bytes).contains(&f) {
            landing(Landing::Mapping, 1);
            return false;
        }
        match alias_snapshot(f) {
            Ok(current) if current == *self.3 => true,
            Ok(_) => { landing(Landing::Changed, 1); false }
            Err(reason) => { landing(reason, 1); false }
        }
    }
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SUPPRESS_STALE_ALIAS_RELAY").is_some_and(|v| v == "1"))
}

pub(crate) fn active() -> bool {
    enabled() && crate::draw::GeometryJob::armed()
}

pub(super) fn positions() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SUPPRESS_STALE_ALIAS_POSITIONS").is_some_and(|v| v == "1"))
}

pub(super) fn reset() {
    *state() = State::default();
}

fn keys(f: Focus) -> impl Iterator<Item = (usize, Key)> {
    let first = (4 - (f.offset % 4) as usize) % 4;
    (first..f.bytes.saturating_sub(3)).step_by(4)
        .map(move |i| (i, (f.section, f.generation, f.offset + i as u64)))
}

pub(super) fn submitted(copy: u64, from: usize, bytes: usize, order: u64) {
    let parts = super::backing::mapped(from, bytes);
    let frame = crate::frame::current();
    let mut s = state();
    if s.pruned_frame != frame {
        s.pruned_frame = frame;
        s.words.retain(|_, w| w.frame.saturating_add(AGE) >= frame);
        s.ranges.retain(|_, targets| {
            targets.retain(|t| t.frame.saturating_add(AGE) >= frame);
            !targets.is_empty()
        });
        s.ranges_len = s.ranges.values().map(VecDeque::len).sum();
        let oldest = s.ranges.values().flat_map(|targets| targets.iter()).map(|t| t.order).min().unwrap_or(order);
        s.uploads.retain(|_, uploads| {
            uploads.retain(|u| u.order > oldest);
            !uploads.is_empty()
        });
        s.uploads_len = s.uploads.values().map(VecDeque::len).sum();
    }
    for f in parts {
        if let Some(target) = s.ranges.entry(copy).or_default().iter_mut().find(|t| t.f == f) {
            target.frame = frame;
            target.order = target.order.max(order);
        } else if s.ranges_len == RANGE_LIMIT {
            COUNTS[Gate::Budget as usize].fetch_add(f.bytes.div_ceil(4) as u64, Relaxed);
            continue;
        } else {
            s.ranges.entry(copy).or_default().push_back(Target { f, frame, order });
            s.ranges_len += 1;
        }
        super::live::track(f, frame);
    }
}

pub(crate) fn verified(f: Focus, copy: u64, order: u64, bytes: &[u8]) {
    let frame = crate::frame::current();
    let mut s = state();
    for (i, key) in keys(f) {
        if s.words.len() == PROOF_LIMIT && !s.words.contains_key(&key) {
            COUNTS[Gate::Budget as usize].fetch_add(1, Relaxed);
            continue;
        }
        let w = s.words.entry(key).or_default();
        w.frame = frame;
        w.verified = Some(Origin { copy, order, bits: bytes[i..i + 4].try_into().unwrap() });
    }
    landing(Landing::Verified, keys(f).count());
}

pub(super) fn landed(
    f: Focus, copy: u64, order: u64, before: &[u8], after: &[u8], input: &[u8], prior: Arc<AliasSnapshot>,
) -> Vec<Pending> {
    let s = state();
    let mut unverified = 0;
    let out = keys(f).filter_map(|(i, key)| {
        let r = i..i + 4;
        if input[r.clone()] != after[r.clone()] || before[r.clone()] == after[r.clone()] {
            return None;
        }
        let origin = s.words.get(&key).and_then(|w| w.verified).filter(|o| {
            o.copy == copy && o.order == order && o.bits == input[r]
        });
        unverified += usize::from(origin.is_none());
        origin.map(|o| Pending(key, o, f.from + i, Arc::clone(&prior)))
    }).collect();
    landing(Landing::Provenance, unverified);
    out
}

pub(crate) fn publish(lands: impl Iterator<Item = Pending>, journal: u64, previous: &[(usize, u64)]) {
    let mut first = HashMap::new();
    for &(block, stamp) in previous {
        first.entry(block).or_insert(stamp);
    }
    let mut s = state();
    let (mut rejected, mut published) = (0, 0);
    for Pending(key, origin, _, prior) in lands {
        if !prior.before_note(&first) {
            rejected += 1;
        } else if let Some(w) = s.words.get_mut(&key) && w.landed.as_ref().is_none_or(|(_, last, _)| *last <= journal) {
            w.landed = Some((origin, journal, prior));
            published += 1;
        }
    }
    landing(Landing::Changed, rejected);
    landing(Landing::Published, published);
}

pub(crate) fn uploaded(copy: u64, from: usize, ranges: &[(usize, usize)], order: u64) {
    if ranges.is_empty() {
        return;
    }
    let mut s = state();
    if !s.ranges.contains_key(&copy) {
        return;
    }
    if order == 0 {
        s.forgot_upload = u64::MAX;
        return;
    }
    if s.uploads_len.saturating_add(ranges.len()) > UPLOAD_LIMIT {
        // Can't prove that an older target survived uploads that were not retained.
        s.forgot_upload = s.forgot_upload.max(order);
        s.uploads.clear();
        s.uploads_len = 0;
        return;
    }
    for &(a, b) in ranges {
        s.uploads.entry(copy).or_default().push_back(Upload { from: from + a, to: from + b, order });
    }
    s.uploads_len += ranges.len();
}

/// Requires stable backing with at least two aliases and a fully published
/// journal on all of them. No title or mirror writes.
pub(crate) fn skip(copy: u64, from: usize, title: &[u8], runs: &[(usize, usize)], journal: u64) -> Vec<(usize, usize)> {
    let s = state();
    let Some(targets) = s.ranges.get(&copy) else {
        return Vec::new();
    };
    let frame = crate::frame::current();
    let covering: Vec<_> = targets.iter().filter(|t| t.frame.saturating_add(AGE) >= frame
        && t.f.from < from + title.len() && from < t.f.from + t.f.bytes).map(|t| (t.f, t.order)).collect();
    // Resolve mappings/journals without holding the state mutex. The state
    // contains copied metadata, not references to mutable title memory.
    drop(s);
    if covering.is_empty() {
        COUNTS[Gate::Coverage as usize].fetch_add(runs.iter().map(|&(_, n)| n as u64 / 4).sum::<u64>(), Relaxed);
        return Vec::new();
    }
    let mapped: Vec<_> = super::backing::mapped(from, title.len()).into_iter()
        .map(|f| (f, alias_snapshot(f).ok())).collect();
    let mut counts = [0u64; 8];
    let mut out = Vec::new();
    let s = state();
    let uploads = s.uploads.get(&copy);
    for &(a, n) in runs {
        let first = a + (4 - (from + a) % 4) % 4;
        for at in (first..(a + n).saturating_sub(3)).step_by(4) {
            let va = from + at;
            let gate = if let Some((f, guarded)) = mapped.iter().find(|(f, _)| f.from <= va && va + 4 <= f.from + f.bytes) {
                let offset = f.offset + (va - f.from) as u64;
                let key = (f.section, f.generation, offset);
                let candidates = covering.iter().filter(|(t, _)| t.from <= va && va + 4 <= t.from + t.bytes);
                let mut covered = false;
                let order = candidates.filter_map(|(t, order)| {
                    covered = true;
                    ((t.section, t.generation, t.offset + (va - t.from) as u64) == key).then_some(*order)
                }).max();
                match order {
                    None if covered => Gate::Mapping,
                    None => Gate::Coverage,
                    Some(store) => match s.words.get(&key).and_then(|w| w.landed.as_ref()) {
                        Some((origin, published, prior)) if origin.copy != copy && origin.bits == title[at..at + 4] => {
                            let guarded = guarded.as_ref().filter(|current| current.published_as(prior, journal)).map(|_| journal);
                            final_gate(origin.order, store, *published, journal, guarded, || {
                                store < s.forgot_upload || uploads.is_some_and(|u| u.iter().any(|u| {
                                    u.order > store && u.from < va + 4 && va < u.to
                                }))
                            })
                        }
                        _ => Gate::Provenance,
                    },
                }
            } else {
                Gate::Mapping
            };
            if matches!(gate, Gate::Eligible) {
                out.push((at, at + 4));
            }
            counts[gate as usize] += 1;
        }
    }
    drop(s);
    for (total, n) in COUNTS.iter().zip(counts) {
        if n != 0 {
            total.fetch_add(n, Relaxed);
        }
    }
    out
}

fn final_gate(origin: u64, store: u64, published: u64, current: u64, guarded: Option<u64>, overwritten: impl FnOnce() -> bool) -> Gate {
    if origin >= store {
        Gate::Order
    } else if guarded != Some(current) || published != current || current == 0 {
        Gate::Journal
    } else if overwritten() {
        Gate::Upload
    } else {
        Gate::Eligible
    }
}

pub(crate) fn count(bytes: usize) {
    BYTES.fetch_add(bytes as u64, Relaxed);
}

pub(crate) fn present() {
    if enabled() {
        let bytes = BYTES.swap(0, Relaxed);
        let [mapping, coverage, provenance, order, journal, upload, eligible, budget] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
        let [land_mapping, land_missing, land_beside, land_lightoff, land_unequal, land_changed,
            land_alias_count, land_provenance, verified, published] = LAND.each_ref().map(|c| c.swap(0, Relaxed));
        if active() || bytes != 0 {
            tracing::info!(frame = crate::frame::current(), positions = positions(), words = bytes / 4, bytes,
                mapping, coverage, provenance, order, journal, upload, eligible, budget,
                land_mapping, land_missing, land_beside, land_lightoff, land_unequal, land_changed,
                land_alias_count, land_provenance, verified, published, "stale alias relay suppression frame");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use super::{AliasSnapshot, Gate, final_gate};

    #[test]
    fn permits_distinct_pre_landing_stamps_only_if_every_alias_stayed_unchanged() {
        let before = AliasSnapshot(vec![(13, 5), (21, 7), (34, 5)]);
        assert!(before.unequal());
        assert!(before.before_note(&HashMap::from([(13, 5), (21, 7), (34, 5)])));
        assert!(!before.before_note(&HashMap::from([(13, 5), (21, 8), (34, 5)])));
        assert!(!before.before_note(&HashMap::from([(13, 5), (21, 7)])));

        let published = AliasSnapshot(vec![(13, 9), (21, 9), (34, 9)]);
        assert!(published.published_as(&before, 9));
        assert!(!AliasSnapshot(vec![(13, 9), (21, 10), (34, 9)]).published_as(&before, 9));
        assert!(!AliasSnapshot(vec![(13, 9), (21, 9)]).published_as(&before, 9));
        assert!(!AliasSnapshot(vec![(13, 9), (21, 9), (35, 9)]).published_as(&before, 9));
    }

    #[test]
    fn only_older_sibling_with_unchanged_published_journal() {
        assert_eq!(final_gate(5, 6, 9, 9, Some(9), || false), Gate::Eligible);
        assert_eq!(final_gate(6, 6, 9, 9, Some(9), || false), Gate::Order);
        assert_eq!(final_gate(5, 6, 9, 10, Some(10), || false), Gate::Journal);
        assert_eq!(final_gate(5, 6, 9, 9, None, || false), Gate::Journal);
        assert_eq!(final_gate(5, 6, 0, 0, Some(0), || false), Gate::Journal);
        assert_eq!(final_gate(5, 6, 9, 9, Some(9), || true), Gate::Upload);
    }
}
