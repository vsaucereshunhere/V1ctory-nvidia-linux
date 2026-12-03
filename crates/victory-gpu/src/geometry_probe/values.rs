//! Exact values for a bounded prefix of sampled skinning jobs, on demand.
use std::sync::{Mutex, OnceLock};

pub(super) const WORDS: usize = 4096;
const MAX_RANGES: usize = 576;
type Span = (usize, usize);
static JOBS: Mutex<Vec<(u64, u64, Span)>> = Mutex::new(Vec::new());

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    super::live::enabled() || *ON.get_or_init(|| std::env::var_os("VICTORY_GEOMETRY_VALUES").is_some_and(|v| v == "1"))
}

pub(super) fn reset() {
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

pub(super) fn track(copy: u64, from: usize, bytes: usize) {
    if bytes < 4 {
        return;
    }
    let span = (from, from + (bytes & !3));
    let frame = crate::frame::current();
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    jobs.retain(|&(at, _, _)| at.saturating_add(6) >= frame);
    jobs.retain(|&(_, id, range)| id != copy || range != span);
    if jobs.len() == MAX_RANGES {
        jobs.remove(0);
    }
    jobs.push((frame, copy, span));
}

/// Absolute, nonoverlapping job ranges for this card copy.
pub(crate) fn ranges(copy: u64) -> Vec<Span> {
    if !enabled() || !crate::draw::GeometryJob::armed() {
        return Vec::new();
    }
    let frame = crate::frame::current();
    let jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let mut ranges: Vec<_> = jobs.iter().filter_map(|&(at, id, span)| (id == copy && at.saturating_add(6) >= frame).then_some(span)).collect();
    drop(jobs);
    ranges.sort_unstable();
    let mut out: Vec<Span> = Vec::new();
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

pub(crate) fn intersect(ranges: &[Span], from: usize, to: usize) -> impl Iterator<Item = Span> + '_ {
    let i = ranges.partition_point(|&(_, b)| b <= from);
    ranges[i..].iter().take_while(move |&&(a, _)| a < to).map(move |&(a, b)| (a.max(from), b.min(to)))
}

/// Keep even unaligned writes exact; the analyzer reconstructs little-endian words.
pub(crate) struct Hex<'a>(pub(crate) &'a [u8]);

impl std::fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

pub(crate) fn read_title(from: usize, len: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0; len];
    crate::host::read_into(from as *const u8, &mut bytes).then_some(bytes)
}

pub(crate) struct MaybeHex<'a>(pub(crate) Option<&'a [u8]>);

impl std::fmt::Display for MaybeHex<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(bytes) => Hex(bytes).fmt(f),
            None => f.write_str("-"),
        }
    }
}

pub(crate) fn queued(kind: &str, preparing: u64, copy: u64, from: usize, title: &[u8], held: &[u8], runs: impl Iterator<Item = Span>) {
    let ranges = ranges(copy);
    for (a, b) in runs {
        for (lo, hi) in intersect(&ranges, from + a, from + b) {
            let r = lo - from..hi - from;
            tracing::info!(
                kind, preparing, copy, from = lo, title = %Hex(&title[r.clone()]), shadow = %Hex(&held[r]),
                "geometry value queued"
            );
        }
    }
}

pub(crate) struct Landing {
    from: usize,
    title: Option<Vec<u8>>,
    shadow: Vec<u8>,
    fetched: Vec<u8>,
}

impl Landing {
    pub(crate) fn before(ranges: &[Span], from: usize, held: &[u8], fetched: &[u8]) -> Vec<Self> {
        intersect(ranges, from, from + held.len())
            .flat_map(|(lo, hi)| (lo..hi).step_by(4096).map(move |at| (at, (at + 4096).min(hi))))
            .map(|(lo, hi)| {
                let span = lo - from..hi - from;
                Self {
                    from: lo,
                    title: read_title(lo, hi - lo),
                    shadow: held[span.clone()].to_vec(),
                    fetched: fetched[span].to_vec(),
                }
            })
            .collect()
    }

    pub(crate) fn after(self, copy: u64, preparing: u64, fetched_after: u64, from: usize, held: &[u8], accepted: &[Span]) {
        let n = self.shadow.len();
        let offset = self.from - from;
        let title_after = read_title(self.from, n);
        let shadow_after = &held[offset..offset + n];
        // A coalesced relay piece can exclude dirty or newer uploaded bytes.
        let accepted: Vec<_> = intersect(accepted, offset, offset + n)
            .map(|(lo, hi)| (lo - offset, hi - offset))
            .collect();
        tracing::info!(
            copy, preparing, fetched_after, from = self.from, ?accepted, fetched = %Hex(&self.fetched),
            title_before = %MaybeHex(self.title.as_deref()), shadow_before = %Hex(&self.shadow),
            title_after = %MaybeHex(title_after.as_deref()), shadow_after = %Hex(shadow_after),
            "geometry value landing"
        );
    }
}
