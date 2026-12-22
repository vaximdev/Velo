//! The title's life cycle. A console title is never told it is closing:
//! quitting it or launching a new game first suspends it (its suspend
//! routines run, and it has a second to save) and then ends the process.
//! Closing the title's window does the same here; a new launch then starts
//! `velo` again, which waits for this process to be gone.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use super::gameinput;
use super::gameinput::mouse;
use super::gameinput::script;
use super::placement;
use super::theme;
use super::xgamesave;
use crate::settings::boot;
use crate::settings::inbox;
use crate::settings::velo_config;
use std::collections::HashMap;
use std::env;
use std::ffi;
use std::ffi::OsString;
use std::ffi::c_int;
use std::ffi::c_void;
use std::mem;
use std::path::Path;
use std::process::Command;
use std::ptr;
use std::sync::Arc;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};
use std::thread;
use std::thread::Builder;
use std::thread::ThreadId;
use std::time::Duration;
use velo_core::logging;
use velo_core::logging::FLUSH_LIMIT;
use velo_gpu::dlssfg;
use velo_gpu::hdrauto;
use velo_gpu::nvtex_store;
use velo_gpu::pipeline;

use windows_sys::Win32::Foundation::{
    GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SetLastError, WPARAM,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, HMENU};
use windows_sys::core::{PCSTR, PCWSTR};

use crate::{HleModule, hle_export};

type Routine = extern "system" fn(quiesced: u8, context: *mut c_void);

// Constrained-before-quiesced lifecycle delivery. A desktop host
// does not deliver the constrained notification on a title window close.
type Registration = (usize, Routine, usize);
struct Subscribers {
    entries: Vec<Registration>,
    running: Vec<(usize, ThreadId)>,
}
struct Notifications {
    subscribers: Mutex<Subscribers>,
    done: Condvar,
}
impl Notifications {
    const fn new() -> Self {
        Self {
            subscribers: Mutex::new(Subscribers {
                entries: Vec::new(),
                running: Vec::new(),
            }),
            done: Condvar::new(),
        }
    }

    fn register(&self, routine: Option<Routine>, context: *mut c_void, output: *mut usize) -> u32 {
        let Some(routine) = routine else {
            return ERROR_INVALID_PARAMETER;
        };
        if output.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let add = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut current_state = self
            .subscribers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // SAFETY: the title provides room for its token; publish it before the callback can run.
        unsafe { output.write(add) };
        current_state.entries.push((add, routine, context as usize));
        0
    }

    fn unregister(&self, identifier: usize) {
        let me = thread::current().id();
        let mut current_state = self
            .subscribers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        current_state
            .entries
            .retain(|record| record.0 != identifier);
        while current_state
            .running
            .iter()
            .any(|this_running| this_running.0 == identifier && this_running.1 != me)
        {
            current_state = self
                .done
                .wait(current_state)
                .unwrap_or_else(|error| error.into_inner());
        }
    }

    fn notify(&self) {
        let ids: Vec<_> = self
            .subscribers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entries
            .iter()
            .map(|record| record.0)
            .collect();
        let me = thread::current().id();
        for identifier in ids {
            let mut current_state = self
                .subscribers
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let Some((_, routine, context)) = current_state
                .entries
                .iter()
                .find(|record| record.0 == identifier)
                .copied()
            else {
                continue;
            };
            current_state.running.push((identifier, me));
            drop(current_state);
            routine(1, context as *mut c_void);
            let mut current_state = self
                .subscribers
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(i) = current_state
                .running
                .iter()
                .rposition(|this_running| *this_running == (identifier, me))
            {
                current_state.running.swap_remove(i);
            }
            drop(current_state);
            self.done.notify_all();
        }
    }
}

static CONSTRAINED: Notifications = Notifications::new();
static ROUTINES: Notifications = Notifications::new();

fn constrain_then_suspend(constrained: &Notifications, suspend: &Notifications) {
    constrained.notify();
    suspend.notify();
}

#[cfg(test)]
mod suspend_tests {
    use super::*;

    #[test]
    fn constrain_precedes_quiesce_and_can_cancel_a_later_callback() {
        struct State {
            suspend: Notifications,
            cancel: usize,
            calls: Mutex<Vec<u8>>,
        }
        extern "system" fn prepare(flag: u8, context: *mut c_void) {
            // SAFETY: these callbacks run on this test's thread while the state lives.
            let s = unsafe { &*context.cast::<State>() };
            s.calls.lock().unwrap().push(flag);
            s.suspend.unregister(s.cancel);
        }
        extern "system" fn save(flag: u8, context: *mut c_void) {
            // SAFETY: same caller-owned test context as `prepare`.
            unsafe { &*context.cast::<State>() }
                .calls
                .lock()
                .unwrap()
                .push(1 + flag);
        }
        let mut current_state = State {
            suspend: Notifications::new(),
            cancel: 0,
            calls: Default::default(),
        };
        let context = std::ptr::from_mut(&mut current_state).cast();
        let constrained = Notifications::new();
        let mut identifier = 0;
        assert_eq!(
            constrained.register(Some(prepare), context, &mut identifier),
            0
        );
        assert_eq!(
            current_state
                .suspend
                .register(Some(save), context, &mut current_state.cancel),
            0
        );
        assert_eq!(
            current_state
                .suspend
                .register(Some(save), context, &mut identifier),
            0
        );
        constrain_then_suspend(&constrained, &current_state.suspend);
        assert_eq!(*current_state.calls.lock().unwrap(), [1, 2]);
    }
}

/// How long the console lets suspend routines run before it ends the title.
const SUSPEND_DEADLINE: Duration = Duration::from_secs(1);

const ERROR_INVALID_PARAMETER: u32 = 87;

pub extern "system" fn RegisterAppStateChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    ROUTINES.register(routine, context, registration)
}

pub extern "system" fn UnregisterAppStateChangeNotification(registration: usize) {
    ROUTINES.unregister(registration);
}

pub extern "system" fn RegisterAppConstrainedChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    CONSTRAINED.register(routine, context, registration)
}

pub extern "system" fn UnregisterAppConstrainedChangeNotification(registration: usize) {
    CONSTRAINED.unregister(registration);
}

/// The window procedure each subclassed title window had before ours, keyed by
/// `hwnd as usize`. Kept in process-local storage rather than a Win32 window
/// property (`SetPropW`), because `SetPropW` allocates a global atom and fails
/// with `ERROR_NOT_ENOUGH_MEMORY` when the session's global atom table is
/// exhausted (#2155).
static TITLE_PROCS: LazyLock<Mutex<HashMap<usize, isize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub extern "system" fn CreateWindowExW(
    ex_style: u32,
    class: PCWSTR,
    name: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    parameter: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let window = unsafe {
        wm::CreateWindowExW(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, parameter,
        )
    };
    hook(window);
    window
}

/// See [`CreateWindowExW`].
pub extern "system" fn CreateWindowExA(
    ex_style: u32,
    class: PCSTR,
    name: PCSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    parameter: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let window = unsafe {
        wm::CreateWindowExA(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, parameter,
        )
    };
    hook(window);
    window
}

/// A console title sizes its window to its render target (
/// the title: 3840x2160 on a Series X), which can exceed the host's screen.
/// A top-level window larger than the work area is shrunk to fit, keeping
/// its proportions, and centred; what it shows is scaled to it (the swap
/// chain stretches).
fn fit(parent: HWND, x: i32, y: i32, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let mut area = RECT::default();
    // SAFETY: `area` receives the primary monitor's work area.
    let known =
        unsafe { wm::SystemParametersInfoW(wm::SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) };
    let fitted = fit_into(&area, width, height);
    if !parent.is_null() || known == 0 || fitted == (width, height) {
        return (x, y, width, height);
    }
    tracing::debug!(width, height, to = ?fitted, "title window: fitted to the screen");
    let (w, h) = fitted;
    let left = area.left + (area.right - area.left - w) / 2;
    let top = area.top + (area.bottom - area.top - h) / 2;
    (left, top, w, h)
}

/// `width` x `height` scaled down to fit `area`, or unchanged if it fits
/// (or is `CW_USEDEFAULT`).
fn fit_into(area: &RECT, width: i32, height: i32) -> (i32, i32) {
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if width <= 0 || height <= 0 || aw <= 0 || ah <= 0 || (width <= aw && height <= ah) {
        return (width, height);
    }
    let factor = f64::min(
        f64::from(aw) / f64::from(width),
        f64::from(ah) / f64::from(height),
    );
    (
        (f64::from(width) * factor) as i32,
        (f64::from(height) * factor) as i32,
    )
}

/// Puts our procedure in front of the title's.
fn hook(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    let ours = window_proc as *const () as isize;
    // SAFETY: a window this thread just created. The title's procedure is
    // recorded before installing `window_proc`, so every forwarded message
    // reaches it without relying on Win32 window properties (`SetPropW`).
    unsafe {
        let previous = wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC);
        if previous == 0 || previous == ours {
            return;
        }
        TITLE_PROCS
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner())
            .insert(hwnd as usize, previous);
        SetLastError(0);
        let replaced = wm::SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, ours);
        if replaced == 0 && GetLastError() != 0 {
            TITLE_PROCS
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner())
                .remove(&(hwnd as usize));
            tracing::warn!(
                hwnd = hwnd as usize,
                error = %std::io::Error::last_os_error(),
                "title window: failed to install window procedure; leaving original intact"
            );
            return;
        }
        if replaced != 0 && replaced != previous && replaced != ours {
            TITLE_PROCS
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner())
                .insert(hwnd as usize, replaced);
        }
    }
    theme::apply(hwnd);
    detach_ime(hwnd);
    start_pgo_stop_watcher();
}

fn start_pgo_stop_watcher() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let Ok(path) = env::var("VELO_PGO_STOP_FILE") else {
            return;
        };
        let path = path.trim().to_owned();
        if path.is_empty() {
            return;
        }
        let _ = Builder::new()
            .name("pgo-stop-watch".into())
            .spawn(move || {
                let this_path = Path::new(&path);
                loop {
                    thread::sleep(Duration::from_millis(500));
                    if this_path.exists() {
                        tracing::info!(path = %path, "PGO: stop file detected, triggering clean end_title()");
                        end_title("pgo stop file", Box::new(|| {}));
                        break;
                    }
                }
            });
    });
}

/// Detaches the Windows IME from `hwnd` so CJK input methods (MS Pinyin,
/// Sogou, etc.) never pop up candidate boxes or intercept WASD/Shift keys
/// during gameplay. Opt out with `VELO_IME_DETACH=0`.
fn detach_ime(window: HWND) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    let enabled = *ENABLED
        .get_or_init(|| env::var("VELO_IME_DETACH").ok().as_deref().map(str::trim) != Some("0"));
    if !enabled || window.is_null() {
        return;
    }
    #[link(name = "imm32")]
    unsafe extern "system" {
        fn ImmAssociateContextEx(hwnd: HWND, himc: *mut c_void, flags: u32) -> i32;
    }
    // SAFETY: `hwnd` is a valid window handle on this thread; passing a null
    // HIMC with flags=0 detaches the IME only from this window.
    unsafe {
        let _ = ImmAssociateContextEx(window, ptr::null_mut(), 0);
    }
}

extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // A user close (close button, Alt+F4, window or taskbar menu); a
    // console title never sees one, nor a WM_CLOSE from it.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_CLOSE as usize {
        end_title("window closed", Box::new(|| {}));
        return 0;
    }
    // Alt or F10 puts a window into menu mode: the system runs a modal menu
    // loop on the thread that owns the window, which is the title's. The
    // title then stops (no frames, no input) until a key ends the loop, and
    // nothing shows it, since the window has no menu bar;
    // the title aborts itself about half a minute later. A console has no window
    // menu. The mouse still opens it from the title bar.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_KEYMENU as usize {
        return 0;
    }
    // Alt+Enter is the layer's (a console title has no such key): the
    // window the picture is shown in becomes a borderless one over its
    // monitor, or goes back.
    if matches!(message, wm::WM_DISPLAYCHANGE | wm::WM_MOVE) {
        dlssfg::display_changed();
    }
    if message == wm::WM_SETTINGCHANGE {
        theme::apply_for_setting(window, lparam);
    }
    if message == wm::WM_SETFOCUS {
        detach_ime(window);
    }
    if !script::physical_input_locked() && velo_gpu::alt_enter(window, message, wparam, lparam) {
        return 0;
    }
    if mouse::handle_window_message(window, message, wparam, lparam) {
        return isize::from(message == wm::WM_SETCURSOR);
    }
    let title = {
        let mut procs = TITLE_PROCS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if message == wm::WM_NCDESTROY {
            procs.remove(&(window as usize))
        } else {
            procs.get(&(window as usize)).copied()
        }
    };
    // SAFETY: `title` is the procedure or Win32 ANSI/Unicode call-proc token
    // saved by `hook`. Fall back to `DefWindowProcW` if absent rather than
    // calling `CallWindowProcW(NULL, ...)`.
    unsafe {
        match title.filter(|&this_title| this_title != 0) {
            Some(proc) => {
                let proc = mem::transmute::<isize, wm::WNDPROC>(proc);
                wm::CallWindowProcW(proc, window, message, wparam, lparam)
            }
            None => wm::DefWindowProcW(window, message, wparam, lparam),
        }
    }
}

/// Suspends the title as the console does when it ends it, runs `then`
/// (once), then ends the process. Returns at once; later calls do nothing.
pub(crate) fn end_title(why: &'static str, then: Box<dyn FnOnce() + Send>) {
    static ENDING: AtomicBool = AtomicBool::new(false);
    if ENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::info!("title: constraining then suspending ({why})");
    // Whoever comes first (the routines or the deadline) runs `then`; the
    // other waits for it, so the process never ends halfway through.
    let then = Arc::new(Mutex::new(Some(then)));
    let finish = move |how: &str| {
        let mut then = then.lock().unwrap_or_else(|error| error.into_inner());
        tracing::info!("title: ending ({how})");
        if let Some(then) = then.take() {
            then();
        }
        end();
    };
    let late = finish.clone();
    // Not on the calling thread: titles hand the suspend to their window
    // thread and wait for it inside the routine.
    thread::spawn(move || {
        velo_tracy::thread_name("velo: title suspend routines");
        placement::title_thread();
        constrain_then_suspend(&CONSTRAINED, &ROUTINES);
        finish("suspended");
    });
    thread::spawn(move || {
        thread::sleep(SUSPEND_DEADLINE);
        late("did not finish suspending in time");
    });
}

/// Set in the environment of a relaunched `velo`: an inherited handle
/// of the process it replaces.
const RELAUNCHED_FROM: &str = "VELO_RELAUNCHED_FROM";

/// Starts `velo` again with `args` (after the title has suspended); the
/// new process waits until this one has ended.
pub(crate) fn relaunch(args: Vec<OsString>) {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    let mut raw_handle: HANDLE = ptr::null_mut();
    // SAFETY: an inheritable duplicate of our own process handle.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentProcess(),
            GetCurrentProcess(),
            &mut raw_handle,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    let spawned = env::current_exe().and_then(|executable| {
        let mut command = Command::new(executable);
        command.args(&args);
        if duplicated {
            command.env(RELAUNCHED_FROM, (raw_handle as usize).to_string());
        }
        command.spawn()
    });
    match spawned {
        Ok(child) => tracing::info!(pid = child.id(), ?args, "relaunch: started"),
        Err(e) => tracing::warn!(%e, "relaunch: failed, the title just ends"),
    }
}

/// In a relaunched `velo`: waits (30 s at most) for the process it
/// replaces to be gone, so the two never share the title's files.
pub fn wait_for_previous() {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let Some(raw_handle) = env::var(RELAUNCHED_FROM)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
    else {
        return;
    };
    // SAFETY: removing our own variable before any other thread reads it.
    unsafe { env::remove_var(RELAUNCHED_FROM) };
    let raw_handle = raw_handle as HANDLE;
    // SAFETY: the inherited process handle the previous process gave us.
    unsafe {
        WaitForSingleObject(raw_handle, 30_000);
        CloseHandle(raw_handle);
    }
}

static BEFORE_EXIT: OnceLock<extern "C" fn()> = OnceLock::new();

/// Register optional title-exit reporting before guest code runs.
pub fn before_exit(callback: extern "C" fn()) {
    let _ = BEFORE_EXIT.set(callback);
}

static EXIT_SUMMARIES: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

/// Registers a summary logged when the title exits, before the logs are flushed.
pub fn log_at_exit(summary: fn()) {
    let mut summaries = EXIT_SUMMARIES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !summaries
        .iter()
        .any(|known| ptr::fn_addr_eq(*known, summary))
    {
        summaries.push(summary);
    }
}

pub(crate) fn report_exit() {
    let summaries = EXIT_SUMMARIES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    for summary in summaries {
        summary();
    }
    if let Some(callback) = BEFORE_EXIT.get() {
        callback();
    }
    boot::release_lock();
}

fn end() {
    // Release any stiff DualSense triggers and stop pad rumble before terminating.
    gameinput::shutdown();
    // Stop live settings inbox poller and flush any coalesced settings writes before terminating.
    inbox::stop();
    if let Err(error) = velo_config::flush_velo_writes_sync() {
        tracing::warn!(%error, "lifecycle: final velo.toml flush failed");
    }
    boot::release_lock();
    // Drain async frame-meter reports before saving caches or flushing logs.
    velo_gpu::finish_meter_reports();
    // Restore Windows HDR state if hdrauto enabled it for this run.
    hdrauto::restore();
    // Compiled host pipelines kept for the next run.
    pipeline::save_pipeline_cache();
    xgamesave::drain_on_exit();
    write_profile();
    nvtex_store::shutdown();
    report_exit();
    logging::flush(FLUSH_LIMIT);
    // SAFETY: ends this process, as the console ends a suspended title.
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}

std::arch::global_asm!(
    ".pushsection .drectve,\"yni\"",
    ".ascii \" /ALTERNATENAME:__llvm_profile_write_file=velo_pgo_write_noop \"",
    ".ascii \" /ALTERNATENAME:__llvm_profile_reset_counters=velo_pgo_reset_noop \"",
    ".popsection",
);

const NOT_INSTRUMENTED: ffi::c_int = c_int::MIN;

#[unsafe(no_mangle)]
extern "C" fn velo_pgo_write_noop() -> ffi::c_int {
    NOT_INSTRUMENTED
}

static PGO_RESET_NOOP_HIT: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
extern "C" fn velo_pgo_reset_noop() {
    PGO_RESET_NOOP_HIT.store(true, Ordering::Relaxed);
}

/// Resets LLVM PGO instrumentation counters to zero if this binary was built
/// with `-Cprofile-generate`. Returns `true` when real compiler-rt counters
/// were reset and `false` on an uninstrumented build (COFF `/ALTERNATENAME` noop).
pub fn reset_pgo_counters() -> bool {
    unsafe extern "C" {
        fn __llvm_profile_reset_counters();
    }
    // SAFETY: Linked either to compiler-rt `__llvm_profile_reset_counters`
    // under `-Cprofile-generate` or to `velo_pgo_reset_noop` via `.drectve`.
    unsafe { __llvm_profile_reset_counters() };
    !PGO_RESET_NOOP_HIT.load(Ordering::Relaxed)
}

fn write_counters() -> Option<ffi::c_int> {
    unsafe extern "C" {
        fn __llvm_profile_write_file() -> ffi::c_int;
    }
    Some(unsafe { __llvm_profile_write_file() }).filter(|&rc| rc != NOT_INSTRUMENTED)
}

fn write_profile() {
    static PGO_FLUSHED: AtomicBool = AtomicBool::new(false);
    if PGO_FLUSHED.swap(true, Ordering::SeqCst) {
        return;
    }
    match write_counters() {
        Some(rc) => tracing::info!(
            rc,
            "pgo-flush: __llvm_profile_write_file() completed before TerminateProcess"
        ),
        None => tracing::debug!("pgo-flush: noop, this build is not instrumented"),
    }
}

pub(crate) fn module() -> HleModule {
    velo_gpu::on_pgo_reset(reset_pgo_counters);
    HleModule {
        name: "lifecycle",
        dlls: &[
            "api-ms-win-core-psm-appnotify-*",
            "ext-ms-win-rtcore-ntuser-window-*",
        ],
        exports: vec![
            hle_export!(RegisterAppStateChangeNotification),
            hle_export!(UnregisterAppStateChangeNotification),
            hle_export!(RegisterAppConstrainedChangeNotification),
            hle_export!(UnregisterAppConstrainedChangeNotification),
            hle_export!(CreateWindowExW),
            hle_export!(CreateWindowExA),
        ],
    }
}

#[cfg(test)]
mod pgo_noop_tests {
    use super::*;

    #[test]
    fn a_build_without_counters_links_and_has_none_to_write_or_reset() {
        assert_eq!(write_counters(), None);
        assert!(!reset_pgo_counters());
    }
}

#[cfg(test)]
mod wndproc_tests {
    use super::*;
    use std::ffi::CString;
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, EndPaint, GetUpdateRect, InvalidateRect, PAINTSTRUCT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleA;
    use windows_sys::core::w;

    const CUSTOM_MSG: u32 = wm::WM_APP + 0x42;
    static PAINT_COUNT: AtomicUsize = AtomicUsize::new(0);
    static CUSTOM_COUNT: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn ansi_title_proc(
        window: HWND,
        notice: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if notice == wm::WM_PAINT {
            PAINT_COUNT.fetch_add(1, Ordering::SeqCst);
            let mut paintstruct = PAINTSTRUCT::default();
            // SAFETY: valid HWND inside WM_PAINT.
            unsafe {
                BeginPaint(window, &mut paintstruct);
                EndPaint(window, &paintstruct);
            }
            return 0;
        }
        if notice == CUSTOM_MSG {
            CUSTOM_COUNT.fetch_add(1, Ordering::SeqCst);
            return 0x1234;
        }
        // SAFETY: forwarding unhandled messages to the ANSI default procedure.
        unsafe { wm::DefWindowProcA(window, notice, wparam, lparam) }
    }

    #[test]
    fn subclassed_ansi_window_forwards_paint_and_cleans_up_without_window_props() {
        PAINT_COUNT.store(0, Ordering::SeqCst);
        CUSTOM_COUNT.store(0, Ordering::SeqCst);

        let class_name =
            CString::new(format!("velo_lifecycle_test_{}", std::process::id())).unwrap();
        // SAFETY: registering a temporary ANSI window class for this test process.
        let instance = unsafe { GetModuleHandleA(std::ptr::null()) };
        let wndclassa = wm::WNDCLASSA {
            lpfnWndProc: Some(ansi_title_proc),
            hInstance: instance,
            lpszClassName: class_name.as_ptr().cast(),
            ..Default::default()
        };
        let atom = unsafe { wm::RegisterClassA(&wndclassa) };
        assert_ne!(
            atom,
            0,
            "RegisterClassA failed: {}",
            std::io::Error::last_os_error()
        );

        // CreateWindowExA hooks the window via `hook(hwnd)` and produces a
        // Win32 ANSI->Unicode call-proc handle from `GetWindowLongPtrW`.
        let window = CreateWindowExA(
            0,
            class_name.as_ptr().cast(),
            c"velo-test".as_ptr().cast(),
            wm::WS_OVERLAPPEDWINDOW,
            0,
            0,
            64,
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        assert!(
            !window.is_null(),
            "CreateWindowExA failed: {}",
            std::io::Error::last_os_error()
        );

        // Must not depend on `SetPropW(hwnd, L"velo.wndproc", ...)`.
        // SAFETY: querying property on a live HWND we own.
        assert!(unsafe { wm::GetPropW(window, w!("velo.wndproc")) }.is_null());

        // Invalidate and dispatch WM_PAINT: must reach `ansi_title_proc` and
        // clear the pending update region.
        // SAFETY: valid HWND we own.
        unsafe {
            InvalidateRect(window, std::ptr::null(), 0);
            wm::SendMessageW(window, wm::WM_PAINT, 0, 0);
        }
        assert_eq!(PAINT_COUNT.load(Ordering::SeqCst), 1);
        let mut area = RECT::default();
        // SAFETY: valid HWND we own.
        assert_eq!(
            unsafe { GetUpdateRect(window, &mut area, 0) },
            0,
            "update region must be validated"
        );

        // Custom message reaches the original ANSI procedure.
        // SAFETY: valid HWND we own.
        assert_eq!(
            unsafe { wm::SendMessageW(window, CUSTOM_MSG, 0, 0) },
            0x1234
        );
        assert_eq!(CUSTOM_COUNT.load(Ordering::SeqCst), 1);

        // Hooking the same window a second time must be a no-op (no recursion).
        hook(window);
        // SAFETY: valid HWND we own.
        assert_eq!(
            unsafe { wm::SendMessageW(window, CUSTOM_MSG, 0, 0) },
            0x1234
        );
        assert_eq!(CUSTOM_COUNT.load(Ordering::SeqCst), 2);

        // Destroying the window removes its entry on WM_NCDESTROY.
        // SAFETY: valid HWND we own.
        assert_ne!(unsafe { wm::DestroyWindow(window) }, 0);
        assert!(
            !TITLE_PROCS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .contains_key(&(window as usize)),
            "WM_NCDESTROY must remove the TITLE_PROCS entry"
        );

        // SAFETY: unregistering our test class after its window is destroyed.
        unsafe { wm::UnregisterClassA(class_name.as_ptr().cast(), instance) };
    }
}

#[cfg(test)]
mod exit_summary_tests {
    use super::*;

    static REPORTS: Mutex<()> = Mutex::new(());
    static SUMMARIES: AtomicUsize = AtomicUsize::new(0);
    static LOGGED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

    fn summary() {
        SUMMARIES.fetch_add(1, Ordering::SeqCst);
    }

    fn logged() -> Vec<&'static str> {
        LOGGED
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn log(name: &'static str) {
        LOGGED
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(name);
    }

    fn first() {
        log("first");
    }

    fn second() {
        log("second");
    }

    fn third() {
        log("third");
    }

    #[test]
    fn every_registered_summary_is_logged_once_per_exit_report_in_the_order_registered() {
        let _reports = REPORTS.lock().unwrap_or_else(|error| error.into_inner());
        log_at_exit(first);
        log_at_exit(second);
        log_at_exit(first);
        log_at_exit(third);
        report_exit();
        assert_eq!(logged(), ["first", "second", "third"]);
        report_exit();
        assert_eq!(
            logged(),
            ["first", "second", "third", "first", "second", "third"]
        );
    }

    #[test]
    fn the_registered_summary_is_logged_on_every_exit_report() {
        let _reports = REPORTS.lock().unwrap_or_else(|error| error.into_inner());
        log_at_exit(summary);
        let earlier = SUMMARIES.load(Ordering::SeqCst);
        report_exit();
        assert_eq!(SUMMARIES.load(Ordering::SeqCst), earlier + 1);
    }
}
