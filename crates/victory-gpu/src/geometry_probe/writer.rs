//! One aligned signature hit, correlated with existing CPU write witnesses.
//! Never changes protections, queue submission, or copy-back behavior.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

const TRIPLET: [u8; 12] = [0x00, 0x3c, 0x00, 0xf8, 0xff, 0x03, 0xfe, 0xff, 0x00, 0xf8, 0xff, 0x0f];
const BYTES: usize = 32 * TRIPLET.len();
const LIMIT: usize = 8192;
const PAGE: usize = 4096;
static ACTIVE: AtomicBool = AtomicBool::new(false);
static HIT: AtomicBool = AtomicBool::new(false);
static MISSED: AtomicU64 = AtomicU64::new(0);
static BANKS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
static EVENTS: Mutex<Option<VecDeque<Event>>> = Mutex::new(None);
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TARGET: Mutex<Option<Target>> = Mutex::new(None);
static NEXT_SELECT: AtomicU64 = AtomicU64::new(0);
// The prior hit was 0x130400 into the 25 MiB position bank. Match the
// section-relative offset as well; a handle from another process is not ID.
const BANK_BYTES: usize = 25 << 20;
const BANK_OFFSET: usize = 0x130400;
const SECTION_OFFSET: u64 = 0x1ec0400;
const XMEM_PAGE: usize = 64 << 10;

struct Target {
    at: usize,
    section: usize,
    offset: u64,
    generation: u64,
    clean_since: u64,
    forced: Vec<usize>,
    guarded_at: Option<u64>,
}

fn transition() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GEOMETRY_TRANSITION").is_some_and(|v| v == "1"))
}

fn force_guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GEOMETRY_TRANSITION_GUARD").is_some_and(|v| v == "1"))
}

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| transition() || std::env::var_os("VICTORY_GEOMETRY_WRITER").is_some_and(|v| v == "1"))
}

pub(crate) fn active() -> bool {
    ACTIVE.load(Relaxed) && !HIT.load(Relaxed)
}

pub(crate) fn backing_active() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    ACTIVE.load(Relaxed) && *ON.get_or_init(|| std::env::var_os("VICTORY_GEOMETRY_BACKING").is_some_and(|v| v == "1"))
}

pub(crate) fn prepare() {
    if !enabled() && !super::live::enabled() && !super::suppress::enabled() {
        return;
    }
    let on = crate::draw::GeometryJob::armed();
    if ACTIVE.swap(on, Relaxed) != on {
        super::order::reset(on);
        if super::live::enabled() || super::suppress::enabled() {
            super::live::reset();
        }
        if super::suppress::enabled() {
            super::suppress::reset();
        }
        let mut events = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
        if on {
            events.get_or_insert_with(|| VecDeque::with_capacity(LIMIT)).clear();
            MISSED.store(0, Relaxed);
            NEXT_SELECT.store(0, Relaxed);
        }
        tracing::info!(armed = on, "geometry writer trace");
    }
    if transition() && !HIT.load(Relaxed) {
        prepare_transition(on);
    }
}

/// Real HLE allocation flags, not an inference from a queried view.
pub fn xmem_section(section: usize, bytes: u64, title_flags: u64, protection: u32) {
    if transition() && bytes >= SECTION_OFFSET + BYTES as u64 {
        tracing::info!(
            section = format_args!("{section:#x}"), bytes, title_flags = format_args!("{title_flags:#x}"),
            protection = format_args!("{protection:#x}"), "geometry transition XMemAllocatePhysicalPages"
        );
    }
}

pub fn xmem_view(api: &str, base: usize, bytes: usize, section: usize, offset: u64, ok: bool) {
    if !active() || !transition() {
        return;
    }
    // A mapping callback can be inside the HLE's mapping transaction.
    // Never wait for an observer from there.
    let Ok(target) = TARGET.try_lock() else {
        MISSED.fetch_add(1, Relaxed);
        return;
    };
    let Some(t) = target.as_ref() else { return };
    let same = section == t.section && offset <= t.offset && t.offset < offset.saturating_add(bytes as u64);
    if same || (base <= t.at && t.at < base.saturating_add(bytes)) {
        tracing::info!(
            api, ok, section = format_args!("{section:#x}"), offset = format_args!("{offset:#x}"),
            base = format_args!("{base:#x}"), bytes, watched_backing = same, "geometry transition XMem view call"
        );
    }
}

pub(crate) fn signature(bytes: &[u8]) -> bool {
    bytes.len() == BYTES && bytes.chunks_exact(12).all(|w| w == TRIPLET)
}

fn snapshot(at: usize) -> Option<[u8; BYTES]> {
    let mut bytes = [0; BYTES];
    crate::host::read_into(at as *const u8, &mut bytes).then_some(bytes)
}

fn select() -> Option<Target> {
    let banks = BANKS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for (from, to) in banks.into_iter().rev().filter(|&(a, b)| b - a == BANK_BYTES) {
        let base = from + BANK_OFFSET;
        let prior_page = base & !(XMEM_PAGE - 1);
        let wanted = SECTION_OFFSET & !(XMEM_PAGE as u64 - 1);
        let mut pages = crate::inplace::writer_bank_pages(from, to, wanted);
        if let Some(i) = pages.iter().position(|&p| p == prior_page) {
            pages.swap(0, i);
        }
        // Try the old offset first, otherwise another aligned clean block
        // in the same 64 KiB physical page of this run's bank.
        for at in pages.into_iter().flat_map(|page| {
            let preferred = page + (SECTION_OFFSET - wanted) as usize;
            std::iter::once(preferred).chain((page..page + XMEM_PAGE).step_by(512).filter(move |&a| a != preferred))
        }) {
            if at < from || at + BYTES > to {
                continue;
            }
            let (mapping, siblings) = crate::inplace::writer_mapping(at, BYTES);
            let Some((section, offset)) = mapping else { continue };
            if siblings.len() != 7 || offset / XMEM_PAGE as u64 != SECTION_OFFSET / XMEM_PAGE as u64 {
                continue;
            }
            let Some(generation) = crate::inplace::writer_section_generation(section, Some(297 << 20)) else { continue };
            let clean_since = SEQUENCE.load(Relaxed);
            let Some(bytes) = snapshot(at).filter(|bytes| !signature(bytes)) else { continue };
            tracing::info!(
                at = format_args!("{at:#x}"), generation, clean_since, offset = format_args!("{offset:#x}"),
                siblings = format_args!("{siblings:x?}"), bytes = %super::values::Hex(&bytes),
                "geometry transition clean baseline"
            );
            crate::inplace::writer_section(at, BYTES);
            return Some(Target { at, section, offset, generation, clean_since, forced: Vec::new(), guarded_at: None });
        }
    }
    None
}

fn disarm(t: &Target) {
    if crate::inplace::writer_section_generation(t.section, None) != Some(t.generation) {
        return;
    }
    let aliases: Vec<_> = t.forced.iter().copied().filter(|&a| {
        crate::inplace::cover(a, BYTES) == crate::inplace::Cover::Run(t.section, t.offset)
    }).collect();
    crate::watch::writer_release(&aliases);
}

fn prepare_transition(on: bool) {
    // Avoid sampling/protecting through a mapping that is being replaced.
    let Some(_mapping) = crate::watch::title_memory_reading_now() else { return };
    // Only the submitting thread sets this. Map callbacks only look.
    let mut target = TARGET.lock().unwrap_or_else(|e| e.into_inner()).take();
    if !on {
        if let Some(t) = target.as_ref() {
            disarm(t);
        }
        return;
    }
    if target.is_none() {
        let now = crate::host::coarse_ms();
        if now < NEXT_SELECT.load(Relaxed) {
            return;
        }
        NEXT_SELECT.store(now.saturating_add(100), Relaxed);
        target = select();
    }
    if let Some(mut t) = target {
        let (mapping, siblings) = crate::inplace::writer_mapping(t.at, BYTES);
        if mapping != Some((t.section, t.offset)) || crate::inplace::writer_section_generation(t.section, None) != Some(t.generation) {
            disarm(&t);
            tracing::info!(at = format_args!("{:#x}", t.at), ?mapping, "geometry transition watched VA changed backing; reselecting");
            return;
        }
        if snapshot(t.at).is_some_and(|bytes| signature(&bytes)) {
            disarm(&t);
            HIT.store(true, Relaxed);
            report(0, 0, t.at, t.clean_since, "geometry transition clean-to-signature hit");
            return;
        }
        if force_guard() && siblings.len() == 7 {
            let now = crate::host::coarse_ms();
            if t.guarded_at.is_none_or(|at| now.saturating_sub(at) >= 8) {
                let aliases: Vec<_> = std::iter::once(t.at).chain(siblings).collect();
                let (guarded, newly) = crate::watch::writer_protect(&aliases);
                if t.guarded_at.is_none() {
                    tracing::info!(guarded, found = aliases.len(), "geometry transition initial alias protections");
                }
                t.guarded_at = Some(now);
                for at in newly {
                    if !t.forced.contains(&at) {
                        t.forced.push(at);
                    }
                }
            }
        }
        *TARGET.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
    }
}

pub(crate) fn track(from: u64, len: u64) {
    let span = (from as usize, from.saturating_add(len) as usize);
    if span.0 >= span.1 {
        return;
    }
    let mut banks = BANKS.lock().unwrap_or_else(|e| e.into_inner());
    if !banks.contains(&span) {
        if banks.len() == 8 {
            banks.remove(0);
        }
        banks.push(span);
        tracing::info!(from = format_args!("{from:#x}"), len, "geometry writer bank");
    }
}

fn in_bank(from: usize, to: usize) -> bool {
    BANKS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, b)| from < b && a < to)
}

fn blocks(from: usize, bytes: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let first = from.wrapping_neg() & 511;
    (first..=bytes.len().saturating_sub(BYTES))
        .step_by(512)
        .filter_map(move |i| Some((from + i, bytes.get(i..i + BYTES)?)))
        .filter(|(_, b)| b[..12] == TRIPLET && signature(b))
}

#[derive(Clone, Copy)]
enum Source {
    Fault { rip: usize, thread: u32 },
    Copy { from: usize, path: &'static str },
    Relay { order: u64 },
}

#[derive(Clone, Copy)]
struct Event {
    at: usize,
    len: usize,
    mapping: Option<(usize, u64)>,
    source: Source,
    frame: u64,
    seq: u64,
}

fn event(at: usize, len: usize, source: Source) {
    let mapping = crate::inplace::writer_mapping_point(at);
    let Ok(mut guard) = EVENTS.try_lock() else {
        MISSED.fetch_add(1, Relaxed);
        return;
    };
    let Some(events) = guard.as_mut() else { return };
    if events.len() == LIMIT {
        events.pop_front();
    }
    events.push_back(Event { at, len, mapping, source, frame: crate::frame::current(), seq: SEQUENCE.fetch_add(1, Relaxed) });
}

/// Called in the existing exception handler: no logging, waiting or allocation.
pub(crate) fn fault(at: usize, rip: usize) {
    if active() {
        // SAFETY: takes no arguments and only queries this thread's ID.
        let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        event(at, 1, Source::Fault { rip, thread });
    }
}

pub(crate) fn copy(at: usize, from: usize, len: usize, path: &'static str) {
    if active() && len != 0 {
        event(at, len, Source::Copy { from, path });
    }
}

pub(crate) fn relay(at: usize, bytes: &[u8], order: u64) {
    if active() && in_bank(at, at + bytes.len()) {
        for (at, _) in blocks(at, bytes) {
            event(at, BYTES, Source::Relay { order });
        }
    }
}

pub(crate) fn compare(copy: u64, preparing: u64, from: usize, title: &[u8], shadow: &[u8]) {
    if !active() || transition() || !in_bank(from, from + title.len()) {
        return;
    }
    let Some((at, _)) = blocks(from, title).find(|(at, b)| shadow[*at - from..*at - from + BYTES] != **b) else { return };
    if HIT.swap(true, Relaxed) {
        return;
    }
    report(copy, preparing, at, 0, "geometry writer signature hit");
}

fn report(copy: u64, preparing: u64, at: usize, since: u64, message: &str) {
    let (mapping, siblings) = crate::inplace::writer_mapping(at, BYTES);
    let (section, offset) = mapping.unwrap_or_default();
    let generation = crate::inplace::writer_section_generation(section, None);
    let events = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    let events: Vec<_> = events.iter().flatten().copied().collect();
    tracing::info!(
        copy, preparing, at = format_args!("{at:#x}"), bytes = BYTES, mapped = mapping.is_some(),
        section = format_args!("{section:#x}"), ?generation, offset = format_args!("{offset:#x}"), siblings = format_args!("{siblings:x?}"),
        retained = events.len(), busy_misses = MISSED.load(Relaxed), "{message}"
    );
    for event in events.iter().rev().filter_map(|e| {
        if e.seq < since {
            return None;
        }
        let end = e.at.saturating_add(e.len);
        let overlaps = |base: usize, n: usize| e.at < base + n && base < end;
        let exact_va = std::iter::once(at).chain(siblings.iter().copied()).any(|a| overlaps(a, BYTES));
        let physical = matches!((mapping, e.mapping), (Some((s, a)), Some((t, b)))
            if s == t && b < a + BYTES as u64 && a < b.saturating_add(e.len as u64));
        let page_size = if transition() { XMEM_PAGE } else { PAGE };
        let page = std::iter::once(at).chain(siblings.iter().copied()).any(|a| overlaps(a & !(page_size - 1), page_size));
        (exact_va || physical || page).then_some((e, exact_va, physical))
    }).take(64) {
        let (e, exact_va, same_section_offset) = event;
        let frame = e.frame;
        let seq = e.seq;
        let len = e.len;
        match e.source {
            Source::Fault { rip, thread } => {
                let site = crate::titlewrite::place(rip).map(|(module, offset)| format!("{module}+{offset:#x}"));
                tracing::info!(frame, seq, at = format_args!("{:#x}", e.at), map = format_args!("{:x?}", e.mapping),
                    exact_va, same_section_offset, thread, rip = format_args!("{rip:#x}"),
                    ?site, "geometry writer CPU write fault");
            }
            Source::Copy { from, path } => tracing::info!(frame, seq, at = format_args!("{:#x}", e.at), map = format_args!("{:x?}", e.mapping),
                len, exact_va, same_section_offset,
                from = format_args!("{from:#x}"), path, "geometry writer CPU copy candidate"),
            Source::Relay { order } => tracing::info!(frame, seq, at = format_args!("{:#x}", e.at), map = format_args!("{:x?}", e.mapping),
                len, exact_va, same_section_offset,
                order, "geometry writer relay already fetched signature"),
        }
    }
}
