//! Writers to the position banks seen by the armed geometry probe. A UAV
//! declaration is only a possible writer; an upload is an actual range sent.
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy)]
pub(crate) struct Bank {
    pub(crate) copy: u64,
    pub(crate) from: u64,
    pub(crate) bytes: u64,
}

type Banks = Vec<Bank>;
static BANKS: Mutex<Banks> = Mutex::new(Vec::new());

pub(crate) fn armed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GEOMETRY_WRITES").is_some_and(|v| v == "1"))
        && crate::draw::GeometryJob::armed()
}

pub(crate) fn origins_armed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GEOMETRY_ORIGINS").is_some_and(|v| v == "1")) && armed()
}

pub(crate) fn page_check_armed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GEOMETRY_PAGE_CHECK").is_some_and(|v| v == "1"))
        && origins_armed()
}

/// A bit per four-byte word that differed between the two CPU views.
/// Offsets are relative to the start of the refresh, including a partial
/// final word if the view ends inside a page.
fn page_word_delta(title: &[u8], held: &[u8]) -> (usize, [u64; 16]) {
    debug_assert_eq!(title.len(), held.len());
    debug_assert!(title.len() <= 4096);
    let mut mask = [0; 16];
    let mut words = 0;
    for (i, (a, b)) in title.chunks(4).zip(held.chunks(4)).enumerate() {
        if a != b {
            mask[i / 64] |= 1 << (i % 64);
            words += 1;
        }
    }
    (words, mask)
}

pub(crate) fn page_delta(preparing: u64, copy: u64, from: u64, title: &[u8], held: &[u8]) {
    let (words, mask) = page_word_delta(title, held);
    tracing::info!(
        preparing, copy, from = format_args!("{from:#x}"), bytes = title.len(),
        changed_words = words, mask = format_args!("{mask:x?}"),
        "geometry bank post-landing page delta"
    );
}

/// Separate file switch for an in-place A/B with the same probe armed.
/// With no file, the renderer keeps its usual merge path.
pub(crate) fn settle_watch() -> Option<Watch> {
    static TRIGGER: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    let trigger = TRIGGER.get_or_init(|| {
        std::env::var_os("VICTORY_GEOMETRY_SETTLE").filter(|v| !v.is_empty()).map(Into::into)
    }).as_ref()?;
    if !armed() {
        return None;
    }
    thread_local! {
        static ACTIVE: std::cell::Cell<(u64, bool)> = const { std::cell::Cell::new((u64::MAX, false)) };
    }
    let frame = crate::frame::current();
    if !ACTIVE.with(|active| {
        if active.get().0 != frame {
            active.set((frame, trigger.is_file()));
        }
        active.get().1
    }) {
        return None;
    }
    Watch::current()
}

/// Separate switch for the word-only upload test; leave the settle switch
/// in the same state for both halves of the comparison.
pub(crate) fn exact_landed_watch() -> Option<Watch> {
    static TRIGGER: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    let trigger = TRIGGER.get_or_init(|| {
        std::env::var_os("VICTORY_GEOMETRY_EXACT_LANDED").filter(|v| !v.is_empty()).map(Into::into)
    }).as_ref()?;
    if !armed() {
        return None;
    }
    thread_local! {
        static ACTIVE: std::cell::Cell<(u64, bool)> = const { std::cell::Cell::new((u64::MAX, false)) };
    }
    let frame = crate::frame::current();
    if !ACTIVE.with(|active| {
        if active.get().0 != frame {
            active.set((frame, trigger.is_file()));
        }
        active.get().1
    }) {
        return None;
    }
    Watch::current()
}

pub(crate) fn track(banks: [Bank; 2]) {
    if !armed() {
        return;
    }
    let mut known = BANKS.lock().unwrap_or_else(|e| e.into_inner());
    for bank in banks {
        if known.iter().any(|b| (b.copy, b.from, b.bytes) == (bank.copy, bank.from, bank.bytes)) {
            continue;
        }
        // A later load may choose new banks. Keep a few old ones for lists
        // already in flight, not a growing catalog of title allocations.
        if known.len() == 8 {
            known.remove(0);
        }
        tracing::info!(copy = bank.copy, from = format_args!("{:#x}", bank.from), bytes = bank.bytes, "geometry bank tracked");
        known.push(bank);
    }
}

pub(crate) struct Watch(Banks);

impl Watch {
    pub(crate) fn current() -> Option<Self> {
        if !armed() {
            return None;
        }
        let banks = BANKS.lock().unwrap_or_else(|e| e.into_inner());
        (!banks.is_empty()).then(|| Self(banks.clone()))
    }

    pub(crate) fn matches(&self, copy: Option<u64>, from: u64, bytes: u64) -> bool {
        bytes != 0
            && self.0.iter().any(|b| {
                copy.is_none_or(|id| id == b.copy)
                    && from < b.from.saturating_add(b.bytes)
                    && b.from < from.saturating_add(bytes)
            })
    }

    pub(crate) fn has_copy(&self, copy: u64) -> bool {
        self.0.iter().any(|bank| bank.copy == copy)
    }

    pub(crate) fn dirty_origin(&self, preparing: u64, kind: &str, copy: u64, start: u64, ranges: &[(usize, usize)]) {
        let ranges: Vec<_> = ranges.iter().copied().filter(|&(a, b)| {
            self.matches(Some(copy), start + a as u64, (b - a) as u64)
        }).collect();
        if !ranges.is_empty() {
            tracing::info!(
                preparing, kind, copy, base = format_args!("{start:#x}"), offsets = format_args!("{ranges:x?}"),
                "geometry bank dirty origin"
            );
        }
    }

    pub(crate) fn range(
        &self,
        kind: &str,
        (submission, list, step): (u64, u64, usize),
        copy: Option<u64>,
        from: u64,
        bytes: u64,
        src: Option<u64>,
    ) {
        if self.matches(copy, from, bytes) {
            tracing::info!(
                kind, submission, list, step, ?copy, from = format_args!("{from:#x}"), bytes,
                src = format_args!("{:x?}", src), "geometry bank write range"
            );
        }
    }

    pub(crate) fn uploads(&self, submission: u64, sent_as: u64, copy: u64, start: u64, ranges: &[(usize, usize)]) {
        if !self.has_copy(copy) {
            return;
        }
        // The reported offsets are those of the actual copies; summarize a
        // burst of adjacent ranges on one line rather than logging per page.
        let ranges: Vec<_> = ranges.iter().copied().filter(|&(a, b)| {
            self.matches(Some(copy), start + a as u64, (b - a) as u64)
        }).collect();
        if !ranges.is_empty() {
            tracing::info!(
                submission, sent_as, copy, base = format_args!("{start:#x}"), offsets = format_args!("{ranges:x?}"),
                "geometry bank uploads"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_bank_interior_but_not_adjacent_or_another_copy() {
        let w = Watch(vec![Bank { copy: 7, from: 0x10000, bytes: 0x1000 }]);
        assert!(w.matches(None, 0xfff0, 17));
        assert!(w.matches(Some(7), 0x10800, 32));
        assert!(!w.matches(Some(8), 0x10800, 32));
        assert!(!w.matches(None, 0x11000, 32));
        assert!(!w.matches(None, 0xfff0, 16));
        assert!(!w.matches(None, 0x10800, 0));
    }

    #[test]
    fn page_delta_marks_only_the_words_that_differ() {
        let old = [0; 4095];
        let mut title = old;
        title[0] = 1;
        title[257] = 1;
        title[4094] = 1;
        let (count, mask) = page_word_delta(&title, &old);
        assert_eq!(count, 3);
        assert_eq!(mask[0], 1);
        assert_eq!(mask[1], 1);
        assert_eq!(mask[15], 1 << 63);
        assert!(mask[2..15].iter().all(|&v| v == 0));
    }
}
