//! Ahead-of-frame view-heap buffer pass (`VELO_HEAP_AHEAD`, ported from bandaid/jaxe;
//! default OFF to match `launch.ps1`; set `VELO_HEAP_AHEAD=1`/`on` to enable the
//! background pass, or `VELO_HEAP_AHEAD=order` to run inline on a separate ordered host list).
//!
//! Moves the once-per-frame 8–11 ms view-heap buffer refresh pass
//! (`crate::draw::State::heap_buffers_pass`) off the title's recording threads onto
//! a dedicated `velo-heap-ahead` background thread kicked at `Present`. The pass
//! records into its own lightweight `HostList`, which is submitted immediately
//! ahead of the first `ExecuteCommandLists` containing a list that depends on that pass.

use crate::descriptor;
use crate::descriptor::Heap;
use crate::descriptor::host::HostHeap;
use crate::frame;
use crate::host;
use crate::list;
use crate::object;
use std::env;
use std::mem;
use std::panic;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::Builder;
use std::time::{Duration, Instant};

use crate::list::Detached;
use crate::object::This;

/// Key under which a host list notes that it asked for the heap's strides
/// (`crate::host::HostList::first_use`).
pub(crate) const ASKED: usize = usize::MAX - 0x5e;

/// Maximum pass-ID age for a promised pass retained across `kick()` in case a
/// title command list was recorded and abandoned without ever being submitted.
const MAX_PROMISED_AGE: u64 = 8;

struct ReadyPass<T> {
    pass_id: u64,
    list: T,
    promised: bool,
}

struct State<T> {
    frame: u64,
    order_pass: u64,
    heap: usize,
    next_pass: u64,
    covered_pass: u64,
    covered_promised: bool,
    asked_pass: u64,
    running_pass: u64,
    ready: Vec<ReadyPass<T>>,
}

impl<T> State<T> {
    const fn new() -> Self {
        Self {
            frame: u64::MAX,
            order_pass: 0,
            heap: 0,
            next_pass: 0,
            covered_pass: 0,
            covered_promised: false,
            asked_pass: 0,
            running_pass: 0,
            ready: Vec::new(),
        }
    }

    fn alloc_pass(&mut self) -> u64 {
        self.next_pass = self.next_pass.wrapping_add(1);
        if self.next_pass == 0 {
            self.next_pass = 1;
        }
        self.next_pass
    }

    fn drain_unpromised(&mut self) -> Vec<T> {
        let mut retained = Vec::with_capacity(self.ready.len());
        let mut discarded = Vec::new();
        for record in self.ready.drain(..) {
            if record.promised {
                retained.push(record);
            } else {
                discarded.push(record.list);
            }
        }
        self.ready = retained;
        discarded
    }

    fn drain_for_kick(&mut self) -> Vec<T> {
        let current_time = self.next_pass;
        let mut retained = Vec::with_capacity(self.ready.len());
        let mut discarded = Vec::new();
        for record in self.ready.drain(..) {
            if record.promised && current_time.wrapping_sub(record.pass_id) <= MAX_PROMISED_AGE {
                retained.push(record);
            } else {
                discarded.push(record.list);
            }
        }
        self.ready = retained;
        discarded
    }
}

struct Engine<T> {
    state: Mutex<State<T>>,
    work: Condvar,
    made: Condvar,
}

// SAFETY: D3D12 objects are free-threaded; host lists in `ready` are owned
// exclusively by whichever thread takes them out.
unsafe impl<T: Send> Send for Engine<T> {}
unsafe impl<T: Send> Sync for Engine<T> {}

impl<T> Engine<T> {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State::new()),
            work: Condvar::new(),
            made: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn worker_step(&self, make_pass: impl FnOnce(usize) -> Option<T>) {
        let (pass_id, heap) = {
            let mut current_state = self.lock();
            while current_state.asked_pass == 0 {
                current_state = self
                    .work
                    .wait(current_state)
                    .unwrap_or_else(|error| error.into_inner());
            }
            let pass_id = mem::replace(&mut current_state.asked_pass, 0);
            current_state.running_pass = pass_id;
            (pass_id, current_state.heap)
        };
        let began = Instant::now();
        let created = make_pass(heap);
        STATS[PASSES].fetch_add(1, Relaxed);
        STATS[PASS_US].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        {
            let mut current_state = self.lock();
            current_state.running_pass = 0;
            if let Some(list) = created {
                let promised =
                    current_state.covered_pass == pass_id && current_state.covered_promised;
                current_state.ready.push(ReadyPass {
                    pass_id,
                    list,
                    promised,
                });
            } else if current_state.covered_pass == pass_id {
                current_state.covered_pass = 0;
                current_state.covered_promised = false;
            }
        }
        self.made.notify_all();
    }

    fn serves(
        &self,
        heap: usize,
        add_ref: impl FnOnce(usize),
        release: impl FnOnce(usize),
        recycle: impl FnOnce(Vec<T>),
    ) -> Option<u64> {
        let mut current_state = self.lock();
        if current_state.heap != heap {
            while current_state.running_pass != 0
                || (current_state.asked_pass != 0 && current_state.covered_promised)
            {
                if current_state.asked_pass != 0 {
                    self.work.notify_one();
                }
                current_state = self
                    .made
                    .wait(current_state)
                    .unwrap_or_else(|error| error.into_inner());
            }
        }
        if current_state.heap != heap {
            add_ref(heap);
            let earlier = mem::replace(&mut current_state.heap, heap);
            current_state.covered_pass = 0;
            current_state.covered_promised = false;
            current_state.asked_pass = 0;
            // Keep any already-promised passes in `st.ready` so recorders that
            // skipped their inline refresh for `before` still consume them before
            // submission.
            let discarded = current_state.drain_unpromised();
            drop(current_state);
            if earlier != 0 {
                release(earlier);
            }
            if !discarded.is_empty() {
                STATS[DROPPED].fetch_add(discarded.len() as u64, Relaxed);
                recycle(discarded);
            }
            STATS[INSIDE].fetch_add(1, Relaxed);
            return None;
        }
        let pass = current_state.covered_pass;
        if pass != 0 {
            current_state.covered_promised = true;
            if let Some(record) = current_state
                .ready
                .iter_mut()
                .find(|this_ready| this_ready.pass_id == pass)
            {
                record.promised = true;
            }
            drop(current_state);
            STATS[SERVED].fetch_add(1, Relaxed);
            Some(pass)
        } else {
            drop(current_state);
            STATS[INSIDE].fetch_add(1, Relaxed);
            None
        }
    }

    fn forget(&self, heap: usize, recycle: impl FnOnce(Vec<T>)) -> bool {
        let discarded = {
            let mut current_state = self.lock();
            while current_state.heap == heap
                && (current_state.running_pass != 0
                    || (current_state.asked_pass != 0 && current_state.covered_promised))
            {
                if current_state.asked_pass != 0 {
                    self.work.notify_one();
                }
                current_state = self
                    .made
                    .wait(current_state)
                    .unwrap_or_else(|error| error.into_inner());
            }
            if heap == 0 || current_state.heap != heap {
                return false;
            }
            current_state.heap = 0;
            current_state.asked_pass = 0;
            current_state.covered_pass = 0;
            current_state.covered_promised = false;
            current_state.drain_unpromised()
        };
        if !discarded.is_empty() {
            STATS[DROPPED].fetch_add(discarded.len() as u64, Relaxed);
            recycle(discarded);
        }
        true
    }

    fn kick(&self, recycle: impl FnOnce(Vec<T>)) {
        let unsent = {
            let mut current_state = self.lock();
            let unsent = current_state.drain_for_kick();
            if current_state.heap == 0 {
                current_state.covered_pass = 0;
                current_state.covered_promised = false;
            } else if current_state.running_pass != 0 || current_state.asked_pass != 0 {
                if current_state.covered_pass == 0 {
                    current_state.covered_pass = if current_state.running_pass != 0 {
                        current_state.running_pass
                    } else {
                        current_state.asked_pass
                    };
                    current_state.covered_promised = false;
                }
            } else {
                let identifier = current_state.alloc_pass();
                current_state.asked_pass = identifier;
                current_state.covered_pass = identifier;
                current_state.covered_promised = false;
            }
            unsent
        };
        self.work.notify_one();
        if !unsent.is_empty() {
            STATS[DROPPED].fetch_add(unsent.len() as u64, Relaxed);
            recycle(unsent);
        }
    }

    fn before_passes(&self, pass_ids: &[u64]) -> Vec<T> {
        if pass_ids.is_empty() {
            return Vec::new();
        }
        let mut desired: Vec<u64> = pass_ids
            .iter()
            .copied()
            .filter(|&this_pass_id| this_pass_id != 0)
            .collect();
        if desired.is_empty() {
            return Vec::new();
        }
        desired.sort_unstable();
        desired.dedup();
        let mut st = self.lock();
        let needs_wait = |current_state: &State<T>| {
            desired
                .iter()
                .any(|&pid| current_state.running_pass == pid || current_state.asked_pass == pid)
        };
        if needs_wait(&st) {
            let began = Instant::now();
            while needs_wait(&st) {
                if st.asked_pass != 0 {
                    self.work.notify_one();
                }
                st = self
                    .made
                    .wait_timeout(st, Duration::from_millis(20))
                    .unwrap_or_else(|error| error.into_inner())
                    .0;
            }
            let micros = began.elapsed().as_micros() as u64;
            STATS[STOOD].fetch_add(1, Relaxed);
            STATS[STOOD_US].fetch_add(micros, Relaxed);
            STATS[STOOD_MOST].fetch_max(micros, Relaxed);
        }
        let mut output = Vec::with_capacity(desired.len());
        for pid in desired {
            if let Some(pos) = st
                .ready
                .iter()
                .position(|this_ready| this_ready.pass_id == pid)
            {
                output.push(st.ready.remove(pos).list);
            }
        }
        drop(st);
        if !output.is_empty() {
            STATS[SENT].fetch_add(output.len() as u64, Relaxed);
        }
        output
    }
}

static ENGINE: Engine<Detached> = Engine::new();

static STATS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const PASSES: usize = 0;
const PASS_US: usize = 1;
const SENT: usize = 2;
const DROPPED: usize = 3;
const STOOD: usize = 4;
const STOOD_US: usize = 5;
const STOOD_MOST: usize = 6;
const SERVED: usize = 7;
const INSIDE: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Off,
    Ahead,
    Order,
}

fn parse_mode(contents: Option<&str>) -> Mode {
    match contents
        .map(|this_text| this_text.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("" | "0" | "off" | "false" | "no") => Mode::Off,
        Some("order") => Mode::Order,
        Some("1" | "on" | "true" | "yes") => Mode::Ahead,
        Some(other) => {
            tracing::warn!("heap ahead: unknown VELO_HEAP_AHEAD={other}; using off");
            Mode::Off
        }
    }
}

#[inline]
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    if let Some(&m) = MODE.get() {
        return m;
    }
    mode_init(&MODE)
}

#[cold]
#[inline(never)]
fn mode_init(cell: &OnceLock<Mode>) -> Mode {
    *cell.get_or_init(|| {
        let requested = parse_mode(env::var("VELO_HEAP_AHEAD").ok().as_deref());
        match requested {
            Mode::Off => Mode::Off,
            Mode::Order => {
                if !host::late() {
                    tracing::warn!("VELO_HEAP_AHEAD=order needs late submissions; disabled");
                    return Mode::Off;
                }
                tracing::info!(
                    "view-heap buffer pass: separate ordered list (VELO_HEAP_AHEAD=order)"
                );
                Mode::Order
            }
            Mode::Ahead => {
                if started() {
                    Mode::Ahead
                } else {
                    Mode::Off
                }
            }
        }
    })
}

/// Whether the pass is made ahead of the frame on our background thread (`VELO_HEAP_AHEAD=1`).
#[inline]
pub(crate) fn on() -> bool {
    mode() == Mode::Ahead
}

/// Whether `VELO_HEAP_AHEAD=order` is active.
#[inline]
pub(crate) fn order() -> bool {
    mode() == Mode::Order
}

/// `VELO_HEAP_AHEAD=order`: runs the frame's pass inline into its own host list
/// and returns its pass ID so submitting lists order behind it.
pub(crate) fn made_in_order(heap: &Heap, host: &HostHeap, frame: u64) -> Option<u64> {
    if !order() {
        return None;
    }
    let (pass_id, unsent) = {
        let mut engine = ENGINE.lock();
        if engine.frame == frame && engine.order_pass != 0 {
            let pass_id = engine.order_pass;
            STATS[SERVED].fetch_add(1, Relaxed);
            return Some(pass_id);
        }
        let pass_id = engine.alloc_pass();
        engine.frame = frame;
        engine.order_pass = pass_id;
        engine.running_pass = pass_id;
        let unsent = engine.drain_for_kick();
        (pass_id, unsent)
    };
    if !unsent.is_empty() {
        STATS[DROPPED].fetch_add(unsent.len() as u64, Relaxed);
        list::recycle(unsent, &[]);
    }
    let began = Instant::now();
    let created = list::spare_list().map(|list| {
        list.reset();
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        crate::draw::State::heap_buffers_pass(&list, heap, host, frame);
        list.close();
        Detached::own(list)
    });
    STATS[PASSES].fetch_add(1, Relaxed);
    STATS[PASS_US].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    STATS[INSIDE].fetch_add(1, Relaxed);
    let succeeded = created.is_some();
    {
        let mut engine = ENGINE.lock();
        engine.running_pass = 0;
        if let Some(list) = created {
            engine.ready.push(ReadyPass {
                pass_id,
                list,
                promised: true,
            });
        } else if engine.order_pass == pass_id {
            engine.order_pass = 0;
        }
    }
    ENGINE.made.notify_all();
    succeeded.then_some(pass_id)
}

fn started() -> bool {
    if !host::late() {
        tracing::warn!("VELO_HEAP_AHEAD=1 needs late submissions; pass stays inline");
        return false;
    }
    let worker_thread = || {
        host::frame_thread();
        // ABOVE_NORMAL (+1): stays ahead of NORMAL job/audio workers (0)
        // without preempting HIGHEST (+2) Render/Subrender recording threads.
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
            SetThreadPriority(GetCurrentThread(), 1);
        }
        let ended = panic::catch_unwind(serve);
        if ended.is_err() {
            host::fail(format_args!("velo-heap-ahead thread panicked"));
        }
    };
    if let Err(e) = Builder::new()
        .name("velo-heap-ahead".into())
        .spawn(worker_thread)
    {
        tracing::warn!(error = %e, "VELO_HEAP_AHEAD=1: failed to spawn worker; pass stays inline");
        return false;
    }
    tracing::info!(
        "view-heap buffer pass: running ahead of each frame on dedicated worker thread (VELO_HEAP_AHEAD=1)"
    );
    true
}

fn serve() {
    loop {
        ENGINE.worker_step(|heap| make(heap as This));
    }
}

fn make(heap: This) -> Option<Detached> {
    if heap.is_null() {
        return None;
    }
    let heap = descriptor::heap(heap);
    let host = heap.host()?;
    let list = list::spare_list()?;
    list.reset();
    list.first_use(ASKED);
    if let Some(buffer) = host.strides_buffer() {
        list.keep(buffer);
    }
    crate::draw::State::heap_buffers_pass(&list, heap, host, frame::current());
    list.close();
    Some(Detached::own(list))
}

fn release_com_heap(earlier: usize) {
    // SAFETY: COM object previously AddRef'd by us; Release is vtable slot 2.
    unsafe {
        let table = *(earlier as *const *const [usize; 3]);
        let release: extern "system" fn(This) -> u32 = mem::transmute((*table)[2]);
        release(earlier as This);
    }
}

/// Called when a command list first asks for heap buffer views of `heap`:
/// registers `heap` and returns `Some(pass_id)` if our ahead-of-frame pass covers
/// this frame so the caller can attach the pass dependency to its `HostList`.
pub(crate) fn serves(heap: usize) -> Option<u64> {
    if !on() {
        return None;
    }
    ENGINE.serves(
        heap,
        |h| {
            object::add_ref(h as This);
        },
        release_com_heap,
        |discarded| list::recycle(discarded, &[]),
    )
}

#[cfg(test)]
pub(crate) fn serve_for_test(heap: usize) {
    object::add_ref(heap as This);
    ENGINE.lock().heap = heap;
}

#[cfg(test)]
pub(crate) fn served_for_test() -> usize {
    ENGINE.lock().heap
}

pub(crate) fn forget(heap: usize) -> bool {
    ENGINE.forget(heap, |discarded| list::recycle(discarded, &[]))
}

/// Called at `Present`: kicks off the next frame's view-heap pass on the
/// background thread and recycles any unpromised unsent list from the ending frame.
pub(crate) fn kick() {
    if !on() {
        return;
    }
    ENGINE.kick(|unsent| list::recycle(unsent, &[]));
}

/// Called before submitting `lists`: waits for any promised heap-ahead passes
/// referenced by `lists` and returns them in pass order to submit immediately ahead.
pub(crate) fn before(lists: &[This]) -> Vec<Detached> {
    if !on() && !order() {
        return Vec::new();
    }
    let mut pass_ids = Vec::new();
    for &this_list in lists {
        for item in list::host_lists_of(this_list) {
            let pass = item.heap_ahead_pass();
            if pass != 0 {
                pass_ids.push(pass);
            }
        }
    }
    ENGINE.before_passes(&pass_ids)
}

/// Logs per-frame heap-ahead stats at debug level.
pub(crate) fn report(frames: f64) {
    if (!on() && !order()) || frames <= 0.0 || !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    let v: Vec<f64> = STATS
        .iter()
        .map(|stat| stat.swap(0, Relaxed) as f64)
        .collect();
    tracing::debug!(
        "heap ahead (VELO_HEAP_AHEAD) per frame: {:.2} passes ({:.2} ms each), {:.2} sent ahead, {:.2} dropped; \
         submit stood {:.2}x ({:.2} ms avg, {:.1} ms max); served={:.1} inline={:.1}",
        v[PASSES] / frames,
        if v[PASSES] > 0.0 {
            v[PASS_US] / 1000.0 / v[PASSES]
        } else {
            0.0
        },
        v[SENT] / frames,
        v[DROPPED] / frames,
        v[STOOD] / frames,
        v[STOOD_US] / 1000.0 / frames,
        v[STOOD_MOST] / 1000.0,
        v[SERVED] / frames,
        v[INSIDE] / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::mpsc;

    #[test]
    fn bare_exe_defaults_heap_ahead_to_off() {
        assert_eq!(parse_mode(None), Mode::Off);
        assert_eq!(parse_mode(Some("")), Mode::Off);
        assert_eq!(parse_mode(Some("   ")), Mode::Off);
        assert_eq!(parse_mode(Some("0")), Mode::Off);
        assert_eq!(parse_mode(Some("1")), Mode::Ahead);
        assert_eq!(parse_mode(Some("on")), Mode::Ahead);
        assert_eq!(parse_mode(Some("order")), Mode::Order);
        assert_eq!(parse_mode(Some("bogus")), Mode::Off);
    }

    #[test]
    fn promised_pass_survives_concurrent_heap_switch_until_submission() {
        // Reproduces Sol R2 P1:
        // 1. Worker starts building pass 1 for heap A.
        // 2. Recorder B tries to switch to heap B and blocks while pass 1 runs.
        // 3. Recorder A concurrently calls serves(A), gets Some(pass_a), and skips inline refresh.
        // 4. Worker finishes pass 1 and wakes B.
        // 5. B switches heap to B and clears covered_pass BEFORE A submits.
        // 6. A submits and calls before_passes(&[pass_a]) -> MUST still consume pass 1!
        let engine = Arc::new(Engine::<&'static str>::new());
        let (heap_a, heap_b) = (0xA000usize, 0xB000usize);
        let recycled = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        // Initial registration of heap A and kick for pass 1.
        assert_eq!(engine.serves(heap_a, |_| {}, |_| {}, |_| {}), None);
        engine.kick(|_| {});

        let (entered_tx, entered_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        let w_engine = Arc::clone(&engine);
        let worker_thread = std::thread::spawn(move || {
            w_engine.worker_step(|h| {
                assert_eq!(h, heap_a);
                entered_tx.send(()).unwrap();
                finish_rx.recv().unwrap();
                Some("pass_A")
            });
        });

        // Wait until worker is actively running pass 1 for heap A.
        entered_rx.recv().unwrap();

        // Recorder B begins switching to heap B and blocks waiting for pass 1.
        let b_engine = Arc::clone(&engine);
        let b_recycled = Arc::clone(&recycled);
        let (b_started_tx, b_started_rx) = mpsc::channel();
        let (b_done_tx, b_done_rx) = mpsc::channel();
        let switcher = std::thread::spawn(move || {
            b_started_tx.send(()).unwrap();
            let actual = b_engine.serves(
                heap_b,
                |_| {},
                |released| assert_eq!(released, heap_a),
                |discarded| b_recycled.lock().unwrap().extend(discarded),
            );
            assert_eq!(
                actual, None,
                "switching recorder B must fall back to inline refresh"
            );
            b_done_tx.send(()).unwrap();
        });
        b_started_rx.recv().unwrap();
        // Give switcher time to enter MADE.wait(st).
        std::thread::sleep(Duration::from_millis(20));

        // Recorder A arrives while B is waiting and gets promised pass 1.
        let pass_a = engine
            .serves(heap_a, |_| {}, |_| {}, |_| {})
            .expect("recorder A must be served by running pass 1");

        // Release worker -> publishes pass 1 -> wakes B -> B switches heap to B.
        finish_tx.send(()).unwrap();
        worker_thread.join().unwrap();
        b_done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("switcher B must wake");
        switcher.join().unwrap();

        // Verify heap switched to B, covered_pass is cleared, and pass_A was NOT recycled.
        {
            let current_state = engine.lock();
            assert_eq!(current_state.heap, heap_b);
            assert_eq!(current_state.covered_pass, 0);
        }
        assert!(
            recycled.lock().unwrap().is_empty(),
            "promised pass_A must not be recycled on switch"
        );

        // Even if Present kicks heap B before A submits, pass_A must remain available.
        engine.kick(|discarded| recycled.lock().unwrap().extend(discarded));
        assert!(
            recycled.lock().unwrap().is_empty(),
            "promised pass_A must survive kick until consumed"
        );

        // Now A submits: before_passes MUST return pass_A.
        let consumed = engine.before_passes(&[pass_a]);
        assert_eq!(consumed, vec!["pass_A"]);

        // Second submission referencing the same already-consumed pass returns empty.
        assert!(engine.before_passes(&[pass_a]).is_empty());
    }

    #[test]
    fn promised_asked_pass_completes_before_heap_switch_and_unpromised_pass_recycles() {
        let engine = Arc::new(Engine::<&'static str>::new());
        let (heap_a, heap_b) = (0xA100usize, 0xB100usize);
        let recycled = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        // Case 1: unpromised completed pass IS recycled when heap switches to B.
        assert_eq!(engine.serves(heap_a, |_| {}, |_| {}, |_| {}), None);
        engine.kick(|_| {});
        engine.worker_step(|h| {
            assert_eq!(h, heap_a);
            Some("unused_A")
        });
        assert_eq!(
            engine.serves(
                heap_b,
                |_| {},
                |_| {},
                |d| recycled.lock().unwrap().extend(d)
            ),
            None
        );
        assert_eq!(*recycled.lock().unwrap(), vec!["unused_A"]);
        recycled.lock().unwrap().clear();

        // Case 2: pass is asked (not yet running), promised to B, then A tries to switch.
        // A must wait for worker to finish promised pass_B instead of dropping asked_pass.
        engine.kick(|_| {});
        let pass_b = engine
            .serves(heap_b, |_| {}, |_| {}, |_| {})
            .expect("recorder B must be promised queued pass");

        let s_engine = Arc::clone(&engine);
        let switcher = std::thread::spawn(move || {
            assert_eq!(s_engine.serves(heap_a, |_| {}, |_| {}, |_| {}), None);
        });
        std::thread::sleep(Duration::from_millis(20));

        engine.worker_step(|h| {
            assert_eq!(h, heap_b);
            Some("promised_B")
        });
        switcher.join().unwrap();

        assert_eq!(engine.before_passes(&[pass_b]), vec!["promised_B"]);
    }
}
