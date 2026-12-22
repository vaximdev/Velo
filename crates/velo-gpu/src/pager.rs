//! The layer's allocator of streamed memory, in place of the title's pager.
//!
//! **What it replaces.** The title's pager hands streamed resources
//! address ranges in two windows (A for the CPU, B for the GPU) and
//! maps pool pages under them with page-mapping calls on its own copy
//! queue. Here the windows are one
//! arena of ordinary title memory, write-watched like any plain reservation
//! (`crate::watch`), and nothing is mapped or unmapped in it: the
//! front end replaces the pager's entry points whole (`apps/velo`
//! `hooks::stream_pager`) and they call this module. `xmem_pager_init`
//! publishes the arena as both windows, so every address the title derives
//! from them (window B to A and back) is the arena address itself; the
//! title's own windows stay reserved and idle.
//!
//! **The arena.** A reservation of the window's size in the title's own
//! window's address range, made by the runtime as the title's plain
//! reservations are (`velo_hle` xmem `XMemVirtualAlloc`, registered in
//! `crate::regions`). Its pages are committed where the title's pager
//! mapped pool pages and decommitted where it unmapped them: a block's
//! first pages, as many as its chunk's size rounded to 64 KiB (the title
//! maps no more of a block), and a small page, at the hand-out; all of them
//! when the block or the emptied small page goes back to the free ones
//! (one a storage read still writes: when it leaves its rest). So what the
//! process has committed of the arena is what is handed out, and a title
//! or layer access to memory given back faults as it would on the console
//! once the unmap ran, where it read whatever the next owner wrote. The
//! layer's own reads of title memory at an address it holds from before a
//! release go through the kernel and fail there (`crate::safecopy`). Two
//! of its accesses come after the recording. The rectangle expansion
//! (`crate::draw`) reads its vertices at the submission: a streamed
//! buffer's only where a pipeline got no rectangle stage and its vertex
//! buffer is a piece (the pieces' line counts those reads). It reads a
//! piece's system copy with a copy that fails instead of faulting
//! (`crate::safecopy` `copy_known`): a page decommitted by then leaves the
//! rectangles zeroed and not drawn (counted in the pieces' line), and one
//! handed out again holds the next owner's bytes, as on the console. A
//! read-back's rows (`crate::host` `read_backs`) are written to the
//! address of the title's buffer object, which for a streamed buffer is
//! its piece's and no memory at all (`crate::pieces`).
//!
//! **The shapes.** As the title's pager hands them out:
//! - A chunk of over 61441 bytes gets a block of its own: 64 KiB pages, a
//!   power of two of them, aligned to the block's size, from a buddy
//!   allocator over the arena's pages ([`Buddy`]); the lowest free address
//!   that fits is taken.
//! - A smaller chunk gets 4 KiB slots in a small page (one 64 KiB page of 16
//!   slots); a chunk of the CPU (a resource map's virtual chunk) and one of
//!   the GPU (a physical chunk) never share a page. The first run of free
//!   slots that fits is taken, in the lowest page that has one.
//! - A map with a page count (`small_pages`, the trim of its last virtual
//!   chunk) gives back all of that chunk but its first slots: its page
//!   becomes a small page whose first `small_pages` slots stay handed out.
//!
//! **The budget.** The title's counter `g_mem_stream_pool_used` is kept as
//! the title's pager keeps it, under the title's own lock
//! (`g_xmem_pager_lock`, through the title's lock functions): a block adds
//! its chunk's size rounded to 64 KiB at the map's success, a new small
//! page adds 64 KiB, a small page emptied takes it back. A map whose
//! estimate does not fit under `g_mem_stream_pool_budget` is refused and
//! sets `g_mem_stream_starved`; a new small page is refused when the
//! counter stands at the budget. The peak is kept. This module keeps its
//! own count from what it holds, for the frame line beside the title's.
//!
//! **The loan.** A budget [`lower_budget`] lowered holds the title to less
//! than its console gives it, and while the game runs the title copes by
//! its own means (its fit, its pressure levels). It cannot while it holds
//! the game until the streaming around a point is in (its streaming pause,
//! [`STREAMING_PAUSE`] of `g_sys_pause_q`): with the pool full of what it
//! may not give back, nothing it waits for can come in, and
//! `xmem_stream_pressure_frame_update_q` takes that for a deadlock. Once
//! the pool was refused at its highest pressure level with nothing to give
//! back three times, and the requests it watches neither fell in number
//! nor moved since its last look, it breaks into the debugger while the
//! pause is held: `int3`, exception 0x80000003 at title+0x2279daa in build
//! 1.0.2.1, with `al` = 2 (the pause byte) at the break (#1523). So in that
//! pause a hand-out the lowered budget refuses raises the budget instead
//! (a loan, [`Locked::lend`]): by what the hand-out needs and [`LOAN_STEP`]
//! more, up to a ceiling of the pool's use and the card's room under its
//! target, at most the title's own budget ([`loan_ceiling`]), which every
//! new look at the card in the pause may lower ([`Locked::pause_ceiling`]).
//! The ceiling bounds all the pool's growth in the pause: the budget the
//! title sees stands at most at it, never under the use ([`Locked::settle`]),
//! so a hand-out under the lowered budget and the title's own reservations
//! from the pool are held to the card's room too. The budget is settled so as
//! a hand-out starts, again before each of its loans, and as a hand-out or a
//! release ends: a loan is decided against the very ceiling the budget was
//! just held to, and the title gets its lock back with the budget held to the
//! last look read. A look that comes between two hand-outs or releases is
//! taken at the next. A map is one hand-out: its whole estimate is admitted
//! against the ceiling as it starts, and its blocks are not asked about
//! again. A look that takes room while its chunks are handed out holds the
//! budget as the map ends, so the most the use then stands past what that
//! look left is the map's own size: its blocks, and the small pages it made
//! under the budget. A new small page that finds the budget reached asks
//! again, against the ceiling as it is then. Deciding block by block would
//! refuse halfway, and roll back, a map the title waits on in the very pause
//! the loan is for. With no figures of the card nothing is lent and
//! nothing held. A map refused after its loans (a
//! later chunk that finds no room, the arena not open) takes them back
//! ([`Locked::unlend`]): only what is handed out stays lent. Once the pause
//! is over the budget goes back to the lowered one at every hand-out and
//! release: at once where the pause held it under, with the use where it
//! lent past ([`repaid`]), never under the use.
//!
//! **The GPU side.** Nothing of the arena is on the card: a buffer whose
//! memory lies in it has a piece of the layer's buffers (`crate::pieces`),
//! made from its bytes there and released when the memory comes back here
//! (a block, a small page's slots), and the ray-tracing structures named
//! in that memory end with it (`crate::rt::released`). Mip levels hold no
//! range of the arena: they are held under handles (`crate::mips`). A
//! loaded texture's bytes come with its chunk and go to the card under a
//! handle at the place; the pages that hold nothing else stay handed out
//! and committed, their content given up (`crate::streamed::placed`). Where
//! the title's pager would have unmapped pages of window B, the texture
//! events hear it (`crate::texevents::unmapped`).
//!
//! **Reads in flight.** The title's pager counts a block's users: a storage
//! read into a block holds it from its enqueue to its batch's poll, so a
//! block released meanwhile is not handed out again until the read is done.
//! Here a block or an emptied small page that a read the layer serves still
//! writes ([`install`]'s question, answered by the storage queue) rests
//! until it does not, and is looked at again before the next block is taken.
//! The title's count leaves at the release, as the title's does.
//!
//! **Checks.** A wrong hand-out corrupts memory silently. Every hand-out is
//! taken from free space only, so two live ones cannot overlap; every
//! release is checked against what is live there (a block of that shape, or
//! slots all handed out), and one that does not match is refused and said
//! loudly ([`breach`]).

use crate::cardmem;
use crate::dlss;
use crate::dlssfg;
use crate::framewarp;
use crate::heaps;
use crate::heaps::TINY_CARD;
use crate::host;
use crate::hostmem;
use crate::perf_flags;
use crate::pieces;
use crate::rt;
use crate::slfg;
use crate::texevents;
use crate::xefg;
use std::array;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Arguments;
use std::mem;
use std::sync::MutexGuard;
use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU64, AtomicUsize,
    Ordering::{self, Relaxed},
};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use velo_core::NATIVE_OUTPUT;

/// The pager's page and a small page's slot.
pub const PAGE: usize = 64 << 10;
const SLOT: usize = 4 << 10;
/// The smallest chunk that gets a block of its own (the title's
/// `xmem_pager_alloc_resource_map`: a chunk of 0 to 61441 bytes gets slots).
const BIG: u64 = 61442;
/// Orders of the buddy allocator: blocks of 1 to 2^MAX_ORDER pages.
const MAX_ORDER: usize = 20;

/// Where the title keeps what the allocator works with: offsets resolved to
/// addresses in its image.
#[derive(Clone, Copy, Debug)]
pub struct Title {
    /// `g_xmem_pager_lock` and the title's functions that take and give
    /// it (`fn(&lock)`).
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    /// `g_mem_stream_pool_used`, `g_mem_stream_pool_budget` (eight bytes
    /// each), `g_mem_stream_starved` (a byte) and the peak of the used
    /// count (eight bytes).
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    /// `g_mem_stream_category_budgets`: [`CATEGORIES`] budgets of eight
    /// bytes each.
    pub categories: usize,
    /// `g_sys_pause_q`, the title's pause reasons (a byte), of which
    /// [`STREAMING_PAUSE`] is the one the loan goes by; 0: none known (no
    /// loan).
    pub pause: usize,
}

/// The bit of `g_sys_pause_q` held while the title holds the game until
/// the streaming around a point is in (module comment, **The loan**).
/// `sys_pause_update_q` holds a bit for each kind of pause request held,
/// bit 1 for kind 2, and the title makes a request of kind 2 at one site
/// only: the wait for the streaming around a point, while some of what it
/// counts there is not in.
pub const STREAMING_PAUSE: u8 = 1 << 1;

/// The least a loan raises the budget by past what its hand-out needs: room
/// for the next hand-outs of the same wait, and for the title's own
/// reservations from the pool (its jobs' pages, which it refuses itself at
/// the budget) without a loan each.
const LOAN_STEP: u64 = 64 << 20;

/// The title's streaming categories, each with a budget of its own.
const CATEGORIES: usize = 10;

/// Where the title keeps the allocator's lock and counters ([`install`]).
static TITLE: OnceLock<Title> = OnceLock::new();
/// The pool budget the launch asked for, in bytes; 0 for the title's own
/// ([`install`], [`lower_budget`]).
static ASKED: AtomicU64 = AtomicU64::new(0);
/// The title's own pool budget and the one [`lower_budget`] lowered it to,
/// in bytes; both 0 while the title's stands (nothing is lent).
static OWN: AtomicU64 = AtomicU64::new(0);
static LOWERED: AtomicU64 = AtomicU64::new(0);
/// The most the pool may hold in the title's streaming pause held now
/// ([`Locked::pause_ceiling`]), set at the pause's first hand-out or
/// release with figures of the card; 0 while none is set in one.
static CEILING: AtomicU64 = AtomicU64::new(0);
/// The count of looks at the card ([`crate::cardmem::room`]) that
/// [`CEILING`] was last set at.
static CEILING_LOOK: AtomicU64 = AtomicU64::new(0);
/// Loans made since the start ([`Locked::lend`]).
static LOANS: AtomicU64 = AtomicU64::new(0);
/// What was said in the streaming pause held now ([`SAID_LENT`],
/// [`SAID_HELD`], [`SAID_BLIND`]), each once a pause; cleared as it ends.
static PAUSE_SAID: AtomicU8 = AtomicU8::new(0);
static PAUSE_ACTIVE: AtomicBool = AtomicBool::new(false);
const SAID_LENT: u8 = 1;
const SAID_HELD: u8 = 2;
const SAID_BLIND: u8 = 4;
/// Whether a storage read the layer serves, not finished, writes `[at, at +
/// len)` (`velo_hle` dstorage `destination_in_flight`).
static IN_FLIGHT: OnceLock<fn(usize, usize) -> bool> = OnceLock::new();
/// The arena's start and length, from [`open`].
static ARENA: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// The length of the reservation [`open`] was given, which the title is told as its windows'
/// size (the arena is its whole 64 KiB pages).
static RESERVED: AtomicUsize = AtomicUsize::new(0);

/// Whether any of `[at, at + len)` lies in the address range of streamed memory: the
/// reservation published as the pager's windows, `[base, base + its size)` as the title tests
/// an address against them (false before [`open`]). No buffer of `crate::rt` that holds
/// ray-tracing structures has a card range that meets it, so a structure's card address is
/// never a prebuilt structure's title address, nor an address the title would rebase as one
/// of its windows'.
pub(crate) fn meets_window(location: u64, length: u64) -> bool {
    let (base, size) = (ARENA[0].load(Relaxed) as u64, RESERVED.load(Relaxed) as u64);
    size != 0 && location < base + size && base < location.saturating_add(length.max(1))
}

/// Whether `[at, at + len)` lies in the arena (none before [`open`]).
pub(crate) fn in_arena(location: usize, length: usize) -> bool {
    let (base, size) = (ARENA[0].load(Relaxed), ARENA[1].load(Relaxed));
    size != 0
        && location >= base
        && location
            .checked_add(length)
            .is_some_and(|finish| finish <= base + size)
}

/// The front end replaced the pager's entry points; `title` is where the
/// title keeps its lock and counters, `in_flight` whether a storage read
/// still writes a range, `budget` the pool budget the launch asked for in
/// place of the title's ([`lower_budget`]). Call before the title runs.
pub fn install(title: Title, in_flight: fn(usize, usize) -> bool, allowance: Option<u64>) {
    let _ = TITLE.set(title);
    let _ = IN_FLIGHT.set(in_flight);
    ASKED.store(allowance.unwrap_or(0), Relaxed);
}

const AUTO_FLOOR: u64 = 2880 << 20;
const EIGHT_GB_AUTO_CEIL: u64 = 4000 << 20;
/// Lower ceiling on <=8 GiB cards when frame generation is active at >=1440p,
/// leaving ~800 MiB VRAM headroom for FG optical-flow & backbuffer surfaces.
const EIGHT_GB_FG_HIGHRES_AUTO_CEIL: u64 = 3200 << 20;
/// Nominal 8 GiB VRAM upper bound (covers 8192 MiB cards with minor driver variance).
const EIGHT_GB_VRAM_MAX: u64 = (8 << 30) + (512 << 20);
/// Minimum host physical RAM required before `VELO_STREAM_POOL_12G=1` may raise
/// the stream pool budget above stock (prevents pagefile thrash on 16 GiB RAM PCs).
const STREAM_POOL_12G_MIN_RAM: u64 = 24 << 30;

/// The pool budget to lower the title's to. An explicit budget takes precedence.
/// Without one, cards under 7 GiB start at a third of the available budget.
/// Cards from 7 to under 10 GiB start at three fifths, limited to 4000 MiB
/// (or 3200 MiB on <=8 GiB cards when frame generation is active at >=1440p).
/// Both tiers target a 2880 MiB floor, capped at half the process budget.
/// The 7 to under 10 GiB tier also caps the result at two thirds of the
/// process budget. On larger cards the title's own budget stands.
/// Available budget is the smaller of dedicated memory and process budget.
/// [`lower_budget`] only applies a result below the title's own budget.
#[cfg(test)]
fn auto_stream_budget(requested: u64, process_budget: u64, physical: u64) -> u64 {
    auto_stream_budget_for(requested, process_budget, physical, false)
}

fn auto_stream_budget_for(
    requested: u64,
    process_budget: u64,
    physical: u64,
    fg_highres: bool,
) -> u64 {
    if requested != 0 {
        return requested;
    }
    if process_budget == 0 || !heaps::low_end(physical) {
        return 0;
    }
    let floor = AUTO_FLOOR.min(process_budget / 2);
    if physical < TINY_CARD {
        return (process_budget.min(physical) / 3).max(floor) & !0xFFFF;
    }
    let ceil = if fg_highres && physical <= EIGHT_GB_VRAM_MAX {
        EIGHT_GB_FG_HIGHRES_AUTO_CEIL
    } else {
        EIGHT_GB_AUTO_CEIL
    };
    let avail = process_budget.min(physical);
    let target = (avail * 3 / 5).min(ceil);
    cap_eight_gb_budget(target.max(floor), process_budget) & !0xFFFF
}

#[inline]
fn stream_pool_12g_ram_allowed(total_ram: u64) -> bool {
    total_ram == 0 || total_ram >= STREAM_POOL_12G_MIN_RAM
}

fn host_total_physical_ram() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data filled by GlobalMemoryStatusEx.
    let mut memory: MEMORYSTATUSEX = unsafe { mem::zeroed() };
    memory.dwLength = mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut memory) } != 0 {
        memory.ullTotalPhys
    } else {
        0
    }
}

fn is_highres_for_fg(size: Option<[u32; 2]>) -> bool {
    size.is_some_and(|[w, h]| h >= 1440 || w >= 2560)
}

fn fg_requested(dlss_count: u32, skodar_chosen: bool, xess_asked: bool, presenting: bool) -> bool {
    dlss_count != 0 || skodar_chosen || xess_asked || presenting
}

fn fg_or_framewarp_requested(
    dlss_count: u32,
    skodar_chosen: bool,
    xess_asked: bool,
    presenting: bool,
    framewarp_wanted: bool,
) -> bool {
    fg_requested(dlss_count, skodar_chosen, xess_asked, presenting) || framewarp_wanted
}

static REQUESTED_OUTPUT: OnceLock<[u32; 2]> = OnceLock::new();

pub fn output_requested(size: Option<(u32, u32)>) {
    if let Some((w, h)) = size.filter(|&(item, this_item)| item > 0 && this_item > 0) {
        let _ = REQUESTED_OUTPUT.set([w, h]);
    }
}

fn configured_output_size() -> Option<[u32; 2]> {
    NATIVE_OUTPUT
        .get()
        .map(|&(item, this_item)| [item, this_item])
        .or_else(|| REQUESTED_OUTPUT.get().copied())
}

fn fg_output_size(
    displayed: Option<[u32; 2]>,
    configured: Option<[u32; 2]>,
    alive: Option<[u32; 2]>,
    display: impl FnOnce() -> Option<[u32; 2]>,
) -> Option<[u32; 2]> {
    displayed.or(configured).or(alive).or_else(display)
}

fn fg_highres_active() -> bool {
    let fg_on = fg_or_framewarp_requested(
        dlssfg::asked_count(),
        false,
        xefg::on(),
        slfg::live() || xefg::presents(),
        framewarp::wanted(),
    );
    if !fg_on {
        return false;
    }
    let size = fg_output_size(
        host::shown_client_size(),
        configured_output_size(),
        dlss::live_sizes().map(|(_, output)| output),
        || {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
            };
            // SAFETY: plain display metric queries.
            let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
            (w > 0 && h > 0).then_some([w as u32, h as u32])
        },
    );
    is_highres_for_fg(size)
}

fn cap_eight_gb_budget(target: u64, process_budget: u64) -> u64 {
    let limit = process_budget - process_budget.div_ceil(3);
    target.min(limit)
}

/// Where the title's pool budget came from: [`BUDGET_TITLES`] until
/// [`lower_budget`] lowers it.
static BUDGET_FROM: AtomicU8 = AtomicU8::new(BUDGET_TITLES);
const BUDGET_TITLES: u8 = 0;
const BUDGET_ASKED: u8 = 1;
const BUDGET_AUTO: u8 = 2;
const BUDGET_UNLOCKED: u8 = 3;

/// [`BUDGET_FROM`] in words, for the refusal line.
fn budget_from(origin: u8) -> &'static str {
    match origin {
        BUDGET_ASKED => "asked for at launch",
        BUDGET_AUTO => "automatic for this card's memory",
        BUDGET_UNLOCKED => "unlocked for >=14 GiB VRAM (VELO_STREAM_POOL_12G)",
        _ => "the title's own",
    }
}

/// The budget the launch asked for (`velo run --stream-budget`) takes
/// the place of the title's, with the category budgets lowered in its
/// ratio. Where the launch asked for none and the adapter's dedicated
/// memory is under 10 GiB, a third of the smaller of that and the
/// process's card budget is asked for instead ([`auto_stream_budget`]).
///
/// The title's budgets are constants its graphics init sets by the console
/// it sees (`xmem_set_stream_budgets`: the pool's and one for each
/// category), sized for a console's memory; it asks the system nothing.
/// The card's memory the layer takes for streamed textures and buffers
/// follows what the title streams, so a card with less memory than the
/// console needs the title to stream less, and the budgets are the title's
/// own means for that: its fit lowers the level caps of the lowest
/// priority owners of a category that is over its budget, and a hand-out
/// past the pool's is refused. Lowering the pool's alone would refuse
/// loads without telling the fit what to thin, hence the categories.
///
/// Called from [`open`]: the title's init calls the pager's init right
/// after it has set the budgets and has read the pool's for nothing but
/// that call's arguments, and no hand-out comes before it. A budget is a
/// multiple of 64 KiB, as the title counts its use (a small page is
/// refused where the use equals the budget). Only lower: one at or above
/// the title's leaves the title's.
pub const MIP_JOB_FREE_PAGES_MAX: i32 = 0x7FFF;

const STREAM_POOL_12G_DEFAULT: u64 = 12 << 30;
const STREAM_POOL_UNLOCK_MAX: u64 = 16 << 30;
/// Covers nominal 16 GB, 24 GB, and 32 GB cards.
const STREAM_POOL_MIN_VRAM: u64 = 14 << 30;
const STREAM_POOL_16G_CAP: u64 = 8 << 30;

static MIP_JOB_CLAMP_INSTALLED: AtomicBool = AtomicBool::new(false);
static STREAM_POOL_UNLOCK_APPLIED: AtomicBool = AtomicBool::new(false);

fn parse_stream_pool_12g(contents: Option<&str>) -> bool {
    contents
        .map(str::trim)
        .is_none_or(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"))
}

/// `VELO_STREAM_POOL_12G=1` (default ON on >=14 GiB VRAM adapters): unlocks the
/// streaming pool above Series X's 6.09 GiB cap up to 12 GiB (scaled within 60%
/// of dedicated VRAM and 75% of the reserved pager arena), strictly interlocked
/// with the `0x20CF700` `0x7FFF` safety clamp.
pub fn stream_pool_12g_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let stream_pool_12g =
            parse_stream_pool_12g(env::var("VELO_STREAM_POOL_12G").ok().as_deref());
        if stream_pool_12g {
            tracing::info!(
                "streamed memory: 12 GiB stream-pool unlock armed (VELO_STREAM_POOL_12G=1)"
            );
        }
        stream_pool_12g
    })
}

/// Records whether the mandatory `0x20CF700` `0x7FFF` clamp detour is installed.
pub fn set_mip_job_clamp_installed(installed: bool) {
    MIP_JOB_CLAMP_INSTALLED.store(installed, Ordering::Release);
}

/// True only after `lower_budget` actually raised the title's stream pool budget,
/// keeping `0x20CF700` a 100% unmodified passthrough on sub-14 GiB adapters.
#[inline]
pub fn stream_pool_unlock_applied() -> bool {
    STREAM_POOL_UNLOCK_APPLIED.load(Ordering::Acquire)
}

/// Clamps the byte argument passed into `0x20CF700(free_bytes)` so that its
/// internal `shr rdi, 0x10; mov [rsi + 0x24], edi` stores at most `0x7FFF`.
#[inline]
pub fn clamp_mip_job_free_bytes(free_bytes: i64) -> u64 {
    if free_bytes <= 0 {
        free_bytes as u64
    } else {
        (((free_bytes as u64) >> 16).min(MIP_JOB_FREE_PAGES_MAX as u64)) << 16
    }
}

fn stream_pool_16g_cap_enabled() -> bool {
    static CAP: OnceLock<bool> = OnceLock::new();
    perf_flags::env_bool_default_on(
        &CAP,
        "VELO_STREAM_POOL_16G_CAP",
        "cap the mid-tier stream pool at 8 GiB",
    )
}

fn resolve_unlocked_stream_budget(
    requested: u64,
    owned: u64,
    reserved_arena: usize,
    physical: u64,
    cap_16g: bool,
) -> Option<u64> {
    if owned == 0 || physical < STREAM_POOL_MIN_VRAM {
        return None;
    }
    let vram_cap = (physical * 3 / 5) & !0xFFFF;
    let mut target = if requested > owned {
        requested
            .min(STREAM_POOL_UNLOCK_MAX)
            .min((physical * 3 / 4) & !0xFFFF)
    } else {
        STREAM_POOL_12G_DEFAULT.min(vram_cap)
    };
    // This is a tier ceiling for both automatic unlocks and explicit
    // requests, like the existing arena and dedicated-memory ceilings.
    if cap_16g && !heaps::large_card(physical) {
        target = target.min(STREAM_POOL_16G_CAP);
    }
    if reserved_arena > 0 {
        let arena_cap = ((reserved_arena as u64) * 3 / 4) & !0xFFFF;
        target = target.min(arena_cap);
    }
    target &= !0xFFFF;
    (target > owned).then_some(target)
}

const SERIES_X_POOL: u64 = 6236 << 20;
const FREE_RAM_RESERVE: u64 = 12 << 30;
const FREE_COMMIT_RESERVE: u64 = 14 << 30;
const GROWTH_STEP: u64 = 256 << 20;

fn available_system_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut memory: MEMORYSTATUSEX = unsafe { mem::zeroed() };
    memory.dwLength = mem::size_of::<MEMORYSTATUSEX>() as u32;
    (unsafe { GlobalMemoryStatusEx(&mut memory) } != 0)
        .then_some((memory.ullAvailPhys, memory.ullAvailPageFile))
}

fn limit_growth_to_free_memory(
    requested: u64,
    owned: u64,
    target: u64,
    ram_free: u64,
    commit_free: u64,
) -> u64 {
    if requested != 0 || owned != SERIES_X_POOL {
        return target;
    }
    let space_left = ram_free
        .saturating_sub(FREE_RAM_RESERVE)
        .min(commit_free.saturating_sub(FREE_COMMIT_RESERVE));
    let limit = owned.saturating_add(space_left / 2);
    if limit >= target {
        return target;
    }
    (limit & !(GROWTH_STEP - 1)).max(owned)
}

fn scale_category(value: u64, owned: u64, chosen: u64) -> u64 {
    if owned == 0 || chosen == owned {
        return value;
    }
    if chosen > owned && (value > owned || value % PAGE as u64 != 0) {
        return value;
    }
    let scaled = u128::from(value) * u128::from(chosen) / u128::from(owned);
    (scaled as u64) & !(PAGE as u64 - 1)
}

const KEEP_CATEGORY_AT_OR_UNDER: u64 = 16 << 20;

fn scaled_category_budget(category: u64, requested: u64, owned: u64) -> u64 {
    if owned == 0 || requested >= owned {
        return category;
    }
    let scaled =
        ((u128::from(category) * u128::from(requested) / u128::from(owned)) as u64) & !0xFFFF;
    scaled.max(category.min(KEEP_CATEGORY_AT_OR_UNDER))
}

fn lower_budget() {
    let asked = ASKED.load(Relaxed) & !0xFFFF;
    let from = if asked != 0 {
        BUDGET_ASKED
    } else {
        BUDGET_AUTO
    };
    let source = if asked != 0 {
        "--stream-budget"
    } else {
        "auto for this card's memory"
    };
    let physical = host::host().map_or(0, |value| value.adapter_memory());
    let process = cardmem::figures().map_or(0, |value| value.budget);
    if stream_pool_12g_enabled() && physical >= STREAM_POOL_MIN_VRAM {
        let title_result = title();
        // SAFETY: the title's pool budget, eight bytes in its mapped image.
        let own = unsafe { (title_result.budget as *const u64).read_volatile() };
        if asked == 0 || asked > own {
            let total_ram = host_total_physical_ram();
            if !stream_pool_12g_ram_allowed(total_ram) {
                tracing::info!(
                    total_ram_mib = total_ram >> 20,
                    title_budget_mib = own >> 20,
                    "streamed memory: keeping title stream pool budget on <=16 GiB system RAM to prevent pagefile thrash (refusing VELO_STREAM_POOL_12G=1)"
                );
                return;
            }
            if !MIP_JOB_CLAMP_INSTALLED.load(Ordering::Acquire) {
                tracing::error!(
                    "streamed memory: refusing VELO_STREAM_POOL_12G=1 unlock because the mandatory 0x20CF700 0x7FFF clamp detour is not installed; keeping title budget ({} MB)",
                    own >> 20
                );
                return;
            }
            let reserved = RESERVED.load(Relaxed);
            let (ram_free, commit_free) = available_system_memory().unwrap_or((u64::MAX, u64::MAX));
            let unlocked = resolve_unlocked_stream_budget(
                asked,
                own,
                reserved,
                physical,
                stream_pool_16g_cap_enabled(),
            )
            .map(|target| limit_growth_to_free_memory(asked, own, target, ram_free, commit_free))
            .filter(|&target| target > own);
            match unlocked {
                Some(target) => {
                    STREAM_POOL_UNLOCK_APPLIED.store(true, Ordering::Release);
                    let mut categories = [[0u64; 2]; CATEGORIES];
                    for (index, this_category) in categories.iter_mut().enumerate() {
                        let location = (title_result.categories + index * 8) as *mut u64;
                        // SAFETY: the title's ten category budgets in its mapped image during pager init.
                        unsafe {
                            this_category[0] = location.read_volatile();
                            this_category[1] = scale_category(this_category[0], own, target);
                            location.write_volatile(this_category[1]);
                        }
                    }
                    // SAFETY: the title's pool budget in its mapped image during pager init.
                    unsafe { (title_result.budget as *mut u64).write_volatile(target) };
                    BUDGET_FROM.store(
                        if asked > own {
                            BUDGET_ASKED
                        } else {
                            BUDGET_UNLOCKED
                        },
                        Relaxed,
                    );
                    let mb = |number: usize| {
                        categories
                            .iter()
                            .map(|this_category| {
                                format!("{:.1}", this_category[number] as f64 / 1048576.0)
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    tracing::info!(
                        "streamed memory: unlocked pool budget from {} MB to {} MB (VELO_STREAM_POOL_12G=1, 0x20CF700 0x7FFF clamp active), category budgets from [{}] MB to [{}] MB",
                        own >> 20,
                        target >> 20,
                        mb(0),
                        mb(1)
                    );
                    return;
                }
                None => {
                    tracing::info!(
                        own_mb = own >> 20,
                        reserved_mb = reserved >> 20,
                        physical_mb = physical >> 20,
                        "streamed memory: VELO_STREAM_POOL_12G=1 capped at or below title budget; keeping title budget"
                    );
                    return;
                }
            }
        }
    }
    let fg_highres = fg_highres_active();
    let asked = auto_stream_budget_for(asked, process, physical, fg_highres);
    if asked == 0 {
        return;
    }
    let title_result = title();
    // SAFETY: the title's pool budget, eight bytes in its mapped image.
    let own = unsafe { (title_result.budget as *const u64).read_volatile() };
    if own == 0 || asked >= own {
        if from == BUDGET_AUTO {
            tracing::info!(
                asked_mb = asked >> 20,
                title_mb = own >> 20,
                "streamed memory: automatic budget is at or above the title's budget, which stays"
            );
        } else {
            tracing::warn!(
                asked_mb = asked >> 20,
                title_mb = own >> 20,
                "streamed memory: the budget asked for ({}) is not below the title's, which stays",
                source
            );
        }
        return;
    }
    let mut categories = [[0u64; 2]; CATEGORIES];
    for (index, this_category) in categories.iter_mut().enumerate() {
        let location = (title_result.categories + index * 8) as *mut u64;
        // SAFETY: the title's ten budgets, eight bytes each, in its mapped
        // image; its init thread is in the pager's init and nothing reads
        // them before a hand-out.
        unsafe {
            this_category[0] = location.read_volatile();
            this_category[1] = scaled_category_budget(this_category[0], asked, own);
            location.write_volatile(this_category[1]);
        }
    }
    // SAFETY: the title's pool budget, as above.
    unsafe { (title_result.budget as *mut u64).write_volatile(asked) };
    OWN.store(own, Relaxed);
    LOWERED.store(asked, Relaxed);
    BUDGET_FROM.store(from, Relaxed);
    let mb = |number: usize| {
        categories
            .iter()
            .map(|this_category| format!("{:.1}", this_category[number] as f64 / 1048576.0))
            .collect::<Vec<_>>()
            .join(", ")
    };
    tracing::info!(
        "streamed memory: the title's pool budget lowered from {} MB to {} MB ({}), its category budgets from {} MB to {} MB",
        own >> 20,
        asked >> 20,
        source,
        mb(0),
        mb(1)
    );
}

/// The arena `[base, base + len)` was reserved (in place of
/// `xmem_pager_init`): hand-outs come from it from now on.
pub fn open(base: usize, len: usize) {
    let pages = (len / PAGE) as u32;
    RESERVED.store(len, Relaxed);
    ARENA[0].store(base, Relaxed);
    ARENA[1].store(pages as usize * PAGE, Relaxed);
    *state() = Some(State::new(base, pages));
    lower_budget();
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{:#x}", pages as usize * PAGE),
        "streamed memory: the layer's allocator serves the pager's hand-outs from this arena (both of the pager's \
         windows)"
    );
    // A structure buffer made before the range was known may meet it (counted).
    rt::window_opened(base as u64, len as u64);
}

/// The arena of `len` bytes could not be reserved: the pager's windows
/// stay unset (said).
pub fn not_reserved(len: usize) {
    tracing::error!(
        len = format_args!("{len:#x}"),
        "streamed memory: the arena could not be reserved; the pager's windows stay unset"
    );
}

fn title() -> &'static Title {
    TITLE
        .get()
        .expect("the allocator is installed before the title runs")
}

/// The title's lock, held while this lives.
struct Locked(&'static Title, Cell<bool>);

impl Locked {
    fn take() -> Locked {
        let title_result = title();
        // SAFETY: the title's lock function on its lock, as its pager calls it.
        let lock: extern "system" fn(usize) = unsafe { mem::transmute(title_result.lock_fn) };
        lock(title_result.lock);
        Locked(title_result, Cell::new(false))
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: as above.
        let unlock: extern "system" fn(usize) = unsafe { mem::transmute(self.0.unlock_fn) };
        unlock(self.0.lock);
        if self.1.get() {
            notify_freed(true, FreedSlots::default());
        }
    }
}

impl Locked {
    fn used(&self) -> u64 {
        // SAFETY: the title's counter, eight bytes in its image; written
        // under the lock this holds.
        unsafe { (self.0.used as *const u64).read_volatile() }
    }
    /// Subtracts `bytes` from the title's charged counter without wrapping
    /// near `u64::MAX` if a mismatched release exceeds the charged total.
    fn release_used(&self, raw_bytes: u64) {
        let consumed = self.used();
        if raw_bytes > consumed {
            breach(format_args!(
                "release of {raw_bytes} bytes exceeds the {consumed} bytes charged"
            ));
        }
        self.set_used(consumed.saturating_sub(raw_bytes));
    }
    fn set_used(&self, number: u64) {
        // SAFETY: as above.
        unsafe { (self.0.used as *mut u64).write_volatile(number) }
    }
    fn budget(&self) -> u64 {
        // SAFETY: as above.
        unsafe { (self.0.budget as *const u64).read_volatile() }
    }
    fn starve(&self) {
        // SAFETY: the title's flag, a byte in its image.
        unsafe { (self.0.starved as *mut u8).write_volatile(1) }
    }
    fn peak(&self) {
        let consumed = self.used();
        // SAFETY: the title's peak, eight bytes in its image.
        unsafe {
            let peak = self.0.peak as *mut u64;
            if peak.read_volatile() < consumed {
                peak.write_volatile(consumed);
            }
        }
    }
    fn set_budget(&self, number: u64) {
        // SAFETY: the title's pool budget, eight bytes in its image; the
        // title reads it under the lock this holds (its own reservations
        // from the pool, `xmem_pool_reserve_q`, take the same lock).
        unsafe { (self.0.budget as *mut u64).write_volatile(number) }
    }
    /// Whether the title holds its streaming pause ([`STREAMING_PAUSE`]).
    fn streaming_pause(&self) -> bool {
        // SAFETY: the title's pause reasons, a byte in its image, written
        // under the title's own lock of its pause requests: a read without
        // it sees the byte before or after a change, either of which is a
        // state the title was in.
        self.0.pause != 0
            && unsafe { (self.0.pause as *const u8).read_volatile() } & STREAMING_PAUSE != 0
    }

    /// A hand-out of `asked` bytes does not fit under the budget as the
    /// hand-out's settle left it. The budget is settled again first
    /// ([`Locked::settle`]): a look at the card or a change of the pause
    /// since then is taken before anything is decided, and a loan is decided
    /// against the very ceiling that settle held the budget to, never with
    /// the budget over it (review on #2203). Then true where the hand-out fits
    /// under the budget so settled; in the title's streaming pause, true
    /// where the budget is raised to fit it ([`loan`]); false (the hand-out
    /// is refused) outside the pause, where no budget was lowered, with no
    /// figures of the card, or where it would not fit under the pause's
    /// ceiling ([`Locked::pause_ceiling`]). The first loan of a pause is
    /// said, and a pause with no figures to lend by.
    fn lend(&self, requested: u64) -> bool {
        #[cfg(test)]
        tests::at_lend();
        let pause = self.settle();
        let Some(need) = self.used().checked_add(requested) else {
            return false;
        };
        if need <= self.budget() {
            return true;
        }
        let mb = |number: u64| number >> 20;
        let (ceiling, room) = match pause {
            Pause::Off => return false,
            Pause::Blind => {
                if PAUSE_SAID.fetch_or(SAID_BLIND, Relaxed) & SAID_BLIND == 0 {
                    tracing::info!(
                        "streamed memory: the title holds the game for the streaming around a point and its pool is \
                         full at {} MB, with no figures of the card's memory: nothing is lent in this pause",
                        mb(self.used())
                    );
                }
                return false;
            }
            Pause::Held {
                ceiling,
                room: space_left,
            } => (ceiling, space_left),
        };
        let Some(to) = loan(self.used(), requested, self.budget(), ceiling) else {
            return false;
        };
        if PAUSE_SAID.fetch_or(SAID_LENT, Relaxed) & SAID_LENT == 0 {
            tracing::info!(
                budget_mb = mb(self.budget()),
                own_mb = mb(OWN.load(Relaxed)),
                card_room_mb = mb(room),
                "streamed memory: the title holds the game for the streaming around a point and its pool is full at \
                 {} MB: hand-outs past the budget are lent in this pause up to {} MB, its use and the card's room \
                 (so that it does not take the pool for deadlocked)",
                mb(self.used()),
                mb(ceiling)
            );
        }
        self.set_budget(to);
        LOANS.fetch_add(1, Relaxed);
        true
    }

    /// The most the pool may hold in the title's streaming pause
    /// ([`loan_ceiling`]), by the card's `room` at the `look` a settle took
    /// ([`crate::cardmem::room`]): set at the pause's first hand-out or
    /// release with figures of the card, then at every new look lowered to
    /// what that look gives with the use then, never raised and never under
    /// the use. A ceiling of one look would not see the room fall as the
    /// card's other memory grows over a long pause. Taking a look's room
    /// again with the use grown since would count that growth twice before
    /// the card shows it, so only a new look moves the ceiling, and only
    /// down: the pool's own loads, once on the card, take from the room what
    /// they add to the use, and leave the sum where it was.
    fn pause_ceiling(&self, look: u64, space_left: u64) -> u64 {
        let ceiling = CEILING.load(Relaxed);
        if ceiling != 0 && CEILING_LOOK.load(Relaxed) == look {
            return ceiling;
        }
        let consumed = self.used();
        let renewed = loan_ceiling(consumed, OWN.load(Relaxed), Some(space_left));
        let ceiling = if ceiling == 0 {
            renewed
        } else {
            ceiling.min(renewed).max(consumed)
        };
        CEILING.store(ceiling, Relaxed);
        CEILING_LOOK.store(look, Relaxed);
        ceiling
    }

    /// The budget and the count of loans now, for [`Locked::unlend`].
    fn loans(&self) -> (u64, u64) {
        (self.budget(), LOANS.load(Relaxed))
    }

    /// A hand-out refused after loans made for it ([`Locked::lend`]) leaves
    /// nothing handed out: the budget goes back to what it was `before`
    /// them ([`Locked::loans`], taken under the same hold of the lock), and
    /// so does the count of loans. Never under the use: the title's count is
    /// back where it was then, and at most the budget then. The hand-out's
    /// last settle ([`alloc_map`]) then keeps it to the pause as it is by
    /// then.
    fn unlend(&self, earlier: (u64, u64)) {
        LOANS.store(earlier.1, Relaxed);
        if self.budget() != earlier.0 {
            self.set_budget(earlier.0.max(self.used().saturating_add(0xFFFF) & !0xFFFF));
        }
    }

    /// The budget the title sees, kept to its streaming pause; at every
    /// hand-out and release. In the pause, with a lowered budget and figures
    /// of the card, the budget stands at most at the pause's ceiling, never
    /// under the use ([`Locked::pause_ceiling`]): the card's room bounds all
    /// the pool's growth in the pause, not only what a loan lets past the
    /// lowered budget ([`Locked::lend`]), but also the hand-outs that fit
    /// under it and the title's own reservations from the pool, which it
    /// checks against the budget itself. With no figures the budget is left
    /// as it stands, as without the pause. Once the pause is over the budget
    /// goes back to the lowered one: at once where the pause held it under,
    /// with the use where it lent past ([`repaid`]). Said once a pause where
    /// the pause held the budget under the lowered one, and at the end of a
    /// pause where anything was said in it. The pause byte and the card's
    /// room are read once each, and what was found is given back ([`Pause`]):
    /// a loan is decided by it ([`Locked::lend`]), so by the ceiling the
    /// budget was held to.
    fn settle(&self) -> Pause {
        let lowered = LOWERED.load(Relaxed);
        if lowered == 0 {
            return Pause::Off;
        }
        let budget = self.budget();
        let mb = |number: u64| number >> 20;
        let paused = self.streaming_pause();
        let was_paused = PAUSE_ACTIVE.swap(paused, Relaxed);
        if !paused {
            if was_paused {
                self.1.set(true);
            }
            if CEILING.load(Relaxed) == 0 && budget == lowered && PAUSE_SAID.load(Relaxed) == 0 {
                return Pause::Off;
            }
            CEILING.store(0, Relaxed);
            if PAUSE_SAID.swap(0, Relaxed) != 0 {
                tracing::info!(
                    loans = LOANS.load(Relaxed),
                    "streamed memory: the title's streaming pause is over with the budget at {} MB (in use {} MB); \
                     it goes back to {} MB{}",
                    mb(budget),
                    mb(self.used()),
                    mb(lowered),
                    if budget > lowered {
                        " as the use falls"
                    } else {
                        ""
                    }
                );
            }
            let destination = if budget < lowered {
                lowered
            } else {
                repaid(budget, lowered, self.used())
            };
            if destination != budget {
                self.set_budget(destination);
                self.1.set(true);
                if budget > lowered && destination == lowered {
                    tracing::info!(
                        "streamed memory: the budget lent is back at {} MB",
                        mb(lowered)
                    );
                }
            }
            return Pause::Off;
        }
        let (look, room) = cardmem::room();
        let Some(room) = room else {
            return Pause::Blind;
        };
        let ceiling = self.pause_ceiling(look, room);
        let used = self.used();
        // In 64 KiB, as every budget: the ceiling down to one, the use up.
        let held = (ceiling & !0xFFFF).max(used.saturating_add(0xFFFF) & !0xFFFF);
        if budget > held {
            self.set_budget(held);
            if held < lowered && PAUSE_SAID.fetch_or(SAID_HELD, Relaxed) & SAID_HELD == 0 {
                tracing::info!(
                    card_room_mb = mb(room),
                    "streamed memory: the title holds the game for the streaming around a point with {} MB of its \
                     pool in use: its budget stands at {} MB in this pause, under the {} MB asked for, so that the \
                     pool does not grow past the card's room",
                    mb(used),
                    mb(held),
                    mb(lowered)
                );
            }
        }
        Pause::Held { ceiling, room }
    }
}

/// The title's streaming pause as a settle found it ([`Locked::settle`]):
/// what a loan is decided by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pause {
    /// No budget lowered, or no streaming pause held: nothing is lent.
    Off,
    /// The pause held, with no figures of the card: nothing is lent or held.
    Blind,
    /// The pause held, with the pool's `ceiling` ([`Locked::pause_ceiling`])
    /// that the budget was held to, and the card's `room` at its look.
    Held { ceiling: u64, room: u64 },
}

/// The budget a hand-out of `asked` bytes raises the pool's to while the
/// title holds its streaming pause, with `used` in use: enough for it and
/// [`LOAN_STEP`] more, never under `budget`, and never over `ceiling`, not
/// even where `budget` stands over it (review on #2203: it comes down to the
/// ceiling); `None` where the hand-out would not fit under `ceiling` (it is
/// refused). Multiples of 64 KiB, as the title counts its use: the ceiling
/// is taken down to one first, so a loan is never rounded under what it
/// lends for.
fn loan(consumed: u64, requested: u64, allowance: u64, ceiling: u64) -> Option<u64> {
    let ceiling = ceiling & !0xFFFF;
    let need = consumed.checked_add(requested)?;
    (need <= ceiling).then(|| {
        (need.saturating_add(LOAN_STEP) & !0xFFFF)
            .max(allowance)
            .min(ceiling)
    })
}

/// The most the pool may hold in a streaming pause, at a look at the card:
/// what it holds (`used`, the title's count of all its pages, of the CPU's
/// chunks and of the GPU's) and as much more as the card has `room` for
/// under its target, at most the title's `own` budget; never under `used`,
/// so no page held is taken from the pool. The room is the card's free
/// memory past everything on it, the GPU-backed part of the pool included,
/// so it is added to the use. Never to the budget: the part of the budget
/// over the use holds nothing, on the card or anywhere. A hand-out's kind
/// is not known when the budget is raised for the next ones, so all growth
/// is counted against the room, though the CPU's chunks take none of it.
/// With no figures from the system (`room` `None`) nothing past `used`.
fn loan_ceiling(consumed: u64, owned: u64, space_left: Option<u64>) -> u64 {
    let Some(space_left) = space_left else {
        return consumed;
    };
    (owned.min(consumed.saturating_add(space_left)) & !0xFFFF).max(consumed)
}

/// The budget once the streaming pause is over, with `used` in use: down
/// to the use (in 64 KiB) or to the `lowered` one, whichever is more, and
/// never up.
fn repaid(allowance: u64, lowered: u64, consumed: u64) -> u64 {
    allowance.min(lowered.max(consumed.saturating_add(0xFFFF) & !0xFFFF))
}

/// What a block was handed out for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A resource map's virtual chunk: the CPU's.
    Cpu,
    /// A physical chunk: the GPU's.
    Gpu,
}

#[derive(Clone, Copy, Debug)]
struct Block {
    order: u8,
    kind: Kind,
    /// Its first pages that are committed: its chunk's.
    committed: u32,
}

/// A small page: whether it holds GPU chunks, and which of its 16 slots are
/// handed out.
#[derive(Clone, Copy, Debug)]
struct Small {
    gpu: bool,
    used: u16,
}

/// The longest run of free slots in a small page's bitmap: its start and
/// length.
fn longest_free(consumed: u16) -> (u32, u32) {
    let (mut best, mut location, mut run) = ((0, 0), 0, 0);
    for slot in 0..16 {
        if consumed >> slot & 1 == 0 {
            if run == 0 {
                location = slot;
            }
            run += 1;
            if run > best.1 {
                best = (location, run);
            }
        } else {
            run = 0;
        }
    }
    best
}

/// The first run of `n` free slots in a small page's bitmap.
fn first_fit(consumed: u16, number: u32) -> Option<u32> {
    let bit_mask = ((1u32 << number) - 1) as u16;
    (0..=16 - number).find(|&slot| consumed & (bit_mask << slot) == 0)
}

/// The buddy allocator over the arena's pages: free blocks by order, each
/// at a page aligned to its size.
struct Buddy {
    free: Vec<BTreeSet<u32>>,
}

impl Buddy {
    fn new(pages: u32) -> Buddy {
        let mut free = vec![BTreeSet::new(); MAX_ORDER + 1];
        let mut location = 0u32;
        while location < pages {
            let order = (0..=MAX_ORDER as u32)
                .rev()
                .find(|&index| {
                    location % (1 << index) == 0
                        && location as u64 + (1u64 << index) <= pages as u64
                })
                .unwrap_or(0);
            free[order as usize].insert(location);
            location += 1 << order;
        }
        Buddy { free }
    }

    /// A block of 2^`order` pages: the lowest free one that fits.
    fn take(&mut self, order: usize) -> Option<u32> {
        let (mut k, location) = (order..=MAX_ORDER)
            .filter_map(|index| Some((index, *self.free[index].first()?)))
            .min_by_key(|&(_, location)| location)?;
        self.free[k].remove(&location);
        while k > order {
            k -= 1;
            self.free[k].insert(location + (1 << k));
        }
        Some(location)
    }

    fn give(&mut self, mut location: u32, mut order: usize) {
        while order < MAX_ORDER {
            let buddy = location ^ (1 << order);
            if !self.free[order].remove(&buddy) {
                break;
            }
            location = location.min(buddy);
            order += 1;
        }
        self.free[order].insert(location);
    }
}

/// The order of the block for `bytes`: the power of two of pages that holds
/// them.
fn order_for(raw_bytes: u64) -> usize {
    let pages = raw_bytes.div_ceil(PAGE as u64).max(1);
    pages.next_power_of_two().trailing_zeros() as usize
}

fn round64k(raw_bytes: u64) -> u64 {
    raw_bytes.wrapping_add(0xFFFF) & !0xFFFF
}

struct State {
    base: usize,
    pages: u32,
    buddy: Buddy,
    /// Live blocks by first page.
    blocks: BTreeMap<u32, Block>,
    /// Small pages by page, and per class (CPU 0, GPU 1) and longest free
    /// run (1 to 16) the pages that have it.
    small: BTreeMap<u32, Small>,
    runs: [[BTreeSet<u32>; 17]; 2],
    /// Blocks given back while a storage read still wrote them (first
    /// page, order and committed pages): free again once it does not
    /// ([`State::settle`]).
    resting: Vec<(u32, usize, u32)>,
    /// What is handed out, by the allocator's own count: blocks of chunks
    /// (their chunks' bytes rounded to 64 KiB), small pages (64 KiB each).
    counted: u64,
}

/// Settles resting blocks in place, keeping the vector's allocation for later waits.
fn settle_resting(
    resting: &mut Vec<(u32, usize, u32)>,
    mut stored: impl FnMut(u32, usize) -> bool,
    mut release: impl FnMut(u32, usize, u32),
) {
    let mut i = 0;
    while i < resting.len() {
        let (page, order, committed) = resting[i];
        if stored(page, order) {
            i += 1;
        } else {
            // Resting ranges are independent; their order does not affect release.
            resting.swap_remove(i);
            release(page, order, committed);
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|error| error.into_inner())
}

impl State {
    fn new(base: usize, pages: u32) -> State {
        State {
            base,
            pages,
            buddy: Buddy::new(pages),
            blocks: BTreeMap::new(),
            small: BTreeMap::new(),
            runs: array::from_fn(|_| array::from_fn(|_| BTreeSet::new())),
            resting: Vec::new(),
            counted: 0,
        }
    }

    fn address(&self, page: u32) -> usize {
        self.base + page as usize * PAGE
    }

    /// The arena page of `address`, if it lies in the arena.
    fn page_of(&self, address: usize) -> Option<u32> {
        let off = address.checked_sub(self.base)?;
        let page = (off / PAGE) as u32;
        (page < self.pages).then_some(page)
    }

    /// Whether a storage read still writes the block of 2^`order` pages at
    /// `page`. Asks the scheduler's destination index with the allocator's
    /// lock held: counted, with its time.
    fn written(&self, page: u32, order: usize) -> bool {
        Self::written_at(self.base, page, order)
    }

    fn written_at(base: usize, page: u32, order: usize) -> bool {
        let Some(f) = IN_FLIGHT.get() else {
            return false;
        };
        let started = std::time::Instant::now();
        let stored = f(base + page as usize * PAGE, PAGE << order);
        add(IN_FLIGHT_ASKS, 1);
        add(IN_FLIGHT_NS, started.elapsed().as_nanos() as u64);
        stored
    }

    /// A block nothing holds any more, its first `committed` pages
    /// committed, goes back to the free ones and its pages to the system,
    /// unless a storage read still writes it: then it rests as it is.
    fn give(&mut self, page: u32, order: usize, committed: u32) {
        if self.written(page, order) {
            self.resting.push((page, order, committed));
            add(RESTED, 1);
        } else {
            self.decommit(page, committed);
            self.buddy.give(page, order);
        }
    }

    /// The resting blocks whose reads are done go back to the free ones.
    fn settle(&mut self) {
        let base = self.base;
        let (resting, buddy) = (&mut self.resting, &mut self.buddy);
        settle_resting(
            resting,
            |page, order| Self::written_at(base, page, order),
            |page, order, committed| {
                Self::decommit_at(base, page, committed);
                buddy.give(page, order);
            },
        );
    }

    /// Commits `pages` pages from `page`, which a hand-out takes from the
    /// free ones (none of them committed); false if the host refused.
    fn commit(&self, page: u32, pages: u32) -> bool {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
        let _zone = velo_tracy::zone_fine!("streamed: arena pages committed");
        let started = std::time::Instant::now();
        let (at, len) = (self.address(page), pages as usize * PAGE);
        // SAFETY: inside the arena's reservation, which is ours.
        let finished = unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, PAGE_READWRITE) };
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if finished.is_null() {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to commit pages of the arena; the hand-out is refused"
            );
            return false;
        }
        add(COMMITS, 1);
        COMMITTED.fetch_add(len as u64, Relaxed);
        true
    }

    /// The `pages` committed pages from `page`, of a block that goes back
    /// to the free ones, go back to the system. Refused (said): they stay
    /// committed and counted, a later hand-out's commit finds them so, and
    /// the count of committed bytes runs high by them from then on.
    fn decommit(&self, page: u32, pages: u32) {
        Self::decommit_at(self.base, page, pages);
    }

    fn decommit_at(base: usize, page: u32, pages: u32) {
        use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
        let _zone = velo_tracy::zone_fine!("streamed: arena pages decommitted");
        let started = std::time::Instant::now();
        let (at, len) = (base + page as usize * PAGE, pages as usize * PAGE);
        // SAFETY: pages of the arena's reservation that nothing is handed
        // out in and no storage read writes (`give`, `settle`).
        let finished = unsafe { VirtualFree(at as *mut _, len, MEM_DECOMMIT) } != 0;
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if !finished {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to decommit pages of the arena; they stay committed"
            );
            return;
        }
        add(DECOMMITS, 1);
        COMMITTED.fetch_sub(len as u64, Relaxed);
    }

    /// A block that holds `bytes`, handed out as `kind`: it counts `bytes`
    /// (a multiple of 64 KiB).
    fn block(&mut self, raw_bytes: u64, category: Kind) -> Option<usize> {
        let order = order_for(raw_bytes);
        self.settle();
        let Some(page) = self.buddy.take(order) else {
            refuse(REFUSED_ROOM, round64k(raw_bytes));
            return None;
        };
        let committed = (round64k(raw_bytes) / PAGE as u64) as u32;
        if !self.commit(page, committed) {
            self.buddy.give(page, order);
            refuse(REFUSED_ROOM, round64k(raw_bytes));
            return None;
        }
        self.blocks.insert(
            page,
            Block {
                order: order as u8,
                kind: category,
                committed,
            },
        );
        self.counted += round64k(raw_bytes);
        Some(self.address(page))
    }

    /// Gives back the block at `address` that was handed out as `kind` for
    /// `bytes`: its bytes counted, or None (said) if no such block is live.
    fn unblock(
        &mut self,
        address: usize,
        raw_bytes: u64,
        category: Kind,
        contents: &str,
    ) -> Option<Block> {
        let page = self
            .page_of(address)
            .filter(|&item| self.address(item) == address);
        let Some((page, b)) =
            page.and_then(|this_page| Some((this_page, *self.blocks.get(&this_page)?)))
        else {
            breach(format_args!(
                "{contents}: {address:#x}+{raw_bytes:#x} is no block handed out; nothing is given back"
            ));
            return None;
        };
        if b.kind != category || (PAGE << b.order) < round64k(raw_bytes) as usize {
            breach(format_args!(
                "{contents}: {address:#x}+{raw_bytes:#x} does not match the block handed out there ({:?}, {:#x} bytes); \
                 nothing is given back",
                b.kind,
                PAGE << b.order
            ));
            return None;
        }
        self.blocks.remove(&page);
        self.give(page, b.order as usize, b.committed);
        self.counted = self.counted.saturating_sub(round64k(raw_bytes));
        // The buffers whose memory lies in it have their pieces released, and the
        // ray-tracing structures named in it end.
        pieces::released(address, PAGE << b.order);
        rt::released(address, PAGE << b.order);
        Some(b)
    }

    fn index(&mut self, page: u32, small: Small, enabled: bool) {
        let run = if small.used == u16::MAX {
            0
        } else {
            longest_free(small.used).1
        } as usize;
        if run == 0 {
            return;
        }
        let set = &mut self.runs[usize::from(small.gpu)][run];
        if enabled {
            set.insert(page);
        } else {
            set.remove(&page);
        }
    }

    fn set_small(&mut self, page: u32, this_small: Small) {
        if let Some(previous) = self.small.insert(page, this_small) {
            self.index(page, previous, false);
        }
        self.index(page, this_small, true);
    }

    /// `n` slots (1 to 16) in a small page of the class, from an existing
    /// page if one has them; a new page adds 64 KiB to the title's count,
    /// unless it stands at the budget.
    fn slots(&mut self, locked: &Locked, number: u32, gpu: bool) -> Option<usize> {
        if number <= 15 {
            let located = (number as usize..=16)
                .filter_map(|run| self.runs[usize::from(gpu)][run].first().copied())
                .min();
            if let Some(page) = located {
                let mut s = self.small[&page];
                let slot = first_fit(s.used, number)
                    .expect("a page indexed by its longest free run has it");
                s.used |= (((1u32 << number) - 1) as u16) << slot;
                self.set_small(page, s);
                return Some(self.address(page) + slot as usize * SLOT);
            }
        }
        let requested = u64::from(number) * SLOT as u64;
        // At or past it: a budget stepping back from a loan stands at the
        // use, never under it ([`repaid`]), but no small page may take the
        // use past it.
        if locked.used() >= locked.budget() && !locked.lend(PAGE as u64) {
            refuse(REFUSED_BUDGET, requested);
            return None;
        }
        self.settle();
        let Some(page) = self.buddy.take(0) else {
            refuse(REFUSED_ROOM, requested);
            return None;
        };
        if !self.commit(page, 1) {
            self.buddy.give(page, 0);
            refuse(REFUSED_ROOM, requested);
            return None;
        }
        locked.set_used(locked.used() + PAGE as u64);
        self.counted += PAGE as u64;
        self.set_small(
            page,
            Small {
                gpu,
                used: ((1u32 << number) - 1) as u16,
            },
        );
        add(SMALL_PAGES, 1);
        Some(self.address(page))
    }

    /// Gives back `n` slots from `address` (the title's
    /// `xmem_pager_free_small`): a page handed out as a one-page block
    /// becomes a small page first, all of its slots handed out; a small page
    /// emptied goes back, and takes 64 KiB from the title's count.
    fn unslot(
        &mut self,
        locked: &Locked,
        address: usize,
        number: u32,
        contents: &str,
    ) -> FreedSlots {
        let Some(page) = self.page_of(address) else {
            breach(format_args!(
                "{contents}: {address:#x} is outside the arena; nothing is given back"
            ));
            return FreedSlots::default();
        };
        let slot = ((address - self.address(page)) / SLOT) as u32;
        if number == 0 || slot + number > 16 || address % SLOT != 0 {
            breach(format_args!(
                "{contents}: {number} slots from {address:#x} do not lie in one small page; nothing is given back"
            ));
            return FreedSlots::default();
        }
        if !self.small.contains_key(&page) {
            match self.blocks.get(&page) {
                Some(block) if block.order == 0 => {
                    let gpu = block.kind == Kind::Gpu;
                    self.blocks.remove(&page);
                    // Its 64 KiB stay counted, as the small page's.
                    self.set_small(
                        page,
                        Small {
                            gpu,
                            used: u16::MAX,
                        },
                    );
                    add(MADE_SMALL, 1);
                }
                _ => {
                    breach(format_args!(
                        "{contents}: {number} slots from {address:#x}, a page that is no small page; nothing is given back"
                    ));
                    return FreedSlots::default();
                }
            }
        }
        let mut s = self.small[&page];
        let bit_mask = (((1u32 << number) - 1) as u16) << slot;
        if s.used & bit_mask != bit_mask {
            breach(format_args!(
                "{contents}: {number} slots from {address:#x}, of which some were not handed out (page {:#06x}); nothing is \
                 given back",
                s.used
            ));
            return FreedSlots::default();
        }
        s.used &= !bit_mask;
        // The buffers whose memory lies in the slots have their pieces
        // released, and the ray-tracing structures named in them end.
        pieces::released(address, (number as usize) << 12);
        rt::released(address, (number as usize) << 12);
        if s.used != 0 {
            self.set_small(page, s);
            return FreedSlots::single(s.gpu, longest_free(s.used).1);
        }
        self.index(page, self.small[&page], false);
        self.small.remove(&page);
        self.give(page, 0, 1);
        locked.release_used(PAGE as u64);
        self.counted = self.counted.saturating_sub(PAGE as u64);
        add(SMALL_EMPTIED, 1);
        // The title's pager unmaps it for both processors.
        let location = self.address(page);
        texevents::unmapped(location, PAGE);
        FreedSlots::default()
    }
}

/// A chunk of a resource map, 24 bytes from +16: `{source, destination,
/// size}`; the virtual chunks first.
///
/// # Safety
/// `map` is a live resource map with at least `i + 1` chunks.
unsafe fn chunk(mapping: *mut u8, number: usize) -> *mut u64 {
    // SAFETY: by the contract.
    unsafe { mapping.add(16 + 24 * number).cast::<u64>() }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WaitEnd {
    Freed,
    Timeout,
}

/// Maximum contiguous slot run that can fit inside an already-charged small
/// page. A 16-slot request (`61441` bytes) always needs a fresh 64 KiB page
/// and therefore waits on [`BUDGET_FREE`] rather than slot releases.
const MAX_REUSABLE_SLOTS: usize = 15;

/// Largest contiguous free slot run left in a small page touched by
/// [`free_map`] or a refused [`alloc_map`] rollback, split by CPU/GPU class.
#[derive(Clone, Copy, Default)]
struct FreedSlots {
    cpu_run: u32,
    gpu_run: u32,
}

impl FreedSlots {
    fn single(gpu: bool, run: u32) -> Self {
        if gpu {
            Self {
                cpu_run: 0,
                gpu_run: run,
            }
        } else {
            Self {
                cpu_run: run,
                gpu_run: 0,
            }
        }
    }

    fn merge(&mut self, another: Self) {
        self.cpu_run = self.cpu_run.max(another.cpu_run);
        self.gpu_run = self.gpu_run.max(another.gpu_run);
    }
}

/// Generation and condvar family woken by [`free_map`]
/// after releasing the title's pager lock. Separate signals for budget
/// headroom and CPU/GPU slot availability keep unrelated
/// slot churn from waking budget-refused or other-class retries.
struct FreeSignal<const N: usize> {
    generations: [AtomicU64; N],
    waiters: [AtomicUsize; N],
    wait: Mutex<()>,
    changed: Condvar,
}

impl<const N: usize> FreeSignal<N> {
    const fn new() -> Self {
        Self {
            generations: [const { AtomicU64::new(0) }; N],
            waiters: [const { AtomicUsize::new(0) }; N],
            wait: Mutex::new(()),
            changed: Condvar::new(),
        }
    }

    fn epoch(&self, index: usize) -> u64 {
        self.generations[index].load(Ordering::Acquire)
    }

    fn notify_up_to(&self, total: usize) {
        let limit = total.min(N);
        if limit == 0 {
            return;
        }
        for item in &self.generations[..limit] {
            item.fetch_add(1, Ordering::SeqCst);
        }
        if self.waiters[..limit]
            .iter()
            .any(|waiter| waiter.load(Ordering::SeqCst) != 0)
        {
            // Synchronize with the window between checking the epoch and
            // entering the condvar wait.
            let _guard = self.wait.lock().unwrap_or_else(|error| error.into_inner());
            self.changed.notify_all();
        }
    }

    fn wait_timeout_with_hook(
        &self,
        index: usize,
        epoch: u64,
        backoff: Duration,
        on_enter_wait: impl FnOnce(),
    ) -> WaitEnd {
        let lock_guard = self.wait.lock().unwrap_or_else(|error| error.into_inner());
        let waiter = WaiterGuard::enter(&self.waiters[index]);
        if self.generations[index].load(Ordering::SeqCst) == epoch {
            on_enter_wait();
            let (lock_guard, timed_out) = self
                .changed
                .wait_timeout_while(lock_guard, backoff, |_| {
                    self.generations[index].load(Ordering::Acquire) == epoch
                })
                .unwrap_or_else(|error| error.into_inner());
            drop(waiter);
            drop(lock_guard);
            if timed_out.timed_out() {
                WaitEnd::Timeout
            } else {
                debug_assert_ne!(self.generations[index].load(Ordering::Acquire), epoch);
                WaitEnd::Freed
            }
        } else {
            drop(waiter);
            drop(lock_guard);
            WaitEnd::Freed
        }
    }
}

static BUDGET_FREE: FreeSignal<1> = FreeSignal::new();
static CPU_SLOT_FREE: FreeSignal<MAX_REUSABLE_SLOTS> = FreeSignal::new();
static GPU_SLOT_FREE: FreeSignal<MAX_REUSABLE_SLOTS> = FreeSignal::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RefusalKind {
    Budget,
    CpuSlots(u32),
    GpuSlots(u32),
}

impl RefusalKind {
    fn for_failed_chunk(size: u64, gpu: bool) -> Self {
        if size >= BIG {
            return Self::Budget;
        }
        let slots = slots_for(size);
        if slots > MAX_REUSABLE_SLOTS as u32 {
            return Self::Budget;
        }
        if gpu {
            Self::GpuSlots(slots)
        } else {
            Self::CpuSlots(slots)
        }
    }

    fn slot_index(number: u32) -> usize {
        (number as usize)
            .saturating_sub(1)
            .min(MAX_REUSABLE_SLOTS - 1)
    }

    fn epoch(self) -> u64 {
        match self {
            Self::Budget => BUDGET_FREE.epoch(0),
            Self::CpuSlots(cpu_slots) => CPU_SLOT_FREE.epoch(Self::slot_index(cpu_slots)),
            Self::GpuSlots(gpu_slots) => GPU_SLOT_FREE.epoch(Self::slot_index(gpu_slots)),
        }
    }

    fn wait_timeout_with_hook(
        self,
        epoch: u64,
        backoff: Duration,
        on_enter_wait: impl FnOnce(),
    ) -> WaitEnd {
        match self {
            Self::Budget => BUDGET_FREE.wait_timeout_with_hook(0, epoch, backoff, on_enter_wait),
            Self::CpuSlots(cpu_slots) => CPU_SLOT_FREE.wait_timeout_with_hook(
                Self::slot_index(cpu_slots),
                epoch,
                backoff,
                on_enter_wait,
            ),
            Self::GpuSlots(gpu_slots) => GPU_SLOT_FREE.wait_timeout_with_hook(
                Self::slot_index(gpu_slots),
                epoch,
                backoff,
                on_enter_wait,
            ),
        }
    }
}

/// Consecutive refusals on one thread before parking. Short bursts
/// (e.g. probing candidate LOD/mip sizes) return
/// immediately with zero wait.
const REFUSAL_SPIN_THRESHOLD: u32 = 16;
/// Upper bound on a single refusal park if no matching [`free_map`] arrives sooner.
const REFUSAL_BACKOFF: Duration = Duration::from_millis(1);
const REFUSAL_YIELD_THRESHOLD: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefusalStep {
    Spin,
    Yield,
    Wait,
}

fn refusal_step(streak: u32, park: bool) -> RefusalStep {
    match streak {
        ..=REFUSAL_SPIN_THRESHOLD => RefusalStep::Spin,
        ..=REFUSAL_YIELD_THRESHOLD if !park => RefusalStep::Yield,
        _ => RefusalStep::Wait,
    }
}

fn notify_freed(freed_budget: bool, freed_slots: FreedSlots) {
    if freed_budget {
        BUDGET_FREE.notify_up_to(1);
        CPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS);
        GPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS);
    } else {
        CPU_SLOT_FREE.notify_up_to(freed_slots.cpu_run as usize);
        GPU_SLOT_FREE.notify_up_to(freed_slots.gpu_run as usize);
    }
}

struct WaiterGuard<'a>(&'a AtomicUsize);

impl<'a> WaiterGuard<'a> {
    fn enter(waiters: &'a AtomicUsize) -> Self {
        waiters.fetch_add(1, Ordering::SeqCst);
        Self(waiters)
    }
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

thread_local! {
    static REFUSAL_SPIN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn reset_refusal_spin() {
    REFUSAL_SPIN.set(0);
}

fn note_refusal_streak() -> u32 {
    REFUSAL_SPIN.with(|spin| {
        let streak = spin.get().saturating_add(1);
        spin.set(streak);
        streak
    })
}

fn parse_refusal_park(contents: Option<&str>) -> bool {
    contents.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

/// `VELO_REFUSAL_PARK=1`: parks past the refusal streak burst on the Condvar
/// wait instead of yielding the core. Read once.
fn refusal_park() -> bool {
    static PARK: OnceLock<bool> = OnceLock::new();
    *PARK.get_or_init(|| parse_refusal_park(env::var("VELO_REFUSAL_PARK").ok().as_deref()))
}

/// Called after releasing the title lock and arena state. The epoch is
/// captured with the refusal so a concurrent free before the wait is seen.
#[cfg(test)]
fn backoff_refusal(
    category: RefusalKind,
    epoch: u64,
    timeout: Duration,
    on_wait: impl FnOnce(),
) -> Option<WaitEnd> {
    (note_refusal_streak() > REFUSAL_SPIN_THRESHOLD)
        .then(|| category.wait_timeout_with_hook(epoch, timeout, on_wait))
}

fn backoff_refusal_in_game(category: RefusalKind, epoch: u64) {
    refuse_with(
        refusal_step(note_refusal_streak(), refusal_park()),
        category,
        epoch,
        REFUSAL_BACKOFF,
    );
}

fn refuse_with(step: RefusalStep, category: RefusalKind, epoch: u64, timeout: Duration) {
    match step {
        RefusalStep::Spin => {}
        RefusalStep::Yield => thread::yield_now(),
        RefusalStep::Wait => {
            let _ = category.wait_timeout_with_hook(epoch, timeout, || {});
        }
    }
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`: every chunk of
/// the map gets its memory (the destination of each written in the map,
/// the map's base the first chunk's), or none does. True if they did.
///
/// In the title's streaming pause the map is decided as a whole as it
/// starts ([`Locked::lend`]): a look that lowers the card's room while its
/// chunks are handed out holds the budget as it ends, so the map stands past
/// that room by at most its own size (the module's "The loan").
///
/// # Safety
/// `map` is the title's resource map (`virtual_count` at +0,
/// `physical_count` at +1, the base at +8, the chunks from +16), alive and
/// the caller's for the call.
pub unsafe fn alloc_map(mapping: *mut u8) -> bool {
    // SAFETY: by the contract.
    unsafe { alloc_map_with_backoff(mapping, backoff_refusal_in_game) }
}

/// The wait belongs outside both arena locks, including on rollback.
unsafe fn alloc_map_with_backoff(mapping: *mut u8, backoff: impl FnOnce(RefusalKind, u64)) -> bool {
    let take_result = Locked::take();
    // SAFETY: by the contract.
    let refusal = unsafe { alloc_map_locked(&take_result, mapping) }
        .map(|category| (category, category.epoch()));
    // See the settlement on both success and refusal from #2203.
    take_result.settle();
    drop(take_result);
    if let Some((category, epoch)) = refusal {
        backoff(category, epoch);
        false
    } else {
        reset_refusal_spin();
        true
    }
}

/// Returns the wait class of a refused resource map.
unsafe fn alloc_map_locked(locked: &Locked, mapping: *mut u8) -> Option<RefusalKind> {
    // SAFETY: the map's header and chunks, by the contract.
    let (virtuals, physicals) = unsafe {
        (
            usize::from(mapping.read()),
            usize::from(mapping.add(1).read()),
        )
    };
    let count = virtuals + physicals;
    // SAFETY: as above.
    let size = |number: usize| unsafe { chunk(mapping, number).add(2).read_unaligned() };
    // The title's estimate before any hand-out: blocks by their 64 KiB, the
    // slots of the small chunks (4 KiB each, summed in 32 bits) by the 64
    // KiB pages they would fill together.
    let (mut slots, mut blocks) = (0u32, 0u64);
    for index in 0..count {
        let size_result = size(index);
        if size_result.wrapping_add(4095) < 0x10000 {
            slots = slots.wrapping_add((size_result.wrapping_add(4095) & 0xF000) as u32);
        } else {
            blocks = blocks.wrapping_add(round64k(size_result));
        }
    }
    let total = blocks.wrapping_add(u64::from(slots.wrapping_add(0xFFFF) & 0xFFFF_0000));
    locked.settle();
    // As the budget stands before any loan of this map's (for the map, or
    // for a new small page of it): a map refused after them takes them back.
    let earlier = locked.loans();
    if locked.used().wrapping_add(total) > locked.budget() && !locked.lend(total) {
        locked.starve();
        refuse(REFUSED_BUDGET, total);
        return Some(RefusalKind::Budget);
    }
    let mut state_result = state();
    let Some(current_state) = state_result.as_mut() else {
        locked.unlend(earlier);
        breach(format_args!(
            "a resource map's hand-out before the arena was opened; it is refused"
        ));
        return Some(RefusalKind::Budget);
    };
    let mut finished = 0;
    for index in 0..count {
        #[cfg(test)]
        tests::at_chunk(index);
        let size_result = size(index);
        let gpu = index >= virtuals;
        let location = if size_result < BIG {
            current_state.slots(locked, slots_for(size_result), gpu)
        } else {
            current_state.block(
                round64k(size_result),
                if gpu { Kind::Gpu } else { Kind::Cpu },
            )
        };
        let Some(location) = location else { break };
        // SAFETY: as above.
        unsafe {
            chunk(mapping, index)
                .add(1)
                .write_unaligned(location as u64)
        };
        finished += 1;
    }
    if finished < count {
        // What was handed out goes back, the last first; the title's count
        // keeps only what its small pages did.
        for index in (0..finished).rev() {
            let size_result = size(index);
            // SAFETY: as above.
            let location = unsafe { chunk(mapping, index).add(1).read_unaligned() } as usize;
            if size_result < BIG {
                let _ = current_state.unslot(
                    locked,
                    location,
                    slots_for(size_result),
                    "a refused map's hand-out back",
                );
            } else {
                let category = if index >= virtuals {
                    Kind::Gpu
                } else {
                    Kind::Cpu
                };
                let _ = current_state.unblock(
                    location,
                    round64k(size_result),
                    category,
                    "a refused map's hand-out back",
                );
            }
        }
        // Nothing of the map stays handed out (the title's count is back
        // where it was), and nothing it was lent stays lent, in the pause or
        // out of it (`settle` keeps a loan through the pause).
        locked.unlend(earlier);
        add(REFUSED_MAPS, 1);
        REFUSED_TOTAL.fetch_add(1, Relaxed);
        return Some(RefusalKind::for_failed_chunk(
            size(finished),
            finished >= virtuals,
        ));
    }
    for index in 0..count {
        let size_result = size(index);
        let gpu = index >= virtuals;
        if size_result >= BIG {
            locked.set_used(locked.used().wrapping_add(round64k(size_result)));
            add(if gpu { BLOCKS_GPU } else { BLOCKS_CPU }, 1);
        } else {
            add(if gpu { SLOTS_GPU } else { SLOTS_CPU }, 1);
        }
    }
    locked.peak();
    // SAFETY: as above; the title's map takes its first chunk's address as
    // its base (whatever +24 holds when the map is empty).
    unsafe {
        mapping
            .add(8)
            .cast::<u64>()
            .write_unaligned(mapping.add(24).cast::<u64>().read_unaligned())
    };
    None
}

/// The slots of a small chunk of `size` bytes; a chunk of no bytes takes
/// one, so that its address is its own.
fn slots_for(size: u64) -> u32 {
    (size.wrapping_add(4095) >> 12).clamp(1, 16) as u32
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`: the map's chunks
/// go back, but with a page count at +2 (`small_pages`) the last virtual
/// chunk keeps its first `small_pages` slots (as a small page), and the
/// title's loop then walks one chunk fewer from the first.
///
/// # Safety
/// As [`alloc_map`].
pub unsafe fn free_map(mapping: *mut u8) {
    let take_result = Locked::take();
    // SAFETY: the map's header, by the contract.
    let (mut virtuals, physicals, retained) = unsafe {
        (
            usize::from(mapping.read()),
            usize::from(mapping.add(1).read()),
            mapping.add(2).cast::<u16>().read_unaligned(),
        )
    };
    // SAFETY: the map's chunks.
    let field = |number: usize, this_number: usize| unsafe {
        chunk(mapping, number).add(this_number).read_unaligned()
    };
    let mut state_result = state();
    let Some(current_state) = state_result.as_mut() else {
        breach(format_args!(
            "a resource map's release before the arena was opened; nothing is given back"
        ));
        return;
    };
    let used_before = take_result.used();
    let mut freed_slots = FreedSlots::default();
    // The first physical chunk, as the header says.
    let first_physical = virtuals;
    if retained != 0 && virtuals != 0 {
        let i = virtuals - 1;
        let (location, size) = (field(i, 1) as usize, field(i, 2));
        freed_slots.merge(trim(current_state, &take_result, location, size, retained));
        virtuals -= 1;
    } else if retained != 0 {
        breach(format_args!(
            "a map with a page count and no virtual chunk; the count is not read"
        ));
    }
    if retained != 0 && physicals != 0 {
        breach(format_args!(
            "a map with a page count and {physicals} physical chunks: the title's release walks its chunks from the \
             first to one before the last, as here"
        ));
    }
    for index in 0..virtuals + physicals {
        let (location, size) = (field(index, 1) as usize, field(index, 2));
        let gpu = index >= first_physical;
        if size < BIG {
            freed_slots.merge(current_state.unslot(
                &take_result,
                location,
                slots_for(size),
                "a map's small chunk",
            ));
            add(
                if gpu {
                    FREED_SLOTS_GPU
                } else {
                    FREED_SLOTS_CPU
                },
                1,
            );
            continue;
        }
        let raw_bytes = round64k(size);
        if current_state
            .unblock(
                location,
                raw_bytes,
                if gpu { Kind::Gpu } else { Kind::Cpu },
                "a map's chunk",
            )
            .is_none()
        {
            continue;
        }
        take_result.release_used(raw_bytes);
        add(if gpu { FREED_GPU } else { FREED_CPU }, 1);
        if gpu {
            texevents::unmapped(location, raw_bytes as usize);
        }
    }
    let freed_budget = take_result.used() < used_before;
    take_result.settle();
    drop(state_result);
    let settled = take_result.1.replace(false);
    drop(take_result);
    notify_freed(freed_budget || settled, freed_slots);
}

/// The trim of the chunk at `at`, `size` bytes, to its first `kept` slots
/// (the title's release of a map with a page count): the 64 KiB pages past
/// the kept slots' go back (and leave the title's count), and the kept
/// slots' last page becomes a small page whose slots past them go back.
fn trim(
    current_state: &mut State,
    locked: &Locked,
    location: usize,
    size: u64,
    retained: u16,
) -> FreedSlots {
    add(TRIMS, 1);
    let keep = (u64::from(retained) << 12).wrapping_add(0xFFFF) & 0x1FFF_0000;
    let missing = (size.wrapping_add(4095) & !0xFFFF).wrapping_sub(keep);
    if size >= BIG {
        let Some(page) = current_state
            .page_of(location)
            .filter(|&item| current_state.address(item) == location)
        else {
            breach(format_args!(
                "a trim of {location:#x}+{size:#x}, which is no block; nothing is given back"
            ));
            return FreedSlots::default();
        };
        let Some(this_block) = current_state.blocks.get(&page).copied() else {
            breach(format_args!(
                "a trim of {location:#x}+{size:#x}, which is no block; nothing is given back"
            ));
            return FreedSlots::default();
        };
        if this_block.order != 0 || missing != 0 {
            // The title's trim writer trims chunks of at most 64 KiB, which
            // are one page.
            breach(format_args!(
                "a trim of {location:#x}+{size:#x} to {retained} slots, a block of {} pages: not a shape the title makes; the \
                 chunk is kept whole",
                1u32 << this_block.order
            ));
            return FreedSlots::default();
        }
        if retained & 0xF != 0 {
            return current_state.unslot(
                locked,
                location + (usize::from(retained) << 12),
                16 - u32::from(retained & 0xF),
                "a trim",
            );
        }
        return FreedSlots::default();
    }
    // A chunk of slots: the slots past the kept ones go back. Under 61441
    // bytes the title's own arithmetic would also give back a range of
    // pages that is not there (its 64 KiB rounding of the size is 0 and of
    // the kept slots is not).
    if missing != 0 {
        breach(format_args!(
            "a trim of the small chunk {location:#x}+{size:#x} to {retained} slots, which the title's release would mishandle; \
             its slots past those go back"
        ));
    }
    let slots_for_result = slots_for(size);
    if u32::from(retained) < slots_for_result {
        return current_state.unslot(
            locked,
            location + (usize::from(retained) << 12),
            slots_for_result - u32::from(retained),
            "a trim of a small chunk",
        );
    }
    FreedSlots::default()
}

/// Something the allocator was asked that does not match what it holds:
/// said loudly (the first [`SAID`] of them), counted for the report.
fn breach(what: Arguments) {
    const SAID: u64 = 64;
    let n = BREACHES.fetch_add(1, Relaxed);
    if n < SAID {
        tracing::error!(
            "streamed memory: {what} (an invariant of the allocator broken; {} so far)",
            n + 1
        );
    } else if n == SAID {
        tracing::error!(
            "streamed memory: further broken invariants are counted in the report only"
        );
    }
}

// Per-frame counts.
const BLOCKS_CPU: usize = 0;
const BLOCKS_GPU: usize = 1;
const SLOTS_CPU: usize = 2;
const SLOTS_GPU: usize = 3;
const FREED_CPU: usize = 5;
const FREED_GPU: usize = 6;
const FREED_SLOTS_CPU: usize = 7;
const FREED_SLOTS_GPU: usize = 8;
const SMALL_PAGES: usize = 10;
const SMALL_EMPTIED: usize = 11;
const MADE_SMALL: usize = 12;
const TRIMS: usize = 13;
const REFUSED_BUDGET: usize = 14;
const REFUSED_MAPS: usize = 15;
const REFUSED_ROOM: usize = 16;
const RESTED: usize = 21;
const COMMITS: usize = 22;
const DECOMMITS: usize = 23;
/// Nanoseconds in the system's commits and decommits.
const SYSTEM_NS: usize = 24;
/// Asks whether a storage read writes a block ([`State::written`]), and
/// the nanoseconds in them.
const IN_FLIGHT_ASKS: usize = 25;
const IN_FLIGHT_NS: usize = 26;
/// The bytes asked for by the hand-outs refused for the budget and for room
/// (a refused map's estimate; a refused chunk's blocks or slots).
const REFUSED_BUDGET_BYTES: usize = 27;
const REFUSED_ROOM_BYTES: usize = 28;
const COUNTS: usize = 29;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static BREACHES: AtomicU64 = AtomicU64::new(0);
/// Bytes of the arena committed now.
static COMMITTED: AtomicU64 = AtomicU64::new(0);

fn add(number: usize, this_number: u64) {
    FRAME[number].fetch_add(this_number, Relaxed);
}

/// A hand-out of `bytes` refused for the reason `i` ([`REFUSED_BUDGET`] or
/// [`REFUSED_ROOM`]): counted, and its bytes summed.
fn refuse(number: usize, raw_bytes: u64) {
    add(number, 1);
    REFUSED_TOTAL.fetch_add(1, Relaxed);
    add(
        if number == REFUSED_BUDGET {
            REFUSED_BUDGET_BYTES
        } else {
            REFUSED_ROOM_BYTES
        },
        raw_bytes,
    );
}

/// The shortest time between two INFO lines of refused hand-outs.
const REFUSALS_EVERY: Duration = Duration::from_secs(60);

/// Hand-outs refused for the title's budget and for room in the arena: how
/// many, and the bytes they asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Refused {
    budget: u64,
    budget_bytes: u64,
    room: u64,
    room_bytes: u64,
}

/// Hand-outs refused since the last INFO line about them, so a pool held at
/// its budget shows in the log of every build (the frame line below is DEBUG
/// only) without a line each frame (#375).
struct Refusals {
    /// When the last line was said; `None` before the first.
    said: Option<std::time::Instant>,
    sum: Refused,
}

impl Refusals {
    const fn new() -> Self {
        Self {
            said: None,
            sum: Refused {
                budget: 0,
                budget_bytes: 0,
                room: 0,
                room_bytes: 0,
            },
        }
    }

    /// Adds the refusals of one report. Returns the refusals to say now and
    /// the time since the last line (`None` for the first), at most once a
    /// [`REFUSALS_EVERY`]; the sums start again from zero once said.
    fn note(
        &mut self,
        current_time: std::time::Instant,
        rejected: Refused,
    ) -> Option<(Refused, Option<Duration>)> {
        let running_sum = &mut self.sum;
        // Saturating: a garbage estimate must not panic a debug build.
        running_sum.budget = running_sum.budget.saturating_add(rejected.budget);
        running_sum.budget_bytes = running_sum
            .budget_bytes
            .saturating_add(rejected.budget_bytes);
        running_sum.room = running_sum.room.saturating_add(rejected.room);
        running_sum.room_bytes = running_sum.room_bytes.saturating_add(rejected.room_bytes);
        if running_sum.budget == 0 && running_sum.room == 0 {
            return None;
        }
        let since = self
            .said
            .map(|this_said| current_time.saturating_duration_since(this_said));
        if since.is_some_and(|this_since| this_since < REFUSALS_EVERY) {
            return None;
        }
        self.said = Some(current_time);
        Some((mem::take(&mut self.sum), since))
    }

    /// Whether refusals are summed but not said yet.
    fn held(&self) -> bool {
        self.sum != Refused::default()
    }
}

/// Whether a report must take [`REFUSALS`]' lock: it has refusals (or their
/// bytes) to add, or some are held for a later line.
fn must_note(rejected: Refused, retained: bool) -> bool {
    retained || rejected != Refused::default()
}

/// The INFO line of the refusals `r` said `since` the last (`None`: since
/// the start), with the title's pool's use and budget in bytes and where
/// the budget came from ([`budget_from`]).
fn refusals_line(
    this_refused: Refused,
    since: Option<Duration>,
    consumed: u64,
    allowance: u64,
    contents: &str,
) -> String {
    let megabytes = |number: u64| number as f64 / (1 << 20) as f64;
    let since = since.map_or_else(
        || "since the start".to_owned(),
        |this_since| format!("in the last {} s", this_since.as_secs()),
    );
    let refusals = if this_refused.budget == 1 {
        "refusal"
    } else {
        "refusals"
    };
    format!(
        "streamed memory: {} {refusals} of {:.1} MB in all for the title's budget and {} of {:.1} MB \
         for room in the arena {since} (in use {:.1} MB of a {:.1} MB budget, {contents}); while \
         refused, the title may show lower-detail or missing streamed models and textures",
        this_refused.budget,
        megabytes(this_refused.budget_bytes),
        this_refused.room,
        megabytes(this_refused.room_bytes),
        megabytes(consumed),
        megabytes(allowance),
    )
}

/// Refusals for the title's budget in one line's period (at least
/// [`REFUSALS_EVERY`]) from which a budget asked for at launch is said to
/// keep the pool full; start-up blips are a few.
const STARVED_REFUSALS: u64 = 10_000;

/// Whether the refusals `r` of one line show the budget asked for at launch
/// ([`BUDGET_ASKED`]) keeping the pool full. Not from the use: a period of
/// millions had more than a MB free. A budget the user did not set never is.
fn starved_by_asked_budget(rejected: Refused, origin: u8) -> bool {
    origin == BUDGET_ASKED && rejected.budget >= STARVED_REFUSALS
}

/// The WARN line, said once, of the refusals `r` said `since` the last under
/// a `budget` (bytes) asked for at launch ([`starved_by_asked_budget`]).
fn starved_line(this_refused: Refused, since: Option<Duration>, allowance: u64) -> String {
    let since = since.map_or_else(
        || "since the start".to_owned(),
        |this_since| format!("in the last {} s", this_since.as_secs()),
    );
    format!(
        "streamed memory: the title's budget of {} MB was asked for at launch, and {} streamed loads were \
         refused for it {since}; the title asks for them again, so streamed models and textures stay \
         lower-detail or missing. If the card has the memory, raise the Streaming budget (stream_budget \
         in the settings menu, or --stream-budget) or leave it at default",
        allowance >> 20,
        this_refused.budget,
    )
}

/// Whether [`starved_line`] was said.
static STARVED_SAID: AtomicBool = AtomicBool::new(false);

static REFUSALS: Mutex<Refusals> = Mutex::new(Refusals::new());
/// [`Refusals::held`] as of the last report, so a report with nothing
/// refused and nothing held skips the lock.
static REFUSALS_HELD: AtomicBool = AtomicBool::new(false);

/// The title's streamed pool's use and budget, in bytes.
fn title_use() -> (u64, u64) {
    stream_usage(title())
}

fn stream_usage(title: &Title) -> (u64, u64) {
    // SAFETY: the title's counters, eight bytes each in its image; read
    // without its lock, for the log.
    unsafe {
        (
            (title.used as *const u64).read_volatile(),
            (title.budget as *const u64).read_volatile(),
        )
    }
}

static REFUSALS_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Hand-outs refused since the start, for any reason, counted as they are
/// refused and never reset: the streaming pressure takes differences
/// (`crate::cardmem` `pressure_tick`).
static REFUSED_TOTAL: AtomicU64 = AtomicU64::new(0);

pub(crate) fn pressure_sample() -> Option<u64> {
    if ARENA[1].load(Relaxed) == 0 {
        return None;
    }
    TITLE.get()?;
    Some(REFUSED_TOTAL.load(Relaxed))
}
static LOWER_CAPS_TOTAL: AtomicU64 = AtomicU64::new(0);
static LOWER_CAPS_HOOKED: AtomicBool = AtomicBool::new(false);

/// Called before the title runs, after installing its cap observation hook.
pub fn lower_caps_hooked() {
    LOWER_CAPS_HOOKED.store(true, Relaxed);
}

/// Count a call that requested a change to the title's caps.
pub fn note_lower_caps(shortfall: u64) {
    if shortfall != 0 {
        LOWER_CAPS_TOTAL.fetch_add(1, Relaxed);
    }
}

pub fn vram_telemetry_enabled() -> bool {
    hostmem::telemetry_enabled()
}

#[derive(Default)]
pub(crate) struct VramSnapshot {
    pub(crate) stream: Option<(u64, u64)>,
    pub(crate) refusals: u64,
    pub(crate) lower_caps: Option<u64>,
}

pub(crate) fn vram_snapshot() -> VramSnapshot {
    VramSnapshot {
        stream: TITLE.get().map(stream_usage),
        refusals: REFUSALS_TOTAL.load(Relaxed),
        lower_caps: LOWER_CAPS_HOOKED
            .load(Relaxed)
            .then(|| LOWER_CAPS_TOTAL.load(Relaxed)),
    }
}

/// The allocator's frame line, in every build, beside the line of changes
/// of title memory's mapping (`crate::host`).
pub(crate) fn line(frames: f64) {
    if ARENA[1].load(Relaxed) == 0 {
        return;
    }
    let from_fn_result: [u64; COUNTS] = array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let refusals = from_fn_result[REFUSED_BUDGET]
        + from_fn_result[REFUSED_MAPS]
        + from_fn_result[REFUSED_ROOM];
    if refusals != 0 {
        REFUSALS_TOTAL.fetch_add(refusals, Relaxed);
    }
    let c: [f64; COUNTS] = from_fn_result.map(|item| item as f64 / frames);
    let mb = |number: u64| number as f64 / (1 << 20) as f64;
    let refused = Refused {
        budget: from_fn_result[REFUSED_BUDGET],
        budget_bytes: from_fn_result[REFUSED_BUDGET_BYTES],
        room: from_fn_result[REFUSED_ROOM],
        room_bytes: from_fn_result[REFUSED_ROOM_BYTES],
    };
    let said = if must_note(refused, REFUSALS_HELD.load(Relaxed)) {
        let mut this_refusals = REFUSALS.lock().unwrap_or_else(|error| error.into_inner());
        let said = this_refusals.note(std::time::Instant::now(), refused);
        REFUSALS_HELD.store(this_refusals.held(), Relaxed);
        said
    } else {
        None
    };
    if let Some((r, since)) = said {
        let (used, budget) = title_use();
        let origin = BUDGET_FROM.load(Relaxed);
        let words = budget_from(origin);
        tracing::info!("{}", refusals_line(r, since, used, budget, words));
        if starved_by_asked_budget(r, origin) && !STARVED_SAID.swap(true, Relaxed) {
            tracing::warn!("{}", starved_line(r, since, budget));
        }
    }
    // The registry walk and allocator lock below are only for the debug
    // line. Do not stop a title present or streaming worker for a hidden line.
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    let (counted, resting) = state()
        .as_ref()
        .map_or((0, 0), |value| (value.counted, value.resting.len()));
    let (used, budget) = title_use();
    let (textures, texture_bytes, texture_pages) =
        texevents::placed_in(ARENA[0].load(Relaxed) as u64, ARENA[1].load(Relaxed) as u64);
    tracing::debug!(
        "streamed memory per frame (the layer's allocator): handed out {:.1} CPU blocks, {:.1} GPU blocks, {:.1} CPU \
         slot runs, {:.1} GPU slot runs ({:.1} new small pages); given back {:.1} CPU blocks, {:.1} GPU blocks, \
         {:.1} CPU slot runs, {:.1} GPU slot runs ({:.1} small pages emptied, {:.2} trims, {:.2} blocks made small \
         pages); refused {:.2} for the budget, {:.2} maps undone, {:.2} for room in the arena; blocks given back \
         under a read {:.2} (resting now {}); now in use {:.1} MB by its count, {:.1} MB by the title's \
         (g_mem_stream_pool_used, budget {:.1} MB), arena committed {:.1} MB ({:.1} commits and {:.1} decommits a \
         frame, {:.3} ms in them); {:.1} asks whether a storage read writes a block, {:.3} ms in them; \
         textures placed in it now {} of \
         {:.1} MB, {:.1} MB of that on pages that hold nothing else; loaded textures' pages given up to the system \
         since the start {:.1} MB; broken invariants since the start {}",
        c[BLOCKS_CPU],
        c[BLOCKS_GPU],
        c[SLOTS_CPU],
        c[SLOTS_GPU],
        c[SMALL_PAGES],
        c[FREED_CPU],
        c[FREED_GPU],
        c[FREED_SLOTS_CPU],
        c[FREED_SLOTS_GPU],
        c[SMALL_EMPTIED],
        c[TRIMS],
        c[MADE_SMALL],
        c[REFUSED_BUDGET],
        c[REFUSED_MAPS],
        c[REFUSED_ROOM],
        c[RESTED],
        resting,
        mb(counted),
        mb(used),
        mb(budget),
        mb(COMMITTED.load(Relaxed)),
        c[COMMITS],
        c[DECOMMITS],
        c[SYSTEM_NS] / 1e6,
        c[IN_FLIGHT_ASKS],
        c[IN_FLIGHT_NS] / 1e6,
        textures,
        mb(texture_bytes),
        mb(texture_pages),
        mb(crate::mips::given_up_bytes()),
        BREACHES.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cardmem;
    use std::sync::MutexGuard;
    use std::time::{Duration, Instant};

    #[test]
    fn unlocked_stream_budget_caps_the_mid_tier_and_respects_arena_size() {
        let owned = 6236 << 20;
        let space_left = 24usize << 30;
        let limit = crate::perf_flags::flag_on_default_on;
        for physical in [14 << 30, 16 << 30, (19_968 << 20) - 1] {
            assert_eq!(
                resolve_unlocked_stream_budget(0, owned, space_left, physical, limit(None)),
                Some(8 << 30)
            );
            assert_eq!(
                resolve_unlocked_stream_budget(10 << 30, owned, space_left, physical, true),
                Some(8 << 30)
            );
        }
        for value in ["0", "off", "false", "no"] {
            assert_eq!(
                resolve_unlocked_stream_budget(
                    10 << 30,
                    owned,
                    space_left,
                    16 << 30,
                    limit(Some(value))
                ),
                Some(10 << 30)
            );
        }
        for physical in [19_968 << 20, 24 << 30, 32 << 30] {
            let expected = (physical * 3 / 5).min(12 << 30) & !0xFFFF;
            assert_eq!(
                resolve_unlocked_stream_budget(0, owned, space_left, physical, true),
                Some(expected)
            );
        }
        assert_eq!(
            resolve_unlocked_stream_budget(0, owned, 10 << 30, 16 << 30, true),
            Some(7680 << 20)
        );
        assert_eq!(
            resolve_unlocked_stream_budget(0, owned, 8 << 30, 16 << 30, true),
            None
        );
        assert_eq!(
            resolve_unlocked_stream_budget(0, owned, space_left, (14 << 30) - 1, true),
            None
        );
    }

    #[test]
    fn category_growth_is_proportional_and_keeps_sentinel_entries() {
        let series_x_pool = SERIES_X_POOL;
        let updated = 12 << 30;
        let page = PAGE as u64;
        assert_eq!(
            scale_category(series_x_pool / 4, series_x_pool, updated),
            (u128::from(series_x_pool / 4) * u128::from(updated) / u128::from(series_x_pool))
                as u64
                & !(page - 1)
        );
        assert_eq!(scale_category(3 * page, series_x_pool, updated), 5 * page);
        for record in [
            0,
            3 * page + 1,
            series_x_pool + page,
            u32::MAX as u64,
            u64::MAX,
        ] {
            assert_eq!(scale_category(record, series_x_pool, updated), record);
        }
        assert_eq!(
            scale_category(3 * page + 1, series_x_pool, series_x_pool / 2),
            page
        );
        assert_eq!(
            scale_category(3 * page, series_x_pool, series_x_pool),
            3 * page
        );
        assert_eq!(scale_category(3 * page, 0, updated), 3 * page);
    }

    #[test]
    fn category_shrink_still_floors_to_pages_for_every_entry() {
        let series_x_pool = SERIES_X_POOL;
        for value in [
            0,
            1,
            3 * PAGE as u64 + 7,
            series_x_pool / 3,
            series_x_pool,
            series_x_pool + 5,
            u64::MAX,
        ] {
            let scaled = scale_category(value, series_x_pool, series_x_pool / 2);
            assert_eq!(
                scaled,
                ((u128::from(value) * u128::from(series_x_pool / 2) / u128::from(series_x_pool))
                    as u64)
                    & !0xFFFF
            );
        }
    }

    #[test]
    fn free_memory_only_ever_reduces_the_automatic_unlock() {
        const GIB: u64 = 1 << 30;
        let series_x_pool = SERIES_X_POOL;
        let target = 12 * GIB;
        assert_eq!(
            limit_growth_to_free_memory(0, series_x_pool, target, 64 * GIB, 80 * GIB),
            target
        );
        assert_eq!(
            limit_growth_to_free_memory(0, series_x_pool, target, u64::MAX, u64::MAX),
            target
        );
        for odd in [target + 1, target - 1, target + (1 << 20), 8 * GIB + 12345] {
            assert_eq!(
                limit_growth_to_free_memory(0, series_x_pool, odd, 64 * GIB, 80 * GIB),
                odd
            );
            assert_eq!(
                limit_growth_to_free_memory(0, series_x_pool, odd, u64::MAX, u64::MAX),
                odd
            );
        }
        assert_eq!(
            limit_growth_to_free_memory(0, series_x_pool, target, 20 * GIB, 80 * GIB),
            (series_x_pool + 4 * GIB) & !(GROWTH_STEP - 1)
        );
        assert_eq!(
            limit_growth_to_free_memory(0, series_x_pool, target, 64 * GIB, 22 * GIB),
            (series_x_pool + 4 * GIB) & !(GROWTH_STEP - 1)
        );
        for (ram, commit) in [
            (0, 0),
            (12 * GIB, 80 * GIB),
            (64 * GIB, 14 * GIB),
            (11 * GIB, 13 * GIB),
        ] {
            assert_eq!(
                limit_growth_to_free_memory(0, series_x_pool, target, ram, commit),
                series_x_pool
            );
        }
        let mut latest = 0;
        for ram in (0..=40).map(|index| index * GIB) {
            let actual = limit_growth_to_free_memory(0, series_x_pool, target, ram, 80 * GIB);
            assert!(
                actual >= series_x_pool && actual <= target && actual >= latest,
                "{ram}"
            );
            assert_eq!(actual % GROWTH_STEP == 0 || actual == series_x_pool, true);
            latest = actual;
        }
    }

    #[test]
    fn free_memory_never_overrides_an_explicit_ask_or_another_title_layout() {
        const GIB: u64 = 1 << 30;
        assert_eq!(
            limit_growth_to_free_memory(10 * GIB, SERIES_X_POOL, 10 * GIB, 0, 0),
            10 * GIB
        );
        assert_eq!(
            limit_growth_to_free_memory(0, 4 * GIB, 12 * GIB, 0, 0),
            12 * GIB
        );
        assert_eq!(
            limit_growth_to_free_memory(0, SERIES_X_POOL + 1, 12 * GIB, 0, 0),
            12 * GIB
        );
    }

    #[test]
    fn stream_pool_12g_requires_at_least_24_gib_host_ram() {
        assert!(!stream_pool_12g_ram_allowed(16 << 30));
        assert!(!stream_pool_12g_ram_allowed((24 << 30) - 1));
        assert!(stream_pool_12g_ram_allowed(24 << 30));
        assert!(stream_pool_12g_ram_allowed(32 << 30));
        // Unknown / query failure (0) does not artificially block unlock.
        assert!(stream_pool_12g_ram_allowed(0));
    }

    #[test]
    fn eight_gb_with_fg_at_1440p_caps_auto_stream_budget_to_3200_mib() {
        const MIB: u64 = 1 << 20;
        let normal = auto_stream_budget_for(0, 7200 * MIB, 8192 * MIB, false);
        let fg_1440p = auto_stream_budget_for(0, 7200 * MIB, 8192 * MIB, true);
        assert_eq!(normal, EIGHT_GB_AUTO_CEIL);
        assert_eq!(fg_1440p, EIGHT_GB_FG_HIGHRES_AUTO_CEIL);
        // 10 GiB card is unaffected (still returns 0 -> title budget stands).
        assert_eq!(auto_stream_budget_for(0, 9 << 30, 10 << 30, true), 0);
        // Explicit user budget always wins.
        assert_eq!(
            auto_stream_budget_for(3500 * MIB, 7200 * MIB, 8192 * MIB, true),
            3500 * MIB
        );
        // Resolution gate helper.
        assert!(is_highres_for_fg(Some([2560, 1440])));
        assert!(is_highres_for_fg(Some([3840, 2160])));
        assert!(!is_highres_for_fg(Some([1920, 1080])));
        assert!(!is_highres_for_fg(None));
    }

    #[test]
    fn xess_fg_2x_at_a_configured_1440p_caps_an_eight_gb_card_before_the_first_present() {
        const MIB: u64 = 1 << 20;
        let xess_fg_2 = fg_requested(0, false, true, false);
        assert!(
            xess_fg_2,
            "VELO_XESS_FG=2 is known at open, before Intel's swap chain presents"
        );
        assert!(!fg_requested(0, false, false, false));
        let size = fg_output_size(None, Some([2560, 1440]), None, || Some([1920, 1080]));
        assert_eq!(
            size,
            Some([2560, 1440]),
            "the configured size wins over the display before a present"
        );
        let fg_highres = xess_fg_2 && is_highres_for_fg(size);
        assert_eq!(
            auto_stream_budget_for(0, 7200 * MIB, 8192 * MIB, fg_highres),
            EIGHT_GB_FG_HIGHRES_AUTO_CEIL
        );
        let display_only = fg_output_size(None, None, None, || Some([2560, 1440]));
        assert!(is_highres_for_fg(display_only));
        let configured_1080p =
            fg_output_size(None, Some([1920, 1080]), None, || Some([2560, 1440]));
        assert!(
            !is_highres_for_fg(configured_1080p),
            "a configured 1080p is not lifted by a 1440p display"
        );
        let displayed = fg_output_size(Some([3840, 2160]), Some([1920, 1080]), None, || None);
        assert_eq!(
            displayed,
            Some([3840, 2160]),
            "once shown, the real client size wins"
        );
    }

    #[test]
    fn framewarp_at_1440p_caps_an_eight_gb_card_to_3200_mib() {
        const MIB: u64 = 1 << 20;
        assert!(!fg_or_framewarp_requested(0, false, false, false, false));
        let warp_only = fg_or_framewarp_requested(0, false, false, false, true);
        assert!(warp_only);
        let size = fg_output_size(None, Some([2560, 1440]), None, || None);
        let highres = warp_only && is_highres_for_fg(size);
        assert_eq!(
            auto_stream_budget_for(0, 7200 * MIB, 8192 * MIB, highres),
            EIGHT_GB_FG_HIGHRES_AUTO_CEIL
        );
    }

    #[test]
    fn auto_stream_budget_preserves_explicit_budgets_and_other_card_tiers() {
        const MIB: u64 = 1 << 20;
        // An asked-for budget always stands, whatever the card.
        assert_eq!(auto_stream_budget(2000 * MIB, 8 << 30, 8 << 30), 2000 * MIB);
        assert_eq!(
            auto_stream_budget(2000 * MIB, 16 << 30, 16 << 30),
            2000 * MIB
        );
        assert_eq!(auto_stream_budget(0, 8 << 30, (7 << 30) - 1), AUTO_FLOOR);
        assert_eq!(auto_stream_budget(0, 5 << 30, 6 << 30), 2560 * MIB);
        assert_eq!(auto_stream_budget(0, 4 << 30, 4 << 30), 2 << 30);
        assert_eq!(auto_stream_budget(0, (4 << 30) + 1, 6 << 30), 2 << 30);
        // A larger adapter whose process budget currently sits below the
        // gate (pressure, or a low --card-budget) is not a small card.
        assert_eq!(auto_stream_budget(0, 8 << 30, 16 << 30), 0);
        assert_eq!(auto_stream_budget(0, 4 << 30, 16 << 30), 0);
        // At and above the physical gate, and with either figure unknown,
        // nothing is asked for.
        for gib in [10, 12, 16, 24, 32] {
            assert_eq!(auto_stream_budget(0, gib << 30, gib << 30), 0, "{gib} GiB");
        }
        assert_eq!(auto_stream_budget(0, 0, 0), 0);
        assert_eq!(auto_stream_budget(0, 0, 6 << 30), 0);
        assert_eq!(auto_stream_budget(0, 0, 8 << 30), 0);
        assert_eq!(auto_stream_budget(0, 8 << 30, 0), 0);
    }

    #[test]
    fn auto_stream_budget_scales_the_eight_gib_tier_with_process_headroom() {
        const MIB: u64 = 1 << 20;
        const PAGE_BYTES: u64 = 64 << 10;
        let normal = auto_stream_budget(0, 6860 * MIB, 8017 * MIB);
        assert_eq!(normal, 4000 * MIB);
        assert!((3977 * MIB..6236 * MIB).contains(&normal));

        for (physical, process, expected) in [
            (7168, 7168, 4000 * MIB),
            (8192, 6400, 3840 * MIB),
            (8192, 5500, 3300 * MIB),
            (8192, 4096, 39321 * PAGE_BYTES),
            (8192, 8192, 4000 * MIB),
            (9216, 9216, 4000 * MIB),
            (10239, 10239, 4000 * MIB),
        ] {
            assert_eq!(
                auto_stream_budget(0, process * MIB, physical * MIB),
                expected,
                "{physical} MiB physical, {process} MiB process budget"
            );
        }
    }

    #[test]
    fn eight_gib_budget_cap_limits_an_above_cap_target() {
        assert_eq!(cap_eight_gb_budget(4000 << 20, 3 << 30), 2 << 30);
        assert_eq!(cap_eight_gb_budget(4000 << 20, (3 << 30) + 1), 2 << 30);
    }

    #[test]
    fn small_categories_keep_their_budgets_when_the_pool_shrinks() {
        for category in [0, 1, 1 << 20, 8 << 20, 16 << 20] {
            assert_eq!(scaled_category_budget(category, 2 << 30, 4 << 30), category);
        }
        assert_eq!(scaled_category_budget(17 << 20, 2 << 30, 4 << 30), 16 << 20);
        assert_eq!(scaled_category_budget(32 << 20, 2 << 30, 4 << 30), 16 << 20);
        assert_eq!(scaled_category_budget(34 << 20, 2 << 30, 4 << 30), 17 << 20);
    }

    #[test]
    fn a_refused_map_parks_after_sixteen_spins_outside_both_locks_and_wakes_on_free() {
        use std::sync::mpsc;
        let _serial = title_of_statics(2 * MIB, 2 * MIB);
        let (parked, parking) = mpsc::channel();
        let (awake, woke) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut mapping = map_of(&[PAGE as u64]);
            for index in 0..=REFUSAL_SPIN_THRESHOLD {
                let mut result = None;
                // SAFETY: the map's header and only chunk are fully populated.
                let succeeded = unsafe {
                    alloc_map_with_backoff(mapping.as_mut_ptr(), |category, epoch| {
                        result = backoff_refusal(category, epoch, Duration::from_secs(5), || {
                            assert!(
                                !TITLE_HELD.get(),
                                "the title lock was released before waiting"
                            );
                            assert!(
                                STATE.try_lock().is_ok(),
                                "the arena lock was released before waiting"
                            );
                            parked.send(()).unwrap();
                        });
                    })
                };
                assert!(!succeeded);
                let desired = if index == REFUSAL_SPIN_THRESHOLD {
                    Some(WaitEnd::Freed)
                } else {
                    None
                };
                assert_eq!(result, desired);
            }
            awake.send(()).unwrap();
        });
        parking
            .recv_timeout(Duration::from_secs(2))
            .expect("worker entered backoff");
        notify_freed(true, FreedSlots::default());
        woke.recv_timeout(Duration::from_secs(2))
            .expect("free woke the parked allocation thread");
        thread.join().unwrap();
    }

    #[test]
    fn release_used_clamps_to_zero_without_underflow_and_default_backoff_yields() {
        assert!(!parse_refusal_park(None));
        assert!(!parse_refusal_park(Some("0")));
        assert!(!parse_refusal_park(Some("off")));
        assert!(parse_refusal_park(Some("1")));
        assert!(parse_refusal_park(Some("true")));
        assert!(parse_refusal_park(Some("YES")));

        let _serial = title_of_statics(2 * MIB, 0);
        {
            let take_result = Locked::take();
            take_result.set_used(PAGE as u64);
            take_result.release_used(PAGE as u64);
            assert_eq!(take_result.used(), 0);
            // Excess release must saturate to 0 instead of wrapping near u64::MAX.
            take_result.release_used(2 * PAGE as u64);
            assert_eq!(take_result.used(), 0);
        }

        reset_refusal_spin();
        for index in 1..=REFUSAL_SPIN_THRESHOLD + 2 {
            assert_eq!(note_refusal_streak(), index);
        }
        reset_refusal_spin();
    }

    #[test]
    fn sustained_refusal_spins_then_yields_then_waits_a_bounded_millisecond() {
        assert_eq!(refusal_step(1, false), RefusalStep::Spin);
        assert_eq!(refusal_step(16, false), RefusalStep::Spin);
        assert_eq!(refusal_step(17, false), RefusalStep::Yield);
        assert_eq!(refusal_step(64, false), RefusalStep::Yield);
        for streak in [65, 100_000, u32::MAX] {
            assert_eq!(refusal_step(streak, false), RefusalStep::Wait);
        }
        assert_eq!(refusal_step(16, true), RefusalStep::Spin);
        assert_eq!(refusal_step(17, true), RefusalStep::Wait);
        assert_eq!(REFUSAL_BACKOFF, Duration::from_millis(1));

        let _serial = title_of_statics(2 * MIB, 0);
        let category = RefusalKind::Budget;
        let started = Instant::now();
        for _ in 0..64 {
            refuse_with(
                refusal_step(17, false),
                category,
                category.epoch(),
                Duration::from_secs(5),
            );
        }
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "yields never park"
        );

        let (entered, waiting) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let started = Instant::now();
            let epoch = category.epoch();
            let finish = category.wait_timeout_with_hook(epoch, Duration::from_secs(5), || {
                entered.send(()).unwrap()
            });
            (finish, started.elapsed())
        });
        waiting
            .recv_timeout(Duration::from_secs(2))
            .expect("sustained refusal entered the wait");
        notify_freed(true, FreedSlots::default());
        let (finish, waited) = waiter.join().unwrap();
        assert_eq!(finish, WaitEnd::Freed);
        assert!(
            waited < Duration::from_secs(1),
            "a free wakes the sustained wait"
        );

        let started = Instant::now();
        refuse_with(
            RefusalStep::Wait,
            category,
            category.epoch(),
            REFUSAL_BACKOFF,
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "the sustained wait is bounded"
        );
    }

    fn refused(allowance: u64, budget_bytes: u64, space_left: u64, room_bytes: u64) -> Refused {
        Refused {
            budget: allowance,
            budget_bytes,
            room: space_left,
            room_bytes,
        }
    }

    #[test]
    fn settling_resting_entries_reuses_capacity_while_reads_remain_in_flight() {
        let mut resting = Vec::with_capacity(8);
        resting.extend([(1u32, 0usize, 1u32), (2, 0, 1), (3, 0, 1), (4, 0, 1)]);
        let capacity = resting.capacity();
        let mut released = [0u32; 2];
        let mut released_count = 0;

        settle_resting(
            &mut resting,
            |page, _| page % 2 == 0,
            |page, _, _| {
                released[released_count] = page;
                released_count += 1;
            },
        );

        released.sort_unstable();
        assert_eq!(released, [1, 3]);
        assert_eq!(resting.len(), 2);
        assert!(resting.iter().all(|(page, _, _)| page % 2 == 0));
        assert_eq!(resting.capacity(), capacity);

        for _ in 0..32 {
            settle_resting(
                &mut resting,
                |_, _| true,
                |_, _, _| panic!("in-flight entries must remain"),
            );
            assert_eq!(resting.capacity(), capacity);
        }
    }

    #[test]
    fn refusals_quiet_until_a_hand_out_is_refused() {
        let mut refusals = Refusals::new();
        let t0 = Instant::now();
        assert_eq!(refusals.note(t0, Refused::default()), None);
        assert_eq!(
            refusals.note(t0 + Duration::from_secs(600), Refused::default()),
            None
        );
    }

    #[test]
    fn first_refusal_said_at_once_then_at_most_once_a_period() {
        let mut refusals = Refusals::new();
        let t0 = Instant::now();
        assert_eq!(
            refusals.note(t0, refused(3, 3 << 20, 1, 64 << 10)),
            Some((refused(3, 3 << 20, 1, 64 << 10), None))
        );
        // Within the period: counted and summed, not said.
        assert_eq!(
            refusals.note(t0 + Duration::from_secs(1), refused(5, 5 << 20, 0, 0)),
            None
        );
        assert_eq!(
            refusals.note(
                t0 + REFUSALS_EVERY - Duration::from_millis(1),
                refused(2, 8 << 10, 4, 4 << 20)
            ),
            None
        );
        // At the period: the sums since the last line, per reason, and the time since it.
        assert_eq!(
            refusals.note(t0 + REFUSALS_EVERY, Refused::default()),
            Some((
                refused(7, (5 << 20) + (8 << 10), 4, 4 << 20),
                Some(REFUSALS_EVERY)
            ))
        );
        // Counts and bytes start again from zero.
        assert_eq!(
            refusals.note(t0 + 3 * REFUSALS_EVERY, Refused::default()),
            None
        );
        assert_eq!(
            refusals.note(t0 + 3 * REFUSALS_EVERY, refused(0, 0, 2, 128 << 10)),
            Some((refused(0, 0, 2, 128 << 10), Some(2 * REFUSALS_EVERY)))
        );
    }

    #[test]
    fn refusals_line_says_the_bytes_refused_per_reason() {
        let text_line = refusals_line(
            refused(12, 48 << 20, 3, 1_258_291),
            Some(REFUSALS_EVERY),
            1998 << 20,
            2000 << 20,
            budget_from(BUDGET_AUTO),
        );
        assert_eq!(
            text_line,
            "streamed memory: 12 refusals of 48.0 MB in all for the title's budget and 3 of 1.2 MB \
             for room in the arena in the last 60 s (in use 1998.0 MB of a 2000.0 MB budget, \
             automatic for this card's memory); while refused, the title may show lower-detail or \
             missing streamed models and textures"
        );
        let first = refusals_line(
            refused(1, 64 << 10, 0, 0),
            None,
            0,
            0,
            budget_from(BUDGET_TITLES),
        );
        assert!(first.contains(
            "1 refusal of 0.1 MB in all for the title's budget and 0 of 0.0 MB for room in the \
             arena since the start (in use 0.0 MB of a 0.0 MB budget, the title's own)"
        ));
        assert_eq!(budget_from(BUDGET_ASKED), "asked for at launch");
    }

    #[test]
    fn only_an_asked_budget_refusing_thousands_a_period_warns() {
        // The reporter's period (#4320): 28,034,417 refusals under 2600 MB
        // asked for at launch.
        let storm = refused(28_034_417, 4_842_576_000_000, 0, 0);
        assert!(starved_by_asked_budget(storm, BUDGET_ASKED));
        // The user set nothing: the title's own budget, or the automatic one.
        assert!(!starved_by_asked_budget(storm, BUDGET_AUTO));
        assert!(!starved_by_asked_budget(storm, BUDGET_TITLES));
        // A start-up blip, and the boundary.
        for (n, warns) in [(4, false), (9_999, false), (10_000, true)] {
            let refused_result = refused(n, n << 16, 0, 0);
            assert_eq!(
                starved_by_asked_budget(refused_result, BUDGET_ASKED),
                warns,
                "{n}"
            );
        }
        // Refusals for room in the arena are not the budget's.
        let space_left = refused(0, 0, 1_000_000, 0);
        assert!(!starved_by_asked_budget(space_left, BUDGET_ASKED));

        let text_line = starved_line(storm, Some(Duration::from_secs(60)), 2600 << 20);
        assert!(text_line.contains("2600 MB"), "{text_line}");
        assert!(text_line.contains("28034417 streamed loads"), "{text_line}");
        assert!(text_line.contains("in the last 60 s"), "{text_line}");
        assert!(text_line.contains("stream_budget"), "{text_line}");
        assert!(text_line.contains("--stream-budget"), "{text_line}");
    }

    #[test]
    fn the_lock_is_taken_only_with_refusals_new_or_held() {
        assert!(!must_note(Refused::default(), false));
        assert!(must_note(Refused::default(), true));
        assert!(must_note(refused(0, 0, 1, 0), false));
        // Bytes swapped in the report after their count still go in.
        assert!(must_note(refused(0, 64 << 10, 0, 0), false));
        let mut refusals = Refusals::new();
        let t0 = Instant::now();
        assert!(!refusals.held());
        assert!(refusals.note(t0, refused(1, 1, 0, 0)).is_some());
        assert!(!refusals.held());
        assert_eq!(refusals.note(t0, refused(0, 0, 1, 1)), None);
        assert!(refusals.held());
        assert!(
            refusals
                .note(t0 + REFUSALS_EVERY, Refused::default())
                .is_some()
        );
        assert!(!refusals.held());
    }

    #[test]
    fn refusal_sums_saturate() {
        let mut refusals = Refusals::new();
        let t0 = Instant::now();
        assert!(refusals.note(t0, refused(1, 1, 0, 0)).is_some());
        assert_eq!(refusals.note(t0, refused(1, u64::MAX, 0, 0)), None);
        assert_eq!(
            refusals.note(t0 + REFUSALS_EVERY, Refused::default()),
            Some((refused(1, u64::MAX, 0, 0), Some(REFUSALS_EVERY)))
        );
    }

    const MIB: u64 = 1 << 20;

    #[test]
    fn a_loan_fits_the_hand_out_and_a_step_up_to_the_ceiling() {
        // The pool full at a budget of 2000 MB (#1523): a hand-out of 4 MB
        // raises it by what it needs and the step.
        assert_eq!(
            loan(2000 * MIB, 4 * MIB, 2000 * MIB, 3977 * MIB),
            Some(2068 * MIB)
        );
        // Near the ceiling: up to it and no further.
        assert_eq!(
            loan(3950 * MIB, 4 * MIB, 3950 * MIB, 3977 * MIB),
            Some(3977 * MIB)
        );
        // Past it: refused, as with no loan.
        assert_eq!(loan(3975 * MIB, 4 * MIB, 3975 * MIB, 3977 * MIB), None);
        // Never under the budget.
        assert_eq!(
            loan(2000 * MIB, 4 * MIB, 3000 * MIB, 3977 * MIB),
            Some(3000 * MIB)
        );
        // A garbage estimate that overflows is refused.
        assert_eq!(loan(u64::MAX, 1, 0, u64::MAX), None);
        // Review on 487fafd (#2203): a budget over the ceiling (a new look
        // lowered it), with a hand-out that fits under the ceiling: the
        // ceiling, never the budget over it.
        assert_eq!(
            loan(2000 * MIB, 64 * MIB, 2164 * MIB, 2100 * MIB),
            Some(2100 * MIB)
        );
        // And past the ceiling, refused.
        assert_eq!(loan(2000 * MIB, 200 * MIB, 2164 * MIB, 2100 * MIB), None);
        // A use and a ceiling off the title's 64 KiB: the ceiling is taken
        // down to 64 KiB first, so a hand-out between the two is refused,
        // never lent a budget rounded under it.
        let k64 = 64 << 10;
        assert_eq!(
            loan(
                2000 * MIB + k64 / 2,
                k64,
                2000 * MIB,
                2000 * MIB + 7 * k64 / 4
            ),
            None
        );
        assert_eq!(
            loan(2000 * MIB, k64, 2000 * MIB, 2000 * MIB + k64 + 1),
            Some(2000 * MIB + k64)
        );
    }

    #[test]
    fn the_ceiling_is_the_use_and_the_cards_room_never_the_budget() {
        // #2216: a budget of 2000 MB with 1500 MB in use and 500 MB of room
        // on the card may hold 2000 MB, not the budget and the room (2500).
        assert_eq!(
            loan_ceiling(1500 * MIB, 3977 * MIB, Some(500 * MIB)),
            2000 * MIB
        );
        // The review's second case: with 100 MB of room, 1600 MB, not 2100.
        assert_eq!(
            loan_ceiling(1500 * MIB, 3977 * MIB, Some(100 * MIB)),
            1600 * MIB
        );
        assert_eq!(
            loan_ceiling(2000 * MIB, 3977 * MIB, Some(700 * MIB)),
            2700 * MIB
        );
        // At most the title's own budget.
        assert_eq!(
            loan_ceiling(3000 * MIB, 3977 * MIB, Some(2000 * MIB)),
            3977 * MIB
        );
        // No room: what is held, all of it (the CPU's chunks with the GPU's).
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, Some(0)), 1500 * MIB);
        // A use past the title's budget is kept, never cut under.
        assert_eq!(loan_ceiling(4000 * MIB, 3977 * MIB, Some(0)), 4000 * MIB);
        // No figures from the system: nothing past what is held.
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, None), 1500 * MIB);
    }

    #[test]
    fn a_budget_lent_steps_back_with_the_use_and_never_under_it() {
        assert_eq!(repaid(3000 * MIB, 2000 * MIB, 2500 * MIB), 2500 * MIB);
        // The use in 64 KiB, as the title counts it.
        assert_eq!(
            repaid(3000 * MIB, 2000 * MIB, 2500 * MIB + 1),
            2500 * MIB + 0x10000
        );
        assert_eq!(repaid(3000 * MIB, 2000 * MIB, 1800 * MIB), 2000 * MIB);
        // Never up.
        assert_eq!(repaid(2500 * MIB, 2000 * MIB, 2600 * MIB), 2500 * MIB);
        assert_eq!(repaid(2000 * MIB, 2000 * MIB, 2600 * MIB), 2000 * MIB);
    }

    // A title of statics for the tests that take its lock: its counters,
    // budgets and pause byte, and lock functions that do nothing. Those
    // tests run one at a time ([`title_of_statics`]) and set what they read.
    static T_USED: AtomicU64 = AtomicU64::new(0);
    static T_BUDGET: AtomicU64 = AtomicU64::new(0);
    static T_STARVED: AtomicU8 = AtomicU8::new(0);
    static T_PEAK: AtomicU64 = AtomicU64::new(0);
    static T_CATEGORIES: [AtomicU64; CATEGORIES] = [const { AtomicU64::new(0) }; CATEGORIES];
    static T_PAUSE: AtomicU8 = AtomicU8::new(0);
    static SERIAL: Mutex<()> = Mutex::new(());

    thread_local! {
        /// What a test does as the next loan starts ([`Locked::lend`]), once:
        /// a look at the card or a change of the pause that comes between a
        /// hand-out's settle and its loan.
        static AT_LEND: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    /// As a loan starts: what a test set for it ([`AT_LEND`]).
    pub(super) fn at_lend() {
        if let Some(f) = AT_LEND.with(|a| a.borrow_mut().take()) {
            f();
        }
    }

    /// `f` runs as the next loan starts, and only then.
    fn at_next_lend(callback: impl FnOnce() + 'static) {
        AT_LEND.with(|a| *a.borrow_mut() = Some(Box::new(callback)));
    }

    /// Takes back what no loan ran ([`at_next_lend`]); whether there was any.
    fn unarm_lend() -> bool {
        AT_LEND.with(|a| a.borrow_mut().take()).is_some()
    }

    thread_local! {
        /// What a test does as a map's chunk of this index is handed out,
        /// once: a look at the card in the middle of a map.
        static AT_CHUNK: std::cell::RefCell<Option<(usize, Box<dyn FnOnce()>)>> =
            const { std::cell::RefCell::new(None) };
    }

    /// As a map's chunk `i` is handed out: what a test set for it
    /// ([`AT_CHUNK`]).
    pub(super) fn at_chunk(number: usize) {
        let with_result = AT_CHUNK.with(|a| {
            let mut a = a.borrow_mut();
            if a.as_ref().is_some_and(|(n, _)| *n == number) {
                a.take().map(|(_, f)| f)
            } else {
                None
            }
        });
        if let Some(this_with_result) = with_result {
            this_with_result();
        }
    }

    /// `f` runs as chunk `i` of the next map that has one is handed out, and
    /// only then.
    fn at_next_chunk(number: usize, callback: impl FnOnce() + 'static) {
        AT_CHUNK.with(|a| *a.borrow_mut() = Some((number, Box::new(callback))));
    }

    /// Takes back what no chunk ran ([`at_next_chunk`]); whether there was
    /// any.
    fn unarm_chunk() -> bool {
        AT_CHUNK.with(|a| a.borrow_mut().take()).is_some()
    }

    thread_local! {
        static TITLE_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Installs the title of statics (once), holds the tests that use it
    /// one at a time, and sets its pool at `used` of a budget lowered to
    /// `lowered` from 3977 MB, out of any pause, with nothing lent, and a
    /// look at the card that gives 4 GiB of room.
    fn title_of_statics(consumed: u64, lowered: u64) -> MutexGuard<'static, ()> {
        let serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
        extern "system" fn lock(_: usize) {
            TITLE_HELD.set(true);
        }
        extern "system" fn unlock(_: usize) {
            TITLE_HELD.set(false);
        }
        let _ = TITLE.set(Title {
            lock: 0,
            lock_fn: lock as *const () as usize,
            unlock_fn: unlock as *const () as usize,
            used: T_USED.as_ptr() as usize,
            budget: T_BUDGET.as_ptr() as usize,
            starved: T_STARVED.as_ptr() as usize,
            peak: T_PEAK.as_ptr() as usize,
            categories: T_CATEGORIES.as_ptr() as usize,
            pause: T_PAUSE.as_ptr() as usize,
        });
        T_USED.store(consumed, Relaxed);
        T_BUDGET.store(lowered, Relaxed);
        T_STARVED.store(0, Relaxed);
        T_PAUSE.store(0, Relaxed);
        OWN.store(3977 * MIB, Relaxed);
        LOWERED.store(lowered, Relaxed);
        CEILING.store(0, Relaxed);
        LOANS.store(0, Relaxed);
        PAUSE_SAID.store(0, Relaxed);
        PAUSE_ACTIVE.store(false, Relaxed);
        unarm_lend();
        unarm_chunk();
        cardmem::set_room(Some(4096 * MIB));
        serial
    }

    #[test]
    fn ending_a_pause_and_repaying_its_loan_signal_after_unlock() {
        let lowered = 2000 * MIB;
        let _serial = title_of_statics(lowered, lowered);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        let t = Locked::take();
        assert!(matches!(t.settle(), Pause::Held { .. }));
        assert!(t.lend(4 * MIB));
        T_USED.store(lowered + 4 * MIB, Relaxed);
        T_PAUSE.store(0, Relaxed);
        let earlier = BUDGET_FREE.epoch(0);
        assert_eq!(t.settle(), Pause::Off);
        assert_eq!(t.budget(), lowered + 4 * MIB);
        assert_eq!(BUDGET_FREE.epoch(0), earlier);
        drop(t);
        assert_eq!(BUDGET_FREE.epoch(0), earlier + 1);

        T_USED.store(lowered, Relaxed);
        let take_result = Locked::take();
        assert_eq!(take_result.settle(), Pause::Off);
        assert_eq!(take_result.budget(), lowered);
        assert_eq!(BUDGET_FREE.epoch(0), earlier + 1);
        drop(take_result);
        assert_eq!(BUDGET_FREE.epoch(0), earlier + 2);

        assert_eq!(Locked::take().settle(), Pause::Off);
        assert_eq!(
            BUDGET_FREE.epoch(0),
            earlier + 2,
            "unchanged settlement stays quiet"
        );
    }

    #[test]
    fn only_the_streaming_pause_lends_and_the_loan_is_repaid_after_it() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        let take_result = Locked::take();

        // While the game runs, the lowered budget refuses as before.
        assert!(!take_result.lend(4 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
        // Another kind of pause alone lends nothing.
        T_PAUSE.store(1, Relaxed);
        assert!(!take_result.lend(4 * MIB));
        // The streaming pause (alone or with the other) lends.
        T_PAUSE.store(STREAMING_PAUSE | 1, Relaxed);
        assert!(take_result.lend(4 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2068 * MIB);
        assert_eq!(CEILING.load(Relaxed), 3977 * MIB);
        T_USED.store(2004 * MIB, Relaxed);
        // In the pause nothing is repaid.
        take_result.settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2068 * MIB);
        // Over: back to the use, then to the lowered budget as it falls.
        T_PAUSE.store(0, Relaxed);
        take_result.settle();
        assert_eq!(CEILING.load(Relaxed), 0);
        assert_eq!(T_BUDGET.load(Relaxed), 2004 * MIB);
        T_USED.store(1900 * MIB, Relaxed);
        take_result.settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
        // With no budget lowered nothing is lent.
        LOWERED.store(0, Relaxed);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        T_USED.store(2000 * MIB, Relaxed);
        assert!(!take_result.lend(4 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
    }

    /// A resource map of `sizes`, all virtual chunks, as the title lays one
    /// out: the counts at +0 and +1, the chunks' `{source, destination,
    /// size}` from +16.
    fn map_of(sizes: &[u64]) -> Vec<u8> {
        map_of_kinds(sizes, &[])
    }

    /// A resource map of `virtuals` (the CPU's chunks) then `physicals`
    /// (the GPU's).
    fn map_of_kinds(virtuals: &[u64], physicals: &[u64]) -> Vec<u8> {
        let sizes: Vec<u64> = virtuals.iter().chain(physicals).copied().collect();
        let mut mapping = vec![0u8; 16 + 24 * sizes.len()];
        mapping[0] = virtuals.len() as u8;
        mapping[1] = physicals.len() as u8;
        for (index, size) in sizes.iter().enumerate() {
            mapping[16 + 24 * index + 16..16 + 24 * index + 24]
                .copy_from_slice(&size.to_le_bytes());
        }
        mapping
    }

    /// In the streaming pause, a map whose estimate is lent for, of which a
    /// small chunk makes a new small page (the title's count up 64 KiB) and
    /// a later chunk finds no room in the arena, is refused with nothing
    /// handed out, and nothing lent either: the budget, the count and the
    /// loans are where they were before the map. Then the arena has room
    /// again for that later chunk alone, which is lent for and stays lent.
    #[test]
    fn a_map_refused_after_its_loan_gives_the_loan_back() {
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        // An arena of two pages: the small page takes the first, and a block
        // of two pages then finds no room.
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_READWRITE) }
            as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 2));

        let mut mapping = map_of(&[4096, 2 * PAGE as u64]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(!unsafe { alloc_map(mapping.as_mut_ptr()) });
        assert_eq!(
            T_USED.load(Relaxed),
            2000 * MIB,
            "the small page went back with the map"
        );
        assert_eq!(
            T_BUDGET.load(Relaxed),
            2000 * MIB,
            "the map's loan went back with it"
        );
        assert_eq!(LOANS.load(Relaxed), 0);
        assert!(
            state()
                .as_ref()
                .is_some_and(|value| value.small.is_empty() && value.blocks.is_empty())
        );

        // The block alone fits the arena now: lent for, handed out, kept.
        let mut mapping = map_of(&[2 * PAGE as u64]);
        // SAFETY: as above.
        assert!(unsafe { alloc_map(mapping.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), 2000 * MIB + 2 * PAGE as u64);
        assert_eq!(T_BUDGET.load(Relaxed), 2064 * MIB + 2 * PAGE as u64);
        assert_eq!(LOANS.load(Relaxed), 1);
        // SAFETY: as above.
        unsafe { free_map(mapping.as_mut_ptr()) };
        assert_eq!(T_USED.load(Relaxed), 2000 * MIB);

        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// The review's case (#2216) end to end, with pages of the CPU in the
    /// use: a budget of three pages with two of them held by a CPU chunk,
    /// and a card with room for one more page. A GPU chunk of two pages
    /// fits the budget and the room (four pages) but not the use and the
    /// room (three): refused, with nothing lent and the CPU's pages kept.
    /// In a pause with room for two pages it is lent for.
    #[test]
    fn a_loan_grows_the_pool_by_the_cards_room_past_its_use_not_its_budget() {
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let page = PAGE as u64;
        let _serial = title_of_statics(0, 3 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE, PAGE_READWRITE) }
            as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 4));

        // Out of the pause, two pages of the CPU under the budget of three.
        let mut cpu = map_of_kinds(&[2 * page], &[]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(cpu.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), 2 * page);

        // In the pause, room for one page: two of the GPU's are refused.
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        cardmem::set_room(Some(page));
        let mut gpu = map_of_kinds(&[], &[2 * page]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(
            T_BUDGET.load(Relaxed),
            3 * page,
            "nothing was lent past the use and the room"
        );
        assert_eq!(T_USED.load(Relaxed), 2 * page, "the CPU's pages are kept");
        assert_eq!(LOANS.load(Relaxed), 0);

        // A ceiling never rises within a pause: the next pause, with room
        // for two pages, lends for it, up to the use and the room.
        T_PAUSE.store(0, Relaxed);
        Locked::take().settle();
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        cardmem::set_room(Some(2 * page));
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), 4 * page);
        assert_eq!(T_BUDGET.load(Relaxed), 4 * page);
        assert_eq!(LOANS.load(Relaxed), 1);

        // SAFETY: as above, each map handed out once.
        unsafe {
            free_map(gpu.as_mut_ptr());
            free_map(cpu.as_mut_ptr());
        }
        assert_eq!(T_USED.load(Relaxed), 0);
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// Over a long pause the card's room can fall as its other memory
    /// grows: a new look lowers the ceiling and a budget lent past it comes
    /// back to it, never under the use; a look with more room does not raise
    /// it again within the pause.
    #[test]
    fn the_pause_ceiling_follows_a_falling_card_room_and_never_rises() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        cardmem::set_room(Some(400 * MIB));
        let take_result = Locked::take();
        assert!(take_result.lend(100 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2400 * MIB);
        assert_eq!(T_BUDGET.load(Relaxed), 2164 * MIB);
        T_USED.store(2100 * MIB, Relaxed);

        // The card's other memory took the room: back to the use.
        cardmem::set_room(Some(0));
        take_result.settle();
        assert_eq!(CEILING.load(Relaxed), 2100 * MIB);
        assert_eq!(T_BUDGET.load(Relaxed), 2100 * MIB);
        // Room again: the ceiling stays where it fell in this pause.
        cardmem::set_room(Some(1000 * MIB));
        assert!(!take_result.lend(64 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2100 * MIB);
        assert_eq!(T_BUDGET.load(Relaxed), 2100 * MIB);

        // Over: back down with the use, to the lowered budget.
        T_PAUSE.store(0, Relaxed);
        T_USED.store(1900 * MIB, Relaxed);
        take_result.settle();
        assert_eq!(CEILING.load(Relaxed), 0);
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
    }

    /// With no figures of the card's memory, nothing is lent in the pause
    /// and nothing held: the lowered budget stands as before.
    #[test]
    fn with_no_figures_of_the_card_nothing_is_lent() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        cardmem::set_room(None);
        let take_result = Locked::take();
        assert!(!take_result.lend(4 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
        assert_eq!(LOANS.load(Relaxed), 0);
        // Nor is the budget held under the lowered one.
        T_USED.store(1500 * MIB, Relaxed);
        take_result.settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
    }

    /// The review's case on 62316b7 (#2203): a budget of three pages with
    /// one held by a CPU chunk, and room on the card for one more page. A
    /// GPU chunk of two pages fits the lowered budget (three pages), but in
    /// the pause the budget stands at the use and the room (two pages), and
    /// it is refused with nothing lent and the CPU's page kept. Once the
    /// pause is over the budget is the lowered one again, and in a pause with
    /// room for two pages the chunk goes in under the budget, with no loan.
    #[test]
    fn in_the_pause_a_hand_out_under_the_budget_is_held_to_the_cards_room() {
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let page = PAGE as u64;
        let _serial = title_of_statics(0, 3 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE, PAGE_READWRITE) }
            as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 4));

        let mut cpu = map_of_kinds(&[page], &[]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(cpu.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), page);

        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        cardmem::set_room(Some(page));
        let mut gpu = map_of_kinds(&[], &[2 * page]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(
            T_BUDGET.load(Relaxed),
            2 * page,
            "the budget the title sees is the use and the room"
        );
        assert_eq!(T_USED.load(Relaxed), page, "the CPU's page is kept");
        assert_eq!(LOANS.load(Relaxed), 0);

        T_PAUSE.store(0, Relaxed);
        Locked::take().settle();
        assert_eq!(
            T_BUDGET.load(Relaxed),
            3 * page,
            "back to the lowered budget"
        );
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        cardmem::set_room(Some(2 * page));
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), 3 * page);
        assert_eq!(T_BUDGET.load(Relaxed), 3 * page);
        assert_eq!(LOANS.load(Relaxed), 0, "under the budget: no loan");

        // SAFETY: as above, each map handed out once.
        unsafe {
            free_map(gpu.as_mut_ptr());
            free_map(cpu.as_mut_ptr());
        }
        assert_eq!(T_USED.load(Relaxed), 0);
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// The small pages' side of the same: in the pause with room for two
    /// more pages than the use (one, a CPU chunk's), a map of three chunks
    /// of 36 KiB passes its estimate (two pages, as if they shared them), but
    /// nine slots each do not share a page: the third needs a third new
    /// page, past the budget held at the use and the room. It is refused,
    /// nothing is lent, and the two pages already made go back with the map.
    #[test]
    fn in_the_pause_a_new_small_page_past_the_cards_room_is_refused_and_rolled_back() {
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let page = PAGE as u64;
        let _serial = title_of_statics(0, 10 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8 * PAGE, MEM_RESERVE, PAGE_READWRITE) }
            as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 8));

        let mut cpu = map_of_kinds(&[page], &[]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(cpu.as_mut_ptr()) });
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        cardmem::set_room(Some(2 * page));

        let mut small = map_of(&[36 << 10, 36 << 10, 36 << 10]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(small.as_mut_ptr()) });
        assert_eq!(
            T_BUDGET.load(Relaxed),
            3 * page,
            "held at the use and the room"
        );
        assert_eq!(
            T_USED.load(Relaxed),
            page,
            "the small pages went back with the map"
        );
        assert_eq!(LOANS.load(Relaxed), 0);
        assert!(state().as_ref().is_some_and(|value| value.small.is_empty()));

        // SAFETY: as above.
        unsafe { free_map(cpu.as_mut_ptr()) };
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// Review on 487fafd (#2203): a new look lowers the pause's ceiling
    /// under a budget a loan raised, and before any settle a hand-out that
    /// fits under the new ceiling asks for a loan. The budget is held to the
    /// ceiling first: the hand-out fits there with no loan, and the budget
    /// the title sees is the ceiling, not the budget lent before. A hand-out
    /// past a ceiling lowered again is refused, the budget held to it all
    /// the same.
    #[test]
    fn a_loan_is_decided_with_the_budget_held_to_a_ceiling_a_new_look_lowered() {
        let _serial = title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        cardmem::set_room(Some(400 * MIB));
        assert!(Locked::take().lend(100 * MIB));
        assert_eq!(T_BUDGET.load(Relaxed), 2164 * MIB);
        assert_eq!(LOANS.load(Relaxed), 1);

        // The card's room falls to 100 MB: a ceiling of 2100 MB, under the
        // budget of 2164 MB, and a hand-out of 64 MB fits under both.
        cardmem::set_room(Some(100 * MIB));
        assert!(Locked::take().lend(64 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2100 * MIB);
        assert_eq!(
            T_BUDGET.load(Relaxed),
            2100 * MIB,
            "held to the ceiling, not left at the budget lent"
        );
        assert_eq!(LOANS.load(Relaxed), 1, "it fits under the ceiling: no loan");

        // Lower again, and a hand-out past it: refused, the budget held.
        cardmem::set_room(Some(50 * MIB));
        assert!(!Locked::take().lend(64 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2050 * MIB);
        assert_eq!(T_BUDGET.load(Relaxed), 2050 * MIB);
        assert_eq!(LOANS.load(Relaxed), 1);
    }

    /// The same end to end: a look that takes the card's room comes between
    /// a map's settle and its loan. The loan is decided by it, and the map,
    /// which does not fit, is refused with the budget held to its ceiling,
    /// not left over it for the title's own reservations until the next
    /// hand-out or release. The same where the pause itself begins between
    /// them.
    #[test]
    fn a_look_between_a_maps_settle_and_its_loan_holds_the_budget_it_leaves() {
        let _serial = title_of_statics(1500 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        // A map of 600 MB: past the budget, and refused before the arena is
        // asked, so there is none.
        let mut mapping = map_of(&[600 * MIB]);
        at_next_lend(|| cardmem::set_room(Some(0)));
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(!unsafe { alloc_map(mapping.as_mut_ptr()) });
        assert!(!unarm_lend(), "the look came as the loan started");
        assert_eq!(
            CEILING.load(Relaxed),
            1500 * MIB,
            "no room on the card: the use"
        );
        assert_eq!(
            T_BUDGET.load(Relaxed),
            1500 * MIB,
            "the budget the title sees is held to it"
        );
        assert_eq!(T_USED.load(Relaxed), 1500 * MIB);
        assert_eq!(LOANS.load(Relaxed), 0);

        // The pause is over, and begins again between the settle and the
        // loan, with room on the card for 300 MB: the map is refused, and the
        // budget held to 1800 MB.
        T_PAUSE.store(0, Relaxed);
        cardmem::set_room(Some(4096 * MIB));
        Locked::take().settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2000 * MIB);
        at_next_lend(|| {
            T_PAUSE.store(STREAMING_PAUSE, Relaxed);
            cardmem::set_room(Some(300 * MIB));
        });
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(mapping.as_mut_ptr()) });
        assert!(!unarm_lend(), "the pause began as the loan started");
        assert_eq!(CEILING.load(Relaxed), 1800 * MIB);
        assert_eq!(T_BUDGET.load(Relaxed), 1800 * MIB);
        assert_eq!(LOANS.load(Relaxed), 0);
    }

    /// Second pass on 8b8fe71 (#2203): a look that takes the card's room
    /// while a map's chunks are handed out. A map is one hand-out, admitted
    /// whole as it starts, so its blocks are not asked about again: it goes
    /// in, and the use stands past what the look left by the map's own size
    /// at most (here all of it: three blocks of two pages, lent for). The
    /// map's last settle takes the look: the budget is held at the use, and
    /// the next hand-out is refused.
    #[test]
    fn a_look_during_a_map_leaves_it_its_blocks_and_holds_the_next_hand_out() {
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let page = PAGE as u64;
        let _serial = title_of_statics(0, 4 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 16 * PAGE, MEM_RESERVE, PAGE_READWRITE) }
            as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 16));
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        cardmem::set_room(Some(8 * page));

        // Six pages, past the budget of four: lent for, up to the ceiling of
        // eight; the look comes as the second block is handed out.
        let mut mapping = map_of(&[2 * page, 2 * page, 2 * page]);
        at_next_chunk(1, || cardmem::set_room(Some(0)));
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(mapping.as_mut_ptr()) });
        assert!(
            !unarm_chunk(),
            "the look came as the second block was handed out"
        );
        assert_eq!(LOANS.load(Relaxed), 1);
        assert_eq!(T_USED.load(Relaxed), 6 * page, "the map went in whole");
        assert_eq!(
            CEILING.load(Relaxed),
            6 * page,
            "no room left by the look: the ceiling stands at the use"
        );
        assert_eq!(
            T_BUDGET.load(Relaxed),
            6 * page,
            "held at the use as the map ended"
        );

        let mut following = map_of(&[page]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(following.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), 6 * page);
        assert_eq!(LOANS.load(Relaxed), 1);

        // SAFETY: as above.
        unsafe { free_map(mapping.as_mut_ptr()) };
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// The small pages' side of the same: a new small page that finds the
    /// budget reached asks again, against the ceiling as it is then. With
    /// room for a third page, a map of three chunks of 36 KiB (an estimate of
    /// two pages, three new pages in fact) goes in with a loan for its third
    /// page. In a new pause with the same room, a look that takes it all as
    /// the last chunk is handed out lowers the ceiling to the use: the third
    /// page is refused, and the map with it.
    #[test]
    fn a_new_small_page_after_a_look_during_a_map_asks_again_and_is_refused_past_it() {
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let page = PAGE as u64;
        let _serial = title_of_statics(0, 2 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8 * PAGE, MEM_RESERVE, PAGE_READWRITE) }
            as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 8));
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        cardmem::set_room(Some(3 * page));

        let mut mapping = map_of(&[36 << 10, 36 << 10, 36 << 10]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(mapping.as_mut_ptr()) });
        assert_eq!(T_USED.load(Relaxed), 3 * page);
        assert_eq!(LOANS.load(Relaxed), 1, "lent for the third page");
        // SAFETY: as above.
        unsafe { free_map(mapping.as_mut_ptr()) };
        assert_eq!(T_USED.load(Relaxed), 0);

        T_PAUSE.store(0, Relaxed);
        Locked::take().settle();
        assert_eq!(T_BUDGET.load(Relaxed), 2 * page);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        cardmem::set_room(Some(3 * page));
        at_next_chunk(2, || cardmem::set_room(Some(0)));
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(mapping.as_mut_ptr()) });
        assert!(
            !unarm_chunk(),
            "the look came as the last chunk was handed out"
        );
        assert_eq!(
            T_USED.load(Relaxed),
            0,
            "the two pages made went back with the map"
        );
        assert_eq!(LOANS.load(Relaxed), 1, "nothing lent for it");
        assert_eq!(
            CEILING.load(Relaxed),
            2 * page,
            "the use as the third page asked, with no room"
        );
        assert_eq!(T_BUDGET.load(Relaxed), 2 * page);
        assert!(state().as_ref().is_some_and(|value| value.small.is_empty()));

        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// A small generator for the walk below: xorshift64*, from a seed other
    /// than 0.
    struct Walk(u64);

    impl Walk {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, number: u64) -> u64 {
            self.next() % number
        }

        /// A chunk's size: one for slots, or one for a block of up to four
        /// pages.
        fn chunk(&mut self) -> u64 {
            let page = PAGE as u64;
            if self.below(2) == 0 {
                1 + self.below(BIG - 1)
            } else {
                (1 + self.below(4)) * page - self.below(page / 2)
            }
        }
    }

    /// The pause and the card's room against whatever comes between (review
    /// on #2203): a walk of maps handed out and released, the title's own
    /// reservations from the pool and their release, looks at the card (with
    /// figures or none), and the pause held and let go, some of them as a
    /// loan starts, between a map's settle and its loan. After every
    /// hand-out and release:
    /// - in the pause, with figures, the budget the title sees stands at
    ///   most at the ceiling or the use, and the ceiling at most at the use
    ///   and the room of the last look (the most the pool held since that
    ///   look, any settle that read it saw no more), at most the title's own
    ///   budget; it never rises within a pause;
    /// - out of it, the budget is the lowered one, or steps back to it with
    ///   the use;
    /// - nothing is lent while the pause is not held, nor with no figures;
    /// - a budget a hand-out or a release lowers is never under the use;
    /// - the title's count is what the maps and its own reservations hold,
    ///   and a refused map leaves it, and the loans, as they were.
    #[test]
    fn the_budget_keeps_to_the_pause_and_the_cards_room_whatever_comes_between() {
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let page = PAGE as u64;
        let up = |number: u64| number.saturating_add(0xFFFF) & !0xFFFF;
        let (begin, lowered, owned) = (1900 * MIB, 2000 * MIB, 3977 * MIB);
        // What the walks went through: loans, refused maps, budgets held
        // under the lowered one, budgets stepping back after a pause, and
        // looks and pauses that came as a loan started.
        let (
            mut lent,
            mut rejected,
            mut retained,
            mut stepping,
            mut between_looks,
            mut between_pauses,
        ) = (0, 0, 0, 0, 0, 0);
        for random_seed in [1u64, 2, 3, 1523, 2203, 2216, 0x5EED, 0xC0FFEE] {
            let _serial = title_of_statics(begin, lowered);
            // SAFETY: a new reservation, the test's own.
            let base =
                unsafe { VirtualAlloc(std::ptr::null(), 64 * PAGE, MEM_RESERVE, PAGE_READWRITE) }
                    as usize;
            assert_ne!(base, 0, "the test's arena was reserved");
            *state() = Some(State::new(base, 64));
            let mut walk = Walk(random_seed);
            let mut maps: Vec<Vec<u8>> = Vec::new();
            // The title's own reservations: the use at the start is theirs.
            let mut reserved = begin;
            // The room of the last look (`title_of_statics`' at first), the
            // most the pool held since it, the pause's runs (a new one at
            // each change), and the ceiling last seen in a run.
            let mut space_left = Some(4096 * MIB);
            let mut held_since_look = begin;
            let mut run = 0u64;
            let mut latest = (u64::MAX, 0u64);
            for step in 0..3000 {
                let (used0, budget0, loans0) = (
                    T_USED.load(Relaxed),
                    T_BUDGET.load(Relaxed),
                    LOANS.load(Relaxed),
                );
                let paused0 = T_PAUSE.load(Relaxed) & STREAMING_PAUSE != 0;
                let room0 = space_left;
                // A hand-out or a release ran: the title's count is checked
                // against what is handed out, and the budget against the
                // pause. `between`: something came as one of its loans began.
                let (mut hooked, mut between) = (false, false);
                let mut succeeded = true;
                match walk.below(16) {
                    0..=5 => {
                        let virtuals: Vec<u64> = (0..walk.below(4)).map(|_| walk.chunk()).collect();
                        let mut physicals: Vec<u64> =
                            (0..walk.below(4)).map(|_| walk.chunk()).collect();
                        if virtuals.is_empty() && physicals.is_empty() {
                            physicals.push(walk.chunk());
                        }
                        // A settle while it runs sees the use with at most
                        // a new small page for each of its small chunks.
                        let small = virtuals
                            .iter()
                            .chain(&physicals)
                            .filter(|&&item| item < BIG)
                            .count() as u64;
                        let mut mapping = map_of_kinds(&virtuals, &physicals);
                        let (mut look, mut toggle) = (None, false);
                        if walk.below(3) == 0 {
                            if walk.below(2) == 0 {
                                look = Some(if walk.below(8) == 0 {
                                    None
                                } else {
                                    Some(walk.below(700) * MIB)
                                });
                            }
                            toggle = look.is_none() || walk.below(3) == 0;
                            at_next_lend(move || {
                                if let Some(this_look) = look {
                                    cardmem::set_room(this_look);
                                }
                                if toggle {
                                    T_PAUSE.fetch_xor(STREAMING_PAUSE, Relaxed);
                                }
                            });
                            between = !unarm_lend_after(|| {
                                // SAFETY: a map of the title's shape, the test's own for the call.
                                succeeded = unsafe { alloc_map(mapping.as_mut_ptr()) };
                            });
                        } else {
                            // SAFETY: as above.
                            succeeded = unsafe { alloc_map(mapping.as_mut_ptr()) };
                        }
                        if between {
                            if let Some(this_look) = look {
                                space_left = this_look;
                                held_since_look = used0 + small * page;
                                between_looks += 1;
                            }
                            if toggle {
                                run += 1;
                                between_pauses += 1;
                            }
                        }
                        held_since_look = held_since_look.max(used0 + small * page);
                        if succeeded {
                            maps.push(mapping);
                        } else {
                            rejected += 1;
                            let location = format!("seed {random_seed} step {step}: a refused map");
                            assert_eq!(
                                T_USED.load(Relaxed),
                                used0,
                                "{location} gave back all it was handed"
                            );
                            assert_eq!(
                                LOANS.load(Relaxed),
                                loans0,
                                "{location} gave back its loans"
                            );
                        }
                        hooked = true;
                    }
                    6..=8 => {
                        if !maps.is_empty() {
                            let mut mapping =
                                maps.swap_remove(walk.below(maps.len() as u64) as usize);
                            // SAFETY: a map handed out above, once.
                            unsafe { free_map(mapping.as_mut_ptr()) };
                            hooked = true;
                        }
                    }
                    9 | 10 => {
                        // The title's own reservation, as `xmem_pool_reserve_q`
                        // makes it: refused past the budget.
                        let ask = (1 + walk.below(640)) * page;
                        let (u, second) = (T_USED.load(Relaxed), T_BUDGET.load(Relaxed));
                        if u + ask > second {
                            T_STARVED.store(1, Relaxed);
                        } else {
                            T_USED.store(u + ask, Relaxed);
                            reserved += ask;
                        }
                    }
                    11 => {
                        let back = walk.below(reserved.min(640 * page) / page + 1) * page;
                        T_USED.fetch_sub(back, Relaxed);
                        reserved -= back;
                    }
                    12 | 13 => {
                        space_left = if walk.below(8) == 0 {
                            None
                        } else {
                            Some(walk.below(700) * MIB)
                        };
                        cardmem::set_room(space_left);
                        held_since_look = T_USED.load(Relaxed);
                    }
                    _ => {
                        T_PAUSE.fetch_xor(STREAMING_PAUSE, Relaxed);
                        if walk.below(4) == 0 {
                            // The other kind of pause, which lends nothing.
                            T_PAUSE.fetch_xor(1, Relaxed);
                        }
                        run += 1;
                    }
                }
                held_since_look = held_since_look.max(T_USED.load(Relaxed));
                if !hooked {
                    continue;
                }
                let (consumed, allowance, ceiling, loans) = (
                    T_USED.load(Relaxed),
                    T_BUDGET.load(Relaxed),
                    CEILING.load(Relaxed),
                    LOANS.load(Relaxed),
                );
                let paused = T_PAUSE.load(Relaxed) & STREAMING_PAUSE != 0;
                let location = format!(
                    "seed {random_seed} step {step}: used {consumed:#x} budget {allowance:#x} ceiling {ceiling:#x}"
                );
                let counted = state().as_ref().map_or(0, |value| value.counted);
                assert_eq!(
                    consumed,
                    reserved + counted,
                    "{location}: the title's count is what is held"
                );
                assert!(
                    allowance <= owned.max(up(consumed)),
                    "{location}: past the title's own budget"
                );
                if allowance < budget0 {
                    assert!(
                        allowance >= up(consumed.min(used0)),
                        "{location}: lowered under the use"
                    );
                }
                if loans > loans0 {
                    lent += 1;
                }
                if !between && !(paused0 && paused) {
                    assert_eq!(loans, loans0, "{location}: lent out of the pause");
                }
                if !between && room0.is_none() {
                    assert_eq!(loans, loans0, "{location}: lent with no figures");
                }
                if paused {
                    let Some(this_room) = space_left else {
                        continue;
                    };
                    assert!(
                        allowance <= (ceiling & !0xFFFF).max(up(consumed)),
                        "{location}: the budget over the ceiling"
                    );
                    let most =
                        (owned.min(held_since_look + this_room) & !0xFFFF).max(held_since_look);
                    assert!(
                        ceiling != 0 && ceiling <= most,
                        "{location}: the ceiling past the use and the room ({most:#x})"
                    );
                    if latest.0 == run {
                        assert!(
                            ceiling <= latest.1,
                            "{location}: the ceiling rose within a pause"
                        );
                    }
                    latest = (run, ceiling);
                    retained += u64::from(allowance < lowered);
                } else {
                    assert_eq!(ceiling, 0, "{location}: a ceiling out of the pause");
                    assert!(
                        allowance == lowered || (allowance > lowered && allowance <= up(consumed)),
                        "{location}: out of the pause"
                    );
                    stepping += u64::from(allowance > lowered);
                }
            }
            for mut mapping in maps {
                // SAFETY: the maps handed out above, each once.
                unsafe { free_map(mapping.as_mut_ptr()) };
            }
            assert_eq!(
                T_USED.load(Relaxed),
                reserved,
                "seed {random_seed}: all the maps gave back what they held"
            );
            assert!(state().as_ref().is_some_and(|value| value.counted == 0
                && value.blocks.is_empty()
                && value.small.is_empty()));
            *state() = None;
            // SAFETY: the test's reservation; nothing in it is handed out now.
            unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
        }
        // The walks went through what they are for.
        for (n, subject) in [
            (lent, "loans"),
            (rejected, "refused maps"),
            (retained, "budgets held under the lowered one"),
            (stepping, "budgets stepping back"),
            (between_looks, "looks between a settle and a loan"),
            (between_pauses, "pauses changed between a settle and a loan"),
        ] {
            assert!(n > 0, "no {subject} in the walks");
        }
    }

    /// Runs `f`, then takes back what no loan in it ran ([`at_next_lend`]);
    /// whether there was any.
    fn unarm_lend_after(callback: impl FnOnce()) -> bool {
        callback();
        unarm_lend()
    }
}
