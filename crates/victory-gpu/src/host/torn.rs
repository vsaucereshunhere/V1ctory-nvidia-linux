//! Pieces of card copies that came down while a later flight was writing
//! them (`VICTORY_FETCH_CHECK`, with `VICTORY_RELAY_COPY`).
//!
//! On the copy queue a fetch runs beside later submissions (`relay_copy`),
//! so what comes down of a piece may be what it held in the middle of one:
//! a counter cleared and not counted up again, a list half filled. Such
//! bytes went into title memory and the copy's CPU side, to be put right by
//! that submission's own landing, which fetches what its compare flagged.
//! But the compare flags a piece only if it is not, at the submission's end,
//! what it was at the end of the one before. A piece cleared and filled
//! again with the same is not flagged, is not fetched, and the CPU's side
//! keeps the bytes from in between: until they go up with a refresh of
//! their 64 KiB, over the right ones.
//!
//! So the compare gives each piece's hash with its flag, and what came down
//! is hashed here too. The same hash: it is what the flight ended with. Not
//! the same: the piece is suspect (another flight was at it, or the title's
//! bytes went up to it meanwhile), and the next flight that may write it
//! fetches it whatever its compare says, until a fetch is found whole.
//!
//! What it costs: pieces are fetched whole where a flight declared a part
//! of one, and 64 KiB of what came down are hashed (some 4 us) just before
//! they are merged, on the thread that merges them (`crate::land`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicU8;

use super::*;

/// `VICTORY_FETCH_CHECK=1`; off by default until a run has shown how often a
/// piece is caught (the frame-rate line says so) and what the hashes cost
/// (3-4 ms for 96 MB beside the merge, spread over the threads that land).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FETCH_CHECK").is_some_and(|v| v == "1"))
}

/// A piece: its copy's number, and the piece.
pub(super) type Piece = (u64, u32);

/// Since the last frame-rate line: pieces fetched and hashed, those found
/// suspect, and those fetched because an earlier fetch was.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The pieces whose last fetch was not what a flight ended with.
#[derive(Default)]
pub(super) struct Suspects(HashSet<Piece>);

impl Suspects {
    /// Whether a flight that may write `piece` fetches it, its compare
    /// having flagged it or not.
    pub(super) fn wanted(&self, piece: Piece, flagged: bool) -> bool {
        flagged || (!self.0.is_empty() && self.0.contains(&piece))
    }

    /// `piece` was fetched; `same`: it was what the last of the flights
    /// landed ended with.
    pub(super) fn fetched(&mut self, piece: Piece, same: bool) {
        STATS[0].fetch_add(1, Ordering::Relaxed);
        if same {
            if self.0.remove(&piece) {
                STATS[2].fetch_add(1, Ordering::Relaxed);
            }
        } else {
            self.0.insert(piece);
            STATS[1].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// What is landed: its copy, its offsets from and to, and where it comes
/// down.
pub(super) type Landed = (std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64);

/// The pieces of a landing's fetch, whole, and what is known of them.
pub(super) struct Check {
    /// What is copied down: whole pieces, as the compare hashes them.
    pub(super) copies: Vec<Landed>,
    /// The bytes of them.
    pub(super) total: u64,
    /// Of each: the piece, and the hash the last flight that may have
    /// written it ended with.
    of: Vec<(Piece, Option<u32>)>,
    /// Of what is landed, the piece (in `copies`) it is of.
    within: Vec<usize>,
    /// Of each piece: 0 not looked at yet, 1 as that flight ended with, 2
    /// not so.
    found: Vec<AtomicU8>,
}

impl Check {
    /// For `landed`, parts of pieces that `plans` may have written, whose
    /// compares' results are in `differs`: the parts are given their places
    /// in the pieces that come down.
    pub(super) fn new<'a>(plans: impl Iterator<Item = &'a CardPlan>, differs: &[u32], landed: &mut [Landed]) -> Check {
        let mut index: HashMap<Piece, usize> = HashMap::new();
        let (mut copies, mut of, mut within, mut total) = (Vec::new(), Vec::new(), Vec::new(), 0u64);
        for (shadow, lo, _, at) in landed {
            let number = shadow.card_piece_of(*lo);
            let piece = (shadow.id(), number);
            let i = *index.entry(piece).or_insert_with(|| {
                let (from, to) = shadow.card_hashed(number);
                copies.push((shadow.clone(), from, to, total));
                of.push((piece, None));
                total += (to - from) as u64;
                copies.len() - 1
            });
            *at = copies[i].3 + (*lo - copies[i].1) as u64;
            within.push(i);
        }
        // (The last flight's stands.)
        for r in plans.flat_map(|plan| &plan.ranges).filter(|r| r.compared && !r.picked) {
            for p in 0..r.span.pieces {
                if let Some(&i) = index.get(&(r.shadow.id(), r.span.first + p))
                    && let Some(&d) = differs.get((r.at + p) as usize)
                {
                    of[i].1 = Some(folded(d));
                }
            }
        }
        let found = of.iter().map(|_| AtomicU8::new(0)).collect();
        Check { copies, total, of, within, found }
    }

    /// Looks at the piece that part `i` of what is landed is of, if none of
    /// its parts was looked at: on the thread that lands it, just before, so
    /// that its bytes are near.
    ///
    /// # Safety
    /// What was fetched is at `data`, and stays as it is during the call.
    pub(super) unsafe fn look(&self, i: usize, data: usize) {
        let i = self.within[i];
        if self.found[i].load(Ordering::Relaxed) != 0 {
            return;
        }
        let Some(hash) = self.of[i].1 else {
            return;
        };
        let (_, from, to, at) = &self.copies[i];
        // SAFETY: the caller's.
        let bytes = unsafe { std::slice::from_raw_parts((data + *at as usize) as *const u8, to - from) };
        self.found[i].store(if self::hash(bytes) == hash { 1 } else { 2 }, Ordering::Relaxed);
    }

    /// All is landed: what was found is kept for later flights.
    pub(super) fn done(&self, suspects: &mut Suspects) {
        for ((piece, _), found) in self.of.iter().zip(&self.found) {
            match found.load(Ordering::Relaxed) {
                // Not compared on the card: fetched by every flight.
                0 => {}
                found => suspects.fetched(*piece, found == 1),
            }
        }
    }
}

/// Of a result of the compare: whether the piece differs.
pub(super) fn flagged(result: u32) -> bool {
    result & 1 != 0
}

/// Of a result of the compare: the piece's hash, 31 bits of it.
pub(super) fn folded(result: u32) -> u32 {
    result >> 1
}

/// A diagnostic stamp captured when the compare is prepared, not inferred
/// later from whichever virtual mapping happens to exist at landing.
#[cfg(feature = "diagnostics")]
pub(super) struct AliasCompare {
    copy: u64,
    focus: crate::geometry_probe::backing::Focus,
    piece: u32,
    result: Option<usize>,
    picked: bool,
    submission: u64,
    sent_as: u64,
    live: bool,
}

#[cfg(feature = "diagnostics")]
pub(super) fn alias_compares(ranges: &[CardRange], submission: u64, sent_as: u64) -> Vec<AliasCompare> {
    use crate::geometry_probe::backing::{focus, live_focus, treatment_focus};
    let mut out = Vec::new();
    for r in ranges {
        let base = r.shadow.span().0 as usize;
        let (a, b) = r.declared;
        let len = b.saturating_sub(a);
        for (focus, live) in focus(a, len).into_iter().map(|f| (f, false))
            .chain(live_focus(a, len).chain(treatment_focus(a, len)).map(|f| (f, true)))
        {
            let Some(mut at) = focus.from.checked_sub(base) else { continue };
            let end = at + focus.bytes;
            while at < end {
                let piece = r.shadow.card_piece_of(at);
                let stop = r.shadow.card_hashed(piece).1.min(end);
                if stop <= at {
                    break;
                }
                if let Some(i) = piece.checked_sub(r.span.first).filter(|&i| i < r.span.pieces) {
                    let from = base + at;
                    let focus = crate::geometry_probe::backing::Focus {
                        from, offset: focus.offset + (from - focus.from) as u64, bytes: stop - at, ..focus
                    };
                    let result = r.compared.then_some((r.at + i) as usize);
                    out.push(AliasCompare { copy: r.shadow.id(), focus, piece, result, picked: r.picked, submission, sent_as, live });
                }
                at = stop;
            }
        }
    }
    out
}

#[cfg(feature = "diagnostics")]
pub(super) fn alias_results(plans: &[(&CardPlan, u64)], differs: &[u32]) {
    for (plan, fence) in plans {
        for s in &plan.alias_compares {
            if s.live {
                continue;
            }
            let value = s.result.and_then(|i| differs.get(i)).copied();
            tracing::info!(
                submission = s.submission, sent_as = s.sent_as, fence, copy = s.copy, piece = s.piece, picked = s.picked,
                section = format_args!("{:#x}", s.focus.section), generation = s.focus.generation,
                offset = format_args!("{:#x}", s.focus.offset), focus_va = format_args!("{:#x}", s.focus.from),
                focus_bytes = s.focus.bytes, changed = ?value.map(flagged), hash = ?value.map(folded),
                "geometry alias end-of-flight compare"
            );
        }
    }
}

/// State of the already fetched bytes; don't widen the fetch or retry it.
/// A side queue's `after` is a lower bound, not a producer timestamp.
#[cfg(feature = "diagnostics")]
pub(super) unsafe fn alias_fetch(
    plans: &[(&CardPlan, u64)], differs: &[u32], pieces: &[Landed], data: usize, after: u64, side_queue: bool,
) {
    use crate::geometry_probe::{backing::focus, writer::signature};
    for (shadow, lo, hi, dst) in pieces {
        let base = shadow.span().0 as usize;
        // SAFETY: the caller holds the completed fetch mapping.
        let fetched = unsafe { std::slice::from_raw_parts((data + *dst as usize) as *const u8, hi - lo) };
        let live = crate::geometry_probe::live::active();
        let treatment = crate::geometry_probe::suppress::active();
        if live || treatment {
            let piece = shadow.card_piece_of(*lo);
            if shadow.card_hashed(piece) == (*lo, *hi) {
                let copy = shadow.id();
                let mut actual = None;
                for s in plans.iter().flat_map(|(p, _)| &p.alias_compares)
                    .filter(|s| s.live && !s.picked && s.copy == copy && s.piece == piece && s.sent_as == after)
                {
                    let Some(value) = s.result.and_then(|i| differs.get(i)).copied() else { continue };
                    if *actual.get_or_insert_with(|| hash(fetched)) != folded(value) {
                        continue;
                    }
                    let f = s.focus;
                    if !crate::geometry_probe::backing::mapped(f.from, f.bytes).contains(&f) {
                        continue;
                    }
                    let start = f.from - base - lo;
                    let raw = &fetched[start..start + f.bytes];
                    if treatment {
                        crate::geometry_probe::suppress::verified(f, copy, s.sent_as, raw);
                    }
                    if live {
                        tracing::info!(
                            submission = s.submission, sent_as = s.sent_as, copy, side_queue, changed_piece = flagged(value),
                            section = f.section, generation = f.generation, offset = f.offset, from = f.from,
                            data = %crate::geometry_probe::values::Hex(raw), "geometry live verified fetch"
                        );
                    }
                }
            }
        }
        for f in focus(base + *lo, hi - lo) {
            let piece = shadow.card_piece_of(f.from - base);
            let copy = shadow.id();
            let same_backing = |s: &&AliasCompare| {
                !s.live && s.copy == copy && s.piece == piece && !s.picked
                    && s.focus.section == f.section && s.focus.generation == f.generation
                    && s.focus.offset < f.offset + f.bytes as u64 && f.offset < s.focus.offset + s.focus.bytes as u64
            };
            let compare = plans.iter().flat_map(|(p, _)| &p.alias_compares).filter(same_backing).next_back();
            let full_compare = shadow.card_hashed(piece) == (*lo, *hi);
            let expected = compare.and_then(|s| s.result).and_then(|i| differs.get(i)).copied().map(folded);
            let raw = &fetched[f.from - base - lo..f.from - base - lo + f.bytes];
            let fetched_hash = full_compare.then(|| hash(fetched));
            if let Some(s) = compare && s.sent_as == after && expected.is_some() && expected == fetched_hash {
                crate::geometry_probe::order::sampled(f, copy, s.sent_as, raw);
            }
            tracing::info!(
                copy, piece, fetched_after = after, side_queue, compared_submission = ?compare.map(|s| s.submission),
                compared_after = ?compare.map(|s| s.sent_as), ?expected, ?fetched_hash,
                section = format_args!("{:#x}", f.section), generation = f.generation, offset = format_args!("{:#x}", f.offset),
                focus_va = format_args!("{:#x}", f.from), focus_bytes = f.bytes, signature = signature(raw),
                "geometry alias completed relay fetch"
            );
        }
    }
}

/// Compare the existing readback of already-fetched whole geometry pieces
/// with their last recorded end-of-flight hash. Unlike `Check` this never
/// widens a fetch, changes the suspects, or asks for another fetch.
///
/// # Safety
/// `data` is the completed fetch mapping for `pieces` and stays live here.
#[cfg(feature = "diagnostics")]
pub(super) unsafe fn geometry_fetch(
    plans: &[(&CardPlan, u64)],
    differs: &[u32],
    pieces: &[Landed],
    data: usize,
    after: u64,
    side_queue: bool,
) {
    use crate::geometry_probe::writes::{Watch, origins_armed};
    if !origins_armed() {
        return;
    }
    let Some(watch) = Watch::current() else { return };
    let mut targets = HashMap::new();
    for (copy, lo, hi, offset) in pieces {
        let (base, _) = copy.span();
        if !watch.matches(Some(copy.id()), base + *lo as u64, (*hi - *lo) as u64) {
            continue;
        }
        let piece = copy.card_piece_of(*lo);
        if copy.card_hashed(piece) == (*lo, *hi) {
            targets.insert((copy.id(), piece), (base + *lo as u64, hi - lo, *offset, None));
        }
    }
    if targets.is_empty() {
        return;
    }
    for (plan, _) in plans {
        for r in plan.ranges.iter().filter(|r| r.compared && !r.picked && watch.has_copy(r.shadow.id())) {
            for p in 0..r.span.pieces {
                if let Some(target) = targets.get_mut(&(r.shadow.id(), r.span.first + p))
                    && let Some(&d) = differs.get((r.at + p) as usize)
                {
                    target.3 = Some((plan.sent_as, folded(d)));
                }
            }
        }
    }
    let (mut match_count, mut differ_count) = (0, 0);
    for ((copy, _), (from, bytes, offset, expected)) in targets {
        let Some((compared_after, expected)) = expected else { continue };
        // SAFETY: whole piece in the completed fetch, as guaranteed above.
        let data = unsafe { std::slice::from_raw_parts((data + offset as usize) as *const u8, bytes) };
        let got = hash(data);
        if got == expected {
            match_count += 1;
            continue;
        }
        differ_count += 1;
        if differ_count <= 64 {
            tracing::info!(
                copy, from = format_args!("{from:#x}"), bytes, compared_after, fetched_after = after,
                side_queue, expected = format_args!("{expected:#x}"), got = format_args!("{got:#x}"),
                "geometry bank relay readback changed since compare"
            );
        }
    }
    if match_count + differ_count != 0 {
        tracing::info!(fetched_after = after, side_queue, match_count, differ_count, "geometry bank relay readback tally");
    }
}

/// The hash the compare on the card ([`CARD_COMPARE`]) makes of a piece
/// that holds `bytes` (a multiple of 16 of them), as [`folded`].
pub(super) fn hash(bytes: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        // SAFETY: the feature is there.
        return unsafe { hash_avx2(bytes) };
    }
    hash_plain(bytes)
}

const MUL: [u32; 4] = [0x0100_0193, 0x9E37_79B1, 0x85EB_CA77, 0xC2B2_AE3D];
const SEED: [u32; 4] = [0x9E37_79B9, 0x85EB_CA6B, 0xC2B2_AE35, 0x27D4_EB2F];

fn step(h: &mut [u32; 4], with: [u32; 4]) {
    let x: [u32; 4] = std::array::from_fn(|i| (h[i] ^ with[i]).wrapping_mul(MUL[i]));
    *h = std::array::from_fn(|i| x[(i + 1) % 4] ^ (x[i] >> 15));
}

/// The 64 threads' hashes as one, folded to 31 bits.
fn finish(parts: &[[u32; 4]; 64]) -> u32 {
    let mut h = parts[0];
    for part in &parts[1..] {
        step(&mut h, *part);
    }
    let f = h[0] ^ h[1].wrapping_mul(3) ^ h[2].wrapping_mul(5) ^ h[3].wrapping_mul(7);
    f & 0x7FFF_FFFF
}

fn seeds() -> [[u32; 4]; 64] {
    std::array::from_fn(|thread| SEED.map(|s| s.wrapping_add(thread as u32)))
}

fn tail(parts: &mut [[u32; 4]; 64], bytes: &[u8]) {
    for (thread, chunk) in bytes.chunks_exact(16).enumerate() {
        let with = std::array::from_fn(|i| u32::from_le_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]));
        step(&mut parts[thread], with);
    }
}

fn hash_plain(bytes: &[u8]) -> u32 {
    let mut parts = seeds();
    for row in bytes.chunks(1024) {
        tail(&mut parts, row);
    }
    finish(&parts)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn hash_avx2(bytes: &[u8]) -> u32 {
    use std::arch::x86_64::*;
    let mut parts = seeds();
    let rows = bytes.chunks_exact(1024);
    let rest = rows.remainder();
    let mul = _mm256_setr_epi32(
        MUL[0] as i32, MUL[1] as i32, MUL[2] as i32, MUL[3] as i32, MUL[0] as i32, MUL[1] as i32, MUL[2] as i32, MUL[3] as i32,
    );
    let state = parts.as_mut_ptr().cast::<__m256i>();
    for row in rows {
        let from = row.as_ptr().cast::<__m256i>();
        for k in 0..32 {
            // SAFETY: two threads' hashes of 16 bytes each, and their 32 of
            // the row's 1,024 bytes.
            unsafe {
                let h = _mm256_xor_si256(_mm256_loadu_si256(state.add(k)), _mm256_loadu_si256(from.add(k)));
                let x = _mm256_mullo_epi32(h, mul);
                // y, z, w, x of each.
                let turned = _mm256_shuffle_epi32::<0b00_11_10_01>(x);
                _mm256_storeu_si256(state.add(k), _mm256_xor_si256(turned, _mm256_srli_epi32::<15>(x)));
            }
        }
    }
    tail(&mut parts, rest);
    finish(&parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wide_hash_is_the_plain_one() {
        let bytes: Vec<u8> = (0..65_536u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        for n in [0usize, 16, 32, 1008, 1024, 1040, 5000 & !15, 65_536] {
            assert_eq!(hash(&bytes[..n]), hash_plain(&bytes[..n]), "{n} bytes");
        }
        let mut other = bytes.clone();
        other[40_000] ^= 1;
        assert_ne!(hash(&bytes), hash(&other));
    }

    /// A model of one piece. The card runs flights in order; each writes the
    /// piece several times and its compare flags it if it ends otherwise
    /// than the flight before. Each landing fetches what is wanted, on a
    /// queue beside the drawing one: the fetch sees the piece as it is while
    /// a later flight is at some step. Returns what the CPU's side holds in
    /// the end, and the fetches.
    fn landed(flights: &[&[u32]], seen: &[(usize, usize)], check: bool) -> (u32, u32) {
        let piece: Piece = (1, 0);
        let mut suspects = Suspects::default();
        let (mut held, mut ended, mut fetches) = (0, 0, 0);
        for (f, steps) in flights.iter().enumerate() {
            let before = ended;
            ended = *steps.last().expect("a step");
            let flagged = ended != before;
            if if check { !suspects.wanted(piece, flagged) } else { !flagged } {
                continue;
            }
            fetches += 1;
            // While flight `at` is after its step `step`.
            let (at, step) = seen[f];
            assert!(at >= f);
            held = flights[at][step];
            suspects.fetched(piece, held == ended);
        }
        (held, fetches)
    }

    /// A counter that each flight clears and counts up to the same: the
    /// first flight's fetch sees it cleared by the second, whose compare
    /// flags nothing.
    #[test]
    fn a_piece_caught_in_between_is_fetched_again() {
        let count: &[u32] = &[0, 3, 5];
        // The first is fetched while the second has cleared it.
        assert_eq!(landed(&[count, count], &[(1, 0), (1, 2)], false), (0, 1), "the CPU's side keeps what was in between");
        assert_eq!(landed(&[count, count], &[(1, 0), (1, 2)], true), (5, 2));
        // And again, while the third was at it; the fourth finds it whole.
        let four = [count; 4];
        assert_eq!(landed(&four, &[(1, 0), (2, 1), (3, 0), (3, 2)], true), (5, 4));
        // Fetched whole: no more fetches than without the check.
        assert_eq!(landed(&four, &[(0, 2), (1, 2), (2, 2), (3, 2)], true), (5, 1));
        assert_eq!(landed(&four, &[(0, 2), (1, 2), (2, 2), (3, 2)], false), (5, 1));
    }

    /// What the hash costs (ignored: a measurement): pieces that just came
    /// down, hashed alone, compared with what the CPU's side holds (as the
    /// merge begins), and both.
    #[test]
    #[ignore]
    fn hash_costs() {
        let (bytes, held) = (vec![0x5Au8; 96 << 20], vec![0x5Au8; 96 << 20]);
        let pieces = || bytes.chunks(64 << 10).zip(held.chunks(64 << 10));
        let compare = |a: &[u8], b: &[u8]| a.chunks(4096).zip(b.chunks(4096)).filter(|(a, b)| a != b).count() as u32;
        for _ in 0..5 {
            let mut all = 0u32;
            let mut time = |f: &dyn Fn(&[u8], &[u8]) -> u32| {
                let t = std::time::Instant::now();
                for (a, b) in pieces() {
                    all ^= f(a, b);
                }
                t.elapsed().as_secs_f64() * 1e3
            };
            let (hashed, compared, both) = (
                time(&|a, _| hash(a)),
                time(&compare),
                time(&|a, b| hash(a) ^ compare(a, b)),
            );
            println!("96 MB: hashed {hashed:.2} ms, compared {compared:.2} ms, both {both:.2} ms ({all:#x})");
        }
    }
}
