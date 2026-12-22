//! Pool for large (>4 MiB) fed-heap upload buffers (`VELO_OPT_FEED_KEEP_UPLOAD`,
//! on by default; `0` disables).
//!
//! Pieces larger than `ARENA_PIECE_MOST` (4 MiB, such as the ~12 MiB per-frame
//! heap flip on non-ReBAR GPUs) bypass the 16 MiB staging arenas and get a
//! dedicated upload buffer. Keeping up to 4 buffers (64 MiB max) and reusing
//! the smallest finished buffer avoids allocating, mapping, and retiring a
//! ~12 MiB upload buffer every frame. No-op on ReBAR GPUs (`MAPPED_BASE != 0`).

use crate::host;
use std::env;
use std::ptr;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_RANGE, ID3D12Resource};

use crate::staging::{Made, Want};

/// Largest dedicated upload buffer kept in the pool.
const ONE_MOST: u64 = 32 << 20;
/// Maximum total bytes and buffer count retained.
const MOST_BYTES: u64 = 64 << 20;
const MOST_COUNT: usize = 4;
/// Allocation rounding granularity.
const STEP: u64 = 1 << 20;
/// Idle sweeps before retiring an unused pooled buffer.
const IDLE_SWEEPS: u8 = 3;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !env::var("VELO_OPT_FEED_KEEP_UPLOAD").is_ok_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
    })
}

struct Entry<B> {
    buffer: B,
    data: *mut u8,
    len: u64,
    sent_in: u64,
    idle_sweeps: u8,
}

struct Pool<B> {
    kept: Vec<Entry<B>>,
    reused: u64,
}

// SAFETY: `data` points into a persistently mapped upload buffer owned by `Entry::buffer`;
// all access is serialized by `POOL`; D3D12 resources are free-threaded.
unsafe impl<B> Send for Pool<B> {}

impl<B> Pool<B> {
    const fn new() -> Pool<B> {
        Pool {
            kept: Vec::new(),
            reused: 0,
        }
    }

    fn bytes(&self) -> u64 {
        self.kept.iter().map(|this_kept| this_kept.len).sum()
    }

    fn take(&mut self, length: u64, finished: u64) -> Option<Entry<B>> {
        let map_result = self
            .kept
            .iter()
            .enumerate()
            .filter(|(_, e)| e.len >= length && e.sent_in <= finished)
            .min_by_key(|(_, e)| e.len)
            .map(|(i, _)| i)?;
        self.reused += 1;
        Some(self.kept.swap_remove(map_result))
    }

    fn put(&mut self, record: Entry<B>, finished: u64) -> (Vec<Entry<B>>, Option<Entry<B>>) {
        if record.len > ONE_MOST {
            return (Vec::new(), Some(record));
        }
        let mut missing = Vec::new();
        while self.kept.len() >= MOST_COUNT || self.bytes() + record.len > MOST_BYTES {
            let idle = self
                .kept
                .iter()
                .enumerate()
                .filter(|(_, k)| k.sent_in <= finished)
                .min_by_key(|(_, k)| k.len)
                .map(|(i, _)| i);
            match idle {
                Some(this_idle) => missing.push(self.kept.swap_remove(this_idle)),
                None => return (missing, Some(record)),
            }
        }
        self.kept.push(record);
        (missing, None)
    }

    fn sweep(&mut self, finished: u64) -> Vec<Entry<B>> {
        let mut missing = Vec::new();
        let mut i = 0;
        while i < self.kept.len() {
            let e = &mut self.kept[i];
            if e.sent_in <= finished {
                e.idle_sweeps += 1;
                if e.idle_sweeps >= IDLE_SWEEPS {
                    missing.push(self.kept.swap_remove(i));
                    continue;
                }
            }
            i += 1;
        }
        missing
    }
}

static POOL: Mutex<Pool<ID3D12Resource>> = Mutex::new(Pool::new());

pub(super) fn make(expected: Want) -> Option<Made> {
    if !on() {
        return expected.make();
    }
    let Some(length) = expected.own_len() else {
        return expected.make();
    };
    let hit = POOL
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take(length, host::finished());
    if let Some(this_hit) = hit {
        return Some(Made::own_buffer(
            this_hit.buffer,
            this_hit.data,
            this_hit.len,
        ));
    }
    expected.with_len(grown(length)).make()
}

fn grown(length: u64) -> u64 {
    if length > ONE_MOST {
        return length;
    }
    (length + length / 8)
        .next_multiple_of(STEP)
        .min(ONE_MOST)
        .max(length)
}

pub(crate) fn keep(buffer: ID3D12Resource, number: u64) -> Option<ID3D12Resource> {
    if !on() {
        return Some(buffer);
    }
    // SAFETY: live D3D12 buffer.
    let length = unsafe { buffer.GetDesc() }.Width;
    if length > ONE_MOST {
        return Some(buffer);
    }
    let nothing = D3D12_RANGE { Begin: 0, End: 0 };
    let mut payload = ptr::null_mut();
    // SAFETY: upload buffer mapped persistently when created; nested Map/Unmap with empty read/written ranges
    // returns the same mapped pointer without altering mapping lifetime.
    let mapped = unsafe { buffer.Map(0, Some(&raw const nothing), Some(&mut payload)) }.is_ok();
    if !mapped || payload.is_null() {
        return Some(buffer);
    }
    // SAFETY: pairs with the nested Map above.
    unsafe { buffer.Unmap(0, Some(&raw const nothing)) };
    let record = Entry {
        buffer,
        data: payload.cast(),
        len: length,
        sent_in: number,
        idle_sweeps: 0,
    };
    let (missing, back) = POOL
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .put(record, host::finished());
    host::retire_release_many(
        missing
            .into_iter()
            .map(|this_gone| (this_gone.len as usize, this_gone.buffer)),
    );
    back.map(|this_back| this_back.buffer)
}

pub(super) fn sweep() {
    if !on() {
        return;
    }
    let missing = POOL
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .sweep(host::finished());
    host::retire_release_many(
        missing
            .into_iter()
            .map(|this_gone| (this_gone.len as usize, this_gone.buffer)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    fn e(identifier: u32, length: u64, sent_in: u64) -> Entry<u32> {
        Entry {
            buffer: identifier,
            data: ptr::null_mut(),
            len: length,
            sent_in,
            idle_sweeps: 0,
        }
    }

    const MB: u64 = 1 << 20;

    #[test]
    fn in_use_buffer_is_never_reused() {
        let mut pool = Pool::new();
        assert!(pool.put(e(1, 13 * MB, 10), 9).1.is_none());
        assert!(pool.take(12 * MB, 9).is_none());
        assert_eq!(
            pool.take(12 * MB, 10).map(|this_pool| this_pool.buffer),
            Some(1)
        );
        assert!(pool.kept.is_empty());
    }

    #[test]
    fn smallest_fitting_finished_buffer_is_reused() {
        let mut pool = Pool::new();
        for (identifier, length) in [(1, 20 * MB), (2, 13 * MB), (3, 11 * MB)] {
            assert!(pool.put(e(identifier, length, 1), 0).1.is_none());
        }
        assert_eq!(
            pool.take(12 * MB, 5).map(|this_pool| this_pool.buffer),
            Some(2)
        );
        assert_eq!(
            pool.take(12 * MB, 5).map(|this_pool| this_pool.buffer),
            Some(1)
        );
        assert!(pool.take(12 * MB, 5).is_none());
        assert_eq!(pool.reused, 2);
    }

    #[test]
    fn idle_buffers_evict_after_three_sweeps() {
        let mut pool = Pool::new();
        assert!(pool.put(e(1, 12 * MB, 5), 4).1.is_none());
        assert!(pool.put(e(2, 12 * MB, 50), 4).1.is_none());
        assert!(pool.sweep(10).is_empty());
        assert!(pool.sweep(10).is_empty());
        let missing = pool.sweep(10);
        assert_eq!(
            missing
                .iter()
                .map(|this_gone| this_gone.buffer)
                .collect::<Vec<_>>(),
            vec![1]
        );
        assert_eq!(pool.kept.len(), 1);
    }

    #[test]
    fn grown_rounds_up_with_headroom_up_to_cap() {
        assert_eq!(grown(12 * MB), 14 * MB);
        assert_eq!(grown(31 * MB), 32 * MB);
        assert_eq!(grown(40 * MB), 40 * MB);
    }
}
