//! Exact per-command guard for a single-bank constant-specialized twin.

use crate::host;
use crate::perf_flags;
use crate::regions;
use std::array;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ConstKind {
    Ud,
    Cbv,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ConstAssumption {
    pub(crate) kind: ConstKind,
    pub(crate) table_slot: u8,
    pub(crate) ud_index: u8,
    pub(crate) entry_idx: u16,
    pub(crate) byte_off: u32,
    pub(crate) value: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConstAssumptions(Vec<ConstAssumption>);

impl ConstAssumptions {
    pub(crate) fn new(mut data_words: Vec<ConstAssumption>) -> Self {
        data_words.sort_unstable();
        data_words.dedup();
        Self(data_words)
    }

    pub(crate) fn as_slice(&self) -> &[ConstAssumption] {
        &self.0
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn cache_key(&self) -> [u8; 32] {
        let mut digest = blake3::Hasher::new();
        digest.update(b"W11-UBER-CONST-FOLD-v1 ");
        digest.update(&(self.0.len() as u32).to_le_bytes());
        for data_word in &self.0 {
            digest.update(&[
                u8::from(data_word.kind == ConstKind::Cbv),
                data_word.table_slot,
                data_word.ud_index,
            ]);
            digest.update(&data_word.entry_idx.to_le_bytes());
            digest.update(&data_word.byte_off.to_le_bytes());
            digest.update(&data_word.value.to_le_bytes());
        }
        *digest.finalize().as_bytes()
    }
}

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    perf_flags::env_bool_default_off(
        &ENABLED,
        "VELO_UBER_PREDICATE_CBV",
        "single-bank W11 predicated twins",
    )
}

pub(crate) fn parse_predicate_cbv_env(contents: Option<&str>) -> bool {
    contents.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Hit,
    Unmapped,
    GpuWritten,
    Mismatch,
    CopyOverlap,
    Repeat,
}

static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(crate) fn count(outcome: Outcome) {
    COUNTS[outcome as usize].fetch_add(1, Relaxed);
}

pub(crate) fn report() {
    if enabled() {
        let [
            hits,
            fb_unmapped,
            fb_gpu_written,
            fb_mismatch,
            fb_copy_overlap,
            fb_repeat,
        ] = COUNTS.each_ref().map(|item| item.load(Relaxed));
        tracing::info!(
            hits,
            fb_unmapped,
            fb_gpu_written,
            fb_mismatch,
            fb_copy_overlap,
            fb_repeat,
            "W11 guarded twins"
        );
    }
}

/// Half-open overlap between a watched dword and an operation's destination.
pub(crate) fn range_overlaps_word(word_address: u64, target: u64, length: u64) -> bool {
    if length == 0 {
        return false;
    }
    match (word_address.checked_add(4), target.checked_add(length)) {
        (Some(word_end), Some(target_end)) => word_address < target_end && target < word_end,
        _ => true,
    }
}

/// The real buffer used by Bank A. Only CPU-visible upload or write-back
/// system buffers may be read by the guard, after writes are disqualified.
pub(crate) struct Source {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) word_addr: u64,
    pub(crate) expected: u32,
}

impl Source {
    fn read(&self) -> Option<u32> {
        let mut heap = D3D12_HEAP_PROPERTIES::default();
        unsafe { self.buffer.GetHeapProperties(Some(&mut heap), None) }.ok()?;
        if heap.Type != D3D12_HEAP_TYPE_UPLOAD
            && !(heap.Type == D3D12_HEAP_TYPE_CUSTOM
                && heap.CPUPageProperty == D3D12_CPU_PAGE_PROPERTY_WRITE_BACK
                && heap.MemoryPoolPreference == D3D12_MEMORY_POOL_L0)
        {
            return None;
        }
        let begin = usize::try_from(self.offset).ok()?;
        let finish = begin.checked_add(4)?;
        if finish as u64 > unsafe { self.buffer.GetDesc() }.Width {
            return None;
        }
        let mut pointer = ptr::null_mut();
        // SAFETY: the checked range is part of the bound CPU-visible resource.
        // The submission lock prevents concurrent recording-side writes to the
        // guard slot, and callers have rejected GPU writes to this source.
        unsafe {
            self.buffer.Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: begin,
                    End: finish,
                }),
                Some(&mut pointer),
            )
        }
        .ok()?;
        let result = if pointer.is_null() {
            None
        } else {
            let payload = unsafe { pointer.cast::<u8>().add(begin) };
            Some(u32::from_le_bytes(array::from_fn(|i| unsafe {
                payload.add(i).read_volatile()
            })))
        };
        unsafe {
            self.buffer
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }))
        };
        result
    }
}

pub(crate) struct Predicate {
    pub(crate) mapped: usize,
    pub(crate) sources: Vec<Source>,
}

impl Predicate {
    pub(crate) fn evaluate(
        &self,
        repeated: bool,
        unknown_writes: bool,
        gpu_writes: &[(u64, u64)],
        copies: &[(u64, u64)],
    ) -> Outcome {
        if repeated {
            return Outcome::Repeat;
        }
        if unknown_writes && !self.sources.is_empty() {
            return Outcome::GpuWritten;
        }
        for source in &self.sources {
            if copies
                .iter()
                .any(|&(target, length)| range_overlaps_word(source.word_addr, target, length))
            {
                return Outcome::CopyOverlap;
            }
            if gpu_writes
                .iter()
                .any(|&(target, length)| range_overlaps_word(source.word_addr, target, length))
                || host::flights_write(
                    source.word_addr as usize,
                    source.word_addr.saturating_add(4) as usize,
                )
                || regions::touches_owned(source.word_addr as usize, 4)
            {
                return Outcome::GpuWritten;
            }
            match source.read() {
                Some(value) if value == source.expected => {}
                Some(_) => return Outcome::Mismatch,
                None => return Outcome::Unmapped,
            }
        }
        Outcome::Hit
    }

    pub(crate) fn publish(&self, outcome: Outcome) {
        count(outcome);
        // SAFETY: the list holds its aligned UPLOAD allocation until joined.
        unsafe { (self.mapped as *mut u64).write_volatile(u64::from(outcome != Outcome::Hit)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_four_watched_bytes_are_tainted() {
        assert!(!range_overlaps_word(100, 96, 4));
        assert!(range_overlaps_word(100, 99, 2));
        assert!(range_overlaps_word(100, 103, 1));
        assert!(!range_overlaps_word(100, 104, 8));
        assert!(!range_overlaps_word(100, 100, 0));
        assert!(range_overlaps_word(u64::MAX, 0, 1));
        assert!(range_overlaps_word(100, u64::MAX, 2));
    }
}
