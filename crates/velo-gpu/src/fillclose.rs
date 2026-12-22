//! Fills of table constant views done at the list's close, on the thread
//! that records it, instead of by the submitting thread at submission.
//! A fill the close does not take stays a step of the submission.
//!
//! A table's constant view reads its bytes from the list's scratch memory,
//! filled from title memory (`draw.rs` `table_constants`). A fill whose
//! source lies in the transient pool, the one reservation labelled GPU
//! execute-read (`crate::regions::in_execute_read`), is done when the
//! title closes the list (`HostList::close`, at the title's Close or at a
//! cut): the GPU never writes that memory, so no title copy, shader or
//! flight changes it and no step of a submission orders against it; its
//! pages are reused only once the GPU passed the submission that released
//! them; the title's upload functions write a range before they bind it;
//! and what the title hands its callers to write is written by the
//! recording context before it closes the list (the premise; the check
//! below counts it).

use crate::regions;
use crate::safecopy;
use std::env;
use std::sync::OnceLock;
#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Since the last report: fills done at a close and their bytes, their
/// microseconds summed over threads, the closes that did any; fills left
/// to the submission with the source outside the transient pool, and the
/// bytes of those left; fills held for a
/// close that the submission did (no close came); the check's fills
/// compared, different and their bytes that differ.
#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

#[cfg(feature = "diagnostics")]
mod at {
    pub(super) const DONE: usize = 0;
    pub(super) const DONE_BYTES: usize = 1;
    pub(super) const DONE_US: usize = 2;
    pub(super) const CLOSES: usize = 3;
    pub(super) const LEFT_ELSEWHERE: usize = 4;
    pub(super) const LEFT: usize = 5;
    pub(super) const LEFT_BYTES: usize = 6;
    pub(super) const UNCLOSED: usize = 7;
    pub(super) const COMPARED: usize = 8;
    pub(super) const DIFFERENT: usize = 9;
    pub(super) const DIFFERENT_BYTES: usize = 10;
}

#[cfg(feature = "diagnostics")]
fn add(number: usize, this_number: u64) {
    COUNTS[number].fetch_add(this_number, Relaxed);
}

fn parse_fill_at_close(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|this_value| {
        ["1", "true", "on", "yes"]
            .iter()
            .any(|enabled| this_value.eq_ignore_ascii_case(enabled))
    })
}

fn fill_at_close_enabled() -> bool {
    static FILL_AT_CLOSE: OnceLock<bool> = OnceLock::new();
    *FILL_AT_CLOSE.get_or_init(|| {
        let on = parse_fill_at_close(env::var("VELO_FILL_AT_CLOSE").ok().as_deref());
        tracing::info!(on, "perf: fills of table constant views at the list's close (VELO_FILL_AT_CLOSE, default off)");
        on
    })
}

/// A list's fills held for its close: (destination in its scratch memory,
/// source in title memory, bytes); with the check, the bytes each copied
/// and where they are kept.
#[derive(Default)]
pub(crate) struct AtClose {
    fills: Vec<(usize, usize, usize)>,
    #[cfg(feature = "diagnostics")]
    kept: Vec<u8>,
    /// (source, bytes, offset in `kept`).
    #[cfg(feature = "diagnostics")]
    copied: Vec<(usize, usize, usize)>,
}

impl AtClose {
    /// Whether a fill of `len` bytes from `src` (made by `from`) is held for
    /// the close, then held; else it stays a step of the submission.
    pub(crate) fn hold(
        &mut self,
        target: usize,
        source: usize,
        length: usize,
        step_from: crate::host::StepFrom,
    ) -> bool {
        self.hold_with(target, source, length, step_from, fill_at_close_enabled())
    }

    fn hold_with(
        &mut self,
        target: usize,
        source: usize,
        length: usize,
        step_from: crate::host::StepFrom,
        enabled: bool,
    ) -> bool {
        if step_from != crate::host::StepFrom::FillTable {
            return false;
        }
        if !enabled {
            #[cfg(feature = "diagnostics")]
            {
                if !regions::in_execute_read(source, length) {
                    add(at::LEFT_ELSEWHERE, 1);
                }
                add(at::LEFT, 1);
                add(at::LEFT_BYTES, length as u64);
            }
            return false;
        }
        if !regions::in_execute_read(source, length) {
            #[cfg(feature = "diagnostics")]
            {
                add(at::LEFT_ELSEWHERE, 1);
                add(at::LEFT, 1);
                add(at::LEFT_BYTES, length as u64);
            }
            return false;
        }
        self.fills.push((target, source, length));
        true
    }

    /// The held fills, done now on this thread: at the list's close, or
    /// (`closed` false) by the submission for a list that came to it
    /// without one.
    pub(crate) fn run(&mut self, closed: bool) {
        if self.fills.is_empty() {
            return;
        }
        let _zone = velo_tracy::zone!("list: fills of table constant views at the close");
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        const PREFETCH_AHEAD: usize = 6;
        let fills = self.fills.as_slice();
        for &(_, source, length) in fills.iter().take(PREFETCH_AHEAD) {
            safecopy::prefetch_range(source as *const u8, length);
        }
        for (index, &(target, source, length)) in fills.iter().enumerate() {
            if let Some(&(_, next_source, next_length)) = fills.get(index + PREFETCH_AHEAD) {
                safecopy::prefetch_range(next_source as *const u8, next_length);
            }
            // Its source in place where views the runtime mapped show it
            // (`crate::safecopy::read`), as the step at submission reads it.
            let read = safecopy::step();
            // With the check, the bytes are kept for [`Self::check`].
            #[cfg(feature = "diagnostics")]
            {
                let displacement = self.kept.len();
                self.kept.resize(displacement + length, 0);
                crate::host::copy_mapped(
                    self.kept[displacement..].as_mut_ptr(),
                    source as *const u8,
                    length,
                    false,
                );
                // SAFETY: `dst` is `len` bytes of the list's scratch memory,
                // which it holds until its reset; `kept` is ours.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.kept[displacement..].as_ptr(),
                        target as *mut u8,
                        length,
                    )
                };
                self.copied.push((source, length, displacement));
            }
            #[cfg(not(feature = "diagnostics"))]
            crate::host::copy_mapped(target as *mut u8, source as *const u8, length, false);
            #[cfg(feature = "diagnostics")]
            safecopy::count_step(crate::host::StepFrom::FillTable, read.how(), length);
            drop(read);
            #[cfg(feature = "diagnostics")]
            add(
                if closed {
                    at::DONE_BYTES
                } else {
                    at::LEFT_BYTES
                },
                length as u64,
            );
        }
        #[cfg(feature = "diagnostics")]
        {
            let n = self.fills.len() as u64;
            if closed {
                add(at::DONE, n);
                add(at::CLOSES, 1);
                add(at::DONE_US, started.elapsed().as_micros() as u64);
            } else {
                add(at::UNCLOSED, n);
                add(at::LEFT, n);
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = closed;
        self.fills.clear();
    }

    /// Diagnostics builds, at the list's submission: each fill's bytes, kept
    /// at the close, against its source now, which the fill at submission
    /// would copy.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn check(&mut self) {
        if self.copied.is_empty() {
            return;
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        let mut current_time: Vec<u8> = Vec::new();
        for &(src, len, displacement) in &self.copied {
            current_time.clear();
            current_time.resize(len, 0);
            // Read as the fill at submission reads it.
            let read = safecopy::step();
            crate::host::copy_mapped(current_time.as_mut_ptr(), src as *const u8, len, false);
            drop(read);
            add(at::COMPARED, 1);
            let then = &self.kept[displacement..displacement + len];
            if then != current_time.as_slice() {
                let differ = then
                    .iter()
                    .zip(&current_time)
                    .filter(|(left, right)| left != right)
                    .count();
                let first = then
                    .iter()
                    .zip(&current_time)
                    .position(|(left, right)| left != right)
                    .unwrap_or(0);
                add(at::DIFFERENT, 1);
                add(at::DIFFERENT_BYTES, differ as u64);
                if SAID.fetch_add(1, Relaxed) < 16 {
                    tracing::warn!(
                        "fills of table constant views: one filled at its list's close differs from its source at \
                         submission: {src:#x}+{len:#x}, {differ} bytes, the first at +{first:#x} ({}) (the first 16)",
                        crate::regions::describe(crate::regions::base_of(src))
                    );
                }
            }
        }
        self.kept.clear();
        self.copied.clear();
    }

    /// Whether no fill is held.
    pub(crate) fn is_empty(&self) -> bool {
        self.fills.is_empty()
    }

    /// At the list's reset.
    pub(crate) fn reuse(&mut self) {
        use crate::host::Reuse;
        self.fills.reuse();
        #[cfg(feature = "diagnostics")]
        {
            self.kept.reuse();
            self.copied.reuse();
        }
    }
}

/// Diagnostics: the report's line, per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let c: Vec<f64> = COUNTS
        .iter()
        .map(|total| total.swap(0, Relaxed) as f64)
        .collect();
    let f = |number: usize| c[number] / frames;
    if f(at::DONE) + f(at::LEFT) == 0.0 {
        return;
    }
    let check = format!(
        "; check: {:.0} compared with their source at submission, {:.1} different ({:.0} bytes)",
        f(at::COMPARED),
        f(at::DIFFERENT),
        f(at::DIFFERENT_BYTES)
    );
    tracing::debug!(
        "  fills of table constant views per frame: {:.0} done at their list's close ({:.2} MB, {:.2} ms summed over the \
         recording threads, at {:.0} closes); {:.0} left to the submission ({:.2} MB): {:.0} with the source \
         outside the transient pool, {:.0} held for a close that did not come{check}",
        f(at::DONE),
        f(at::DONE_BYTES) / 1e6,
        f(at::DONE_US) / 1e3,
        f(at::CLOSES),
        f(at::LEFT),
        f(at::LEFT_BYTES) / 1e6,
        f(at::LEFT_ELSEWHERE),
        f(at::UNCLOSED),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::StepFrom;
    use crate::regions;

    const POOL_BASE: usize = 0x7d10_0000_0000;
    const POOL_LEN: usize = 0x10_0000;
    const OUTSIDE: usize = 0x7d20_0000_0000;
    const DST: usize = 0x1000;
    const LEN: usize = 0x100;

    fn transient_pool() -> usize {
        regions::reserved(POOL_BASE, POOL_LEN, 0, 0, 0x8404, false);
        assert!(regions::in_execute_read(POOL_BASE + 0x40, LEN));
        POOL_BASE + 0x40
    }

    #[test]
    fn fill_at_close_parse_defaults_off_and_turns_on_only_for_on_tokens() {
        let enabled = [
            Some("1"),
            Some(" 1 "),
            Some("true"),
            Some("TRUE"),
            Some("on"),
            Some(" On "),
            Some("yes"),
            Some("YES\t"),
        ];
        for enabled in enabled {
            assert!(parse_fill_at_close(enabled), "{enabled:?}");
        }
        let off = [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("off"),
            Some(" OFF "),
            Some("no"),
            Some("bogus"),
            Some("2"),
        ];
        for off in off {
            assert!(!parse_fill_at_close(off), "{off:?}");
        }
    }

    #[test]
    fn fill_at_close_hold_follows_the_environment() {
        let source = transient_pool();
        let enabled = parse_fill_at_close(std::env::var("VELO_FILL_AT_CLOSE").ok().as_deref());
        let mut at_close = AtClose::default();
        assert_eq!(
            at_close.hold(DST, source, LEN, StepFrom::FillTable),
            enabled
        );
        assert_eq!(at_close.is_empty(), !enabled);
    }

    #[test]
    fn fill_at_close_enabled_holds_a_transient_pool_fill_table_fill() {
        let source = transient_pool();
        let mut at_close = AtClose::default();
        assert!(at_close.hold_with(DST, source, LEN, StepFrom::FillTable, true));
        assert!(!at_close.is_empty());
        assert_eq!(at_close.fills, vec![(DST, source, LEN)]);
    }

    #[test]
    fn fill_at_close_disabled_leaves_a_transient_pool_fill_to_the_submission() {
        let source = transient_pool();
        let mut at_close = AtClose::default();
        assert!(!at_close.hold_with(DST, source, LEN, StepFrom::FillTable, false));
        assert!(at_close.is_empty());
    }

    #[test]
    fn fill_at_close_never_holds_other_steps_or_sources_outside_the_pool() {
        let source = transient_pool();
        let mut at_close = AtClose::default();
        for enabled in [true, false] {
            assert!(!at_close.hold_with(DST, source, LEN, StepFrom::FillRoot, enabled));
            assert!(!at_close.hold_with(DST, OUTSIDE, LEN, StepFrom::FillTable, enabled));
        }
        assert!(at_close.is_empty());
    }
}
