//! Bit-exact `=check` parity: the title's function runs and its output is
//! kept, the Rust replacement's output is compared byte for byte.

use super::bridge;
use super::render;
use super::render::BIND_CMP_TABLES_PROLOGUE;
use super::render::BIND_GFX_TABLES_PROLOGUE;
use super::render::BIND_SHADER_PARAMS_PROLOGUE;
use super::render::CLEAR_BOUND_SLOTS_PROLOGUE;
use super::ring;
use super::ring::ALLOC_CMP_PROLOGUE;
use super::ring::ALLOC_GFX_PROLOGUE;
use super::ring::BUMP_FAST_PROLOGUE;
use super::ring::INC_USERS_PROLOGUE;
use super::tables;
use super::tables::CMP_PROLOGUE;
use super::tables::COPY_CBV_PROLOGUE;
use super::tables::COPY_SRV_PROLOGUE;
use super::tables::COPY_UAV_PROLOGUE;
use super::tables::GFX_PROLOGUE;
use std::mem;
use std::ptr;
use std::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

pub const CHECK_TABLES: u8 = 1;
pub const CHECK_RENDER: u8 = 2;
pub const CHECK_RING: u8 = 4;

/// The checked entry points, by site index.
pub const SITES: [(&str, usize); 13] = [
    ("tables.gfx_fill", 0x4d9_efd0),
    ("tables.cmp_fill", 0x4ee_c8e0),
    ("tables.copy_srv", 0x4fd_2b50),
    ("tables.copy_cbv", 0x4fd_2bf0),
    ("tables.copy_uav", 0x4fd_2c60),
    ("render.bind_material", 0x4da_8bd0),
    ("render.clear_slots", 0x4da_9ec0),
    ("render.bind_gfx_tables", 0x248_c2a0),
    ("render.bind_cmp_tables", 0x248_c6b0),
    ("ring.bump_fast", 0x4d9_d9a0),
    ("ring.inc_users", 0x4d9_f420),
    ("ring.alloc_gfx", 0x4d9_f3e0),
    ("ring.alloc_cmp", 0x4e3_2420),
];

pub const GFX_FILL: usize = 0;
pub const CMP_FILL: usize = 1;
pub const COPY_SRV: usize = 2;
pub const COPY_CBV: usize = 3;
pub const COPY_UAV: usize = 4;
pub const BIND_MATERIAL: usize = 5;
pub const CLEAR_SLOTS: usize = 6;
pub const BIND_GFX_TABLES: usize = 7;
pub const BIND_CMP_TABLES: usize = 8;
pub const BUMP_FAST: usize = 9;
pub const INC_USERS: usize = 10;
pub const ALLOC_GFX: usize = 11;
pub const ALLOC_CMP: usize = 12;

/// The field offset reported for a return value.
pub const RETURN: usize = 0xffff_ffff;

const LOGGED_FIRST: u64 = 16;
const SUMMARY_FROM: u64 = 4096;
const HEX_WINDOW: usize = 16;

struct Counters {
    calls: AtomicU64,
    exact: AtomicU64,
    mismatches: AtomicU64,
    unverified: AtomicU64,
    logged: AtomicU64,
}

impl Counters {
    #[allow(clippy::declare_interior_mutable_const)]
    const ZERO: Self = Self {
        calls: AtomicU64::new(0),
        exact: AtomicU64::new(0),
        mismatches: AtomicU64::new(0),
        unverified: AtomicU64::new(0),
        logged: AtomicU64::new(0),
    };
}

static COUNTERS: [Counters; SITES.len()] = [Counters::ZERO; SITES.len()];
static LAST_SITE: AtomicUsize = AtomicUsize::new(usize::MAX);
static LAST_OFFSET: AtomicUsize = AtomicUsize::new(usize::MAX);
static TRAMPS: [AtomicUsize; SITES.len()] = [const { AtomicUsize::new(0) }; SITES.len()];
static IMAGE: AtomicUsize = AtomicUsize::new(0);

fn called(site: usize) {
    let n = COUNTERS[site].calls.fetch_add(1, Relaxed) + 1;
    if n >= SUMMARY_FROM && n.is_power_of_two() {
        log_summary();
    }
}

/// One site's counters at a point in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SiteCounts {
    pub calls: u64,
    pub exact: u64,
    pub mismatches: u64,
    pub unverified: u64,
}

/// The counters of `site`.
pub fn counts(site: usize) -> SiteCounts {
    let counter = &COUNTERS[site];
    SiteCounts {
        calls: counter.calls.load(Relaxed),
        exact: counter.exact.load(Relaxed),
        mismatches: counter.mismatches.load(Relaxed),
        unverified: counter.unverified.load(Relaxed),
    }
}

/// The site and field offset of the most recent mismatch.
pub fn last_mismatch() -> Option<(usize, usize)> {
    let site = LAST_SITE.load(Relaxed);
    (site != usize::MAX).then(|| (site, LAST_OFFSET.load(Relaxed)))
}

fn hex(raw_bytes: &[u8]) -> String {
    raw_bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn mismatch(site: usize, field_offset: usize, expected: &[u8], got: &[u8]) {
    let counter = &COUNTERS[site];
    let n = counter.mismatches.fetch_add(1, Relaxed) + 1;
    LAST_SITE.store(site, Relaxed);
    LAST_OFFSET.store(field_offset, Relaxed);
    if n <= LOGGED_FIRST || n.is_power_of_two() {
        let logged = counter.logged.fetch_add(1, Relaxed) + 1;
        tracing::warn!(
            site = SITES[site].0,
            rva = format_args!("{:#x}", SITES[site].1),
            field_offset = format_args!("{field_offset:#x}"),
            expected_hex = %hex(expected),
            got_hex = %hex(got),
            rate_limited = n - logged,
            "recomp check: mismatch"
        );
    }
}

/// Counts a call of `site` whose output the check could not compare.
pub fn unverified(site: usize) {
    called(site);
    COUNTERS[site].unverified.fetch_add(1, Relaxed);
}

/// Counts a call of `site` and compares the title's bytes `expected` with the
/// replacement's `got` (same length); returns the first differing offset.
pub fn bytes(site: usize, expected: &[u8], actual: &[u8]) -> Option<usize> {
    called(site);
    let location = first_difference(expected, actual);
    match location {
        None => {
            COUNTERS[site].exact.fetch_add(1, Relaxed);
        }
        Some(location) => {
            let finish = (location + HEX_WINDOW)
                .min(expected.len())
                .min(actual.len());
            mismatch(
                site,
                location,
                &expected[location.min(finish)..finish],
                &actual[location.min(finish)..finish],
            );
        }
    }
    location
}

/// As [`bytes`] for several fields of one call: each `(field_offset,
/// expected, got)`; the call is exact when every field is.
pub fn fields(site: usize, list: &[(usize, u64, u64)]) -> Option<usize> {
    called(site);
    let bad = list.iter().find(|(_, e, g)| e != g);
    match bad {
        None => {
            COUNTERS[site].exact.fetch_add(1, Relaxed);
            None
        }
        Some(&(location, e, g)) => {
            mismatch(site, location, &e.to_le_bytes(), &g.to_le_bytes());
            Some(location)
        }
    }
}

fn first_difference(raw_bytes: &[u8], this_bytes: &[u8]) -> Option<usize> {
    if raw_bytes.len() != this_bytes.len() {
        return Some(
            raw_bytes
                .iter()
                .zip(this_bytes)
                .position(|(byte, this_byte)| byte != this_byte)
                .unwrap_or(raw_bytes.len().min(this_bytes.len())),
        );
    }
    if raw_bytes == this_bytes {
        return None;
    }
    raw_bytes
        .iter()
        .zip(this_bytes)
        .position(|(byte, this_byte)| byte != this_byte)
}

/// Logs one line per checked site that ran.
pub fn log_summary() {
    for (index, (name, rva)) in SITES.iter().enumerate() {
        let c = counts(index);
        if c.calls == 0 {
            continue;
        }
        tracing::info!(
            site = name,
            rva = format_args!("{rva:#x}"),
            calls = c.calls,
            exact = c.exact,
            mismatches = c.mismatches,
            unverified = c.unverified,
            "recomp check summary"
        );
    }
}

/// Whether any checked site ran.
pub fn any_ran() -> bool {
    (0..SITES.len()).any(|index| counts(index).calls != 0)
}

fn module_of(site: usize) -> u8 {
    match site {
        GFX_FILL..=COPY_UAV => CHECK_TABLES,
        BIND_MATERIAL..=BIND_CMP_TABLES => CHECK_RENDER,
        _ => CHECK_RING,
    }
}

fn original(site: usize) -> usize {
    bridge::host_original(SITES[site].1).unwrap_or_else(|| TRAMPS[site].load(Acquire))
}

fn image() -> usize {
    IMAGE.load(Relaxed)
}

type CtxFn = unsafe extern "win64" fn(*mut u8);

unsafe extern "win64" fn run_gfx_fill(context: *mut u8, layout: *const u8, target: *mut u8) {
    unsafe {
        tables::check_fill_with(
            GFX_FILL,
            context,
            layout,
            target,
            image(),
            true,
            original(GFX_FILL),
        )
    }
}

unsafe extern "win64" fn run_cmp_fill(context: *mut u8, layout: *const u8, target: *mut u8) {
    unsafe {
        tables::check_fill_with(
            CMP_FILL,
            context,
            layout,
            target,
            image(),
            false,
            original(CMP_FILL),
        )
    }
}

unsafe extern "win64" fn run_copy_srv(table: *mut u8, record: usize, object: *const u8) {
    unsafe { tables::check_copy(COPY_SRV, table, record, object, image(), original(COPY_SRV)) }
}

unsafe extern "win64" fn run_copy_cbv(table: *mut u8, record: u32, object: *const u8) {
    unsafe {
        tables::check_copy(
            COPY_CBV,
            table,
            record as usize,
            object,
            image(),
            original(COPY_CBV),
        )
    }
}

unsafe extern "win64" fn run_copy_uav(table: *mut u8, record: usize, object: *const u8) {
    unsafe { tables::check_copy(COPY_UAV, table, record, object, image(), original(COPY_UAV)) }
}

unsafe extern "win64" fn run_bind_material(mat: usize, context: usize, bc: usize) -> u64 {
    unsafe { render::check_bind_material(mat, context, bc, image(), original(BIND_MATERIAL)) }
}

unsafe extern "win64" fn run_clear_slots(context: *mut u8) {
    unsafe {
        render::check_clear_slots(
            context,
            mem::transmute::<usize, CtxFn>(original(CLEAR_SLOTS)),
        )
    }
}

unsafe extern "win64" fn run_bind_gfx_tables(context: *mut u8) {
    unsafe { mem::transmute::<usize, CtxFn>(original(BIND_GFX_TABLES))(context) };
    unverified(BIND_GFX_TABLES);
}

unsafe extern "win64" fn run_bind_cmp_tables(context: *mut u8) {
    unsafe { mem::transmute::<usize, CtxFn>(original(BIND_CMP_TABLES))(context) };
    unverified(BIND_CMP_TABLES);
}

unsafe extern "win64" fn run_bump_fast(
    context_ring: *mut u8,
    size: u32,
    alignment: u32,
) -> *mut u8 {
    unsafe { ring::check_bump_fast(context_ring, size, alignment, image(), original(BUMP_FAST)) }
}

unsafe extern "win64" fn run_inc_users(pointer: *mut u8) {
    unsafe { ring::check_inc_users(pointer, image(), original(INC_USERS)) }
}

unsafe extern "win64" fn run_alloc_gfx(
    base_context: *mut u8,
    size: u32,
    alignment: u32,
) -> *mut u8 {
    unsafe {
        ring::check_alloc(
            ALLOC_GFX,
            base_context,
            size,
            alignment,
            true,
            image(),
            original(ALLOC_GFX),
        )
    }
}

unsafe extern "win64" fn run_alloc_cmp(
    base_context: *mut u8,
    size: u32,
    alignment: u32,
) -> *mut u8 {
    unsafe {
        ring::check_alloc(
            ALLOC_CMP,
            base_context,
            size,
            alignment,
            false,
            image(),
            original(ALLOC_CMP),
        )
    }
}

const PROLOGUES: [&[u8]; SITES.len()] = [
    GFX_PROLOGUE,
    CMP_PROLOGUE,
    COPY_SRV_PROLOGUE,
    COPY_CBV_PROLOGUE,
    COPY_UAV_PROLOGUE,
    BIND_SHADER_PARAMS_PROLOGUE,
    CLEAR_BOUND_SLOTS_PROLOGUE,
    BIND_GFX_TABLES_PROLOGUE,
    BIND_CMP_TABLES_PROLOGUE,
    BUMP_FAST_PROLOGUE,
    INC_USERS_PROLOGUE,
    ALLOC_GFX_PROLOGUE,
    ALLOC_CMP_PROLOGUE,
];

const PATCH_MAX: usize = 24;

#[cfg(windows)]
pub(crate) unsafe fn install(base: usize, size: usize, modules: u8) -> usize {
    IMAGE.store(base, Release);
    let runners: [usize; SITES.len()] = [
        run_gfx_fill as *const () as usize,
        run_cmp_fill as *const () as usize,
        run_copy_srv as *const () as usize,
        run_copy_cbv as *const () as usize,
        run_copy_uav as *const () as usize,
        run_bind_material as *const () as usize,
        run_clear_slots as *const () as usize,
        run_bind_gfx_tables as *const () as usize,
        run_bind_cmp_tables as *const () as usize,
        run_bump_fast as *const () as usize,
        run_inc_users as *const () as usize,
        run_alloc_gfx as *const () as usize,
        run_alloc_cmp as *const () as usize,
    ];
    let starts = SITES.map(|(_, image_offset)| image_offset as u32);
    let ends = unsafe { velo_loader::function_ends(base, &starts) };
    let mut positioned = 0;
    for (site, &(name, rva)) in SITES.iter().enumerate() {
        if modules & module_of(site) == 0 {
            continue;
        }
        if bridge::recomp_owns(rva) {
            tracing::info!(
                site = name,
                rva = format_args!("{rva:#x}"),
                "recomp check: entry owned by sga record, left to it"
            );
            continue;
        }
        if bridge::publish(rva, runners[site]) {
            positioned += 1;
            tracing::info!(
                site = name,
                rva = format_args!("{rva:#x}"),
                "recomp check: runs inside the host detour"
            );
            continue;
        }
        let target = super::FunctionTarget {
            name,
            offset: rva,
            prologue: PROLOGUES[site],
            replacement: runners[site],
        };
        let verified = unsafe { super::verify_target(base, size, &target) };
        let Some(finish) = ends[site].filter(|_| verified == super::RecompStatus::Done) else {
            tracing::warn!(site = name, ?verified, "recomp check: entry left as it was");
            continue;
        };
        let location = base + rva;
        let length = PATCH_MAX.min(finish as usize - rva);
        let mut earlier = [0u8; PATCH_MAX];
        unsafe { ptr::copy_nonoverlapping(location as *const u8, earlier.as_mut_ptr(), length) };
        match unsafe {
            velo_loader::detour_found(
                location,
                base + finish as usize,
                runners[site],
                &TRAMPS[site],
            )
        } {
            Ok(()) => {
                let alive = unsafe { std::slice::from_raw_parts(location as *const u8, length) };
                let patched = alive
                    .iter()
                    .zip(&earlier)
                    .rposition(|(left, right)| left != right)
                    .map_or(5, |value| (value + 1).max(5));
                bridge::record_owned(rva, &earlier[..patched], runners[site]);
                positioned += 1;
                tracing::info!(
                    site = name,
                    rva = format_args!("{rva:#x}"),
                    "recomp check: title and Rust run side by side"
                );
            }
            Err(e) => tracing::warn!(site = name, error = %e, "recomp check: detour refused"),
        }
    }
    positioned
}

pub(crate) trait Mem {
    unsafe fn rd<T: Copy>(&mut self, addr: usize) -> T;
    unsafe fn wr<T: Copy>(&mut self, addr: usize, v: T);
    fn runs_calls(&mut self) -> bool;
}

pub(crate) struct Direct;

impl Mem for Direct {
    #[inline(always)]
    unsafe fn rd<T: Copy>(&mut self, address: usize) -> T {
        unsafe { (address as *const T).read_unaligned() }
    }
    #[inline(always)]
    unsafe fn wr<T: Copy>(&mut self, address: usize, v: T) {
        unsafe { (address as *mut T).write_unaligned(v) }
    }
    #[inline(always)]
    fn runs_calls(&mut self) -> bool {
        true
    }
}

const JOURNAL_LEN: usize = 256;

pub(crate) struct Journal {
    writes: [(usize, u64, u8); JOURNAL_LEN],
    len: usize,
    pub(crate) overflow: bool,
    pub(crate) calls: u32,
}

impl Journal {
    pub(crate) fn new() -> Self {
        Self {
            writes: [(0, 0, 0); JOURNAL_LEN],
            len: 0,
            overflow: false,
            calls: 0,
        }
    }

    pub(crate) fn writes(&self) -> &[(usize, u64, u8)] {
        &self.writes[..self.len]
    }

    pub(crate) unsafe fn verify(&self, site: usize, anchor: usize) -> Option<usize> {
        let mut list = [(0usize, 0u64, 0u64); JOURNAL_LEN];
        for (index, (slot, &(address, value, size))) in
            list.iter_mut().zip(self.writes()).enumerate()
        {
            let size = usize::from(size);
            let mut current_time = [0u8; 8];
            unsafe {
                ptr::copy_nonoverlapping(address as *const u8, current_time.as_mut_ptr(), size)
            };
            let mut le_bytes = value.to_le_bytes();
            le_bytes[size..].fill(0);
            for &(later, lval, lsize) in &self.writes()[index + 1..] {
                for (this_index, b) in lval
                    .to_le_bytes()
                    .iter()
                    .enumerate()
                    .take(usize::from(lsize))
                {
                    let p = later + this_index;
                    if p >= address && p < address + size {
                        le_bytes[p - address] = *b;
                    }
                }
            }
            let location = le_bytes
                .iter()
                .zip(&current_time)
                .position(|(le_byte, n)| le_byte != n)
                .unwrap_or(0);
            *slot = (
                (address + location).wrapping_sub(anchor),
                u64::from_le_bytes(le_bytes),
                u64::from_le_bytes(current_time),
            );
        }
        fields(site, &list[..self.len])
    }
}

impl Mem for Journal {
    unsafe fn rd<T: Copy>(&mut self, address: usize) -> T {
        let size = mem::size_of::<T>();
        let mut buffer = [0u8; 16];
        unsafe { ptr::copy_nonoverlapping(address as *const u8, buffer.as_mut_ptr(), size) };
        for &(location, value, length) in self.writes() {
            let raw_bytes = value.to_le_bytes();
            for (index, byte) in raw_bytes.iter().enumerate().take(usize::from(length)) {
                let p = location + index;
                if p >= address && p < address + size {
                    buffer[p - address] = *byte;
                }
            }
        }
        unsafe { (buffer.as_ptr() as *const T).read_unaligned() }
    }

    unsafe fn wr<T: Copy>(&mut self, address: usize, v: T) {
        let size = mem::size_of::<T>();
        if size > 8 || self.len == JOURNAL_LEN {
            self.overflow = true;
            return;
        }
        let mut data_word = [0u8; 8];
        unsafe {
            ptr::copy_nonoverlapping(&v as *const T as *const u8, data_word.as_mut_ptr(), size)
        };
        self.writes[self.len] = (address, u64::from_le_bytes(data_word), size as u8);
        self.len += 1;
    }

    fn runs_calls(&mut self) -> bool {
        self.calls += 1;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_bytes_count_exact_and_a_flipped_byte_reports_its_offset() {
        let site = BUMP_FAST;
        let earlier = counts(site);
        let first = [7u8; 64];
        let mut second = first;
        assert_eq!(bytes(site, &first, &second), None);
        second[37] ^= 0x80;
        assert_eq!(bytes(site, &first, &second), Some(37));
        assert_eq!(last_mismatch(), Some((site, 37)));
        let later = counts(site);
        assert_eq!(later.calls - earlier.calls, 2);
        assert_eq!(later.exact - earlier.exact, 1);
        assert_eq!(later.mismatches - earlier.mismatches, 1);
    }

    #[test]
    fn a_journal_holds_writes_back_and_reads_through_them() {
        let mut memory = [0u8; 32];
        let base = memory.as_mut_ptr() as usize;
        let mut journal = Journal::new();
        unsafe {
            journal.wr::<u32>(base + 4, 0xdead_beef);
            journal.wr::<u8>(base + 5, 0x11);
            assert_eq!(journal.rd::<u32>(base + 4), 0xdead_11ef);
            assert_eq!(journal.rd::<u64>(base), 0xdead_11ef_0000_0000);
        }
        assert_eq!(
            unsafe { std::slice::from_raw_parts(base as *const u8, 32) },
            [0u8; 32]
        );
        assert!(!journal.runs_calls());
        assert_eq!(journal.calls, 1);
        unsafe { ((base + 4) as *mut u32).write_unaligned(0xdead_11ef) };
        let site = INC_USERS;
        assert_eq!(unsafe { journal.verify(site, base) }, None);
        unsafe { *((base + 5) as *mut u8) = 0x12 };
        assert_eq!(unsafe { journal.verify(site, base) }, Some(5));
    }
}
