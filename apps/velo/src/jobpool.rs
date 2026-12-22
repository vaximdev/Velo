//! The frame task graph's pool of parallel-for batch contexts
//! (`velo_game::hooks::JobPool`): how many the title's config gives it,
//! how many are in use, and, opt-in, more of them.
//!
//! Each batch of a parallel-for takes one context (0x9660 bytes) from a
//! lock-free free list made once at boot; the last of the batch's jobs to
//! finish gives it back. When every context is taken the next batch
//! asserts (`int3` at title+0x8F67E7, head index 0x1FFFE): run
//! play-20261205-204425 died so a few seconds into a screen share, with the
//! job workers short of CPU while batches kept being started.
//!
//! - `VELO_JOBPOOL_LOG` (on when unset or `1`; `0` turns it off): at boot,
//!   the count the title's pool-size lookup gives the pool and whether its
//!   config has an entry; every 5 s, the contexts in use and the peak seen
//!   since the last line (sampled every 2 ms, so a lower bound).
//! - `VELO_JOBPOOL_SCALE=<n>` (2 to 64; unset: [`DEFAULT_SCALE`], 4; `1`,
//!   `0`, `off` or empty: as the title has it): the pool is made with n
//!   times the count the lookup gives, at most [`MAX_COUNT`]. Each context
//!   is 38.5 KB (0x9660 bytes), made once at boot and kept. The default of
//!   4 is what our play setup ran with after a run whose pool ran out.
//!
//! The lookup (`sub_1450CEF40`) is the title's for every pool's size (1,326
//! calls) and its entry is a short `jz`, so it is not detoured: the pool's
//! maker's one call of it is retargeted ([`velo_loader::call_site`]), and
//! no other pool's size changes. With neither switch on, nothing is placed.

use std::env;
use std::mem;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};
use velo_game::hooks;

/// Bytes of one batch context (the maker's `mov r8d, 9660h`).
const ELEMENT_BYTES: u64 = 0x9660;
/// The most contexts a scaled pool gets: 4,096 (154 MiB). The title's
/// limits are far above it: a 17-bit index (0x1FFFE is the empty mark) and
/// the pool's u32 byte size (`count * 0x9660`, under 111,569 contexts).
const MAX_COUNT: u32 = 4096;
/// The largest scale taken.
const MAX_SCALE: u32 = 64;
/// The scale when `VELO_JOBPOOL_SCALE` is unset.
const DEFAULT_SCALE: u32 = 4;
/// How often the in-use count is read, and how often a line is written.
const SAMPLE_EVERY: Duration = Duration::from_millis(2);
const LINE_EVERY: Duration = Duration::from_secs(5);

/// The title's lookup, the pool's hash, and the scale (1: unchanged).
static LOOKUP: AtomicUsize = AtomicUsize::new(0);
static HASH: AtomicU32 = AtomicU32::new(0);
static SCALE: AtomicU32 = AtomicU32::new(1);

/// Whether the 2 ms polling log is on: opt-in with `VELO_JOBPOOL_LOG=1`
/// (off by default so `VELO_JOBPOOL_SCALE=4` has zero background thread cost).
fn log_on(value: Option<&str>) -> bool {
    value.is_some_and(|this_value| this_value.trim() == "1")
}

/// The scale `VELO_JOBPOOL_SCALE` asks for: [`DEFAULT_SCALE`] when unset,
/// `Ok(None)` (the title's count) for empty, `0`, `1`, `off`, `false` or
/// `no`, `Ok(Some(n))` for 2 to [`MAX_SCALE`] (more is taken as
/// [`MAX_SCALE`]), `Err` for anything else (then unchanged).
fn parse_scale(value: Option<&str>) -> Result<Option<u32>, String> {
    let Some(v) = value.map(str::trim) else {
        return Ok(Some(DEFAULT_SCALE));
    };
    if matches!(v.to_ascii_lowercase().as_str(), "" | "off" | "false" | "no") {
        return Ok(None);
    }
    match v.parse::<u32>() {
        Err(_) => Err(format!(
            "VELO_JOBPOOL_SCALE={v} is not a whole number from 0 to {MAX_SCALE}"
        )),
        Ok(0 | 1) => Ok(None),
        Ok(n) => Ok(Some(n.min(MAX_SCALE))),
    }
}

/// The count the pool is made with: `count` times `scale`, at most
/// [`MAX_COUNT`], never fewer than `count`.
fn scaled(total: u32, factor: u32) -> u32 {
    total.saturating_mul(factor).min(MAX_COUNT).max(total)
}

/// MiB of `count` contexts.
fn mib(total: u32) -> f64 {
    (u64::from(total) * ELEMENT_BYTES) as f64 / f64::from(1u32 << 20)
}

/// An entry of the title's pool-size config, a chained hash table as the
/// lookup walks it: `buckets` pointers at `table`, the bucket `hash %
/// buckets`; a node is `{u32 hash, u32 value, node* next}`.
#[repr(C)]
struct Node {
    hash: u32,
    value: u32,
    next: *const Node,
}

/// The raw value of `hash`'s entry (-1 is "the default"), or `None` with
/// no entry: what the lookup reads, for the log.
///
/// # Safety
/// `table` holds `buckets` node pointers (null-ended chains), as the
/// title's lookup takes them.
unsafe fn config_entry(table: *const *const Node, buckets: u32, digest: u32) -> Option<u32> {
    if buckets == 0 || table.is_null() {
        return None;
    }
    // SAFETY: by contract.
    let mut node = unsafe { table.add((digest % buckets) as usize).read() };
    while !node.is_null() {
        // SAFETY: a node of the chain, by contract.
        let this_node = unsafe { &*node };
        if this_node.hash == digest {
            return Some(this_node.value);
        }
        node = this_node.next;
    }
    None
}

/// In place of the pool maker's call of `sub_1450CEF40(table, buckets,
/// hash, default) -> count`: the lookup as it is, then, for the pool's
/// hash, the scale, and the count said once.
extern "system" fn size_looked_up(table: usize, buckets: u32, hash: u32, default: u32) -> u32 {
    // SAFETY: the title's lookup, with its own arguments.
    let lookup: extern "system" fn(usize, u32, u32, u32) -> u32 =
        unsafe { mem::transmute(LOOKUP.load(Ordering::Acquire)) };
    let count = lookup(table, buckets, hash, default);
    if hash != HASH.load(Ordering::Relaxed) {
        return count;
    }
    // SAFETY: the table the lookup just walked.
    let entry = unsafe { config_entry(table as *const *const Node, buckets, hash) };
    let entry = match entry {
        None => "no entry: the default".to_owned(),
        Some(u32::MAX) => "an entry of -1: the default".to_owned(),
        Some(this_entry) => format!("an entry of {this_entry}"),
    };
    let scale = SCALE.load(Ordering::Relaxed);
    let made = if scale > 1 {
        scaled(count, scale)
    } else {
        count
    };
    tracing::info!(
        "job pool: the title's config gives the frame task graph's batch contexts (pool {hash:#010x}, title+0x99aad38) \
         {count} ({entry}, default {default}; {:.1} MiB); made with {made} ({:.1} MiB){}",
        mib(count),
        mib(made),
        if scale > 1 {
            format!(", VELO_JOBPOOL_SCALE={scale}")
        } else {
            String::new()
        },
    );
    made
}

/// Where the pool's numbers are: the title's global (a pointer), and in
/// the pool its element size, count and contexts in use.
#[derive(Debug, Clone, Copy)]
struct Places {
    global: usize,
    element_size_at: usize,
    count_at: usize,
    in_use_at: usize,
}

/// The pool's numbers, read from the title: its element size, its count
/// and the contexts in use. `None` before boot makes it or after shutdown
/// frees it.
fn read_pool(places: Places) -> Option<[u32; 3]> {
    // SAFETY: the title's global, a pointer.
    let pool = unsafe { (places.global as *const usize).read_volatile() };
    if pool == 0 {
        return None;
    }
    // SAFETY: the pool object the global points at (made once at boot; at
    // shutdown the global is cleared after the pool is freed, so a read in
    // that window is of memory the title's allocator still maps).
    let read =
        |displacement: usize| unsafe { ((pool + displacement) as *const u32).read_volatile() };
    Some([
        read(places.element_size_at),
        read(places.count_at),
        read(places.in_use_at),
    ])
}

/// The in-use counts since the last line.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Window {
    count: u32,
    now: u32,
    peak: u32,
    /// Samples with every context taken.
    full: u32,
}

impl Window {
    fn sample(&mut self, total: u32, in_use: u32) {
        self.count = total;
        self.now = in_use;
        self.peak = self.peak.max(in_use);
        if total != 0 && in_use >= total {
            self.full += 1;
        }
    }

    fn text(&self) -> String {
        let full = if self.full > 0 {
            format!(
                "; every context taken in {} samples (the title asserts at title+0x8f67e7 when one more is asked for)",
                self.full
            )
        } else {
            String::new()
        };
        format!(
            "job pool: {} of {} batch contexts in use, peak {} in the last 5 s (sampled every 2 ms) (VELO_JOBPOOL_LOG){full}",
            self.now, self.count, self.peak
        )
    }
}

/// The 5 s lines, on a thread of ours, for as long as the run (or until
/// the pool is not the object the table says: then one warning).
fn sample(places: Places, element_size: u32) {
    let mut window = Window::default();
    let mut visited = false;
    let mut latest = Instant::now();
    loop {
        match read_pool(places) {
            Some([size, ..]) if size != element_size => {
                tracing::warn!(
                    "job pool: the pool's element size is {size:#x}, not {element_size:#x}: not the pool the table names; no more lines"
                );
                return;
            }
            Some([_, total, in_use]) => {
                visited = true;
                window.sample(total, in_use);
            }
            // Not made yet: look less often.
            None if !visited => thread::sleep(Duration::from_millis(50)),
            None => {}
        }
        if latest.elapsed() >= LINE_EVERY {
            if visited {
                tracing::info!("{}", window.text());
            }
            window = Window {
                count: window.count,
                ..Window::default()
            };
            latest = Instant::now();
        }
        thread::sleep(SAMPLE_EVERY);
    }
}

/// Retargets the pool maker's size lookup (when either switch is on) and
/// starts the 5 s lines (when the log is on), in the image at `base`, if it
/// is a build we have the pool for. Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let log = log_on(env::var("VELO_JOBPOOL_LOG").ok().as_deref());
    let scale = match parse_scale(env::var("VELO_JOBPOOL_SCALE").ok().as_deref()) {
        Ok(factor) => factor,
        Err(e) => {
            tracing::warn!("job pool: {e}; the pool is made as the title has it");
            None
        }
    };
    if !log && scale.is_none() {
        return;
    }
    let Some(p) = hooks::hooks(blake3_hex).and_then(|value| value.job_pool) else {
        tracing::warn!(
            "hook: none for this build (job pool): no VELO_JOBPOOL_LOG / VELO_JOBPOOL_SCALE"
        );
        return;
    };
    LOOKUP.store(base + p.lookup, Ordering::Release);
    HASH.store(p.hash, Ordering::Relaxed);
    SCALE.store(scale.unwrap_or(1), Ordering::Relaxed);
    // SAFETY: the table is for this exact image (its hash), mapped at `base`; the call's bytes
    // are compared by `call_site`; the hook has the lookup's signature; no title code runs yet.
    match unsafe {
        velo_loader::call_site(
            base + p.size_lookup.rva,
            &p.size_lookup.bytes,
            size_looked_up as *const () as usize,
        )
    } {
        Ok(()) => tracing::debug!(
            "hook: the job pool's size lookup at title+{:#x} (scale {})",
            p.size_lookup.rva,
            scale.unwrap_or(1)
        ),
        Err(e) => tracing::warn!(
            "hook: the job pool's size lookup at title+{:#x} not placed: {e}; the pool is made as the title has it",
            p.size_lookup.rva
        ),
    }
    if log {
        let places = Places {
            global: base + p.pool,
            element_size_at: p.element_size_at,
            count_at: p.count_at,
            in_use_at: p.in_use_at,
        };
        let element_size = p.element_size;
        if let Err(e) = Builder::new()
            .name("velo jobpool".into())
            .spawn(move || sample(places, element_size))
        {
            tracing::warn!("job pool: no 5 s lines: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_is_opt_in_with_one() {
        assert!(!log_on(None));
        assert!(log_on(Some("1")));
        assert!(log_on(Some(" 1 ")));
        assert!(!log_on(Some("0")));
        assert!(!log_on(Some("")));
        assert!(!log_on(Some("yes")));
    }

    #[test]
    fn scale_parses() {
        // Unset: the default scale, 4.
        assert_eq!(parse_scale(None), Ok(Some(DEFAULT_SCALE)));
        assert_eq!(DEFAULT_SCALE, 4);
        // 0, 1 and the off words: the title's own count.
        assert_eq!(parse_scale(Some("")), Ok(None));
        assert_eq!(parse_scale(Some("0")), Ok(None));
        assert_eq!(parse_scale(Some("0 ")), Ok(None));
        assert_eq!(parse_scale(Some("1")), Ok(None));
        assert_eq!(parse_scale(Some("off")), Ok(None));
        assert_eq!(parse_scale(Some("4")), Ok(Some(4)));
        assert_eq!(parse_scale(Some(" 8 ")), Ok(Some(8)));
        assert_eq!(parse_scale(Some("1000")), Ok(Some(MAX_SCALE)));
        assert!(parse_scale(Some("on")).is_err());
        assert!(parse_scale(Some("-2")).is_err());
        assert!(parse_scale(Some("2.5")).is_err());
    }

    #[test]
    fn scaled_is_capped_and_never_fewer() {
        assert_eq!(scaled(1, 4), 4);
        assert_eq!(scaled(64, 4), 256);
        assert_eq!(scaled(2000, 4), MAX_COUNT);
        assert_eq!(scaled(u32::MAX, 64), u32::MAX);
        assert_eq!(scaled(5000, 2), 5000);
        // The title's own limits: the byte size in a u32, the index in 17 bits.
        assert!(u64::from(MAX_COUNT) * ELEMENT_BYTES <= u64::from(u32::MAX));
        assert!(MAX_COUNT < 0x1_FFFE);
    }

    #[test]
    fn mib_of_contexts() {
        assert!((mib(4) - 4.0 * 38496.0 / 1048576.0).abs() < 1e-9);
        assert!((mib(MAX_COUNT) - 150.375).abs() < 1e-9);
    }

    #[test]
    fn config_entry_walks_the_chain() {
        let node = Node {
            hash: 0x2B86_8553,
            value: 48,
            next: std::ptr::null(),
        };
        let this_node = Node {
            hash: 0x1234_5678,
            value: u32::MAX,
            next: &node,
        };
        let first = Node {
            hash: 7,
            value: 3,
            next: &this_node,
        };
        let mut table = [std::ptr::null::<Node>(); 4];
        // All three in one bucket, the pool's last.
        table[(0x2B86_8553u32 % 4) as usize] = &first;
        // SAFETY: the table and nodes above.
        unsafe {
            assert_eq!(config_entry(table.as_ptr(), 4, 0x2B86_8553), Some(48));
            assert_eq!(config_entry(table.as_ptr(), 0, 0x2B86_8553), None);
            assert_eq!(config_entry(table.as_ptr(), 4, 0x2B86_8557), None);
            assert_eq!(config_entry(table.as_ptr(), 4, 99), None);
        }
        let mut another = [std::ptr::null::<Node>(); 4];
        another[(0x1234_5678u32 % 4) as usize] = &this_node;
        // SAFETY: as above.
        assert_eq!(
            unsafe { config_entry(another.as_ptr(), 4, 0x1234_5678) },
            Some(u32::MAX)
        );
    }

    #[test]
    fn window_keeps_the_peak_and_full_samples() {
        let mut window = Window::default();
        window.sample(8, 3);
        window.sample(8, 8);
        window.sample(8, 2);
        assert_eq!(
            window,
            Window {
                count: 8,
                now: 2,
                peak: 8,
                full: 1
            }
        );
        assert!(
            window
                .text()
                .starts_with("job pool: 2 of 8 batch contexts in use, peak 8 in the last 5 s"),
            "{}",
            window.text()
        );
        assert!(window.text().contains("every context taken in 1 samples"));
        let mut quiet = Window::default();
        quiet.sample(8, 1);
        assert!(!quiet.text().contains("every context"));
    }

    #[test]
    fn read_pool_reads_the_title_object() {
        let mut pool = [0u32; 8];
        pool[2] = 0x9660; // +0x8
        pool[3] = 64; // +0xC
        pool[4] = 17; // +0x10
        let object: usize = pool.as_mut_ptr() as usize;
        let none: usize = 0;
        let location = |global: &usize| Places {
            global: global as *const usize as usize,
            element_size_at: 8,
            count_at: 0xC,
            in_use_at: 0x10,
        };
        assert_eq!(read_pool(location(&object)), Some([0x9660, 64, 17]));
        assert_eq!(read_pool(location(&none)), None);
    }
}
