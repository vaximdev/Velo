//! XTaskQueue and XAsync: the runtime's callback queues and async-call
//! blocks, served as the task-queue provider's object from `QueryApiImpl`.
//!
//! As documented for the public API: a queue has a work port and a
//! completion port, each dispatched manually (the title calls dispatch),
//! on a thread pool, serialised on one thread, or immediately on the
//! submitting thread. A null queue handle means the process queue. An
//! async block's system area holds its status and result size, so both
//! stay readable after our state for the call is gone.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::placement;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};

use super::xgameruntime::{Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing};

/// The task-queue provider; it is also the interface id titles ask for.
pub const PROVIDER: Guid = Guid {
    data1: 0x073b_7dcb,
    data2: 0x1fcf,
    data3: 0x4030,
    data4: [0x94, 0xbe, 0xe3, 0xc9, 0xeb, 0x62, 0x34, 0x28],
};

pub const E_PENDING: HRESULT = 0x8000_000A_u32 as i32;
pub const E_ABORT: HRESULT = 0x8000_4004_u32 as i32;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
pub const E_NOT_SUFFICIENT_BUFFER: HRESULT = 0x8007_007A_u32 as i32;
pub const E_ILLEGAL_METHOD_CALL: HRESULT = 0x8000_000E_u32 as i32;

const WORK: u32 = 0;
const COMPLETION: u32 = 1;
const INFINITE: u32 = u32::MAX;

type Callback = extern "system" fn(*mut c_void, bool);
type MonitorCallback = extern "system" fn(*mut c_void, *const Queue, u32);
type TerminatedCallback = extern "system" fn(*mut c_void);
type CompletionRoutine = extern "system" fn(*mut AsyncBlock);
type Provider = extern "system" fn(u32, *const ProviderData) -> HRESULT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Manual,
    ThreadPool,
    Serialized,
    Immediate,
}

impl Mode {
    fn from_raw(chosen_mode: u32) -> Option<Mode> {
        [
            Mode::Manual,
            Mode::ThreadPool,
            Mode::Serialized,
            Mode::Immediate,
        ]
        .get(chosen_mode as usize)
        .copied()
    }
}

/// A queued callback (either a task-queue callback or an async completion routine; velo #5490).
#[derive(Clone, Copy)]
enum TaskCallback {
    Queue(Callback),
    Completion(CompletionRoutine),
}

/// A title callback and its context (addresses, so tasks can cross threads).
#[derive(Clone, Copy)]
struct Task {
    context: usize,
    callback: TaskCallback,
}

impl Task {
    fn new(context: *mut c_void, callback: Callback) -> Task {
        Task {
            context: context as usize,
            callback: TaskCallback::Queue(callback),
        }
    }

    fn completion(block: *mut AsyncBlock, routine: CompletionRoutine) -> Task {
        Task {
            context: block as usize,
            callback: TaskCallback::Completion(routine),
        }
    }

    fn run(self, canceled: bool) {
        match self.callback {
            TaskCallback::Queue(callback) => callback(self.context as *mut c_void, canceled),
            TaskCallback::Completion(routine) => routine(self.context as *mut AsyncBlock),
        }
    }
}

/// A termination callback and its context.
struct TermCallback {
    context: usize,
    callback: usize,
}

impl TermCallback {
    fn new(context: *mut c_void, callback: TerminatedCallback) -> Self {
        Self {
            context: context as usize,
            callback: callback as usize,
        }
    }

    fn run(self) {
        // SAFETY: built from a `TerminatedCallback` in `new`.
        let callback: TerminatedCallback = unsafe { mem::transmute(self.callback) };
        callback(self.context as *mut c_void);
    }
}

/// Per-queue termination and outstanding-work state owned independently of
/// [`Queue`] and [`Port`] so queued [`ScheduledTask`]s never form a strong
/// reference cycle back to their `Queue`.
struct QueueAccounting {
    terminated: AtomicBool,
    term: Mutex<TermState>,
    term_cv: Condvar,
}

impl QueueAccounting {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            terminated: AtomicBool::new(false),
            term: Mutex::default(),
            term_cv: Condvar::new(),
        })
    }

    fn is_terminated(&self) -> bool {
        self.terminated.load(Ordering::Acquire)
    }

    fn try_acquire_work(self: &Arc<Self>) -> Option<WorkGuard> {
        let mut term = lock(&self.term);
        if term.terminated {
            return None;
        }
        term.outstanding += 1;
        Some(WorkGuard(Arc::clone(self)))
    }

    fn wait_delay(&self, deadline: Instant) -> bool {
        let mut term = lock(&self.term);
        while !term.terminated {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            let (lock_guard, result) = self
                .term_cv
                .wait_timeout(term, remaining)
                .unwrap_or_else(|error| error.into_inner());
            term = lock_guard;
            if result.timed_out() {
                return term.terminated;
            }
        }
        true
    }

    fn take_ready_termination_callbacks(
        self: &Arc<Self>,
        term: &mut TermState,
    ) -> Option<(Vec<TermCallback>, RunningCallbackGuard)> {
        if !term.terminated || term.outstanding != 0 || term.pending_callbacks.is_empty() {
            return None;
        }
        let callbacks = mem::take(&mut term.pending_callbacks);
        term.running_callbacks += 1;
        Some((callbacks, RunningCallbackGuard(Arc::clone(self))))
    }

    fn dispatch_pending_termination_callbacks(self: &Arc<Self>) {
        let dispatch = {
            let mut term = lock(&self.term);
            self.take_ready_termination_callbacks(&mut term)
        };
        if let Some((callbacks, lock_guard)) = dispatch {
            Self::spawn_termination_callbacks(callbacks, lock_guard);
        }
    }

    fn spawn_termination_callbacks(callbacks: Vec<TermCallback>, lock_guard: RunningCallbackGuard) {
        thread::spawn(move || {
            velo_tracy::thread_name("xasync: terminated callback");
            placement::title_thread();
            let _guard = lock_guard;
            for callback in callbacks {
                callback.run();
            }
        });
    }
}

/// Tracks one outstanding piece of work belonging to a [`Queue`].
///
/// Created atomically while checking `!terminated`, and dropped only after
/// the callback has returned (or been rejected before `submit` succeeded).
struct WorkGuard(Arc<QueueAccounting>);

impl Drop for WorkGuard {
    fn drop(&mut self) {
        let dispatch = {
            let mut term = lock(&self.0.term);
            term.outstanding -= 1;
            if term.outstanding == 0 {
                self.0.term_cv.notify_all();
                self.0.take_ready_termination_callbacks(&mut term)
            } else {
                None
            }
        };
        if let Some((callbacks, lock_guard)) = dispatch {
            QueueAccounting::spawn_termination_callbacks(callbacks, lock_guard);
        }
    }
}

/// Tracks one executing termination callback so `XTaskQueueTerminate(wait=true)`
/// returns only after termination callbacks have finished.
struct RunningCallbackGuard(Arc<QueueAccounting>);

impl Drop for RunningCallbackGuard {
    fn drop(&mut self) {
        let mut term = lock(&self.0.term);
        term.running_callbacks -= 1;
        if term.running_callbacks == 0 {
            self.0.term_cv.notify_all();
        }
    }
}

/// A task bound to the [`Queue`] it was submitted through via its independent
/// [`QueueAccounting`] token.
struct ScheduledTask {
    task: Task,
    work: WorkGuard,
}

impl ScheduledTask {
    fn belongs_to(&self, accounting: &Arc<QueueAccounting>) -> bool {
        Arc::ptr_eq(&self.work.0, accounting)
    }

    fn is_canceled(&self) -> bool {
        self.work.0.is_terminated()
    }

    fn run(self, canceled: bool) {
        let Self {
            task,
            work: workload,
        } = self;
        task.run(canceled);
        drop(workload);
    }
}

fn drain_queue_tasks(
    deque: &mut VecDeque<ScheduledTask>,
    accounting: &Arc<QueueAccounting>,
) -> Vec<ScheduledTask> {
    let mut removed = Vec::new();
    let length = deque.len();
    for _ in 0..length {
        if let Some(task) = deque.pop_front() {
            if task.belongs_to(accounting) {
                removed.push(task);
            } else {
                deque.push_back(task);
            }
        }
    }
    removed
}

struct Port {
    mode: Mode,
    tasks: Mutex<VecDeque<ScheduledTask>>,
    ready: Condvar,
}

impl Port {
    fn new(chosen_mode: Mode) -> Arc<Port> {
        let port = Arc::new(Port {
            mode: chosen_mode,
            tasks: Mutex::default(),
            ready: Condvar::new(),
        });
        if chosen_mode == Mode::Serialized {
            // The worker ends once it holds the last reference (every queue
            // using the port is closed) and nothing is left to run.
            let worker_thread = port.clone();
            thread::spawn(move || {
                velo_tracy::thread_name("xasync: serialized port");
                placement::title_thread();
                loop {
                    match worker_thread.take(1000, || false) {
                        Some(task) => {
                            let canceled = task.is_canceled();
                            task.run(canceled);
                        }
                        None if Arc::strong_count(&worker_thread) == 1 => break,
                        None => {}
                    }
                }
            });
        }
        port
    }

    fn submit(&self, task: ScheduledTask) -> Result<(), ScheduledTask> {
        match self.mode {
            Mode::Immediate => {
                if task.is_canceled() {
                    return Err(task);
                }
                task.run(false);
                Ok(())
            }
            Mode::ThreadPool => POOL.submit(task),
            Mode::Manual | Mode::Serialized => {
                let mut tasks = lock(&self.tasks);
                if task.is_canceled() {
                    return Err(task);
                }
                tasks.push_back(task);
                drop(tasks);
                self.ready.notify_one();
                Ok(())
            }
        }
    }

    fn drain_for(&self, accounting: &Arc<QueueAccounting>) -> Vec<ScheduledTask> {
        let mut tasks = lock(&self.tasks);
        let removed = drain_queue_tasks(&mut tasks, accounting);
        drop(tasks);
        // Dispatches waiting on this queue end: nothing more will come.
        // (Those of other queues on the port see theirs is open and wait
        // on.) After the lock above, so none misses both flag and wake.
        self.ready.notify_all();
        removed
    }

    /// The next queued task, waiting up to `timeout_ms`, or until `ended`
    /// (checked whenever the port is woken) says no task will come.
    fn take(&self, timeout_millis: u32, ended: impl Fn() -> bool) -> Option<ScheduledTask> {
        let waiting =
            |scheduled_tasks: &mut VecDeque<ScheduledTask>| scheduled_tasks.is_empty() && !ended();
        let tasks = lock(&self.tasks);
        let mut tasks = if timeout_millis == INFINITE {
            self.ready
                .wait_while(tasks, waiting)
                .unwrap_or_else(|error| error.into_inner())
        } else {
            let timeout = Duration::from_millis(timeout_millis.into());
            self.ready
                .wait_timeout_while(tasks, timeout, waiting)
                .unwrap_or_else(|error| error.into_inner())
                .0
        };
        if ended() {
            return None;
        }
        tasks.pop_front()
    }
}

/// The thread pool behind thread-pool ports: idle workers are reused, and a
/// new one starts whenever more tasks wait than workers idle, so a callback
/// that blocks on another never starves it. Workers stay for reuse.
struct Pool {
    /// Queued tasks and the number of idle workers.
    state: Mutex<(VecDeque<ScheduledTask>, usize)>,
    ready: Condvar,
}

static POOL: Pool = Pool {
    state: Mutex::new((VecDeque::new(), 0)),
    ready: Condvar::new(),
};

impl Pool {
    fn submit(&'static self, task: ScheduledTask) -> Result<(), ScheduledTask> {
        let mut current_state = lock(&self.state);
        if task.is_canceled() {
            return Err(task);
        }
        current_state.0.push_back(task);
        if current_state.0.len() > current_state.1 {
            thread::spawn(move || {
                velo_tracy::thread_name("xasync: worker");
                placement::title_thread();
                self.work()
            });
        } else {
            self.ready.notify_one();
        }
        Ok(())
    }

    fn drain_for(&self, accounting: &Arc<QueueAccounting>) -> Vec<ScheduledTask> {
        let mut current_state = lock(&self.state);
        drain_queue_tasks(&mut current_state.0, accounting)
    }

    fn work(&self) {
        let mut current_state = lock(&self.state);
        loop {
            while current_state.0.is_empty() {
                current_state.1 += 1;
                current_state = self
                    .ready
                    .wait(current_state)
                    .unwrap_or_else(|error| error.into_inner());
                current_state.1 -= 1;
            }
            let task = current_state.0.pop_front();
            drop(current_state);
            if let Some(task) = task {
                let canceled = task.is_canceled();
                task.run(canceled);
            }
            current_state = lock(&self.state);
        }
    }
}

#[derive(Default)]
struct TermState {
    terminated: bool,
    outstanding: usize,
    pending_callbacks: Vec<TermCallback>,
    running_callbacks: usize,
}

/// A queue handle is `Arc::into_raw` of this; duplicating and closing a
/// handle add and drop a reference.
pub struct Queue {
    ports: [Arc<Port>; 2],
    monitors: Mutex<Vec<(u64, usize, usize)>>,
    accounting: Arc<QueueAccounting>,
}

impl Queue {
    fn new(ports: [Arc<Port>; 2]) -> Arc<Queue> {
        Arc::new(Queue {
            ports,
            monitors: Mutex::default(),
            accounting: QueueAccounting::new(),
        })
    }

    fn is_terminated(&self) -> bool {
        self.accounting.is_terminated()
    }

    fn submit(self: &Arc<Self>, port: u32, delay_millis: u32, task: Task) -> HRESULT {
        if port > COMPLETION {
            return E_INVALIDARG;
        }
        let Some(workload) = self.accounting.try_acquire_work() else {
            return E_ABORT;
        };
        let scheduled = ScheduledTask {
            task,
            work: workload,
        };
        if delay_millis == 0 {
            if let Err(scheduled) = self.deliver(port, scheduled) {
                drop(scheduled);
                return E_ABORT;
            }
        } else {
            let queue = self.clone();
            let deadline = Instant::now() + Duration::from_millis(delay_millis.into());
            thread::spawn(move || {
                // (It delivers: the title's monitor callbacks, and an immediate port's task.)
                placement::title_thread();
                if queue.accounting.wait_delay(deadline) {
                    scheduled.run(true);
                } else if let Err(scheduled) = queue.deliver(port, scheduled) {
                    scheduled.run(true);
                }
            });
        }
        S_OK
    }

    /// Delivers `task` unless the queue was terminated; returns `Err(task)` if terminated.
    fn deliver(self: &Arc<Self>, port: u32, task: ScheduledTask) -> Result<(), ScheduledTask> {
        self.ports[port as usize].submit(task)?;
        // Copied out: a monitor may unregister itself.
        let monitors = lock(&self.monitors).clone();
        for (_, context, callback) in monitors {
            // SAFETY: stored from a `MonitorCallback` in `register_monitor`.
            let callback: MonitorCallback = unsafe { mem::transmute(callback) };
            callback(context as *mut c_void, Arc::as_ptr(self), port);
        }
        Ok(())
    }

    fn drain_pending_tasks(&self) -> Vec<ScheduledTask> {
        let mut waiting = Vec::new();
        let mut uses_pool = false;
        for port in &self.ports {
            if port.mode == Mode::ThreadPool {
                uses_pool = true;
            }
            waiting.extend(port.drain_for(&self.accounting));
        }
        if uses_pool {
            waiting.extend(POOL.drain_for(&self.accounting));
        }
        waiting
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|error| error.into_inner())
}

/// The process queue: `None` until first used (then a thread-pool queue),
/// `Some(None)` once the title clears it.
static PROCESS_QUEUE: Mutex<Option<Option<Arc<Queue>>>> = Mutex::new(None);

fn process_queue() -> Option<Arc<Queue>> {
    lock(&PROCESS_QUEUE)
        .get_or_insert_with(|| {
            Some(Queue::new([
                Port::new(Mode::ThreadPool),
                Port::new(Mode::ThreadPool),
            ]))
        })
        .clone()
}

/// A new reference to the queue behind `handle` (null: the process queue).
fn queue(raw_handle: *const Queue) -> Option<Arc<Queue>> {
    if raw_handle.is_null() {
        return process_queue();
    }
    // SAFETY: a handle we returned, which the title has not closed.
    unsafe {
        Arc::increment_strong_count(raw_handle);
        Some(Arc::from_raw(raw_handle))
    }
}

pub fn XTaskQueueCreate(workload: u32, completion: u32, output: *mut *const Queue) -> HRESULT {
    let (Some(workload), Some(completion)) = (Mode::from_raw(workload), Mode::from_raw(completion))
    else {
        return E_INVALIDARG;
    };
    if output.is_null() {
        return E_INVALIDARG;
    }
    let queue = Queue::new([Port::new(workload), Port::new(completion)]);
    // SAFETY: checked non-null; the title passes room for a handle.
    unsafe { output.write(Arc::into_raw(queue)) };
    S_OK
}

/// A port handle points at the port, which its queue keeps alive.
pub fn XTaskQueueGetPort(
    raw_handle: *const Queue,
    port: u32,
    output: *mut *const c_void,
) -> HRESULT {
    let Some(queue) = queue(raw_handle) else {
        return E_INVALIDARG;
    };
    if port > COMPLETION || output.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    unsafe { output.write(Arc::as_ptr(&queue.ports[port as usize]).cast()) };
    S_OK
}

pub fn XTaskQueueCreateComposite(
    workload: *const c_void,
    completion: *const c_void,
    output: *mut *const Queue,
) -> HRESULT {
    if workload.is_null() || completion.is_null() || output.is_null() {
        return E_INVALIDARG;
    }
    let port = |p: *const c_void| {
        // SAFETY: a port handle from `XTaskQueueGetPort`, whose queue is open.
        unsafe {
            Arc::increment_strong_count(p.cast::<Port>());
            Arc::from_raw(p.cast::<Port>())
        }
    };
    let queue = Queue::new([port(workload), port(completion)]);
    // SAFETY: checked non-null.
    unsafe { output.write(Arc::into_raw(queue)) };
    S_OK
}

pub fn XTaskQueueDuplicateHandle(raw_handle: *const Queue, output: *mut *const Queue) -> HRESULT {
    match queue(raw_handle) {
        Some(queue) if !output.is_null() => {
            // SAFETY: checked non-null.
            unsafe { output.write(Arc::into_raw(queue)) };
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

pub fn XTaskQueueCloseHandle(raw_handle: *const Queue) {
    if !raw_handle.is_null() {
        // SAFETY: a handle we returned; this drops its reference.
        unsafe { Arc::decrement_strong_count(raw_handle) };
    }
}

/// Runs one queued callback of a manual port; false if none came in time,
/// or none can come: the queue was terminated (which ends a wait under way,
/// as a dispatcher thread's loop expects).
pub fn XTaskQueueDispatch(raw_handle: *const Queue, port: u32, timeout_millis: u32) -> bool {
    let Some(queue) = queue(raw_handle) else {
        return false;
    };
    let Some(port) = queue.ports.get(port as usize) else {
        return false;
    };
    if port.mode != Mode::Manual || queue.is_terminated() {
        return false;
    }
    match port.take(timeout_millis, || queue.is_terminated()) {
        Some(task) => {
            let canceled = task.is_canceled();
            task.run(canceled);
            true
        }
        None => false,
    }
}

pub fn XTaskQueueSubmitDelayedCallback(
    raw_handle: *const Queue,
    port: u32,
    delay_millis: u32,
    context: *mut c_void,
    callback: Option<Callback>,
) -> HRESULT {
    match (queue(raw_handle), callback) {
        (Some(queue), Some(callback)) => {
            queue.submit(port, delay_millis, Task::new(context, callback))
        }
        _ => E_INVALIDARG,
    }
}

/// Cancels what is still queued for this queue (callbacks see `canceled`),
/// refuses new work, and invokes `callback` after all outstanding work for
/// this queue has finished.
///
/// With `wait == true`, blocks until all outstanding work is canceled or
/// completed and `callback` (plus any previously registered termination
/// callbacks) has returned. With `wait == false`, returns promptly and runs
/// cancellation/termination callbacks asynchronously.
pub fn XTaskQueueTerminate(
    raw_handle: *const Queue,
    wait: bool,
    context: *mut c_void,
    callback: Option<TerminatedCallback>,
) -> HRESULT {
    let Some(queue) = queue(raw_handle) else {
        return E_INVALIDARG;
    };
    let mut term_cb = callback.map(|cb| TermCallback::new(context, cb));
    let accounting = Arc::clone(&queue.accounting);
    {
        let mut term = lock(&accounting.term);
        term.terminated = true;
        accounting.terminated.store(true, Ordering::Release);
        if !wait && let Some(cb) = term_cb.take() {
            term.pending_callbacks.push(cb);
        }
        accounting.term_cv.notify_all();
    }
    let waiting = queue.drain_pending_tasks();
    if !wait {
        if !waiting.is_empty() {
            thread::spawn(move || {
                velo_tracy::thread_name("xasync: cancel pending");
                placement::title_thread();
                for task in waiting {
                    task.run(true);
                }
            });
        }
        accounting.dispatch_pending_termination_callbacks();
        return S_OK;
    }

    for task in waiting {
        task.run(true);
    }
    accounting.dispatch_pending_termination_callbacks();
    let sync_cb = {
        let term = lock(&accounting.term);
        let mut term = accounting
            .term_cv
            .wait_while(term, |t| {
                t.outstanding > 0 || t.running_callbacks > 0 || !t.pending_callbacks.is_empty()
            })
            .unwrap_or_else(|error| error.into_inner());
        term_cb.map(|cb| {
            term.running_callbacks += 1;
            (cb, RunningCallbackGuard(Arc::clone(&accounting)))
        })
    };
    if let Some((cb, lock_guard)) = sync_cb {
        cb.run();
        drop(lock_guard);
    }
    S_OK
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

pub fn XTaskQueueRegisterMonitor(
    raw_handle: *const Queue,
    context: *mut c_void,
    callback: Option<MonitorCallback>,
    token: *mut u64,
) -> HRESULT {
    let (Some(queue), Some(callback)) = (queue(raw_handle), callback) else {
        return E_INVALIDARG;
    };
    if token.is_null() {
        return E_INVALIDARG;
    }
    let add = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    lock(&queue.monitors).push((add, context as usize, callback as usize));
    // SAFETY: checked non-null.
    unsafe { token.write(add) };
    S_OK
}

pub fn XTaskQueueUnregisterMonitor(raw_handle: *const Queue, token: u64) {
    if let Some(queue) = queue(raw_handle) {
        lock(&queue.monitors).retain(|item| item.0 != token);
    }
}

/// A new handle to the process queue, if there is one.
pub fn XTaskQueueGetCurrentProcessTaskQueue(queue: *mut *const Queue) -> bool {
    let located = process_queue();
    if !queue.is_null() {
        // SAFETY: checked non-null.
        unsafe { queue.write(located.clone().map_or(ptr::null(), Arc::into_raw)) };
    }
    located.is_some()
}

pub fn XTaskQueueSetCurrentProcessTaskQueue(raw_handle: *const Queue) {
    let updated = if raw_handle.is_null() {
        None
    } else {
        queue(raw_handle)
    };
    *lock(&PROCESS_QUEUE) = Some(updated);
}

/// An async block: what the title fills in, then the system area.
#[repr(C)]
pub struct AsyncBlock {
    pub queue: *const Queue,
    pub context: *mut c_void,
    pub callback: Option<CompletionRoutine>,
    /// Ours: [unused, status, result size, unused].
    pub internal: [usize; 4],
}

#[repr(C)]
pub struct ProviderData {
    pub block: *mut AsyncBlock,
    pub buffer_size: usize,
    pub buffer: *mut c_void,
    pub context: *mut c_void,
}

const OP_BEGIN: u32 = 0;
const OP_DO_WORK: u32 = 1;
const OP_GET_RESULT: u32 = 2;
const OP_CANCEL: u32 = 3;
const OP_CLEANUP: u32 = 4;

#[derive(Default)]
struct CallState {
    completing: bool,
    done: bool,
}

/// One call in flight, until its result is taken or it fails.
struct Call {
    provider: Provider,
    context: usize,
    identity: usize,
    state: Mutex<CallState>,
    finished: Condvar,
}

impl Call {
    fn provider(
        &self,
        operation: u32,
        block: *mut AsyncBlock,
        size: usize,
        buffer: *mut c_void,
    ) -> HRESULT {
        let provider_data = ProviderData {
            block,
            buffer_size: size,
            buffer,
            context: self.context as *mut c_void,
        };
        (self.provider)(operation, &provider_data)
    }
}

/// Calls by block address.
static CALLS: LazyLock<Mutex<HashMap<usize, Arc<Call>>>> = LazyLock::new(Default::default);

fn call(block: *mut AsyncBlock) -> Option<Arc<Call>> {
    lock(&CALLS).get(&(block as usize)).cloned()
}

/// The block's status and result-size words.
fn words(block: *mut AsyncBlock) -> (&'static AtomicUsize, &'static AtomicUsize) {
    // SAFETY: the title's block outlives the call; its system area is ours.
    unsafe {
        let internal = std::ptr::addr_of_mut!((*block).internal).cast::<AtomicUsize>();
        (&*internal.add(1), &*internal.add(2))
    }
}

fn status(block: *mut AsyncBlock) -> HRESULT {
    words(block).0.load(Ordering::Acquire) as u32 as i32
}

pub fn XAsyncBegin(
    block: *mut AsyncBlock,
    context: *mut c_void,
    identity: *const c_void,
    _identity_name: *const u8,
    provider: Option<Provider>,
) -> HRESULT {
    let call = match register_call(block, context, identity, provider) {
        Ok(call) => call,
        Err(error) => return error,
    };
    // A failed begin fails the call, so the completion routine still runs.
    let status_code = call.provider(OP_BEGIN, block, 0, ptr::null_mut());
    if status_code < 0 {
        XAsyncComplete(block, status_code, 0);
    }
    S_OK
}

fn register_call(
    block: *mut AsyncBlock,
    context: *mut c_void,
    identity: *const c_void,
    provider: Option<Provider>,
) -> Result<Arc<Call>, HRESULT> {
    let provider = provider.ok_or(E_INVALIDARG)?;
    if block.is_null() {
        return Err(E_INVALIDARG);
    }
    let call = Arc::new(Call {
        provider,
        context: context as usize,
        identity: identity as usize,
        state: Mutex::default(),
        finished: Condvar::new(),
    });
    let mut calls = lock(&CALLS);
    if calls.contains_key(&(block as usize)) {
        return Err(E_INVALIDARG);
    }
    let (status, size) = words(block);
    status.store(E_PENDING as u32 as usize, Ordering::Release);
    size.store(0, Ordering::Release);
    calls.insert(block as usize, call.clone());
    Ok(call)
}

pub(super) fn begin_deferred(
    block: *mut AsyncBlock,
    identity: *const c_void,
) -> Result<
    (
        impl FnOnce() -> bool + Send + 'static,
        impl FnOnce(HRESULT) + Send + 'static,
    ),
    HRESULT,
> {
    extern "system" fn provider(_: u32, _: *const ProviderData) -> HRESULT {
        S_OK
    }
    if block.is_null() {
        return Err(E_INVALIDARG);
    }
    let sender = if unsafe { (*block).callback.is_some() } {
        Some(reserve_dispatch()?)
    } else {
        None
    };
    let call = register_call(block, ptr::null_mut(), identity, Some(provider))?;
    let initial = call.clone();
    let is_cancelled = move || lock(&initial.state).completing;
    let mut waiting = Deferred {
        call,
        address: block as usize,
        sender,
        result: E_ABORT,
    };
    let complete = move |status_code| {
        if status_code != E_PENDING {
            waiting.result = status_code;
        }
        drop(waiting);
    };
    Ok((is_cancelled, complete))
}

type Dispatch = Box<dyn FnOnce() + Send>;
type DispatchSender = std::sync::mpsc::Sender<Dispatch>;

fn reserve_dispatch() -> Result<DispatchSender, HRESULT> {
    const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
    static DISPATCH: Mutex<Option<DispatchSender>> = Mutex::new(None);
    let mut sender = lock(&DISPATCH);
    if let Some(tx) = sender.as_ref() {
        return Ok(tx.clone());
    }
    let (tx, rx) = mpsc::channel::<Dispatch>();
    Builder::new()
        .name("xasync-dispatch".into())
        .spawn(move || {
            velo_tracy::thread_name("xasync: completion dispatch");
            placement::title_thread();
            while let Ok(dispatch) = rx.recv() {
                dispatch();
            }
        })
        .map_err(|_| E_OUTOFMEMORY)?;
    *sender = Some(tx.clone());
    Ok(tx)
}

struct Deferred {
    call: Arc<Call>,
    address: usize,
    sender: Option<DispatchSender>,
    result: HRESULT,
}

impl Drop for Deferred {
    fn drop(&mut self) {
        let Some(dispatch) = publish_call(
            self.call.clone(),
            self.address as *mut AsyncBlock,
            self.result,
            0,
        ) else {
            return;
        };
        let dispatch: Dispatch = Box::new(dispatch);
        match &self.sender {
            Some(tx) => {
                if let Err(unsent) = tx.send(dispatch) {
                    (unsent.0)();
                }
            }
            None => dispatch(),
        }
    }
}

/// Queues the provider's `DoWork` on the block's work port.
pub fn XAsyncSchedule(block: *mut AsyncBlock, delay_millis: u32) -> HRESULT {
    extern "system" fn work(block: *mut c_void, canceled: bool) {
        let block = block.cast::<AsyncBlock>();
        let Some(call) = call(block) else { return };
        let status_code = if canceled {
            E_ABORT
        } else {
            call.provider(OP_DO_WORK, block, 0, ptr::null_mut())
        };
        if status_code != E_PENDING {
            XAsyncComplete(block, status_code, 0);
        }
    }
    if block.is_null() || call(block).is_none() {
        return E_INVALIDARG;
    }
    // SAFETY: a block in flight is valid.
    let raw_handle = unsafe { (*block).queue };
    match queue(raw_handle) {
        Some(queue) => queue.submit(WORK, delay_millis, Task::new(block.cast(), work)),
        None => E_INVALIDARG,
    }
}

/// Records the result (the first one wins), wakes waiters and queues the
/// completion routine on the block's completion port.
pub fn XAsyncComplete(block: *mut AsyncBlock, result: HRESULT, required_size: usize) {
    let Some(call) = call(block) else { return };
    complete_call(call, block, result, required_size);
}

/// Like [`XAsyncComplete`], but only completes the call if `block` still
/// refers to the exact `expected_context` (guards against a worker finishing
/// after cancel + block reuse at the same address).
fn complete_with_context(
    block: *mut AsyncBlock,
    expected_context: usize,
    result: HRESULT,
    required_size: usize,
) {
    let Some(call) = call(block) else { return };
    if call.context != expected_context {
        return;
    }
    complete_call(call, block, result, required_size);
}

fn complete_call(call: Arc<Call>, block: *mut AsyncBlock, result: HRESULT, required_size: usize) {
    if let Some(dispatch) = publish_call(call, block, result, required_size) {
        dispatch();
    }
}

fn publish_call(
    call: Arc<Call>,
    block: *mut AsyncBlock,
    result: HRESULT,
    required_size: usize,
) -> Option<impl FnOnce() + Send + 'static> {
    if result == E_PENDING {
        return None;
    }
    {
        let mut current_state = lock(&call.state);
        if current_state.completing {
            return None;
        }
        current_state.completing = true;
    }
    // Read and retain before publishing: once the status is set (or `OP_CLEANUP`
    // runs), the title may free or reuse the block and close its queue handle (velo #5490).
    // SAFETY: a block in flight is valid; status stays `E_PENDING` until
    // published below.
    let (completion_queue, routine) = unsafe {
        let routine = (*block).callback;
        let and_then_result = routine.and_then(|_| queue((*block).queue));
        (and_then_result, routine)
    };
    let (status, size) = words(block);
    let release_now = result < 0 || required_size == 0;
    if release_now {
        // Run cleanup before removing `block` from `CALLS` and publishing
        // `status`: neither `CALLS` nor `call.state` is held during
        // `OP_CLEANUP`, `block` remains valid, and `XAsyncGetStatus(_, true)`
        // keeps waiting until completion is published.
        call.provider(OP_CLEANUP, block, 0, ptr::null_mut());
    }
    {
        // Hold `CALLS` across removal and `status.store` so no concurrent
        // `XAsyncGetStatus(block, true)` can miss `block` in `CALLS` while
        // `status(block)` is still `E_PENDING`, and removal precedes
        // `status.store` so a caller seeing the terminal status can reuse
        // `block` immediately.
        let mut calls = lock(&CALLS);
        let mut current_state = lock(&call.state);
        if release_now
            && calls
                .get(&(block as usize))
                .is_some_and(|current| Arc::ptr_eq(current, &call))
        {
            calls.remove(&(block as usize));
        }
        size.store(required_size, Ordering::Release);
        status.store(result as u32 as usize, Ordering::Release);
        current_state.done = true;
        call.finished.notify_all();
    }
    let task = Task::completion(block, routine?);
    Some(move || match completion_queue {
        Some(queue) if queue.submit(COMPLETION, 0, task) == S_OK => {}
        _ => task.run(true),
    })
}

pub fn XAsyncGetStatus(block: *mut AsyncBlock, wait: bool) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    if wait && let Some(call) = call(block) {
        let current_state = lock(&call.state);
        drop(call.finished.wait_while(current_state, |s| !s.done));
    }
    status(block)
}

pub fn XAsyncGetResultSize(block: *mut AsyncBlock, output: *mut usize) -> HRESULT {
    if block.is_null() || output.is_null() {
        return E_INVALIDARG;
    }
    let status_code = status(block);
    // Any nonnegative completion carries a result, not just S_OK: S_FALSE
    // is a success code too and a provider may return data with it.
    if status_code >= 0 {
        // SAFETY: checked non-null.
        unsafe { output.write(words(block).1.load(Ordering::Acquire)) };
    }
    status_code
}

/// Asks the provider to cancel; the call fails with `E_ABORT` unless the
/// provider completed it first.
pub fn XAsyncCancel(block: *mut AsyncBlock) {
    if let Some(call) = call(block) {
        if lock(&call.state).completing {
            return;
        }
        call.provider(OP_CANCEL, block, 0, ptr::null_mut());
        complete_call(call, block, E_ABORT, 0);
    }
}

/// Has the provider write the result into `buffer`, then ends the call.
pub fn XAsyncGetResult(
    block: *mut AsyncBlock,
    identity: *const c_void,
    buffer_size: usize,
    buffer: *mut c_void,
    consumed: *mut usize,
) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    let status_code = status(block);
    let size = words(block).1.load(Ordering::Acquire);
    if status_code < 0 || size == 0 {
        if status_code >= 0 && !consumed.is_null() {
            // SAFETY: checked non-null.
            unsafe { consumed.write(0) };
        }
        return status_code;
    }
    // Validate and remove atomically so two concurrent callers cannot race
    // `OP_GET_RESULT` against `OP_CLEANUP`, while leaving the call intact on
    // retriable validation errors (`E_INVALIDARG`, `E_NOT_SUFFICIENT_BUFFER`).
    let call = {
        let mut calls = lock(&CALLS);
        let Some(call) = calls.get(&(block as usize)) else {
            return E_ILLEGAL_METHOD_CALL;
        };
        if call.identity != identity as usize {
            return E_INVALIDARG;
        }
        if buffer_size < size || buffer.is_null() {
            return E_NOT_SUFFICIENT_BUFFER;
        }
        calls.remove(&(block as usize)).expect("checked present")
    };
    let status_code = call.provider(OP_GET_RESULT, block, buffer_size, buffer);
    if !consumed.is_null() {
        // SAFETY: checked non-null.
        unsafe { consumed.write(size) };
    }
    call.provider(OP_CLEANUP, block, 0, ptr::null_mut());
    status_code
}

/// Starts a call on `block` that is already over: it completes with `hr`
/// and no result data, through the block's completion port as usual.
pub fn finished(block: *mut AsyncBlock, identity: *const c_void, hresult: HRESULT) -> HRESULT {
    finished_with(
        block,
        identity,
        if hresult < 0 {
            Err(hresult)
        } else {
            Ok(Vec::new())
        },
    )
}

/// Like [`finished`], with the bytes `XAsyncGetResult` hands out for
/// `identity` (an error has none).
pub fn finished_with(
    block: *mut AsyncBlock,
    identity: *const c_void,
    result: Result<Vec<u8>, HRESULT>,
) -> HRESULT {
    type Data = Result<Vec<u8>, HRESULT>;
    extern "system" fn provider(operation: u32, provider_data: *const ProviderData) -> HRESULT {
        // SAFETY: the runtime passes valid provider data; the context is the
        // boxed result until cleanup frees it.
        let payload = unsafe { &*provider_data };
        let result = payload.context.cast::<Data>();
        match operation {
            // SAFETY: boxed in `finished_with`; nothing runs after cleanup.
            OP_CLEANUP => drop(unsafe { Box::from_raw(result) }),
            OP_BEGIN => {
                // SAFETY: as above. Copied out: completing may clean up.
                let (status_code, length) = match unsafe { &*result } {
                    Ok(raw_bytes) => (S_OK, raw_bytes.len()),
                    Err(error) => (*error, 0),
                };
                XAsyncComplete(payload.block, status_code, length);
            }
            // SAFETY: as above; the runtime checked the buffer's size.
            OP_GET_RESULT => unsafe {
                if let Ok(raw_bytes) = &*result {
                    payload
                        .buffer
                        .cast::<u8>()
                        .copy_from(raw_bytes.as_ptr(), raw_bytes.len());
                }
            },
            _ => {}
        }
        S_OK
    }
    let context = Box::into_raw(Box::new(result));
    let status_code = XAsyncBegin(block, context.cast(), identity, ptr::null(), Some(provider));
    if status_code < 0 {
        // Refused before the call existed, so no cleanup will come.
        // SAFETY: still ours.
        drop(unsafe { Box::from_raw(context) });
    }
    status_code
}

/// Like [`finished_with`], but the result comes from `work`, run on a
/// thread of ours; the call stays pending until it returns (a dialog, say).
pub fn pending_with(
    block: *mut AsyncBlock,
    identity: *const c_void,
    workload: impl FnOnce() -> Result<Vec<u8>, HRESULT> + Send + 'static,
) -> HRESULT {
    type WorkFn = Box<dyn FnOnce() -> Result<Vec<u8>, HRESULT> + Send>;
    struct PendingData {
        inner: Mutex<(Option<WorkFn>, Vec<u8>)>,
        cleaned: AtomicBool,
    }
    extern "system" fn provider(operation: u32, provider_data: *const ProviderData) -> HRESULT {
        // SAFETY: the runtime passes valid provider data; the context is an
        // `Arc<PendingData>` reference owned by the call until `OP_CLEANUP`.
        let payload = unsafe { &*provider_data };
        let current_state = payload.context.cast::<PendingData>();
        match operation {
            OP_CLEANUP => {
                // SAFETY: owned `Arc` reference from `pending_with`.
                let arc = unsafe { Arc::from_raw(current_state) };
                arc.cleaned.store(true, Ordering::Release);
            }
            OP_BEGIN => {
                // SAFETY: `state` is alive while `OP_BEGIN` runs; increment
                // before handing an owned `Arc` to the worker thread so
                // cancellation (`OP_CLEANUP`) cannot free it underneath us.
                let worker_state = unsafe {
                    Arc::increment_strong_count(current_state);
                    Arc::from_raw(current_state)
                };
                let workload = worker_state
                    .inner
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .0
                    .take();
                let (block, context) =
                    (payload.block as usize, Arc::as_ptr(&worker_state) as usize);
                thread::spawn(move || {
                    velo_tracy::thread_name("xasync: asynchronous work");
                    // (Its completion can run the title's callback on this thread.)
                    placement::title_thread();
                    let result = workload.map_or(Err(E_ABORT), |workload| workload());
                    if worker_state.cleaned.load(Ordering::Acquire) {
                        return;
                    }
                    let (status_code, length) = match &result {
                        Ok(raw_bytes) => (S_OK, raw_bytes.len()),
                        Err(error) => (*error, 0),
                    };
                    if let Ok(raw_bytes) = result {
                        worker_state
                            .inner
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .1 = raw_bytes;
                    }
                    // `worker_state` stays alive across `complete_with_context`,
                    // so `context` cannot alias a newer call at the same `block`.
                    complete_with_context(block as *mut AsyncBlock, context, status_code, length);
                });
            }
            // SAFETY: as above; the runtime checked the buffer's size.
            OP_GET_RESULT => unsafe {
                let nested = (*current_state)
                    .inner
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                payload
                    .buffer
                    .cast::<u8>()
                    .copy_from(nested.1.as_ptr(), nested.1.len());
            },
            _ => {}
        }
        S_OK
    }
    let current_state = Arc::new(PendingData {
        inner: Mutex::new((Some(Box::new(workload)), Vec::new())),
        cleaned: AtomicBool::new(false),
    });
    let context = Arc::into_raw(current_state);
    let status_code = XAsyncBegin(
        block,
        context.cast_mut().cast(),
        identity,
        ptr::null(),
        Some(provider),
    );
    if status_code < 0 {
        // SAFETY: refused before the call existed; still ours.
        drop(unsafe { Arc::from_raw(context) });
    }
    status_code
}

/// The result of a call begun with [`finished_with`] for `identity`, as a
/// `T` written through `out`.
pub fn result<T>(block: *mut AsyncBlock, identity: *const c_void, output: *mut T) -> HRESULT {
    XAsyncGetResult(
        block,
        identity,
        size_of::<T>(),
        output.cast(),
        ptr::null_mut(),
    )
}

/// The bytes of a value, for [`finished_with`].
pub fn bytes<T: Copy>(value: T) -> Vec<u8> {
    // SAFETY: a `Copy` value is plain data; padding bytes are never read.
    unsafe { slice::from_raw_parts((&raw const value).cast::<u8>(), size_of::<T>()) }.to_vec()
}

type Work = extern "system" fn(*mut AsyncBlock) -> HRESULT;

/// Runs `work` on the block's work port as an async call of its own; its
/// return value is the call's result.
pub fn XAsyncRun(block: *mut AsyncBlock, workload: Option<Work>) -> HRESULT {
    extern "system" fn provider(operation: u32, provider_data: *const ProviderData) -> HRESULT {
        // SAFETY: the runtime passes valid provider data.
        let payload = unsafe { &*provider_data };
        match operation {
            OP_BEGIN => XAsyncSchedule(payload.block, 0),
            OP_DO_WORK => {
                // SAFETY: the context is the `Work` given to `XAsyncRun`.
                let workload = unsafe { mem::transmute::<*mut c_void, Work>(payload.context) };
                workload(payload.block)
            }
            _ => S_OK,
        }
    }
    let Some(workload) = workload else {
        return E_INVALIDARG;
    };
    let identity = XAsyncRun as *const c_void;
    XAsyncBegin(
        block,
        workload as *mut c_void,
        identity,
        ptr::null(),
        Some(provider),
    )
}

// The object `QueryApiImpl` returns. Each method takes the object first,
// then the API's arguments; slot offsets as titles call them.

pub static OBJECT: Object = Object::new("task queue", &VTABLE);

/// Its interface id is the provider's.
pub const INTERFACES: &[Interface] = &[(PROVIDER, PROVIDER, &OBJECT)];

type This = *const Object;
extern "system" fn m_get_status(_: This, async_block: *mut AsyncBlock, wait: u8) -> HRESULT {
    XAsyncGetStatus(async_block, wait != 0)
}
extern "system" fn m_get_result_size(
    _: This,
    async_block: *mut AsyncBlock,
    output: *mut usize,
) -> HRESULT {
    XAsyncGetResultSize(async_block, output)
}
extern "system" fn m_cancel(_: This, async_block: *mut AsyncBlock) {
    XAsyncCancel(async_block)
}
extern "system" fn m_run(_: This, async_block: *mut AsyncBlock, workload: Option<Work>) -> HRESULT {
    XAsyncRun(async_block, workload)
}
extern "system" fn m_begin(
    _: This,
    async_block: *mut AsyncBlock,
    context: *mut c_void,
    identity: *const c_void,
    name: *const u8,
    provider: Option<Provider>,
) -> HRESULT {
    XAsyncBegin(async_block, context, identity, name, provider)
}
extern "system" fn m_schedule(_: This, async_block: *mut AsyncBlock, delay: u32) -> HRESULT {
    XAsyncSchedule(async_block, delay)
}
extern "system" fn m_complete(
    _: This,
    async_block: *mut AsyncBlock,
    hresult: HRESULT,
    size: usize,
) {
    XAsyncComplete(async_block, hresult, size)
}
extern "system" fn m_get_result(
    _: This,
    async_block: *mut AsyncBlock,
    identity: *const c_void,
    size: usize,
    buffer: *mut c_void,
    consumed: *mut usize,
) -> HRESULT {
    XAsyncGetResult(async_block, identity, size, buffer, consumed)
}
extern "system" fn m_create(
    _: This,
    workload: u32,
    completion: u32,
    queue: *mut *const Queue,
) -> HRESULT {
    XTaskQueueCreate(workload, completion, queue)
}
extern "system" fn m_create_composite(
    _: This,
    workload: *const c_void,
    completion: *const c_void,
    queue: *mut *const Queue,
) -> HRESULT {
    XTaskQueueCreateComposite(workload, completion, queue)
}
extern "system" fn m_get_port(
    _: This,
    queue: *const Queue,
    port: u32,
    output: *mut *const c_void,
) -> HRESULT {
    XTaskQueueGetPort(queue, port, output)
}
extern "system" fn m_duplicate(_: This, queue: *const Queue, output: *mut *const Queue) -> HRESULT {
    XTaskQueueDuplicateHandle(queue, output)
}
extern "system" fn m_dispatch(_: This, queue: *const Queue, port: u32, timeout: u32) -> bool {
    XTaskQueueDispatch(queue, port, timeout)
}
extern "system" fn m_close(_: This, queue: *const Queue) {
    XTaskQueueCloseHandle(queue)
}
extern "system" fn m_submit(
    _: This,
    queue: *const Queue,
    port: u32,
    context: *mut c_void,
    callback: Option<Callback>,
) -> HRESULT {
    XTaskQueueSubmitDelayedCallback(queue, port, 0, context, callback)
}
extern "system" fn m_submit_delayed(
    _: This,
    queue: *const Queue,
    port: u32,
    delay: u32,
    context: *mut c_void,
    callback: Option<Callback>,
) -> HRESULT {
    XTaskQueueSubmitDelayedCallback(queue, port, delay, context, callback)
}
extern "system" fn m_terminate(
    _: This,
    queue: *const Queue,
    wait: u8,
    context: *mut c_void,
    callback: Option<TerminatedCallback>,
) -> HRESULT {
    XTaskQueueTerminate(queue, wait != 0, context, callback)
}
extern "system" fn m_register_monitor(
    _: This,
    queue: *const Queue,
    context: *mut c_void,
    callback: Option<MonitorCallback>,
    token: *mut u64,
) -> HRESULT {
    XTaskQueueRegisterMonitor(queue, context, callback, token)
}
extern "system" fn m_unregister_monitor(_: This, queue: *const Queue, token: u64) {
    XTaskQueueUnregisterMonitor(queue, token)
}
extern "system" fn m_get_process_queue(_: This, queue: *mut *const Queue) -> bool {
    XTaskQueueGetCurrentProcessTaskQueue(queue)
}
extern "system" fn m_set_process_queue(_: This, queue: *const Queue) {
    XTaskQueueSetCurrentProcessTaskQueue(queue)
}
/// The runtime's debug check that the caller is not a time-critical thread,
/// which every runtime call in a title makes first.
extern "system" fn m_check_thread(_: This) {}

static VTABLE: Methods<31> = Methods([
    missing::<0> as *const (),         // 0x00 QueryInterface
    add_ref as *const (),              // 0x08 AddRef
    add_ref as *const (),              // 0x10 Release: the object is static
    m_get_status as *const (),         // 0x18
    m_get_result_size as *const (),    // 0x20
    m_cancel as *const (),             // 0x28
    m_run as *const (),                // 0x30
    m_begin as *const (),              // 0x38
    missing::<8> as *const (),         // 0x40
    m_schedule as *const (),           // 0x48
    m_complete as *const (),           // 0x50
    m_get_result as *const (),         // 0x58
    m_create as *const (),             // 0x60
    m_create_composite as *const (),   // 0x68
    m_get_port as *const (),           // 0x70
    m_duplicate as *const (),          // 0x78
    m_dispatch as *const (),           // 0x80
    m_close as *const (),              // 0x88
    m_submit as *const (),             // 0x90
    m_submit_delayed as *const (),     // 0x98
    missing::<20> as *const (),        // 0xa0 register a wait handle
    missing::<21> as *const (),        // 0xa8 unregister it
    m_terminate as *const (),          // 0xb0
    m_register_monitor as *const (),   // 0xb8
    m_unregister_monitor as *const (), // 0xc0
    m_get_process_queue as *const (),  // 0xc8
    m_set_process_queue as *const (),  // 0xd0
    missing::<27> as *const (),        // 0xd8 thread time-sensitivity
    missing::<28> as *const (),        // 0xe0
    m_check_thread as *const (),       // 0xe8
    missing::<30> as *const (),        // 0xf0
]);

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;
    use std::sync::Barrier;

    fn manual_queue() -> *const Queue {
        let mut null_result = ptr::null();
        assert_eq!(XTaskQueueCreate(0, 0, &mut null_result), S_OK);
        assert!(!null_result.is_null());
        null_result
    }

    #[test]
    fn deferred_cancel_ignores_late_completion_after_reuse_or_free() {
        let mut block = Box::new(AsyncBlock {
            queue: ptr::null(),
            context: ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        });
        let pointer = &raw mut *block;
        let (active, abandoned) = begin_deferred(pointer, ptr::null()).unwrap();
        assert!(!active());
        drop(abandoned);
        assert_eq!(status(pointer), E_ABORT);
        let (cancelled, previous) = begin_deferred(pointer, ptr::null()).unwrap();
        XAsyncCancel(pointer);
        assert_eq!(status(pointer), E_ABORT);
        let (released, following) = begin_deferred(pointer, ptr::null()).unwrap();
        assert!(cancelled());
        previous(S_OK);
        assert_eq!(status(pointer), E_PENDING);
        XAsyncCancel(pointer);
        drop(block);
        assert!(released());
        following(S_OK);
    }

    #[test]
    fn deferred_completion_publishes_the_status_and_rejects_null_blocks() {
        assert_eq!(
            begin_deferred(ptr::null_mut(), ptr::null()).err(),
            Some(E_INVALIDARG)
        );
        let mut block = Box::new(AsyncBlock {
            queue: ptr::null(),
            context: ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        });
        let pointer = &raw mut *block;
        let (_, finished) = begin_deferred(pointer, ptr::null()).unwrap();
        assert_eq!(
            begin_deferred(pointer, ptr::null()).err(),
            Some(E_INVALIDARG)
        );
        assert_eq!(XAsyncGetStatus(pointer, false), E_PENDING);
        let waiter = {
            let address = pointer as usize;
            std::thread::spawn(move || XAsyncGetStatus(address as *mut AsyncBlock, true))
        };
        std::thread::spawn(move || finished(E_NOT_SUFFICIENT_BUFFER))
            .join()
            .unwrap();
        assert_eq!(waiter.join().unwrap(), E_NOT_SUFFICIENT_BUFFER);
        assert_eq!(XAsyncGetStatus(pointer, false), E_NOT_SUFFICIENT_BUFFER);
        assert!(call(pointer).is_none());
    }

    #[test]
    fn deferred_immediate_callback_can_wait_for_next_fifo_job() {
        use std::sync::mpsc::{Sender, channel};
        type Job = Box<dyn FnOnce(HRESULT) + Send>;
        struct Context(Sender<Job>, Sender<HRESULT>);

        extern "system" fn resubmit(async_block: *mut AsyncBlock) {
            let mut block = unsafe { Box::from_raw(async_block) };
            let ctx = unsafe { Box::from_raw(block.context.cast::<Context>()) };
            block.callback = None;
            let pointer = &raw mut *block;
            if let Ok((_, following)) = begin_deferred(pointer, ptr::null())
                && ctx.0.send(Box::new(following)).is_ok()
            {
                let _ = ctx.1.send(XAsyncGetStatus(pointer, true));
            }
        }

        let mut queue = ptr::null();
        assert_eq!(XTaskQueueCreate(0, 3, &mut queue), S_OK);
        let (submit, tasks) = channel();
        let (finished, result) = channel();
        let pointer = Box::into_raw(Box::new(AsyncBlock {
            queue,
            context: Box::into_raw(Box::new(Context(submit, finished))).cast(),
            callback: Some(resubmit),
            internal: [0; 4],
        }));
        let (_, first) = begin_deferred(pointer, ptr::null()).unwrap();
        let worker_thread = std::thread::spawn(move || {
            first(S_OK);
            let following = tasks.recv_timeout(Duration::from_secs(2)).unwrap();
            following(E_INVALIDARG);
        });
        assert_eq!(
            result.recv_timeout(Duration::from_secs(2)).unwrap(),
            E_INVALIDARG
        );
        worker_thread.join().unwrap();
        XTaskQueueCloseHandle(queue);
    }

    #[test]
    fn pending_with_cancel_before_worker_finishes_does_not_uaf_or_corrupt_reused_block() {
        let manual_queue_result = manual_queue();
        let mut block = Box::new(AsyncBlock {
            queue: manual_queue_result,
            context: ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        });
        let identity = 0x1111usize as *const c_void;
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

        assert_eq!(
            pending_with(&mut *block, identity, move || {
                let _ = rx.recv();
                let _ = done_tx.send(());
                Ok(vec![1, 2, 3, 4])
            }),
            S_OK
        );
        assert_eq!(XAsyncGetStatus(&mut *block, false), E_PENDING);

        // Cancel while the worker is still blocked: triggers OP_CLEANUP immediately.
        XAsyncCancel(&mut *block);
        assert_eq!(XAsyncGetStatus(&mut *block, false), E_ABORT);

        // Immediately reuse the exact same AsyncBlock for a new pending call.
        let (tx2, rx2) = std::sync::mpsc::channel::<()>();
        let identity2 = 0x2222usize as *const c_void;
        assert_eq!(
            pending_with(&mut *block, identity2, move || {
                let _ = rx2.recv();
                Ok(vec![9, 8])
            }),
            S_OK
        );

        // Let the first (canceled) worker complete; it must not UAF or complete call #2.
        tx.send(()).unwrap();
        done_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(XAsyncGetStatus(&mut *block, false), E_PENDING);

        // Now complete call #2 and verify its exact result.
        tx2.send(()).unwrap();
        assert_eq!(XAsyncGetStatus(&mut *block, true), S_OK);
        let mut output = [0u8; 2];
        let mut consumed = 0usize;
        assert_eq!(
            XAsyncGetResult(
                &mut *block,
                identity2,
                output.len(),
                output.as_mut_ptr().cast(),
                &mut consumed
            ),
            S_OK
        );
        assert_eq!(consumed, 2);
        assert_eq!(output, [9, 8]);
        XTaskQueueCloseHandle(manual_queue_result);
    }

    #[test]
    fn get_result_claims_call_exclusively_under_concurrent_callers() {
        let manual_queue_result = manual_queue();
        let identity = 0x3333usize as *const c_void;
        for _ in 0..32 {
            let mut block = Box::new(AsyncBlock {
                queue: manual_queue_result,
                context: ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            });
            assert_eq!(
                finished_with(&mut *block, identity, Ok(vec![0xDE, 0xAD, 0xBE, 0xEF])),
                S_OK
            );
            assert_eq!(XAsyncGetStatus(&mut *block, true), S_OK);

            // A too-small buffer must fail without consuming the call.
            let mut tiny = [0u8; 2];
            assert_eq!(
                XAsyncGetResult(
                    &mut *block,
                    identity,
                    tiny.len(),
                    tiny.as_mut_ptr().cast(),
                    ptr::null_mut()
                ),
                E_NOT_SUFFICIENT_BUFFER
            );

            let block_address = (&mut *block as *mut AsyncBlock) as usize;
            let id_address = identity as usize;
            let barrier = Arc::new(Barrier::new(2));
            let b1 = barrier.clone();
            let t1 = std::thread::spawn(move || {
                let mut buffer = [0u8; 4];
                b1.wait();
                let status_code = XAsyncGetResult(
                    block_address as *mut AsyncBlock,
                    id_address as *const c_void,
                    buffer.len(),
                    buffer.as_mut_ptr().cast(),
                    ptr::null_mut(),
                );
                (status_code, buffer)
            });
            let mut buf2 = [0u8; 4];
            barrier.wait();
            let hr2 = XAsyncGetResult(
                &mut *block,
                identity,
                buf2.len(),
                buf2.as_mut_ptr().cast(),
                ptr::null_mut(),
            );
            let (hr1, buf1) = t1.join().unwrap();

            assert!(
                (hr1 == S_OK && buf1 == [0xDE, 0xAD, 0xBE, 0xEF] && hr2 == E_ILLEGAL_METHOD_CALL)
                    || (hr2 == S_OK
                        && buf2 == [0xDE, 0xAD, 0xBE, 0xEF]
                        && hr1 == E_ILLEGAL_METHOD_CALL),
                "unexpected results: hr1={hr1:#x} hr2={hr2:#x}"
            );
        }
        XTaskQueueCloseHandle(manual_queue_result);
    }

    #[test]
    fn delayed_callback_on_terminated_queue_runs_canceled_and_is_not_enqueued() {
        extern "system" fn cb(context: *mut c_void, canceled: bool) {
            // SAFETY: points to an `AtomicUsize` kept alive until after terminate returns.
            let flag = unsafe { &*context.cast::<AtomicUsize>() };
            flag.store(if canceled { 2 } else { 1 }, Ordering::Release);
        }

        let manual_queue_result = manual_queue();
        let current_state = Box::new(AtomicUsize::new(0));
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(
                manual_queue_result,
                WORK,
                25,
                (&*current_state as *const AtomicUsize).cast_mut().cast(),
                Some(cb),
            ),
            S_OK
        );
        assert_eq!(
            XTaskQueueTerminate(manual_queue_result, true, ptr::null_mut(), None),
            S_OK
        );

        // With `wait = true`, the delayed callback must ALREADY have run canceled
        // before `XTaskQueueTerminate` returns.
        assert_eq!(
            current_state.load(Ordering::Acquire),
            2,
            "delayed callback must complete with canceled=true before wait=true returns"
        );
        assert!(
            !XTaskQueueDispatch(manual_queue_result, WORK, 0),
            "terminated queue must not enqueue delayed task"
        );
        XTaskQueueCloseHandle(manual_queue_result);
    }

    #[test]
    fn terminate_wait_true_cancels_long_delayed_callback_before_termination_callback() {
        struct Ctx {
            events: Mutex<Vec<&'static str>>,
        }
        extern "system" fn delayed_cb(context: *mut c_void, canceled: bool) {
            // SAFETY: `Ctx` outlives `XTaskQueueTerminate(wait=true)`.
            let context = unsafe { &*context.cast::<Ctx>() };
            lock(&context.events).push(if canceled {
                "delayed_canceled"
            } else {
                "delayed_ran"
            });
        }
        extern "system" fn term_cb(context: *mut c_void) {
            // SAFETY: `Ctx` outlives `XTaskQueueTerminate(wait=true)`.
            let context = unsafe { &*context.cast::<Ctx>() };
            lock(&context.events).push("terminated");
        }

        let manual_queue_result = manual_queue();
        let context = Box::new(Ctx {
            events: Mutex::new(Vec::new()),
        });
        let raw_context = (&*context as *const Ctx).cast_mut().cast();

        // A multi-second delay must be woken promptly on termination rather than
        // blocking for the full delay duration.
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(
                manual_queue_result,
                WORK,
                5_000,
                raw_context,
                Some(delayed_cb)
            ),
            S_OK
        );
        let started = Instant::now();
        assert_eq!(
            XTaskQueueTerminate(manual_queue_result, true, raw_context, Some(term_cb)),
            S_OK
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "termination should wake delayed submissions promptly, took {:?}",
            started.elapsed()
        );
        assert_eq!(
            *lock(&context.events),
            vec!["delayed_canceled", "terminated"]
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(
                manual_queue_result,
                WORK,
                0,
                raw_context,
                Some(delayed_cb)
            ),
            E_ABORT
        );
        XTaskQueueCloseHandle(manual_queue_result);
    }

    #[test]
    fn terminate_wait_true_blocks_until_in_flight_manual_and_immediate_callbacks_finish() {
        struct InFlightCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            events: Mutex<Vec<&'static str>>,
        }
        extern "system" fn work_cb(context: *mut c_void, canceled: bool) {
            // SAFETY: `InFlightCtx` outlives both worker and terminate threads.
            let context = unsafe { &*context.cast::<InFlightCtx>() };
            assert!(!canceled, "in-flight callback started before termination");
            if let Some(tx) = lock(&context.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&context.release_rx).take() {
                let _ = rx.recv();
            }
            lock(&context.events).push("in_flight_done");
        }
        extern "system" fn term_cb(context: *mut c_void) {
            // SAFETY: `InFlightCtx` outlives terminate.
            let context = unsafe { &*context.cast::<InFlightCtx>() };
            lock(&context.events).push("terminated");
        }

        // Exercise both Mode::Manual (0) and Mode::Immediate (3).
        for chosen_mode in [0u32, 3u32] {
            let mut null_result = ptr::null();
            assert_eq!(XTaskQueueCreate(chosen_mode, 0, &mut null_result), S_OK);

            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let context = Arc::new(InFlightCtx {
                entered_tx: Mutex::new(Some(entered_tx)),
                release_rx: Mutex::new(Some(release_rx)),
                events: Mutex::new(Vec::new()),
            });
            let context_pointer = Arc::as_ptr(&context) as usize;
            let q_address = null_result as usize;

            let runner = if chosen_mode == 0 {
                assert_eq!(
                    XTaskQueueSubmitDelayedCallback(
                        null_result,
                        WORK,
                        0,
                        context_pointer as *mut c_void,
                        Some(work_cb)
                    ),
                    S_OK
                );
                std::thread::spawn(move || {
                    assert!(XTaskQueueDispatch(
                        q_address as *const Queue,
                        WORK,
                        INFINITE
                    ));
                })
            } else {
                std::thread::spawn(move || {
                    assert_eq!(
                        XTaskQueueSubmitDelayedCallback(
                            q_address as *const Queue,
                            WORK,
                            0,
                            context_pointer as *mut c_void,
                            Some(work_cb),
                        ),
                        S_OK
                    );
                })
            };

            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            let (term_done_tx, term_done_rx) = std::sync::mpsc::channel();
            let terminator = std::thread::spawn(move || {
                let status_code = XTaskQueueTerminate(
                    q_address as *const Queue,
                    true,
                    context_pointer as *mut c_void,
                    Some(term_cb),
                );
                let _ = term_done_tx.send(status_code);
            });

            assert!(
                term_done_rx
                    .recv_timeout(Duration::from_millis(50))
                    .is_err(),
                "wait=true must block while mode={chosen_mode} callback is in flight"
            );
            assert!(
                lock(&context.events).is_empty(),
                "termination callback must not run while mode={chosen_mode} callback is in flight"
            );

            release_tx.send(()).unwrap();
            assert_eq!(
                term_done_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                S_OK
            );
            terminator.join().unwrap();
            runner.join().unwrap();

            assert_eq!(*lock(&context.events), vec!["in_flight_done", "terminated"]);
            XTaskQueueCloseHandle(null_result);
        }
    }

    #[test]
    fn terminate_wait_true_tracks_thread_pool_and_serialized_ports() {
        struct PortCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            events: Mutex<Vec<&'static str>>,
        }
        extern "system" fn blocking_cb(context: *mut c_void, canceled: bool) {
            // SAFETY: `PortCtx` outlives termination.
            let context = unsafe { &*context.cast::<PortCtx>() };
            assert!(!canceled, "first callback started before termination");
            if let Some(tx) = lock(&context.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&context.release_rx).take() {
                let _ = rx.recv();
            }
            lock(&context.events).push("in_flight_done");
        }
        extern "system" fn queued_cb(context: *mut c_void, canceled: bool) {
            // SAFETY: `PortCtx` outlives termination.
            let context = unsafe { &*context.cast::<PortCtx>() };
            lock(&context.events).push(if canceled {
                "queued_canceled"
            } else {
                "queued_ran"
            });
        }
        extern "system" fn term_cb(context: *mut c_void) {
            // SAFETY: `PortCtx` outlives termination.
            let context = unsafe { &*context.cast::<PortCtx>() };
            lock(&context.events).push("terminated");
        }

        // 1 = Mode::ThreadPool, 2 = Mode::Serialized
        for chosen_mode in [1u32, 2u32] {
            let mut null_result = ptr::null();
            assert_eq!(
                XTaskQueueCreate(chosen_mode, chosen_mode, &mut null_result),
                S_OK
            );

            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let context = Arc::new(PortCtx {
                entered_tx: Mutex::new(Some(entered_tx)),
                release_rx: Mutex::new(Some(release_rx)),
                events: Mutex::new(Vec::new()),
            });
            let context_pointer = Arc::as_ptr(&context) as usize;
            let q_address = null_result as usize;

            assert_eq!(
                XTaskQueueSubmitDelayedCallback(
                    null_result,
                    WORK,
                    0,
                    context_pointer as *mut c_void,
                    Some(blocking_cb)
                ),
                S_OK
            );
            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            if chosen_mode == 2 {
                // Serialized worker is blocked in `blocking_cb`, so this second task stays queued.
                assert_eq!(
                    XTaskQueueSubmitDelayedCallback(
                        null_result,
                        WORK,
                        0,
                        context_pointer as *mut c_void,
                        Some(queued_cb),
                    ),
                    S_OK
                );
            } else {
                // Delayed task on the thread-pool completion port must also cancel before termination ends.
                assert_eq!(
                    XTaskQueueSubmitDelayedCallback(
                        null_result,
                        COMPLETION,
                        5_000,
                        context_pointer as *mut c_void,
                        Some(queued_cb),
                    ),
                    S_OK
                );
            }

            let (term_done_tx, term_done_rx) = std::sync::mpsc::channel();
            let terminator = std::thread::spawn(move || {
                let status_code = XTaskQueueTerminate(
                    q_address as *const Queue,
                    true,
                    context_pointer as *mut c_void,
                    Some(term_cb),
                );
                let _ = term_done_tx.send(status_code);
            });

            assert!(
                term_done_rx
                    .recv_timeout(Duration::from_millis(50))
                    .is_err(),
                "wait=true must wait for mode={chosen_mode} in-flight callback"
            );

            release_tx.send(()).unwrap();
            assert_eq!(
                term_done_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                S_OK
            );
            terminator.join().unwrap();

            let events = lock(&context.events).clone();
            assert_eq!(
                events.len(),
                3,
                "unexpected events for mode={chosen_mode}: {events:?}"
            );
            assert!(
                events.contains(&"queued_canceled"),
                "missing queued_canceled: {events:?}"
            );
            assert!(
                events.contains(&"in_flight_done"),
                "missing in_flight_done: {events:?}"
            );
            assert_eq!(
                events.last(),
                Some(&"terminated"),
                "terminated must run last: {events:?}"
            );
            XTaskQueueCloseHandle(null_result);
        }
    }

    #[test]
    fn terminate_wait_false_returns_promptly_and_runs_callback_asynchronously() {
        // Case A: empty queue must NOT invoke the termination callback synchronously.
        struct AsyncOnlyCtx {
            caller_tid: std::thread::ThreadId,
            allow_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            done_tx: Mutex<Option<std::sync::mpsc::Sender<std::thread::ThreadId>>>,
        }
        extern "system" fn async_only_term_cb(context: *mut c_void) {
            // SAFETY: `AsyncOnlyCtx` lives until `done_rx` receives.
            let context = unsafe { &*context.cast::<AsyncOnlyCtx>() };
            if let Some(rx) = lock(&context.allow_rx).take() {
                let _ = rx.recv();
            }
            if let Some(tx) = lock(&context.done_tx).take() {
                let _ = tx.send(std::thread::current().id());
            }
        }

        let manual_queue_result = manual_queue();
        let (allow_tx, allow_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let context = Box::new(AsyncOnlyCtx {
            caller_tid: std::thread::current().id(),
            allow_rx: Mutex::new(Some(allow_rx)),
            done_tx: Mutex::new(Some(done_tx)),
        });
        let raw_context = (&*context as *const AsyncOnlyCtx).cast_mut().cast();

        // If `async_only_term_cb` were invoked synchronously, it would block on
        // `allow_rx` and never reach `allow_tx.send(())`.
        assert_eq!(
            XTaskQueueTerminate(
                manual_queue_result,
                false,
                raw_context,
                Some(async_only_term_cb)
            ),
            S_OK
        );
        allow_tx.send(()).unwrap();
        let cb_thread_id = done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_ne!(
            cb_thread_id, context.caller_tid,
            "wait=false callback must run asynchronously"
        );
        XTaskQueueCloseHandle(manual_queue_result);

        // Case B: with in-flight work, `wait=false` returns promptly and defers the
        // termination callback until after the in-flight callback completes.
        struct DeferredCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            term_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            events: Mutex<Vec<&'static str>>,
        }
        extern "system" fn in_flight_cb(context: *mut c_void, canceled: bool) {
            // SAFETY: `DeferredCtx` lives until after `term_rx` receives.
            let context = unsafe { &*context.cast::<DeferredCtx>() };
            assert!(!canceled);
            if let Some(tx) = lock(&context.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&context.release_rx).take() {
                let _ = rx.recv();
            }
            lock(&context.events).push("in_flight_done");
        }
        extern "system" fn deferred_term_cb(context: *mut c_void) {
            // SAFETY: `DeferredCtx` lives until after `term_rx` receives.
            let context = unsafe { &*context.cast::<DeferredCtx>() };
            lock(&context.events).push("terminated");
            if let Some(tx) = lock(&context.term_tx).take() {
                let _ = tx.send(());
            }
        }

        let mut q2 = ptr::null();
        assert_eq!(XTaskQueueCreate(1, 1, &mut q2), S_OK);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (term_tx, term_rx) = std::sync::mpsc::channel();
        let ctx2 = Box::new(DeferredCtx {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
            term_tx: Mutex::new(Some(term_tx)),
            events: Mutex::new(Vec::new()),
        });
        let raw_ctx2 = (&*ctx2 as *const DeferredCtx).cast_mut().cast();

        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q2, WORK, 0, raw_ctx2, Some(in_flight_cb)),
            S_OK
        );
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        assert_eq!(
            XTaskQueueTerminate(q2, false, raw_ctx2, Some(deferred_term_cb)),
            S_OK
        );
        assert!(
            term_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "termination callback must wait for in-flight work even with wait=false"
        );

        release_tx.send(()).unwrap();
        term_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(*lock(&ctx2.events), vec!["in_flight_done", "terminated"]);
        XTaskQueueCloseHandle(q2);
    }

    #[test]
    fn terminate_composite_queue_only_cancels_terminating_queues_tasks() {
        struct Record {
            events: Mutex<Vec<(&'static str, bool)>>,
        }
        extern "system" fn base_cb(context: *mut c_void, canceled: bool) {
            // SAFETY: `Record` outlives all callbacks and queues.
            let record = unsafe { &*context.cast::<Record>() };
            lock(&record.events).push(("base", canceled));
        }
        extern "system" fn comp_cb(context: *mut c_void, canceled: bool) {
            // SAFETY: `Record` outlives all callbacks and queues.
            let record = unsafe { &*context.cast::<Record>() };
            lock(&record.events).push(("comp", canceled));
        }

        // Manual shared ports: terminating the composite queue cancels only its own tasks
        // and leaves the base queue's tasks queued and runnable.
        let base = manual_queue();
        let mut work_port = ptr::null();
        let mut comp_port = ptr::null();
        assert_eq!(XTaskQueueGetPort(base, WORK, &mut work_port), S_OK);
        assert_eq!(XTaskQueueGetPort(base, COMPLETION, &mut comp_port), S_OK);
        let mut composite = ptr::null();
        assert_eq!(
            XTaskQueueCreateComposite(work_port, comp_port, &mut composite),
            S_OK
        );

        let record = Box::new(Record {
            events: Mutex::new(Vec::new()),
        });
        let raw_rec = (&*record as *const Record).cast_mut().cast();

        assert_eq!(
            XTaskQueueSubmitDelayedCallback(base, WORK, 0, raw_rec, Some(base_cb)),
            S_OK
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(composite, WORK, 0, raw_rec, Some(comp_cb)),
            S_OK
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(base, WORK, 0, raw_rec, Some(base_cb)),
            S_OK
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(composite, COMPLETION, 0, raw_rec, Some(comp_cb)),
            S_OK
        );

        assert_eq!(
            XTaskQueueTerminate(composite, true, ptr::null_mut(), None),
            S_OK
        );
        assert_eq!(
            *lock(&record.events),
            vec![("comp", true), ("comp", true)],
            "only composite queue tasks should be canceled on terminate"
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(composite, WORK, 0, raw_rec, Some(comp_cb)),
            E_ABORT
        );
        assert!(!XTaskQueueDispatch(composite, WORK, 0));

        // Base queue's two tasks must still be intact and run uncanceled.
        assert!(XTaskQueueDispatch(base, WORK, 0));
        assert!(XTaskQueueDispatch(base, WORK, 0));
        assert!(!XTaskQueueDispatch(base, WORK, 0));
        assert_eq!(
            *lock(&record.events),
            vec![
                ("comp", true),
                ("comp", true),
                ("base", false),
                ("base", false)
            ]
        );

        XTaskQueueCloseHandle(composite);
        XTaskQueueCloseHandle(base);

        // Serialized shared port: while a base task is running, terminating a composite
        // queue cancels only the composite task queued behind it and leaves a subsequent
        // base task intact to execute uncanceled.
        struct SerCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            done_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            events: Mutex<Vec<(&'static str, bool)>>,
        }
        extern "system" fn ser_blocker(context: *mut c_void, canceled: bool) {
            let context = unsafe { &*context.cast::<SerCtx>() };
            if let Some(tx) = lock(&context.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&context.release_rx).take() {
                let _ = rx.recv();
            }
            lock(&context.events).push(("base_first", canceled));
        }
        extern "system" fn ser_comp(context: *mut c_void, canceled: bool) {
            let context = unsafe { &*context.cast::<SerCtx>() };
            lock(&context.events).push(("comp_queued", canceled));
        }
        extern "system" fn ser_base_second(context: *mut c_void, canceled: bool) {
            let context = unsafe { &*context.cast::<SerCtx>() };
            lock(&context.events).push(("base_second", canceled));
            if let Some(tx) = lock(&context.done_tx).take() {
                let _ = tx.send(());
            }
        }

        let mut ser_base = ptr::null();
        assert_eq!(XTaskQueueCreate(2, 2, &mut ser_base), S_OK);
        let mut ser_w = ptr::null();
        let mut ser_c = ptr::null();
        assert_eq!(XTaskQueueGetPort(ser_base, WORK, &mut ser_w), S_OK);
        assert_eq!(XTaskQueueGetPort(ser_base, COMPLETION, &mut ser_c), S_OK);
        let mut ser_comp_q = ptr::null();
        assert_eq!(
            XTaskQueueCreateComposite(ser_w, ser_c, &mut ser_comp_q),
            S_OK
        );

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let ser_context = Box::new(SerCtx {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
            done_tx: Mutex::new(Some(done_tx)),
            events: Mutex::new(Vec::new()),
        });
        let raw_ser = (&*ser_context as *const SerCtx).cast_mut().cast();

        assert_eq!(
            XTaskQueueSubmitDelayedCallback(ser_base, WORK, 0, raw_ser, Some(ser_blocker)),
            S_OK
        );
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        assert_eq!(
            XTaskQueueSubmitDelayedCallback(ser_comp_q, WORK, 0, raw_ser, Some(ser_comp)),
            S_OK
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(ser_base, WORK, 0, raw_ser, Some(ser_base_second)),
            S_OK
        );

        // Terminating `ser_comp_q` must NOT block on `ser_base`'s in-flight task, and must
        // cancel only `ser_comp_q`'s queued task.
        assert_eq!(
            XTaskQueueTerminate(ser_comp_q, true, ptr::null_mut(), None),
            S_OK
        );
        assert_eq!(*lock(&ser_context.events), vec![("comp_queued", true)]);

        // Now release `ser_base`'s first task; its second task must still run uncanceled.
        release_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            *lock(&ser_context.events),
            vec![
                ("comp_queued", true),
                ("base_first", false),
                ("base_second", false)
            ]
        );

        XTaskQueueCloseHandle(ser_comp_q);
        XTaskQueueCloseHandle(ser_base);
    }

    #[test]
    fn closing_last_handle_with_queued_work_does_not_leak_queue() {
        extern "system" fn noop_cb(_ctx: *mut c_void, _canceled: bool) {}

        // 1. Manual queue closed without terminating or draining queued tasks:
        //    Queue, its Port, and QueueAccounting must all be freed immediately.
        let queue = Queue::new([Port::new(Mode::Manual), Port::new(Mode::Manual)]);
        let weak_q = Arc::downgrade(&queue);
        let weak_port = Arc::downgrade(&queue.ports[WORK as usize]);
        let weak_acc = Arc::downgrade(&queue.accounting);
        let raw_handle = Arc::into_raw(queue);

        assert_eq!(
            XTaskQueueSubmitDelayedCallback(raw_handle, WORK, 0, ptr::null_mut(), Some(noop_cb)),
            S_OK
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(raw_handle, WORK, 0, ptr::null_mut(), Some(noop_cb)),
            S_OK
        );
        XTaskQueueCloseHandle(raw_handle);

        assert!(
            weak_q.upgrade().is_none(),
            "closing the last handle with queued manual tasks must not leak Queue"
        );
        assert!(
            weak_port.upgrade().is_none(),
            "closing the last handle with queued manual tasks must not leak Port"
        );
        assert!(
            weak_acc.upgrade().is_none(),
            "closing the last handle with queued manual tasks must not leak QueueAccounting"
        );

        // 2. Serialized queue closed without terminating while a task is in flight
        //    and another is queued behind it: Queue drops immediately (no cycle),
        //    and QueueAccounting drops once the queued work completes.
        struct SerCloseCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            second_done_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        }
        extern "system" fn ser_block(context: *mut c_void, _canceled: bool) {
            let context = unsafe { &*context.cast::<SerCloseCtx>() };
            if let Some(tx) = lock(&context.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&context.release_rx).take() {
                let _ = rx.recv();
            }
        }
        extern "system" fn ser_second(context: *mut c_void, _canceled: bool) {
            let context = unsafe { &*context.cast::<SerCloseCtx>() };
            if let Some(tx) = lock(&context.second_done_tx).take() {
                let _ = tx.send(());
            }
        }

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (second_done_tx, second_done_rx) = std::sync::mpsc::channel();
        let ser_context = Box::new(SerCloseCtx {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
            second_done_tx: Mutex::new(Some(second_done_tx)),
        });
        let raw_ser = (&*ser_context as *const SerCloseCtx).cast_mut().cast();

        let ser_q = Queue::new([Port::new(Mode::Serialized), Port::new(Mode::Manual)]);
        let weak_ser_q = Arc::downgrade(&ser_q);
        let weak_ser_acc = Arc::downgrade(&ser_q.accounting);
        let ser_handle = Arc::into_raw(ser_q);

        assert_eq!(
            XTaskQueueSubmitDelayedCallback(ser_handle, WORK, 0, raw_ser, Some(ser_block)),
            S_OK
        );
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(ser_handle, WORK, 0, raw_ser, Some(ser_second)),
            S_OK
        );

        // Close the final handle while task 1 is in flight and task 2 is queued.
        XTaskQueueCloseHandle(ser_handle);
        assert!(
            weak_ser_q.upgrade().is_none(),
            "closing the last handle with queued serialized tasks must free Queue immediately"
        );

        release_tx.send(()).unwrap();
        second_done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while weak_ser_acc.upgrade().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            weak_ser_acc.upgrade().is_none(),
            "QueueAccounting must drop once the serialized worker finishes queued tasks"
        );
    }

    #[test]
    fn terminate_wait_false_then_close_still_runs_callback_and_frees_state() {
        struct CloseAfterTermCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            term_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        }
        extern "system" fn in_flight(context: *mut c_void, _canceled: bool) {
            let context = unsafe { &*context.cast::<CloseAfterTermCtx>() };
            if let Some(tx) = lock(&context.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&context.release_rx).take() {
                let _ = rx.recv();
            }
        }
        extern "system" fn term_cb(context: *mut c_void) {
            let context = unsafe { &*context.cast::<CloseAfterTermCtx>() };
            if let Some(tx) = lock(&context.term_tx).take() {
                let _ = tx.send(());
            }
        }

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (term_tx, term_rx) = std::sync::mpsc::channel();
        let context = Box::new(CloseAfterTermCtx {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
            term_tx: Mutex::new(Some(term_tx)),
        });
        let raw_context = (&*context as *const CloseAfterTermCtx).cast_mut().cast();

        let queue = Queue::new([Port::new(Mode::ThreadPool), Port::new(Mode::ThreadPool)]);
        let weak_q = Arc::downgrade(&queue);
        let weak_acc = Arc::downgrade(&queue.accounting);
        let raw_handle = Arc::into_raw(queue);

        assert_eq!(
            XTaskQueueSubmitDelayedCallback(raw_handle, WORK, 0, raw_context, Some(in_flight)),
            S_OK
        );
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        assert_eq!(
            XTaskQueueTerminate(raw_handle, false, raw_context, Some(term_cb)),
            S_OK
        );
        XTaskQueueCloseHandle(raw_handle);
        assert!(
            weak_q.upgrade().is_none(),
            "Queue must drop immediately when closed after wait=false terminate"
        );

        release_tx.send(()).unwrap();
        term_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while weak_acc.upgrade().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            weak_acc.upgrade().is_none(),
            "QueueAccounting must drop once the async termination callback finishes"
        );
    }

    #[test]
    fn get_status_wait_never_returns_e_pending_during_cleanup_window_and_allows_reuse() {
        struct CleanupGate {
            in_cleanup_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            saw_status_in_cleanup: AtomicUsize,
        }
        extern "system" fn gated_provider(
            operation: u32,
            provider_data: *const ProviderData,
        ) -> HRESULT {
            // SAFETY: valid provider data; context points to `CleanupGate` kept alive for the test.
            let payload = unsafe { &*provider_data };
            if operation == OP_CLEANUP {
                let gate = unsafe { &*payload.context.cast::<CleanupGate>() };
                // Re-entrantly querying status and attempting completion inside OP_CLEANUP
                // must neither deadlock nor observe a prematurely published terminal status.
                let current_state = XAsyncGetStatus(payload.block, false);
                gate.saw_status_in_cleanup
                    .store(current_state as u32 as usize, Ordering::Release);
                XAsyncComplete(payload.block, E_INVALIDARG, 0);
                if let Some(tx) = lock(&gate.in_cleanup_tx).take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = lock(&gate.release_rx).take() {
                    let _ = rx.recv();
                }
            }
            S_OK
        }
        extern "system" fn noop_provider(_op: u32, _data: *const ProviderData) -> HRESULT {
            S_OK
        }

        let manual_queue_result = manual_queue();
        // Exercise both zero-size success (`S_OK`, 0) and failure (`E_ABORT`, 0) paths.
        for terminal in [S_OK, E_ABORT] {
            let mut block = Box::new(AsyncBlock {
                queue: manual_queue_result,
                context: ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            });
            let (in_cleanup_tx, in_cleanup_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let gate = Box::new(CleanupGate {
                in_cleanup_tx: Mutex::new(Some(in_cleanup_tx)),
                release_rx: Mutex::new(Some(release_rx)),
                saw_status_in_cleanup: AtomicUsize::new(0),
            });
            let raw_gate = (&*gate as *const CleanupGate).cast_mut().cast();

            assert_eq!(
                XAsyncBegin(
                    &mut *block,
                    raw_gate,
                    ptr::null(),
                    ptr::null(),
                    Some(gated_provider)
                ),
                S_OK
            );

            let block_address = (&mut *block as *mut AsyncBlock) as usize;
            let completer = std::thread::spawn(move || {
                XAsyncComplete(block_address as *mut AsyncBlock, terminal, 0);
            });
            in_cleanup_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(
                gate.saw_status_in_cleanup.load(Ordering::Acquire) as u32 as i32,
                E_PENDING,
                "status must stay E_PENDING while OP_CLEANUP runs"
            );
            assert_eq!(XAsyncGetStatus(&mut *block, false), E_PENDING);

            let (waiter_tx, waiter_rx) = std::sync::mpsc::channel();
            let waiter = std::thread::spawn(move || {
                let status_code = XAsyncGetStatus(block_address as *mut AsyncBlock, true);
                let _ = waiter_tx.send(status_code);
            });
            assert!(
                waiter_rx.recv_timeout(Duration::from_millis(50)).is_err(),
                "XAsyncGetStatus(wait=true) must block during OP_CLEANUP instead of returning E_PENDING"
            );

            release_tx.send(()).unwrap();
            let actual = waiter_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(
                actual, terminal,
                "wait=true must observe exact terminal status"
            );
            waiter.join().unwrap();
            completer.join().unwrap();

            // Immediately reusing the same AsyncBlock address after wait=true returns must succeed.
            assert_eq!(
                XAsyncBegin(
                    &mut *block,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null(),
                    Some(noop_provider)
                ),
                S_OK
            );
            XAsyncComplete(&mut *block, S_OK, 0);
            assert_eq!(XAsyncGetStatus(&mut *block, true), S_OK);
        }
        XTaskQueueCloseHandle(manual_queue_result);
    }

    #[test]
    fn get_status_wait_concurrent_stress_never_returns_e_pending() {
        extern "system" fn noop_provider(_op: u32, _data: *const ProviderData) -> HRESULT {
            S_OK
        }

        let manual_queue_result = manual_queue();
        for round in 0..128usize {
            let terminal = if round % 2 == 0 { S_OK } else { E_ABORT };
            let mut block = Box::new(AsyncBlock {
                queue: manual_queue_result,
                context: ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            });
            assert_eq!(
                XAsyncBegin(
                    &mut *block,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null(),
                    Some(noop_provider)
                ),
                S_OK
            );

            let block_address = (&mut *block as *mut AsyncBlock) as usize;
            let barrier = Arc::new(Barrier::new(2));
            let b1 = Arc::clone(&barrier);
            let completer = std::thread::spawn(move || {
                b1.wait();
                XAsyncComplete(block_address as *mut AsyncBlock, terminal, 0);
            });
            barrier.wait();
            let status_code = XAsyncGetStatus(&mut *block, true);
            completer.join().unwrap();
            assert_eq!(
                status_code, terminal,
                "round {round}: wait=true must never return E_PENDING"
            );
        }
        XTaskQueueCloseHandle(manual_queue_result);
    }
}
