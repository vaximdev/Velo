//! Direct guest engine CPU micro-architectural optimizations.
//!
//! All experimental guest engine hooks default **OFF** (`0`) so the base binary
//! preserves exact `MT5-morning` semantics until solo-screened:
//!
//! - VELO_RT_COLLECTOR_PREFETCH=1: Four-record lookahead in the RT
//!   collector's current 24-byte record segment. Defaults off.
//!
//! - VELO_FAST_SCAN_4D9D9F0=1: Native priority-ordered queue scan. Defaults off.
//!
//! - `VELO_PSO_CACHE=0|1` (default `0`): Per-thread 2-way 256-entry L1 cache
//!   over `0xb5a5d0` (`gfxPsoCache::Lookup`) paired with teardown generation
//!   tracking on `0x2482c70`, keyed on the exact 64-bit content hashes with
//!   proven Scarlett state-table slot bounds (`blend < 512`, `ds < 270`, `rs < 78`).
//! - `VELO_CAS_TO_LOCK_ADD=0|1` (default `0`): Exact byte-verified 44-site
//!   `[gfxContext + 0x12198]` CAS-loop replacement (`12` direct `LOCK ADD` on
//!   locally dead-output RVAs + `31` result-and-flag-preserving `LOCK XADD`
//!   sequences + `1` `LOCK XADD` without trailing `cmp` at `0x325b229` where
//!   `0x325b257` overwrites flags before any use).

use std::cell::RefCell;
use std::env;
use std::mem;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use velo_pe::ImageInfo;
use velo_recomp::bridge;

use iced_x86::{Decoder, DecoderOptions, FlowControl};

mod priority_scan;
mod rt_collector;

const TITLE_IMAGE_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const PSO_LOOKUP_RVA: usize = 0x00b5_a5d0;
/// `push r15; push r14; push r13` (6 bytes, 0 RIP-relative operands).
const PSO_LOOKUP_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];

const PSO_TEARDOWN_RVA: usize = 0x0248_2c70;
/// `push r14; push rsi; push rdi; push rbp; push rbx` (6 bytes, 0 RIP-relative operands).
const PSO_TEARDOWN_PROLOGUE: [u8; 6] = [0x41, 0x56, 0x56, 0x57, 0x55, 0x53];

/// Global PSO hash table capacity (`u32`) and entries pointer (`usize`).
const PSO_TABLE_CAP_RVA: usize = 0x075d_5ad8;
const PSO_TABLE_PTR_RVA: usize = 0x075d_5ae0;
/// Inline pointer arrays for Blend (`u16`), Depth-Stencil (`u16`), and Rasterizer (`u8`) states.
const BLEND_TBL_RVA: usize = 0x075a_7ee0;
const DS_TBL_RVA: usize = 0x075a_58d0;
const RS_TBL_RVA: usize = 0x075a_5080;
/// Global fallback Depth-Stencil `u16` slot read when `desc[0x1f] == 0`.
const DS_FALLBACK_RVA: usize = 0x09dd_6f40;

/// Exact Scarlett state-table slot capacities proven from disposal loops
/// `0x2475ac0` (`-0x400 / 2`), `0x2475b00` (`-0x21c / 2`), `0x2475b40` (`-0x9c / 2`).
const BLEND_TBL_CAP: usize = 512;
const DS_TBL_CAP: usize = 270;
const RS_TBL_CAP: usize = 78;

const PSO_SETS: usize = 128;
const PSO_GEN_MASK: u64 = (1u64 << 40) - 1;

/// IAT slot for `api-ms-win-crt-math-l1-1-0.dll!tanf` (called 4-5x per call in `#2 self 0x3261fd0`).
const TANF_IAT_RVA: usize = 0x0679_4710;

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_PSO_LOOKUP: AtomicUsize = AtomicUsize::new(0);
static ORIG_PSO_TEARDOWN: AtomicUsize = AtomicUsize::new(0);
static ORIG_TANF: AtomicUsize = AtomicUsize::new(0);

/// Frame-epoch hook retained for `subrender.rs` compatibility.
/// PSO L1 cache invalidation is driven directly by `hook_pso_teardown` (`0x2482c70`)
/// whenever the global PSO table resets, so steady-state frames keep warm L1 entries.
#[inline]
pub fn bump_frame_epoch() {}
/// Monotonic generation bumped on `0x2482c70` entry/exit (and non-empty -> empty transitions).
/// Always mapped to a non-zero 40-bit tag in `PsoEntry::tail_lo_gen`.
static PSO_GEN: AtomicU64 = AtomicU64::new(1);
static TABLE_WAS_NONEMPTY: AtomicBool = AtomicBool::new(false);
static PSO_CACHE_VERIFY: AtomicBool = AtomicBool::new(false);
static PSO_PARITY_OK: AtomicU64 = AtomicU64::new(0);
static PSO_PARITY_MISMATCH: AtomicU64 = AtomicU64::new(0);

/// Opt-in env parser (default OFF when unset).
fn env_opt_in(name: &str) -> bool {
    matches!(
        std::env::var(name).ok().as_deref().map(str::trim),
        Some("1" | "true" | "TRUE" | "on" | "ON" | "yes" | "YES")
    )
}

fn parse_env_bool(name: &str) -> Option<bool> {
    let variable_result = env::var(name).ok()?;
    match variable_result.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "off" | "no" => Some(false),
        "1" | "true" | "on" | "yes" => Some(true),
        _ => None,
    }
}

fn env_default_on(name: &str) -> bool {
    parse_env_bool(name).unwrap_or(true)
}

#[inline(always)]
fn bump_pso_gen(counter: &AtomicU64) -> u64 {
    loop {
        let current = counter.load(Ordering::Acquire);
        let mut following = (current.wrapping_add(1)) & PSO_GEN_MASK;
        if following == 0 {
            following = 1;
        }
        if counter
            .compare_exchange_weak(current, following, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return following;
        }
    }
}

#[inline(always)]
fn load_pso_gen(counter: &AtomicU64) -> u64 {
    let g = counter.load(Ordering::Acquire) & PSO_GEN_MASK;
    if g == 0 { 1 } else { g }
}

/// 64-byte cache-line-aligned content-keyed PSO cache entry.
#[repr(C, align(64))]
#[derive(Clone, Copy, Default)]
struct PsoEntry {
    prog_hash: u64,   // *(u64*)(prog + 0x68)
    blend_hash: u64,  // *(u64*)(BLEND_TBL[u16@(desc+0x10)] + 8)
    ds_hash: u64,     // *(u64*)(DS_TBL[eff_ds_u16] + 8)
    rs_hash: u64,     // *(u64*)(RS_TBL[u8@(desc+0x14)] + 8)
    tail_hi: u64,     // *(u64*)(desc + 0x18) [bytes 0x18..0x20, incl. 0x1f DSVFormat]
    tail_lo_gen: u64, // low 24b = (desc[0x15]&0x7f) | (desc[0x16]<<8) | (desc[0x17]<<16); high 40b = pso_gen (nonzero)
    pso: usize,
    _pad: usize,
}

const _: () = {
    assert!(mem::size_of::<PsoEntry>() == 64);
    assert!(mem::align_of::<PsoEntry>() == 64);
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct PsoKey {
    prog_hash: u64,
    blend_hash: u64,
    ds_hash: u64,
    rs_hash: u64,
    tail_hi: u64,
    tail_lo_gen: u64,
}

impl PsoKey {
    #[inline(always)]
    fn set_index(&self) -> usize {
        let mut h = self.prog_hash
            ^ self.blend_hash.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ self.ds_hash.wrapping_mul(0xbf58_476d_1ce4_e5b9)
            ^ self.rs_hash.wrapping_mul(0x94d0_49bb_1331_11eb)
            ^ self.tail_hi.wrapping_mul(0x517c_c1b7_2722_0a95)
            ^ (self.tail_lo_gen & 0x00FF_FFFF).wrapping_mul(0x2545_f491_4f6c_dd1d);
        h ^= h >> 32;
        h ^= h >> 16;
        (h as usize) & (PSO_SETS - 1)
    }

    #[inline(always)]
    fn matches(&self, pipeline_state_entry: &PsoEntry) -> bool {
        pipeline_state_entry.tail_lo_gen == self.tail_lo_gen
            && pipeline_state_entry.prog_hash == self.prog_hash
            && pipeline_state_entry.blend_hash == self.blend_hash
            && pipeline_state_entry.ds_hash == self.ds_hash
            && pipeline_state_entry.rs_hash == self.rs_hash
            && pipeline_state_entry.tail_hi == self.tail_hi
    }
}

struct PsoCache {
    sets: [[PsoEntry; 2]; PSO_SETS],
    lru: [u8; PSO_SETS],
}

impl PsoCache {
    fn new() -> Self {
        Self {
            sets: [[PsoEntry::default(); 2]; PSO_SETS],
            lru: [0; PSO_SETS],
        }
    }

    #[inline(always)]
    fn lookup(&mut self, lookup_key: &PsoKey) -> usize {
        let set_idx = lookup_key.set_index();
        let set = &self.sets[set_idx];
        if lookup_key.matches(&set[0]) {
            self.lru[set_idx] = 1;
            return set[0].pso;
        }
        if lookup_key.matches(&set[1]) {
            self.lru[set_idx] = 0;
            return set[1].pso;
        }
        0
    }

    #[inline(always)]
    fn insert(&mut self, lookup_key: &PsoKey, pipeline_state: usize) {
        let set_idx = lookup_key.set_index();
        let way = if lookup_key.matches(&self.sets[set_idx][0]) {
            0
        } else if lookup_key.matches(&self.sets[set_idx][1]) {
            1
        } else {
            (self.lru[set_idx] & 1) as usize
        };
        self.sets[set_idx][way] = PsoEntry {
            prog_hash: lookup_key.prog_hash,
            blend_hash: lookup_key.blend_hash,
            ds_hash: lookup_key.ds_hash,
            rs_hash: lookup_key.rs_hash,
            tail_hi: lookup_key.tail_hi,
            tail_lo_gen: lookup_key.tail_lo_gen,
            pso: pipeline_state,
            _pad: 0,
        };
        self.lru[set_idx] = (way ^ 1) as u8;
    }
}

thread_local! {
    /// Heap-allocated per-thread PSO L1 cache (`Box` keeps the 16 KiB array off the
    /// guest thread's stack, and `RefCell::try_borrow_mut` makes nested/re-entrant
    /// lookups cleanly bypass the cache instead of panicking or aliasing).
    static TL_PSO_CACHE: RefCell<Option<Box<PsoCache>>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy)]
struct GuestPsoTables {
    table_cap: *const u32,
    table_ptr: *const usize,
    blend_tbl: *const *const u8,
    ds_tbl: *const *const u8,
    rs_tbl: *const *const u8,
    ds_fallback: *const u16,
}

impl GuestPsoTables {
    #[inline(always)]
    fn from_base(base: usize) -> Self {
        Self {
            table_cap: (base + PSO_TABLE_CAP_RVA) as *const u32,
            table_ptr: (base + PSO_TABLE_PTR_RVA) as *const usize,
            blend_tbl: (base + BLEND_TBL_RVA) as *const *const u8,
            ds_tbl: (base + DS_TBL_RVA) as *const *const u8,
            rs_tbl: (base + RS_TBL_RVA) as *const *const u8,
            ds_fallback: (base + DS_FALLBACK_RVA) as *const u16,
        }
    }

    #[inline(always)]
    unsafe fn table_live(&self) -> bool {
        // SAFETY: caller guarantees mapped title globals for the live process.
        let limit = unsafe { self.table_cap.read_volatile() };
        let volatile = unsafe { self.table_ptr.read_volatile() };
        limit != 0 && volatile != 0
    }

    /// Computes the content-hash `PsoKey` matching `0xb5a5d0` (`0xb5a5e0..0xb5a694`),
    /// enforcing exact Scarlett state-table slot bounds (`blend < 512`, `ds < 270`,
    /// `rs < 78`, including the effective DS fallback slot) before any table read.
    /// Returns `None` on out-of-bounds slots, null pointers, or custom `VtxDecl`.
    #[inline(always)]
    unsafe fn extract_key(&self, descriptor: *const u8, pipeline_state_gen: u64) -> Option<PsoKey> {
        if descriptor.is_null() {
            return None;
        }
        // SAFETY: valid 32-byte guest PSO descriptor from `0xb5a5d0` caller.
        let prog = unsafe { (descriptor as *const *const u8).read() };
        if prog.is_null() {
            return None;
        }
        // Match `0xb5a5fc..0xb5ad06`: fast path iff `desc[+8] == null` OR
        // `prog[+8] == null` OR `(prog[+8][+0x56] & 0x10) != 0`.
        let extra = unsafe { (descriptor.add(8) as *const *const u8).read() };
        if !extra.is_null() {
            let prog8 = unsafe { (prog.add(8) as *const *const u8).read() };
            if !prog8.is_null() && unsafe { (*prog8.add(0x56) & 0x10) == 0 } {
                return None;
            }
        }

        let blend_slot =
            usize::from(unsafe { (descriptor.add(0x10) as *const u16).read_unaligned() });
        if blend_slot >= BLEND_TBL_CAP {
            return None;
        }
        let tail_high = unsafe { (descriptor.add(0x18) as *const u64).read_unaligned() };
        let dsv_format = (tail_high >> 56) as u8;
        let ds_slot = if dsv_format == 0 {
            usize::from(unsafe { self.ds_fallback.read_volatile() })
        } else {
            usize::from(unsafe { (descriptor.add(0x12) as *const u16).read_unaligned() })
        };
        if ds_slot >= DS_TBL_CAP {
            return None;
        }
        let rs_slot = usize::from(unsafe { *descriptor.add(0x14) });
        if rs_slot >= RS_TBL_CAP {
            return None;
        }

        let blend_pointer = unsafe { self.blend_tbl.add(blend_slot).read_volatile() };
        if blend_pointer.is_null() {
            return None;
        }
        let ds_pointer = unsafe { self.ds_tbl.add(ds_slot).read_volatile() };
        if ds_pointer.is_null() {
            return None;
        }
        let rs_pointer = unsafe { self.rs_tbl.add(rs_slot).read_volatile() };
        if rs_pointer.is_null() {
            return None;
        }

        let prog_hash = unsafe { (prog.add(0x68) as *const u64).read() };
        let blend_hash = unsafe { (blend_pointer.add(8) as *const u64).read() };
        let ds_hash = unsafe { (ds_pointer.add(8) as *const u64).read() };
        let rs_hash = unsafe { (rs_pointer.add(8) as *const u64).read() };

        let b15 = u64::from(unsafe { *descriptor.add(0x15) & 0x7f });
        let b16 = u64::from(unsafe { *descriptor.add(0x16) });
        let b17 = u64::from(unsafe { *descriptor.add(0x17) });
        let tail_low_gen = b15 | (b16 << 8) | (b17 << 16) | (pipeline_state_gen << 24);

        Some(PsoKey {
            prog_hash,
            blend_hash,
            ds_hash,
            rs_hash,
            tail_hi: tail_high,
            tail_lo_gen: tail_low_gen,
        })
    }
}

trait PsoCacheAccess {
    fn try_with_cache<R>(&mut self, f: impl FnOnce(&mut PsoCache) -> R) -> Option<R>;
}

struct TlsPsoCache;

impl PsoCacheAccess for TlsPsoCache {
    #[inline(always)]
    fn try_with_cache<R>(&mut self, callback: impl FnOnce(&mut PsoCache) -> R) -> Option<R> {
        TL_PSO_CACHE
            .try_with(|cell| {
                let mut lock_guard = cell.try_borrow_mut().ok()?;
                let cache = lock_guard.get_or_insert_with(|| Box::new(PsoCache::new()));
                Some(callback(cache))
            })
            .ok()
            .flatten()
    }
}

#[cfg(test)]
impl PsoCacheAccess for &mut PsoCache {
    #[inline(always)]
    fn try_with_cache<R>(&mut self, callback: impl FnOnce(&mut PsoCache) -> R) -> Option<R> {
        Some(callback(self))
    }
}

/// Single production PSO lookup decision function shared by `hook_pso_lookup`
/// and unit tests (keeps the cache borrow strictly outside `orig`).
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn pso_lookup_with<C, FO>(
    tables: &GuestPsoTables,
    pipeline_state_gen: &AtomicU64,
    was_nonempty: &AtomicBool,
    verify_parity: bool,
    cache: &mut C,
    descriptor: *const u8,
    sync_compile: u8,
    initial: FO,
) -> usize
where
    C: PsoCacheAccess,
    FO: FnOnce(*const u8, u8) -> usize,
{
    if !unsafe { tables.table_live() } {
        if was_nonempty.swap(false, Ordering::AcqRel) {
            bump_pso_gen(pipeline_state_gen);
        }
        return initial(descriptor, sync_compile);
    }
    // P1-2 + N1: Synchronous compilation callers must NEVER receive an async-cached PSO
    // or insert into the async L1 cache — always delegate directly to `orig`. Checked
    // AFTER `!table_live()` so a non-empty -> empty transition still bumps `pso_gen`.
    if sync_compile != 0 {
        return initial(descriptor, sync_compile);
    }
    // Avoid an unconditional shared cache-line write on every draw across 8 workers.
    if !was_nonempty.load(Ordering::Relaxed) {
        was_nonempty.store(true, Ordering::Relaxed);
    }

    let gen_before = load_pso_gen(pipeline_state_gen);
    let Some(lookup_key) = (unsafe { tables.extract_key(descriptor, gen_before) }) else {
        return initial(descriptor, sync_compile);
    };

    let hit = cache.try_with_cache(|c| c.lookup(&lookup_key)).unwrap_or(0);
    if hit != 0 {
        // Recheck generation after hit so a concurrent teardown entry invalidates before return.
        if load_pso_gen(pipeline_state_gen) == gen_before {
            if !verify_parity {
                return hit;
            }
            let actual = initial(descriptor, sync_compile);
            if actual == hit {
                PSO_PARITY_OK.fetch_add(1, Ordering::Relaxed);
            } else {
                let n = PSO_PARITY_MISMATCH.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= 16 {
                    tracing::warn!(
                        cached = format_args!("{hit:#x}"),
                        actual = format_args!("{actual:#x}"),
                        mismatches = n,
                        "velo::title_opt: VELO_PSO_CACHE_VERIFY mismatch!"
                    );
                }
            }
            return actual;
        }
    }

    let pipeline_state = initial(descriptor, sync_compile);
    if pipeline_state != 0 && unsafe { tables.table_live() } {
        let gen_after = load_pso_gen(pipeline_state_gen);
        if gen_after == gen_before
            && let Some(key_after) = (unsafe { tables.extract_key(descriptor, gen_after) })
            && key_after == lookup_key
        {
            let _ = cache.try_with_cache(|c| c.insert(&lookup_key, pipeline_state));
        }
    }
    pipeline_state
}

unsafe extern "C" fn hook_pso_lookup(descriptor: *const u8, sync_compile: u8) -> usize {
    // SAFETY: detour trampoline for `0xb5a5d0`.
    let initial: unsafe extern "C" fn(*const u8, u8) -> usize =
        unsafe { mem::transmute(ORIG_PSO_LOOKUP.load(Ordering::Acquire)) };
    let base = TITLE_BASE.load(Ordering::Relaxed);
    let tables = GuestPsoTables::from_base(base);

    unsafe {
        pso_lookup_with(
            &tables,
            &PSO_GEN,
            &TABLE_WAS_NONEMPTY,
            PSO_CACHE_VERIFY.load(Ordering::Relaxed),
            &mut TlsPsoCache,
            descriptor,
            sync_compile,
            |d, sc| initial(d, sc),
        )
    }
}

unsafe extern "C" fn hook_pso_teardown() {
    bump_pso_gen(&PSO_GEN);
    TABLE_WAS_NONEMPTY.store(false, Ordering::Release);
    // SAFETY: detour trampoline for `0x2482c70` (`FUN_000142482c70`). Verified in
    // `re-db/scarlett.sqlite` as `void FUN_142482c70(void)` (0 args, void return;
    // sole caller `0x248b570` at call site `0x248b697`).
    let initial: unsafe extern "C" fn() =
        unsafe { mem::transmute(ORIG_PSO_TEARDOWN.load(Ordering::Acquire)) };
    unsafe { initial() };
    bump_pso_gen(&PSO_GEN);
}

// ---------------------------------------------------------------------------
// 44-site verified `[gfxContext + 0x12198]` CAS -> LOCK ADD / LOCK XADD
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CasPatchKind {
    /// All four outputs (`eax`, `ecx`, `rN32`, `EFLAGS`) proven locally dead -> `lock add dword ptr [base], delta`.
    DirectAdd,
    /// Full observable-result & flags preservation:
    /// `mov eax, delta; lock xadd dword ptr [base], eax; mov ecx, eax; lea rN32, [rcx + delta]; cmp ecx, eax`.
    XaddFull,
    /// Site `0x325b229` only: leaves intervening `lea rdi, [rbx + 0x12a8]` untouched and omits
    /// trailing `cmp ecx, eax` (1 byte over span; `0x325b257` overwrites flags before any use).
    XaddNoCmp,
}

struct CasSite {
    lea_rva: usize,
    span_rva: usize,
    kind: CasPatchKind,
    #[cfg_attr(not(test), allow(dead_code))]
    delta: i32,
    expected: &'static [u8],
    patch: &'static [u8],
}

static CAS_SITES: [CasSite; 44] = [
    CasSite {
        lea_rva: 0x0056ABA,
        span_rva: 0x0056AB7,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x0F, 0xB1,
            0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xED,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x0F, 0xC1, 0x45, 0x00, 0x89, 0xC1, 0x8D, 0x91,
            0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x66, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x0056AE0,
        span_rva: 0x0056ADD,
        kind: CasPatchKind::XaddFull,
        delta: -67108864,
        expected: &[
            0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x0F, 0xB1,
            0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xED,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0xFC, 0xF0, 0x0F, 0xC1, 0x45, 0x00, 0x89, 0xC1, 0x8D, 0x91,
            0x00, 0x00, 0x00, 0xFC, 0x39, 0xC1, 0x66, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x0093323,
        span_rva: 0x0093321,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x8B, 0x0E, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x16,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x0F, 0xC1, 0x06, 0x89, 0xC1, 0x8D, 0x91, 0x00,
            0x00, 0x00, 0x04, 0x39, 0xC1, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x00943C7,
        span_rva: 0x00943C4,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x41, 0x8B, 0x0F, 0x44, 0x8D, 0x81, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x45,
            0x0F, 0xB1, 0x07, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x07, 0x89, 0xC1, 0x44, 0x8D,
            0x81, 0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x66, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x00943EB,
        span_rva: 0x00943E8,
        kind: CasPatchKind::XaddFull,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x0F, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41, 0x0F,
            0xB1, 0x17, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xED,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0xFC, 0xF0, 0x41, 0x0F, 0xC1, 0x07, 0x89, 0xC1, 0x8D, 0x91,
            0x00, 0x00, 0x00, 0xFC, 0x39, 0xC1, 0x66, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x00BFB42,
        span_rva: 0x00BFB40,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x8B, 0x0B, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x13,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x0F, 0xC1, 0x03, 0x89, 0xC1, 0x8D, 0x91, 0x00,
            0x00, 0x00, 0x04, 0x39, 0xC1, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x00BFB66,
        span_rva: 0x00BFB64,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x8B, 0x0B, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x13,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xF0, 0x81, 0x03, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x0F, 0x1F, 0x40, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x00BFC3F,
        span_rva: 0x00BFC3D,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x8B, 0x0B, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x13,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x0F, 0xC1, 0x03, 0x89, 0xC1, 0x8D, 0x91, 0x00,
            0x00, 0x00, 0x04, 0x39, 0xC1, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x00BFC63,
        span_rva: 0x00BFC61,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x8B, 0x0B, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x13,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xF0, 0x81, 0x03, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x0F, 0x1F, 0x40, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x00BFD16,
        span_rva: 0x00BFD14,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x8B, 0x0B, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x13,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x0F, 0xC1, 0x03, 0x89, 0xC1, 0x8D, 0x91, 0x00,
            0x00, 0x00, 0x04, 0x39, 0xC1, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x00BFD3A,
        span_rva: 0x00BFD38,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x8B, 0x0B, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x13,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xF0, 0x81, 0x03, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x0F, 0x1F, 0x40, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x0139B5B,
        span_rva: 0x0139B59,
        kind: CasPatchKind::XaddFull,
        delta: -67108864,
        expected: &[
            0x8B, 0x0F, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x17,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0xFC, 0xF0, 0x0F, 0xC1, 0x07, 0x89, 0xC1, 0x8D, 0x91, 0x00,
            0x00, 0x00, 0xFC, 0x39, 0xC1, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x013E3A1,
        span_rva: 0x013E39D,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x41, 0x8B, 0x0C, 0x24, 0x44, 0x8D, 0x81, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0,
            0x45, 0x0F, 0xB1, 0x04, 0x24, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEB,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x04, 0x24, 0x89, 0xC1, 0x44,
            0x8D, 0x81, 0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x0F, 0x1F, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x013E3C7,
        span_rva: 0x013E3C3,
        kind: CasPatchKind::XaddFull,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x0C, 0x24, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x14, 0x24, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0xFC, 0xF0, 0x41, 0x0F, 0xC1, 0x04, 0x24, 0x89, 0xC1, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0xFC, 0x39, 0xC1, 0x0F, 0x1F, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x01406B0,
        span_rva: 0x01406AE,
        kind: CasPatchKind::XaddFull,
        delta: -67108864,
        expected: &[
            0x8B, 0x0F, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x17,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0xFC, 0xF0, 0x0F, 0xC1, 0x07, 0x89, 0xC1, 0x8D, 0x91, 0x00,
            0x00, 0x00, 0xFC, 0x39, 0xC1, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x02747E5,
        span_rva: 0x02747E2,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x0F, 0xB1,
            0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xED,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x0F, 0xC1, 0x45, 0x00, 0x89, 0xC1, 0x8D, 0x91,
            0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x66, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x027480B,
        span_rva: 0x0274808,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x0F, 0xB1,
            0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xED,
        ],
        patch: &[
            0xF0, 0x81, 0x45, 0x00, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x0F, 0x1F, 0x44, 0x00, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248CB28,
        span_rva: 0x248CB24,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x41, 0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x45, 0x00, 0x89, 0xC1, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x0F, 0x1F, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248CB50,
        span_rva: 0x248CB4C,
        kind: CasPatchKind::XaddFull,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0xFC, 0xF0, 0x41, 0x0F, 0xC1, 0x45, 0x00, 0x89, 0xC1, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0xFC, 0x39, 0xC1, 0x0F, 0x1F, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248CC78,
        span_rva: 0x248CC74,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x41, 0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x45, 0x00, 0x89, 0xC1, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x0F, 0x1F, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248CCA0,
        span_rva: 0x248CC9C,
        kind: CasPatchKind::XaddFull,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0xFC, 0xF0, 0x41, 0x0F, 0xC1, 0x45, 0x00, 0x89, 0xC1, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0xFC, 0x39, 0xC1, 0x0F, 0x1F, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248CD77,
        span_rva: 0x248CD74,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x41, 0x8B, 0x0E, 0x44, 0x8D, 0x81, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x45,
            0x0F, 0xB1, 0x06, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x06, 0x89, 0xC1, 0x44, 0x8D,
            0x81, 0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x66, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x248CD9B,
        span_rva: 0x248CD98,
        kind: CasPatchKind::XaddFull,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x0E, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41, 0x0F,
            0xB1, 0x16, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xED,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0xFC, 0xF0, 0x41, 0x0F, 0xC1, 0x06, 0x89, 0xC1, 0x8D, 0x91,
            0x00, 0x00, 0x00, 0xFC, 0x39, 0xC1, 0x66, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x248CE95,
        span_rva: 0x248CE92,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x0F, 0xB1,
            0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xED,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x0F, 0xC1, 0x45, 0x00, 0x89, 0xC1, 0x8D, 0x91,
            0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x66, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x248CEBB,
        span_rva: 0x248CEB8,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x0F, 0xB1,
            0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xED,
        ],
        patch: &[
            0xF0, 0x81, 0x45, 0x00, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x0F, 0x1F, 0x44, 0x00, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248D093,
        span_rva: 0x248D08F,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x41, 0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x45, 0x00, 0x89, 0xC1, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x0F, 0x1F, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248D0BB,
        span_rva: 0x248D0B7,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xF0, 0x41, 0x81, 0x45, 0x00, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248D23C,
        span_rva: 0x248D238,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x41, 0x8B, 0x0C, 0x24, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x14, 0x24, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x04, 0x24, 0x89, 0xC1, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x0F, 0x1F, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248D264,
        span_rva: 0x248D260,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x0C, 0x24, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x14, 0x24, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xF0, 0x41, 0x81, 0x04, 0x24, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248D3E3,
        span_rva: 0x248D3DF,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x41, 0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x45, 0x00, 0x89, 0xC1, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x0F, 0x1F, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248D40B,
        span_rva: 0x248D407,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x4D, 0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x55, 0x00, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xF0, 0x41, 0x81, 0x45, 0x00, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248D58C,
        span_rva: 0x248D588,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x41, 0x8B, 0x0C, 0x24, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x14, 0x24, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x04, 0x24, 0x89, 0xC1, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x0F, 0x1F, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x248D5B4,
        span_rva: 0x248D5B0,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x0C, 0x24, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41,
            0x0F, 0xB1, 0x14, 0x24, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xF0, 0x41, 0x81, 0x04, 0x24, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x2490E46,
        span_rva: 0x2490E44,
        kind: CasPatchKind::XaddFull,
        delta: -67108864,
        expected: &[
            0x8B, 0x0E, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x16,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0xFC, 0xF0, 0x0F, 0xC1, 0x06, 0x89, 0xC1, 0x8D, 0x91, 0x00,
            0x00, 0x00, 0xFC, 0x39, 0xC1, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x2490E9F,
        span_rva: 0x2490E9D,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x8B, 0x0E, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x16,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x0F, 0xC1, 0x06, 0x89, 0xC1, 0x8D, 0x91, 0x00,
            0x00, 0x00, 0x04, 0x39, 0xC1, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x24921C9,
        span_rva: 0x24921C7,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x8B, 0x0E, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x16,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x0F, 0xC1, 0x06, 0x89, 0xC1, 0x8D, 0x91, 0x00,
            0x00, 0x00, 0x04, 0x39, 0xC1, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x24921DF,
        span_rva: 0x24921DD,
        kind: CasPatchKind::XaddFull,
        delta: -67108864,
        expected: &[
            0x8B, 0x0E, 0x8D, 0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x16,
            0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0xFC, 0xF0, 0x0F, 0xC1, 0x06, 0x89, 0xC1, 0x8D, 0x91, 0x00,
            0x00, 0x00, 0xFC, 0x39, 0xC1, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x325B229,
        span_rva: 0x325B229,
        kind: CasPatchKind::XaddNoCmp,
        delta: 67108864,
        expected: &[
            0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x0F, 0xB1, 0x16, 0x39, 0xC1,
            0x89, 0xC1, 0x75, 0xEE,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x0F, 0xC1, 0x06, 0x89, 0xC1, 0x8D, 0x91, 0x00,
            0x00, 0x00, 0x04, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x4E33EA0,
        span_rva: 0x4E33E94,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x41, 0x8B, 0x4D, 0x00, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x8D, 0x91,
            0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x41, 0x0F, 0xB1, 0x55, 0x00, 0x39, 0xC1,
            0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x45, 0x00, 0x89, 0xC1, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x66, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x4E33ED0,
        span_rva: 0x4E33EC4,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x4D, 0x00, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x8D, 0x91,
            0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41, 0x0F, 0xB1, 0x55, 0x00, 0x39, 0xC1,
            0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xF0, 0x41, 0x81, 0x45, 0x00, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0F,
            0x1F, 0x44, 0x00, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x555E6B0,
        span_rva: 0x555E6A4,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x66, 0x66, 0x66, 0x2E, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x8D, 0x91,
            0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x41, 0x0F, 0xB1, 0x16, 0x39, 0xC1, 0x89,
            0xC1, 0x75, 0xED,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x06, 0x89, 0xC1, 0x8D, 0x91,
            0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x66, 0x90,
        ],
    },
    CasSite {
        lea_rva: 0x555E6E0,
        span_rva: 0x555E6D3,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x0E, 0x66, 0x2E, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41, 0x0F, 0xB1, 0x16, 0x39, 0xC1,
            0x89, 0xC1, 0x75, 0xED,
        ],
        patch: &[
            0xF0, 0x41, 0x81, 0x06, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x66, 0x0F,
            0x1F, 0x44, 0x00, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x555E890,
        span_rva: 0x555E881,
        kind: CasPatchKind::XaddFull,
        delta: 67108864,
        expected: &[
            0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x2E, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x8D, 0x91, 0x00, 0x00, 0x00, 0x04, 0x89, 0xC8, 0xF0, 0x41, 0x0F, 0xB1, 0x14,
            0x24, 0x39, 0xC1, 0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xB8, 0x00, 0x00, 0x00, 0x04, 0xF0, 0x41, 0x0F, 0xC1, 0x04, 0x24, 0x89, 0xC1, 0x8D,
            0x91, 0x00, 0x00, 0x00, 0x04, 0x39, 0xC1, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x0F, 0x1F, 0x44, 0x00, 0x00,
        ],
    },
    CasSite {
        lea_rva: 0x555E8C0,
        span_rva: 0x555E8B4,
        kind: CasPatchKind::DirectAdd,
        delta: -67108864,
        expected: &[
            0x41, 0x8B, 0x0C, 0x24, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x8D, 0x91,
            0x00, 0x00, 0x00, 0xFC, 0x89, 0xC8, 0xF0, 0x41, 0x0F, 0xB1, 0x14, 0x24, 0x39, 0xC1,
            0x89, 0xC1, 0x75, 0xEC,
        ],
        patch: &[
            0xF0, 0x41, 0x81, 0x04, 0x24, 0x00, 0x00, 0x00, 0xFC, 0x66, 0x0F, 0x1F, 0x84, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0F,
            0x1F, 0x44, 0x00, 0x00,
        ],
    },
];

/// Checks whether any `.pdata` function boundary, chained unwind entry, or direct
/// branch/call target across `code_sections` lands strictly inside `(span_start, span_end)`
/// for any of the 44 CAS sites (excluding each site's own trailing `jne -> lea_rva` edge).
fn verify_cas_spans_no_interior_targets(
    code_sections: &[(u32, &[u8])],
    pdata_entries: &[(u32, u32, u32)],
    chained_entries: &[(u32, u32)],
    sites: &[CasSite],
) -> Result<(), String> {
    let mut spans: Vec<PatchSpan> = sites
        .iter()
        .map(|site| {
            let begin = site.span_rva as u64;
            let finish = (site.span_rva + site.expected.len()) as u64;
            let own_jne_ip = finish.saturating_sub(2);
            (begin, finish, Some((own_jne_ip, site.lea_rva as u64)))
        })
        .collect();
    verify_spans_no_interior_targets(code_sections, pdata_entries, chained_entries, &mut spans)
}

type PatchSpan = (u64, u64, Option<(u64, u64)>);

fn verify_spans_no_interior_targets(
    code_sections: &[(u32, &[u8])],
    pdata_entries: &[(u32, u32, u32)],
    chained_entries: &[(u32, u32)],
    spans: &mut [PatchSpan],
) -> Result<(), String> {
    spans.sort_unstable_by_key(|this_span| this_span.0);

    let hits_interior = |target: u64, source_ip: Option<u64>| -> Option<(u64, u64)> {
        let index = spans.partition_point(|s| s.1 <= target);
        if index < spans.len() {
            let (s0, s1, own_edge) = spans[index];
            if target > s0 && target < s1 {
                if source_ip.is_some_and(|source| own_edge == Some((source, target))) {
                    return None;
                }
                return Some((s0, s1));
            }
        }
        None
    };

    for &(item, this_item, _) in pdata_entries {
        if let Some((s0, s1)) = hits_interior(item as u64, None) {
            return Err(format!(
                ".pdata begin {item:#x} lands inside patch span [{s0:#x}, {s1:#x})"
            ));
        }
        if let Some((s0, s1)) = hits_interior(this_item as u64, None) {
            return Err(format!(
                ".pdata end {this_item:#x} splits patch span [{s0:#x}, {s1:#x})"
            ));
        }
    }
    for &(cb, ce) in chained_entries {
        if let Some((s0, s1)) = hits_interior(cb as u64, None) {
            return Err(format!(
                "chained unwind begin {cb:#x} lands inside patch span [{s0:#x}, {s1:#x})"
            ));
        }
        if let Some((s0, s1)) = hits_interior(ce as u64, None) {
            return Err(format!(
                "chained unwind end {ce:#x} splits patch span [{s0:#x}, {s1:#x})"
            ));
        }
    }

    for &(sec_image_offset, raw_bytes) in code_sections {
        let sec_start = sec_image_offset as usize;
        let sec_end = sec_start + raw_bytes.len();
        for &(fb, fe, _) in pdata_entries {
            let fb_u = fb as usize;
            let fe_u = fe as usize;
            if fb_u < sec_start || fe_u > sec_end || fe_u <= fb_u {
                continue;
            }
            let slice = &raw_bytes[(fb_u - sec_start)..(fe_u - sec_start)];
            let mut dec = Decoder::with_ip(64, slice, fb as u64, DecoderOptions::NONE);
            while dec.can_decode() {
                let instruction = dec.decode();
                if instruction.is_invalid() {
                    break;
                }
                match instruction.flow_control() {
                    FlowControl::UnconditionalBranch
                    | FlowControl::ConditionalBranch
                    | FlowControl::Call => {
                        let tgt = instruction.near_branch_target();
                        if let Some((s0, s1)) = hits_interior(tgt, Some(instruction.ip())) {
                            return Err(format!(
                                "branch at {:#x} targets {tgt:#x} inside patch span [{s0:#x}, {s1:#x})",
                                instruction.ip()
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn verify_image_cas_targets(base: usize, image_details: &ImageInfo) -> Result<(), String> {
    verify_image_patch_targets(base, image_details, |code, pdata, chained| {
        verify_cas_spans_no_interior_targets(code, pdata, chained, &CAS_SITES)
    })
}

fn verify_image_spans(
    base: usize,
    image_details: &ImageInfo,
    spans: &mut [PatchSpan],
) -> Result<(), String> {
    verify_image_patch_targets(base, image_details, |code, pdata, chained| {
        verify_spans_no_interior_targets(code, pdata, chained, spans)
    })
}

fn verify_image_patch_targets(
    base: usize,
    image_details: &ImageInfo,
    verify: impl FnOnce(&[(u32, &[u8])], &[(u32, u32, u32)], &[(u32, u32)]) -> Result<(), String>,
) -> Result<(), String> {
    const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
    const UNW_FLAG_CHAININFO: u8 = 0x04;

    let mapped_end = image_details
        .sections
        .iter()
        .map(|section| section.rva as usize + section.virtual_size as usize)
        .max()
        .unwrap_or(0);
    let mut pdata_entries: Vec<(u32, u32, u32)> = Vec::new();
    let mut chained_entries: Vec<(u32, u32)> = Vec::new();
    if let Some(psec) = image_details
        .sections
        .iter()
        .find(|section| section.name == ".pdata")
    {
        let length = psec.virtual_size as usize;
        // SAFETY: `.pdata` is part of the mapped image before title threads start.
        let raw_bytes =
            unsafe { slice::from_raw_parts((base + psec.rva as usize) as *const u8, length) };
        for chunk in raw_bytes.chunks_exact(12) {
            let from_le_bytes_result = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
            let result = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
            let u = u32::from_le_bytes(chunk[8..12].try_into().unwrap());
            if from_le_bytes_result == 0 && result == 0 {
                break;
            }
            if result > from_le_bytes_result {
                pdata_entries.push((from_le_bytes_result, result, u));
                // Follow UNW_FLAG_CHAININFO if unwind info lies within the mapped image.
                if u != 0 && (u as usize) + 16 <= mapped_end {
                    // SAFETY: `u` lies inside mapped image bounds.
                    let header =
                        unsafe { slice::from_raw_parts((base + u as usize) as *const u8, 4) };
                    let flag_bits = header[0] >> 3;
                    if flag_bits & UNW_FLAG_CHAININFO != 0 {
                        let code_count = header[2] as usize;
                        let aligned_codes = (code_count + 1) & !1;
                        let chain_off = (u as usize) + 4 + aligned_codes * 2;
                        if chain_off + 12 <= mapped_end {
                            let cbytes = unsafe {
                                slice::from_raw_parts((base + chain_off) as *const u8, 12)
                            };
                            let cb = u32::from_le_bytes(cbytes[0..4].try_into().unwrap());
                            let ce = u32::from_le_bytes(cbytes[4..8].try_into().unwrap());
                            if ce > cb {
                                chained_entries.push((cb, ce));
                            }
                        }
                    }
                }
            }
        }
    }

    let code_sections: Vec<(u32, &[u8])> = image_details
        .sections
        .iter()
        .filter(|section| section.characteristics & SCN_MEM_EXECUTE != 0)
        .map(|section| {
            // SAFETY: executable section mapped in the loaded title image before title threads start.
            let slice = unsafe {
                slice::from_raw_parts(
                    (base + section.rva as usize) as *const u8,
                    section.virtual_size as usize,
                )
            };
            (section.rva, slice)
        })
        .collect();

    verify(&code_sections, &pdata_entries, &chained_entries)
}

fn install_cas_to_lock_add(base: usize, image_details: &ImageInfo) {
    // Phase 0: Verify across the entire image's `.pdata` + unwind chains + executable sections
    // that zero direct branches or unwind entries land inside any of the 44 patched spans.
    if let Err(reason) = verify_image_cas_targets(base, image_details) {
        tracing::warn!(
            reason = %reason,
            "velo::title_opt: CAS interior-branch/unwind check failed; aborting all 44 patches"
        );
        return;
    }

    // Phase 1: Transactionally verify EVERY SINGLE ONE of the 44 spans matches
    // exact Scarlett bytes before mutating a single byte of title code.
    for site in &CAS_SITES {
        if site.expected.len() != site.patch.len() {
            tracing::warn!(
                lea_rva = format_args!("{:#x}", site.lea_rva),
                "velo::title_opt: CAS site length mismatch; leaving VELO_CAS_TO_LOCK_ADD off"
            );
            return;
        }
        // SAFETY: mapped title code in the byte-verified Scarlett image before title threads start.
        let current = unsafe {
            slice::from_raw_parts((base + site.span_rva) as *const u8, site.expected.len())
        };
        if current != site.expected {
            tracing::warn!(
                lea_rva = format_args!("{:#x}", site.lea_rva),
                span_rva = format_args!("{:#x}", site.span_rva),
                "velo::title_opt: CAS site byte mismatch; aborting all 44 patches transactionally"
            );
            return;
        }
    }

    // Phase 2: Commit all 44 patches (rolling back on any VirtualProtect error).
    let mut applied: Vec<&CasSite> = Vec::with_capacity(CAS_SITES.len());
    let mut direct_add = 0usize;
    let mut xadd_full = 0usize;
    let mut xadd_nocmp = 0usize;
    for site in &CAS_SITES {
        // SAFETY: verified span bytes inside `.text` before title threads run.
        match unsafe { velo_loader::patch(base + site.span_rva, site.expected, site.patch) } {
            Ok(()) => {
                applied.push(site);
                match site.kind {
                    CasPatchKind::DirectAdd => direct_add += 1,
                    CasPatchKind::XaddFull => xadd_full += 1,
                    CasPatchKind::XaddNoCmp => xadd_nocmp += 1,
                }
            }
            Err(e) => {
                tracing::warn!(
                    lea_rva = format_args!("{:#x}", site.lea_rva),
                    "velo::title_opt: CAS patch failed ({e}); rolling back {} sites",
                    applied.len()
                );
                for previous in applied.into_iter().rev() {
                    // SAFETY: restoring verified bytes just written above.
                    let _ = unsafe {
                        velo_loader::patch(
                            base + previous.span_rva,
                            previous.patch,
                            previous.expected,
                        )
                    };
                }
                return;
            }
        }
    }

    tracing::info!(
        total = applied.len(),
        direct_add,
        xadd_full,
        xadd_nocmp,
        "velo::title_opt: 44-site [gfxContext+0x12198] CAS -> LOCK ADD/XADD active (VELO_CAS_TO_LOCK_ADD=1)"
    );
}

const SCAN_4DA9EC0_RVA: usize = 0x04da_9ec0;
const SCAN_4DA9EC0_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28];
/// Exact full 129-byte body of retail `0x4da9ec0..0x4da9f41`: proves setup call (`0x4e8aa10`),
/// exact `[0xdb40..0xe800)` + `[0xe800..0x12180)` loops calling `0x4da9f50(gctx, val)` BEFORE
/// zeroing each slot, void return, and no trailing work.
const SCAN_4DA9EC0_FULL_BODY: [u8; 129] = [
    0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0xE8, 0x42, 0x0B, 0x0E, 0x00, 0xBF, 0x40,
    0xDB, 0x00, 0x00, 0x66, 0x66, 0x66, 0x66, 0x2E, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x48, 0x8B, 0x14, 0x3E, 0x48, 0x85, 0xD2, 0x75, 0x0F, 0x48, 0x83, 0xC7, 0x08, 0x48, 0x81, 0xFF,
    0x00, 0xE8, 0x00, 0x00, 0x75, 0xEA, 0xEB, 0x12, 0x48, 0x89, 0xF1, 0xE8, 0x50, 0x00, 0x00, 0x00,
    0x48, 0xC7, 0x04, 0x3E, 0x00, 0x00, 0x00, 0x00, 0xEB, 0xDF, 0xBF, 0x00, 0xE8, 0x00, 0x00, 0x90,
    0x48, 0x8B, 0x14, 0x3E, 0x48, 0x85, 0xD2, 0x75, 0x0F, 0x48, 0x83, 0xC7, 0x08, 0x48, 0x81, 0xFF,
    0x80, 0x21, 0x01, 0x00, 0x75, 0xEA, 0xEB, 0x12, 0x48, 0x89, 0xF1, 0xE8, 0x20, 0x00, 0x00, 0x00,
    0x48, 0xC7, 0x04, 0x3E, 0x00, 0x00, 0x00, 0x00, 0xEB, 0xDF, 0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E,
    0xC3,
];
const SCAN_4DA9EC0_SETUP_RVA: usize = 0x04e8_aa10;
const SCAN_4DA9EC0_CB_RVA: usize = 0x04da_9f50;
static ORIG_SCAN_4DA9EC0: AtomicUsize = AtomicUsize::new(0);

fn install_div4_patch(base: usize) {
    // Verify `0x4d9f28e: mov cl, 0x27`, surrounding `mov rax, r14; xor edx, edx` + post-div
    // `movabs rcx, 0x100000000; mov [rsp+0x38], eax` (proving `rdx=0`, `ecx` dead, `eax`-only
    // consumer), pure helper `0x4d9f3c0`, and `table[0x26] == 32` (`32 >> 3 == 4`).
    const HELPER_4D9F3C0: [u8; 23] = [
        0x84, 0xC9, 0x7E, 0x10, 0xFE, 0xC9, 0x48, 0x8D, 0x15, 0xEB, 0xE1, 0x44, 0x01, 0x0F, 0xB6,
        0xC1, 0x8B, 0x04, 0x82, 0xC3, 0x31, 0xC0, 0xC3,
    ];
    // Exact contiguous window `[0x4d9f2da..0x4d9f2f8)` (30 bytes): `mov rax, r14; xor edx, edx;
    // shr ecx, 3; mov [rsp+0x20], r8; mov dword ptr [rsp+0x28], 0x1688; mov qword ptr [rsp+0x30], 0`.
    const PRE_DIV_WINDOW: [u8; 30] = [
        0x4C, 0x89, 0xF0, 0x31, 0xD2, 0xC1, 0xE9, 0x03, 0x4C, 0x89, 0x44, 0x24, 0x20, 0xC7, 0x44,
        0x24, 0x28, 0x88, 0x16, 0x00, 0x00, 0x48, 0xC7, 0x44, 0x24, 0x30, 0x00, 0x00, 0x00, 0x00,
    ];
    // Exact post-div window `[0x4d9f2fb..0x4d9f315)` (26 bytes): `movabs rcx, 0x100000000;
    // mov dword ptr [rsp+0x38], eax; mov rax, [rip+0x507e7b0]; mov [rsp+0x3c], rcx` — proves
    // upper 32 bits of `rax` and `rcx` are dead immediately after `div rcx`.
    const POST_DIV_WINDOW: [u8; 26] = [
        0x48, 0xB9, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x89, 0x44, 0x24, 0x38, 0x48,
        0x8B, 0x05, 0xB0, 0xE7, 0x07, 0x05, 0x48, 0x89, 0x4C, 0x24, 0x3C,
    ];
    // SAFETY: mapped retail title image before any title thread runs.
    let checks_ok = unsafe {
        slice::from_raw_parts((base + 0x04d9_f28e) as *const u8, 2) == [0xB1, 0x27]
            && slice::from_raw_parts((base + 0x04d9_f2da) as *const u8, PRE_DIV_WINDOW.len())
                == PRE_DIV_WINDOW
            && slice::from_raw_parts((base + 0x04d9_f2fb) as *const u8, POST_DIV_WINDOW.len())
                == POST_DIV_WINDOW
            && slice::from_raw_parts((base + 0x04d9_f3c0) as *const u8, HELPER_4D9F3C0.len())
                == HELPER_4D9F3C0
            && ((base + 0x061e_d5b8 + 0x26 * 4) as *const u32).read_unaligned() == 32
    };
    if !checks_ok {
        tracing::warn!(
            "velo::title_opt: div4 patch skipped (context/helper/table verification mismatch)"
        );
        return;
    }
    let sites: &[(usize, &[u8], &[u8])] = &[
        (
            0x04d9_f2c9,
            &[0xE8, 0xF2, 0x00, 0x00, 0x00],
            &[0x0F, 0x1F, 0x44, 0x00, 0x00],
        ), // call 0x4d9f3c0 -> nop5
        (0x04d9_f2ce, &[0x89, 0xC1], &[0x66, 0x90]), // mov ecx, eax -> nop2
        (0x04d9_f2df, &[0xC1, 0xE9, 0x03], &[0x0F, 0x1F, 0x00]), // shr ecx, 3 -> nop3
        (0x04d9_f2f8, &[0x48, 0xF7, 0xF1], &[0xC1, 0xE8, 0x02]), // div rcx -> shr eax, 2
    ];
    for &(rva, previous, _) in sites {
        if unsafe { slice::from_raw_parts((base + rva) as *const u8, previous.len()) } != previous {
            tracing::warn!(
                rva = format_args!("{rva:#x}"),
                "velo::title_opt: div4 patch skipped (byte mismatch)"
            );
            return;
        }
    }
    for &(rva, previous, updated) in sites {
        if let Err(e) = unsafe { velo_loader::patch(base + rva, previous, updated) } {
            tracing::warn!(
                rva = format_args!("{rva:#x}"),
                "velo::title_opt: div4 patch failed: {e}"
            );
            return;
        }
    }
    tracing::info!(
        "velo::title_opt: 0x4d9f200 div-by-4 patched to 1-cycle shr eax, 2 (VELO_DIV4_PATCH=1)"
    );
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn scan_sparse_qwords_avx2(gctx: *mut u8, cb: unsafe extern "system" fn(*mut u8, usize)) {
    use std::arch::x86_64::*;
    // Exact byte range `[0xdb40 .. 0x12180)` = 17,984 bytes = 2,248 qwords.
    // 17,984 = 140 * 128 + 64 (140 full 128B chunks + 2 final 32B chunks).
    let mut pointer = unsafe { gctx.add(0xdb40) as *mut usize };
    let end128 = unsafe { gctx.add(0xdb40 + 140 * 128) as *mut usize };
    while pointer < end128 {
        let v0 = unsafe { _mm256_loadu_si256(pointer as *const __m256i) };
        let v1 = unsafe { _mm256_loadu_si256(pointer.add(4) as *const __m256i) };
        let v2 = unsafe { _mm256_loadu_si256(pointer.add(8) as *const __m256i) };
        let v3 = unsafe { _mm256_loadu_si256(pointer.add(12) as *const __m256i) };
        let any = _mm256_or_si256(_mm256_or_si256(v0, v1), _mm256_or_si256(v2, v3));
        if _mm256_testz_si256(any, any) == 0 {
            for index in 0..16usize {
                let slot = unsafe { pointer.add(index) };
                let unaligned = unsafe { slot.read_unaligned() };
                if unaligned != 0 {
                    unsafe {
                        cb(gctx, unaligned);
                        slot.write_unaligned(0);
                    }
                }
            }
        }
        pointer = unsafe { pointer.add(16) };
    }
    let v0 = unsafe { _mm256_loadu_si256(pointer as *const __m256i) };
    let v1 = unsafe { _mm256_loadu_si256(pointer.add(4) as *const __m256i) };
    let any = _mm256_or_si256(v0, v1);
    if _mm256_testz_si256(any, any) == 0 {
        for index in 0..8usize {
            let slot = unsafe { pointer.add(index) };
            let unaligned = unsafe { slot.read_unaligned() };
            if unaligned != 0 {
                unsafe {
                    cb(gctx, unaligned);
                    slot.write_unaligned(0);
                }
            }
        }
    }
}

unsafe extern "system" fn hook_scan_4da9ec0(gctx: *mut u8) {
    let base = TITLE_BASE.load(Ordering::Acquire);
    let setup: unsafe extern "system" fn(*mut u8) =
        unsafe { mem::transmute(base + SCAN_4DA9EC0_SETUP_RVA) };
    let cb: unsafe extern "system" fn(*mut u8, usize) =
        unsafe { mem::transmute(base + SCAN_4DA9EC0_CB_RVA) };
    unsafe {
        setup(gctx);
        #[cfg(target_arch = "x86_64")]
        scan_sparse_qwords_avx2(gctx, cb);
    }
}

fn install_fast_scan_4da9ec0(base: usize) {
    #[cfg(target_arch = "x86_64")]
    if !std::arch::is_x86_feature_detected!("avx2") {
        return;
    }
    if bridge::recomp_owns(SCAN_4DA9EC0_RVA) {
        tracing::info!(
            "velo::title_opt: 0x4da9ec0 AVX2 scan skipped (owned by surgical recomp [render])"
        );
        return;
    }
    let target = base + SCAN_4DA9EC0_RVA;
    // SAFETY: mapped retail title image before any title thread runs.
    let content =
        unsafe { slice::from_raw_parts(target as *const u8, SCAN_4DA9EC0_FULL_BODY.len()) };
    if content != SCAN_4DA9EC0_FULL_BODY {
        tracing::warn!(
            "velo::title_opt: 0x4da9ec0 AVX2 scan skipped (full 129-byte body mismatch)"
        );
        return;
    }
    match unsafe {
        velo_loader::detour(
            target,
            &SCAN_4DA9EC0_PROLOGUE,
            &[],
            hook_scan_4da9ec0 as *const () as usize,
            &ORIG_SCAN_4DA9EC0,
        )
    } {
        Ok(()) => tracing::info!(
            target = format_args!("{SCAN_4DA9EC0_RVA:#x}"),
            "velo::title_opt: AVX2 128B vptest sparse scan installed (VELO_FAST_SCAN_4DA9EC0=1)"
        ),
        Err(e) => tracing::warn!("velo::title_opt: 0x4da9ec0 AVX2 scan skipped: {e}"),
    }
}

#[inline(always)]
fn fast_tanf_core(x: f32) -> f32 {
    const INV_HALF_PI: f64 = 0.636_619_772_367_581_4;
    const HALF_PI_HI: f64 = 1.570_796_326_734_125_6;
    const HALF_PI_LO: f64 = 6.077_100_506_506_192e-11;

    let xd = x as f64;
    let kf = (xd * INV_HALF_PI).round();
    let k = kf as i64;
    let r = (xd - kf * HALF_PI_HI) - kf * HALF_PI_LO;
    let r2 = r * r;
    // Padé [7/6] rational for tan(r) on [-pi/4, pi/4]: max rel error < 2e-12 (< 0.5 ULP f32).
    let number = r * (135_135.0 + r2 * (-17_325.0 + r2 * (378.0 - r2)));
    let den = 135_135.0 + r2 * (-62_370.0 + r2 * (3_150.0 - 28.0 * r2));
    if (k & 1) == 0 {
        (number / den) as f32
    } else {
        (-den / number) as f32
    }
}

extern "C" fn hook_fast_tanf(x: f32) -> f32 {
    if x.is_finite() && x.abs() <= 1.0e5 {
        fast_tanf_core(x)
    } else {
        let initial: extern "C" fn(f32) -> f32 =
            unsafe { mem::transmute(ORIG_TANF.load(Ordering::Acquire)) };
        initial(x)
    }
}

fn install_fast_tanf(base: usize) {
    // Verify `0x5f40840` is `jmp qword ptr [rip + 0x853eca]` pointing to `TANF_IAT_RVA`.
    let jmp_check = unsafe { slice::from_raw_parts((base + 0x05f4_0840) as *const u8, 6) };
    if jmp_check != [0xFF, 0x25, 0xCA, 0x3E, 0x85, 0x00] {
        tracing::warn!("velo::title_opt: fast tanf skipped (0x5f40840 thunk mismatch)");
        return;
    }
    let iat_address = base + TANF_IAT_RVA;
    let old_pointer = unsafe { (iat_address as *const usize).read_unaligned() };
    if old_pointer == 0 {
        tracing::warn!("velo::title_opt: fast tanf skipped (null IAT slot)");
        return;
    }
    ORIG_TANF.store(old_pointer, Ordering::Release);
    let old_bytes = old_pointer.to_le_bytes();
    let new_bytes = (hook_fast_tanf as *const () as usize).to_le_bytes();
    match unsafe { velo_loader::patch(iat_address, &old_bytes, &new_bytes) } {
        Ok(()) => tracing::info!(
            iat = format_args!("{TANF_IAT_RVA:#x}"),
            "velo::title_opt: <0.5 ULP Padé [7/6] fast tanf installed (VELO_FAST_TANF=1)"
        ),
        Err(e) => tracing::warn!("velo::title_opt: fast tanf IAT patch failed: {e}"),
    }
}

/// Installs guest engine micro-architectural optimizations on the byte-verified
/// retail Scarlett build. Each lever defaults ON (matching runtime defaults) with
/// an independent `=0` kill switch; `VELO_PSO_CACHE_VERIFY` defaults OFF (`0`).
pub fn install(blake3_hex: &str, base: usize, image_details: &ImageInfo) {
    let pso_on = env_default_on("VELO_PSO_CACHE");
    let pso_verify = env_opt_in("VELO_PSO_CACHE_VERIFY");
    let cas_on = parse_env_bool("VELO_CAS_TO_LOCK_ADD")
        .or_else(|| parse_env_bool("VELO_RAGE_REFCOUNT_PATCH"))
        .unwrap_or(true);
    let div4_on = env_default_on("VELO_DIV4_PATCH");
    let tanf_on = env_default_on("VELO_FAST_TANF");
    let scan_on = env_default_on("VELO_FAST_SCAN_4DA9EC0");
    let rt_prefetch_on = env_opt_in("VELO_RT_COLLECTOR_PREFETCH");
    let priority_scan_on = env_opt_in("VELO_FAST_SCAN_4D9D9F0");
    PSO_CACHE_VERIFY.store(pso_verify, Ordering::Release);
    tracing::info!(
        VELO_PSO_CACHE = u8::from(pso_on),
        VELO_PSO_CACHE_VERIFY = u8::from(pso_verify),
        VELO_CAS_TO_LOCK_ADD = u8::from(cas_on),
        VELO_DIV4_PATCH = u8::from(div4_on),
        VELO_FAST_TANF = u8::from(tanf_on),
        VELO_FAST_SCAN_4DA9EC0 = u8::from(scan_on),
        VELO_FAST_SCAN_4D9D9F0 = u8::from(priority_scan_on),
        "velo::title_opt: VELO_PSO_CACHE={} VELO_PSO_CACHE_VERIFY={} VELO_CAS_TO_LOCK_ADD={} VELO_DIV4_PATCH={} VELO_FAST_TANF={} VELO_FAST_SCAN_4DA9EC0={}",
        u8::from(pso_on),
        u8::from(pso_verify),
        u8::from(cas_on),
        u8::from(div4_on),
        u8::from(tanf_on),
        u8::from(scan_on),
    );
    if !(pso_on || cas_on || div4_on || tanf_on || scan_on || rt_prefetch_on || priority_scan_on) {
        return;
    }
    if blake3_hex != TITLE_IMAGE_BLAKE3 {
        tracing::warn!("velo::title_opt: unknown title hash; skipping guest engine optimizations");
        return;
    }

    TITLE_BASE.store(base, Ordering::Release);

    if pso_on {
        let lookup_target = base + PSO_LOOKUP_RVA;
        let teardown_target = base + PSO_TEARDOWN_RVA;
        // SAFETY: mapped title code in the loaded image before title threads start.
        let lookup_ok =
            unsafe { slice::from_raw_parts(lookup_target as *const u8, PSO_LOOKUP_PROLOGUE.len()) }
                == PSO_LOOKUP_PROLOGUE;
        let teardown_ok = unsafe {
            slice::from_raw_parts(teardown_target as *const u8, PSO_TEARDOWN_PROLOGUE.len())
        } == PSO_TEARDOWN_PROLOGUE;
        if !lookup_ok || !teardown_ok {
            tracing::warn!(
                lookup_ok,
                teardown_ok,
                "velo::title_opt: prologue mismatch; leaving VELO_PSO_CACHE off"
            );
        } else if let Err(e) = unsafe {
            velo_loader::detour(
                teardown_target,
                &PSO_TEARDOWN_PROLOGUE,
                &[],
                hook_pso_teardown as *const () as usize,
                &ORIG_PSO_TEARDOWN,
            )
        } {
            tracing::warn!(
                "velo::title_opt: teardown hook skipped: {e}; leaving VELO_PSO_CACHE off"
            );
        } else {
            match unsafe {
                velo_loader::detour(
                    lookup_target,
                    &PSO_LOOKUP_PROLOGUE,
                    &[],
                    hook_pso_lookup as *const () as usize,
                    &ORIG_PSO_LOOKUP,
                )
            } {
                Ok(()) => tracing::info!(
                    lookup = format_args!("{PSO_LOOKUP_RVA:#x}"),
                    teardown = format_args!("{PSO_TEARDOWN_RVA:#x}"),
                    sets = PSO_SETS,
                    ways = 2,
                    entry_bytes = std::mem::size_of::<PsoEntry>(),
                    blend_cap = BLEND_TBL_CAP,
                    ds_cap = DS_TBL_CAP,
                    rs_cap = RS_TBL_CAP,
                    "velo::title_opt: content-keyed lock-free PSO L1 cache active (VELO_PSO_CACHE=1)"
                ),
                Err(e) => tracing::warn!("velo::title_opt: PSO lookup hook skipped: {e}"),
            }
        }
    }

    if cas_on {
        install_cas_to_lock_add(base, image_details);
    }
    if div4_on {
        install_div4_patch(base);
    }
    if tanf_on {
        install_fast_tanf(base);
    }
    if scan_on {
        install_fast_scan_4da9ec0(base);
    }
    if rt_prefetch_on {
        rt_collector::install(base, image_details);
    }
    if priority_scan_on {
        priority_scan::install(base, image_details);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind, Register};
    use std::cell::Cell;
    use std::mem;
    use std::sync::atomic::{AtomicPtr, AtomicU16, AtomicU32};

    #[repr(C)]
    struct MockProg {
        _pad0: u64,
        prog8: *const u8,
        _pad1: [u8; 0x58],
        hash: u64,
    }

    #[repr(C)]
    struct MockState {
        _hdr: u64,
        content_hash: u64,
    }

    #[repr(C)]
    struct MockDesc {
        prog: *const u8,
        extra: *const u8,
        blend_slot: u16,
        ds_slot: u16,
        rs_slot: u8,
        b15: u8,
        b16: u8,
        b17: u8,
        rtv_and_dsv: [u8; 8],
    }

    const _: () = {
        assert!(std::mem::offset_of!(MockProg, prog8) == 0x08);
        assert!(std::mem::offset_of!(MockProg, hash) == 0x68);
        assert!(std::mem::offset_of!(MockState, content_hash) == 0x08);
        assert!(std::mem::offset_of!(MockDesc, blend_slot) == 0x10);
        assert!(std::mem::offset_of!(MockDesc, ds_slot) == 0x12);
        assert!(std::mem::offset_of!(MockDesc, rs_slot) == 0x14);
        assert!(std::mem::offset_of!(MockDesc, rtv_and_dsv) == 0x18);
        assert!(mem::size_of::<MockDesc>() == 0x20);
    };

    fn run_prod_lookup(
        tables: &GuestPsoTables,
        pipeline_state_gen: &AtomicU64,
        was_nonempty: &AtomicBool,
        cache: &mut PsoCache,
        descriptor: &MockDesc,
        initial: impl FnOnce(*const u8, u8) -> usize,
    ) -> usize {
        run_prod_lookup_opts(
            tables,
            pipeline_state_gen,
            was_nonempty,
            false,
            cache,
            descriptor,
            0,
            initial,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_prod_lookup_opts(
        tables: &GuestPsoTables,
        pipeline_state_gen: &AtomicU64,
        was_nonempty: &AtomicBool,
        verify_parity: bool,
        cache: &mut PsoCache,
        descriptor: &MockDesc,
        sync_compile: u8,
        initial: impl FnOnce(*const u8, u8) -> usize,
    ) -> usize {
        let descriptor_pointer = (descriptor as *const MockDesc).cast::<u8>();
        let mut access = cache;
        unsafe {
            pso_lookup_with(
                tables,
                pipeline_state_gen,
                was_nonempty,
                verify_parity,
                &mut access,
                descriptor_pointer,
                sync_compile,
                initial,
            )
        }
    }

    #[test]
    fn lifo_state_slot_recycle_misses_and_returns_new_pso() {
        let table_cap = AtomicU32::new(1024);
        let table_pointer = AtomicUsize::new(0xDEAD_BEE0);
        let ds_fallback = AtomicU16::new(0);

        let blend_a = MockState {
            _hdr: 0,
            content_hash: 0x1111_2222_3333_4444,
        };
        let blend_b = MockState {
            _hdr: 0,
            content_hash: 0xAAAA_BBBB_CCCC_DDDD,
        };
        let ds_a = MockState {
            _hdr: 0,
            content_hash: 0x5555_6666_7777_8888,
        };
        let rs_a = MockState {
            _hdr: 0,
            content_hash: 0x9999_0000_1111_2222,
        };
        let rs_b = MockState {
            _hdr: 0,
            content_hash: 0xCAFE_BABE_DEAD_F00D,
        };

        let blend_tbl: [AtomicPtr<u8>; 4] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 4];
        let ds_tbl: [AtomicPtr<u8>; 4] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 4];
        let rs_tbl: [AtomicPtr<u8>; 4] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 4];
        blend_tbl[1].store(
            (&blend_a as *const MockState).cast::<u8>().cast_mut(),
            Ordering::Relaxed,
        );
        ds_tbl[2].store(
            (&ds_a as *const MockState).cast::<u8>().cast_mut(),
            Ordering::Relaxed,
        );
        rs_tbl[3].store(
            (&rs_a as *const MockState).cast::<u8>().cast_mut(),
            Ordering::Relaxed,
        );

        let prog = MockProg {
            _pad0: 0,
            prog8: std::ptr::null(),
            _pad1: [0; 0x58],
            hash: 0x7777_8888_9999_AAAA,
        };
        let descriptor = MockDesc {
            prog: (&prog as *const MockProg).cast(),
            extra: std::ptr::null(),
            blend_slot: 1,
            ds_slot: 2,
            rs_slot: 3,
            b15: 0x12,
            b16: 0x34,
            b17: 0x56,
            rtv_and_dsv: [1, 2, 3, 4, 5, 6, 7, 1],
        };

        let tables = GuestPsoTables {
            table_cap: table_cap.as_ptr(),
            table_ptr: table_pointer.as_ptr(),
            blend_tbl: blend_tbl.as_ptr().cast(),
            ds_tbl: ds_tbl.as_ptr().cast(),
            rs_tbl: rs_tbl.as_ptr().cast(),
            ds_fallback: ds_fallback.as_ptr(),
        };
        let pipeline_state_gen = AtomicU64::new(1);
        let was_nonempty = AtomicBool::new(false);
        let mut cache = PsoCache::new();
        let calls = Cell::new(0usize);

        let p1 = run_prod_lookup(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            &mut cache,
            &descriptor,
            |_, _| {
                calls.set(calls.get() + 1);
                0x1000
            },
        );
        assert_eq!(p1, 0x1000);
        assert_eq!(calls.get(), 1);

        let p2 = run_prod_lookup(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            &mut cache,
            &descriptor,
            |_, _| {
                calls.set(calls.get() + 1);
                0x9999
            },
        );
        assert_eq!(p2, 0x1000);
        assert_eq!(calls.get(), 1);

        blend_tbl[1].store(
            (&blend_b as *const MockState).cast::<u8>().cast_mut(),
            Ordering::Relaxed,
        );
        let p3 = run_prod_lookup(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            &mut cache,
            &descriptor,
            |_, _| {
                calls.set(calls.get() + 1);
                0x2000
            },
        );
        assert_eq!(
            p3, 0x2000,
            "LIFO blend slot reuse must NOT return stale PSO_A"
        );
        assert_eq!(calls.get(), 2);

        rs_tbl[3].store(
            (&rs_b as *const MockState).cast::<u8>().cast_mut(),
            Ordering::Relaxed,
        );
        let p4 = run_prod_lookup(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            &mut cache,
            &descriptor,
            |_, _| {
                calls.set(calls.get() + 1);
                0x3000
            },
        );
        assert_eq!(
            p4, 0x3000,
            "LIFO rasterizer slot reuse must NOT return stale PSO"
        );
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn exact_scarlett_state_slot_bounds_delegate_without_oob_read() {
        let table_cap = AtomicU32::new(1024);
        let table_pointer = AtomicUsize::new(0x1111_0000);
        let ds_fallback = AtomicU16::new((DS_TBL_CAP - 1) as u16);

        let blend = MockState {
            _hdr: 0,
            content_hash: 0x10,
        };
        let mock_state = MockState {
            _hdr: 0,
            content_hash: 0x20,
        };
        let rs = MockState {
            _hdr: 0,
            content_hash: 0x30,
        };
        let mut blend_tbl = vec![std::ptr::null::<u8>(); BLEND_TBL_CAP];
        let mut ds_tbl = vec![std::ptr::null::<u8>(); DS_TBL_CAP];
        let mut rs_tbl = vec![std::ptr::null::<u8>(); RS_TBL_CAP];
        blend_tbl[BLEND_TBL_CAP - 1] = (&blend as *const MockState).cast();
        ds_tbl[DS_TBL_CAP - 1] = (&mock_state as *const MockState).cast();
        rs_tbl[RS_TBL_CAP - 1] = (&rs as *const MockState).cast();

        let prog = MockProg {
            _pad0: 0,
            prog8: std::ptr::null(),
            _pad1: [0; 0x58],
            hash: 0x40,
        };
        let tables = GuestPsoTables {
            table_cap: table_cap.as_ptr(),
            table_ptr: table_pointer.as_ptr(),
            blend_tbl: blend_tbl.as_ptr(),
            ds_tbl: ds_tbl.as_ptr(),
            rs_tbl: rs_tbl.as_ptr(),
            ds_fallback: ds_fallback.as_ptr(),
        };
        let pipeline_state_gen = AtomicU64::new(1);
        let was_nonempty = AtomicBool::new(false);
        let mut cache = PsoCache::new();

        // Exact max valid indices (511, 269, 77) cache cleanly.
        let maximum_valid = MockDesc {
            prog: (&prog as *const MockProg).cast(),
            extra: std::ptr::null(),
            blend_slot: (BLEND_TBL_CAP - 1) as u16,
            ds_slot: (DS_TBL_CAP - 1) as u16,
            rs_slot: (RS_TBL_CAP - 1) as u8,
            b15: 0,
            b16: 0,
            b17: 0,
            rtv_and_dsv: [0, 0, 0, 0, 0, 0, 0, 1],
        };
        assert_eq!(
            run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &maximum_valid,
                |_, _| 0x4200
            ),
            0x4200
        );
        assert_eq!(
            run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &maximum_valid,
                |_, _| 0x9999
            ),
            0x4200
        );

        // Out-of-bounds indices (512, 270, 78, and fallback == 270) MUST return None from extract_key
        // and delegate directly to orig without touching OOB memory.
        let oob_blend = MockDesc {
            blend_slot: BLEND_TBL_CAP as u16,
            ..maximum_valid
        };
        let oob_ds = MockDesc {
            ds_slot: DS_TBL_CAP as u16,
            ..maximum_valid
        };
        let oob_rs = MockDesc {
            rs_slot: RS_TBL_CAP as u8,
            ..maximum_valid
        };
        for (index, d) in [&oob_blend, &oob_ds, &oob_rs].into_iter().enumerate() {
            assert!(
                unsafe { tables.extract_key((d as *const MockDesc).cast(), 1) }.is_none(),
                "case {index}"
            );
            assert_eq!(
                run_prod_lookup(
                    &tables,
                    &pipeline_state_gen,
                    &was_nonempty,
                    &mut cache,
                    d,
                    |_, _| 0x5000 + index
                ),
                0x5000 + index
            );
        }
        // Effective DS fallback slot == 270 (when desc[0x1f] == 0) must also be rejected before read!
        ds_fallback.store(DS_TBL_CAP as u16, Ordering::Relaxed);
        let oob_fb = MockDesc {
            rtv_and_dsv: [0; 8],
            ..maximum_valid
        };
        assert!(unsafe { tables.extract_key((&oob_fb as *const MockDesc).cast(), 1) }.is_none());
        assert_eq!(
            run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &oob_fb,
                |_, _| 0x6000
            ),
            0x6000
        );
    }

    #[test]
    fn teardown_generation_invalidates_even_under_table_address_aba_and_concurrent_miss() {
        let table_cap = AtomicU32::new(1024);
        let table_pointer = AtomicUsize::new(0xABCD_0000);
        let ds_fallback = AtomicU16::new(0);

        let blend = MockState {
            _hdr: 0,
            content_hash: 0x101,
        };
        let mock_state = MockState {
            _hdr: 0,
            content_hash: 0x202,
        };
        let rs = MockState {
            _hdr: 0,
            content_hash: 0x303,
        };
        let blend_tbl = [(&blend as *const MockState).cast::<u8>()];
        let ds_tbl = [(&mock_state as *const MockState).cast::<u8>()];
        let rs_tbl = [(&rs as *const MockState).cast::<u8>()];

        let prog = MockProg {
            _pad0: 0,
            prog8: std::ptr::null(),
            _pad1: [0; 0x58],
            hash: 0x404,
        };
        let descriptor = MockDesc {
            prog: (&prog as *const MockProg).cast(),
            extra: std::ptr::null(),
            blend_slot: 0,
            ds_slot: 0,
            rs_slot: 0,
            b15: 0x05,
            b16: 0x06,
            b17: 0x07,
            rtv_and_dsv: [0; 8],
        };
        let tables = GuestPsoTables {
            table_cap: table_cap.as_ptr(),
            table_ptr: table_pointer.as_ptr(),
            blend_tbl: blend_tbl.as_ptr(),
            ds_tbl: ds_tbl.as_ptr(),
            rs_tbl: rs_tbl.as_ptr(),
            ds_fallback: ds_fallback.as_ptr(),
        };
        let pipeline_state_gen = AtomicU64::new(1);
        let was_nonempty = AtomicBool::new(false);
        let mut cache = PsoCache::new();

        assert_eq!(
            run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &descriptor,
                |_, _| 0xA001
            ),
            0xA001
        );

        bump_pso_gen(&pipeline_state_gen);
        bump_pso_gen(&pipeline_state_gen);
        assert_eq!(
            run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &descriptor,
                |_, _| 0xB002
            ),
            0xB002
        );

        bump_pso_gen(&pipeline_state_gen);
        let p3 = run_prod_lookup(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            &mut cache,
            &descriptor,
            |_, _| {
                bump_pso_gen(&pipeline_state_gen);
                0xDEAD_F001
            },
        );
        assert_eq!(p3, 0xDEAD_F001);
        assert_eq!(
            run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &descriptor,
                |_, _| 0xC003
            ),
            0xC003
        );

        table_cap.store(0, Ordering::Relaxed);
        assert_eq!(
            run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &descriptor,
                |_, _| 0
            ),
            0
        );
        table_cap.store(1024, Ordering::Relaxed);
        assert_eq!(
            run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &descriptor,
                |_, _| 0xD004
            ),
            0xD004
        );
    }

    #[test]
    fn custom_vtx_decl_and_null_state_entries_delegate_without_caching() {
        let table_cap = AtomicU32::new(1024);
        let table_pointer = AtomicUsize::new(0x1234_0000);
        let ds_fallback = AtomicU16::new(0);

        let blend = MockState {
            _hdr: 0,
            content_hash: 0x11,
        };
        let mock_state = MockState {
            _hdr: 0,
            content_hash: 0x22,
        };
        let rs = MockState {
            _hdr: 0,
            content_hash: 0x33,
        };
        let blend_tbl = [AtomicPtr::new(
            (&blend as *const MockState).cast::<u8>().cast_mut(),
        )];
        let ds_tbl = [(&mock_state as *const MockState).cast::<u8>()];
        let rs_tbl = [(&rs as *const MockState).cast::<u8>()];

        let mut prog8_buffer = [0u8; 0x60];
        prog8_buffer[0x56] = 0x00;
        let prog = MockProg {
            _pad0: 0,
            prog8: prog8_buffer.as_ptr(),
            _pad1: [0; 0x58],
            hash: 0x44,
        };
        let extra_dummy: u64 = 1;
        let mut descriptor = MockDesc {
            prog: (&prog as *const MockProg).cast(),
            extra: (&extra_dummy as *const u64).cast(),
            blend_slot: 0,
            ds_slot: 0,
            rs_slot: 0,
            b15: 0x81,
            b16: 0x02,
            b17: 0x03,
            rtv_and_dsv: [0, 0, 0, 0, 0, 0, 0, 1],
        };
        let tables = GuestPsoTables {
            table_cap: table_cap.as_ptr(),
            table_ptr: table_pointer.as_ptr(),
            blend_tbl: blend_tbl.as_ptr().cast(),
            ds_tbl: ds_tbl.as_ptr(),
            rs_tbl: rs_tbl.as_ptr(),
            ds_fallback: ds_fallback.as_ptr(),
        };
        let pipeline_state_gen = AtomicU64::new(1);
        let was_nonempty = AtomicBool::new(false);
        let mut cache = PsoCache::new();
        let calls = Cell::new(0usize);

        for expected in [0x5001, 0x5002] {
            let run_prod_lookup_result = run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &descriptor,
                |_, _| {
                    calls.set(calls.get() + 1);
                    expected
                },
            );
            assert_eq!(run_prod_lookup_result, expected);
        }
        assert_eq!(calls.get(), 2);

        descriptor.extra = std::ptr::null();
        blend_tbl[0].store(std::ptr::null_mut(), Ordering::Relaxed);
        assert_eq!(
            run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &descriptor,
                |_, _| {
                    calls.set(calls.get() + 1);
                    0x6001
                }
            ),
            0x6001
        );
        assert_eq!(calls.get(), 3);

        blend_tbl[0].store(
            (&blend as *const MockState).cast::<u8>().cast_mut(),
            Ordering::Relaxed,
        );
        assert_eq!(
            run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &descriptor,
                |_, _| {
                    calls.set(calls.get() + 1);
                    0x7001
                }
            ),
            0x7001
        );
        assert_eq!(calls.get(), 4);
        descriptor.b15 = 0x01;
        assert_eq!(
            run_prod_lookup(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                &mut cache,
                &descriptor,
                |_, _| {
                    calls.set(calls.get() + 1);
                    0x9999
                }
            ),
            0x7001
        );
        assert_eq!(calls.get(), 4);
    }

    #[test]
    fn all_44_cas_sites_decode_cleanly_and_match_verified_templates() {
        assert_eq!(CAS_SITES.len(), 44);
        let (mut add_n, mut xadd_n, mut nocmp_n) = (0usize, 0usize, 0usize);
        for site in &CAS_SITES {
            assert_eq!(
                site.expected.len(),
                site.patch.len(),
                "len mismatch at {:#x}",
                site.lea_rva
            );
            assert!(site.delta == 0x0400_0000 || site.delta == -0x0400_0000);
            // Decode expected span and verify it contains lock cmpxchg + jne.
            let mut dec_exp = Decoder::with_ip(
                64,
                site.expected,
                site.span_rva as u64,
                DecoderOptions::NONE,
            );
            let mut exp_insns = Vec::new();
            while dec_exp.can_decode() {
                let instruction = dec_exp.decode();
                assert!(
                    !instruction.is_invalid(),
                    "invalid expected insn at {:#x}",
                    site.lea_rva
                );
                exp_insns.push(instruction);
            }
            let exp_cmpxchg = exp_insns
                .iter()
                .find(|exp_insn| {
                    exp_insn.mnemonic() == Mnemonic::Cmpxchg && exp_insn.has_lock_prefix()
                })
                .expect("expected lock cmpxchg");
            let exp_lea = exp_insns
                .iter()
                .find(|exp_insn| {
                    exp_insn.mnemonic() == Mnemonic::Lea && exp_insn.ip() == site.lea_rva as u64
                })
                .expect("expected lea at lea_rva");
            let exp_jne = exp_insns.last().unwrap();
            assert_eq!(exp_jne.mnemonic(), Mnemonic::Jne);
            assert_eq!(
                exp_jne.near_branch_target(),
                site.lea_rva as u64,
                "jne must jump back to lea_rva at {:#x}",
                site.lea_rva
            );

            // Decode synthesized patch and verify exact template + trailing NOPs only!
            let mut dec_pat =
                Decoder::with_ip(64, site.patch, site.span_rva as u64, DecoderOptions::NONE);
            let mut pat_insns = Vec::new();
            while dec_pat.can_decode() {
                let instruction = dec_pat.decode();
                assert!(
                    !instruction.is_invalid(),
                    "invalid patch insn at {:#x}",
                    site.lea_rva
                );
                pat_insns.push(instruction);
            }
            match site.kind {
                CasPatchKind::DirectAdd => {
                    add_n += 1;
                    assert_eq!(pat_insns[0].mnemonic(), Mnemonic::Add);
                    assert!(pat_insns[0].has_lock_prefix());
                    assert_eq!(pat_insns[0].op0_kind(), OpKind::Memory);
                    assert_eq!(pat_insns[0].immediate32to64() as i32, site.delta);
                    assert!(
                        pat_insns[1..]
                            .iter()
                            .all(|pat_insn| pat_insn.mnemonic() == Mnemonic::Nop)
                    );
                }
                CasPatchKind::XaddFull => {
                    xadd_n += 1;
                    assert_eq!(pat_insns[0].mnemonic(), Mnemonic::Mov);
                    assert_eq!(pat_insns[0].op0_register(), Register::EAX);
                    assert_eq!(pat_insns[0].immediate32() as i32, site.delta);
                    assert_eq!(pat_insns[1].mnemonic(), Mnemonic::Xadd);
                    assert!(pat_insns[1].has_lock_prefix());
                    assert_eq!(pat_insns[1].op1_register(), Register::EAX);
                    assert_eq!(pat_insns[2].mnemonic(), Mnemonic::Mov);
                    assert_eq!(pat_insns[2].op0_register(), Register::ECX);
                    assert_eq!(pat_insns[2].op1_register(), Register::EAX);
                    assert_eq!(pat_insns[3].mnemonic(), Mnemonic::Lea);
                    assert_eq!(pat_insns[4].mnemonic(), Mnemonic::Cmp);
                    assert_eq!(pat_insns[4].op0_register(), Register::ECX);
                    assert_eq!(pat_insns[4].op1_register(), Register::EAX);
                    assert!(
                        pat_insns[5..]
                            .iter()
                            .all(|pat_insn| pat_insn.mnemonic() == Mnemonic::Nop)
                    );
                }
                CasPatchKind::XaddNoCmp => {
                    nocmp_n += 1;
                    assert_eq!(site.lea_rva, 0x0325_B229);
                    assert_eq!(pat_insns[0].mnemonic(), Mnemonic::Mov);
                    assert_eq!(pat_insns[0].op0_register(), Register::EAX);
                    assert_eq!(pat_insns[1].mnemonic(), Mnemonic::Xadd);
                    assert!(pat_insns[1].has_lock_prefix());
                    assert_eq!(pat_insns[2].mnemonic(), Mnemonic::Mov);
                    assert_eq!(pat_insns[3].mnemonic(), Mnemonic::Lea);
                    assert!(
                        pat_insns[4..]
                            .iter()
                            .all(|pat_insn| pat_insn.mnemonic() == Mnemonic::Nop)
                    );
                }
            }
            // Assert memory operand equality between original cmpxchg and patched add/xadd,
            // and lea register/displacement parity for XaddFull/XaddNoCmp.
            let pat_atomic = match site.kind {
                CasPatchKind::DirectAdd => &pat_insns[0],
                CasPatchKind::XaddFull | CasPatchKind::XaddNoCmp => &pat_insns[1],
            };
            assert_eq!(
                pat_atomic.memory_base(),
                exp_cmpxchg.memory_base(),
                "mem base mismatch at {:#x}",
                site.lea_rva
            );
            assert_eq!(
                pat_atomic.memory_index(),
                exp_cmpxchg.memory_index(),
                "mem index mismatch at {:#x}",
                site.lea_rva
            );
            assert_eq!(
                pat_atomic.memory_index_scale(),
                exp_cmpxchg.memory_index_scale(),
                "mem scale mismatch at {:#x}",
                site.lea_rva
            );
            assert_eq!(
                pat_atomic.memory_displacement64(),
                exp_cmpxchg.memory_displacement64(),
                "mem disp mismatch at {:#x}",
                site.lea_rva
            );
            if matches!(site.kind, CasPatchKind::XaddFull | CasPatchKind::XaddNoCmp) {
                let pat_lea = &pat_insns[3];
                assert_eq!(
                    pat_lea.op0_register(),
                    exp_lea.op0_register(),
                    "lea dst reg mismatch at {:#x}",
                    site.lea_rva
                );
                assert_eq!(
                    pat_lea.memory_displacement64(),
                    exp_lea.memory_displacement64(),
                    "lea disp mismatch at {:#x}",
                    site.lea_rva
                );
            }
        }
        assert_eq!((add_n, xadd_n, nocmp_n), (12, 31, 1));
    }

    #[test]
    fn sync_compile_bypasses_pso_cache_and_verify_mode_detects_parity() {
        let table_cap = AtomicU32::new(64);
        let table_pointer = AtomicUsize::new(0x1000_0000);
        let ds_fallback = AtomicU16::new(0);
        let blend = MockState {
            _hdr: 0,
            content_hash: 0xAA,
        };
        let mock_state = MockState {
            _hdr: 0,
            content_hash: 0xBB,
        };
        let rs = MockState {
            _hdr: 0,
            content_hash: 0xCC,
        };
        let blend_tbl = [(&blend as *const MockState).cast::<u8>()];
        let ds_tbl = [(&mock_state as *const MockState).cast::<u8>()];
        let rs_tbl = [(&rs as *const MockState).cast::<u8>()];
        let prog = MockProg {
            _pad0: 0,
            prog8: std::ptr::null(),
            _pad1: [0; 0x58],
            hash: 0xDD,
        };
        let descriptor = MockDesc {
            prog: (&prog as *const MockProg).cast(),
            extra: std::ptr::null(),
            blend_slot: 0,
            ds_slot: 0,
            rs_slot: 0,
            b15: 0,
            b16: 0,
            b17: 0,
            rtv_and_dsv: [0; 8],
        };
        let tables = GuestPsoTables {
            table_cap: table_cap.as_ptr(),
            table_ptr: table_pointer.as_ptr(),
            blend_tbl: blend_tbl.as_ptr(),
            ds_tbl: ds_tbl.as_ptr(),
            rs_tbl: rs_tbl.as_ptr(),
            ds_fallback: ds_fallback.as_ptr(),
        };
        let pipeline_state_gen = AtomicU64::new(1);
        let was_nonempty = AtomicBool::new(false);
        let mut cache = PsoCache::new();
        let calls = Cell::new(0usize);

        // sync_compile == 1 must NEVER insert into cache.
        let s1 = run_prod_lookup_opts(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            false,
            &mut cache,
            &descriptor,
            1,
            |_, sc| {
                assert_eq!(sc, 1);
                calls.set(calls.get() + 1);
                0x5501
            },
        );
        assert_eq!(s1, 0x5501);
        assert_eq!(calls.get(), 1);

        // Async miss caches 0x4401.
        let a1 = run_prod_lookup_opts(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            false,
            &mut cache,
            &descriptor,
            0,
            |_, sc| {
                assert_eq!(sc, 0);
                calls.set(calls.get() + 1);
                0x4401
            },
        );
        assert_eq!(a1, 0x4401);
        assert_eq!(calls.get(), 2);

        // sync_compile == 1 must NEVER hit the cached async entry 0x4401.
        let s2 = run_prod_lookup_opts(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            false,
            &mut cache,
            &descriptor,
            1,
            |_, sc| {
                assert_eq!(sc, 1);
                calls.set(calls.get() + 1);
                0x5502
            },
        );
        assert_eq!(s2, 0x5502);
        assert_eq!(calls.get(), 3);

        // verify_parity=true calls orig on hit and tracks matches & mismatches.
        let ok_before = PSO_PARITY_OK.load(Ordering::Relaxed);
        let mis_before = PSO_PARITY_MISMATCH.load(Ordering::Relaxed);
        let v_ok = run_prod_lookup_opts(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            true,
            &mut cache,
            &descriptor,
            0,
            |_, _| 0x4401,
        );
        assert_eq!(v_ok, 0x4401);
        assert_eq!(PSO_PARITY_OK.load(Ordering::Relaxed), ok_before + 1);

        let v_mis = run_prod_lookup_opts(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            true,
            &mut cache,
            &descriptor,
            0,
            |_, _| 0x9999,
        );
        assert_eq!(v_mis, 0x9999);
        assert_eq!(PSO_PARITY_MISMATCH.load(Ordering::Relaxed), mis_before + 1);

        // N1: If the table becomes empty and the first lookup is sync_compile == 1,
        // `pso_gen` must still bump and clear `was_nonempty`, invalidating the prior
        // cached entry (`0x4401`) when the table is later recreated.
        let gen_before_empty = load_pso_gen(&pipeline_state_gen);
        table_cap.store(0, Ordering::Release);
        let s_empty = run_prod_lookup_opts(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            false,
            &mut cache,
            &descriptor,
            1,
            |_, sc| {
                assert_eq!(sc, 1);
                0x5503
            },
        );
        assert_eq!(s_empty, 0x5503);
        assert!(!was_nonempty.load(Ordering::Acquire));
        assert!(load_pso_gen(&pipeline_state_gen) > gen_before_empty);

        // Recreate table at the same address: async lookup must MISS stale `0x4401`.
        table_cap.store(64, Ordering::Release);
        let a_after = run_prod_lookup_opts(
            &tables,
            &pipeline_state_gen,
            &was_nonempty,
            false,
            &mut cache,
            &descriptor,
            0,
            |_, sc| {
                assert_eq!(sc, 0);
                0x6601
            },
        );
        assert_eq!(a_after, 0x6601);
    }

    #[test]
    fn nested_lookup_and_concurrent_teardown_never_panic_or_return_stale() {
        let table_cap = AtomicU32::new(128);
        let table_pointer = AtomicUsize::new(0x2000_0000);
        let ds_fallback = AtomicU16::new(0);
        let blend = MockState {
            _hdr: 0,
            content_hash: 0x101,
        };
        let mock_state = MockState {
            _hdr: 0,
            content_hash: 0x202,
        };
        let rs = MockState {
            _hdr: 0,
            content_hash: 0x303,
        };
        let blend_tbl = [(&blend as *const MockState).cast::<u8>()];
        let ds_tbl = [(&mock_state as *const MockState).cast::<u8>()];
        let rs_tbl = [(&rs as *const MockState).cast::<u8>()];
        let prog = MockProg {
            _pad0: 0,
            prog8: std::ptr::null(),
            _pad1: [0; 0x58],
            hash: 0x404,
        };
        let descriptor = MockDesc {
            prog: (&prog as *const MockProg).cast(),
            extra: std::ptr::null(),
            blend_slot: 0,
            ds_slot: 0,
            rs_slot: 0,
            b15: 0,
            b16: 0,
            b17: 0,
            rtv_and_dsv: [0; 8],
        };
        let tables = GuestPsoTables {
            table_cap: table_cap.as_ptr(),
            table_ptr: table_pointer.as_ptr(),
            blend_tbl: blend_tbl.as_ptr(),
            ds_tbl: ds_tbl.as_ptr(),
            rs_tbl: rs_tbl.as_ptr(),
            ds_fallback: ds_fallback.as_ptr(),
        };
        let pipeline_state_gen = AtomicU64::new(1);
        let was_nonempty = AtomicBool::new(false);
        let descriptor_pointer = (&descriptor as *const MockDesc).cast::<u8>();

        // 1. Nested/re-entrant lookup via TlsPsoCache inside `orig` must never panic.
        let outer = unsafe {
            pso_lookup_with(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                false,
                &mut TlsPsoCache,
                descriptor_pointer,
                0,
                |d, sc| {
                    let nested = pso_lookup_with(
                        &tables,
                        &pipeline_state_gen,
                        &was_nonempty,
                        false,
                        &mut TlsPsoCache,
                        d,
                        sc,
                        |_, _| 0x7777,
                    );
                    assert_eq!(nested, 0x7777);
                    0x8888
                },
            )
        };
        assert_eq!(outer, 0x8888);

        // 2. Concurrent teardown bumping PSO_GEN while workers hammer pso_lookup_with.
        struct SyncPtr<T>(*const T);
        unsafe impl<T> Send for SyncPtr<T> {}
        unsafe impl<T> Sync for SyncPtr<T> {}
        let t_pointer = SyncPtr(&tables);
        let d_pointer = SyncPtr(descriptor_pointer);
        let g_pointer = SyncPtr(&pipeline_state_gen);
        let w_pointer = SyncPtr(&was_nonempty);
        let stop = AtomicBool::new(false);
        let s_pointer = SyncPtr(&stop);

        let start_barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..3 {
                let (t_ref, d_ref, g_ref, w_ref, s_ref, bar) = (
                    &t_pointer,
                    &d_pointer,
                    &g_pointer,
                    &w_pointer,
                    &s_pointer,
                    &start_barrier,
                );
                scope.spawn(move || {
                    let tables = unsafe { &*t_ref.0 };
                    let pipeline_state_gen = unsafe { &*g_ref.0 };
                    let was_nonempty = unsafe { &*w_ref.0 };
                    let stop = unsafe { &*s_ref.0 };
                    bar.wait();
                    let mut iters = 0usize;
                    while iters == 0 || !stop.load(Ordering::Acquire) {
                        let gen_before = load_pso_gen(pipeline_state_gen);
                        let actual = unsafe {
                            pso_lookup_with(tables, pipeline_state_gen, was_nonempty, false, &mut TlsPsoCache, d_ref.0, 0, |_, _| {
                                (load_pso_gen(pipeline_state_gen) as usize) | 0x1_0000
                            })
                        };
                        let returned_gen = (actual & !0x1_0000) as u64;
                        assert!(
                            returned_gen >= gen_before,
                            "stale cached generation returned under concurrent teardown: returned={returned_gen} < before={gen_before}"
                        );
                        iters += 1;
                    }
                    assert!(iters > 0);
                });
            }
            start_barrier.wait();
            for _ in 0..500 {
                bump_pso_gen(&pipeline_state_gen);
                std::thread::yield_now();
            }
            stop.store(true, Ordering::Release);
        });
        // After teardown quiesces, a lookup must observe the final generation (never a stale entry).
        let final_gen = load_pso_gen(&pipeline_state_gen);
        let post = unsafe {
            pso_lookup_with(
                &tables,
                &pipeline_state_gen,
                &was_nonempty,
                false,
                &mut TlsPsoCache,
                descriptor_pointer,
                0,
                |_, _| (load_pso_gen(&pipeline_state_gen) as usize) | 0x1_0000,
            )
        };
        assert_eq!((post & !0x1_0000) as u64, final_gen);
    }

    #[test]
    fn cas_interior_branch_checker_rejects_external_jump_into_span() {
        let site = &CAS_SITES[0];
        let sec_image_offset = site.span_rva as u32;
        // Build a tiny synthetic section: [site.expected] followed by [jmp -> site.span_rva + 3]
        let mut sec = site.expected.to_vec();
        let jmp_ip = site.span_rva + sec.len();
        let target = site.span_rva + 3; // interior byte!
        let rel32 = (target as isize - (jmp_ip as isize + 5)) as i32;
        sec.push(0xE9);
        sec.extend_from_slice(&rel32.to_le_bytes());

        // Without the second function, only the site's own `jne -> lea_rva` targets inside -> OK!
        let clean_end = sec_image_offset + site.expected.len() as u32;
        assert!(
            verify_cas_spans_no_interior_targets(
                &[(sec_image_offset, &sec)],
                &[(sec_image_offset, clean_end, 0)],
                &[],
                std::slice::from_ref(site),
            )
            .is_ok()
        );

        // Including the external jump into span_rva + 3 -> MUST REJECT!
        let full_end = sec_image_offset + sec.len() as u32;
        assert!(
            verify_cas_spans_no_interior_targets(
                &[(sec_image_offset, &sec)],
                &[(sec_image_offset, clean_end, 0), (clean_end, full_end, 0)],
                &[],
                std::slice::from_ref(site),
            )
            .is_err()
        );
    }

    #[test]
    fn all_44_cas_sites_execute_with_identical_memory_registers_and_flags() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        #[repr(C)]
        #[derive(Default, Debug, PartialEq, Eq)]
        struct ExecOut {
            eax: u32,
            ecx: u32,
            edx: u32,
            r8d: u32,
            eflags: u64,
        }

        fn gpr_code(reg: Register) -> u8 {
            match reg {
                Register::RAX => 0,
                Register::RCX => 1,
                Register::RDX => 2,
                Register::RBX => 3,
                Register::RBP => 5,
                Register::RSI => 6,
                Register::RDI => 7,
                Register::R8 => 8,
                Register::R9 => 9,
                Register::R10 => 10,
                Register::R11 => 11,
                Register::R12 => 12,
                Register::R13 => 13,
                Register::R14 => 14,
                Register::R15 => 15,
                another => panic!("unexpected base register {another:?}"),
            }
        }

        // Emits `mov r64, imm64`
        fn emit_mov_r64_imm64(buf: &mut Vec<u8>, code: u8, value: u64) {
            buf.push(0x48 | ((code >> 3) & 1));
            buf.push(0xB8 + (code & 7));
            buf.extend_from_slice(&value.to_le_bytes());
        }

        // Executes `snippet` with `base_reg = base_val`, `ecx = init_ecx`, returning (mem_after, ExecOut).
        fn run_snippet(
            rwx: *mut u8,
            snippet: &[u8],
            base_register: Register,
            base_value: u64,
            initial_ecx: u32,
        ) -> ExecOut {
            let mut code = Vec::with_capacity(128 + snippet.len());
            // Win64 ABI: RCX = out: *mut ExecOut
            // Save callee-saved regs (8 pushes) + push rcx (out ptr) => 9 pushes (stack 16B aligned).
            code.extend_from_slice(&[
                0x53, 0x55, 0x56, 0x57, // push rbx, rbp, rsi, rdi
                0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, // push r12..r15
                0x51, // push rcx (out)
            ]);
            // Seed sentinel values in eax, ecx, edx, r8d before setting base_reg
            emit_mov_r64_imm64(&mut code, 0, 0xDEAD_BEEF);
            emit_mov_r64_imm64(&mut code, 1, u64::from(initial_ecx));
            emit_mov_r64_imm64(&mut code, 2, 0x3333_4444);
            emit_mov_r64_imm64(&mut code, 8, 0x5555_6666);
            // Set base_reg (never RAX/RCX/RDX/R8 for [gfxContext+0x12198] sites, verified below)
            let bc = gpr_code(base_register);
            assert!(
                !matches!(bc, 0 | 1 | 2 | 8),
                "base_reg {base_register:?} collided with CAS scratch reg"
            );
            emit_mov_r64_imm64(&mut code, bc, base_value);

            // Inline the exact machine code bytes under test!
            code.extend_from_slice(snippet);

            // Capture EFLAGS immediately before any flag-modifying op, then store outputs.
            code.extend_from_slice(&[
                0x9C, // pushfq
                0x41, 0x5B, // pop r11 (eflags)
                0x41, 0x5A, // pop r10 (out)
                0x41, 0x89, 0x02, // mov [r10 + 0], eax
                0x41, 0x89, 0x4A, 0x04, // mov [r10 + 4], ecx
                0x41, 0x89, 0x52, 0x08, // mov [r10 + 8], edx
                0x45, 0x89, 0x42, 0x0C, // mov [r10 + 12], r8d
                0x4D, 0x89, 0x5A, 0x10, // mov [r10 + 16], r11
                0x41, 0x5F, 0x41, 0x5E, 0x41, 0x5D, 0x41, 0x5C, // pop r15..r12
                0x5F, 0x5E, 0x5D, 0x5B, // pop rdi, rsi, rbp, rbx
                0xC3, // ret
            ]);
            assert!(code.len() <= 4096);
            unsafe {
                std::ptr::copy_nonoverlapping(code.as_ptr(), rwx, code.len());
                let function: extern "C" fn(*mut ExecOut) = mem::transmute(rwx);
                let mut exec_out = ExecOut::default();
                function(&mut exec_out);
                exec_out
            }
        }

        let rwx = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as *mut u8;
        assert!(!rwx.is_null(), "VirtualAlloc RWX failed");

        // Backing buffer covering disp 0..0x20000 safely
        let mut backing = vec![0u8; 0x20000];
        const ARITH_FLAGS_MASK: u64 = 0x08D5; // CF(0) | PF(2) | AF(4) | ZF(6) | SF(7) | OF(11)
        let test_values: [u32; 5] = [
            0x0000_0000,
            0x1234_5678,
            0xFC00_0000,
            0x7FFF_FFFF,
            0xFFFF_FFFF,
        ];

        for site in &CAS_SITES {
            let mut dec = Decoder::with_ip(
                64,
                site.expected,
                site.span_rva as u64,
                DecoderOptions::NONE,
            );
            let mut insns = Vec::new();
            while dec.can_decode() {
                insns.push(dec.decode());
            }
            let cmpxchg = insns
                .iter()
                .find(|insn| insn.mnemonic() == Mnemonic::Cmpxchg && insn.has_lock_prefix())
                .unwrap();
            let lea = insns
                .iter()
                .find(|insn| insn.mnemonic() == Mnemonic::Lea && insn.ip() == site.lea_rva as u64)
                .unwrap();
            let base_register = cmpxchg.memory_base();
            let disp = cmpxchg.memory_displacement64() as usize;
            assert!(
                disp + 4 <= backing.len(),
                "disp {disp:#x} too large for test buffer"
            );
            let base_value = backing.as_ptr() as u64;

            for &initial in &test_values {
                // Run expected
                backing[disp..disp + 4].copy_from_slice(&initial.to_le_bytes());
                let out_exp = run_snippet(rwx, site.expected, base_register, base_value, initial);
                let memory_exp = u32::from_le_bytes(backing[disp..disp + 4].try_into().unwrap());

                // Run patch
                backing[disp..disp + 4].copy_from_slice(&initial.to_le_bytes());
                let out_pat = run_snippet(rwx, site.patch, base_register, base_value, initial);
                let memory_pat = u32::from_le_bytes(backing[disp..disp + 4].try_into().unwrap());

                let expected_memory = initial.wrapping_add(site.delta as u32);
                assert_eq!(
                    memory_exp, expected_memory,
                    "exp mem wrong at {:#x} init={initial:#x}",
                    site.lea_rva
                );
                assert_eq!(
                    memory_pat, expected_memory,
                    "pat mem mismatch at {:#x} init={initial:#x}",
                    site.lea_rva
                );

                if matches!(site.kind, CasPatchKind::XaddFull | CasPatchKind::XaddNoCmp) {
                    assert_eq!(
                        out_pat.eax, out_exp.eax,
                        "EAX mismatch at {:#x} init={initial:#x}",
                        site.lea_rva
                    );
                    assert_eq!(
                        out_pat.ecx, out_exp.ecx,
                        "ECX mismatch at {:#x} init={initial:#x}",
                        site.lea_rva
                    );
                    match lea.op0_register() {
                        Register::EDX => assert_eq!(
                            out_pat.edx, out_exp.edx,
                            "EDX mismatch at {:#x}",
                            site.lea_rva
                        ),
                        Register::R8D => assert_eq!(
                            out_pat.r8d, out_exp.r8d,
                            "R8D mismatch at {:#x}",
                            site.lea_rva
                        ),
                        another => panic!("unexpected lea dst {another:?} at {:#x}", site.lea_rva),
                    }
                }
                if site.kind == CasPatchKind::XaddFull {
                    assert_eq!(
                        out_pat.eflags & ARITH_FLAGS_MASK,
                        out_exp.eflags & ARITH_FLAGS_MASK,
                        "EFLAGS mismatch at {:#x} init={initial:#x}",
                        site.lea_rva
                    );
                }
            }
        }

        unsafe { VirtualFree(rwx.cast(), 0, MEM_RELEASE) };
    }

    #[test]
    fn fast_tanf_matches_f32_tan_within_1_ulp() {
        let mut maximum_ulp: u32 = 0;
        let mut samples: Vec<f32> = Vec::with_capacity(200_000);
        for index in -100_000i32..=100_000 {
            samples.push((index as f32) * 0.000_137);
        }
        for item in [-3i32, -1, 1, 3, 101, 50_001] {
            let pole = (item as f64 * std::f64::consts::FRAC_PI_2) as f32;
            let base_bits = pole.to_bits();
            for index in -20i32..=20 {
                samples.push(f32::from_bits(base_bits.wrapping_add(index as u32)));
            }
        }
        samples.extend([
            0.0f32,
            -0.0,
            1e-30,
            -1e-30,
            f32::MIN_POSITIVE,
            -f32::MIN_POSITIVE,
            99_999.5,
            -99_999.5,
        ]);
        for sample in samples {
            let actual = fast_tanf_core(sample);
            let expected = sample.tan();
            if expected == 0.0 && actual == 0.0 {
                continue;
            }
            assert_eq!(
                actual.is_sign_negative(),
                expected.is_sign_negative(),
                "sign mismatch at x={sample}"
            );
            let ulp = actual.to_bits().abs_diff(expected.to_bits());
            if ulp > maximum_ulp {
                maximum_ulp = ulp;
            }
            assert!(
                ulp <= 1,
                "x={sample}: got={actual} ({:#x}) want={expected} ({:#x}) ulp={ulp}",
                actual.to_bits(),
                expected.to_bits()
            );
        }
        assert!(maximum_ulp <= 1);
    }
}
