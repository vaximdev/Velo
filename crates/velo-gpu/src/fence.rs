//! Fences: a 64-bit value and the events waiting for it. Nothing runs on a
//! GPU yet, so only signals (the title's, later our queues') move one.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::framewaits;
use crate::host;
use crate::perf_flags;
use crate::queue;
use crate::queue::Releaser;
use std::ffi::c_void;
use std::mem;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use windows_sys::Win32;

use crate::object::{self, FENCE, HRESULT, Iid, Object, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

pub(crate) const FENCE_IIDS: [Iid; 4] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Fence {
    object: Object,
    /// Titles also read it straight from memory, at the fence's GPU
    /// address.
    value: AtomicU64,
    flags: u32,
    /// Events to set once the value reaches theirs (handles as integers).
    waiters: Mutex<Vec<(u64, usize)>>,
    /// Signalled whenever [`set`] publishes a new fence value so null-event
    /// blocking callers of `SetEventOnCompletion` wake without lost signals.
    changed: Condvar,
}

fn fence<'a>(current: This) -> &'a Fence {
    // SAFETY: called from fence methods only.
    unsafe { &*current.cast::<Fence>() }
}

pub(crate) extern "system" fn create(
    _: This,
    initial: u64,
    flags: u32,
    interface_id: *const Iid,
    current: *mut This,
) -> HRESULT {
    tracing::debug!(initial, flags, "fence: made");
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
        changed: Condvar::new(),
    });
    object::hand_out(FENCE, fence, interface_id, &FENCE_IIDS, current)
}

fn set_event(event: usize) {
    // SAFETY: the title passed an event handle.
    unsafe { Win32::System::Threading::SetEvent(event as *mut c_void) };
}

type WakeAddress = unsafe extern "system" fn(*const c_void);
type WaitAddress = unsafe extern "system" fn(*const c_void, *const c_void, usize, u32) -> i32;

struct AddressWait {
    wake: Option<WakeAddress>,
    wait: Option<WaitAddress>,
}

fn address_wait() -> &'static AddressWait {
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleHandleW, GetProcAddress, LoadLibraryW,
    };

    static API: OnceLock<AddressWait> = OnceLock::new();
    API.get_or_init(|| {
        let name = windows::core::w!("api-ms-win-core-synch-l1-2-0.dll");
        // SAFETY: NUL-terminated library and procedure names. A loaded
        // API set remains available for the life of the process.
        unsafe {
            let mut module = GetModuleHandleW(name.as_ptr());
            if module.is_null() {
                module = LoadLibraryW(name.as_ptr());
            }
            if module.is_null() {
                return AddressWait {
                    wake: None,
                    wait: None,
                };
            }
            type Procedure = unsafe extern "system" fn() -> isize;
            AddressWait {
                wake: GetProcAddress(module, c"WakeByAddressAll".as_ptr().cast())
                    .map(|proc| mem::transmute::<Procedure, WakeAddress>(proc)),
                wait: GetProcAddress(module, c"WaitOnAddress".as_ptr().cast())
                    .map(|proc| mem::transmute::<Procedure, WaitAddress>(proc)),
            }
        }
    })
}

pub(crate) fn wake_address(address: *const c_void) {
    if let Some(wake) = address_wait().wake {
        // SAFETY: the live address is a key for waking blocked threads.
        unsafe { wake(address) };
    }
}

/// Wait for a value change, or the timeout if address waits are unavailable.
///
/// # Safety
///
/// `addr` and `cmp` must be valid, readable, and properly aligned for `size`
/// bytes for the full duration of the call, and `size` must be one of the
/// widths accepted by `WaitOnAddress` (1, 2, 4, or 8 bytes).
pub unsafe fn wait_on_address(
    address: *const c_void,
    cmp: *const c_void,
    size: usize,
    timeout_millis: u32,
) -> bool {
    if let Some(wait) = address_wait().wait {
        // SAFETY: the caller passes live equally sized values.
        unsafe { wait(address, cmp, size, timeout_millis) != 0 }
    } else {
        thread::sleep(std::time::Duration::from_millis(u64::from(timeout_millis)));
        false
    }
}

extern "system" fn query(current: This, interface_id: *const Iid, output: *mut This) -> HRESULT {
    object::answer(
        FENCE,
        interface_id,
        object::is(interface_id, &FENCE_IIDS).then_some(current),
        output,
    )
}
extern "system" fn release(current: This) -> u32 {
    object::release_boxed::<Fence>(current)
}

/// An owned COM reference to a [`Fence`], keeping it alive while a queue holds
/// a wait or signal (or a deferred late signal) against it even if the title
/// releases its own reference first (#3033).
pub(crate) struct FenceRef(usize);

impl FenceRef {
    /// Retains an additional COM reference to `this` (a live [`Fence`]).
    pub(crate) fn retain(current: This) -> Self {
        object::add_ref(current);
        Self(current as usize)
    }

    pub(crate) fn as_this(&self) -> This {
        self.0 as This
    }

    pub(crate) fn addr(&self) -> usize {
        self.0
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        release(self.as_this());
    }
}
/// The title's call: the value.
extern "system" fn completed(current: This) -> u64 {
    let _zone = velo_tracy::zone_fine!("fence: completed value");
    fence(current).value.load(Ordering::Acquire)
}
/// The value, for the layer's own looks.
pub(crate) fn value(current: This) -> u64 {
    fence(current).value.load(Ordering::Acquire)
}
impl Fence {
    /// Blocks until `self.value` reaches at least `value` (`SetEventOnCompletion`
    /// with a null event handle). Invokes `settle` once without holding
    /// `self.waiters` when `value` has not been reached yet, then waits on
    /// `self.changed` under `self.waiters` so signals from [`set`] cannot be lost.
    fn wait_null_event_with(&self, value: u64, settle: impl FnOnce()) -> HRESULT {
        if self.value.load(Ordering::Acquire) >= value {
            return S_OK;
        }
        settle();
        let waiters = self
            .waiters
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _waiters = self
            .changed
            .wait_while(waiters, |_| self.value.load(Ordering::Acquire) < value)
            .unwrap_or_else(|error| error.into_inner());
        S_OK
    }
}

extern "system" fn set_event_on_completion(
    current: This,
    value: u64,
    event: *mut c_void,
) -> HRESULT {
    let _zone = velo_tracy::zone!("fence: SetEventOnCompletion");
    let fence = fence(current);
    if event.is_null() {
        return fence.wait_null_event_with(value, || {
            // With submissions sent to the card and not waited for
            // (`crate::host::late`) the signal may be behind them: settle
            // them without holding `fence.waiters` before blocking.
            if host::late() {
                host::settle_for_fence();
            }
        });
    }
    let mut waiters = fence
        .waiters
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if fence.value.load(Ordering::Acquire) >= value {
        set_event(event as usize);
        return S_OK;
    }
    waiters.push((value, event as usize));
    #[cfg(feature = "diagnostics")]
    crate::copystat::fence_asked(event as usize);
    S_OK
}
/// Moves the fence to `value` and sets the events that waited for it.
///
/// Queue completions and deferred queue signals come here. The value never
/// goes back: two of the title's queues may signal out of order (6 from
/// one, then 5 from another), so the fence keeps the greater of the two and
/// waiters are set against the value it holds, not the caller's.
pub(crate) fn set(current: This, value: u64) {
    publish(current, value, true);
}

/// The title's own CPU `Signal`. D3D12 lets that call set a lower value, so
/// it stays a store, not the queue completions' greatest.
pub(crate) fn signal_cpu(current: This, value: u64) {
    publish(current, value, false);
}

/// Publishes `value` and sets the waiters against the value that landed:
/// `fetch_max` for queue completions (`monotonic`), a plain store for the
/// CPU signal. `AcqRel` keeps the release the store had for the `Acquire`
/// loads of `completed`, `value` and `set_event_on_completion`.
fn publish(current: This, value: u64, monotonic: bool) {
    let fence = fence(current);
    let mut waiters = fence
        .waiters
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let value = if monotonic {
        fence.value.fetch_max(value, Ordering::AcqRel).max(value)
    } else {
        fence.value.store(value, Ordering::Release);
        value
    };
    if perf_flags::opt_fence_wait() {
        wake_address((&raw const fence.value).cast());
    }
    framewaits::reached(current as usize, value);
    waiters.retain(|&(desired, event)| {
        let reached = desired <= value;
        if reached {
            set_event(event);
            #[cfg(feature = "diagnostics")]
            crate::copystat::fence_set(event);
        }
        !reached
    });
    drop(waiters);
    fence.changed.notify_all();
}
pub(crate) extern "system" fn signal(current: This, value: u64) -> HRESULT {
    signal_cpu(current, value);
    // A queue may have waited for it: what it held runs now.
    queue::release_held(false, Releaser::Fence);
    S_OK
}

extern "system" fn creation_flags(current: This) -> u32 {
    fence(current).flags
}
/// Where the value lives (GPU addresses are CPU addresses).
pub(crate) extern "system" fn gpu_address(current: This) -> u64 {
    (&raw const fence(current).value) as u64
}

/// IUnknown 3, object 4, device child 1, fence 3, fence 1 (2, a console
/// one among them).
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = completed as *const (); // 0x40
    f[9] = set_event_on_completion as *const (); // 0x48
    f[10] = signal as *const (); // 0x50
    f[11] = creation_flags as *const (); // 0x58
    f[12] = gpu_address as *const (); // 0x60
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::thread;
    use std::time::{Duration, Instant};

    struct TestFence(This);
    // SAFETY: `Fence` synchronizes all mutable fields via atomics, `Mutex`, and `Condvar`.
    unsafe impl Send for TestFence {}
    unsafe impl Sync for TestFence {}

    impl TestFence {
        fn new(initial: u64) -> Self {
            let mut current: This = ptr::null();
            let status_code = create(ptr::null(), initial, 0, &FENCE_IIDS[0], &mut current);
            assert_eq!(status_code, S_OK);
            assert!(!current.is_null());
            Self(current)
        }

        fn ptr(&self) -> This {
            self.0
        }
    }

    impl Drop for TestFence {
        fn drop(&mut self) {
            release(self.0);
        }
    }

    fn wait_until_true(flag: &AtomicBool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !flag.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(1));
        }
        true
    }

    #[test]
    fn null_event_returns_immediately_when_value_already_reached() {
        let test_fence = TestFence::new(5);
        assert_eq!(
            set_event_on_completion(test_fence.ptr(), 5, ptr::null_mut()),
            S_OK
        );
        assert_eq!(
            set_event_on_completion(test_fence.ptr(), 3, ptr::null_mut()),
            S_OK
        );
    }

    #[test]
    fn null_event_blocks_until_set_reaches_target_value() {
        let f = Arc::new(TestFence::new(0));
        let finished = Arc::new(AtomicBool::new(false));
        let f_w = Arc::clone(&f);
        let done_w = Arc::clone(&finished);

        let waiter = thread::spawn(move || {
            let status_code = set_event_on_completion(f_w.ptr(), 5, ptr::null_mut());
            done_w.store(true, Ordering::Release);
            status_code
        });

        // Intermediate value below target must not unblock the waiter.
        set(f.ptr(), 3);
        thread::sleep(Duration::from_millis(20));
        assert!(!finished.load(Ordering::Acquire));

        set(f.ptr(), 5);
        assert!(wait_until_true(&finished, Duration::from_secs(2)));
        assert_eq!(waiter.join().unwrap(), S_OK);
    }

    #[test]
    fn null_event_wakes_multiple_waiters_at_their_respective_thresholds() {
        let f = Arc::new(TestFence::new(0));
        let done_3 = Arc::new(AtomicBool::new(false));
        let done_5_a = Arc::new(AtomicBool::new(false));
        let done_5_b = Arc::new(AtomicBool::new(false));

        let spawn_waiter = |target: u64, flag: &Arc<AtomicBool>| {
            let clone_result = Arc::clone(&f);
            let flag = Arc::clone(flag);
            thread::spawn(move || {
                let status_code =
                    set_event_on_completion(clone_result.ptr(), target, ptr::null_mut());
                flag.store(true, Ordering::Release);
                status_code
            })
        };

        let w3 = spawn_waiter(3, &done_3);
        let w5a = spawn_waiter(5, &done_5_a);
        let w5b = spawn_waiter(5, &done_5_b);

        set(f.ptr(), 3);
        assert!(wait_until_true(&done_3, Duration::from_secs(2)));
        thread::sleep(Duration::from_millis(20));
        assert!(!done_5_a.load(Ordering::Acquire));
        assert!(!done_5_b.load(Ordering::Acquire));

        set(f.ptr(), 5);
        assert!(wait_until_true(&done_5_a, Duration::from_secs(2)));
        assert!(wait_until_true(&done_5_b, Duration::from_secs(2)));
        assert_eq!(w3.join().unwrap(), S_OK);
        assert_eq!(w5a.join().unwrap(), S_OK);
        assert_eq!(w5b.join().unwrap(), S_OK);
    }

    #[test]
    fn null_event_does_not_lose_signal_between_initial_check_and_wait() {
        // Exercises the window between the initial unlocked check and entering
        // `Condvar::wait` (including confirming `settle` runs without holding
        // `waiters`, so calling `set` inside or concurrently with `settle`
        // cannot deadlock or lose the wakeup).
        let f = Arc::new(TestFence::new(0));
        let settle_calls = AtomicUsize::new(0);
        let pointer = f.ptr();
        let status_code = fence(pointer).wait_null_event_with(7, || {
            settle_calls.fetch_add(1, Ordering::Relaxed);
            set(pointer, 7);
        });
        assert_eq!(status_code, S_OK);
        assert_eq!(settle_calls.load(Ordering::Relaxed), 1);

        // Repeated concurrent check-to-wait stress rounds: signaller races
        // directly against the waiter entering `wait_null_event_with`.
        for round in 1..=64u64 {
            let target = 10 + round;
            let f_s = Arc::clone(&f);
            let signaller = thread::spawn(move || {
                set(f_s.ptr(), target);
            });
            let status_code = fence(f.ptr()).wait_null_event_with(target, || {
                thread::yield_now();
            });
            assert_eq!(status_code, S_OK);
            signaller.join().unwrap();
        }
    }

    #[test]
    fn non_null_event_registration_and_signal_behavior_unchanged() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let test_fence = TestFence::new(1);
        // SAFETY: creating an unnamed manual-reset Win32 event.
        let ev_already = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        let ev_later = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        assert!(!ev_already.is_null() && !ev_later.is_null());

        assert_eq!(
            set_event_on_completion(test_fence.ptr(), 1, ev_already),
            S_OK
        );
        assert_eq!(unsafe { WaitForSingleObject(ev_already, 0) }, WAIT_OBJECT_0);

        assert_eq!(set_event_on_completion(test_fence.ptr(), 4, ev_later), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 0) }, WAIT_TIMEOUT);

        set(test_fence.ptr(), 4);
        assert_eq!(
            unsafe { WaitForSingleObject(ev_later, 1000) },
            WAIT_OBJECT_0
        );

        unsafe {
            CloseHandle(ev_already);
            CloseHandle(ev_later);
        }
    }
}
