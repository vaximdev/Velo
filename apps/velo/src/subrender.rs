//! The logical CPU count sets the default recorder budget. `VELO_SUBRENDER_WORKERS` (or
//! `VELO_RECORDER_WORKERS`) selects an explicit count, and
//! `VELO_SUBRENDER_CAP` limits it. The native launch count supports 1–5.
//!
//! The title records its parallel render phases on five threads, a count
//! compiled into it: its per-thread data are static arrays of five (by the
//! index byte in the thread's TLS block) or six (by index + flag, the
//! render thread first), addressed from some four thousand instructions,
//! and a setter called off those threads changes all six elements with
//! code written out six times. What is done about each, before the title
//! runs (the arrays first, the count last):
//!
//! 1. Every such array is moved to memory near the image with room behind
//!    it, and every instruction that addresses it is aimed there
//!    (`velo_loader::move_data`, which finds them itself and refuses on
//!    a count the build's table does not give). The first elements stay as
//!    they are laid out, so the title's code for its own five is unchanged.
//! 2. An added thread gets an index byte the build never used
//!    (`velo_game::subrender`, `added`), so its elements lie in that
//!    room, and the title's indexed code serves it as written.
//! 3. The setters that change "all six" are detoured to a thunk that runs
//!    each again for every added element (`velo_loader`, `replay`), from
//!    the first start of the recording threads on.
//! 4. What the title counts or encodes by thread: the count itself, the
//!    index byte a thread is given, the waiter's tag in a task's budget
//!    word (the thread's number, so it stays in four bits), the ranks that
//!    have a page reservation, and the mask of slots its contexts take in
//!    the textures' state records (a byte: eight threads at most). A record
//!    has two pointers for each of five such slots; an added thread's are
//!    kept here, by the record's address (`track_cell`).
//! 5. Arrays inside objects (the particle manager's, the async queue's
//!    events, the render-phase objects' viewports): the object is made
//!    longer and the added elements lie behind its end, or the array is
//!    used at its end. Where the title builds or rewrites an array element
//!    by element, with code written out for five, the added elements are
//!    done right after its last (`velo_loader::call_after`): the same
//!    call, or a copy of the last element where the title makes them alike.
//!
//! Async compute is turned off by the title's own switch: each recording
//! thread would have a second context for it, and the title has twelve
//! track slots for all its contexts (the render thread's and five threads'
//! two each are eleven).
//!
//! After the arrays are moved, a step that fails leaves the title's count
//! at five: the moved arrays alone change nothing it does.

use crate::title_opt;
use std::array;
use std::cell::Cell;
use std::collections::HashMap;
use std::env;
use std::hash;
use std::hash::BuildHasherDefault;
use std::mem;
use std::num::NonZeroUsize;
use std::ptr;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::RwLock;
use std::sync::atomic::AtomicI32;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use velo_core::phase;
use velo_core::thread_policy;
use velo_game::hooks;
use velo_game::subrender::Site;
use velo_hle::modules::placement;
use velo_hle::spin_floor;
use velo_loader::DetourError;
use velo_loader::MAX_ADDED;
use velo_loader::Moved;

use velo_game::subrender::{Act, By, Fill, Subrender, Table};

/// The build's recording threads, and the elements it has by slot.
const BUILT: usize = 5;

struct Live {
    table: &'static Subrender,
    base: usize,
    /// Where each of the table's arrays is now.
    homes: Vec<usize>,
    /// The index bytes of the threads added.
    added: &'static [u8],
}

static LIVE: OnceLock<Live> = OnceLock::new();

/// The element of an added thread (its number among the added ones, its
/// index byte) in an array addressed by `by`.
fn element(by: By, number: usize, index: u8) -> usize {
    match by {
        By::Slot => index as usize + 1,
        By::Worker => index as usize,
        By::Thread | By::Rank => BUILT + number,
    }
}

/// The elements the build has in an array, and the elements it gets.
fn elements(by: By, highest: u8) -> (usize, usize) {
    match by {
        By::Slot => (BUILT + 1, highest as usize + 2),
        By::Worker => (BUILT, highest as usize + 1),
        By::Thread | By::Rank => (BUILT, 16),
    }
}

/// The bytes a moved array gets: every row where it is, and the last one
/// as long as the highest element needs.
fn room(table: &Table, highest: u8) -> usize {
    let (assembled, everything) = elements(table.by, highest);
    table.len - assembled * table.stride + everything * table.stride
}

impl Live {
    /// Calls `each` with the address of every added thread's element in
    /// every row of array `i`, and of the build's last element in that row.
    fn added_elements(&self, number: usize, mut each: impl FnMut(usize, usize)) {
        let this_table = &self.table.tables[number];
        let (assembled, _) = elements(this_table.by, 0);
        for &table_row in this_table.rows {
            let first = self.homes[number] + table_row;
            for (this_index, &index) in self.added.iter().enumerate() {
                each(
                    first + element(this_table.by, this_index, index) * this_table.stride,
                    first + (assembled - 1) * this_table.stride,
                );
            }
        }
    }
}

/// Fast non-cryptographic hasher for pointer/tuple keys in `TRACK` shards.
#[derive(Default)]
struct FastHash(u64);

impl hash::Hasher for FastHash {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, raw_bytes: &[u8]) {
        for &byte in raw_bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(byte)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
    #[inline]
    fn write_usize(&mut self, number: usize) {
        self.0 = (self.0.rotate_left(5) ^ (number as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHash>>;

const TRACK_SHARDS: usize = 64;
const TRACK_TLS_SLOTS: usize = 512;

#[inline]
fn track_hash(record: usize) -> usize {
    ((record >> 6).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 55) as usize
}

/// The pointers a texture's state record would hold for the queue slots
/// behind the build's five (two for each: `first_use_rec`, `worker_xrec`),
/// by the record's address, sharded across 64 locks. A record's cells are
/// never taken away: the title clears a record it allocates, and so are
/// they then (in place), which lets each recording thread cache `(entry, ptr)`
/// lock-free in TLS forever.
static TRACK: [RwLock<Option<FastMap<usize, &'static [AtomicU64; 6]>>>; TRACK_SHARDS] =
    [const { RwLock::new(None) }; TRACK_SHARDS];

thread_local! {
    static TRACK_TLS: std::cell::UnsafeCell<[(usize, *const [std::sync::atomic::AtomicU64; 6]); TRACK_TLS_SLOTS]> =
        const { std::cell::UnsafeCell::new([(0, std::ptr::null()); TRACK_TLS_SLOTS]) };
    static LOCAL_SHADOW_VIEWS: std::cell::RefCell<FastMap<(usize, usize, usize), usize>> =
        std::cell::RefCell::new(FastMap::default());
}

/// Where record `entry` keeps pointer `kind` (0, 1) of queue slot `slot`
/// (5 to 7).
extern "C" fn track_cell(record: usize, slot: usize, category: usize) -> *const AtomicU64 {
    let location = ((slot - BUILT) * 2 + category).min(5);
    let track_hash_result = track_hash(record);
    let tls_slot = track_hash_result & (TRACK_TLS_SLOTS - 1);
    let cached = TRACK_TLS.with(|cell| {
        // SAFETY: thread-local cell, accessed only inside this non-reentrant
        // leaf function without holding any reference across calls.
        let entry_ref = unsafe { &(*cell.get())[tls_slot] };
        if entry_ref.0 == record && !entry_ref.1.is_null() {
            Some(entry_ref.1)
        } else {
            None
        }
    });
    if let Some(cells) = cached {
        // SAFETY: `cells` came from a leaked `&'static [AtomicU64; 6]`.
        return unsafe { &(*cells)[location] };
    }
    let shard = &TRACK[track_hash_result & (TRACK_SHARDS - 1)];
    let cells: &'static [AtomicU64; 6] = if let Some(cells) = shard
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .and_then(|mapping| mapping.get(&record).copied())
    {
        cells
    } else {
        let mut mapping = shard.write().unwrap_or_else(|error| error.into_inner());
        *mapping
            .get_or_insert_with(Default::default)
            .entry(record)
            .or_insert_with(|| Box::leak(Box::new([const { AtomicU64::new(0) }; 6])))
    };
    let pointer = cells as *const [AtomicU64; 6];
    TRACK_TLS.with(|cell| {
        // SAFETY: thread-local cell, single mutable write.
        unsafe { (*cell.get())[tls_slot] = (record, pointer) };
    });
    &cells[location]
}

/// After the title cleared a record it just allocated (`entry`).
fn track_made(record: usize, _: usize) {
    let shard = &TRACK[track_hash(record) & (TRACK_SHARDS - 1)];
    if let Some(cells) = shard
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .and_then(|mapping| mapping.get(&record))
    {
        for cell in cells.iter() {
            cell.store(0, Ordering::Relaxed);
        }
    }
}

/// A view as the title keeps it (`title_tex_view`): the texture at +8, the
/// range of its last transition at +0x12, its descriptor at +0x18.
#[repr(C, align(16))]
struct View([u8; 32]);

/// The view of target `index` of the row at `row` for the thread whose
/// index byte is `scaled / 16`. The title's five views of a target differ
/// in nothing but the range each thread writes before it uses its own
/// (they have one descriptor), and a use begins and ends within one call
/// on one thread: an added thread's is a copy of the first thread's, taken
/// again at every use so that it follows the title's making the views anew.
extern "C" fn shadow_view(table_row: usize, scaled: usize, index: usize) -> usize {
    let lookup_key = (table_row, scaled >> 4, index);
    let resource_view = LOCAL_SHADOW_VIEWS.with(|cell| {
        let mut mapping = cell.borrow_mut();
        *mapping
            .entry(lookup_key)
            .or_insert_with(|| Box::leak(Box::new(View([0; 32]))) as *mut View as usize)
    });
    unsafe {
        let first = *((*(table_row as *const usize) + index * 8) as *const usize);
        ptr::copy_nonoverlapping(first as *const u8, resource_view as *mut u8, 32);
    }
    resource_view
}

unsafe extern "C" {
    fn velo_shadow_view_r12();
    fn velo_shadow_view_r15();
    fn velo_track_load_first();
    fn velo_track_store_first();
    fn velo_track_clear_second();
    fn velo_track_load_second();
    fn velo_track_store_second();
    fn velo_track_clear_first();
}

// One routine for each of the six instructions (`track_slots`), called in
// its place: the instruction itself for a slot below five, else the same
// on the cell `track_cell` gives. `velo_track_cell` takes the record,
// the slot and the kind on the stack, returns the cell in rax and keeps
// every other register and the flags; the two that clear keep the flags
// themselves, the others stand before a `test` or a `cmp`.
std::arch::global_asm!(
    "
    .globl velo_track_cell
velo_track_cell:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {cell}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl velo_shadow_view
velo_shadow_view:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {view}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl velo_shadow_view_r12
velo_shadow_view_r12:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r12, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call velo_shadow_view
    lea rsp, [rsp + 24]
    mov r12, rax
    popfq
    ret

    .globl velo_shadow_view_r15
velo_shadow_view_r15:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r15, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call velo_shadow_view
    lea rsp, [rsp + 24]
    mov r15, rax
    popfq
    ret

    .globl velo_track_load_first
velo_track_load_first:
    cmp edi, 5
    jae 1f
    mov r12, [r13 + rdi*8]
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call velo_track_cell
    lea rsp, [rsp + 24]
    mov r12, [rax]
    pop rax
    ret

    .globl velo_track_store_first
velo_track_store_first:
    cmp edi, 5
    jae 1f
    mov [r13 + rdi*8], r12
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call velo_track_cell
    lea rsp, [rsp + 24]
    mov [rax], r12
    pop rax
    ret

    .globl velo_track_clear_second
velo_track_clear_second:
    pushfq
    cmp edi, 5
    jae 1f
    mov qword ptr [r13 + rdi*8 + 0x28], 0
    popfq
    ret
1:  push rax
    push r13
    push rdi
    push 1
    call velo_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret

    .globl velo_track_load_second
velo_track_load_second:
    cmp r12d, 5
    jae 1f
    mov rbx, [r14 + r12*8 + 0x28]
    ret
1:  push rax
    push r14
    push r12
    push 1
    call velo_track_cell
    lea rsp, [rsp + 24]
    mov rbx, [rax]
    pop rax
    ret

    .globl velo_track_store_second
velo_track_store_second:
    cmp r12d, 5
    jae 1f
    mov [r14 + r12*8 + 0x28], rbx
    ret
1:  push rax
    push r14
    push r12
    push 1
    call velo_track_cell
    lea rsp, [rsp + 24]
    mov [rax], rbx
    pop rax
    ret

    .globl velo_track_clear_first
velo_track_clear_first:
    pushfq
    cmp r12d, 5
    jae 1f
    mov qword ptr [r14 + r12*8], 0
    popfq
    ret
1:  push rax
    push r14
    push r12
    push 0
    call velo_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret
    ",
    cell = sym track_cell,
    view = sym shadow_view,
);

/// `frame_run_render_phases` as it was.
static RUN_PHASES: AtomicUsize = AtomicUsize::new(0);
static TRACKED_NATIVE_PHASES: AtomicUsize = AtomicUsize::new(0);

extern "system" fn tracked_native_phases(
    list: usize,
    number: usize,
    this_number: usize,
    inner_number: usize,
) -> u64 {
    let initial: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { mem::transmute(TRACKED_NATIVE_PHASES.load(Ordering::Acquire)) };
    phase::run_phases_enter();
    let result = initial(list, number, this_number, inner_number);
    phase::run_phases_exit();
    result
}

fn track_native_phases(base: usize, subrender: &Subrender) -> bool {
    if !spin_floor::enabled() {
        return false;
    }
    // Copy only the verified Win64 prologue, before any title thread runs.
    const ENTRY: &[u8] = &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec,
        0x78,
    ];
    let result = unsafe {
        velo_loader::detour(
            base + subrender.run_phases,
            ENTRY,
            &[],
            tracked_native_phases as *const () as usize,
            &TRACKED_NATIVE_PHASES,
        )
    };
    if let Err(error) = &result {
        tracing::warn!(%error, "recording phase tracker unavailable");
    }
    result.is_ok()
}

/// In place of `frame_run_render_phases(list)`, whose first call makes the
/// recording threads: before that call, the added threads' elements of the
/// arrays marked so become copies of the build's last one (which no thread
/// has had for its own yet), their wait semaphores are made, and the
/// setters start to run for them too.
extern "system" fn run_phases(
    list: usize,
    number: usize,
    this_number: usize,
    inner_number: usize,
) -> u64 {
    static FIRST: Once = Once::new();
    FIRST.call_once(|| {
        let Some(alive) = LIVE.get() else { return };
        let this_table = alive.table;
        for (index, t) in this_table.tables.iter().enumerate() {
            if t.fill == Fill::Copy {
                // SAFETY: elements of an array of ours, `stride` long each;
                // no thread has an added element's index yet.
                alive.added_elements(index, |element, latest| unsafe {
                    ptr::copy_nonoverlapping(latest as *const u8, element as *mut u8, t.stride);
                    for &location in t.fix {
                        let pointer = (element + location) as *mut usize;
                        if let Some(inside) = pointer
                            .read()
                            .checked_sub(latest)
                            .filter(|&inside| inside < t.stride)
                        {
                            pointer.write(element + inside);
                        }
                    }
                });
            }
        }
        // SAFETY: the title's own maker of these semaphores, on its render
        // thread; the table of handles is ours, 16 long.
        let create: extern "system" fn(u32) -> usize =
            unsafe { mem::transmute(alive.base + this_table.semaphore_create) };
        alive.added_elements(this_table.wait_semaphores, |element, _| unsafe {
            (element as *mut usize).write(create(0))
        });
        velo_loader::replay_for(alive.added);
    });
    // SAFETY: the address the detour stored, of the function's moved start.
    let initial: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { mem::transmute(RUN_PHASES.load(Ordering::Acquire)) };
    let base = LPT_BASE.load(Ordering::Acquire);
    let (split, split_3way, split_4way) = if base != 0 && lighting_split_installed() {
        inject_lighting_split(list, base)
    } else {
        (false, false, false)
    };
    let p11_split = if base != 0 && p11_split_installed() {
        inject_p11_split(list, base)
    } else {
        false
    };
    struct RunPhasesSplitGuard;
    impl Drop for RunPhasesSplitGuard {
        fn drop(&mut self) {
            SPLIT_ACTIVE_THIS_FRAME.store(false, Ordering::Release);
            SPLIT_3WAY_ACTIVE_THIS_FRAME.store(false, Ordering::Release);
            SPLIT_4WAY_ACTIVE_THIS_FRAME.store(false, Ordering::Release);
            P11_SPLIT_ACTIVE_THIS_FRAME.store(false, Ordering::Release);
            light_sync_release_all();
        }
    }
    SPLIT_ACTIVE_THIS_FRAME.store(split, Ordering::Release);
    SPLIT_3WAY_ACTIVE_THIS_FRAME.store(split_3way, Ordering::Release);
    SPLIT_4WAY_ACTIVE_THIS_FRAME.store(split_4way, Ordering::Release);
    P11_SPLIT_ACTIVE_THIS_FRAME.store(p11_split, Ordering::Release);
    let _split_guard = RunPhasesSplitGuard;
    phase::run_phases_enter();
    let result = initial(list, number, this_number, inner_number);
    drop(_split_guard);
    lpt_flush_pending_wakes();
    phase::parity_finish_frame();
    phase::run_phases_exit();
    result
}

/// Subrender worker-queue scheduling mode (`VELO_SUBRENDER_LPT`):
/// - `Off`: passthrough FIFO (baseline).
/// - `TopN(n)`: hoist the `n` heaviest independent phases to the front of the
///   parallel batch while keeping remaining tasks in original FIFO order.
/// - `Dynamic`: hoist ALL independent phases with live EMA >= 1.2 ms descending
///   by EMA duration, keeping tiny tasks in FIFO order so `T_submit` stays fed.
/// - `All`: full dynamic LPT (sort all independent phases descending by EMA).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LptMode {
    Off,
    TopN(usize),
    Dynamic,
    All,
}

fn lpt_mode() -> LptMode {
    static MODE: OnceLock<LptMode> = OnceLock::new();
    *MODE.get_or_init(|| match env::var("VELO_SUBRENDER_LPT") {
        Ok(value) => {
            let ascii_lowercase = value.trim().to_ascii_lowercase();
            match ascii_lowercase.as_str() {
                "0" | "off" | "false" | "no" => LptMode::Off,
                "all" | "full" => LptMode::All,
                "dyn" | "dynamic" | "auto" => LptMode::Dynamic,
                "top6" => LptMode::TopN(6),
                "1" | "on" | "true" | "top4" => LptMode::TopN(4),
                _ => match ascii_lowercase.parse::<usize>() {
                    Ok(0) => LptMode::Off,
                    Ok(n) => LptMode::TopN(n.min(32)),
                    Err(_) => LptMode::Dynamic,
                },
            }
        }
        Err(_) => LptMode::Dynamic,
    })
}

static LPT_BASE: AtomicUsize = AtomicUsize::new(0);
static LPT_PENDING_LEN: AtomicUsize = AtomicUsize::new(0);
static UNLOCK_WAKE_READY: AtomicBool = AtomicBool::new(false);
static mut LPT_PENDING_EVENTS: [usize; 16] = [0; 16];

/// Lock-free EMA duration table (microseconds) for dynamic full-wave LPT.
/// Slots `0..499` = mixed `(pid, fn_rva)` (or `pid & 0x7F` when `VELO_LPT_DYNAMIC_POP=0`);
/// `500..506` = split sub-phases.
const EMA_LIGHT_A: usize = 500;
const EMA_LIGHT_A2: usize = 501;
const EMA_LIGHT_B: usize = 502;
const EMA_LIGHT_C: usize = 503;
const EMA_P11_A: usize = 504;
const EMA_P11_B: usize = 505;
static LPT_EMA_US: [AtomicU32; 512] = [const { AtomicU32::new(0) }; 512];

static LPT_WAVE_POPS: AtomicU32 = AtomicU32::new(0);
static ACTIVE_DYN_HOISTED: AtomicU32 = AtomicU32::new(0);
static DYN_HOIST_COUNT: AtomicU64 = AtomicU64::new(0);
static DYN_UNREADY_SKIP: AtomicU64 = AtomicU64::new(0);

static INITIAL_HOISTS: AtomicU32 = AtomicU32::new(0);
static WAVE_WORKERS: AtomicU32 = AtomicU32::new(8);
static LPT_THREADS: AtomicU32 = AtomicU32::new(BUILT as u32);
static CREDIT_HOOKS_READY: AtomicBool = AtomicBool::new(false);
static WEIGHT_REVISION: AtomicU64 = AtomicU64::new(0);
static SEGMENT_BOUND: AtomicU64 = AtomicU64::new(0);
const EMA_WRITE_DONE: u64 = 1 << 16;

fn fast_pop_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    CREDIT_HOOKS_READY.load(Ordering::Relaxed)
        && *ENABLED.get_or_init(|| env::var("VELO_SUBRENDER_FAST_POP").as_deref() == Ok("1"))
}

fn a2_first_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| env::var("VELO_SUBRENDER_A2_FIRST").as_deref() == Ok("1"))
}

fn order_lighting_producer(tasks: &mut [usize], a2: usize, number: usize) {
    let a2_at = tasks.iter().position(|&task| task == a2);
    let b_at = tasks.iter().position(|&task| task == number);
    if let (Some(a2_at), Some(b_at)) = (a2_at, b_at)
        && b_at < a2_at
    {
        tasks.swap(b_at, a2_at);
    }
}

/// Pure default-ON boolean switch parser (`0`/`false`/`off`/`no`, case-insensitive, disables).
fn parse_default_on_switch(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

/// `VELO_LIGHTING_4WAY_A1_FIRST` (default on; `0`/`false`/`off`/`no` disables): in a
/// 4-way frame, Part A1 (`0x3e..0x15b511b`) is moved to the head of the queued batch.
/// It is short (~1.8 ms), so the heavy-first order left it near the tail (~9.5 ms
/// into `run_phases`), and Part C waits for it ([`c_after_a1_enabled`]).
fn a1_first_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_default_on_switch(env::var("VELO_LIGHTING_4WAY_A1_FIRST").ok().as_deref())
    })
}

/// `VELO_LIGHTING_4WAY_C_AFTER_A1` (default on; `0`/`false`/`off`/`no` disables): in a
/// 4-way frame, Part C (`0x15b63ab..0x53`) waits at `0x15b63b4` until Part A1
/// (`0x3e..0x15b511b`) has ended. Retail runs C's code after A1's; with both recorded
/// side by side, the full-size `R8_UNORM` tiled shadow mask A1 draws came out empty in
/// roughly one frame in eight (sun shadows on sand dropping out for single frames).
fn c_after_a1_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_default_on_switch(env::var("VELO_LIGHTING_4WAY_C_AFTER_A1").ok().as_deref());
        tracing::info!(
            "lighting split: 4-way Part C waits for Part A1 (VELO_LIGHTING_4WAY_C_AFTER_A1) on={on}"
        );
        on
    })
}

/// Moves `first` to the head of `tasks`; every other task keeps its order.
fn order_lighting_first(tasks: &mut [usize], first: usize) {
    if let Some(location) = tasks.iter().position(|&task| task == first) {
        tasks[..=location].rotate_right(1);
    }
}

fn hoist_room(workers: u32, active: u32) -> usize {
    workers.saturating_sub(2).saturating_sub(active) as usize
}

fn wave_workers(waiting: usize, threads: u32) -> u32 {
    waiting.min(threads as usize).min(8) as u32
}

fn begin_wave_credits(
    active: &AtomicU32,
    initial: &AtomicU32,
    wave_workers: &AtomicU32,
    previous_pops: u32,
    workers: u32,
    credit_tracking: bool,
) -> (usize, usize) {
    wave_workers.store(workers, Ordering::Relaxed);
    if !credit_tracking {
        initial.store(0, Ordering::Relaxed);
        active.store(0, Ordering::Release);
        return (0, 0);
    }
    let carried = initial
        .load(Ordering::Relaxed)
        .saturating_sub(previous_pops);
    initial.store(carried, Ordering::Relaxed);
    (
        hoist_room(workers, active.load(Ordering::Acquire)),
        carried as usize,
    )
}

fn initial_hoist_limit(chosen_mode: LptMode, cap_hoist: usize, space_left: usize) -> usize {
    match chosen_mode {
        LptMode::Off => 0,
        LptMode::TopN(top_n) => top_n.min(space_left),
        LptMode::Dynamic | LptMode::All => cap_hoist.min(space_left),
    }
}

fn grant_initial_credits(
    active: &AtomicU32,
    initial: &AtomicU32,
    hoisted: u32,
    credit_tracking: bool,
) {
    if credit_tracking && hoisted > 0 {
        initial.fetch_add(hoisted, Ordering::Relaxed);
        active.fetch_add(hoisted, Ordering::AcqRel);
    }
}

fn release_credit(active: &AtomicU32) {
    let _ = active.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
        Some(v.saturating_sub(1))
    });
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PopCredit {
    InheritInitial,
    Fifo,
    MayHoist,
}

fn pop_credit(pop_index: u32, initial: u32, workers: u32, active: u32, total: usize) -> PopCredit {
    if pop_index < initial {
        PopCredit::InheritInitial
    } else if total <= 1 || total > 120 || pop_index < workers || hoist_room(workers, active) == 0 {
        PopCredit::Fifo
    } else {
        PopCredit::MayHoist
    }
}

#[cfg(test)]
mod hoist_credit_tests {
    use super::*;

    struct Credits {
        active: AtomicU32,
        initial: AtomicU32,
        workers: AtomicU32,
        pops: u32,
    }

    impl Credits {
        fn new() -> Self {
            Self {
                active: AtomicU32::new(0),
                initial: AtomicU32::new(0),
                workers: AtomicU32::new(8),
                pops: 0,
            }
        }

        fn start_wave(
            &mut self,
            chosen_mode: LptMode,
            cap_hoist: usize,
            workers: u32,
            tracking: bool,
        ) -> usize {
            let (space_left, _) = begin_wave_credits(
                &self.active,
                &self.initial,
                &self.workers,
                self.pops,
                workers,
                tracking,
            );
            self.pops = 0;
            let hoisted = initial_hoist_limit(chosen_mode, cap_hoist, space_left);
            grant_initial_credits(&self.active, &self.initial, hoisted as u32, tracking);
            hoisted
        }

        fn pop(&mut self, total: usize) -> PopCredit {
            let credit = pop_credit(
                self.pops,
                self.initial.load(Ordering::Relaxed),
                self.workers.load(Ordering::Relaxed),
                self.active.load(Ordering::Acquire),
                total,
            );
            self.pops += 1;
            if credit == PopCredit::MayHoist {
                self.active.fetch_add(1, Ordering::AcqRel);
            }
            credit
        }

        fn finish_hoisted(&self) {
            release_credit(&self.active);
        }

        fn active(&self) -> u32 {
            self.active.load(Ordering::Acquire)
        }
    }

    #[test]
    fn fifo_workers_cannot_hoist_while_six_initial_hoists_run() {
        let mut credits = Credits::new();
        assert_eq!(credits.start_wave(LptMode::Dynamic, 6, 8, true), 6);
        for _ in 0..6 {
            assert_eq!(credits.pop(40), PopCredit::InheritInitial);
        }
        assert_eq!(credits.pop(34), PopCredit::Fifo);
        assert_eq!(credits.pop(33), PopCredit::Fifo);
        assert_eq!(credits.active(), 6);
        assert_eq!(hoist_room(8, credits.active()), 0);
        assert_eq!(credits.pop(32), PopCredit::Fifo);
        assert_eq!(credits.pop(31), PopCredit::Fifo);
        assert_eq!(credits.active(), 6);
    }

    #[test]
    fn one_finished_initial_hoist_frees_exactly_one_dynamic_hoist() {
        let mut credits = Credits::new();
        credits.start_wave(LptMode::Dynamic, 6, 8, true);
        for _ in 0..8 {
            credits.pop(40);
        }
        credits.finish_hoisted();
        assert_eq!(credits.active(), 5);
        assert_eq!(hoist_room(8, credits.active()), 1);
        assert_eq!(credits.pop(30), PopCredit::MayHoist);
        assert_eq!(credits.active(), 6);
        assert_eq!(credits.pop(29), PopCredit::Fifo);
        assert_eq!(credits.active(), 6);
    }

    #[test]
    fn a_single_queued_task_still_inherits_its_initial_credit() {
        assert_eq!(pop_credit(0, 1, 8, 1, 1), PopCredit::InheritInitial);
        assert_eq!(pop_credit(1, 2, 8, 2, 1), PopCredit::InheritInitial);
        assert_eq!(pop_credit(2, 6, 8, 6, 121), PopCredit::InheritInitial);
        assert_eq!(pop_credit(1, 1, 8, 1, 1), PopCredit::Fifo);
        assert_eq!(pop_credit(9, 0, 8, 0, 121), PopCredit::Fifo);
    }

    #[test]
    fn unpopped_initial_hoists_keep_their_credits_into_the_next_wave() {
        let mut credits = Credits::new();
        credits.start_wave(LptMode::Dynamic, 6, 8, true);
        for _ in 0..4 {
            assert_eq!(credits.pop(40), PopCredit::InheritInitial);
        }
        credits.finish_hoisted();
        credits.finish_hoisted();
        assert_eq!(credits.active(), 4);
        assert_eq!(credits.start_wave(LptMode::Dynamic, 6, 8, true), 2);
        assert_eq!(credits.active(), 6);
        assert_eq!(credits.initial.load(Ordering::Relaxed), 4);
        for _ in 0..4 {
            assert_eq!(credits.pop(40), PopCredit::InheritInitial);
        }
        for _ in 4..10 {
            assert_eq!(credits.pop(30), PopCredit::Fifo);
        }
        assert_eq!(credits.active(), 6);

        let mut this_credits = Credits::new();
        this_credits.start_wave(LptMode::Dynamic, 6, 8, true);
        assert_eq!(this_credits.pop(40), PopCredit::InheritInitial);
        this_credits.finish_hoisted();
        assert_eq!(this_credits.active(), 5);
        assert_eq!(this_credits.start_wave(LptMode::TopN(4), 6, 8, true), 1);
        assert_eq!(this_credits.active(), 6);
        assert_eq!(this_credits.initial.load(Ordering::Relaxed), 6);
        for _ in 0..6 {
            assert_eq!(this_credits.pop(40), PopCredit::InheritInitial);
        }
        assert_eq!(this_credits.pop(34), PopCredit::Fifo);
    }

    #[test]
    fn wave_boundary_and_release_never_underflow() {
        let credits = Credits::new();
        credits.initial.store(3, Ordering::Relaxed);
        credits.active.store(5, Ordering::Release);
        assert_eq!(
            begin_wave_credits(
                &credits.active,
                &credits.initial,
                &credits.workers,
                9,
                8,
                true
            ),
            (1, 0)
        );
        assert_eq!(credits.active(), 5);
        assert_eq!(credits.initial.load(Ordering::Relaxed), 0);

        credits.initial.store(4, Ordering::Relaxed);
        assert_eq!(
            begin_wave_credits(
                &credits.active,
                &credits.initial,
                &credits.workers,
                0,
                8,
                false
            ),
            (0, 0)
        );
        assert_eq!(credits.active(), 0);
        assert_eq!(credits.initial.load(Ordering::Relaxed), 0);

        credits.finish_hoisted();
        assert_eq!(credits.active(), 0);
        credits.active.store(1, Ordering::Release);
        credits.finish_hoisted();
        credits.finish_hoisted();
        assert_eq!(credits.active(), 0);
    }

    #[test]
    fn running_hoists_from_the_last_wave_shrink_the_next_waves_room() {
        let mut credits = Credits::new();
        credits.start_wave(LptMode::Dynamic, 6, 8, true);
        for _ in 0..8 {
            credits.pop(40);
        }
        assert_eq!(credits.start_wave(LptMode::Dynamic, 6, 8, true), 0);
        assert_eq!(credits.active(), 6);
        for _ in 0..3 {
            credits.finish_hoisted();
        }
        assert_eq!(credits.start_wave(LptMode::TopN(4), 6, 8, true), 3);
        assert_eq!(credits.active(), 6);
    }

    #[test]
    fn every_mode_and_worker_count_keeps_two_fifo_workers() {
        let modes = [
            LptMode::TopN(4),
            LptMode::TopN(6),
            LptMode::TopN(32),
            LptMode::Dynamic,
            LptMode::All,
        ];
        for workers in 5..=8u32 {
            for chosen_mode in modes {
                for cap_hoist in [5, 6, 7, 128] {
                    for tracking in [true, false] {
                        let mut credits = Credits::new();
                        credits.active.store(3, Ordering::Release);
                        let hoisted =
                            credits.start_wave(chosen_mode, cap_hoist, workers, tracking) as u32;
                        if tracking {
                            assert!(
                                3 + hoisted <= workers - 2,
                                "{chosen_mode:?} cap={cap_hoist} workers={workers}"
                            );
                        } else {
                            assert_eq!(
                                hoisted, 0,
                                "{chosen_mode:?} cap={cap_hoist} workers={workers}"
                            );
                        }
                        for _ in 0..3 * workers {
                            credits.pop(60);
                            assert!(
                                credits.active() <= workers - 2,
                                "{chosen_mode:?} cap={cap_hoist} workers={workers}"
                            );
                        }
                    }
                }
            }
            for active in 0..=workers {
                for pop_index in 0..2 * workers {
                    if pop_credit(pop_index, 0, workers, active, 60) == PopCredit::MayHoist {
                        assert!(active < workers - 2);
                    }
                }
            }
        }
        for threads in 5..=8u32 {
            for waiting in 0..=16 {
                assert!(wave_workers(waiting, threads) <= threads);
            }
            assert_eq!(wave_workers(2 * threads as usize, threads), threads);
        }
        assert_eq!(wave_workers(3, 8), 3);
        assert_eq!(initial_hoist_limit(LptMode::Off, 128, 6), 0);
        assert_eq!(initial_hoist_limit(LptMode::All, 128, 6), 6);
    }
}

fn segment_prefix_bound(cached: u64, wave: u64, head: usize) -> Option<u32> {
    if cached == 0 || cached >> 30 != wave {
        return None;
    }
    let begin = (cached >> 23) as usize & 127;
    let finish = (cached >> 16) as usize & 127;
    let distance = |slot: usize| slot.wrapping_sub(begin) & 127;
    (distance(head) < distance(finish)).then_some((cached & 0xffff) as u32)
}

#[cfg(test)]
#[test]
fn segment_bound_stops_at_a_wrapped_sentinel() {
    let bound = 42 << 30 | 126 << 23 | 3 << 16 | 2900;
    for head in [126, 127, 0, 1, 2] {
        assert_eq!(segment_prefix_bound(bound, 42, head), Some(2900));
    }
    for head in [125, 3, 4] {
        assert_eq!(segment_prefix_bound(bound, 42, head), None);
    }
    assert_eq!(segment_prefix_bound(bound, 43, 1), None);
}

#[cfg(test)]
#[test]
fn four_way_lighting_takes_part_a1_first_and_keeps_the_others_in_order() {
    let mut tasks = [13, 22, 17, 12, 93];
    order_lighting_first(&mut tasks, 12);
    assert_eq!(tasks, [12, 13, 22, 17, 93]);
    order_lighting_first(&mut tasks, 12);
    assert_eq!(tasks, [12, 13, 22, 17, 93], "already first");
    order_lighting_first(&mut tasks, 93);
    assert_eq!(tasks, [93, 12, 13, 22, 17], "from the tail");
    // Control: a task that is not queued moves nothing.
    order_lighting_first(&mut tasks, 27);
    assert_eq!(tasks, [93, 12, 13, 22, 17]);
    // Composed with A2-before-B: A1 moves to head while A2 stays ahead of B.
    let mut batch = [
        99, 20, /* B */
        30, /* A2 */
        10, /* A1 */
        40, /* C */
    ];
    order_lighting_producer(&mut batch, 30, 20);
    order_lighting_first(&mut batch, 10);
    assert_eq!(batch, [10, 99, 30, 20, 40]);
}

#[cfg(test)]
#[test]
fn four_way_lighting_runs_the_producer_first_when_both_tasks_are_queued() {
    let mut tasks = [13, 22, 17, 12, 93];
    order_lighting_producer(&mut tasks, 12, 22);
    assert_eq!(tasks, [13, 12, 17, 22, 93]);
    order_lighting_producer(&mut tasks, 12, 27);
    assert_eq!(tasks, [13, 12, 17, 22, 93]);
    for workers in 5..=8 {
        let space_left = hoist_room(workers, 0);
        assert_eq!(space_left, (workers - 2) as usize);
        assert_eq!(hoist_room(workers, space_left as u32), 0);
        assert_eq!(hoist_room(workers, space_left as u32 - 1), 1);
    }
}

thread_local! {
    static TLS_DYN_HOISTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TLS_B_BLOCKED_US: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn lpt_dynamic_pop_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !matches!(
            std::env::var("VELO_LPT_DYNAMIC_POP").ok().as_deref().map(str::trim),
            Some("0" | "false" | "off" | "no")
        );
        tracing::info!("perf: dynamic ready-aware subrender pop + collision-free EMA (VELO_LPT_DYNAMIC_POP) on={on}");
        on
    })
}

#[inline]
fn lpt_ema_update(slot: usize, dt_us: u32) {
    let clamped = dt_us.min(50_000);
    let cell = &LPT_EMA_US[slot & 0x1FF];
    let previous = cell.load(Ordering::Relaxed);
    let following = if previous == 0 {
        clamped
    } else {
        ((previous as u64 * 7 + clamped as u64) >> 3) as u32
    };
    let fast = fast_pop_enabled();
    if fast {
        WEIGHT_REVISION.fetch_add(1, Ordering::AcqRel);
    }
    cell.store(following, Ordering::Relaxed);
    if fast {
        WEIGHT_REVISION.fetch_add(EMA_WRITE_DONE - 1, Ordering::Release);
    }
}

#[inline]
fn lpt_ema_slot(phase: usize, base: usize, fn_pointer: usize, pid: u32) -> usize {
    if phase == (&raw const PART_A2_PHASE) as usize {
        EMA_LIGHT_A2
    } else if phase == (&raw const PART_B_PHASE) as usize {
        EMA_LIGHT_B
    } else if phase == (&raw const PART_C_PHASE) as usize {
        EMA_LIGHT_C
    } else if phase == (&raw const P11_B_PHASE) as usize {
        EMA_P11_B
    } else {
        let fn_image_offset = fn_pointer.wrapping_sub(base);
        if fn_image_offset == 0x015b_4aa0 && SPLIT_ACTIVE_THIS_FRAME.load(Ordering::Relaxed) {
            EMA_LIGHT_A
        } else if fn_image_offset == 0x0125_8ad0
            && P11_SPLIT_ACTIVE_THIS_FRAME.load(Ordering::Relaxed)
        {
            EMA_P11_A
        } else if lpt_dynamic_pop_enabled() {
            let h = ((pid as usize).wrapping_mul(0x9E37_79B9)
                ^ (fn_image_offset >> 4).wrapping_mul(0x85EB_CA6B))
                >> 4;
            h % 499
        } else {
            (pid as usize) & 0x7F
        }
    }
}

/// Empirical open-world CPU weights (units of ~0.1 ms, used as frame-0 seed
/// before live EMA populates) for independent (`dep_sem == 0`) parallel phases.
#[inline]
fn lpt_phase_weight(pid: u32, fn_image_offset: usize) -> u16 {
    match fn_image_offset {
        0x015b_4aa0 => 230, // pid=1  lighting
        0x0125_8ad0 => 100, // pid=11 scene/water/SSR (~9.96 ms unsplit)
        0x00f0_8d20 => 95,  // pid=76 (~9.48 ms)
        0x0111_c540 => match pid {
            25 => 92, // pid=25 (~9.17 ms)
            24 => 62, // pid=24 (~6.19 ms)
            _ => 37,  // pid=23 (~3.66 ms)
        },
        0x0093_cd10 => 79, // pid=78 (~7.90 ms)
        0x00dc_0120 => 59, // pid=69 (~5.93 ms)
        0x00fd_2d80 => 57, // pid=67 (~5.73 ms)
        0x0047_df60 => {
            if pid == 84 {
                55
            } else {
                25
            }
        }
        0x004a_db60 => 41, // pid=15 postfx (~4.13 ms)
        0x0135_3d40 => 36, // pid=65 (~3.62 ms)
        0x00d3_ac60 => 34, // pid=36 (~3.43 ms)
        0x00c0_2530 => 30, // pid=58
        0x0130_4dd0 => 28, // pid=14
        0x011c_e190 => 25, // pid=74
        0x0107_cbb0 => 24, // pid=18
        0x0115_44b0 => 22, // pid=13
        0x0122_d9c0 => 20, // pid=42
        0x00d0_1b10 => 19, // pid=81
        0x0065_7280 => 14, // pid=21 paraboloid shadows
        _ => 0,
    }
}

#[inline]
fn lpt_flush_pending_wakes() {
    let swap_result = LPT_PENDING_LEN.swap(0, Ordering::AcqRel);
    if swap_result == 0 {
        return;
    }
    let base = LPT_BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    // SAFETY: `base + 0x5930` is the title's `SetEvent` wrapper; `LPT_PENDING_EVENTS`
    // is only written/read on the single Render thread inside `run_phases`.
    unsafe {
        let set_event: extern "system" fn(usize) -> usize = mem::transmute(base + 0x5930);
        for index in 0..swap_result.min(16) {
            let lpt_pending_event = LPT_PENDING_EVENTS[index];
            if lpt_pending_event != 0 {
                set_event(lpt_pending_event);
            }
        }
    }
}

/// Replaces `0x43c407a: call 0x5930` (`SetEvent(worker[i].start_event)` on the
/// first parallel task of a batch). Defers worker wakeups until all parallel
/// tasks of the batch have been pushed into the ring queue.
extern "system" fn lpt_defer_wake(event: usize) -> usize {
    let base = LPT_BASE.load(Ordering::Relaxed);
    if lpt_mode() == LptMode::Off || base == 0 {
        let set_event: extern "system" fn(usize) -> usize =
            unsafe { mem::transmute(base + 0x5930) };
        return set_event(event);
    }
    let index = LPT_PENDING_LEN.load(Ordering::Relaxed);
    if index < 16 {
        // SAFETY: only called from the Render thread inside `run_phases`.
        unsafe {
            LPT_PENDING_EVENTS[index] = event;
        }
        LPT_PENDING_LEN.store(index + 1, Ordering::Release);
        1
    } else {
        let set_event: extern "system" fn(usize) -> usize =
            unsafe { mem::transmute(base + 0x5930) };
        set_event(event)
    }
}

/// Replaces `0x43c3b41: call 0x4e9b640` (`lock(queue_mutex)` at the start of
/// the NULL-sentinel flush loop). While holding the queue mutex (before any
/// worker has popped a task), reorders the queued parallel batch in-place
/// (without changing the GPU submission array order) and wakes the deferred
/// worker `start_event`s.
extern "system" fn lpt_lock_and_wake(mutex: usize) -> usize {
    let base = LPT_BASE.load(Ordering::Relaxed);
    // SAFETY: `base + 0x4e9b640` is the queue mutex lock function.
    let lock_fn: extern "system" fn(usize) -> usize = unsafe { mem::transmute(base + 0x4E9_B640) };
    let resource = lock_fn(mutex);

    let waiting = LPT_PENDING_LEN.load(Ordering::Acquire);
    if waiting == 0 || base == 0 {
        return resource;
    }
    title_opt::bump_frame_epoch();
    let previous_pops = LPT_WAVE_POPS.swap(0, Ordering::AcqRel);
    let credit_tracking = CREDIT_HOOKS_READY.load(Ordering::Relaxed);
    let fast = fast_pop_enabled() && lpt_dynamic_pop_enabled();
    let workers = wave_workers(waiting, LPT_THREADS.load(Ordering::Relaxed));
    let (space_left, carried) = begin_wave_credits(
        &ACTIVE_DYN_HOISTED,
        &INITIAL_HOISTS,
        &WAVE_WORKERS,
        previous_pops,
        workers,
        credit_tracking,
    );
    if fast {
        SEGMENT_BOUND.store(0, Ordering::Relaxed);
    }

    let mode = lpt_mode();
    let a1_first = a1_first_enabled() && SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire);
    if mode != LptMode::Off && (space_left > 0 || a2_first_enabled() || a1_first) {
        // SAFETY: we exclusively hold `queue_mutex` and workers have not yet been woken.
        unsafe {
            let ring = (base + 0x9C3_BA30) as *mut usize;
            let write_index = ((base + 0x9C3_BE48) as *const u32).read_volatile() as usize;
            let read_index = ((base + 0x9C3_BE4C) as *const u32).read_volatile() as usize;
            let count = ((base + 0x9C3_BE50) as *const u32).read_volatile() as usize;

            if count > 1 && count <= 120 && (read_index + count) % 128 == write_index % 128 {
                let bounded = (0..count)
                    .take_while(|&index| ring.add((read_index + 1 + index) & 127).read() != 0)
                    .count();
                let pinned = carried.min(bounded);
                let read_index = read_index + pinned;
                let count = bounded - pinned;
                let mut tasks: [(usize, u32, u8); 128] = [(0, 0, 0); 128];
                let use_ema = matches!(mode, LptMode::Dynamic | LptMode::All);
                // `VELO_LPT_HOIST_DEP`:
                //   "0"/"off"  -> never hoist `dep_sem != 0` phases
                //   "cap6"     -> hoist ready `dep_sem != 0` phases but cap total hoisted
                //                 ahead of FIFO task[0] to 6 (keeping 2 workers draining FIFO!)
                //   "ready"    -> hoist all ready (`sem_val < 0`) `dep_sem != 0` phases
                static DEP_CFG: OnceLock<(bool, usize, &'static str)> = OnceLock::new();
                let &(allow_dep, cap_hoist, dep_mode_name) = DEP_CFG.get_or_init(|| {
                    let ascii_lowercase = env::var("VELO_LPT_HOIST_DEP")
                        .ok()
                        .unwrap_or_else(|| "cap6".to_string())
                        .trim()
                        .to_ascii_lowercase();
                    match ascii_lowercase.as_str() {
                        "0" | "off" | "false" | "no" => (false, 128, "off"),
                        "cap5" => (true, 5, "cap5"),
                        "cap7" => (true, 7, "cap7"),
                        "ready" => (true, 128, "ready"),
                        _ => (true, 6, "cap6"),
                    }
                });
                let limit = initial_hoist_limit(mode, cap_hoist, space_left);
                let mut dep_total = 0u32;
                let mut dep_ready = 0u32;
                let mut dep_neg = 0u32;
                let mut dep_zero = 0u32;
                let mut dep_pos = 0u32;
                for index in 0..count {
                    let pointer = ring.add((read_index + 1 + index) % 128).read();
                    let weight: u32 = if pointer != 0 {
                        let phase = (pointer as *const usize).read();
                        if phase != 0 {
                            let dep_sem = (phase as *const usize).read();
                            let is_ready = if dep_sem == 0 {
                                true
                            } else {
                                dep_total += 1;
                                let sem_value =
                                    (*(dep_sem as *const AtomicI32)).load(Ordering::Acquire);
                                if sem_value < 0 {
                                    dep_neg += 1;
                                    dep_ready += 1;
                                    allow_dep
                                } else if sem_value == 0 {
                                    dep_zero += 1;
                                    false
                                } else {
                                    dep_pos += 1;
                                    false
                                }
                            };
                            if is_ready {
                                let fn_pointer = ((phase + 0x08) as *const usize).read();
                                let pid = ((phase + 0x1C) as *const u32).read();
                                if phase == (&raw const P11_B_PHASE) as usize
                                    && !P11_READY_FAST.load(Ordering::Acquire)
                                {
                                    0
                                } else {
                                    let ema = if use_ema {
                                        let slot = lpt_ema_slot(phase, base, fn_pointer, pid);
                                        LPT_EMA_US[slot].load(Ordering::Relaxed)
                                    } else {
                                        0
                                    };
                                    if ema > 0 {
                                        ema
                                    } else if phase == (&raw const PART_A2_PHASE) as usize {
                                        6_000
                                    } else if phase == (&raw const PART_B_PHASE) as usize {
                                        if SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire) {
                                            7_500
                                        } else {
                                            22_500
                                        }
                                    } else if phase == (&raw const PART_C_PHASE) as usize {
                                        5_500
                                    } else if phase == (&raw const P11_B_PHASE) as usize {
                                        5_200
                                    } else {
                                        let fn_image_offset = fn_pointer.wrapping_sub(base);
                                        if fn_image_offset == 0x015b_4aa0
                                            && SPLIT_4WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire)
                                        {
                                            5_000
                                        } else if fn_image_offset == 0x015b_4aa0
                                            && SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire)
                                        {
                                            11_000
                                        } else if fn_image_offset == 0x0125_8ad0
                                            && P11_SPLIT_ACTIVE_THIS_FRAME.load(Ordering::Acquire)
                                        {
                                            4_800
                                        } else {
                                            u32::from(lpt_phase_weight(pid, fn_image_offset)) * 100
                                        }
                                    }
                                }
                            } else {
                                0
                            }
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    tasks[index] = (pointer, weight, index as u8);
                }
                static DEP_LOG_N: AtomicU64 = AtomicU64::new(0);
                if dep_total > 0 {
                    let n = DEP_LOG_N.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n == 5 || n == 200 || n == 2000 {
                        tracing::info!(
                            "subrender LPT dep_sem stats (wave {n}): count={count} dep_total={dep_total} neg={dep_neg} zero={dep_zero} pos={dep_pos} ready={dep_ready} p11_split={} mode={dep_mode_name} dyn_hoists={} unready_skips={}",
                            P11_SPLIT_ACTIVE_THIS_FRAME.load(Ordering::Relaxed),
                            DYN_HOIST_COUNT.load(Ordering::Relaxed),
                            DYN_UNREADY_SKIP.load(Ordering::Relaxed),
                        );
                    }
                }

                let mut output: [usize; 128] = [0; 128];
                let mut initial = 0;
                match mode {
                    LptMode::Off => {}
                    LptMode::Dynamic | LptMode::All => {
                        // Hoist heavy ready phases (>= 1.2 ms EMA) descending, optionally
                        // capped to `cap_hoist` ahead of FIFO task[0] so at least 2 workers
                        // always drain FIFO from t=0 (preventing any hidden FIFO dep stall).
                        const HEAVY_US: u32 = 1_200;
                        let mut heavy: [(usize, u32, u8); 128] = [(0, 0, 0); 128];
                        let mut heavy_n = 0usize;
                        for index in 0..count {
                            if tasks[index].1 >= HEAVY_US {
                                heavy[heavy_n] = tasks[index];
                                heavy_n += 1;
                            }
                        }
                        heavy[..heavy_n].sort_by(|first, second| {
                            second.1.cmp(&first.1).then_with(|| first.2.cmp(&second.2))
                        });
                        let take_n = heavy_n.min(limit);
                        initial = take_n;
                        let mut chosen = [false; 128];
                        let mut out_length = 0usize;
                        for index in 0..take_n {
                            chosen[heavy[index].2 as usize] = true;
                            output[out_length] = heavy[index].0;
                            out_length += 1;
                        }
                        for index in 0..count {
                            if !chosen[index] {
                                output[out_length] = tasks[index].0;
                                out_length += 1;
                            }
                        }
                    }
                    LptMode::TopN(_) => {
                        let mut chosen = [false; 128];
                        let mut out_length = 0usize;
                        for _ in 0..limit.min(count) {
                            let mut best_j: Option<usize> = None;
                            let mut best_w = 0u32;
                            for index in 0..count {
                                if !chosen[index] && tasks[index].1 > best_w {
                                    best_w = tasks[index].1;
                                    best_j = Some(index);
                                }
                            }
                            let Some(bj) = best_j else { break };
                            chosen[bj] = true;
                            output[out_length] = tasks[bj].0;
                            out_length += 1;
                        }
                        initial = out_length;
                        for index in 0..count {
                            if !chosen[index] {
                                output[out_length] = tasks[index].0;
                                out_length += 1;
                            }
                        }
                    }
                }

                if a2_first_enabled() && SPLIT_4WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire) {
                    let mut none = None;
                    let mut this_none = None;
                    for &(task, weight, _) in &tasks[..count] {
                        if weight == 0 {
                            continue;
                        }
                        let phase = (task as *const usize).read();
                        if phase == (&raw const PART_A2_PHASE) as usize {
                            none = Some(task);
                        } else if phase == (&raw const PART_B_PHASE) as usize {
                            this_none = Some(task);
                        }
                    }
                    if let (Some(a2), Some(second)) = (none, this_none) {
                        order_lighting_producer(&mut output[..count], a2, second);
                    }
                }
                if a1_first {
                    // Part A1 is the title's own `phase=1` task (`0x15b4aa0`); A2/B/C are ours.
                    let lighting = base + 0x015B_4AA0;
                    let a1 = tasks[..count]
                        .iter()
                        .map(|this_task| this_task.0)
                        .find(|&task| {
                            if task == 0 {
                                return false;
                            }
                            let phase = (task as *const usize).read();
                            phase != 0
                                && phase != (&raw const PART_A2_PHASE) as usize
                                && phase != (&raw const PART_B_PHASE) as usize
                                && phase != (&raw const PART_C_PHASE) as usize
                                && ((phase + 0x08) as *const usize).read() == lighting
                                && ((phase + 0x1C) as *const u32).read() == 1
                        });
                    if let Some(a1) = a1 {
                        order_lighting_first(&mut output[..count], a1);
                    }
                }
                grant_initial_credits(
                    &ACTIVE_DYN_HOISTED,
                    &INITIAL_HOISTS,
                    initial as u32,
                    credit_tracking,
                );

                for index in 0..count {
                    ring.add((read_index + 1 + index) % 128)
                        .write(output[index]);
                }
            }
        }
    }

    WakeAfterUnlock::current().at_lock(lpt_flush_pending_wakes);
    resource
}

fn unlock_wake_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VELO_SUBRENDER_UNLOCK_WAKE")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

#[derive(Clone, Copy)]
struct WakeAfterUnlock(bool);

impl WakeAfterUnlock {
    fn current() -> Self {
        Self(UNLOCK_WAKE_READY.load(Ordering::Acquire))
    }

    fn at_lock(self, flush: impl FnOnce()) {
        if !self.0 {
            flush();
        }
    }
}

fn release_then_flush<R>(release: impl FnOnce() -> R, flush: impl FnOnce()) -> R {
    let resource = release();
    flush();
    resource
}

extern "system" fn lpt_unlock_and_wake(mutex: usize) -> usize {
    let base = LPT_BASE.load(Ordering::Relaxed);
    let unlock_fn: extern "system" fn(usize) -> usize =
        unsafe { mem::transmute(base + 0x4E9_B630) };
    release_then_flush(|| unlock_fn(mutex), lpt_flush_pending_wakes)
}

/// Computes the ready status and EMA/seed weight (microseconds) for a queued phase object.
#[inline]
unsafe fn lpt_eval_phase(
    phase: usize,
    base: usize,
    use_ema: bool,
    weigh_blocked: bool,
) -> (bool, u32) {
    unsafe {
        if phase == 0 {
            return (true, 0);
        }
        let dep_sem = (phase as *const usize).read();
        let prepared = (if dep_sem == 0 {
            true
        } else {
            (*(dep_sem as *const AtomicI32)).load(Ordering::Acquire) < 0
        }) && (phase != (&raw const P11_B_PHASE) as usize
            || P11_READY_FAST.load(Ordering::Acquire));
        if !prepared && !weigh_blocked {
            return (false, 0);
        }
        let fn_pointer = ((phase + 0x08) as *const usize).read();
        let pid = ((phase + 0x1C) as *const u32).read();
        let ema = if use_ema {
            let slot = lpt_ema_slot(phase, base, fn_pointer, pid);
            LPT_EMA_US[slot].load(Ordering::Relaxed)
        } else {
            0
        };
        let w = if ema > 0 {
            ema
        } else if phase == (&raw const PART_A2_PHASE) as usize {
            6_000
        } else if phase == (&raw const PART_B_PHASE) as usize {
            if SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire) {
                7_500
            } else {
                22_500
            }
        } else if phase == (&raw const PART_C_PHASE) as usize {
            5_500
        } else if phase == (&raw const P11_B_PHASE) as usize {
            5_200
        } else {
            let fn_image_offset = fn_pointer.wrapping_sub(base);
            if fn_image_offset == 0x015b_4aa0
                && SPLIT_4WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire)
            {
                5_000
            } else if fn_image_offset == 0x015b_4aa0
                && SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire)
            {
                11_000
            } else if fn_image_offset == 0x0125_8ad0
                && P11_SPLIT_ACTIVE_THIS_FRAME.load(Ordering::Acquire)
            {
                4_800
            } else {
                u32::from(lpt_phase_weight(pid, fn_image_offset)) * 100
            }
        };
        (prepared, w)
    }
}

/// Replaces `0x43c42ac: call 0x4e9b640` (`lock(queue_mutex)` in the subrender worker pop loop).
/// While holding `queue_mutex`, if a heavy phase whose `dep_sem` was still unready at wave start
/// (e.g. RT BVH `phase=78`, `phase=67/69/76`, `phase=11`) has now become ready (`*dep_sem < 0`),
/// rotates it to the ring head so this worker pops it immediately instead of leaving it stranded
/// at the tail of FIFO. Keeps at least 2 of 8 workers draining strict FIFO (`ACTIVE_DYN_HOISTED < 6`)
/// and never swaps across a NULL wave sentinel.
extern "system" fn lpt_worker_lock_and_pick(mutex: usize) -> usize {
    let base = LPT_BASE.load(Ordering::Relaxed);
    // SAFETY: `base + 0x4e9b640` is the queue mutex lock function.
    let lock_fn: extern "system" fn(usize) -> usize = unsafe { mem::transmute(base + 0x4E9_B640) };
    let resource = lock_fn(mutex);

    if base == 0 || lpt_mode() == LptMode::Off || !CREDIT_HOOKS_READY.load(Ordering::Relaxed) {
        return resource;
    }

    // SAFETY: we exclusively hold `queue_mutex` right before `0x43c42b1` pops `ring[(read_idx + 1) % 128]`.
    unsafe {
        let total = ((base + 0x9C3_BE50) as *const u32).read_volatile() as usize;
        let fast = fast_pop_enabled();
        if total == 0 {
            return resource;
        }
        let read_index = ((base + 0x9C3_BE4C) as *const u32).read_volatile() as usize;
        let ring = (base + 0x9C3_BA30) as *mut usize;
        let slot0 = (read_index + 1) & 127;
        let head_pointer = ring.add(slot0).read();
        if head_pointer == 0 {
            return resource;
        }

        let pop_index = LPT_WAVE_POPS.fetch_add(1, Ordering::Relaxed);
        match pop_credit(
            pop_index,
            INITIAL_HOISTS.load(Ordering::Relaxed),
            WAVE_WORKERS.load(Ordering::Relaxed),
            ACTIVE_DYN_HOISTED.load(Ordering::Acquire),
            total,
        ) {
            PopCredit::InheritInitial => {
                TLS_DYN_HOISTED.with(|c| c.set(true));
                return resource;
            }
            PopCredit::Fifo => return resource,
            PopCredit::MayHoist if !lpt_dynamic_pop_enabled() => return resource,
            PopCredit::MayHoist => {}
        }

        const DYN_HEAVY_US: u32 = 3_000;
        let use_ema = matches!(lpt_mode(), LptMode::Dynamic | LptMode::All);
        let head_phase = (head_pointer as *const usize).read();
        let revision = WEIGHT_REVISION.load(Ordering::Acquire);
        let (head_ready, head_w) = lpt_eval_phase(head_phase, base, use_ema, fast);
        let favor_a2 = a2_first_enabled() && SPLIT_4WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire);
        let a2 = (&raw const PART_A2_PHASE) as usize;
        let b = (&raw const PART_B_PHASE) as usize;
        let write_index = ((base + 0x9C3_BE48) as *const u32).read_volatile() as u64 & 127;
        let timestamp = (revision / EMA_WRITE_DONE) << 7 | write_index;
        let stable_bound = fast && revision.is_multiple_of(EMA_WRITE_DONE) && timestamp < (1 << 34);
        if stable_bound
            && head_ready
            && !favor_a2
            && let Some(bound) =
                segment_prefix_bound(SEGMENT_BOUND.load(Ordering::Relaxed), timestamp, slot0)
            && (bound < DYN_HEAVY_US || bound <= head_w)
            && revision == WEIGHT_REVISION.load(Ordering::Acquire)
        {
            return resource;
        }

        let mut best_j = 0usize;
        let mut best_w = 0u32;
        let mut bound = 0u32;
        let mut segment_end = (slot0 + total) & 127;
        let (mut a2_pick, mut b_pick) = (None, None);
        for index in 1..total {
            let pointer = ring.add((read_index + 1 + index) & 127).read();
            if pointer == 0 {
                segment_end = (slot0 + index) & 127;
                break;
            }
            let phase = (pointer as *const usize).read();
            let (prepared, w) = lpt_eval_phase(phase, base, use_ema, fast);
            bound = bound.max(w);
            if prepared {
                if favor_a2 {
                    if phase == a2 {
                        a2_pick = Some((index, w));
                    }
                    if phase == b {
                        b_pick = Some(index);
                    }
                }
                if w > best_w {
                    best_w = w;
                    best_j = index;
                }
            }
        }
        if stable_bound
            && revision == WEIGHT_REVISION.load(Ordering::Acquire)
            && let Ok(bound) = u16::try_from(bound)
        {
            // A later pop must still be inside the same scanned segment.
            let packed = timestamp << 30
                | (slot0 as u64) << 23
                | (segment_end as u64) << 16
                | u64::from(bound);
            SEGMENT_BOUND.store(packed, Ordering::Relaxed);
        }

        let mut prioritize_producer = false;
        if let Some((a2_j, a2_w)) = a2_pick {
            prioritize_producer = head_ready && head_phase == b;
            if prioritize_producer || b_pick == Some(best_j) {
                best_j = a2_j;
                if prioritize_producer {
                    best_w = a2_w;
                }
            }
        } else if favor_a2 && head_ready && head_phase == a2 && b_pick == Some(best_j) {
            return resource;
        }
        let should_hoist = best_j > 0
            && (prioritize_producer || !head_ready || (best_w >= DYN_HEAVY_US && best_w > head_w));
        if should_hoist {
            let best_pointer = ring.add((read_index + 1 + best_j) & 127).read();
            // Rotate ring[0..=best_j] right by 1 so all remaining tasks preserve exact FIFO order.
            for index in (1..=best_j).rev() {
                let source = (read_index + 1 + index - 1) & 127;
                let target = (read_index + 1 + index) & 127;
                ring.add(target).write(ring.add(source).read());
            }
            ring.add(slot0).write(best_pointer);
            ACTIVE_DYN_HOISTED.fetch_add(1, Ordering::AcqRel);
            TLS_DYN_HOISTED.with(|c| c.set(true));
            if !head_ready {
                DYN_UNREADY_SKIP.fetch_add(1, Ordering::Relaxed);
            } else {
                DYN_HOIST_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    resource
}

fn lighting_boost_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VELO_LIGHTING_BOOST")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

fn boost_priority() -> i32 {
    use windows_sys::Win32::System::Threading::{
        THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL,
    };
    static PRIORITY: OnceLock<i32> = OnceLock::new();
    *PRIORITY.get_or_init(|| {
        let capped = boost_capped(env::var("VELO_BOOST_CAP").ok().as_deref());
        tracing::info!(
            "perf: lighting/RT phase boost priority capped at HIGHEST (VELO_BOOST_CAP) on={capped}"
        );
        if capped {
            THREAD_PRIORITY_HIGHEST
        } else {
            THREAD_PRIORITY_TIME_CRITICAL
        }
    })
}

fn boost_capped(raw: Option<&str>) -> bool {
    !matches!(raw.map(str::trim), Some("0" | "false" | "off" | "no"))
}

/// Pure opt-in parser for `VELO_P11_SPLIT` (default OFF; opt-in via `1`/`true`/`on`/`yes`).
fn parse_split_opt_in(contents: Option<&str>) -> bool {
    match contents.map(str::trim) {
        Some(v) => matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"),
        None => false,
    }
}

/// Pure parser for `VELO_LIGHTING_SPLIT` (default ON; `0`/`false`/`off`/`no` disables).
/// 4-way frames order Part A1 first and hold Part C at `0x15b63b4` until Part A1 ends
/// (PR #245), eliminating the sand shadow-mask dropout while preserving the kill-switch.
fn parse_lighting_split(contents: Option<&str>) -> bool {
    parse_default_on_switch(contents)
}

fn lighting_split_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_lighting_split(env::var("VELO_LIGHTING_SPLIT").ok().as_deref()))
}

fn lighting_split_3way_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        lighting_split_enabled()
            && !matches!(
                std::env::var("VELO_LIGHTING_SPLIT_3WAY")
                    .ok()
                    .as_deref()
                    .map(str::trim),
                Some("0" | "false" | "off" | "no")
            )
    })
}

fn lighting_split_4way_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        lighting_split_3way_enabled()
            && !matches!(
                std::env::var("VELO_LIGHTING_SPLIT_4WAY")
                    .ok()
                    .as_deref()
                    .map(str::trim),
                Some("0" | "false" | "off" | "no")
            )
    })
}

fn rt_phase_boost_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !matches!(
            std::env::var("VELO_RT_PHASE_BOOST").ok().as_deref().map(str::trim),
            Some("0" | "false" | "off" | "no")
        );
        tracing::info!("perf: critical-path priority boost + heap-pass deferral for RT phase=78 (VELO_RT_PHASE_BOOST) on={on}");
        on
    })
}

/// Pure parser for `VELO_P11_SPLIT`.
///
/// Defaults OFF (opt-in via `1`/`true`/`on`/`yes`): splitting `phase=11`
/// (`0x1258ad0`) lets `P11-B` (`0x6d..0x6f`) skip 21 markers (`0x58..0x6c`) on
/// a separate worker `gctx`/TLS while executing concurrently with `P11-A`
/// (signaled at entry before `0x58..0x6c` runs), causing sky black-spec/block
/// corruption with DLSS RR + upscaling on RTX 50-series GPUs.
fn parse_p11_split(contents: Option<&str>) -> bool {
    parse_split_opt_in(contents)
}

fn p11_split_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_p11_split(env::var("VELO_P11_SPLIT").ok().as_deref()))
}

fn parity_phase_id() -> u32 {
    static PID: OnceLock<u32> = OnceLock::new();
    *PID.get_or_init(|| {
        env::var("VELO_PARITY_PHASE")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .unwrap_or(1)
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ThreeWaySync {
    None,
    Past46,
    Past47,
    Full,
}

fn lighting_3way_sync() -> ThreeWaySync {
    static MODE: OnceLock<ThreeWaySync> = OnceLock::new();
    *MODE.get_or_init(|| match env::var("VELO_LIGHTING_3WAY_SYNC") {
        Ok(value) => match value.trim().to_ascii_lowercase().as_str() {
            "none" | "0" | "off" => ThreeWaySync::None,
            "past46" | "46" => ThreeWaySync::Past46,
            "past47" | "47" => ThreeWaySync::Past47,
            "full" | "all" => ThreeWaySync::Full,
            _ => ThreeWaySync::None,
        },
        Err(_) => ThreeWaySync::None,
    })
}

fn lighting_prof_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("VELO_LIGHTING_PROF")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("1" | "true" | "on" | "yes")
        )
    })
}

// ============================================================================
// Target #4 — Parallel Split of Lighting Phase (`phase=1`, `0x15b4aa0`/`0x15b4ab0`)
// ============================================================================
// Splits `0x15b4ab0` at the exact RT-depth=0, crossing-branches=0 boundary
// before Marker `0x49` (`0x15b5c3c`):
//   - Part A (`0x3e..0x48`): executes Prolog, Markers `0x3e..0x48`, signals
//     `PAST_46` at `0x47` (`0x15b58ae`) and `PART_A_DONE` at `0x49` (`0x15b5c66`),
//     then jumps directly to Epilog (`0x15b6d84`).
//   - Part B (`0x49..0x53`): injected right after Part A in `run_phases`'s list
//     so the guest engine's own `subrender_exec_task` allocates adjacent GPU command lists
//     in exact submission order (`task[k]` then `task[k+1]`) with native
//     `title_tex_track` cross-list barrier resolution. Executes Prolog, binds
//     per-thread `gctx` globals (`0x50ccb70`, `0x1d9c50`, `0x1d9cf0`), sets
//     `rdi = rbx`, jumps to `0x15b5c3c`, runs `0x49..0x4b` concurrently with
//     Part A, waits for `PAST_46` before `49b` (`0x15b6207`) and `PART_A_DONE`
//     before `0x4e` (`0x15b644a`), then completes `0x4e..0x53` + Epilog.

#[repr(C, align(64))]
struct RagePhase {
    dep_sem: usize,  // +0x00
    fn_ptr: usize,   // +0x08
    this_ptr: usize, // +0x10
    arg_u32: u32,    // +0x18
    phase_id: u32,   // +0x1C
    _pad: [u64; 4],  // +0x20..+0x40
}

static mut PART_A2_PHASE: RagePhase = RagePhase {
    dep_sem: 0,
    fn_ptr: 0,
    this_ptr: 0,
    arg_u32: 0,
    phase_id: 1,
    _pad: [0; 4],
};

static mut PART_B_PHASE: RagePhase = RagePhase {
    dep_sem: 0,
    fn_ptr: 0,
    this_ptr: 0,
    arg_u32: 0,
    phase_id: 1,
    _pad: [0; 4],
};

static mut PART_C_PHASE: RagePhase = RagePhase {
    dep_sem: 0,
    fn_ptr: 0,
    this_ptr: 0,
    arg_u32: 0,
    phase_id: 1,
    _pad: [0; 4],
};

static mut P11_B_PHASE: RagePhase = RagePhase {
    dep_sem: 0,
    fn_ptr: 0,
    this_ptr: 0,
    arg_u32: 0,
    phase_id: 0x0B,
    _pad: [0; 4],
};

static SPLIT_INSTALLED: AtomicBool = AtomicBool::new(false);
static SPLIT_3WAY_INSTALLED: AtomicBool = AtomicBool::new(false);
static SPLIT_4WAY_INSTALLED: AtomicBool = AtomicBool::new(false);
static SPLIT_ACTIVE_THIS_FRAME: AtomicBool = AtomicBool::new(false);
static SPLIT_3WAY_ACTIVE_THIS_FRAME: AtomicBool = AtomicBool::new(false);
static SPLIT_4WAY_ACTIVE_THIS_FRAME: AtomicBool = AtomicBool::new(false);
static P11_SPLIT_INSTALLED: AtomicBool = AtomicBool::new(false);
static P11_SPLIT_ACTIVE_THIS_FRAME: AtomicBool = AtomicBool::new(false);
static P11_EPOCH: AtomicU64 = AtomicU64::new(0);
static P11_READY_FAST: AtomicBool = AtomicBool::new(true);
static P11_SYNC: (std::sync::Mutex<(u64, bool)>, std::sync::Condvar) =
    (std::sync::Mutex::new((0, true)), std::sync::Condvar::new());
static P11_PROF_FRAMES: AtomicU64 = AtomicU64::new(0);
static P11_PROF_A_US: AtomicU64 = AtomicU64::new(0);
static P11_PROF_B_US: AtomicU64 = AtomicU64::new(0);
static SPLIT_EPOCH: AtomicU64 = AtomicU64::new(0);
static PAST_46_FAST: AtomicBool = AtomicBool::new(true);
static PAST_47_FAST: AtomicBool = AtomicBool::new(true);
static PART_A_DONE_FAST: AtomicBool = AtomicBool::new(true);
static PART_B_DONE_FAST: AtomicBool = AtomicBool::new(true);
// 4-way: Part A1 of this frame has not ended yet. Mirror of `!LIGHT_SYNC.0.5`, written under `LIGHT_SYNC.0`'s lock.
static PART_A1_PENDING: AtomicBool = AtomicBool::new(false);
// (epoch, past_46, past_47, part_a_done, part_b_done, part_a1_done)
static LIGHT_SYNC: (
    std::sync::Mutex<(u64, bool, bool, bool, bool, bool)>,
    std::sync::Condvar,
) = (
    std::sync::Mutex::new((0, true, true, true, true, true)),
    std::sync::Condvar::new(),
);

static ORIG_FREE_PHASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_MARKER_369A50: AtomicUsize = AtomicUsize::new(0);
static TITLE_TLS_INDEX: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
static LIGHT_MARKER_TARGET: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
static LIGHT_5120_TARGET: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
static LIGHT_63B4_TARGET: AtomicUsize = AtomicUsize::new(0);

// Lightweight optional profiler counters (`VELO_LIGHTING_PROF=1`)
static LIGHT_PROF_FRAMES: AtomicU64 = AtomicU64::new(0);
static LIGHT_PROF_A_US: AtomicU64 = AtomicU64::new(0);
static LIGHT_PROF_A2_US: AtomicU64 = AtomicU64::new(0);
static LIGHT_PROF_B_US: AtomicU64 = AtomicU64::new(0);
static LIGHT_PROF_C_US: AtomicU64 = AtomicU64::new(0);
static LIGHT_PROF_B_WAIT_US: AtomicU64 = AtomicU64::new(0);
static LIGHT_PROF_C_WAIT_US: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// 0 = normal/unsplit, 1 = Part A / A1, 2 = Part B, 3 = Part C, 4 = Part A2 (4-way)
    static TLS_LIGHT_ROLE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static TLS_LIGHT_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// 0 = normal/unsplit, 1 = P11 Part A (0x58..0x6c), 2 = P11 Part B (0x6d..0x6f)
    static TLS_P11_ROLE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

#[inline]
fn lighting_split_installed() -> bool {
    SPLIT_INSTALLED.load(Ordering::Acquire)
}

#[inline]
fn p11_split_installed() -> bool {
    P11_SPLIT_INSTALLED.load(Ordering::Acquire)
}

#[inline]
fn light_prof_now_us() -> u64 {
    static T0: OnceLock<std::time::Instant> = OnceLock::new();
    T0.get_or_init(std::time::Instant::now)
        .elapsed()
        .as_micros() as u64
}

#[inline]
unsafe fn read_tls_base() -> usize {
    let index = TITLE_TLS_INDEX.load(Ordering::Relaxed);
    let table: *const usize;
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) table, options(nostack, readonly, preserves_flags));
        *table.add(index)
    }
}

fn light_sync_reset(four_way: bool) -> u64 {
    let mut g = LIGHT_SYNC
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    g.0 = g.0.wrapping_add(1);
    g.1 = false;
    g.2 = false;
    g.3 = false;
    g.4 = false;
    g.5 = !four_way;
    let epoch = g.0;
    SPLIT_EPOCH.store(epoch, Ordering::Release);
    PAST_46_FAST.store(false, Ordering::Release);
    PAST_47_FAST.store(false, Ordering::Release);
    PART_A_DONE_FAST.store(false, Ordering::Release);
    PART_B_DONE_FAST.store(false, Ordering::Release);
    PART_A1_PENDING.store(four_way, Ordering::Release);
    // Any waiter left from an earlier frame sees the new epoch immediately.
    LIGHT_SYNC.1.notify_all();
    epoch
}

/// Releases all lighting-split waiters when `run_phases` returns (safety net for
/// any abnormal exit path where a producer task never ran). Fast no-op in the
/// normal case where every producer already signaled.
fn light_sync_release_all() {
    if !PART_A1_PENDING.load(Ordering::Acquire)
        && PART_A_DONE_FAST.load(Ordering::Acquire)
        && PART_B_DONE_FAST.load(Ordering::Acquire)
    {
        return;
    }
    let mut g = LIGHT_SYNC
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    g.1 = true;
    g.2 = true;
    g.3 = true;
    g.4 = true;
    g.5 = true;
    PAST_46_FAST.store(true, Ordering::Release);
    PAST_47_FAST.store(true, Ordering::Release);
    PART_A_DONE_FAST.store(true, Ordering::Release);
    PART_B_DONE_FAST.store(true, Ordering::Release);
    PART_A1_PENDING.store(false, Ordering::Release);
    LIGHT_SYNC.1.notify_all();
}

/// Part A1 of a 4-way frame has ended (at `0x15b5120`, or its task returned by any
/// path): releases a Part C that waits for it ([`light_wait_part_a1`]).
fn light_signal_part_a1_done() {
    if !PART_A1_PENDING.load(Ordering::Acquire) {
        return;
    }
    let mut g = LIGHT_SYNC
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    g.5 = true;
    PART_A1_PENDING.store(false, Ordering::Release);
    LIGHT_SYNC.1.notify_all();
}

/// Waits until Part A1 of this 4-way frame has ended. Returns at once in a 2-way or
/// 3-way frame, and when the frame's epoch has passed.
fn light_wait_part_a1() {
    if !PART_A1_PENDING.load(Ordering::Acquire) {
        return;
    }
    let my_epoch = TLS_LIGHT_EPOCH.with(|c| c.get());
    let t0 = if lighting_prof_enabled() {
        light_prof_now_us()
    } else {
        0
    };
    let mut g = LIGHT_SYNC
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    while g.0 == my_epoch && !g.5 {
        g = LIGHT_SYNC
            .1
            .wait(g)
            .unwrap_or_else(|error| error.into_inner());
    }
    drop(g);
    if t0 != 0 {
        LIGHT_PROF_C_WAIT_US.fetch_add(light_prof_now_us().saturating_sub(t0), Ordering::Relaxed);
    }
}

fn light_signal_past_46() {
    if PAST_46_FAST.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut g = LIGHT_SYNC
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    g.1 = true;
    LIGHT_SYNC.1.notify_all();
}

fn light_signal_past_47() {
    PAST_46_FAST.store(true, Ordering::Release);
    if PAST_47_FAST.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut g = LIGHT_SYNC
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    g.1 = true;
    g.2 = true;
    LIGHT_SYNC.1.notify_all();
}

fn light_signal_part_a_done() {
    PAST_46_FAST.store(true, Ordering::Release);
    PAST_47_FAST.store(true, Ordering::Release);
    if PART_A_DONE_FAST.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut g = LIGHT_SYNC
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    g.1 = true;
    g.2 = true;
    g.3 = true;
    LIGHT_SYNC.1.notify_all();
}

fn light_signal_part_b_done() {
    if PART_B_DONE_FAST.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut g = LIGHT_SYNC
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    g.4 = true;
    LIGHT_SYNC.1.notify_all();
}

fn light_wait_past_46() {
    if PAST_46_FAST.load(Ordering::Acquire) {
        return;
    }
    let my_epoch = TLS_LIGHT_EPOCH.with(|c| c.get());
    let prof = lighting_prof_enabled();
    let phase_log = phase::enabled();
    let time_wait = prof || phase_log || a2_first_enabled();
    let begin = time_wait.then(light_prof_now_us);
    let mut g = LIGHT_SYNC
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    while g.0 == my_epoch && !g.1 {
        g = LIGHT_SYNC
            .1
            .wait(g)
            .unwrap_or_else(|error| error.into_inner());
    }
    drop(g);
    if let Some(begin) = begin {
        let elapsed = light_prof_now_us().saturating_sub(begin);
        TLS_B_BLOCKED_US.with(|wait| wait.set(wait.get().saturating_add(elapsed)));
        if prof {
            LIGHT_PROF_B_WAIT_US.fetch_add(elapsed, Ordering::Relaxed);
        }
        if phase_log {
            phase::subrender_role_wait(elapsed);
        }
    }
}

fn light_wait_part_c() {
    let chosen_mode = lighting_3way_sync();
    if chosen_mode == ThreeWaySync::None {
        return;
    }
    let t0 = if lighting_prof_enabled() {
        light_prof_now_us()
    } else {
        0
    };
    let ready_fast = || match chosen_mode {
        ThreeWaySync::None => true,
        ThreeWaySync::Past46 => PAST_46_FAST.load(Ordering::Acquire),
        ThreeWaySync::Past47 => PAST_47_FAST.load(Ordering::Acquire),
        ThreeWaySync::Full => {
            PART_A_DONE_FAST.load(Ordering::Acquire) && PART_B_DONE_FAST.load(Ordering::Acquire)
        }
    };
    if !ready_fast() {
        let my_epoch = TLS_LIGHT_EPOCH.with(|c| c.get());
        let mut g = LIGHT_SYNC
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while g.0 == my_epoch
            && !match chosen_mode {
                ThreeWaySync::None => true,
                ThreeWaySync::Past46 => g.1,
                ThreeWaySync::Past47 => g.2,
                ThreeWaySync::Full => g.3 && g.4,
            }
        {
            g = LIGHT_SYNC
                .1
                .wait(g)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
    if t0 != 0 {
        LIGHT_PROF_C_WAIT_US.fetch_add(light_prof_now_us().saturating_sub(t0), Ordering::Relaxed);
    }
}

fn light_wait_at_4e(role: u8) {
    if role != 2 {
        return;
    }
    let t0 = if lighting_prof_enabled() {
        light_prof_now_us()
    } else {
        0
    };
    if !PART_A_DONE_FAST.load(Ordering::Acquire) {
        let my_epoch = TLS_LIGHT_EPOCH.with(|c| c.get());
        let mut g = LIGHT_SYNC
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while g.0 == my_epoch && !g.3 {
            g = LIGHT_SYNC
                .1
                .wait(g)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
    if t0 != 0 {
        LIGHT_PROF_B_WAIT_US.fetch_add(light_prof_now_us().saturating_sub(t0), Ordering::Relaxed);
    }
}

// The render thread publishes one predicate for each injected A2 task.
static PART_A2_DIL: AtomicBool = AtomicBool::new(false);

/// Retail reads these two fields from a single lighting-state pointer at
/// 0x15b4dd8. Capture them before the render phase fan-out while the title's
/// lighting state is live. A2 can run before A1, so it cannot borrow A1's registers.
unsafe fn lighting_dil_snapshot(current_state: *const *const u8) -> Option<bool> {
    // SAFETY: this build's lighting-state pointer is in the mapped title data.
    let volatile = unsafe { current_state.read_volatile() };
    if volatile.is_null() {
        return None;
    }
    // SAFETY: the title initializes this object before it queues lighting and
    // tears it down after the render phases drain. These are aligned retail fields.
    let (shadow_state, lights) = unsafe {
        (
            volatile.add(0x248).cast::<u64>().read_volatile(),
            volatile.add(8).cast::<u32>().read_volatile(),
        )
    };
    Some(shadow_state != 0 && lights != 0)
}

static PART_A2_CALLS: AtomicU64 = AtomicU64::new(0);
static PART_B_CALLS: AtomicU64 = AtomicU64::new(0);
static PART_C_CALLS: AtomicU64 = AtomicU64::new(0);
static P11_B_CALLS: AtomicU64 = AtomicU64::new(0);

/// Entry point of the injected Part A2 `RagePhase` (4-way lighting): invokes
/// `0x15b4ab0` directly so Prolog runs on Part A2's worker thread and
/// `velo_light_at_3f` redirects to `0x15b5120` (after depth copy + `UnlockRT`).
#[inline(never)]
extern "system" fn lighting_part_a2_entry(this_pointer: usize, argument_u32: u32) -> u64 {
    PART_A2_CALLS.fetch_add(1, Ordering::Relaxed);
    let base = LPT_BASE.load(Ordering::Relaxed);
    let content: extern "system" fn(usize, u32) -> u64 =
        unsafe { mem::transmute(base + 0x015B_4AB0) };
    content(this_pointer, argument_u32)
}

/// Entry point of the injected Part B `RagePhase`: invokes `0x15b4ab0` directly
/// so Prolog runs on Part B's worker thread and `velo_light_at_3f` redirects to
/// `0x15b5c3c` (`Marker 0x49`). Distinct static counter prevents `/OPT:ICF`
/// folding with `lighting_part_c_entry`.
#[inline(never)]
extern "system" fn lighting_part_b_entry(this_pointer: usize, argument_u32: u32) -> u64 {
    PART_B_CALLS.fetch_add(1, Ordering::Relaxed);
    let base = LPT_BASE.load(Ordering::Relaxed);
    let content: extern "system" fn(usize, u32) -> u64 =
        unsafe { mem::transmute(base + 0x015B_4AB0) };
    content(this_pointer, argument_u32)
}

/// Entry point of the injected Part C `RagePhase`: invokes `0x15b4ab0` directly
/// so Prolog runs on Part C's worker thread and `velo_light_at_3f` redirects to
/// `0x15b63ab` (`LockRT(1)` + `Marker 0x4e..0x53`).
#[inline(never)]
extern "system" fn lighting_part_c_entry(this_pointer: usize, argument_u32: u32) -> u64 {
    PART_C_CALLS.fetch_add(1, Ordering::Relaxed);
    let base = LPT_BASE.load(Ordering::Relaxed);
    let content: extern "system" fn(usize, u32) -> u64 =
        unsafe { mem::transmute(base + 0x015B_4AB0) };
    content(this_pointer, argument_u32)
}

/// Entry point of the injected `phase=11` Part B `RagePhase`: invokes `0x1258ae0`
/// directly so Prolog runs on Part B's worker thread and `velo_p11_at_58`
/// redirects to `0x12590b2` (`Marker 0x6d..0x6f` + Epilog).
#[inline(never)]
extern "system" fn p11_part_b_entry(this_pointer: usize, argument_u32: u32) -> u64 {
    P11_B_CALLS.fetch_add(1, Ordering::Relaxed);
    let base = LPT_BASE.load(Ordering::Relaxed);
    let content: extern "system" fn(usize, u32) -> u64 =
        unsafe { mem::transmute(base + 0x0125_8AE0) };
    content(this_pointer, argument_u32)
}

/// Detour of `0x4ea5b20(mgr, phase)` (returns a completed `RagePhase` to the
/// title's intrusive free list). Prevents our static injected phases from ever
/// entering the title's pool while still clearing `tls[0x10e8] = 0`.
extern "system" fn safe_free_phase(mgr: usize, phase: usize) -> u64 {
    if phase == (&raw const PART_A2_PHASE) as usize
        || phase == (&raw const PART_B_PHASE) as usize
        || phase == (&raw const PART_C_PHASE) as usize
        || phase == (&raw const P11_B_PHASE) as usize
    {
        // SAFETY: matches `0x4ea5b43: mov qword ptr [rax + 0x10e8], 0`.
        unsafe {
            let tls = read_tls_base();
            *((tls + 0x10E8) as *mut usize) = 0;
        }
        return 0;
    }
    let initial: extern "system" fn(usize, usize) -> u64 =
        unsafe { mem::transmute(ORIG_FREE_PHASE.load(Ordering::Acquire)) };
    initial(mgr, phase)
}

/// Scans `run_phases(list)`'s 128-entry ring buffer and inserts Lighting split
/// phases (`&PART_A2_PHASE`, `&PART_B_PHASE`, `&PART_C_PHASE`) immediately
/// after `phase=1` (`0x15b4aa0`, `dep_sem == 0`, parallel flag set).
/// Returns `(split_active, three_way_active, four_way_active)`.
fn inject_lighting_split(list: usize, base: usize) -> (bool, bool, bool) {
    if list == 0 || !lighting_split_enabled() {
        return (false, false, false);
    }
    let want_3way = SPLIT_3WAY_INSTALLED.load(Ordering::Acquire) && lighting_split_3way_enabled();
    let want_4way =
        want_3way && SPLIT_4WAY_INSTALLED.load(Ordering::Acquire) && lighting_split_4way_enabled();
    let maximum_added = if want_4way {
        3usize
    } else if want_3way {
        2usize
    } else {
        1usize
    };
    // SAFETY: called on the single Render thread at entry of `run_phases(list)`
    // before `run_phases` pops from the ring buffer.
    unsafe {
        let entries = (list + 0x50) as *mut usize;
        let write_pointer = (list + 0x450) as *mut u32;
        let read_index = *((list + 0x454) as *const u32) as usize;
        let count_pointer = (list + 0x458) as *mut u32;
        let write_index = write_pointer.read() as usize;
        let total = count_pointer.read() as usize;

        if total < 4
            || total + maximum_added > 121
            || (read_index + total) % 128 != write_index % 128
        {
            return (false, false, false);
        }
        let flag_bits = *((list + 0x530) as *const usize);
        if flag_bits == 0 || *((flag_bits + 4) as *const u32) == 0x8000_0000 {
            return (false, false, false);
        }

        let target_fn = base + 0x015B_4AA0;
        let part_a2_address = (&raw mut PART_A2_PHASE) as usize;
        let part_b_address = (&raw mut PART_B_PHASE) as usize;
        let part_c_address = (&raw mut PART_C_PHASE) as usize;
        let mut found_j: Option<usize> = None;
        for index in 0..total {
            let slot = (read_index + 1 + index) % 128;
            let phase = entries.add(slot).read();
            if phase == 0
                || phase == part_a2_address
                || phase == part_b_address
                || phase == part_c_address
            {
                continue;
            }
            let dep_sem = (phase as *const usize).read();
            let fn_pointer = ((phase + 0x08) as *const usize).read();
            let phase_id = ((phase + 0x1C) as *const u32).read();
            if dep_sem == 0 && fn_pointer == target_fn && phase_id == 1 {
                found_j = Some(index);
                break;
            }
        }
        let Some(lj) = found_j else {
            return (false, false, false);
        };

        let source_phase = entries.add((read_index + 1 + lj) % 128).read();
        let source_this = ((source_phase + 0x10) as *const usize).read();
        let source_argument = ((source_phase + 0x18) as *const u32).read();

        let a2_dil = if want_4way {
            lighting_dil_snapshot((base + 0x08FD_C570) as *const *const u8)
        } else {
            None
        };
        let want_4way = a2_dil.is_some();
        let add_n = if want_4way {
            3
        } else if want_3way {
            2
        } else {
            1
        };
        if let Some(dil) = a2_dil {
            PART_A2_DIL.store(dil, Ordering::Release);
            PART_A2_PHASE.dep_sem = 0;
            PART_A2_PHASE.fn_ptr = lighting_part_a2_entry as *const () as usize;
            PART_A2_PHASE.this_ptr = source_this;
            PART_A2_PHASE.arg_u32 = source_argument;
            PART_A2_PHASE.phase_id = 1;
        }

        PART_B_PHASE.dep_sem = 0;
        PART_B_PHASE.fn_ptr = lighting_part_b_entry as *const () as usize;
        PART_B_PHASE.this_ptr = source_this;
        PART_B_PHASE.arg_u32 = source_argument;
        PART_B_PHASE.phase_id = 1;

        if want_3way {
            PART_C_PHASE.dep_sem = 0;
            PART_C_PHASE.fn_ptr = lighting_part_c_entry as *const () as usize;
            PART_C_PHASE.this_ptr = source_this;
            PART_C_PHASE.arg_u32 = source_argument;
            PART_C_PHASE.phase_id = 1;
        }

        for index in (lj + 1..total).rev() {
            let origin = (read_index + 1 + index) % 128;
            let destination = (read_index + 1 + index + add_n) % 128;
            entries.add(destination).write(entries.add(origin).read());
        }
        if want_4way {
            entries
                .add((read_index + 1 + lj + 1) % 128)
                .write(part_a2_address);
            entries
                .add((read_index + 1 + lj + 2) % 128)
                .write(part_b_address);
            entries
                .add((read_index + 1 + lj + 3) % 128)
                .write(part_c_address);
        } else {
            entries
                .add((read_index + 1 + lj + 1) % 128)
                .write(part_b_address);
            if want_3way {
                entries
                    .add((read_index + 1 + lj + 2) % 128)
                    .write(part_c_address);
            }
        }
        write_pointer.write(((write_index + add_n) % 128) as u32);
        count_pointer.write((total + add_n) as u32);

        light_sync_reset(want_3way);
        (true, want_3way, want_4way)
    }
}

fn p11_sync_reset(already_ready: bool) {
    let mut g = P11_SYNC.0.lock().unwrap_or_else(|error| error.into_inner());
    g.0 = g.0.wrapping_add(1);
    g.1 = already_ready;
    P11_EPOCH.store(g.0, Ordering::Release);
    P11_READY_FAST.store(already_ready, Ordering::Release);
}

fn p11_signal_ready() {
    if P11_READY_FAST.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut g = P11_SYNC.0.lock().unwrap_or_else(|error| error.into_inner());
    g.1 = true;
    P11_SYNC.1.notify_all();
}

fn p11_wait_ready() {
    if P11_READY_FAST.load(Ordering::Acquire) {
        return;
    }
    let my_epoch = P11_EPOCH.load(Ordering::Acquire);
    let mut g = P11_SYNC.0.lock().unwrap_or_else(|error| error.into_inner());
    while g.0 == my_epoch && !g.1 {
        g = P11_SYNC
            .1
            .wait(g)
            .unwrap_or_else(|error| error.into_inner());
    }
}

/// Scans `run_phases(list)`'s 128-entry ring buffer and inserts `&P11_B_PHASE`
/// immediately after `phase=11` (`0x1258ad0`, parallel flag set) so the guest engine
/// submits `P11-A` (`0x58..0x6c`) and `P11-B` (`0x6d..0x6f`) as adjacent GPU
/// command lists with native `title_tex_track` barriers. When `phase=11` has a
/// non-null `dep_sem`, `P11-A` keeps it and signals `P11_READY` immediately
/// upon passing the semaphore wait (`lpt_exec_task` entry), while `P11-B`
/// waits on `P11_READY` if `dep_sem` wasn't already signaled.
fn inject_p11_split(list: usize, base: usize) -> bool {
    if list == 0 || !p11_split_enabled() {
        return false;
    }
    // SAFETY: called on the single Render thread at entry of `run_phases(list)`.
    unsafe {
        let entries = (list + 0x50) as *mut usize;
        let write_pointer = (list + 0x450) as *mut u32;
        let read_index = *((list + 0x454) as *const u32) as usize;
        let count_pointer = (list + 0x458) as *mut u32;
        let write_index = write_pointer.read() as usize;
        let total = count_pointer.read() as usize;

        if total < 4 || total + 1 > 121 || (read_index + total) % 128 != write_index % 128 {
            return false;
        }
        let flag_bits = *((list + 0x530) as *const usize);
        if flag_bits == 0 || *((flag_bits + 0x0B * 4) as *const u32) == 0x8000_0000 {
            return false;
        }

        let target_fn = base + 0x0125_8AD0;
        let p11_b_address = (&raw mut P11_B_PHASE) as usize;
        let mut found_j: Option<usize> = None;
        for index in 0..total {
            let slot = (read_index + 1 + index) % 128;
            let phase = entries.add(slot).read();
            if phase == 0 || phase == p11_b_address {
                continue;
            }
            let fn_pointer = ((phase + 0x08) as *const usize).read();
            let phase_id = ((phase + 0x1C) as *const u32).read();
            if fn_pointer == target_fn && phase_id == 0x0B {
                found_j = Some(index);
                break;
            }
        }
        let Some(pj) = found_j else {
            return false;
        };

        let source_phase = entries.add((read_index + 1 + pj) % 128).read();
        let source_dep_sem = (source_phase as *const usize).read();
        let source_this = ((source_phase + 0x10) as *const usize).read();
        let source_argument = ((source_phase + 0x18) as *const u32).read();
        let already_ready = if source_dep_sem == 0 {
            true
        } else {
            (*(source_dep_sem as *const AtomicI32)).load(Ordering::Acquire) < 0
        };

        P11_B_PHASE.dep_sem = 0;
        P11_B_PHASE.fn_ptr = p11_part_b_entry as *const () as usize;
        P11_B_PHASE.this_ptr = source_this;
        P11_B_PHASE.arg_u32 = source_argument;
        P11_B_PHASE.phase_id = 0x0B;

        for index in (pj + 1..total).rev() {
            let origin = (read_index + 1 + index) % 128;
            let destination = (read_index + 1 + index + 1) % 128;
            entries.add(destination).write(entries.add(origin).read());
        }
        entries
            .add((read_index + 1 + pj + 1) % 128)
            .write(p11_b_address);
        write_pointer.write(((write_index + 1) % 128) as u32);
        count_pointer.write((total + 1) as u32);
        p11_sync_reset(already_ready);
        true
    }
}

/// Binds a static global CBV (`base + cbv_rva`) into `gctx + 0x5540` under the
/// engine's global var ID at `base + id_rva`, matching `0x3574440` / `0x1d9c50`.
#[inline]
unsafe fn bind_static_cbv(
    base: usize,
    gctx: usize,
    id_image_offset: usize,
    cbv_image_offset: usize,
) {
    unsafe {
        let identifier = *((base + id_image_offset) as *const u16) as u32;
        if identifier == 0 {
            return;
        }
        let slot = (identifier >> 2) as usize;
        let cbv = (base + cbv_image_offset) as u64;
        let cell = (gctx + 0x5540 + slot * 8) as *mut u64;
        if cell.read() != cbv {
            cell.write(cbv);
            let is_dirty = (gctx + 0x20) as *mut u64;
            is_dirty.write(is_dirty.read() | (0x1000u64 << (identifier & 3)));
            let notify: extern "system" fn(usize, u32, u32) = mem::transmute(base + 0x04DA_8E20);
            notify(gctx, identifier, 0);
            *((gctx + 0x70C0 + slot * 2) as *mut u16) = 0;
        }
    }
}

/// Called by `velo_light_at_3f` (`0x15b4b71`). For Part A2 (`role == 4`),
/// Part B (`role == 2`), or Part C (`role == 3`), binds the pure per-thread
/// `gctx` deferred lighting globals and returns the target address. The out
/// byte supplies either A2's retail DIL or the marker for B/C's full pointer.
extern "C" fn on_light_at_3f(redirect_dil: &mut u8) -> usize {
    let role = TLS_LIGHT_ROLE.with(|c| c.get());
    if role != 2 && role != 3 && role != 4 {
        return 0;
    }
    let base = LPT_BASE.load(Ordering::Relaxed);
    // SAFETY: called on Part A2/B/C's subrender worker after Prolog initialized TLS
    // and `gctx`; these helpers are verified pure per-thread `gctx` bindings
    // with zero draws and zero shared global writes.
    unsafe {
        let tls = read_tls_base();
        let gctx = *((tls + 0x12A8) as *const usize);
        // Depth copy (`0x11018c0`) is executed by Part A1 on GPU before Part A2/B/C submits.
        *((tls + 0x973) as *mut u8) = 1;
        *((tls + 0x974) as *mut u32) = 0;
        if role != 4 {
            // Stochastic RT Reflections per-thread TLS state set by Part A2 (`0x15b5723` ->
            // `0x358f5a0(0)` and `0x15b5728` -> `0x3598ef0`) and read by Part B & C.
            *((tls + 0x9A0) as *mut u32) = 0;
            *((tls + 0x9A4) as *mut u8) = 1;
            *((tls + 0x9A5) as *mut u8) = 0;
        }

        let bind_gbuffers: extern "system" fn(usize) = mem::transmute(base + 0x050D_0D10);
        if gctx != 0 {
            bind_gbuffers(gctx);
            bind_static_cbv(base, gctx, 0x0876_A790, 0x0876_A750);
            bind_static_cbv(base, gctx, 0x0876_F2E0, 0x0876_F2A0);
        }
        if role != 4 {
            let bind_depth_srv: extern "system" fn() = mem::transmute(base + 0x050C_CB70);
            let bind_cbv_1: extern "system" fn() = mem::transmute(base + 0x001D_9C50);
            let bind_cbv_2: extern "system" fn() = mem::transmute(base + 0x001D_9CF0);
            let bind_gi_cbv: extern "system" fn() = mem::transmute(base + 0x0357_4440);
            bind_depth_srv();
            bind_cbv_1();
            bind_cbv_2();
            bind_gi_cbv();
            if role == 3 && gctx != 0 {
                rebind_deferred_mirror_cbvs(base, gctx);
            }
        }
    }
    *redirect_dil = if role == 4 {
        u8::from(PART_A2_DIL.load(Ordering::Acquire))
    } else {
        2
    };
    match role {
        4 => base + 0x015B_5120,
        3 => base + 0x015B_63AB,
        _ => base + 0x015B_5C3C,
    }
}

/// Called by `velo_light_at_5120` (`0x15b5120: call 0x50ccb70`, right after
/// depth copy + `UnlockRT(0x4fa7ab0)`, at exact RT-depth=0, crossing=0).
/// In 4-way split mode, Part A1 (`role == 1`) jumps directly to Epilog.
extern "C" fn on_light_at_5120() -> usize {
    let is_4way = SPLIT_4WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire);
    if !is_4way && !SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire) {
        return 0;
    }
    if TLS_LIGHT_ROLE.with(|c| c.get()) == 1 {
        light_signal_part_a1_done();
        if is_4way {
            return LPT_BASE.load(Ordering::Relaxed) + 0x015B_6D84;
        }
    }
    0
}

/// Called by `velo_light_at_49` (`0x15b5c66`). For Part A (`role == 1` in 2/3-way)
/// or Part A2 (`role == 4` in 4-way), signals `PART_A_DONE` and returns Epilog.
extern "C" fn on_light_at_49() -> usize {
    let role = TLS_LIGHT_ROLE.with(|c| c.get());
    if role != 1 && role != 4 {
        return 0;
    }
    light_signal_part_a_done();
    LPT_BASE.load(Ordering::Relaxed) + 0x015B_6D84
}

/// Called by `velo_p11_at_58` (`0x1258b62: call 0x369a50`, Marker `0x58`).
/// For P11 Part B (`role == 2`), binds the per-worker viewport (`0x5003ee0`)
/// and depth/color global (`0x50cc3c0(0)`), then jumps to `0x12590b2` (`0x6d`).
extern "C" fn on_p11_at_58(this_pointer: usize) -> usize {
    if TLS_P11_ROLE.with(|c| c.get()) != 2 {
        return 0;
    }
    let base = LPT_BASE.load(Ordering::Relaxed);
    // SAFETY: called on P11 Part B's worker after Prolog set `r15 = tls+0x12a8`,
    // `rsi = gctx`, `rdi = this_ptr`. Replays the exact per-worker viewport and
    // global binding active at `0x12590b2`.
    unsafe {
        let tls = read_tls_base();
        let gctx = *((tls + 0x12A8) as *const usize);
        let worker_index = *((tls + 0x1294) as *const u8) as usize;
        let vp_pointer = this_pointer + 0x7C0 + worker_index * 0x730;
        let set_vp: extern "system" fn(usize) = mem::transmute(base + 0x0500_3EE0);
        let bind_g0: extern "system" fn(u32) = mem::transmute(base + 0x050C_C3C0);
        let bind_gbuffers: extern "system" fn(usize) = mem::transmute(base + 0x050D_0D10);
        let bind_depth_srv: extern "system" fn() = mem::transmute(base + 0x050C_CB70);
        let bind_cbv_1: extern "system" fn() = mem::transmute(base + 0x001D_9C50);
        let bind_cbv_2: extern "system" fn() = mem::transmute(base + 0x001D_9CF0);
        let bind_gi_cbv: extern "system" fn() = mem::transmute(base + 0x0357_4440);
        if gctx != 0 {
            bind_gbuffers(gctx);
            bind_static_cbv(base, gctx, 0x0876_A790, 0x0876_A750);
            bind_static_cbv(base, gctx, 0x0876_F2E0, 0x0876_F2A0);
        }
        set_vp(vp_pointer);
        bind_g0(0);
        bind_depth_srv();
        bind_cbv_1();
        bind_cbv_2();
        bind_gi_cbv();
    }
    base + 0x0125_90B2
}

/// Called by `velo_p11_at_6d` (`0x12590ba: call 0x369a50`, Marker `0x6d`).
/// For P11 Part A (`role == 1`), returns Epilog (`0x1259375`).
extern "C" fn on_p11_at_6d() -> usize {
    if TLS_P11_ROLE.with(|c| c.get()) == 1 {
        return LPT_BASE.load(Ordering::Relaxed) + 0x0125_9375;
    }
    0
}

/// Called by `velo_light_at_63b4` (`0x15b63b4: call 0x52d22e0`, right before
/// `LockRT(1)` + `Marker 0x4e..0x53`, at exact RT-depth=0).
/// - In 3-way split mode, Part B (`role == 2`) signals `PART_B_DONE` and jumps
///   directly to Epilog (`0x15b6d84`).
/// - Part C (`role == 3`) waits for Part A1's end in a 4-way frame
///   (`VELO_LIGHTING_4WAY_C_AFTER_A1`), then for the configured sync point, before
///   calling `0x52d22e0` (`LockRT(1)`) and executing `0x4e..0x53`.
extern "C" fn on_light_at_63b4() -> usize {
    if !SPLIT_3WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire) {
        return 0;
    }
    let role = TLS_LIGHT_ROLE.with(|c| c.get());
    if role == 2 {
        light_signal_part_b_done();
        return LPT_BASE.load(Ordering::Relaxed) + 0x015B_6D84;
    }
    if role == 3 {
        if c_after_a1_enabled() {
            light_wait_part_a1();
        }
        light_wait_part_c();
    }
    0
}

/// Replaces `0x15b58ae: call 0x369a50` (`Marker 0x47`). Part A / A2 signals `PAST_46`.
extern "system" fn light_at_47(context: usize, marker_id: u32) -> u64 {
    let role = TLS_LIGHT_ROLE.with(|c| c.get());
    if role == 1 || role == 4 {
        light_signal_past_46();
    }
    let transmute_result: extern "system" fn(usize, u32) -> u64 =
        unsafe { mem::transmute(LIGHT_MARKER_TARGET.load(Ordering::Relaxed)) };
    transmute_result(context, marker_id)
}

/// Replaces `0x15b5c14: call 0x369a50` (`Marker 0x48`). Part A / A2 signals `PAST_47`.
extern "system" fn light_at_48(context: usize, marker_id: u32) -> u64 {
    let role = TLS_LIGHT_ROLE.with(|c| c.get());
    if role == 1 || role == 4 {
        light_signal_past_47();
    }
    let transmute_result: extern "system" fn(usize, u32) -> u64 =
        unsafe { mem::transmute(LIGHT_MARKER_TARGET.load(Ordering::Relaxed)) };
    transmute_result(context, marker_id)
}

#[repr(C, align(16))]
struct DeferredMirrorConstants<T>(T);

fn deferred_mirror_flags(value: u32) -> DeferredMirrorConstants<[u32; 4]> {
    DeferredMirrorConstants([value, 0, 0, 0])
}

fn deferred_mirror_blend(
    [s0, s1, s2, s3, s6]: [f32; 5],
    dt: f32,
    mut get_tau: impl FnMut() -> f32,
    expf: impl Fn(f32) -> f32,
) -> DeferredMirrorConstants<[f32; 12]> {
    let s4 = expf(-dt / get_tau());
    let s5 = expf(dt / (get_tau() * -0.5));
    DeferredMirrorConstants([s0, s1, s2, s3, s6, 0.0, 0.0, 0.0, s4, s5, 0.0, 0.0])
}

unsafe fn rebind_deferred_mirror_state(base: usize) {
    unsafe {
        let tls = read_tls_base();
        let gctx = *((tls + 0x12A8) as *const usize);
        if gctx == 0 {
            return;
        }

        let bind_uav: extern "system" fn(usize, u8) = mem::transmute(base + 0x0202_E7D0);
        bind_uav(gctx, 0);
        rebind_deferred_mirror_cbvs(base, gctx);
    }
}

unsafe fn rebind_deferred_mirror_cbvs(base: usize, gctx: usize) {
    unsafe {
        let upload_cbv: extern "system" fn(usize, u32, *const u8, usize) -> usize =
            mem::transmute(base + 0x04E3_D460);
        let notify_cbv: extern "system" fn(usize, u32, usize) = mem::transmute(base + 0x04DA_8E20);
        let bind_cbv = |identifier: u16, payload: *const u8, length: usize| {
            let target = upload_cbv(gctx, u32::from(identifier), payload, length);
            notify_cbv(gctx, u32::from(identifier), target);
            *((gctx + 0x70C0 + usize::from(identifier >> 2) * 2) as *mut u16) = 0;
        };

        let id0 = *((base + 0x0765_8A00) as *const u16);
        if id0 != 0 {
            let flag_bits = deferred_mirror_flags(*((base + 0x0765_8974) as *const u32));
            bind_cbv(id0, flag_bits.0.as_ptr().cast(), size_of_val(&flag_bits));
        }

        let id2 = *((base + 0x0765_8A02) as *const u16);
        if id2 != 0 {
            let get_weights: extern "system" fn() -> *const f32 =
                mem::transmute(base + 0x025E_85C0);
            let get_tau: extern "system" fn() -> f32 = mem::transmute(base + 0x025E_6980);
            let title_expf: extern "system" fn(f32) -> f32 = mem::transmute(base + 0x05F4_0780);
            let weights = get_weights().cast::<[f32; 5]>();
            let dt = *((base + 0x0A94_3794) as *const f32);
            let blend = deferred_mirror_blend(*weights, dt, || get_tau(), |x| title_expf(x));
            bind_cbv(id2, blend.0.as_ptr().cast(), size_of_val(&blend));
        }
    }
}

/// Replaces `0x15b6207: call 0x3298510` (`49b`). Part B waits for `PAST_46`
/// before `0x25eed00` could touch ping-pong history `0x076b9000`.
extern "system" fn light_at_49b(
    number: usize,
    this_number: usize,
    inner_number: usize,
    d: usize,
) -> u64 {
    let part_b = TLS_LIGHT_ROLE.with(|cell| cell.get()) == 2;
    if part_b {
        light_wait_past_46();
    }
    let base = LPT_BASE.load(Ordering::Relaxed);
    let transmute_result: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { mem::transmute(base + 0x0329_8510) };
    let result = transmute_result(number, this_number, inner_number, d);
    if part_b {
        unsafe { rebind_deferred_mirror_state(base) };
    }
    result
}

/// Replaces `0x15b644a: call 0x369a50` (`Marker 0x4e`). In 2-way mode, Part B
/// waits for `PART_A_DONE`; in 3-way mode, Part C syncs at `0x15b63b4` via
/// `VELO_LIGHTING_3WAY_SYNC` (default `none`).
extern "system" fn light_at_4e(context: usize, marker_id: u32) -> u64 {
    let role = TLS_LIGHT_ROLE.with(|c| c.get());
    if role == 2 || role == 3 {
        light_wait_at_4e(role);
    }
    let transmute_result: extern "system" fn(usize, u32) -> u64 =
        unsafe { mem::transmute(LIGHT_MARKER_TARGET.load(Ordering::Relaxed)) };
    transmute_result(context, marker_id)
}

/// Optional detour on `0x369a50` installed ONLY when `VELO_LIGHTING_PARITY` is
/// enabled, so every recorded draw/dispatch carries its exact lighting marker ID.
extern "system" fn light_parity_marker(context: usize, marker_id: u32) -> u64 {
    phase::parity_set_marker(marker_id as u8);
    let initial: extern "system" fn(usize, u32) -> u64 =
        unsafe { mem::transmute(ORIG_MARKER_369A50.load(Ordering::Acquire)) };
    initial(context, marker_id)
}

unsafe extern "C" {
    fn velo_light_at_3f();
    fn velo_light_at_5120();
    fn velo_light_at_49();
    fn velo_light_at_63b4();
    fn velo_p11_at_58();
    fn velo_p11_at_6d();
}

// A2 resumes before retail restores all of RDI at 0x15b59ed. B/C resume
// after that instruction and still need this_ptr. R11 is volatile at the call.
macro_rules! light_redirect_rdi {
    () => {
        "
        cmp r11b, 2
        je 8f
        mov dil, r11b
        jmp 9f
    8:
        mov rdi, rbx
    9:
        "
    };
}

std::arch::global_asm!(
    "
    .globl velo_light_at_3f
velo_light_at_3f:
    push rcx
    push rdx
    sub rsp, 0x28
    lea rcx, [rsp + 0x20]
    call {on_3f}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {marker_target}]
    jmp rax
1:
    mov r11b, byte ptr [rsp + 0x20]
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    ",
    light_redirect_rdi!(),
    "
    jmp rax

    .globl velo_light_at_5120
velo_light_at_5120:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_5120}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {target_5120}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax

    .globl velo_light_at_49
velo_light_at_49:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_49}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {marker_target}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax

    .globl velo_light_at_63b4
velo_light_at_63b4:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_63b4}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {target_63b4}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax

    .globl velo_p11_at_58
velo_p11_at_58:
    push rcx
    push rdx
    sub rsp, 0x28
    mov rcx, rdi
    call {on_p11_58}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {marker_target}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax

    .globl velo_p11_at_6d
velo_p11_at_6d:
    push rcx
    push rdx
    sub rsp, 0x28
    call {on_p11_6d}
    test rax, rax
    jnz 1f
    add rsp, 0x28
    pop rdx
    pop rcx
    mov rax, [rip + {marker_target}]
    jmp rax
1:
    add rsp, 0x28
    pop rdx
    pop rcx
    add rsp, 8
    jmp rax
    ",
    on_3f = sym on_light_at_3f,
    on_5120 = sym on_light_at_5120,
    on_49 = sym on_light_at_49,
    on_63b4 = sym on_light_at_63b4,
    on_p11_58 = sym on_p11_at_58,
    on_p11_6d = sym on_p11_at_6d,
    marker_target = sym LIGHT_MARKER_TARGET,
    target_5120 = sym LIGHT_5120_TARGET,
    target_63b4 = sym LIGHT_63B4_TARGET,
);

/// RAII safety net for a lighting-split task inside `lpt_exec_task`: guarantees that
/// whether Part A/A1/A2 or Part B exits normally, early-returns before its hook site,
/// or unwinds, all downstream waiters are unblocked and TLS role state is reset.
struct LightingExitGuard {
    light_kind: u8,
    is_4way: bool,
    parity_phase_1: bool,
}

impl Drop for LightingExitGuard {
    fn drop(&mut self) {
        if self.light_kind == 1 {
            // Always release Part C waiting on A1 in both 3-way fallback and 4-way frames,
            // even if Part A/A1 returns early before reaching `0x15b5120`.
            light_signal_part_a1_done();
            if !self.is_4way {
                light_signal_part_a_done();
            }
        } else if self.light_kind == 5 {
            light_signal_part_a_done();
        } else if self.light_kind == 2 {
            light_signal_part_b_done();
        }
        TLS_LIGHT_ROLE.with(|c| c.set(0));
        if self.parity_phase_1 {
            phase::parity_set_role(0, 0);
        }
    }
}

/// Replaces `0x43c430f: call 0x43c4370` in the subrender worker loop so the
/// critical-path lighting phase (`Part A1/A2/B/C`) defers the ~3 ms
/// once-per-frame `heap_buffers` sweep, runs at `TIME_CRITICAL`, tracks split
/// roles / parity / profiling cleanly, and feeds the live dynamic EMA LPT table.
extern "system" fn lpt_exec_task(task: usize, gctx: usize, async_context: usize) -> u64 {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority,
    };
    const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;
    let base = LPT_BASE.load(Ordering::Relaxed);
    // light_kind: 0 = normal, 1 = Part A / A1, 2 = Part B, 3 = Part C, 4 = Lighting unsplit, 5 = Part A2 (4-way)
    // p11_kind:   0 = normal, 1 = P11 Part A, 2 = P11 Part B, 3 = P11 unsplit
    let mut light_kind: u8 = 0;
    let mut p11_kind: u8 = 0;
    let mut is_rt_bvh = false;
    let mut ema_slot: Option<usize> = None;
    if task != 0 && base != 0 {
        // SAFETY: `task` is a live record in `[0x9c3be60..]`; `[task]` is the phase object.
        unsafe {
            let phase = (task as *const usize).read();
            if phase != 0 {
                let fn_pointer = ((phase + 0x08) as *const usize).read();
                let pid = ((phase + 0x1C) as *const u32).read();
                ema_slot = Some(lpt_ema_slot(phase, base, fn_pointer, pid));
                if phase == (&raw const PART_A2_PHASE) as usize {
                    light_kind = 5;
                } else if phase == (&raw const PART_B_PHASE) as usize {
                    light_kind = 2;
                } else if phase == (&raw const PART_C_PHASE) as usize {
                    light_kind = 3;
                } else if phase == (&raw const P11_B_PHASE) as usize {
                    p11_kind = 2;
                } else {
                    let fn_image_offset = fn_pointer.wrapping_sub(base);
                    if fn_image_offset == 0x015B_4AA0 {
                        light_kind = if SPLIT_ACTIVE_THIS_FRAME.load(Ordering::Acquire) {
                            1
                        } else {
                            4
                        };
                    } else if fn_image_offset == 0x0125_8AD0 {
                        p11_kind = if P11_SPLIT_ACTIVE_THIS_FRAME.load(Ordering::Acquire) {
                            1
                        } else {
                            3
                        };
                    } else if pid == 0x4E && fn_image_offset == 0x0093_CD10 {
                        is_rt_bvh = true;
                    }
                }
            }
        }
    }
    let is_lighting = light_kind != 0;
    let rt_boost = is_rt_bvh && rt_phase_boost_enabled();
    let is_4way = SPLIT_4WAY_ACTIVE_THIS_FRAME.load(Ordering::Acquire);
    let previous_priority = if is_lighting || rt_boost {
        velo_hle::set_defer_heap_pass(true);
        if rt_boost || (lighting_boost_enabled() && light_kind != 3) {
            // SAFETY: Win32 pseudo-handle for current thread.
            unsafe {
                let h = GetCurrentThread();
                let previous = GetThreadPriority(h);
                let target = boost_priority();
                if previous != THREAD_PRIORITY_ERROR_RETURN && previous < target {
                    SetThreadPriority(h, target);
                    Some(previous)
                } else {
                    None
                }
            }
        } else {
            None
        }
    } else {
        None
    };

    let lighting_guard = if is_lighting {
        let tls_role = match light_kind {
            1 => 1,
            2 => 2,
            3 => 3,
            5 => 4,
            _ => 0,
        };
        TLS_LIGHT_ROLE.with(|c| c.set(tls_role));
        TLS_LIGHT_EPOCH.with(|c| c.set(SPLIT_EPOCH.load(Ordering::Acquire)));
        let parity_phase_1 = parity_phase_id() == 1;
        if parity_phase_1 {
            let (parity_role, parity_start_marker) = if is_4way {
                match light_kind {
                    5 => (2, 0x46),
                    2 => (3, 0x49),
                    3 => (4, 0x49),
                    _ => (1, 0x3e),
                }
            } else {
                match light_kind {
                    2 => (2, 0x49),
                    3 => (3, 0x49),
                    _ => (1, 0x3e),
                }
            };
            phase::parity_set_role(parity_role, parity_start_marker);
        }
        Some(LightingExitGuard {
            light_kind,
            is_4way,
            parity_phase_1,
        })
    } else {
        None
    };
    if !is_lighting && p11_kind != 0 {
        if p11_kind == 1 {
            // `subrender_exec_task` runs right after `0x43c42f1` cleared `dep_sem`.
            p11_signal_ready();
        } else if p11_kind == 2 {
            p11_wait_ready();
        }
        let p11_role = if p11_kind == 1 || p11_kind == 2 {
            p11_kind
        } else {
            0
        };
        TLS_P11_ROLE.with(|c| c.set(p11_role));
        if parity_phase_id() == 11 {
            let (pr, pm) = if p11_kind == 2 { (2, 0x6d) } else { (1, 0x58) };
            phase::parity_set_role(pr, pm);
        }
    }

    let track_ema = ema_slot.is_some() && matches!(lpt_mode(), LptMode::Dynamic | LptMode::All);
    let t0 = if track_ema || (is_lighting && lighting_prof_enabled()) {
        light_prof_now_us()
    } else {
        0
    };

    let phase_log = phase::enabled();
    if phase_log {
        use velo_core::phase::SubrenderRole;
        let role = match (light_kind, p11_kind) {
            (1, _) if is_4way => SubrenderRole::A1,
            (1, _) => SubrenderRole::A,
            (5, _) => SubrenderRole::A2,
            (2, _) => SubrenderRole::B,
            (3, _) => SubrenderRole::C,
            (_, 1) => SubrenderRole::P11A,
            (_, 2) => SubrenderRole::P11B,
            _ => SubrenderRole::None,
        };
        phase::set_subrender_role(role);
    }
    if light_kind == 2 {
        TLS_B_BLOCKED_US.with(|wait| wait.set(0));
    }

    // SAFETY: `base + 0x43c4370` is `subrender_exec_task`.
    let exec: extern "system" fn(usize, usize, usize) -> u64 =
        unsafe { mem::transmute(base + 0x43C_4370) };
    let resource = exec(task, gctx, async_context);
    // Unblock waiters and clear TLS immediately upon return (also runs on unwind).
    drop(lighting_guard);

    let dt = if t0 != 0 {
        light_prof_now_us().saturating_sub(t0)
    } else {
        0
    };
    if phase_log {
        phase::set_subrender_role(velo_core::phase::SubrenderRole::None);
    }
    if track_ema {
        if let Some(slot) = ema_slot {
            let elapsed = if is_4way && light_kind == 2 && a2_first_enabled() {
                dt.saturating_sub(TLS_B_BLOCKED_US.with(Cell::get))
            } else {
                dt
            };
            lpt_ema_update(slot, elapsed.min(u64::from(u32::MAX)) as u32);
        }
    }

    if is_lighting {
        if lighting_prof_enabled() && dt >= 1000 {
            if light_kind == 5 {
                LIGHT_PROF_A2_US.fetch_add(dt, Ordering::Relaxed);
            } else if light_kind == 2 {
                LIGHT_PROF_B_US.fetch_add(dt, Ordering::Relaxed);
            } else if light_kind == 3 {
                LIGHT_PROF_C_US.fetch_add(dt, Ordering::Relaxed);
            } else {
                LIGHT_PROF_A_US.fetch_add(dt, Ordering::Relaxed);
                let fr = LIGHT_PROF_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
                if fr % 120 == 0 {
                    let a_ms = LIGHT_PROF_A_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                    let a2_ms = LIGHT_PROF_A2_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                    let b_ms = LIGHT_PROF_B_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                    let c_ms = LIGHT_PROF_C_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                    let wb_ms = LIGHT_PROF_B_WAIT_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                    let wc_ms = LIGHT_PROF_C_WAIT_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                    tracing::info!(
                        "LIGHTING_SPLIT_PROF (120fr): partA1={a_ms:.2}ms partA2={a2_ms:.2}ms partB={b_ms:.2}ms(wait={wb_ms:.2}ms) partC={c_ms:.2}ms(wait4e={wc_ms:.2}ms)"
                    );
                }
            }
        }

        if let Some(previous) = previous_priority {
            // SAFETY: restore original subrender worker priority.
            unsafe {
                SetThreadPriority(GetCurrentThread(), previous);
            }
        }
        velo_hle::set_defer_heap_pass(false);
    } else if rt_boost {
        if let Some(previous) = previous_priority {
            // SAFETY: restore original subrender worker priority.
            unsafe {
                SetThreadPriority(GetCurrentThread(), previous);
            }
        }
        velo_hle::set_defer_heap_pass(false);
    } else if p11_kind != 0 {
        if p11_kind == 1 {
            p11_signal_ready();
        }
        TLS_P11_ROLE.with(|c| c.set(0));
        if parity_phase_id() == 11 {
            phase::parity_set_role(0, 0);
        }
        if lighting_prof_enabled() && dt >= 500 {
            if p11_kind == 2 {
                P11_PROF_B_US.fetch_add(dt, Ordering::Relaxed);
            } else {
                P11_PROF_A_US.fetch_add(dt, Ordering::Relaxed);
                let fr = P11_PROF_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
                if fr % 120 == 0 {
                    let a_ms = P11_PROF_A_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                    let b_ms = P11_PROF_B_US.swap(0, Ordering::Relaxed) as f64 / 120_000.0;
                    tracing::info!("P11_SPLIT_PROF (120fr): p11A={a_ms:.2}ms p11B={b_ms:.2}ms");
                }
            }
        }
    }
    if TLS_DYN_HOISTED.with(|c| c.replace(false)) {
        release_credit(&ACTIVE_DYN_HOISTED);
    }
    resource
}

fn install_lpt_scheduler(this_subrender: &Subrender, base: usize, threads: usize) {
    if this_subrender.run_phases != 0x43C_38A0 {
        return;
    }
    LPT_THREADS.store(threads as u32, Ordering::Relaxed);
    phase::parity_init();
    LPT_BASE.store(base, Ordering::Release);
    if let Some(tls_index) = velo_loader::title_tls_index() {
        TITLE_TLS_INDEX.store(tls_index as usize, Ordering::Release);
    }
    LIGHT_MARKER_TARGET.store(base + 0x0036_9A50, Ordering::Release);
    LIGHT_5120_TARGET.store(base + 0x050C_CB70, Ordering::Release);
    LIGHT_63B4_TARGET.store(base + 0x052D_22E0, Ordering::Release);

    const WAKE_OLD: [u8; 5] = [0xE8, 0xB1, 0x18, 0xC4, 0xFB];
    const LOCK_OLD: [u8; 5] = [0xE8, 0xFA, 0x7A, 0xAD, 0x00];
    const POP_LOCK_OLD: [u8; 5] = [0xE8, 0x8F, 0x73, 0xAD, 0x00];
    const EXEC_OLD: [u8; 5] = [0xE8, 0x5C, 0x00, 0x00, 0x00];
    // SAFETY: exact 5-byte `call rel32` sites verified in `run_phases` (`0x43c38a0`)
    // and worker loop (`0x43c4140`) before any title thread runs.
    unsafe {
        if let Err(e) = velo_loader::call_site(
            base + 0x43C_3B41,
            &LOCK_OLD,
            lpt_lock_and_wake as *const () as usize,
        ) {
            tracing::warn!("subrender LPT: lock hook not placed: {e}");
            return;
        }
        if let Err(e) = velo_loader::call_site(
            base + 0x43C_407A,
            &WAKE_OLD,
            lpt_defer_wake as *const () as usize,
        ) {
            tracing::warn!("subrender LPT: wake hook not placed: {e}");
            return;
        }
        if unlock_wake_enabled() {
            const UNLOCK_OLD: [u8; 5] = [0xE8, 0x95, 0x7A, 0xAD, 0x00];
            const UNLOCK_FULL_OLD: [u8; 5] = [0xE8, 0x23, 0x7A, 0xAD, 0x00];
            let unlock = velo_loader::call_site(
                base + 0x43C_3B96,
                &UNLOCK_OLD,
                lpt_unlock_and_wake as *const () as usize,
            );
            let unlock_full = velo_loader::call_site(
                base + 0x43C_3C08,
                &UNLOCK_FULL_OLD,
                lpt_unlock_and_wake as *const () as usize,
            );
            let prepared = unlock.is_ok() && unlock_full.is_ok();
            UNLOCK_WAKE_READY.store(prepared, Ordering::Release);
            if prepared {
                tracing::info!(
                    "subrender LPT: worker wakes fire after queue_mutex unlock (VELO_SUBRENDER_UNLOCK_WAKE=1)"
                );
            } else {
                tracing::warn!(
                    "subrender LPT: unlock hooks not placed ({unlock:?}, {unlock_full:?}); wakes stay under queue_mutex"
                );
            }
        } else {
            tracing::info!(
                "subrender LPT: worker wakes fire under queue_mutex (VELO_SUBRENDER_UNLOCK_WAKE=0)"
            );
        }
        let pop = velo_loader::call_site(
            base + 0x43C_42AC,
            &POP_LOCK_OLD,
            lpt_worker_lock_and_pick as *const () as usize,
        );
        let exec = velo_loader::call_site(
            base + 0x43C_430F,
            &EXEC_OLD,
            lpt_exec_task as *const () as usize,
        );
        CREDIT_HOOKS_READY.store(pop.is_ok() && exec.is_ok(), Ordering::Release);
        if let Err(e) = pop {
            tracing::warn!("subrender LPT: worker pop-lock hook not placed: {e}");
        }
        if let Err(e) = exec {
            tracing::warn!("subrender LPT: exec hook not placed: {e}");
        }

        if phase::parity_active() {
            if let Err(e) = velo_loader::detour_found(
                base + 0x0036_9A50,
                base + 0x0036_9A79,
                light_parity_marker as *const () as usize,
                &ORIG_MARKER_369A50,
            ) {
                tracing::warn!("lighting parity: marker hook not placed: {e}");
            } else {
                tracing::info!(
                    "lighting parity: marker hook installed (phase={})",
                    parity_phase_id()
                );
            }
        }

        let need_free_hook = (lighting_split_enabled() || p11_split_enabled())
            && RUN_PHASES.load(Ordering::Acquire) != 0;
        let free_ok = if need_free_hook {
            velo_loader::detour_found(
                base + 0x04EA_5B20,
                base + 0x04EA_5B74,
                safe_free_phase as *const () as usize,
                &ORIG_FREE_PHASE,
            )
        } else {
            Ok(())
        };

        if lighting_split_enabled() && RUN_PHASES.load(Ordering::Acquire) != 0 {
            const AT_3F_OLD: [u8; 5] = [0xE8, 0xDA, 0x4E, 0xDB, 0xFE];
            const AT_5120_OLD: [u8; 5] = [0xE8, 0x4B, 0x7A, 0xB1, 0x03];
            const AT_47_OLD: [u8; 5] = [0xE8, 0x9D, 0x41, 0xDB, 0xFE];
            const AT_48_OLD: [u8; 5] = [0xE8, 0x37, 0x3E, 0xDB, 0xFE];
            const AT_49_OLD: [u8; 5] = [0xE8, 0xE5, 0x3D, 0xDB, 0xFE];
            const AT_49B_OLD: [u8; 5] = [0xE8, 0x04, 0x23, 0xCE, 0x01];
            const AT_63B4_OLD: [u8; 5] = [0xE8, 0x27, 0xBF, 0xD1, 0x03];
            const AT_4E_OLD: [u8; 5] = [0xE8, 0x01, 0x36, 0xDB, 0xFE];

            let h1 = velo_loader::call_site(
                base + 0x015B_4B71,
                &AT_3F_OLD,
                velo_light_at_3f as *const () as usize,
            );
            let h2 = velo_loader::call_site(
                base + 0x015B_58AE,
                &AT_47_OLD,
                light_at_47 as *const () as usize,
            );
            let h3 = velo_loader::call_site(
                base + 0x015B_5C66,
                &AT_49_OLD,
                velo_light_at_49 as *const () as usize,
            );
            let h4 = velo_loader::call_site(
                base + 0x015B_6207,
                &AT_49B_OLD,
                light_at_49b as *const () as usize,
            );
            let h5 = velo_loader::call_site(
                base + 0x015B_644A,
                &AT_4E_OLD,
                light_at_4e as *const () as usize,
            );
            match (&free_ok, h1, h2, h3, h4, h5) {
                (Ok(()), Ok(()), Ok(()), Ok(()), Ok(()), Ok(())) => {
                    SPLIT_INSTALLED.store(true, Ordering::Release);
                    let h6 = velo_loader::call_site(
                        base + 0x015B_5C14,
                        &AT_48_OLD,
                        light_at_48 as *const () as usize,
                    );
                    let h7 = velo_loader::call_site(
                        base + 0x015B_63B4,
                        &AT_63B4_OLD,
                        velo_light_at_63b4 as *const () as usize,
                    );
                    if h6.is_ok() && h7.is_ok() {
                        SPLIT_3WAY_INSTALLED.store(true, Ordering::Release);
                        let h8 = velo_loader::call_site(
                            base + 0x015B_5120,
                            &AT_5120_OLD,
                            velo_light_at_5120 as *const () as usize,
                        );
                        if h8.is_ok() {
                            SPLIT_4WAY_INSTALLED.store(true, Ordering::Release);
                        }
                        tracing::info!(
                            "lighting split: installed (3-way={} 4-way={} sync={:?}: A1=0x3e..0x15b511b, A2=0x15b5120..0x48, B=0x49..0x4b, C=0x15b63ab..0x53)",
                            lighting_split_3way_enabled(),
                            h8.is_ok() && lighting_split_4way_enabled(),
                            lighting_3way_sync()
                        );
                    } else {
                        tracing::warn!(
                            "lighting split: 3-way hooks failed ({h6:?}, {h7:?}); falling back to 2-way"
                        );
                    }
                }
                res => {
                    tracing::warn!("lighting split: hook failed, disabled: {res:?}");
                }
            }
        }

        if p11_split_enabled() && RUN_PHASES.load(Ordering::Acquire) != 0 {
            const P11_AT_58_OLD: [u8; 5] = [0xE8, 0xE9, 0x0E, 0x11, 0xFF];
            const P11_AT_6D_OLD: [u8; 5] = [0xE8, 0x91, 0x09, 0x11, 0xFF];
            let p1 = velo_loader::call_site(
                base + 0x0125_8B62,
                &P11_AT_58_OLD,
                velo_p11_at_58 as *const () as usize,
            );
            let p2 = velo_loader::call_site(
                base + 0x0125_90BA,
                &P11_AT_6D_OLD,
                velo_p11_at_6d as *const () as usize,
            );
            match (&free_ok, p1, p2) {
                (Ok(()), Ok(()), Ok(())) => {
                    P11_SPLIT_INSTALLED.store(true, Ordering::Release);
                    tracing::info!(
                        "phase=11 split: installed (Part A=0x58..0x6c, Part B=0x6d..0x6f)"
                    );
                }
                res => {
                    tracing::warn!("phase=11 split: hook failed, disabled: {res:?}");
                }
            }
        }
    }
    tracing::info!("subrender LPT: installed (mode={:?})", lpt_mode());
}

#[cfg(test)]
std::arch::global_asm!(
    "
    .globl velo_test_light_redirect_rdi
velo_test_light_redirect_rdi:
    push rbx
    push rdi
    mov rbx, rcx
    mov rdi, rdx
    mov r11b, r8b
    ",
    light_redirect_rdi!(),
    "
    mov rax, rdi
    pop rdi
    pop rbx
    ret
    ",
);

#[cfg(test)]
#[test]
fn lighting_a2_keeps_the_retail_shadow_predicate_for_aligned_this() {
    unsafe extern "system" {
        fn velo_test_light_redirect_rdi(this: usize, rdi: usize, redirect_dil: u8) -> usize;
    }

    #[repr(C, align(256))]
    struct LightingState {
        before_count: u64,
        lights: u32,
        pad: [u8; 0x248 - 12],
        shadow_state: u64,
    }

    let incoming_rdi = 0x1234_ff;
    for (shadow_state, lights, expected) in [(1 << 32, 1 << 16, true), (0, 1, false), (1, 0, false)]
    {
        let lighting = LightingState {
            before_count: 0,
            lights,
            pad: [0; 0x248 - 12],
            shadow_state,
        };
        let current_state = (&raw const lighting).cast::<u8>();
        let current = current_state as usize;
        assert_eq!(current & 0xff, 0);
        let dil = unsafe { lighting_dil_snapshot(&raw const current_state) }.unwrap();
        assert_eq!(dil, expected);
        let resumed = unsafe { velo_test_light_redirect_rdi(current, incoming_rdi, u8::from(dil)) };
        assert_eq!(resumed, (incoming_rdi & !0xff) | usize::from(expected));
        let unaligned = current + 1;
        assert_eq!(
            unsafe { velo_test_light_redirect_rdi(unaligned, incoming_rdi, 2) },
            unaligned
        );
    }
    assert_eq!(unsafe { lighting_dil_snapshot(&ptr::null()) }, None);
}

/// The function of `reset` as it was.
static RESET: AtomicUsize = AtomicUsize::new(0);

/// In place of the function that sets every element of an array to -1: the
/// function, then the same for the added threads' elements.
extern "system" fn reset(number: usize, this_number: usize, inner_number: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let initial: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { mem::transmute(RESET.load(Ordering::Acquire)) };
    let result = initial(number, this_number, inner_number, d);
    if let Some(alive) = LIVE.get() {
        let i = alive.table.reset.1;
        let stride = alive.table.tables[i].stride;
        // SAFETY: elements of an array of ours.
        alive.added_elements(i, |element, _| unsafe {
            ptr::write_bytes(element as *mut u8, 0xFF, stride)
        });
    }
    result
}

/// After call `k` of `built`, whose rcx was `first`: the same for each
/// added thread's element, which lies as far behind the build's last as
/// its index says.
fn built(first: usize, number: usize) {
    let Some(alive) = LIVE.get() else { return };
    let assembled = &alive.table.built[number];
    let (total, _) = elements(assembled.by, 0);
    let relative = i32::from_le_bytes([
        assembled.call.bytes[1],
        assembled.call.bytes[2],
        assembled.call.bytes[3],
        assembled.call.bytes[4],
    ]);
    let callee = (alive.base + assembled.call.rva + 5).wrapping_add_signed(relative as isize);
    for &table_row in assembled.rows {
        let latest = first.wrapping_add_signed(table_row);
        for (this_index, &index) in alive.added.iter().enumerate() {
            let added = match assembled.into {
                Some(table) => {
                    alive.homes[table] + element(assembled.by, this_index, index) * assembled.stride
                }
                None => {
                    latest
                        + (element(assembled.by, this_index, index) - (total - 1))
                            * assembled.stride
                }
            };
            // SAFETY: an element of an array of ours, or of an object the
            // title allocated as long as `grown` says; the function is the
            // one the title's call names, which takes the element only.
            unsafe {
                match assembled.act {
                    Act::Call => {
                        let call: extern "system" fn(usize) -> usize = mem::transmute(callee);
                        call(added);
                    }
                    Act::Copy => ptr::copy_nonoverlapping(
                        latest as *const u8,
                        added as *mut u8,
                        assembled.stride,
                    ),
                }
            }
        }
    }
}

/// The functions that make and that refresh the slots' viewports, as they
/// were.
static VIEWPORTS_CREATE: AtomicUsize = AtomicUsize::new(0);
static VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);

/// The added threads' viewports of the table of seven: allocated if the
/// build's last is and they are not, and its bytes.
fn slot_viewports() {
    let Some(alive) = LIVE.get() else { return };
    let this_slot_viewports = &alive.table.slot_viewports;
    let table = alive.homes[this_slot_viewports.table] as *mut usize;
    // SAFETY: the table of ours, as long as the highest index needs; the
    // title's allocator, on a thread of the title's.
    unsafe {
        let latest = table.add(BUILT + 1).read();
        if latest == 0 {
            return;
        }
        let allocate: extern "system" fn(usize) -> usize =
            mem::transmute(alive.base + this_slot_viewports.allocate);
        for &index in alive.added {
            // A thread's slot, and the one after it.
            for record in [index as usize + 1, index as usize + 2] {
                let mut viewport = table.add(record).read();
                if viewport == 0 {
                    viewport = allocate(this_slot_viewports.size);
                    if viewport == 0 {
                        continue;
                    }
                }
                ptr::copy_nonoverlapping(
                    latest as *const u8,
                    viewport as *mut u8,
                    this_slot_viewports.size,
                );
                table.add(record).write(viewport);
            }
        }
    }
}

extern "system" fn viewports_create(
    number: usize,
    this_number: usize,
    inner_number: usize,
    d: usize,
) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let initial: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { mem::transmute(VIEWPORTS_CREATE.load(Ordering::Acquire)) };
    let result = initial(number, this_number, inner_number, d);
    slot_viewports();
    result
}

extern "system" fn viewports_refresh(
    number: usize,
    this_number: usize,
    inner_number: usize,
    d: usize,
) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let initial: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { mem::transmute(VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
    let result = initial(number, this_number, inner_number, d);
    slot_viewports();
    result
}

/// The particle manager's three arrays at its end: (offset, bytes, fill).
fn particle_arrays(subrender: &Subrender) -> ([(usize, usize, u8); 3], usize) {
    let everything = *subrender.added.iter().max().unwrap_or(&0) as usize + 1;
    let mut location = subrender.particles.size;
    let arrays = subrender.particles.arrays.map(|(_, stride, fill)| {
        let array = (location, everything * stride, fill);
        location += (everything * stride).next_multiple_of(8);
        array
    });
    (arrays, location.next_multiple_of(16))
}

/// The particle manager's constructor as it was.
static PARTICLES: AtomicUsize = AtomicUsize::new(0);

/// In place of the particle manager's constructor: the constructor, then
/// the arrays at the object's end filled as it fills the build's.
extern "system" fn particles(
    current: usize,
    number: usize,
    this_number: usize,
    inner_number: usize,
) -> usize {
    // SAFETY: the address the detour stored, of the function's moved start.
    let initial: extern "system" fn(usize, usize, usize, usize) -> usize =
        unsafe { mem::transmute(PARTICLES.load(Ordering::Acquire)) };
    let result = initial(current, number, this_number, inner_number);
    if let Some(alive) = LIVE.get() {
        for (location, raw_bytes, fill) in particle_arrays(alive.table).0 {
            // SAFETY: the object is allocated as long as these arrays need.
            unsafe { ptr::write_bytes((current + location) as *mut u8, fill, raw_bytes) };
        }
    }
    result
}

/// The async queue's length with an event for every slot.
fn async_queue_size(subrender: &Subrender) -> usize {
    (subrender.async_queue.events_at
        + (*subrender.added.iter().max().unwrap_or(&0) as usize + 2) * 8)
        .next_multiple_of(16)
}

/// In place of the call of the async queue's constructor: the call, then
/// an event for every slot behind the build's six.
extern "system" fn async_queue(
    current: usize,
    number: usize,
    this_number: usize,
    inner_number: usize,
) -> usize {
    let Some(alive) = LIVE.get() else { return 0 };
    let this_async_queue = &alive.table.async_queue;
    let relative = i32::from_le_bytes([
        this_async_queue.construct.bytes[1],
        this_async_queue.construct.bytes[2],
        this_async_queue.construct.bytes[3],
        this_async_queue.construct.bytes[4],
    ]);
    let target =
        (alive.base + this_async_queue.construct.rva + 5).wrapping_add_signed(relative as isize);
    // SAFETY: the constructor the title's call names, and its own maker of
    // these events; the object is allocated as long as the events need.
    unsafe {
        let constructor: extern "system" fn(usize, usize, usize, usize) -> usize =
            mem::transmute(target);
        let result = constructor(current, number, this_number, inner_number);
        let create: extern "system" fn() -> usize =
            mem::transmute(alive.base + this_async_queue.event_create);
        for slot in BUILT + 1..(async_queue_size(alive.table) - this_async_queue.events_at) / 8 {
            ((current + this_async_queue.events_at + slot * 8) as *mut usize).write(create());
        }
        result
    }
}

/// `mov byte [rax + flag], 1` as the title has it, then the index byte:
/// the thread's number (sil) for the build's five, an added one's from
/// `added`, which are consecutive.
fn index_store_stub(subrender: &Subrender) -> Vec<u8> {
    let mut stub = subrender.index_store.old.to_vec();
    stub.extend([0x40, 0x80, 0xFE, BUILT as u8, 0x72, 0x04]); // cmp sil, 5; jb +4
    stub.extend([0x40, 0x80, 0xC6, subrender.added[0] - BUILT as u8]); // add sil, first - 5
    stub.extend([0x40, 0x88, 0xB0]); // mov [rax + index], sil
    stub.extend((subrender.index_at as u32).to_le_bytes());
    stub.push(0xC3);
    stub
}

/// `movzx r10d, byte [rax + index]` as the title has it, then the
/// thread's number from an added thread's index byte.
fn tag_stub(subrender: &Subrender) -> Vec<u8> {
    let mut stub = subrender.tag_index.old.to_vec();
    stub.extend([0x41, 0x80, 0xFA, subrender.added[0], 0x72, 0x04]); // cmp r10b, first; jb +4
    stub.extend([0x41, 0x83, 0xEA, subrender.added[0] - BUILT as u8]); // sub r10d, first - 5
    stub.push(0xC3);
    stub
}

fn worker_setting(name: &str, most: usize) -> Option<usize> {
    let text = env::var(name).ok()?;
    match text.trim().parse::<usize>() {
        Ok(0) if name == "VELO_SUBRENDER_CAP" => None,
        Ok(n) if (1..=most).contains(&n) => Some(n),
        _ => {
            tracing::warn!("{name}={text} is outside 1..={most}; ignoring it");
            None
        }
    }
}

fn worker_count_for_topology(
    requested: Option<usize>,
    limit: Option<usize>,
    most: usize,
    logical: Option<usize>,
    hybrid: Option<&velo_core::thread_policy::HybridTopology>,
) -> usize {
    let default = logical.map_or(most, |logical| {
        most.min(thread_policy::recommended_subrender_workers_for_topology(
            logical, hybrid,
        ))
    });
    requested.unwrap_or(default).min(limit.unwrap_or(most))
}

#[cfg(test)]
fn worker_count(
    requested: Option<usize>,
    limit: Option<usize>,
    most: usize,
    logical: Option<usize>,
) -> usize {
    worker_count_for_topology(requested, limit, most, logical, None)
}

fn asked(most: usize) -> usize {
    let total = if env::var_os("VELO_SUBRENDER_WORKERS").is_some() {
        Some(worker_setting("VELO_SUBRENDER_WORKERS", most).unwrap_or(BUILT))
    } else {
        worker_setting("VELO_RECORDER_WORKERS", most)
    };
    worker_count_for_topology(
        total,
        worker_setting("VELO_SUBRENDER_CAP", most),
        most,
        thread::available_parallelism().ok().map(NonZeroUsize::get),
        thread_policy::hybrid_topology(),
    )
}

/// Change the initial count below five. The guest uses this same word to
/// bound thread creation, hand out work and count participants at the join.
/// Its compiled slot arrays and initializers have capacity for all five.
fn lower_count(site: &Site, base: usize, total: usize) -> Result<(), DetourError> {
    let count_at = base + site.rva;
    let Some(immediate) = site.old.len().checked_sub(4) else {
        return Err(DetourError::OtherCode(count_at));
    };
    if site.old[immediate..] != (BUILT as u32).to_le_bytes() || !(1..BUILT).contains(&total) {
        return Err(DetourError::OtherCode(count_at));
    }
    let mut raw_bytes = site.old.to_vec();
    raw_bytes[immediate..].copy_from_slice(&(total as u32).to_le_bytes());
    // SAFETY: from recording_threads, before title-main starts.
    unsafe { velo_loader::patch(count_at, site.old, &raw_bytes) }
}

/// Gives the title in the image at `base` the recording threads
/// [`asked`] says, if it is a build we have the table
/// for. Call before any other hook is placed (a detour's moved
/// instructions would keep an address this aims elsewhere) and before the
/// title runs.
pub fn recording_threads(blake3_hex: &str, base: usize) {
    let active_workers = recording_threads_inner(blake3_hex, base);
    thread_policy::log_startup_cpu_topology(placement::active_placement_mode(), active_workers);
}

fn recording_threads_inner(blake3_hex: &str, base: usize) -> usize {
    let Some(s) = hooks::hooks(blake3_hex).and_then(|value| value.subrender) else {
        tracing::warn!(
            "hook: none for this build (recording threads); the title keeps its {BUILT}"
        );
        return BUILT;
    };
    // Eight at most: a recording thread's context takes a bit of a byte.
    let threads = asked((BUILT + s.added.len().min(MAX_ADDED)).min(8));
    spin_floor::set_recorders(BUILT as u32, false);
    if threads <= BUILT {
        let actual = if threads == BUILT {
            BUILT
        } else {
            match lower_count(&s.count, base, threads) {
                Ok(()) => threads,
                Err(error) => {
                    tracing::warn!(threads, %error, "recording thread cap could not be installed");
                    BUILT
                }
            }
        };
        spin_floor::set_recorders(actual as u32, track_native_phases(base, s));
        install_lpt_scheduler(s, base, actual);
        tracing::info!(threads = actual, "recording thread count");
        return actual;
    }
    let added = &s.added[..threads - BUILT];
    let Some(tls) = velo_loader::title_tls_index() else {
        tracing::warn!(
            "recording threads: the title's TLS index is not known; the title keeps its {BUILT}"
        );
        return BUILT;
    };
    let highest = *s.added.iter().max().unwrap_or(&0);

    // 1. The arrays.
    let moved: Vec<Moved> = s
        .tables
        .iter()
        .map(|this_table| Moved {
            rva: this_table.rva as u32,
            len: this_table.len as u32,
            room: room(this_table, highest) as u32,
            sites: this_table.sites,
            extra: this_table.extra,
            fields: this_table.fields,
        })
        .collect();
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; no title code has run and no hook is placed.
    let homes = match unsafe { velo_loader::move_data(base, &moved) } {
        Ok(homes) => homes,
        Err(e) => {
            tracing::warn!(
                "recording threads: the title's arrays not moved: {e}; the title keeps its {BUILT}"
            );
            return BUILT;
        }
    };
    let sites: u32 = s.tables.iter().map(|this_table| this_table.sites).sum();
    tracing::debug!(
        "hook: recording threads: {} arrays moved, {sites} instructions aimed at them",
        s.tables.len()
    );
    let alive = LIVE.get_or_init(|| Live {
        table: s,
        base,
        homes,
        added,
    });
    for (this_index, this_table) in s.tables.iter().enumerate() {
        if this_table.fill == Fill::Ones {
            // SAFETY: elements of an array of ours.
            alive.added_elements(this_index, |element, _| unsafe {
                ptr::write_bytes(element as *mut u8, 0xFF, this_table.stride)
            });
        }
    }

    match place(s, base, tls, threads) {
        Ok(replayed) => {
            spin_floor::set_recorders(threads as u32, true);
            install_lpt_scheduler(s, base, threads);
            tracing::info!(
                "recording threads: {threads} (index bytes {added:?} for the added ones), {replayed} setters reach each; async compute off"
            );
            threads
        }
        Err(e) => {
            let tracked = RUN_PHASES.load(Ordering::Acquire) != 0 || track_native_phases(base, s);
            spin_floor::set_recorders(BUILT as u32, tracked);
            tracing::warn!("recording threads: {e}; the title keeps its {BUILT}");
            BUILT
        }
    }
}

/// Steps 3 to 5, the count last: with any of them missing the title keeps
/// its five threads.
fn place(
    this_subrender: &'static Subrender,
    base: usize,
    tls: u32,
    threads: usize,
) -> Result<usize, String> {
    // SAFETY (every call below): the table is for this exact image (its
    // hash), mapped at `base`; each patch compares the bytes it replaces,
    // each detour decodes the function it is placed in, and no title code
    // runs yet.
    let patch = |contents: &str, image_offset: usize, previous: &[u8], updated: &[u8]| unsafe {
        velo_loader::patch(base + image_offset, previous, updated)
            .map_err(|error| format!("{contents} at title+{image_offset:#x} not patched: {error}"))
    };
    let ends = |starts: &[usize]| -> Result<Vec<(usize, usize)>, String> {
        let rvas: Vec<u32> = starts.iter().map(|&start| start as u32).collect();
        unsafe { velo_loader::function_ends(base, &rvas) }
            .iter()
            .zip(starts)
            .map(|(finish, &begin)| {
                finish
                    .map(|finish| (base + begin, base + finish as usize))
                    .ok_or(format!("title+{begin:#x} is no function of the image"))
            })
            .collect()
    };
    let detour = |contents: &str,
                  image_offset: usize,
                  hook: usize,
                  initial: &AtomicUsize|
     -> Result<(), String> {
        let (begin, finish) = ends(&[image_offset])?[0];
        unsafe { velo_loader::detour_found(begin, finish, hook, initial) }
            .map_err(|error| format!("{contents} at title+{image_offset:#x} not placed: {error}"))
    };
    let with_last = |site: &Site, latest: &[u8]| -> Vec<u8> {
        let mut updated = site.old.to_vec();
        let location = updated.len() - latest.len();
        updated[location..].copy_from_slice(latest);
        updated
    };

    // 3. The setters.
    velo_loader::replay_bytes(tls, this_subrender.flag_at, this_subrender.index_at);
    let is_dirty = LIVE
        .get()
        .map_or(0, |alive| alive.homes[this_subrender.dirty_words]);
    velo_loader::replay_dirty(array::from_fn(|table_row| {
        is_dirty + this_subrender.tables[this_subrender.dirty_words].rows[table_row]
    }));
    let starts: Vec<usize> = this_subrender
        .replay
        .iter()
        .map(|&(begin, _)| begin)
        .collect();
    let functions: Vec<(usize, usize, u32)> = ends(&starts)?
        .iter()
        .zip(this_subrender.replay)
        .map(|(&(begin, finish), &(_, is_dirty))| (begin, finish, is_dirty))
        .collect();
    let failed = unsafe { velo_loader::replay_install(&functions) };
    if let Some((location, e)) = failed.first() {
        return Err(format!(
            "{} of {} setters not detoured, the first at {location:#x}: {e}",
            failed.len(),
            this_subrender.replay.len()
        ));
    }

    // 5. Arrays inside objects, and elements the title constructs.
    let this_particles = &this_subrender.particles;
    let (arrays, size) = particle_arrays(this_subrender);
    patch(
        "the particle manager's size",
        this_particles.alloc.rva,
        this_particles.alloc.old,
        &with_last(&this_particles.alloc, &(size as u32).to_le_bytes()),
    )?;
    patch(
        "the particle manager's size",
        this_particles.free.rva,
        this_particles.free.old,
        &with_last(&this_particles.free, &(size as u32).to_le_bytes()),
    )?;
    detour(
        "the particle manager's constructor",
        this_particles.constructor,
        particles as *const () as usize,
        &PARTICLES,
    )?;
    for &(image_offset, array) in this_particles.uses {
        patch(
            "a particle array's offset",
            image_offset,
            &(this_particles.arrays[array].0 as u32).to_le_bytes(),
            &(arrays[array].0 as u32).to_le_bytes(),
        )?;
    }
    let this_async_queue = &this_subrender.async_queue;
    let size = (async_queue_size(this_subrender) as u32).to_le_bytes();
    patch(
        "the async queue's size",
        this_async_queue.alloc.rva,
        this_async_queue.alloc.old,
        &with_last(&this_async_queue.alloc, &size),
    )?;
    patch(
        "the async queue's size",
        this_async_queue.free.rva,
        this_async_queue.free.old,
        &with_last(&this_async_queue.free, &size),
    )?;
    unsafe {
        velo_loader::call_site(
            base + this_async_queue.construct.rva,
            &this_async_queue.construct.bytes,
            async_queue as *const () as usize,
        )
    }
    .map_err(|error| format!("the async queue's constructor call not replaced: {error}"))?;
    for (this_index, second) in this_subrender.built.iter().enumerate() {
        unsafe {
            velo_loader::call_after(
                base + second.call.rva,
                &second.call.bytes,
                built,
                this_index,
            )
        }
        .map_err(|error| {
            format!(
                "the call at title+{:#x} not replaced: {error}",
                second.call.rva
            )
        })?;
    }
    for (site, size) in this_subrender.grown {
        patch(
            "an object's size",
            site.rva,
            site.old,
            &with_last(site, &size.to_le_bytes()),
        )?;
    }
    detour(
        "the slot viewports' maker",
        this_subrender.slot_viewports.create,
        viewports_create as *const () as usize,
        &VIEWPORTS_CREATE,
    )?;
    detour(
        "the slot viewports' refresh",
        this_subrender.slot_viewports.refresh,
        viewports_refresh as *const () as usize,
        &VIEWPORTS_REFRESH,
    )?;
    detour(
        "the reset of an array",
        this_subrender.reset.0,
        reset as *const () as usize,
        &RESET,
    )?;

    // 4. Counted or encoded by thread.
    unsafe {
        velo_loader::call_stub(
            base + this_subrender.tag_index.rva,
            this_subrender.tag_index.old,
            &tag_stub(this_subrender),
        )
    }
    .map_err(|error| {
        format!(
            "the waiter's tag at title+{:#x} not patched: {error}",
            this_subrender.tag_index.rva
        )
    })?;
    unsafe {
        velo_loader::call_stub(
            base + this_subrender.index_store.rva,
            this_subrender.index_store.old,
            &index_store_stub(this_subrender),
        )
    }
    .map_err(|error| {
        format!(
            "the index byte's store at title+{:#x} not patched: {error}",
            this_subrender.index_store.rva
        )
    })?;
    // Every rank the table of ours has an entry for; the title fills as
    // many as it has threads and the rest stay 0, which is what a rank
    // without an entry gets.
    for bound in &this_subrender.rank_bounds {
        patch(
            "a rank bound",
            bound.rva,
            bound.old,
            &with_last(bound, &[(BUILT + this_subrender.added.len() - 1) as u8]),
        )?;
    }
    let routines: [unsafe extern "C" fn(); 6] = [
        velo_track_load_first,
        velo_track_store_first,
        velo_track_clear_second,
        velo_track_load_second,
        velo_track_store_second,
        velo_track_clear_first,
    ];
    for (site, routine) in this_subrender.track_slots.iter().zip(routines) {
        // `jmp [rip]` and the routine's address: the title's call of the
        // stub goes on into the routine, which returns to the title.
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { velo_loader::call_stub(base + site.rva, site.old, &stub) }.map_err(|error| {
            format!(
                "a state record's slot at title+{:#x} not patched: {error}",
                site.rva
            )
        })?;
    }
    let views: [unsafe extern "C" fn(); 2] = [velo_shadow_view_r12, velo_shadow_view_r15];
    for (site, routine) in this_subrender.shadow_views.iter().zip(views) {
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { velo_loader::call_stub(base + site.rva, site.old, &stub) }.map_err(|error| {
            format!(
                "a shadow map's view at title+{:#x} not patched: {error}",
                site.rva
            )
        })?;
    }
    unsafe {
        velo_loader::call_after(
            base + this_subrender.track_made.rva,
            &this_subrender.track_made.bytes,
            track_made,
            0,
        )
    }
    .map_err(|error| {
        format!(
            "the state record's clearing at title+{:#x} not replaced: {error}",
            this_subrender.track_made.rva
        )
    })?;
    patch(
        "the contexts' slot mask",
        this_subrender.context_slots.rva,
        this_subrender.context_slots.old,
        &with_last(
            &this_subrender.context_slots,
            &[((1u32 << threads) - 1) as u8],
        ),
    )?;
    detour(
        "frame_run_render_phases",
        this_subrender.run_phases,
        run_phases as *const () as usize,
        &RUN_PHASES,
    )?;
    patch(
        "async compute's switch",
        this_subrender.async_compute.rva,
        this_subrender.async_compute.old,
        &with_last(&this_subrender.async_compute, &[0]),
    )?;
    patch(
        "the count",
        this_subrender.count.rva,
        this_subrender.count.old,
        &with_last(&this_subrender.count, &(threads as u32).to_le_bytes()),
    )?;
    Ok(this_subrender.replay.len())
}

#[cfg(test)]
mod worker_cap_tests {
    use super::*;

    #[test]
    fn worker_cap_respects_explicit_counts_and_reaches_one() {
        for limit in 1..=8 {
            assert_eq!(worker_count(None, Some(limit), 8, Some(16)), limit);
            for requested in 1..=8 {
                assert_eq!(
                    worker_count(Some(requested), Some(limit), 8, Some(12)),
                    requested.min(limit)
                );
            }
        }
        assert_eq!(worker_count(None, None, 8, Some(16)), 8);
        assert_eq!(worker_count(Some(5), None, 8, Some(16)), 5);
    }

    #[test]
    fn direct_start_scales_with_logical_processors_and_respects_cap() {
        assert_eq!(worker_count(None, None, 8, Some(12)), 5);
        assert_eq!(worker_count(None, None, 8, Some(13)), 6);
        assert_eq!(worker_count(None, None, 8, Some(16)), 8);
        assert_eq!(worker_count(None, None, 6, Some(16)), 6);
        assert_eq!(worker_count(None, Some(7), 8, Some(12)), 5);
        assert_eq!(worker_count(None, Some(3), 8, Some(12)), 3);
        assert_eq!(worker_count(None, None, 8, None), 8);
    }
}

#[cfg(test)]
mod unlock_wake_tests {
    use super::*;
    use std::hint;
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    const WORKERS: usize = 8;
    const ROUNDS: usize = 150;
    const HOLD: Duration = Duration::from_micros(40);
    const STRANDED: Duration = Duration::from_secs(5);

    struct Event {
        set: Mutex<bool>,
        cv: Condvar,
    }

    impl Event {
        fn signal(&self) {
            *self.set.lock().unwrap() = true;
            self.cv.notify_one();
        }

        fn wait(&self) -> bool {
            let lock_guard = self.set.lock().unwrap();
            let (mut lock_guard, timeout) = self
                .cv
                .wait_timeout_while(lock_guard, STRANDED, |set| !*set)
                .unwrap();
            *lock_guard = false;
            !timeout.timed_out()
        }
    }

    struct Shared {
        queue: Mutex<Vec<usize>>,
        producer_holds: AtomicBool,
        events: Vec<Event>,
        popped: AtomicUsize,
        convoys: AtomicUsize,
        stranded: AtomicUsize,
    }

    struct Outcome {
        convoys: usize,
        stranded: usize,
        elapsed: Duration,
    }

    fn spin_for(duration: Duration) {
        let finish = Instant::now() + duration;
        while Instant::now() < finish {
            hint::spin_loop();
        }
    }

    fn run(placement: WakeAfterUnlock, total: usize) -> Outcome {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Vec::new()),
            producer_holds: AtomicBool::new(false),
            events: (0..total)
                .map(|_| Event {
                    set: Mutex::new(false),
                    cv: Condvar::new(),
                })
                .collect(),
            popped: AtomicUsize::new(0),
            convoys: AtomicUsize::new(0),
            stranded: AtomicUsize::new(0),
        });
        let workers: Vec<_> = (0..total)
            .map(|index| {
                let shared = Arc::clone(&shared);
                thread::spawn(move || {
                    for _ in 0..ROUNDS {
                        if !shared.events[index].wait() {
                            shared.stranded.fetch_add(1, Ordering::SeqCst);
                            return;
                        }
                        let mut queue = match shared.queue.try_lock() {
                            Ok(queue) => queue,
                            Err(_) => {
                                if shared.producer_holds.load(Ordering::SeqCst) {
                                    shared.convoys.fetch_add(1, Ordering::SeqCst);
                                }
                                shared.queue.lock().unwrap()
                            }
                        };
                        queue.pop();
                        drop(queue);
                        shared.popped.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();

        let begin = Instant::now();
        let waiting = Mutex::new(Vec::<usize>::new());
        let flush = || {
            for item in waiting.lock().unwrap().drain(..) {
                shared.events[item].signal();
            }
        };
        for round in 0..ROUNDS {
            waiting.lock().unwrap().extend(0..total);
            let mut queue = shared.queue.lock().unwrap();
            shared.producer_holds.store(true, Ordering::SeqCst);
            queue.extend(0..total);
            placement.at_lock(flush);
            spin_for(HOLD);
            release_then_flush(
                || {
                    shared.producer_holds.store(false, Ordering::SeqCst);
                    drop(queue);
                },
                flush,
            );
            let deadline = Instant::now() + STRANDED;
            while shared.popped.load(Ordering::SeqCst) < (round + 1) * total {
                if Instant::now() > deadline || shared.stranded.load(Ordering::SeqCst) != 0 {
                    break;
                }
                thread::yield_now();
            }
            if shared.popped.load(Ordering::SeqCst) < (round + 1) * total {
                break;
            }
        }
        let elapsed = begin.elapsed();
        for event in &shared.events {
            event.signal();
        }
        for worker_thread in workers {
            worker_thread.join().unwrap();
        }
        Outcome {
            convoys: shared.convoys.load(Ordering::SeqCst),
            stranded: shared.stranded.load(Ordering::SeqCst) + ROUNDS * total
                - shared.popped.load(Ordering::SeqCst).min(ROUNDS * total),
            elapsed,
        }
    }

    #[test]
    fn wakes_after_unlock_never_strand_a_worker_or_convoy_on_the_held_queue_lock() {
        let under = run(WakeAfterUnlock(false), WORKERS);
        let later = run(WakeAfterUnlock(true), WORKERS);
        println!(
            "queue-lock convoys under producer hold: under_lock={} after_unlock={} ({} wakes each); elapsed under_lock={:?} after_unlock={:?}",
            under.convoys,
            later.convoys,
            ROUNDS * WORKERS,
            under.elapsed,
            later.elapsed,
        );
        assert_eq!(under.stranded, 0, "legacy placement stranded a wake");
        assert_eq!(later.stranded, 0, "after-unlock placement stranded a wake");
        assert_eq!(
            later.convoys, 0,
            "a woken worker found the producer still holding the queue lock"
        );
    }

    #[test]
    fn a_single_recorder_drains_repeated_queue_waves() {
        for unlock_first in [false, true] {
            let outcome = run(WakeAfterUnlock(unlock_first), 1);
            assert_eq!(outcome.stranded, 0);
        }
    }

    #[test]
    fn exactly_one_placement_flushes_each_pending_wake() {
        for prepared in [false, true] {
            let flushes = std::cell::Cell::new(0);
            let released = std::cell::Cell::new(false);
            let flushed_after_release = std::cell::Cell::new(false);
            let flush = || {
                flushes.set(flushes.get() + 1);
                flushed_after_release.set(released.get());
            };
            WakeAfterUnlock(prepared).at_lock(flush);
            if !prepared {
                assert_eq!(flushes.get(), 1);
                assert!(!flushed_after_release.get());
            }
            flushes.set(0);
            release_then_flush(|| released.set(true), flush);
            assert_eq!(flushes.get(), 1, "unlock hook must always drain");
            assert!(
                flushed_after_release.get(),
                "unlock hook drained before release"
            );
        }
    }
}

#[cfg(test)]
#[test]
fn boost_cap_defaults_to_highest_with_zero_restoring_time_critical() {
    for raw_value in [None, Some(""), Some("1"), Some("on")] {
        assert!(boost_capped(raw_value), "{raw_value:?}");
    }
    for raw_value in ["0", " off ", "false", "no"] {
        assert!(!boost_capped(Some(raw_value)), "{raw_value}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_mirror_cbv_layout_and_blend() {
        let flag_bits = deferred_mirror_flags(0x1234_5678);
        assert_eq!(size_of_val(&flag_bits), 16);
        assert_eq!(flag_bits.0.as_ptr().align_offset(16), 0);
        assert_eq!(flag_bits.0, [0x1234_5678, 0, 0, 0]);

        let weights = [0.125, 0.25, 0.5, 1.0, 2.0];
        let mut taus = [4.0, 2.0].into_iter();
        let blend = deferred_mirror_blend(weights, 1.0, || taus.next().unwrap(), f32::exp);
        assert_eq!(taus.next(), None);
        assert_eq!(size_of_val(&blend), 48);
        assert_eq!(blend.0.as_ptr().align_offset(16), 0);
        assert_eq!(&blend.0[..5], &weights);
        assert_eq!(&blend.0[5..8], &[0.0; 3]);
        assert_eq!(blend.0[8], (-0.25_f32).exp());
        assert_eq!(blend.0[9], (-1.0_f32).exp());
        assert_eq!(&blend.0[10..], &[0.0; 2]);
    }

    #[test]
    fn lighting_split_defaults_on_with_kill_switch_while_p11_split_stays_opt_in() {
        // Lighting split & 4-way A1/C switches default ON and honor 0/false/off/no kill-switches.
        for enabled in [
            None,
            Some(""),
            Some("1"),
            Some(" 1 "),
            Some("true"),
            Some("on"),
            Some("yes"),
            Some("auto"),
        ] {
            assert!(parse_lighting_split(enabled), "lighting on {enabled:?}");
            assert!(parse_default_on_switch(enabled), "default-on {enabled:?}");
        }
        for off in ["0", " 0 ", "false", "FALSE", "off", "OFF", "no", "No"] {
            assert!(
                !parse_lighting_split(Some(off)),
                "lighting kill-switch {off}"
            );
            assert!(
                !parse_default_on_switch(Some(off)),
                "default-on kill-switch {off}"
            );
        }
        // P11 split stays strictly opt-in (default OFF).
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("off"),
            Some("no"),
            Some("auto"),
        ] {
            assert!(!parse_split_opt_in(off), "p11 {off:?}");
            assert!(!parse_p11_split(off), "p11 {off:?}");
        }
        for enabled in ["1", " 1 ", "true", "TRUE", "on", "yes"] {
            assert!(parse_split_opt_in(Some(enabled)), "p11 {enabled}");
            assert!(parse_p11_split(Some(enabled)), "p11 {enabled}");
        }
    }

    /// One test: the cases share the lighting split's static sync primitives.
    #[test]
    fn four_way_part_c_waits_for_part_a1_and_never_deadlocks() {
        fn waiter(epoch: u64) -> (std::sync::mpsc::Receiver<()>, std::thread::JoinHandle<()>) {
            let (said, heard) = std::sync::mpsc::channel();
            let thread = std::thread::spawn(move || {
                TLS_LIGHT_EPOCH.with(|c| c.set(epoch));
                light_wait_part_a1();
                said.send(()).unwrap();
            });
            (heard, thread)
        }
        let soon = std::time::Duration::from_millis(80);
        let late = std::time::Duration::from_secs(10);

        // 1. 4-way: Part C is held until Part A1 ends.
        let epoch = light_sync_reset(true);
        let (heard, thread) = waiter(epoch);
        assert!(
            heard.recv_timeout(soon).is_err(),
            "Part C waits while Part A1 records"
        );
        light_signal_part_a1_done();
        heard
            .recv_timeout(late)
            .expect("Part C goes on when Part A1 ends");
        thread.join().unwrap();

        // 2. Part A1 first (head-of-batch order): zero wait.
        let epoch = light_sync_reset(true);
        light_signal_part_a1_done();
        let (heard, thread) = waiter(epoch);
        heard.recv_timeout(late).expect("nothing to wait for");
        thread.join().unwrap();

        // 3. Early-abort / unwind of Part A1 via LightingExitGuard unblocks Part C and resets TLS.
        let epoch = light_sync_reset(true);
        let (heard, thread) = waiter(epoch);
        assert!(heard.recv_timeout(soon).is_err());
        let panicked = std::panic::catch_unwind(|| {
            TLS_LIGHT_ROLE.with(|c| c.set(1));
            let _guard = LightingExitGuard {
                light_kind: 1,
                is_4way: true,
                parity_phase_1: false,
            };
            panic!("simulated Part A1 early abort");
        });
        assert!(panicked.is_err());
        assert_eq!(
            TLS_LIGHT_ROLE.with(|c| c.get()),
            0,
            "TLS role cleared on unwind"
        );
        heard
            .recv_timeout(late)
            .expect("Part C unblocked when Part A1 aborts");
        thread.join().unwrap();

        // 4. run_phases exit safety net (`light_sync_release_all`) unblocks Part C even if Part A1 never ran.
        let epoch = light_sync_reset(true);
        let (heard, thread) = waiter(epoch);
        assert!(heard.recv_timeout(soon).is_err());
        light_sync_release_all();
        heard
            .recv_timeout(late)
            .expect("Part C released at run_phases exit");
        thread.join().unwrap();

        // 5. Next frame's epoch reset releases a stranded waiter from the previous epoch.
        let epoch = light_sync_reset(true);
        let (heard, thread) = waiter(epoch);
        assert!(heard.recv_timeout(soon).is_err());
        light_sync_reset(true);
        heard
            .recv_timeout(late)
            .expect("released at next frame reset");
        thread.join().unwrap();
        light_signal_part_a1_done();

        // 6. 3-way fallback early exit: LightingExitGuard with is_4way=false must still unblock Part C.
        let epoch = light_sync_reset(true);
        let (heard, thread) = waiter(epoch);
        assert!(heard.recv_timeout(soon).is_err());
        {
            TLS_LIGHT_ROLE.with(|c| c.set(1));
            let _guard = LightingExitGuard {
                light_kind: 1,
                is_4way: false,
                parity_phase_1: false,
            };
        }
        assert_eq!(
            TLS_LIGHT_ROLE.with(|c| c.get()),
            0,
            "TLS role cleared on 3-way exit"
        );
        heard
            .recv_timeout(late)
            .expect("Part C unblocked when 3-way Part A exits early");
        thread.join().unwrap();

        // 7. Control: 2-way frames (`three_way=false`, no Part C) never wait for Part A1.
        let epoch = light_sync_reset(false);
        let (heard, thread) = waiter(epoch);
        heard.recv_timeout(late).expect("no wait in 2-way");
        thread.join().unwrap();
        light_sync_release_all();
    }

    #[test]
    fn four_way_a1_head_move_preserves_credit_balance_across_worker_counts() {
        for workers in [5u32, 6, 7, 8] {
            let active = AtomicU32::new(0);
            let initial = AtomicU32::new(0);
            let wave = AtomicU32::new(workers);
            let (space_left, carried) =
                begin_wave_credits(&active, &initial, &wave, 0, workers, true);
            assert_eq!(carried, 0);
            assert_eq!(space_left, (workers - 2) as usize);
            let limit = initial_hoist_limit(LptMode::Dynamic, 6, space_left);
            let hoisted = limit.min(4);
            // Simulate 8 queued tasks: 4 heavy tasks hoisted first, A1 at tail, rotated to index 0.
            let mut output = [101usize, 102, 103, 104, 201, 202, 10 /* A1 */, 203];
            order_lighting_first(&mut output, 10);
            assert_eq!(output[0], 10, "Part A1 must be first for {workers} workers");
            grant_initial_credits(&active, &initial, hoisted as u32, true);
            assert_eq!(active.load(Ordering::Acquire), hoisted as u32);
            // First `workers` pops: 0..hoisted inherit initial credit (starting with A1), rest are FIFO.
            let mut inherited = 0u32;
            for pop_index in 0..workers {
                let credit = pop_credit(
                    pop_index,
                    initial.load(Ordering::Relaxed),
                    workers,
                    active.load(Ordering::Acquire),
                    output.len() - pop_index as usize,
                );
                if pop_index < hoisted as u32 {
                    assert_eq!(credit, PopCredit::InheritInitial);
                    inherited += 1;
                } else {
                    assert_eq!(credit, PopCredit::Fifo);
                }
            }
            assert_eq!(inherited, hoisted as u32);
            for _ in 0..inherited {
                release_credit(&active);
            }
            assert_eq!(
                active.load(Ordering::Acquire),
                0,
                "credits balanced for {workers} workers"
            );
        }
    }

    #[test]
    fn worker_count_for_topology_uses_p_cores_on_hybrids_and_honors_override() {
        use velo_core::thread_policy::HybridTopology;

        // Core Ultra 9 285K/275HX: 8P/8T + 16E = 24 LPs -> 6 workers (not 8!).
        let mut cores_285k: Vec<(u8, u64)> = (0..8).map(|index| (1, 1u64 << index)).collect();
        cores_285k.extend((8..24).map(|index| (0, 1u64 << index)));
        let topo_285k = HybridTopology::from_masks(
            &cores_285k,
            &[(36 << 20, (1u64 << 24) - 1)],
            (1u64 << 24) - 1,
        )
        .unwrap();
        assert_eq!(
            worker_count_for_topology(None, None, 8, Some(24), Some(&topo_285k)),
            6
        );
        assert_eq!(
            worker_count_for_topology(Some(8), None, 8, Some(24), Some(&topo_285k)),
            8
        );

        // Core Ultra 9 185H: 6P/12T + 8E + 2LP-E = 22 LPs -> 5 workers (not 8!).
        let mut cores_185h: Vec<(u8, u64)> =
            (0..6).map(|index| (1, 0b11u64 << (index * 2))).collect();
        cores_185h.extend((12..22).map(|index| (0, 1u64 << index)));
        let topo_185h =
            HybridTopology::from_masks(&cores_185h, &[(24 << 20, 0x000F_FFFF)], 0x003F_FFFF)
                .unwrap();
        assert_eq!(
            worker_count_for_topology(None, None, 8, Some(22), Some(&topo_185h)),
            5
        );
        assert_eq!(
            worker_count_for_topology(Some(7), None, 8, Some(22), Some(&topo_185h)),
            7
        );

        // Ryzen 7 9800X3D: 8C/16T uniform -> 8 workers unchanged.
        let cores_9800: Vec<(u8, u64)> = (0..8).map(|index| (0, 0b11u64 << (index * 2))).collect();
        let topo_9800 =
            HybridTopology::from_masks(&cores_9800, &[(96 << 20, 0xFFFF)], 0xFFFF).unwrap();
        assert_eq!(
            worker_count_for_topology(None, None, 8, Some(16), Some(&topo_9800)),
            8
        );
    }
}
