//! Diagnostic-only physical provenance for one page of the 297 MiB XMem
//! section. Section-lifetime IDs follow the approach in VIctory-xmem.
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use super::suppress::{AliasSnapshot, Landing};
use super::values::MaybeHex;

const SECTION_BYTES: u64 = 297 << 20;
const PAGE: Range<u64> = 0x1ec0000..0x1ed0000;
const FOCUS: Range<u64> = 0x1ec0400..0x1ec0580;

pub fn active() -> bool {
    super::writer::backing_active()
}

pub(crate) fn order_requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GEOMETRY_ALIAS_ORDER").is_some_and(|v| v == "1"))
}

pub(crate) fn order_active() -> bool {
    order_requested() && active()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Focus {
    pub(crate) section: usize,
    pub(crate) generation: u64,
    pub(crate) offset: u64,
    pub(crate) from: usize,
    pub(crate) bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    section: usize,
    generation: u64,
    offset: u64,
    bytes: usize,
    covered: Range<usize>,
    /// Window into the original input covering the focused 384 bytes.
    sample: Range<usize>,
    live: bool,
    treatment: bool,
}

impl Clip {
    fn as_focus(&self, base: usize) -> Focus {
        Focus { section: self.section, generation: self.generation, offset: self.offset,
            from: base + self.sample.start, bytes: self.sample.len() }
    }

    fn new(section: usize, generation: u64, offset: u64, len: usize, within: usize) -> Option<Self> {
        let end = offset.saturating_add(len as u64);
        let lo = offset.max(PAGE.start);
        let hi = end.min(PAGE.end);
        if lo >= hi {
            return None;
        }
        let a = offset.max(FOCUS.start);
        let b = end.min(FOCUS.end);
        let sample = if a < b { within + (a - offset) as usize..within + (b - offset) as usize } else { 0..0 };
        let covered = within + (lo - offset) as usize..within + (hi - offset) as usize;
        Some(Self { section, generation, offset: lo, bytes: (hi - lo) as usize, covered, sample, live: false, treatment: false })
    }

    pub fn sample<'a>(&self, data: &'a [u8]) -> Option<&'a [u8]> {
        (!self.sample.is_empty()).then(|| data.get(self.sample.clone())).flatten()
    }

    pub(crate) fn read(&self, base: usize) -> Option<Vec<u8>> {
        if self.sample.is_empty() {
            return None;
        }
        super::values::read_title(base + self.sample.start, self.sample.len())
    }

    pub fn log(&self, path: &str, context: &str, before: Option<&[u8]>, after: Option<&[u8]>, input: Option<&[u8]>) {
        let signature = |sample: Option<&[u8]>| sample.map(super::writer::signature);
        tracing::info!(
            path, context, live = self.live, sample_from = self.sample.start, section = format_args!("{:#x}", self.section), generation = self.generation,
            offset = format_args!("{:#x}", self.offset), bytes = self.bytes, focus_bytes = self.sample.len(),
            before_signature = ?signature(before), after_signature = ?signature(after),
            before = %MaybeHex(before), after = %MaybeHex(after), input = %MaybeHex(input),
            "geometry backing write"
        );
    }
}

/// Lookup by the actual physical destination, including initially-unmapped pages.
pub fn section(section: usize, offset: u64, len: usize) -> Option<Clip> {
    if !active() || offset >= PAGE.end || offset.saturating_add(len as u64) <= PAGE.start {
        return None;
    }
    let generation = crate::inplace::writer_section_generation(section, Some(SECTION_BYTES))?;
    Clip::new(section, generation, offset, len, 0)
}

/// Lookup an operation through a title VA, including partially mapped ranges.
pub fn virtual_ranges(at: usize, len: usize) -> Vec<Clip> {
    if !active() || len == 0 {
        return Vec::new();
    }
    crate::inplace::writer_backing_ranges(at, len, SECTION_BYTES).into_iter()
        .filter_map(|(section, id, offset, from, n)| Clip::new(section, id, offset, n, from - at))
        .collect()
}

pub(crate) fn focus(at: usize, len: usize) -> Vec<Focus> {
    virtual_ranges(at, len).into_iter().filter(|c| !c.sample.is_empty()).map(|c| Focus {
        section: c.section,
        generation: c.generation,
        offset: c.offset + (c.sample.start - c.covered.start) as u64,
        from: at + c.sample.start,
        bytes: c.sample.len(),
    }).collect()
}

pub(crate) fn mapped(at: usize, len: usize) -> Vec<Focus> {
    crate::inplace::writer_backing_ranges(at, len, SECTION_BYTES).into_iter()
        .map(|(section, generation, offset, from, bytes)| Focus { section, generation, offset, from, bytes })
        .collect()
}

pub(crate) fn live_focus(at: usize, len: usize) -> impl Iterator<Item = Focus> {
    let parts = if super::live::active() { mapped(at, len) } else { Vec::new() };
    parts.into_iter().flat_map(super::live::intersect)
}

pub(crate) fn treatment_focus(at: usize, len: usize) -> impl Iterator<Item = Focus> {
    let parts = if super::suppress::active() { mapped(at, len) } else { Vec::new() };
    parts.into_iter().flat_map(super::live::intersect)
}

fn observed_ranges(at: usize, len: usize) -> Vec<Clip> {
    let mut clips = virtual_ranges(at, len);
    clips.extend(live_focus(at, len).map(|p| (p, false)).chain(treatment_focus(at, len).map(|p| (p, true))).map(|(p, treatment)| {
        let sample = p.from - at..p.from - at + p.bytes;
        Clip { section: p.section, generation: p.generation, offset: p.offset, bytes: p.bytes,
            covered: sample.clone(), sample, live: !treatment, treatment }
    }));
    clips
}

pub(crate) fn observing(at: usize, len: usize) -> bool {
    !virtual_ranges(at, len).is_empty() || live_focus(at, len).next().is_some() || treatment_focus(at, len).next().is_some()
}

pub(crate) struct Observation {
    clips: Vec<(Clip, Option<Vec<u8>>, Option<Result<Arc<AliasSnapshot>, Landing>>)>,
    title: usize,
    actual: usize,
    len: usize,
}

impl Observation {
    pub(crate) fn before(title: usize, actual: usize, len: usize) -> Self {
        let clips = observed_ranges(title, len).into_iter().map(|clip| {
            let stamp = clip.treatment.then(|| super::suppress::alias_snapshot(clip.as_focus(title)).map(Arc::new));
            let before = clip.read(actual);
            (clip, before, stamp)
        }).collect();
        Self { clips, title, actual, len }
    }

    pub(crate) fn finish(self, path: &str, context: impl FnOnce() -> String, input: Option<usize>) {
        if self.clips.is_empty() {
            return;
        }
        let context = context();
        if self.clips.iter().all(|(c, _, _)| c.treatment) {
            return;
        }
        let after = observed_ranges(self.title, self.len);
        for (clip, before, _) in self.clips {
            if clip.treatment {
                continue;
            }
            let same_mapping = after.contains(&clip);
            let final_bytes = same_mapping.then(|| clip.read(self.actual)).flatten();
            let input = input.and_then(|src| clip.read(src));
            clip.log(path, &format!("{context} title={:#x} actual={:#x} mapping_same={same_mapping}", self.title, self.actual),
                before.as_deref(), final_bytes.as_deref(), input.as_deref());
        }
    }

    pub(crate) fn relay_words(&self, copy: u64, fetched_after: u64, incoming: usize) -> Vec<super::order::Pending> {
        if self.clips.is_empty() || !super::order::on() {
            return Vec::new();
        }
        let current = virtual_ranges(self.title, self.len);
        self.clips.iter().filter_map(|(c, before, _)| {
            if c.live || c.treatment || !current.contains(c) || c.sample.len() != 384 {
                return None;
            }
            let f = Focus { section: c.section, generation: c.generation, from: self.title + c.sample.start, offset: FOCUS.start, bytes: 384 };
            let after = c.read(self.actual)?;
            let fetched = c.read(incoming)?;
            super::order::landed(f, copy, fetched_after, before.as_deref()?, &after, &fetched)
        }).collect()
    }

    pub(crate) fn treatment_lands(&self, copy: u64, order: u64, incoming: usize) -> Vec<super::suppress::Pending> {
        use super::suppress::{alias_snapshot, landing};
        self.clips.iter().filter(|(c, _, _)| c.treatment).flat_map(|(c, before, prior)| {
            let f = c.as_focus(self.title);
            if !mapped(f.from, f.bytes).contains(&f) {
                landing(Landing::Mapping, f.bytes / 4);
                return Vec::new();
            }
            let prior = match prior {
                Some(Ok(prior)) => prior,
                Some(Err(reason)) => { landing(*reason, f.bytes / 4); return Vec::new(); }
                None => return Vec::new(),
            };
            if prior.unequal() {
                landing(Landing::Unequal, f.bytes / 4);
            }
            match alias_snapshot(f) {
                Ok(current) if current == **prior => {}
                Ok(_) => { landing(Landing::Changed, f.bytes / 4); return Vec::new(); }
                Err(reason) => { landing(reason, f.bytes / 4); return Vec::new(); }
            }
            let (Some(before), Some(after), Some(input)) = (before, c.read(self.actual), c.read(incoming)) else {
                landing(Landing::Provenance, f.bytes / 4);
                return Vec::new();
            };
            super::suppress::landed(f, copy, order, before, &after, &input, Arc::clone(prior))
        }).collect()
    }
}

pub(crate) fn dirty(copy: u64, preparing: u64, from: usize, title: &[u8], shadow: &[u8], runs: &[(usize, usize)]) {
    for clip in virtual_ranges(from, title.len()) {
        let hit = |range: &Range<usize>| runs.iter().any(|&(a, n)| a < range.end && range.start < a + n);
        if hit(&clip.covered) {
            let focus_queued = !clip.sample.is_empty() && hit(&clip.sample);
            clip.log("merge-under-writes queued",
                &format!("copy={copy} preparing={preparing} title_va={from:#x} focus_queued={focus_queued}"),
                clip.sample(shadow), clip.sample(title), None);
        }
    }
    if super::live::active() {
        for &(a, n) in runs {
            for f in live_focus(from + a, n) {
                let r = f.from - from..f.from - from + f.bytes;
                tracing::info!(
                    copy, preparing, from = f.from, section = f.section, generation = f.generation, offset = f.offset,
                    title = %super::values::Hex(&title[r.clone()]), shadow = %super::values::Hex(&shadow[r]),
                    "geometry live merge queued"
                );
            }
        }
    }
}
