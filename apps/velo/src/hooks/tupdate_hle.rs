//! Bounded scheduler fast paths for the retail image. The guest still owns
//! readiness callbacks, batch publication and successor scheduling.
use super::RETAIL_BUILD;
use std::env;
use std::ffi::OsStr;
use std::mem::{MaybeUninit, offset_of, size_of, transmute};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

const GROUP_KICK: usize = 0x4da_21d0;
const GROUP_ENTRY: &[u8] = &[
    0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28,
];
const READY: usize = 0x4da_2360;
const SUBMIT: usize = 0x4ce0;
const SCHEDULER_PTR: usize = 0x764_b240;
const INDEX_BASE_PTR: usize = 0xabc_c598;
const RECORD_BASE_PTR: usize = 0x764_a918;
const LOCAL_MASK: u32 = 0x003f_ffff;
const GLOBAL_MASK: u32 = 0x0fff_ffff;
const STACK_HANDLES: usize = 256;

const CONTEXT_GET: usize = 0x4da_2450;
const CONTEXT_ENTRY: [u8; 17] = [
    0x48, 0x83, 0xec, 0x28, 0xe8, 0x47, 0, 0, 0, 0x48, 0x8b, 0, 0x48, 0x83, 0xc4, 0x28, 0xc3,
];

const RELEASE_SUCCESSORS: usize = 0x4eb_b1d0;
const SUCCESSORS_ENTRY: [u8; 17] = [
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x4c, 0x89, 0xce, 0x44, 0x89, 0xc7, 0x89,
    0xd3,
];
const RELEASE_LIST: usize = 0x4eb_b220;
const FINISH_NODE: usize = 0x6aed0;

const RELEASE_BYTE: usize = 0x4e7_f150;
const BYTE_ENTRY: [u8; 23] = [
    0xf0, 0xfe, 0x4a, 0x04, 0x75, 0x10, 0xc6, 0x42, 0x05, 0x00, 0x81, 0x3a, 0xff, 0xff, 0, 0, 0x0f,
    0x85, 0x0a, 0, 0, 0, 0xc3,
];
const RELEASE_POOL_CHAIN: usize = 0x4e7_f170;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_GROUP_KICK: AtomicUsize = AtomicUsize::new(0);

fn enabled(digest: &str, value: Option<&OsStr>) -> bool {
    digest == RETAIL_BUILD && value == Some(OsStr::new("1"))
}

/// Called with the verified image mapped, before any title thread runs.
pub(super) unsafe fn install(digest: &str, base: usize) {
    if !enabled(digest, env::var_os("VELO_TUPDATE_HLE").as_deref()) {
        return;
    }
    IMAGE_BASE.store(base, Ordering::Release);
    // SAFETY: the retail hash, entry bytes and instruction boundaries are
    // verified. Only the group hook needs a trampoline to the old body.
    unsafe {
        if let Err(error) = velo_loader::detour(
            base + GROUP_KICK,
            GROUP_ENTRY,
            &[],
            group_kick as *const () as usize,
            &ORIGINAL_GROUP_KICK,
        ) {
            tracing::warn!(%error, "T_update HLE: group hook unavailable");
        }
        replace_entry(
            base + CONTEXT_GET,
            CONTEXT_ENTRY,
            context_get as *const () as usize,
        );
        replace_entry(
            base + RELEASE_SUCCESSORS,
            SUCCESSORS_ENTRY,
            release_successors as *const () as usize,
        );
        replace_entry(
            base + RELEASE_BYTE,
            BYTE_ENTRY,
            release_byte as *const () as usize,
        );
    }
}

// An absolute RIP-indirect jump leaves all argument registers intact. Each
// replaced range is at a function entry and ends on an instruction boundary.
fn entry_jump<const N: usize>(hook: usize) -> [u8; N] {
    assert!(N >= 14);
    let mut raw_bytes = [0xcc; N];
    raw_bytes[..6].copy_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
    raw_bytes[6..14].copy_from_slice(&hook.to_le_bytes());
    raw_bytes
}

unsafe fn replace_entry<const N: usize>(at: usize, raw_bytes: [u8; N], hook: usize) {
    // SAFETY: the caller supplies the verified entry and matching Win64 hook.
    match unsafe { velo_loader::patch(at, &raw_bytes, &entry_jump::<N>(hook)) } {
        Ok(()) => tracing::debug!(address = format_args!("{at:#x}"), "T_update HLE: installed"),
        Err(error) => tracing::warn!(%error, "T_update HLE: entry hook unavailable"),
    }
}

#[repr(C)]
struct Group {
    _00: [u8; 0x08],
    owner: *const GroupOwner,
    _10: [u8; 0x7c],
    count: u32,
    handles: *const u32,
    _98: [u8; 0xc4],
    submit_tag: u16,
}

#[repr(C)]
struct GroupOwner {
    _00: [u8; 0x08],
    id_base: u32,
}

#[repr(C)]
struct Batch {
    handles: *const u32,
    count: u32,
}

const _: () = {
    assert!(offset_of!(Group, owner) == 0x08);
    assert!(offset_of!(GroupOwner, id_base) == 0x08);
    assert!(offset_of!(Group, count) == 0x8c);
    assert!(offset_of!(Group, handles) == 0x90);
    assert!(offset_of!(Group, submit_tag) == 0x15c);
    assert!(offset_of!(Batch, count) == 0x08);
    assert!(size_of::<Batch>() == 0x10);
};

type GroupKick = unsafe extern "win64" fn(*const Group);
type Ready = unsafe extern "win64" fn(*const u32) -> u8;
type Submit = unsafe extern "win64" fn(usize, *const Batch, u32, u32);

unsafe extern "win64" fn group_kick(group: *const Group) {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    // SAFETY: the entry guard identifies the guest ABI and the caller owns
    // a group and its handle storage for the duration of the call.
    unsafe {
        kick_group(
            group,
            (base + SCHEDULER_PTR) as *const usize,
            (base + INDEX_BASE_PTR) as *const usize,
            (base + RECORD_BASE_PTR) as *const usize,
            transmute::<usize, Ready>(base + READY),
            transmute::<usize, Submit>(base + SUBMIT),
            || transmute::<usize, GroupKick>(ORIGINAL_GROUP_KICK.load(Ordering::Acquire))(group),
        );
    }
}

fn decode_handle(base: u32, raw_handle: u32) -> u32 {
    let local = raw_handle & LOCAL_MASK;
    let index = if local == LOCAL_MASK { u32::MAX } else { local };
    base.wrapping_add(index) & GLOBAL_MASK
}

fn readiness_record(index_base: usize, record_base: usize, identifier: u32) -> u32 {
    // 0x4da22b8 zero-extends the ID (including the -1 sentinel), and
    // 0x4da232f performs a signed arithmetic shift of the pointer delta.
    let index = if identifier == GLOBAL_MASK {
        u32::MAX
    } else {
        identifier
    };
    let address = index_base.wrapping_add(index as usize * 4);
    ((address.wrapping_sub(record_base) as isize >> 2) as u32) & GLOBAL_MASK
}

unsafe fn owner_base(group: *const Group) -> u32 {
    // SAFETY: guest group and owner remain live. Reload after each callback.
    unsafe {
        let holder = (&raw const (*group).owner).read_volatile();
        (&raw const (*holder).id_base).read_volatile()
    }
}

unsafe fn kick_group(
    group: *const Group,
    scheduler: *const usize,
    index_base: *const usize,
    record_base: *const usize,
    prepared: Ready,
    submit: Submit,
    fallback: impl FnOnce(),
) {
    // SAFETY: verified layouts, image globals, and guest functions. The
    // group owns the list, and submit consumes the initialized prefix inline.
    unsafe {
        let total = (&raw const (*group).count).read_volatile() as usize;
        if total > STACK_HANDLES {
            fallback();
            return;
        }

        let mut waiting = [MaybeUninit::<u32>::uninit(); STACK_HANDLES];
        let mut length = 0;
        if total != 0 {
            let handles = (&raw const (*group).handles).read_volatile();
            for index in 0..total {
                let raw_handle = handles.add(index).read_volatile();
                let identifier = decode_handle(owner_base(group), raw_handle);
                let record = readiness_record(
                    index_base.read_volatile(),
                    record_base.read_volatile(),
                    identifier,
                );
                if prepared(&record) == 0 {
                    waiting[length].write(decode_handle(owner_base(group), raw_handle));
                    length += 1;
                }
            }
        }
        let context = scheduler.read_volatile();
        let marker = (&raw const (*group).submit_tag).read_volatile();
        submit(
            context,
            &Batch {
                handles: waiting.as_ptr().cast(),
                count: length as u32,
            },
            u32::from(marker),
            0,
        );
    }
}

#[repr(C)]
struct ContextPool {
    _00: [u8; 0x38],
    records: usize,
    stride: u32,
    _44: [u8; 0x1c],
    occupied: *const u8,
}

const _: () = {
    assert!(offset_of!(ContextPool, records) == 0x38);
    assert!(offset_of!(ContextPool, stride) == 0x40);
    assert!(offset_of!(ContextPool, occupied) == 0x60);
};

unsafe extern "win64" fn context_get(pool: *const ContextPool, packed: u32) -> usize {
    let local = packed & LOCAL_MASK;
    let index = if local == LOCAL_MASK { u32::MAX } else { local };
    // SAFETY: the guest lookup contract supplies a readable occupied bit
    // and, for an occupied slot, a live record. Stock dereferences 0 if
    // the bit is clear, so do not turn that branch into a returned null.
    unsafe {
        let bit_pattern = (&raw const (*pool).occupied).read_volatile();
        let occupied = bit_pattern
            .wrapping_add((index >> 3) as usize)
            .read_volatile();
        let record = if occupied & (1 << (index & 7)) == 0 {
            0
        } else {
            let stride = (&raw const (*pool).stride).read_volatile();
            (&raw const (*pool).records)
                .read_volatile()
                .wrapping_add(index.wrapping_mul(stride) as usize)
        };
        // Rust would treat a read through address zero as undefined. Match
        // the guest load (including its access violation) at the machine level.
        let value: usize;
        core::arch::asm!("mov {value}, [{record}]", record = in(reg) record, value = lateout(reg) value,
                         options(readonly, nostack, preserves_flags));
        value
    }
}

#[repr(C)]
struct Successors {
    _00: [u8; 0x94],
    cursor: u32,
    _98: [u8; 0x0c],
    count: i32,
    finish_context: usize,
    finish_node: usize,
    preserve_cursor: u8,
    active: u8,
}

const _: () = {
    assert!(offset_of!(Successors, cursor) == 0x94);
    assert!(offset_of!(Successors, count) == 0xa4);
    assert!(offset_of!(Successors, finish_context) == 0xa8);
    assert!(offset_of!(Successors, finish_node) == 0xb0);
    assert!(offset_of!(Successors, preserve_cursor) == 0xb8);
    assert!(offset_of!(Successors, active) == 0xb9);
};

type ReleaseList = unsafe extern "win64" fn(*mut Successors);
type FinishNode = unsafe extern "win64" fn(usize, usize, usize, u32, u32);

unsafe extern "win64" fn release_successors(
    successors: *mut Successors,
    category: u32,
    flag_bits: u32,
    continuation: usize,
) {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    // SAFETY: verified Win64 entries and guest-owned list.
    unsafe {
        release_successors_with(
            successors,
            category,
            flag_bits,
            continuation,
            transmute::<usize, ReleaseList>(base + RELEASE_LIST),
            transmute::<usize, FinishNode>(base + FINISH_NODE),
        );
    }
}

unsafe fn release_successors_with(
    successors: *mut Successors,
    category: u32,
    flag_bits: u32,
    continuation: usize,
    release_list: ReleaseList,
    finish_node: FinishNode,
) {
    // SAFETY: the guest caller owns this list. Positive lists use the
    // original pool recycling path, including its optional callback.
    unsafe {
        (&raw mut (*successors).active).write_volatile(0);
        if (&raw const (*successors).count).read_volatile() > 0 {
            release_list(successors);
        } else {
            if (&raw const (*successors).preserve_cursor).read_volatile() == 0 {
                (&raw mut (*successors).cursor).write_volatile(0);
            }
            (&raw mut (*successors).count).write_volatile(0);
        }
        let context = (&raw const (*successors).finish_context).read_volatile();
        let node = (&raw const (*successors).finish_node).read_volatile();
        finish_node(context, node, continuation, category, flag_bits);
    }
}

#[repr(C)]
struct ReleasedHandle {
    pool_id: u32,
    references: AtomicU8,
    active: u8,
    _06: [u8; 2],
}

const _: () = {
    assert!(offset_of!(ReleasedHandle, references) == 4);
    assert!(offset_of!(ReleasedHandle, active) == 5);
    assert!(size_of::<ReleasedHandle>() == 8);
};

type ReleaseByte = unsafe extern "win64" fn(usize, *mut ReleasedHandle, usize, *mut u8);

unsafe extern "win64" fn release_byte(
    context: usize,
    raw_handle: *mut ReleasedHandle,
    waiting: usize,
    wake: *mut u8,
) {
    // SAFETY: guest passes an 8-byte pool handle. The returning thread that
    // changes references from 1 to 0 owns the remaining release writes.
    unsafe {
        release_byte_with(
            context,
            raw_handle,
            waiting,
            wake,
            |context, raw_handle, waiting, wake| {
                let base = IMAGE_BASE.load(Ordering::Acquire);
                transmute::<usize, ReleaseByte>(base + RELEASE_POOL_CHAIN)(
                    context, raw_handle, waiting, wake,
                );
            },
        );
    }
}

unsafe fn release_byte_with(
    context: usize,
    raw_handle: *mut ReleasedHandle,
    waiting: usize,
    wake: *mut u8,
    release_pool_chain: impl FnOnce(usize, *mut ReleasedHandle, usize, *mut u8),
) {
    // SAFETY: this is the guest's locked wrapping byte decrement. Keep the
    // store and pool-id read on the zero transition in guest order.
    unsafe {
        if (*raw_handle).references.fetch_sub(1, Ordering::SeqCst) == 1 {
            (&raw mut (*raw_handle).active).write_volatile(0);
            if (&raw const (*raw_handle).pool_id).read_volatile() != 0xffff {
                release_pool_chain(context, raw_handle, waiting, wake);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;
    use std::ptr::null_mut;
    use std::slice;
    use std::sync::atomic::AtomicU32;

    #[derive(Default)]
    struct CapturedBatch {
        handles: Vec<u32>,
        calls: usize,
        tag: u32,
        flags: u32,
    }

    unsafe extern "win64" fn capture_submit(
        scheduler: usize,
        batch: *const Batch,
        marker: u32,
        flag_bits: u32,
    ) {
        let output = unsafe { &mut *(scheduler as *mut CapturedBatch) };
        let list = unsafe { &*batch };
        output
            .handles
            .extend_from_slice(unsafe { slice::from_raw_parts(list.handles, list.count as usize) });
        output.calls += 1;
        output.tag = marker;
        output.flags = flag_bits;
    }

    unsafe extern "win64" fn filtered(record: *const u32) -> u8 {
        u8::from(unsafe { record.read() } == 0x20)
    }

    fn group_for(holder: &GroupOwner, handles: &[u32]) -> Group {
        Group {
            _00: [0; 8],
            owner: holder,
            _10: [0; 0x7c],
            count: handles.len() as u32,
            handles: handles.as_ptr(),
            _98: [0; 0xc4],
            submit_tag: 0xfedc,
        }
    }

    fn capture(group: &Group, prepared: Ready) -> (CapturedBatch, usize) {
        let mut output = CapturedBatch::default();
        let scheduler = (&mut output as *mut CapturedBatch) as usize;
        let mut fallback_calls = 0;
        // A signed -4 byte pointer delta translates an ID to ID - 1.
        unsafe {
            kick_group(
                group,
                &scheduler,
                &0x1000,
                &0x1004,
                prepared,
                capture_submit,
                || fallback_calls += 1,
            )
        };
        (output, fallback_calls)
    }

    #[test]
    fn group_empty_submits_zero_without_reading_null_owner_or_list() {
        let mut group = group_for(
            &GroupOwner {
                _00: [0; 8],
                id_base: 0,
            },
            &[],
        );
        group.owner = ptr::null();
        group.handles = ptr::null();
        let (output, fallback) = capture(&group, filtered);
        assert_eq!(
            (
                output.calls,
                output.handles.len(),
                output.tag,
                output.flags,
                fallback
            ),
            (1, 0, 0xfedc, 0, 0)
        );
    }

    #[test]
    fn group_preserves_zero_sentinel_duplicates_and_survivor_order() {
        let holder = GroupOwner {
            _00: [0; 8],
            id_base: 0x20,
        };
        let handles = [
            0x8000_0000,
            0x40c0_0001,
            0x1a,
            LOCAL_MASK,
            0,
            0x0fff_ffff,
            2,
        ];
        let (output, fallback) = capture(&group_for(&holder, &handles), filtered);
        assert_eq!(fallback, 0);
        assert_eq!(output.calls, 1);
        assert_eq!(output.handles, [0x20, 0x3a, 0x1f, 0x20, 0x1f, 0x22]);
        assert_eq!(decode_handle(0, LOCAL_MASK), GLOBAL_MASK);
        assert_eq!(
            readiness_record(0x1000, 0x1004, GLOBAL_MASK),
            GLOBAL_MASK - 1
        );
        assert_eq!(decode_handle(u32::MAX, 1), 0);
    }

    #[test]
    fn group_rereads_owner_after_guest_readiness_callback() {
        thread_local! { static OWNER: std::cell::Cell<*mut GroupOwner> = const { std::cell::Cell::new(null_mut()) }; }
        unsafe extern "win64" fn mutate_owner(record: *const u32) -> u8 {
            assert_eq!(unsafe { record.read() }, 9);
            OWNER.with(|holder| unsafe { (&raw mut (*holder.get()).id_base).write(20) });
            0
        }
        let mut holder = GroupOwner {
            _00: [0; 8],
            id_base: 10,
        };
        let handles = [0];
        // Keep the raw owner pointer derived from the mutable reference.
        let owner_pointer = &raw mut holder;
        let mut group = group_for(&holder, &handles);
        group.owner = owner_pointer;
        OWNER.with(|cell| cell.set(owner_pointer));
        let (output, fallback) = capture(&group, mutate_owner);
        OWNER.with(|cell| cell.set(null_mut()));
        assert_eq!((output.handles, fallback), (vec![20], 0));
    }

    #[test]
    fn group_stack_limit_keeps_all_handles_and_larger_lists_use_the_original() {
        let holder = GroupOwner {
            _00: [0; 8],
            id_base: 0x20,
        };
        let handles = [0; STACK_HANDLES];
        let mut group = group_for(&holder, &handles);
        let (output, fallback) = capture(&group, filtered);
        assert_eq!(
            (output.calls, output.handles, fallback),
            (1, vec![0x20; STACK_HANDLES], 0)
        );

        group.count += 1;
        group.handles = ptr::null();
        let (output, fallback) = capture(&group, filtered);
        assert_eq!((output.calls, fallback), (0, 1));
    }

    #[test]
    fn context_ignores_upper_bits_and_uses_wrapping_32_bit_stride() {
        let mut records = [0usize; 10];
        records[2] = 0x5678;
        records[9] = 0x1234;
        let occupied = [0, 2];
        let mut pool = ContextPool {
            _00: [0; 0x38],
            records: records.as_ptr() as usize,
            stride: size_of::<usize>() as u32,
            _44: [0; 0x1c],
            occupied: occupied.as_ptr(),
        };
        assert_eq!(unsafe { context_get(&pool, 0xfec0_0009) }, 0x1234);
        pool.stride = 0x8000_0008;
        let occupied = [0b100];
        pool.occupied = occupied.as_ptr();
        assert_eq!(unsafe { context_get(&pool, 2) }, 0x5678);
    }

    #[test]
    fn context_sentinel_uses_the_last_bit_and_wraps_the_record_offset() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc,
            VirtualFree,
        };

        // The -1 sentinel tests bit 7 at byte 0x1fffffff. Reserve the
        // address range and commit only the one page that the lookup reads.
        const BITSET_BYTES: usize = 1 << 29;
        const PAGE: usize = 4096;
        unsafe {
            let bit_pattern =
                VirtualAlloc(ptr::null(), BITSET_BYTES, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!bit_pattern.is_null());
            let end_page = bit_pattern.add(BITSET_BYTES - PAGE);
            let committed = VirtualAlloc(end_page.cast(), PAGE, MEM_COMMIT, PAGE_READWRITE);
            assert_eq!(committed, end_page.cast());
            bit_pattern.add(BITSET_BYTES - 1).write(0x80);
            let value = 0x1234usize;
            let stride = 24u32;
            let pool = ContextPool {
                _00: [0; 0x38],
                records: ((&value as *const usize) as usize)
                    .wrapping_sub(u32::MAX.wrapping_mul(stride) as usize),
                stride,
                _44: [0; 0x1c],
                occupied: bit_pattern,
            };
            let result = context_get(&pool, u32::MAX);
            assert_ne!(VirtualFree(bit_pattern.cast(), 0, MEM_RELEASE), 0);
            assert_eq!(result, value);
        }
    }

    #[derive(Default)]
    struct Finish {
        calls: AtomicU32,
        args: [usize; 4],
    }

    unsafe extern "win64" fn finish(
        context: usize,
        node: usize,
        continuation: usize,
        category: u32,
        flag_bits: u32,
    ) {
        let result = unsafe { &mut *(context as *mut Finish) };
        result.args = [node, continuation, category as usize, flag_bits as usize];
        result.calls.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "win64" fn recycle(successors: *mut Successors) {
        assert_eq!(unsafe { (&raw const (*successors).active).read() }, 0);
        unsafe {
            (&raw mut (*successors).count).write(0);
            (&raw mut (*successors).finish_node).write(99);
        }
    }

    #[test]
    fn successors_fast_empty_negative_and_guest_nonempty_follow_the_same_finish_order() {
        for (total, chosen_mode, cursor, node) in [(0, 0, 0, 88), (-1, 2, 42, 88), (1, 0, 42, 99)] {
            let mut output = Finish::default();
            let mut successors = Successors {
                _00: [0; 0x94],
                cursor: 42,
                _98: [0; 0x0c],
                count: total,
                finish_context: (&mut output as *mut Finish) as usize,
                finish_node: 88,
                preserve_cursor: chosen_mode,
                active: 1,
            };
            unsafe {
                release_successors_with(&mut successors, 0xfeed, 0xdead, 55, recycle, finish)
            };
            assert_eq!(
                (successors.count, successors.cursor, successors.active),
                (0, cursor, 0)
            );
            assert_eq!(output.calls.load(Ordering::Relaxed), 1);
            assert_eq!(output.args, [node, 55, 0xfeed, 0xdead]);
        }
    }

    fn handle(pool_id: u32, references: u8) -> ReleasedHandle {
        ReleasedHandle {
            pool_id,
            references: AtomicU8::new(references),
            active: 0xa5,
            _06: [0x91, 0x92],
        }
    }

    #[test]
    fn byte_release_wraps_and_only_wakes_on_zero_with_a_live_pool_id() {
        for (pool_id, total, later, active, expect_wake) in [
            (0xffff, 1, 0, 0, false),
            (0x1ffff, 1, 0, 0, true),
            (0, 1, 0, 0, true),
            (0, 2, 1, 0xa5, false),
            (0, 0, 255, 0xa5, false),
        ] {
            let mut slot = handle(pool_id, total);
            let p = &raw mut slot;
            let mut wake = 0;
            unsafe {
                release_byte_with(13, p, 37, &mut wake, |context, slot, waiting, wake| {
                    assert_eq!((context, slot, waiting), (13, p, 37));
                    assert_eq!((*slot).active, 0);
                    *wake = 1;
                });
            }
            assert_eq!(
                (
                    slot.references.load(Ordering::Relaxed),
                    slot.active,
                    wake != 0
                ),
                (later, active, expect_wake)
            );
            assert_eq!(slot.pool_id, pool_id);
            assert_eq!(slot._06, [0x91, 0x92]);
        }
    }

    #[test]
    fn byte_release_has_one_zero_transition_under_contention() {
        use std::cell::UnsafeCell;
        struct Shared(UnsafeCell<ReleasedHandle>);
        // SAFETY: all eight threads access references atomically, and only
        // the thread that decrements 1 to 0 accesses the other fields.
        unsafe impl Sync for Shared {}
        let slot = Shared(UnsafeCell::new(handle(7, 240)));
        let begin = std::sync::Barrier::new(8);
        let wakes = AtomicU32::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let (slot, begin, wakes) = (&slot, &begin, &wakes);
                scope.spawn(move || {
                    begin.wait();
                    for _ in 0..30 {
                        unsafe {
                            release_byte_with(0, slot.0.get(), 0, null_mut(), |_, _, _, _| {
                                wakes.fetch_add(1, Ordering::Relaxed);
                            });
                        }
                    }
                });
            }
        });
        let slot = slot.0.into_inner();
        assert_eq!(
            (
                slot.references.into_inner(),
                slot.active,
                wakes.into_inner()
            ),
            (0, 0, 1)
        );
    }

    #[test]
    fn concurrent_group_producers_keep_batches_intact_when_submit_blocks() {
        type Channel = std::sync::mpsc::SyncSender<Vec<u32>>;
        unsafe extern "win64" fn publish(scheduler: usize, batch: *const Batch, _: u32, _: u32) {
            let sender = unsafe { &*(scheduler as *const Channel) };
            let batch = unsafe { &*batch };
            let handles = unsafe { slice::from_raw_parts(batch.handles, batch.count as usize) };
            sender.send(handles.to_vec()).expect("consumer is live");
        }

        // A synthetic bounded consumer checks the ABI and batch lifetimes
        // while publication blocks. The retail bucket queue stays in the guest.
        let (send, receive) = std::sync::mpsc::sync_channel::<Vec<u32>>(1);
        let mut visited = [false; 400];
        std::thread::scope(|scope| {
            for producer in 0..4 {
                let send = send.clone();
                scope.spawn(move || {
                    let scheduler = (&send as *const Channel) as usize;
                    for batch in 0..100 {
                        let holder = GroupOwner {
                            _00: [0; 8],
                            id_base: 1000 + producer * 100 + batch,
                        };
                        let handles = [0, 0, 1, 2];
                        let group = group_for(&holder, &handles);
                        unsafe {
                            kick_group(
                                &group,
                                &scheduler,
                                &0,
                                &0,
                                filtered,
                                publish,
                                || unreachable!(),
                            )
                        };
                    }
                });
            }
            drop(send);
            for batch in receive {
                let identifier = batch[0];
                assert_eq!(
                    batch,
                    [identifier, identifier, identifier + 1, identifier + 2]
                );
                let visited = &mut visited[(identifier - 1000) as usize];
                assert!(!*visited);
                *visited = true;
            }
        });
        assert!(visited.into_iter().all(|batch| batch));
    }

    struct Executable(*mut u8);

    impl Executable {
        fn from_bytes(raw_bytes: &[u8]) -> Self {
            use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
            use windows_sys::Win32::System::Memory::{
                MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc,
                VirtualProtect,
            };
            use windows_sys::Win32::System::Threading::GetCurrentProcess;
            unsafe {
                let p = VirtualAlloc(
                    ptr::null(),
                    raw_bytes.len(),
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_READWRITE,
                );
                assert!(!p.is_null());
                let current = Self(p.cast());
                ptr::copy_nonoverlapping(raw_bytes.as_ptr(), current.0, raw_bytes.len());
                let mut previous = 0;
                assert_ne!(
                    VirtualProtect(p, raw_bytes.len(), PAGE_EXECUTE_READ, &mut previous),
                    0
                );
                assert_ne!(
                    FlushInstructionCache(GetCurrentProcess(), p, raw_bytes.len()),
                    0
                );
                current
            }
        }

        fn address(&self) -> usize {
            self.0 as usize
        }
    }

    impl Drop for Executable {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn toggle_and_prologue_guard_fail_closed() {
        let digest = super::super::RETAIL_BUILD;
        assert!(enabled(digest, Some(OsStr::new("1"))));
        for value in [None, Some(""), Some("0"), Some("true"), Some(" 1")] {
            assert!(!enabled(digest, value.map(OsStr::new)));
        }
        assert!(!enabled("unsupported", Some(OsStr::new("1"))));

        let mut incorrect = CONTEXT_ENTRY;
        incorrect[12] ^= 1;
        let memory = Executable::from_bytes(&incorrect);
        unsafe {
            replace_entry(
                memory.address(),
                CONTEXT_ENTRY,
                context_get as *const () as usize,
            )
        };
        assert_eq!(unsafe { memory.0.cast::<[u8; 17]>().read() }, incorrect);
        let memory = Executable::from_bytes(&CONTEXT_ENTRY);
        unsafe {
            replace_entry(
                memory.address(),
                CONTEXT_ENTRY,
                context_get as *const () as usize,
            )
        };
        let expected = entry_jump::<17>(context_get as *const () as usize);
        assert_eq!(unsafe { memory.0.cast::<[u8; 17]>().read() }, expected);
    }

    #[test]
    #[ignore = "requires the verified Scarlett image via VELO_TEST_SCARLETT_EXE or ../re-db/scarlett.exe"]
    fn retail_leaf_oracle_and_synthetic_cost() {
        use std::hint::black_box;
        use std::path::PathBuf;
        use std::time::Instant;
        let file_path = std::env::var_os("VELO_TEST_SCARLETT_EXE")
            .map(PathBuf::from)
            .unwrap_or_else(|| "../re-db/scarlett.exe".into());
        let picture = std::fs::read(file_path).expect("read the source PE");
        assert_eq!(
            blake3::hash(&picture).to_hex().as_str(),
            super::super::RETAIL_BUILD
        );
        let details = velo_pe::ImageInfo::parse(&picture).expect("parse the source PE");
        let code = |image_offset, length| {
            let displacement = details
                .rva_to_file_offset(image_offset as u32)
                .expect("mapped PE code RVA") as usize;
            &picture[displacement..displacement + length]
        };
        assert_eq!(code(GROUP_KICK, GROUP_ENTRY.len()), GROUP_ENTRY);
        assert_eq!(code(CONTEXT_GET, CONTEXT_ENTRY.len()), CONTEXT_ENTRY);
        assert_eq!(
            code(RELEASE_SUCCESSORS, SUCCESSORS_ENTRY.len()),
            SUCCESSORS_ENTRY
        );
        assert_eq!(code(RELEASE_BYTE, BYTE_ENTRY.len()), BYTE_ENTRY);

        // 0x4d9edb0 jumps to the adjacent position-independent 0x4d9ede0.
        let decoder = Executable::from_bytes(code(0x4d9_edb0, 0x39));
        let stock_decode: unsafe extern "win64" fn(u32, *mut u32, u32) =
            unsafe { transmute(decoder.address()) };
        for base in [0, 1, 0x20, GLOBAL_MASK, u32::MAX] {
            for raw_handle in [0, 1, LOCAL_MASK - 1, LOCAL_MASK, 0x8040_0000, u32::MAX] {
                let mut actual = u32::MAX;
                unsafe { stock_decode(base, &mut actual, raw_handle) };
                assert_eq!(decode_handle(base, raw_handle), actual);
            }
        }

        // Preserve the relative call to adjacent 0x4da24a0 and all its branches.
        let getter = Executable::from_bytes(code(CONTEXT_GET, 0x8e));
        let stock_get: unsafe extern "win64" fn(*const ContextPool, u32) -> usize =
            unsafe { transmute(getter.address()) };
        let mut records = [0usize; 64];
        for (index, record) in records.iter_mut().enumerate() {
            *record = 0x1234 + index;
        }
        let occupied = [0xff; 8];
        let pool = ContextPool {
            _00: [0; 0x38],
            records: records.as_ptr() as usize,
            stride: size_of::<usize>() as u32,
            _44: [0; 0x1c],
            occupied: occupied.as_ptr(),
        };
        for index in 0..64 {
            for marker in [0, 0x400000, 0xfc00_0000] {
                unsafe {
                    assert_eq!(
                        stock_get(&pool, marker | index),
                        context_get(&pool, marker | index)
                    )
                };
            }
        }

        unsafe extern "win64" fn mark_wake(
            context: usize,
            slot: *mut ReleasedHandle,
            waiting: usize,
            wake: *mut u8,
        ) {
            unsafe {
                (*slot).pool_id = (context + waiting) as u32;
                *wake = 1;
            }
        }
        // Keep the exact byte-decrement leaf, with a harness at its existing
        // branch destination to observe the handoff without a title pool.
        let mut byte = code(RELEASE_BYTE, 0x20).to_vec();
        byte.extend(entry_jump::<14>(mark_wake as *const () as usize));
        let decrement = Executable::from_bytes(&byte);
        let stock_byte: ReleaseByte = unsafe { transmute(decrement.address()) };
        for identifier in [0, 0xffff, 0x1ffff, u32::MAX] {
            for total in 0..=u8::MAX {
                let (mut stock, mut native) =
                    (handle(identifier, total), handle(identifier, total));
                let (mut stock_wake, mut native_wake) = (0, 0);
                unsafe {
                    stock_byte(13, &mut stock, 37, &mut stock_wake);
                    release_byte_with(
                        13,
                        &mut native,
                        37,
                        &mut native_wake,
                        |first, second, c, d| mark_wake(first, second, c, d),
                    );
                }
                let current_state = |slot: ReleasedHandle| {
                    (
                        slot.pool_id,
                        slot.references.into_inner(),
                        slot.active,
                        slot._06,
                    )
                };
                assert_eq!(current_state(native), current_state(stock));
                assert_eq!(native_wake, stock_wake);
            }
        }

        // Compare identical indirect Win64 call sites with each thread
        // looking up hot records in the shared immutable fixture.
        fn cost(
            pool: &ContextPool,
            get: unsafe extern "win64" fn(*const ContextPool, u32) -> usize,
            threads: usize,
        ) -> f64 {
            const CALLS: u32 = 1_000_000;
            let begin = std::sync::Barrier::new(threads + 1);
            let address = pool as *const ContextPool as usize;
            std::thread::scope(|scope| {
                for _ in 0..threads {
                    let begin = &begin;
                    scope.spawn(move || {
                        let get = black_box(get);
                        begin.wait();
                        for index in 0..CALLS {
                            black_box(unsafe {
                                get(
                                    black_box(address) as *const ContextPool,
                                    black_box(index & 63),
                                )
                            });
                        }
                    });
                }
                let location = Instant::now();
                begin.wait();
                location
            })
            .elapsed()
            .as_nanos() as f64
                / (f64::from(CALLS) * threads as f64)
        }
        for threads in [1, 4] {
            let (mut stock, mut native) = (Vec::new(), Vec::new());
            for _ in 0..7 {
                stock.push(cost(&pool, stock_get, threads));
                native.push(cost(&pool, context_get, threads));
            }
            stock.sort_by(f64::total_cmp);
            native.sort_by(f64::total_cmp);
            println!(
                "{threads} thread(s), getter wall ns/call: guest {:.3}, native {:.3}",
                stock[3], native[3]
            );
        }
    }
}
