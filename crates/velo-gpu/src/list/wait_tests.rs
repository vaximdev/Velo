use super::host_list;
use crate::device;
use crate::fence;
use crate::fence::FENCE_IIDS;
use crate::object;
use crate::queue;
use std::mem::transmute;
use std::ptr::null;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_COPY, D3D12_COMMAND_LIST_TYPE_DIRECT,
    D3D12_COMMAND_QUEUE_DESC, D3D12_COMPARISON_FUNC_EQUAL,
};

use super::{
    ALLOCATOR_IIDS, LIST_FUNCTIONS, LIST_IIDS, List, NEWER_LIST_FUNCTIONS, Object, PAGEABLE_IIDS,
    S_OK, This, Written, close, create_allocator, defer_write, new_list,
};
use crate::host::wait_test_support::{QueueGate, adapter_name, queue_state};
use crate::host::{Host, host, late};
use crate::queue::{Releaser, release_held};
use crate::queues::{COMPUTE, GRAPHICS, for_kind};

const DIRECT: u32 = D3D12_COMMAND_LIST_TYPE_DIRECT.0 as u32;
const COMPUTE_KIND: u32 = D3D12_COMMAND_LIST_TYPE_COMPUTE.0 as u32;
const EQUAL: u32 = D3D12_COMPARISON_FUNC_EQUAL.0 as u32;
const TIMEOUT: Duration = Duration::from_secs(5);
const COPY_KIND: u32 = D3D12_COMMAND_LIST_TYPE_COPY.0 as u32;
static QUEUE_TEST: Mutex<()> = Mutex::new(());

struct GuestObject(This);

impl GuestObject {
    fn slot(&self, index: usize) -> *const () {
        // All object pointers are live, and the test names slots in the
        // applicable guest interface table.
        unsafe { *(*self.0).table().add(index) }
    }
}

impl Drop for GuestObject {
    fn drop(&mut self) {
        let release: extern "system" fn(This) -> u32 = unsafe { transmute(self.slot(2)) };
        release(self.0);
    }
}

fn queue(category: u32) -> GuestObject {
    let descriptor = D3D12_COMMAND_QUEUE_DESC {
        Type: match category {
            COMPUTE_KIND => D3D12_COMMAND_LIST_TYPE_COMPUTE,
            COPY_KIND => D3D12_COMMAND_LIST_TYPE_COPY,
            _ => D3D12_COMMAND_LIST_TYPE_DIRECT,
        },
        ..Default::default()
    };
    let mut result = null();
    assert_eq!(
        queue::create(
            null(),
            (&raw const descriptor).cast(),
            &PAGEABLE_IIDS[0],
            &mut result,
        ),
        S_OK
    );
    GuestObject(result)
}

fn list(category: u32, newer: bool) -> GuestObject {
    let mut allocator = null();
    assert_eq!(
        create_allocator(null(), category, &ALLOCATOR_IIDS[0], &mut allocator),
        S_OK
    );
    let allocator = GuestObject(allocator);
    let mut result = null();
    assert_eq!(
        new_list(category, allocator.0, null(), &LIST_IIDS[0], &mut result),
        S_OK
    );
    // Select the guest interface independently of the global title profile.
    // The test owns the only reference and restores its count below.
    unsafe {
        (*result.cast_mut().cast::<List>()).object = Object::new(if newer {
            &NEWER_LIST_FUNCTIONS
        } else {
            &LIST_FUNCTIONS
        });
    }
    object::add_ref(result);
    assert!(host_list(result).is_some());
    GuestObject(result)
}

fn submit(queue: &GuestObject, guest_object: &GuestObject) {
    assert_eq!(close(guest_object.0), S_OK);
    let execute: extern "system" fn(This, u32, *const This) = unsafe { transmute(queue.slot(10)) };
    execute(queue.0, 1, &guest_object.0);
}

struct GuestWords {
    word: AtomicU64,
    count: AtomicU64,
}

impl GuestWords {
    const fn new(data_word: u64) -> Self {
        Self {
            word: AtomicU64::new(data_word),
            count: AtomicU64::new(0),
        }
    }

    fn address(&self) -> u64 {
        self.word.as_ptr() as u64
    }

    fn count(&self) -> u64 {
        self.count.load(Ordering::Acquire)
    }

    fn increment_after(&'static self, guest_object: &GuestObject) {
        static ONE: u64 = 1;
        defer_write(
            guest_object.0,
            self.count.as_ptr() as u64,
            Written::Add((&raw const ONE) as usize),
            8,
        );
    }
}

fn submit_wait32(queue: &GuestObject, newer: bool, data_words: &'static GuestWords, bit_mask: u32) {
    let list = list(DIRECT, newer);
    let wait: extern "system" fn(This, u64, u32, u32, u32, u32) =
        unsafe { transmute(list.slot(if newer { 73 } else { 71 })) };
    wait(list.0, data_words.address(), EQUAL, 1, bit_mask, 0);
    data_words.increment_after(&list);
    submit(queue, &list);
}

fn pump() {
    release_held(false, Releaser::Queue);
}

fn check_runs_once(host: &Host, data_words: &GuestWords, case: &str) {
    let deadline = Instant::now() + TIMEOUT;
    while data_words.count() == 0 && Instant::now() < deadline {
        pump();
        sleep(Duration::from_millis(1));
    }
    assert_eq!(data_words.count(), 1, "{case}");
    let signalled = queue_state(host, GRAPHICS).signalled;
    pump();
    assert_eq!(
        queue_state(host, GRAPHICS).signalled,
        signalled,
        "{case}: repeat poll"
    );
    assert_eq!(data_words.count(), 1, "{case}: repeat poll");
    println!("{case}: guest counter 1 after the command and after a repeat poll");
}

fn check_held(host: &Host, data_words: &GuestWords, signalled: u64, case: &str) {
    pump();
    assert_eq!(data_words.count(), 0, "{case}");
    assert_eq!(
        queue_state(host, GRAPHICS).signalled,
        signalled,
        "{case}: consumer submitted"
    );
    println!("{case}: guest counter 0 after processing ready work");
}

fn check_gpu_producer(host: &Host, consumer: &GuestObject) {
    // The relay can retain these addresses until completion, including
    // when an assertion fails on the test thread.
    static WORDS: GuestWords = GuestWords::new(0x0001_0000);

    let producer = queue(COMPUTE_KIND);
    let producer_list = list(COMPUTE_KIND, false);
    let graphics_before = queue_state(host, GRAPHICS).signalled;
    submit_wait32(consumer, false, &WORDS, 0xffff);
    check_held(
        host,
        &WORDS,
        graphics_before,
        "cross-queue wait before the producer",
    );

    let write: extern "system" fn(This, u64, u32, u32, u32) =
        unsafe { transmute(producer_list.slot(69)) };
    write(producer_list.0, WORDS.address(), 0x1234_0001, 0, 0);

    let compute_before = queue_state(host, COMPUTE).signalled;
    let gate = QueueGate::new(host, COMPUTE, TIMEOUT);
    submit(&producer, &producer_list);

    let compute = queue_state(host, COMPUTE);
    let graphics = queue_state(host, GRAPHICS);
    assert!(
        compute.signalled > compute_before,
        "producer was not submitted"
    );
    assert!(
        graphics.signalled > graphics_before,
        "pending masked write did not release the consumer"
    );
    assert!(
        compute_before < graphics.waited_for_other
            && graphics.waited_for_other <= compute.signalled,
        "consumer did not wait for the producer's fence: {compute:?}, {graphics:?}",
    );
    assert!(
        compute.completed < graphics.waited_for_other,
        "producer finished before the gate opened"
    );
    assert!(
        graphics.completed < graphics.signalled,
        "consumer finished while the gate was closed"
    );
    assert_eq!(WORDS.count(), 0, "consumer ran while the gate was closed");
    assert!(
        gate.is_closed(),
        "the test gate timed out during submission"
    );
    println!(
        "cross-queue wait: producer and consumer submitted, guest counter 0 with producer held"
    );

    drop(gate);
    check_runs_once(host, &WORDS, "cross-queue wait after producer completion");
}

#[test]
#[ignore = "requires a D3D12 adapter with enhanced barriers and two host queues"]
fn wait32_mask_on_guest_queues() {
    let _serial = QUEUE_TEST.lock().unwrap_or_else(|error| error.into_inner());
    let host = host().expect("a D3D12 device with enhanced barriers");
    println!("D3D12 adapter: {}", adapter_name(host));
    assert!(late(), "test requires deferred submissions");
    assert_eq!(
        for_kind(COMPUTE_KIND),
        COMPUTE,
        "test requires separate host queues"
    );
    let consumer = queue(DIRECT);

    static LEGACY: GuestWords = GuestWords::new(0xabcd_0001);
    static NEWER: GuestWords = GuestWords::new(0xabcd_0001);
    submit_wait32(&consumer, false, &LEGACY, 0xffff);
    check_runs_once(host, &LEGACY, "legacy table masked EQUAL");
    submit_wait32(&consumer, true, &NEWER, 0xffff);
    check_runs_once(host, &NEWER, "newer table masked EQUAL");

    static CPU_PUBLISHED: GuestWords = GuestWords::new(0x0001_0000);
    let earlier = queue_state(host, GRAPHICS).signalled;
    submit_wait32(&consumer, false, &CPU_PUBLISHED, 0xffff);
    check_held(
        host,
        &CPU_PUBLISHED,
        earlier,
        "masked EQUAL with only high bits set",
    );
    CPU_PUBLISHED.word.store(0x1234_0001, Ordering::Release);
    check_runs_once(host, &CPU_PUBLISHED, "masked EQUAL after CPU publication");

    static WIDE: GuestWords = GuestWords::new(0x0000_0002_0000_0001);
    let wide_list = list(DIRECT, false);
    let wait: extern "system" fn(This, u64, u32, u64, u32) =
        unsafe { transmute(wide_list.slot(72)) };
    let reference = 0x0000_0001_0000_0001;
    wait(wide_list.0, WIDE.address(), EQUAL, reference, 0);
    WIDE.increment_after(&wide_list);
    let earlier = queue_state(host, GRAPHICS).signalled;
    submit(&consumer, &wide_list);
    check_held(
        host,
        &WIDE,
        earlier,
        "64-bit EQUAL with differing high bits",
    );
    WIDE.word.store(reference, Ordering::Release);
    check_runs_once(host, &WIDE, "64-bit EQUAL after exact CPU publication");

    check_gpu_producer(host, &consumer);

    static ZERO_MASK: GuestWords = GuestWords::new(0xffff_ffff);
    let earlier = queue_state(host, GRAPHICS).signalled;
    submit_wait32(&consumer, false, &ZERO_MASK, 0);
    check_held(
        host,
        &ZERO_MASK,
        earlier,
        "zero mask with a nonzero reference",
    );
}

fn fence() -> GuestObject {
    let mut result = null();
    assert_eq!(
        fence::create(null(), 0, 0, &FENCE_IIDS[0], &mut result),
        S_OK
    );
    GuestObject(result)
}

fn fence_call(queue: &GuestObject, slot: usize, fence: &GuestObject, value: u64) {
    let index = if device::newer() { slot + 2 } else { slot };
    let call: extern "system" fn(This, This, u64) -> i32 = unsafe { transmute(queue.slot(index)) };
    assert_eq!(call(queue.0, fence.0, value), S_OK);
}

fn wait(queue: &GuestObject, fence: &GuestObject, value: u64) {
    fence_call(queue, 15, fence, value);
}

fn signal(queue: &GuestObject, fence: &GuestObject, value: u64) {
    fence_call(queue, 14, fence, value);
}

#[test]
fn native_fence_wait_proof_requires_submitted_mark_and_visible_stores() {
    use crate::host::wait_test_support::signal_marks;
    let target = fence();
    assert_eq!(signal_marks(target.0, 0, 0, None), None);
    assert_eq!(signal_marks(target.0, 9, 8, None), None);
    assert_eq!(signal_marks(target.0, 9, 9, None), Some([0, 9]));
    for landing in [false, true] {
        for store in [
            Written::Value(3),
            Written::GpuTimestamp,
            Written::Mapped(8),
            Written::Answer(8),
        ] {
            assert_eq!(signal_marks(target.0, 9, 9, Some((store, landing))), None);
        }
        assert_eq!(
            signal_marks(target.0, 9, 9, Some((Written::Own(3), landing))),
            Some([0, 9])
        );
    }
}

#[test]
fn native_fence_wait_skips_stores_after_its_producer_frontier() {
    use crate::host::{FenceFallback, wait_test_support::signal_after_foreign_store};
    let target = fence();
    let another = fence();
    let disjoint = fence::gpu_address(another.0) as usize;
    let overlapping = fence::gpu_address(target.0) as usize;
    for landing in [false, true] {
        let blocker = if landing {
            FenceFallback::InHand
        } else {
            FenceFallback::PriorStore
        };
        assert_eq!(
            signal_after_foreign_store(target.0, landing, disjoint, [0, 9]),
            (Some([0, 9]), None)
        );
        assert_eq!(
            signal_after_foreign_store(target.0, landing, disjoint, [7, 9]),
            (None, Some(blocker))
        );
        let overlap_reason = landing.then_some(FenceFallback::InHand);
        assert_eq!(
            signal_after_foreign_store(target.0, landing, overlapping, [0, 9]),
            (None, overlap_reason)
        );
    }
}

#[test]
fn native_fence_wait_write_guards_are_independent() {
    use crate::host::wait_test_support::write_marks;
    let target = fence();
    let another = fence();
    let location = fence::gpu_address(target.0) as usize;
    let earlier = (fence::gpu_address(another.0) as usize, Written::Value(1), 8);
    let exact = (location, Written::Value(9), 8);
    let marks = |writes: &[_]| write_marks(target.0, writes);
    assert_eq!(marks(&[exact]), Some([0, 9]));
    assert_eq!(marks(&[earlier, exact]), None);
    assert_eq!(marks(&[(location, Written::Value(9), 4)]), None);
    assert_eq!(marks(&[exact, (location, Written::Value(1), 8)]), None);
    assert_eq!(marks(&[exact, exact]), None);
    assert_eq!(marks(&[(location, Written::GpuTimestamp, 8)]), None);
}

#[test]
fn native_fence_wait_defaults_off_and_accepts_opt_in() {
    let setting = std::env::var("VELO_NATIVE_FENCE_WAIT").unwrap_or_default();
    let expected = matches!(
        setting.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "yes"
    );
    assert_eq!(crate::perf_flags::native_fence_wait(), expected);
}

fn native_test_host() -> &'static Host {
    let host = host().expect("D3D12 with enhanced barriers");
    assert!(late());
    crate::host::settle_for_fence();
    host
}

fn check_native_order(host: &Host, earlier: u64, producer: u64, gate: &QueueGate) {
    // Do not pump here: a signal alone must wake the helper.
    let deadline = Instant::now() + TIMEOUT;
    while queue_state(host, GRAPHICS).signalled == earlier && Instant::now() < deadline {
        sleep(Duration::from_millis(1));
    }
    let graphics = queue_state(host, GRAPHICS);
    assert!(
        graphics.signalled > earlier,
        "consumer still held: {graphics:?}"
    );
    assert_eq!(graphics.waited_for_other, producer);
    assert!(queue_state(host, COMPUTE).completed < producer);
    assert!(graphics.completed < graphics.signalled);
    assert!(gate.is_closed());
}

#[test]
#[ignore = "requires isolated D3D12 queues with enhanced barriers"]
fn native_fence_wait_signal_first() {
    let _serial = QUEUE_TEST.lock().unwrap_or_else(|error| error.into_inner());
    let host = native_test_host();
    let producer = queue(COMPUTE_KIND);
    let consumer = queue(DIRECT);
    let fence_result = fence();
    let result = fence();
    let forwarded = fence();
    let earlier = queue_state(host, GRAPHICS).signalled;
    let gate = QueueGate::new(host, COMPUTE, TIMEOUT);
    submit(&producer, &list(COMPUTE_KIND, false));
    signal(&producer, &fence_result, 3);
    submit(&producer, &list(COMPUTE_KIND, false));
    let mark = queue_state(host, COMPUTE).signalled;
    signal(&producer, &result, 9);
    signal(&producer, &result, 2);
    // Neither a later lower fetch_max nor a second, older wait may
    // replace the stronger order. Each Wait can drain before the run.
    wait(&consumer, &result, 8);
    signal(&consumer, &forwarded, 1);
    wait(&consumer, &fence_result, 3);
    submit(&consumer, &list(DIRECT, false));
    if crate::perf_flags::native_fence_wait() {
        check_native_order(host, earlier, mark, &gate);
        let later = crate::host::late_fence_met(forwarded.0, 1, &mut None).unwrap();
        assert_eq!(later[COMPUTE], mark);
    } else {
        release_held(false, Releaser::Fence);
        assert_eq!(queue_state(host, GRAPHICS).signalled, earlier);
    }
    assert_eq!(fence::value(result.0), 0);
    assert_eq!(fence::value(forwarded.0), 0);
    assert!(gate.is_closed());
    drop(gate);
    crate::host::settle_for_fence();
    release_held(false, Releaser::Fence);
    crate::host::settle_for_fence();
    assert_eq!(fence::value(result.0), 9);
    assert_eq!(fence::value(forwarded.0), 1);
    assert!(queue_state(host, GRAPHICS).completed > earlier);
}

#[test]
#[ignore = "requires isolated D3D12 queues with enhanced barriers"]
fn native_fence_wait_signal_wakes_parked_consumer() {
    let _serial = QUEUE_TEST.lock().unwrap_or_else(|error| error.into_inner());
    let host = native_test_host();
    let producer = queue(COMPUTE_KIND);
    let consumer = queue(DIRECT);
    let target = fence();
    let earlier = queue_state(host, GRAPHICS).signalled;
    wait(&consumer, &target, 5);
    submit(&consumer, &list(DIRECT, false));
    let gate = QueueGate::new(host, COMPUTE, TIMEOUT);
    submit(&producer, &list(COMPUTE_KIND, false));
    let mark = queue_state(host, COMPUTE).signalled;
    signal(&producer, &target, 4);
    let blocked = queue(COMPUTE_KIND);
    let blocker = fence();
    wait(&blocked, &blocker, 1);
    signal(&blocked, &target, 5);
    release_held(false, Releaser::Fence);
    assert_eq!(crate::host::late_fence_met(target.0, 5, &mut None), None);
    assert_eq!(queue_state(host, GRAPHICS).signalled, earlier);
    signal(&producer, &target, 5);
    if crate::perf_flags::native_fence_wait() {
        check_native_order(host, earlier, mark, &gate);
    } else {
        release_held(false, Releaser::Fence);
        assert_eq!(queue_state(host, GRAPHICS).signalled, earlier);
    }
    assert_eq!(fence::value(target.0), 0);
    assert!(gate.is_closed());
    drop(gate);
    crate::host::settle_for_fence();
    release_held(false, Releaser::Fence);
    crate::host::settle_for_fence();
    assert!(queue_state(host, GRAPHICS).completed > earlier);
    assert_eq!(fence::value(target.0), 5);
}

#[test]
#[ignore = "requires isolated D3D12 queues with enhanced barriers"]
fn native_fence_wait_address_write() {
    let _serial = QUEUE_TEST.lock().unwrap_or_else(|error| error.into_inner());
    let host = native_test_host();
    let producer = queue(COMPUTE_KIND);
    let consumer = queue(DIRECT);
    let target = fence();
    let earlier = queue_state(host, GRAPHICS).signalled;
    let gate = QueueGate::new(host, COMPUTE, TIMEOUT);
    let commands = list(COMPUTE_KIND, false);
    defer_write(
        commands.0,
        fence::gpu_address(target.0),
        Written::Value(7),
        8,
    );
    submit(&producer, &commands);
    let mark = queue_state(host, COMPUTE).signalled;
    wait(&consumer, &target, 6);
    submit(&consumer, &list(DIRECT, false));
    if crate::perf_flags::native_fence_wait() {
        check_native_order(host, earlier, mark, &gate);
    } else {
        release_held(false, Releaser::Fence);
        assert_eq!(queue_state(host, GRAPHICS).signalled, earlier);
    }
    assert_eq!(fence::value(target.0), 0);
    assert!(gate.is_closed());
    drop(gate);
    crate::host::settle_for_fence();
    release_held(false, Releaser::Fence);
    crate::host::settle_for_fence();
    assert_eq!(fence::value(target.0), 7);
    assert!(queue_state(host, GRAPHICS).completed > earlier);
}

#[test]
#[ignore = "requires isolated D3D12 queues with enhanced barriers"]
fn native_fence_wait_reverse_and_shared_queue() {
    let _serial = QUEUE_TEST.lock().unwrap_or_else(|error| error.into_inner());
    let host = native_test_host();
    let producer = queue(DIRECT);
    for category in [COMPUTE_KIND, COPY_KIND] {
        let consumer = queue(category);
        let destination = for_kind(category);
        let target = fence();
        let gate = QueueGate::new(host, GRAPHICS, TIMEOUT);
        submit(&producer, &list(DIRECT, false));
        let mark = queue_state(host, GRAPHICS).signalled;
        let earlier = queue_state(host, destination);
        signal(&producer, &target, 7);
        wait(&consumer, &target, 7);
        submit(&consumer, &list(category, false));
        release_held(false, Releaser::Fence);
        let later = queue_state(host, destination);
        if crate::perf_flags::native_fence_wait() {
            assert!(later.signalled > earlier.signalled);
            assert!(later.completed < later.signalled);
            if destination == GRAPHICS {
                assert_eq!(later.waited_for_other, earlier.waited_for_other);
            } else {
                assert_eq!(later.waited_for_other, mark);
            }
        } else {
            assert_eq!(later.signalled, earlier.signalled);
        }
        assert!(gate.is_closed());
        drop(gate);
        crate::host::settle_for_fence();
        release_held(false, Releaser::Fence);
        crate::host::settle_for_fence();
        assert!(queue_state(host, destination).completed > earlier.signalled);
    }
}

#[test]
#[ignore = "requires isolated D3D12 queues with enhanced barriers"]
fn native_fence_wait_holds_for_earlier_title_store() {
    let _serial = QUEUE_TEST.lock().unwrap_or_else(|error| error.into_inner());
    let host = native_test_host();
    let producer = queue(COMPUTE_KIND);
    let consumer = queue(DIRECT);
    let target = fence();
    static WORD: GuestWords = GuestWords::new(0);
    let gate = QueueGate::new(host, COMPUTE, TIMEOUT);
    let commands = list(COMPUTE_KIND, false);
    defer_write(commands.0, WORD.address(), Written::Value(42), 8);
    submit(&producer, &commands);
    signal(&producer, &target, 2);
    let earlier = queue_state(host, GRAPHICS).signalled;
    wait(&consumer, &target, 2);
    submit(&consumer, &list(DIRECT, false));
    release_held(false, Releaser::Fence);
    assert_eq!(queue_state(host, GRAPHICS).signalled, earlier);
    assert_eq!(WORD.word.load(Ordering::Acquire), 0);
    assert!(gate.is_closed());
    drop(gate);
    crate::host::settle_for_fence();
    release_held(false, Releaser::Fence);
    crate::host::settle_for_fence();
    assert_eq!(WORD.word.load(Ordering::Acquire), 42);
    assert!(queue_state(host, GRAPHICS).completed > earlier);
}

#[test]
#[ignore = "requires isolated D3D12 queues with enhanced barriers"]
fn native_fence_wait_write_keeps_last_reference() {
    let _serial = QUEUE_TEST.lock().unwrap_or_else(|error| error.into_inner());
    let host = native_test_host();
    let producer = queue(COMPUTE_KIND);
    let consumer = queue(DIRECT);
    let target = fence();
    let gate = QueueGate::new(host, COMPUTE, TIMEOUT);
    let commands = list(COMPUTE_KIND, false);
    defer_write(
        commands.0,
        fence::gpu_address(target.0),
        Written::Value(4),
        8,
    );
    submit(&producer, &commands);
    wait(&consumer, &target, 4);
    submit(&consumer, &list(DIRECT, false));
    release_held(false, Releaser::Fence);
    assert!(gate.is_closed());
    // The deferred write (or the held wait with the flag off) must still
    // own the target when the title drops its final reference.
    let refs = object::add_ref(target.0);
    object::release(target.0);
    assert_eq!(refs, 3);
    drop(target);
    drop(gate);
    crate::host::settle_for_fence();
    release_held(false, Releaser::Fence);
    crate::host::settle_for_fence();
}

#[test]
fn masks_the_observed_word_only() {
    let data_word = 0x0000_0002_ABCD_0001_u64;
    use super::ValueWait;

    let wait = ValueWait {
        address: std::ptr::from_ref(&data_word) as u64,
        comparison: 3,
        reference: 1,
        mask: Some(0xffff),
    };
    assert!(wait.met());
    assert!(wait.holds_for(data_word));

    let unmasked_reference = ValueWait {
        reference: 0xABCD_0001,
        ..wait
    };
    assert!(!unmasked_reference.met());
    assert!(!unmasked_reference.holds_for(data_word));

    let zero_mask = ValueWait {
        mask: Some(0),
        ..wait
    };
    assert!(!zero_mask.holds_for(u64::MAX));
    let zero_reference = ValueWait {
        reference: 0,
        ..zero_mask
    };
    assert!(zero_reference.holds_for(u64::MAX));
}
