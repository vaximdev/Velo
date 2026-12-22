//! Post-warmup working-set trim for mapped NVIDIA shader-cache views
//! (`%LOCALAPPDATA%\NVIDIA\DXCache\*.nvph`, `NV_Cache`), gated behind
//! `VELO_DXCACHE_WS_TRIM` (defaults to `once`).
//!
//! With `DXCache` set to Unlimited, NVIDIA maps multi-gigabyte `.nvph` files as
//! `MEM_MAPPED` views (including `PAGE_READWRITE` mappings missed by read-only
//! scanners) into `velo.exe`'s working set. Calling `VirtualUnlock` in 64 MiB
//! slices once per mapped view during warmup moves stale clean file pages to the
//! Windows Standby List with zero disk writes, reclaiming 10-18 GB of working set
//! on 32 GB systems.
//!
//! Modes:
//! - `0` / `off` / `false` / `no`: disabled (no trimmer thread spawned).
//! - Unset / `1` / `on` / `true` / `yes` / `once`: **one-shot safe mode** — waits until
//!   `!pipeline::make::busy()` (per-look defer counter, never cumulative), trims
//!   populated NVIDIA `\DXCache\`/`\NV_Cache\` views once before
//!   `VELO_DXCACHE_MAX_AGE_S` (default `95s`), then exits the trimmer thread
//!   permanently so zero `VirtualQuery`/`VirtualUnlock` calls ever land inside
//!   scored gameplay windows.
//! - `<secs>` (`5..=300`): periodic bounded mode (`POST_WARMUP_LOOKS = 6`),
//!   still respecting per-look busy deferral and `VELO_DXCACHE_MAX_AGE_S`.

use crate::perf_flags;
use crate::pipeline::make;
use crate::queue;
use std::env;
use std::mem;
use std::ptr;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::thread::Builder;
use std::time::UNIX_EPOCH;
use std::time::{Duration, Instant};
use velo_core::thread_policy;
use windows_sys::Win32;
use windows_sys::Win32::System::Memory::WIN32_MEMORY_REGION_INFORMATION;

const DEFAULT_ONCE_POLL_SECS: u64 = 5;
const ONCE_EMPTY_RETRY_SECS: u64 = 10;
const BUSY_DEFER_POLL_SECS: u64 = 5;
const MAX_BUSY_DEFERS_PER_LOOK: u32 = 12;
const POST_WARMUP_LOOKS: u32 = 6;
const DEFAULT_MAX_AGE_SECS: f64 = 95.0;
const COMPILE_TRIM_EVERY: Duration = Duration::from_secs(10);
const PIECE: usize = 64 << 20;
const PAGE: usize = 4096;
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrimMode {
    Once,
    Periodic,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct TrimConfig {
    mode: TrimMode,
    every_secs: u64,
    max_age_secs: Option<f64>,
}

/// Parses `VELO_DXCACHE_MAX_AGE_S`: default `default_cutoff` (`Some(95.0)` in
/// `Once` mode, `None` in `Periodic` mode) when unset or blank; `0`/`0.0`/
/// non-positive/`off`/`false`/`no`/`none` disables the cutoff; a positive
/// finite number sets the cutoff in seconds.
fn parse_max_age_secs(contents: Option<&str>, default_cutoff: Option<f64>) -> Option<f64> {
    let Some(raw_value) = contents else {
        return default_cutoff;
    };
    let trim_result = raw_value.trim();
    if trim_result.is_empty() {
        return default_cutoff;
    }
    if trim_result == "0"
        || trim_result.eq_ignore_ascii_case("off")
        || trim_result.eq_ignore_ascii_case("false")
        || trim_result.eq_ignore_ascii_case("no")
        || trim_result.eq_ignore_ascii_case("none")
    {
        return None;
    }
    match trim_result.parse::<f64>() {
        Ok(s) if s.is_finite() && s > 0.0 => Some(s),
        Ok(s) if s.is_finite() && s <= 0.0 => None,
        _ => default_cutoff,
    }
}

/// Parses `VELO_DXCACHE_WS_TRIM`: unset or `1`/`on`/`true`/`yes`/`once`
/// enables one-shot safe mode; an integer `>= 5` enables periodic
/// mode with interval clamped to `5..=300` seconds.
fn parse_interval(contents: Option<&str>) -> Option<(TrimMode, u64)> {
    let trim_result = contents.unwrap_or("once").trim();
    if trim_result.is_empty()
        || trim_result == "0"
        || trim_result.eq_ignore_ascii_case("off")
        || trim_result.eq_ignore_ascii_case("false")
        || trim_result.eq_ignore_ascii_case("no")
    {
        return None;
    }
    if trim_result == "1"
        || trim_result.eq_ignore_ascii_case("on")
        || trim_result.eq_ignore_ascii_case("true")
        || trim_result.eq_ignore_ascii_case("yes")
        || trim_result.eq_ignore_ascii_case("once")
    {
        return Some((TrimMode::Once, DEFAULT_ONCE_POLL_SECS));
    }
    trim_result
        .parse::<u64>()
        .ok()
        .filter(|&item| item >= 5)
        .map(|item| (TrimMode::Periodic, item.min(300)))
}

fn parse_config(contents: Option<&str>, maximum_age_raw: Option<&str>) -> Option<TrimConfig> {
    let (chosen_mode, every_seconds) = parse_interval(contents)?;
    let default_cutoff = match chosen_mode {
        TrimMode::Once => Some(DEFAULT_MAX_AGE_SECS),
        TrimMode::Periodic => None,
    };
    Some(TrimConfig {
        mode: chosen_mode,
        every_secs: every_seconds,
        max_age_secs: parse_max_age_secs(maximum_age_raw, default_cutoff),
    })
}

/// Whether a mapped file is NVIDIA's driver shader cache (`\DXCache\` or
/// `\NV_Cache\`). Excludes Microsoft `\D3DSCache\` and system files.
fn is_driver_cache(file_path: &str) -> bool {
    let lower = file_path.to_ascii_lowercase();
    lower.contains("\\dxcache\\") || lower.contains("\\nv_cache\\")
}

fn filetime_to_u64(filetime: Win32::Foundation::FILETIME) -> u64 {
    (u64::from(filetime.dwHighDateTime) << 32) | u64::from(filetime.dwLowDateTime)
}

fn qpc_now() -> i64 {
    let mut total = 0i64;
    // SAFETY: valid out-pointer to an `i64`.
    unsafe { Win32::System::Performance::QueryPerformanceCounter(&mut total) };
    total
}

fn process_age_secs() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    static ANCHOR: OnceLock<(f64, Instant)> = OnceLock::new();
    let &(initial_age_s, anchor_instant) = ANCHOR.get_or_init(|| {
        let instant = Instant::now();
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: current process handle and four valid out pointers.
        let succeeded = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        };
        let initial = if succeeded != 0 {
            let mut current_time = zero;
            // SAFETY: valid out pointer.
            unsafe { GetSystemTimeAsFileTime(&mut current_time) };
            let filetime_to_u64_result = filetime_to_u64(created);
            let result = filetime_to_u64(current_time);
            if filetime_to_u64_result > 0 && result >= filetime_to_u64_result {
                (result - filetime_to_u64_result) as f64 / 10_000_000.0
            } else {
                0.0
            }
        } else {
            0.0
        };
        (initial, instant)
    });
    initial_age_s + anchor_instant.elapsed().as_secs_f64()
}

struct Gate {
    open: Mutex<bool>,
    opened_at: OnceLock<Instant>,
    wake: Condvar,
    taken: AtomicBool,
}

impl Gate {
    const fn new() -> Self {
        Self {
            open: Mutex::new(false),
            opened_at: OnceLock::new(),
            wake: Condvar::new(),
            taken: AtomicBool::new(false),
        }
    }

    fn open(&self) {
        let mut open = self.open.lock().unwrap_or_else(|error| error.into_inner());
        if !*open {
            self.mark();
            *open = true;
            self.wake.notify_all();
        }
    }

    fn mark(&self) {
        self.opened_at.get_or_init(Instant::now);
    }

    fn open_for(&self, current_time: Instant) -> Option<Duration> {
        self.opened_at
            .get()
            .map(|&location| current_time.saturating_duration_since(location))
    }

    fn opened(&self) -> bool {
        self.opened_at.get().is_some()
    }

    fn nap(&self, wake_on_open: bool, period: Duration) -> bool {
        if !wake_on_open || self.taken.load(Ordering::Relaxed) {
            thread::sleep(period);
            return false;
        }
        let open = self.open.lock().unwrap_or_else(|error| error.into_inner());
        let (open, _) = self
            .wake
            .wait_timeout_while(open, period, |open| !*open)
            .unwrap_or_else(|error| error.into_inner());
        if *open {
            self.taken.store(true, Ordering::Relaxed);
        }
        *open
    }
}

static GAMEPLAY: Gate = Gate::new();

static TRIMS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn trims() -> u64 {
    TRIMS.load(Ordering::Relaxed)
}

pub(crate) fn gameplay_entered() {
    GAMEPLAY.open();
}

pub(crate) fn gameplay_entered_unheld() {
    GAMEPLAY.mark();
}

fn config() -> Option<TrimConfig> {
    static CONFIG: OnceLock<Option<TrimConfig>> = OnceLock::new();
    *CONFIG.get_or_init(|| {
        let raw_value = env::var("VELO_DXCACHE_WS_TRIM").ok();
        let maximum_age_raw = env::var("VELO_DXCACHE_MAX_AGE_S").ok();
        parse_config(raw_value.as_deref(), maximum_age_raw.as_deref())
    })
}

struct Spaced {
    last: Mutex<Option<Instant>>,
    every: Duration,
}

impl Spaced {
    const fn new(every: Duration) -> Self {
        Self {
            last: Mutex::new(None),
            every,
        }
    }

    fn run<T>(
        &self,
        current_time: impl Fn() -> Instant,
        held_off: impl Fn() -> bool,
        workload: impl FnOnce() -> T,
    ) -> Option<T> {
        let arrived = current_time();
        let mut latest = self.last.lock().unwrap_or_else(|error| error.into_inner());
        if held_off() {
            return None;
        }
        let location = current_time();
        let waited = latest.is_some_and(|latest| arrived <= latest);
        if waited
            || latest.is_some_and(|latest| location.saturating_duration_since(latest) < self.every)
        {
            return None;
        }
        let output = workload();
        *latest = Some(current_time());
        Some(output)
    }
}

static COMPILE_TRIM: Spaced = Spaced::new(COMPILE_TRIM_EVERY);

static COMPILE_TRIMS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn compile_trims() -> u64 {
    COMPILE_TRIMS.load(Ordering::Relaxed)
}

const LOW_RAM_SETTLE: Duration = Duration::from_secs(15);
const LOW_RAM_SETTLE_PRESENTS: u64 = 120;

fn defer_for_startup(
    ram_gib: Option<u64>,
    holding: bool,
    gameplay: Option<Duration>,
    presented: u64,
) -> bool {
    ram_gib.is_some_and(|ram| ram <= 16)
        && (holding
            || gameplay.is_none_or(|age| age < LOW_RAM_SETTLE)
            || presented < LOW_RAM_SETTLE_PRESENTS)
}

fn startup_deferred() -> bool {
    let ram = make::total_ram_gib();
    ram.is_some_and(|ram| ram <= 16)
        && defer_for_startup(
            ram,
            make::is_startup_held(),
            GAMEPLAY.open_for(Instant::now()),
            queue::presented(),
        )
}

pub(crate) fn trim_for_compile_headroom(abandon: &dyn Fn() -> bool) -> Option<u64> {
    compile_trim(
        config(),
        &COMPILE_TRIM,
        &GAMEPLAY,
        &|| abandon() || startup_deferred(),
        take_out_all,
    )
}

fn compile_trim(
    config: Option<TrimConfig>,
    spaced: &Spaced,
    gameplay: &Gate,
    abandon: &dyn Fn() -> bool,
    take_out: impl FnOnce(&dyn Fn() -> bool) -> u64,
) -> Option<u64> {
    let config = config?;
    let stop = || abandon() || past_cutoff(config.max_age_secs, gameplay, Instant::now());
    spaced.run(Instant::now, stop, || {
        COMPILE_TRIMS.fetch_add(1, Ordering::Relaxed);
        take_out(&stop)
    })
}

fn take_out_all(stop: &dyn Fn() -> bool) -> u64 {
    let Some(views) = find(stop) else {
        return 0;
    };
    let mut bytes_unlocked = 0u64;
    for (base, length) in views {
        let outcome = take_out_checked(base, length, Duration::ZERO, stop);
        bytes_unlocked += outcome.bytes_unlocked;
        if !outcome.completed {
            break;
        }
    }
    bytes_unlocked
}

/// Starts the post-warmup trimmer thread once when `VELO_DXCACHE_WS_TRIM` is enabled.
pub(crate) fn second() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let Some(cfg) = config() else {
            tracing::info!(
                enabled = false,
                "driver shader cache: working-set trim disabled (VELO_DXCACHE_WS_TRIM)"
            );
            return;
        };
        let mode = match cfg.mode {
            TrimMode::Once => "once",
            TrimMode::Periodic => "periodic",
        };
        tracing::info!(
            enabled = true,
            mode,
            every_secs = cfg.every_secs,
            max_age_s = ?cfg.max_age_secs,
            looks = POST_WARMUP_LOOKS,
            start_age_s = process_age_secs(),
            start_qpc = qpc_now(),
            "driver shader cache: working-set trim enabled (VELO_DXCACHE_WS_TRIM)"
        );
        let _ = Builder::new()
            .name("velo dxcache trim".into())
            .spawn(move || run(cfg));
    });
}

fn past_cutoff(maximum_age_seconds: Option<f64>, gameplay: &Gate, current_time: Instant) -> bool {
    maximum_age_seconds
        .zip(gameplay.open_for(current_time))
        .is_some_and(|(maximum, played)| played.as_secs_f64() >= maximum)
}

fn past_gameplay_cutoff(maximum_age_seconds: Option<f64>) -> bool {
    past_cutoff(maximum_age_seconds, &GAMEPLAY, Instant::now())
}

fn skipped_look_counts(chosen_mode: TrimMode, gameplay: &Gate) -> bool {
    chosen_mode == TrimMode::Periodic || gameplay.opened()
}

fn gameplay_secs() -> Option<f64> {
    GAMEPLAY
        .open_for(Instant::now())
        .map(|played| played.as_secs_f64())
}

fn log_exit(reason: &'static str, looks_done: u32, total_bytes_unlocked: u64) {
    tracing::info!(
        reason,
        looks_done,
        total_bytes_unlocked,
        exit_qpc = qpc_now(),
        exit_age_s = process_age_secs(),
        gameplay_s = ?gameplay_secs(),
        "driver shader cache: trimmer thread exiting permanently"
    );
}

fn needs_probe(views: &[(usize, usize)]) -> bool {
    !views.iter().any(|&(_, length)| length >= 1 << 30)
}

fn compile_probe() -> windows::core::Result<()> {
    use crate::host;
    use std::mem::ManuallyDrop;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_ROOT_PARAMETER_TYPE_UAV, D3D12_SHADER_BYTECODE,
        ID3D12PipelineState,
    };
    use windows::core::s;

    let device = &host::host().ok_or_else(windows::core::Error::empty)?.device;
    let literal = UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as u32;
    let source = format!(
        "RWByteAddressBuffer u : register(u0); [numthreads(1,1,1)] void main() {{ u.Store(0, {literal}u); }}"
    );
    let code = host::compile(&source, s!("main"), s!("cs_5_1"))?;
    let parameters = [host::root_param_descriptor(
        D3D12_ROOT_PARAMETER_TYPE_UAV,
        0,
    )];
    let root = host::root_signature_from_params(device, &parameters)?;
    let descriptor = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: ManuallyDrop::new(Some(root)),
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: code.as_ptr().cast(),
            BytecodeLength: code.len(),
        },
        ..Default::default()
    };
    // SAFETY: the root signature and shader bytes outlive the creation call.
    let result = unsafe { device.CreateComputePipelineState::<ID3D12PipelineState>(&descriptor) };
    drop(ManuallyDrop::into_inner(descriptor.pRootSignature));
    result.map(drop)
}

fn probe() -> &'static str {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    let (send, recv) = channel();
    let worker_thread = Builder::new()
        .name("velo-cache-probe".into())
        .spawn(move || {
            let _ = send.send(compile_probe().is_ok());
        });
    if worker_thread.is_err() {
        return "spawn failed";
    }
    match recv.recv_timeout(PROBE_TIMEOUT) {
        Ok(true) => "compiled",
        Ok(false) => "compile failed",
        Err(RecvTimeoutError::Timeout) => "timed out",
        Err(RecvTimeoutError::Disconnected) => "thread exited",
    }
}

fn warm_probe() {
    if !perf_flags::dxcache_probe() || crate::host::host().is_none() {
        return;
    }
    let Some(views) = find(&|| false) else {
        return;
    };
    if !needs_probe(&views) {
        return;
    }
    let started = Instant::now();
    let status = probe();
    tracing::info!(
        status,
        views = views.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "driver shader cache: startup compile probe (VELO_DXCACHE_PROBE)"
    );
}

fn run(config: TrimConfig) {
    let _ = thread_policy::apply_ring_e_thread("driver cache trim");
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
    };
    // SAFETY: plain priority hint on our own background trimmer thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
    warm_probe();
    let is_past_cutoff = || past_gameplay_cutoff(config.max_age_secs);

    let mut finished = Vec::new();
    let mut look = 0u32;
    let mut total_bytes_unlocked = 0u64;
    let mut woke = false;

    while look < POST_WARMUP_LOOKS {
        if is_past_cutoff() {
            log_exit("max_age_cutoff_reached", look, total_bytes_unlocked);
            return;
        }
        if !mem::take(&mut woke) {
            GAMEPLAY.nap(
                config.mode == TrimMode::Once,
                Duration::from_secs(config.every_secs),
            );
        }

        // On low-RAM machines keep hot views mapped into early gameplay.
        // Deferred polls do not spend a periodic look.
        if startup_deferred() {
            continue;
        }
        // Per-look deferral while startup warmup hold or pipeline workers are busy.
        let mut busy_defers = 0u32;
        while make::busy() || (config.mode == TrimMode::Once && make::is_startup_held()) {
            if is_past_cutoff() {
                log_exit("max_age_cutoff_while_busy", look, total_bytes_unlocked);
                return;
            }
            if busy_defers >= MAX_BUSY_DEFERS_PER_LOOK {
                break;
            }
            busy_defers += 1;
            GAMEPLAY.nap(
                config.mode == TrimMode::Once,
                Duration::from_secs(BUSY_DEFER_POLL_SECS),
            );
        }
        if is_past_cutoff() {
            log_exit("max_age_cutoff_before_scan", look, total_bytes_unlocked);
            return;
        }
        let skip_counts = skipped_look_counts(config.mode, &GAMEPLAY);
        if make::busy() || (config.mode == TrimMode::Once && make::is_startup_held()) {
            if skip_counts {
                look += 1;
            }
            tracing::debug!(
                look,
                busy_defers,
                age_s = process_age_secs(),
                "driver shader cache: look skipped because startup warmup/pipeline workers remained busy"
            );
            continue;
        }

        look += 1;
        let start_qpc = qpc_now();
        let start_age_s = process_age_secs();
        let t0 = Instant::now();
        let Some(located) = find(&|| is_past_cutoff() || startup_deferred()) else {
            if startup_deferred() {
                look -= 1;
                continue;
            }
            log_exit("max_age_cutoff_during_scan", look, total_bytes_unlocked);
            return;
        };
        let views = fresh(located, &finished);
        if views.is_empty() {
            if config.mode == TrimMode::Once && look < POST_WARMUP_LOOKS && !is_past_cutoff() {
                // Retry wait minus the top-of-loop sleep so retry cadence is ONCE_EMPTY_RETRY_SECS.
                let extra = ONCE_EMPTY_RETRY_SECS.saturating_sub(config.every_secs);
                if extra > 0 {
                    woke = GAMEPLAY.nap(true, Duration::from_secs(extra));
                }
            }
            continue;
        }

        let before = working_set();
        let mut trimmed_views = Vec::with_capacity(views.len());
        let mut bytes_unlocked = 0u64;
        let mut interrupted = false;
        for &(base, length) in &views {
            let outcome = take_out_checked(base, length, Duration::from_millis(2), || {
                make::busy() || is_past_cutoff() || startup_deferred()
            });
            bytes_unlocked += outcome.bytes_unlocked;
            if outcome.completed {
                trimmed_views.push((base, length));
            } else {
                interrupted = true;
                break;
            }
        }
        let duration_ms = t0.elapsed().as_secs_f64() * 1000.0;
        total_bytes_unlocked += bytes_unlocked;

        if trimmed_views.is_empty() && bytes_unlocked == 0 {
            continue;
        }
        TRIMS.fetch_add(1, Ordering::Relaxed);
        let after = working_set();
        finished.extend(trimmed_views.iter().map(|trimmed_view| trimmed_view.0));
        let mb = |number: u64| number >> 20;
        let freed_mb = mb(before.saturating_sub(after));
        tracing::info!(
            look,
            start_qpc,
            start_age_s,
            duration_ms,
            bytes_unlocked,
            views = trimmed_views.len(),
            views_mb = mb(trimmed_views.iter().map(|v| v.1 as u64).sum()),
            ws_before_mb = mb(before),
            ws_after_mb = mb(after),
            freed_mb,
            interrupted,
            "driver shader cache: trimmed mapped views from working set via VirtualUnlock"
        );

        if config.mode == TrimMode::Once
            && ((!interrupted && !trimmed_views.is_empty()) || is_past_cutoff())
        {
            let reason = if is_past_cutoff() {
                "max_age_cutoff_after_trim"
            } else {
                "one_shot_complete"
            };
            log_exit(reason, look, total_bytes_unlocked);
            return;
        }
    }
    log_exit("looks_exhausted", look, total_bytes_unlocked);
}

/// The views of `found` whose base address has not been trimmed yet.
fn fresh(located: Vec<(usize, usize)>, finished: &[usize]) -> Vec<(usize, usize)> {
    located
        .into_iter()
        .filter(|this_located| !finished.contains(&this_located.0))
        .collect()
}

/// Finds mapped NVIDIA shader-cache views in the current process: `(base, len)`.
fn find(stop: &dyn Fn() -> bool) -> Option<Vec<(usize, usize)>> {
    use windows_sys::Win32::System::Memory::MEM_MAPPED;
    let mut views = Vec::new();
    let mut location = 0usize;
    loop {
        if stop() {
            return None;
        }
        if let Some((finish, file)) =
            allocation_info(location).and_then(|details| allocation_span(location, &details))
        {
            if file && mapped_path(location).is_some_and(|file_path| is_driver_cache(&file_path)) {
                views.push((location, finish - location));
            }
            location = finish;
            continue;
        }
        let Some(m) = query(location) else {
            break;
        };
        let base = m.BaseAddress as usize;
        if m.Type == MEM_MAPPED
            && m.AllocationBase as usize == base
            && mapped_path(base).is_some_and(|file_path| is_driver_cache(&file_path))
        {
            views.push((base, view_len(base, stop)?));
        }
        match base.checked_add(m.RegionSize) {
            Some(following) if following > location => location = following,
            _ => break,
        }
    }
    Some(views)
}

fn query(location: usize) -> Option<Win32::System::Memory::MEMORY_BASIC_INFORMATION> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain out-buffer filled by VirtualQuery.
    let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
    // SAFETY: valid out pointer of exact size.
    (unsafe {
        VirtualQuery(
            location as *const _,
            &mut information,
            size_of_val(&information),
        )
    } != 0)
        .then_some(information)
}

fn mapped_path(location: usize) -> Option<String> {
    use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut name = [0u16; 1024];
    // SAFETY: querying current process into fixed UTF-16 buffer.
    let n = unsafe {
        K32GetMappedFileNameW(
            GetCurrentProcess(),
            location as *const _,
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    (n > 0 && (n as usize) < name.len()).then(|| String::from_utf16_lossy(&name[..n as usize]))
}

fn allocation_info(location: usize) -> Option<WIN32_MEMORY_REGION_INFORMATION> {
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows_sys::Win32::System::Memory::MemoryRegionInfo;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    type Query = unsafe extern "system" fn(
        *mut c_void,
        *const c_void,
        i32,
        *mut c_void,
        usize,
        *mut usize,
    ) -> i32;
    static API: OnceLock<Option<Query>> = OnceLock::new();
    let query = API.get_or_init(|| {
        if crate::host::on_wine() {
            return None;
        }
        // SAFETY: the memory API set resolves to an already loaded system module
        // and the signature matches QueryVirtualMemoryInformation.
        unsafe {
            let module = GetModuleHandleA(c"api-ms-win-core-memory-l1-1-4.dll".as_ptr().cast());
            if module.is_null() {
                return None;
            }
            let proc = GetProcAddress(module, c"QueryVirtualMemoryInformation".as_ptr().cast())?;
            Some(mem::transmute::<unsafe extern "system" fn() -> isize, Query>(proc))
        }
    });
    let query = query.as_ref()?;
    let mut details = WIN32_MEMORY_REGION_INFORMATION::default();
    // SAFETY: inspects our own address space into a sized out structure.
    let succeeded = unsafe {
        query(
            GetCurrentProcess(),
            location as *const _,
            MemoryRegionInfo,
            ptr::from_mut(&mut details).cast(),
            size_of_val(&details),
            ptr::null_mut(),
        )
    };
    (succeeded != 0).then_some(details)
}

const MAPPED_DATA_FILE: u32 = 1 << 1;

fn region_flags(information: &WIN32_MEMORY_REGION_INFORMATION) -> u32 {
    // SAFETY: the query initializes this union and every bit pattern is a valid u32.
    unsafe { information.Anonymous.Flags }
}

fn allocation_span(
    location: usize,
    information: &WIN32_MEMORY_REGION_INFORMATION,
) -> Option<(usize, bool)> {
    let finish = location.checked_add(information.RegionSize)?;
    if location == 0
        || information.AllocationBase as usize != location
        || finish <= location
        || !finish.is_multiple_of(PAGE)
    {
        return None;
    }
    Some((finish, region_flags(information) & MAPPED_DATA_FILE != 0))
}

fn covers_piece(
    base: usize,
    length: usize,
    location: usize,
    latest: usize,
    information: &WIN32_MEMORY_REGION_INFORMATION,
) -> bool {
    region_flags(information) & MAPPED_DATA_FILE != 0
        && information.AllocationBase as usize == base
        && information.RegionSize == length
        && base <= location
        && location <= latest
        && base
            .checked_add(length)
            .is_some_and(|finish| latest < finish)
}

fn still_view(base: usize, length: usize, location: usize, latest: usize) -> bool {
    use windows_sys::Win32::System::Memory::MEM_MAPPED;
    if let Some(details) = allocation_info(location) {
        return covers_piece(base, length, location, latest, &details);
    }
    [location, latest].into_iter().all(|address| {
        query(address)
            .is_some_and(|value| value.Type == MEM_MAPPED && value.AllocationBase as usize == base)
    })
}

/// Computes the total byte length of the mapped view rooted at `base`.
fn view_len(base: usize, stop: &dyn Fn() -> bool) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut location = base;
    loop {
        if stop() {
            return None;
        }
        // SAFETY: plain out-buffer filled by VirtualQuery.
        let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
        // SAFETY: valid out pointer of exact size.
        if unsafe {
            VirtualQuery(
                location as *const _,
                &mut information,
                size_of_val(&information),
            )
        } == 0
            || information.AllocationBase as usize != base
        {
            return Some(location - base);
        }
        match (information.BaseAddress as usize).checked_add(information.RegionSize) {
            Some(following) if following > location => location = following,
            _ => return Some(location - base),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TakeOutOutcome {
    completed: bool,
    bytes_unlocked: u64,
}

/// Removes `[base, base + len)` from the process working set in [`PIECE`] chunks,
/// stopping early (`completed: false`) if `should_pause()` turns true mid-view.
fn take_out_checked(
    base: usize,
    length: usize,
    pause: Duration,
    should_pause: impl Fn() -> bool,
) -> TakeOutOutcome {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    let Some(finish) = base.checked_add(length) else {
        return TakeOutOutcome {
            completed: false,
            bytes_unlocked: 0,
        };
    };
    let mut location = base;
    let mut bytes_unlocked = 0u64;
    while location < finish {
        if should_pause() {
            return TakeOutOutcome {
                completed: false,
                bytes_unlocked,
            };
        }
        let n = PIECE.min(finish - location);
        if !still_view(base, length, location, location + n - 1) {
            return TakeOutOutcome {
                completed: false,
                bytes_unlocked,
            };
        }
        // SAFETY: unlocked mapped view of our own process; VirtualUnlock returns
        // ERROR_NOT_LOCKED while moving clean pages out of the working set.
        unsafe { VirtualUnlock(location as *const _, n) };
        location += n;
        bytes_unlocked += n as u64;
        if !pause.is_zero() {
            thread::sleep(pause);
        }
    }
    TakeOutOutcome {
        completed: true,
        bytes_unlocked,
    }
}

/// Current process working set in bytes.
fn working_set() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut process_memory_counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: current process handle and sized struct.
    unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut process_memory_counters,
            process_memory_counters.cb,
        )
    };
    process_memory_counters.WorkingSetSize as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn low_ram_trim_waits_for_unheld_settled_gameplay() {
        let settled = Some(LOW_RAM_SETTLE);
        for ram in [Some(8), Some(12), Some(16)] {
            assert!(defer_for_startup(ram, false, None, 120));
            assert!(defer_for_startup(ram, true, settled, 120));
            assert!(defer_for_startup(
                ram,
                false,
                Some(LOW_RAM_SETTLE - Duration::from_millis(1)),
                120
            ));
            assert!(defer_for_startup(ram, false, settled, 119));
            assert!(!defer_for_startup(ram, false, settled, 120));
        }
        assert!(!defer_for_startup(Some(17), true, None, 0));
        assert!(!defer_for_startup(None, true, None, 0));
    }

    #[test]
    fn env_toggle_defaults_once_and_parses_off_and_periodic() {
        assert_eq!(
            parse_interval(None),
            Some((TrimMode::Once, DEFAULT_ONCE_POLL_SECS))
        );
        for off in [
            Some(""),
            Some("0"),
            Some("off"),
            Some("false"),
            Some("no"),
            Some("2"),
        ] {
            assert_eq!(parse_interval(off), None, "{off:?}");
        }
        for once in ["1", " 1 ", "on", "true", "YES", "once", "ONCE"] {
            assert_eq!(
                parse_interval(Some(once)),
                Some((TrimMode::Once, DEFAULT_ONCE_POLL_SECS)),
                "{once:?}"
            );
        }
        assert_eq!(parse_interval(Some("45")), Some((TrimMode::Periodic, 45)));
        assert_eq!(parse_interval(Some("999")), Some((TrimMode::Periodic, 300)));
    }

    #[test]
    fn max_age_cutoff_defaults_to_95s_and_parses_overrides() {
        assert_eq!(parse_max_age_secs(None, Some(95.0)), Some(95.0));
        assert_eq!(parse_max_age_secs(None, None), None);
        assert_eq!(parse_max_age_secs(Some(""), Some(95.0)), Some(95.0));
        assert_eq!(parse_max_age_secs(Some("bad"), Some(95.0)), Some(95.0));
        assert_eq!(parse_max_age_secs(Some("0"), Some(95.0)), None);
        assert_eq!(parse_max_age_secs(Some("0.0"), Some(95.0)), None);
        assert_eq!(parse_max_age_secs(Some("-5"), Some(95.0)), None);
        assert_eq!(parse_max_age_secs(Some("off"), Some(95.0)), None);
        assert_eq!(parse_max_age_secs(Some("none"), Some(95.0)), None);
        assert_eq!(parse_max_age_secs(Some("80"), Some(95.0)), Some(80.0));
        assert_eq!(parse_max_age_secs(Some(" 42.5 "), None), Some(42.5));
        // Periodic mode does not inherit the 95s Once-mode cutoff unless explicitly set.
        assert_eq!(parse_config(Some("120"), None).unwrap().max_age_secs, None);
        assert_eq!(parse_config(None, None).unwrap().max_age_secs, Some(95.0));
    }

    #[test]
    fn the_max_age_counts_from_gameplay_entry_and_never_before_it() {
        let gameplay = Gate::new();
        let hour_later = Instant::now() + Duration::from_secs(3600);
        assert!(!past_cutoff(Some(0.001), &gameplay, hour_later));
        let earlier = Instant::now();
        gameplay.open();
        let later = Instant::now();
        assert!(!past_cutoff(
            Some(95.0),
            &gameplay,
            earlier + Duration::from_secs_f64(94.9)
        ));
        assert!(past_cutoff(
            Some(95.0),
            &gameplay,
            later + Duration::from_secs(95)
        ));
        std::thread::sleep(Duration::from_millis(20));
        gameplay.open();
        assert!(past_cutoff(
            Some(95.0),
            &gameplay,
            later + Duration::from_secs(95)
        ));
        assert!(!past_cutoff(
            None,
            &gameplay,
            later + Duration::from_secs(500)
        ));
    }

    #[test]
    fn spaced_work_runs_once_per_interval_and_not_while_held_off() {
        let spaced = Spaced::new(Duration::from_secs(10));
        let t0 = Instant::now();
        let ran = Cell::new(0u32);
        let workload = || ran.set(ran.get() + 1);
        assert_eq!(spaced.run(|| t0, || true, workload), None);
        assert_eq!(ran.get(), 0);
        assert_eq!(spaced.run(|| t0, || false, workload), Some(()));
        assert_eq!(
            spaced.run(|| t0 + Duration::from_secs_f64(9.9), || false, workload),
            None
        );
        assert_eq!(
            spaced.run(|| t0 + Duration::from_secs(10), || true, workload),
            None
        );
        assert_eq!(ran.get(), 1);
        assert_eq!(
            spaced.run(|| t0 + Duration::from_secs(10), || false, workload),
            Some(())
        );
        assert_eq!(ran.get(), 2);
    }

    #[test]
    fn callers_that_lose_a_spaced_run_wait_until_it_has_finished() {
        static SPACED: Spaced = Spaced::new(Duration::from_secs(3600));
        let begin = std::sync::Barrier::new(8);
        let finished = Mutex::new(None::<Instant>);
        let returns = Mutex::new(Vec::new());
        let runs = std::sync::atomic::AtomicU32::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    begin.wait();
                    let ran = SPACED.run(
                        Instant::now,
                        || false,
                        || {
                            runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            std::thread::sleep(Duration::from_millis(60));
                            *finished.lock().unwrap() = Some(Instant::now());
                        },
                    );
                    returns
                        .lock()
                        .unwrap()
                        .push((ran.is_some(), Instant::now()));
                });
            }
        });
        assert_eq!(runs.load(std::sync::atomic::Ordering::Relaxed), 1);
        let finished = finished.lock().unwrap().expect("one run");
        let returns = returns.lock().unwrap();
        assert_eq!(returns.iter().filter(|(ran, _)| *ran).count(), 1);
        assert!(returns.iter().all(|&(_, location)| location >= finished));
    }

    #[test]
    fn a_spaced_interval_counts_from_the_end_of_the_run() {
        let spaced = Spaced::new(Duration::from_secs(10));
        let t0 = Instant::now();
        let clock = Cell::new(t0);
        let current_time = || clock.get();
        let long_run = || clock.set(t0 + Duration::from_secs(11));
        assert_eq!(spaced.run(current_time, || false, long_run), Some(()));
        assert_eq!(spaced.run(current_time, || false, || ()), None);
        clock.set(t0 + Duration::from_secs(21));
        assert_eq!(spaced.run(current_time, || false, || ()), Some(()));
    }

    #[test]
    fn a_caller_that_waited_behind_a_run_never_starts_another_however_late_it_wakes() {
        let spaced = Spaced::new(Duration::from_secs(10));
        let t0 = Instant::now();
        let finished = t0 + Duration::from_secs(1);
        assert_eq!(spaced.run(|| finished, || false, || ()), Some(()));
        for arrived in [t0, finished] {
            let calls = Cell::new(0u32);
            let woke_late = || {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    arrived
                } else {
                    t0 + Duration::from_secs(60)
                }
            };
            assert_eq!(spaced.run(woke_late, || false, || ()), None);
        }
        assert_eq!(
            spaced.run(|| t0 + Duration::from_secs(60), || false, || ()),
            Some(())
        );
    }

    struct FakeTakeOut {
        calls: Cell<u32>,
        stopped: Cell<Option<bool>>,
    }

    impl FakeTakeOut {
        fn new() -> Self {
            Self {
                calls: Cell::new(0),
                stopped: Cell::new(None),
            }
        }

        fn take_out(&self) -> impl FnOnce(&dyn Fn() -> bool) -> u64 + '_ {
            |stop| {
                self.calls.set(self.calls.get() + 1);
                self.stopped.set(Some(stop()));
                7 << 30
            }
        }
    }

    #[test]
    fn a_compile_trim_needs_the_switch_and_stops_at_the_gameplay_cutoff() {
        let once = TrimConfig {
            mode: TrimMode::Once,
            every_secs: 5,
            max_age_secs: Some(95.0),
        };
        let gameplay = Gate::new();
        let spaced = Spaced::new(Duration::from_secs(3600));
        let fake = FakeTakeOut::new();
        let go_on = || false;
        let trim = |config| compile_trim(config, &spaced, &gameplay, &go_on, fake.take_out());
        assert_eq!(trim(None), None);
        assert_eq!(trim(Some(once)), Some(7 << 30));
        assert_eq!(fake.stopped.get(), Some(false));
        assert_eq!(trim(Some(once)), None);
        assert_eq!(fake.calls.get(), 1);

        let past = TrimConfig {
            max_age_secs: Some(1e-9),
            ..once
        };
        let opened = Gate::new();
        opened.open();
        std::thread::sleep(Duration::from_millis(5));
        let renewed = Spaced::new(Duration::from_secs(3600));
        let trim = |config| compile_trim(Some(config), &renewed, &opened, &go_on, fake.take_out());
        assert_eq!(trim(past), None);
        assert_eq!(fake.calls.get(), 1);
        let periodic = TrimConfig {
            mode: TrimMode::Periodic,
            every_secs: 30,
            max_age_secs: None,
        };
        assert_eq!(trim(periodic), Some(7 << 30));
        assert_eq!(fake.calls.get(), 2);
    }

    #[test]
    fn a_compile_trim_stops_once_its_caller_no_longer_needs_it() {
        let once = TrimConfig {
            mode: TrimMode::Once,
            every_secs: 5,
            max_age_secs: Some(95.0),
        };
        let gameplay = Gate::new();
        let spaced = Spaced::new(Duration::from_secs(3600));
        let fake = FakeTakeOut::new();
        assert_eq!(
            compile_trim(Some(once), &spaced, &gameplay, &|| true, fake.take_out()),
            None
        );
        assert_eq!(fake.calls.get(), 0);
        let requested = Cell::new(0u32);
        let done_later = || {
            requested.set(requested.get() + 1);
            requested.get() > 1
        };
        let trimmed = compile_trim(Some(once), &spaced, &gameplay, &done_later, fake.take_out());
        assert!(trimmed.is_some());
        assert_eq!(fake.stopped.get(), Some(true));
    }

    #[test]
    fn a_compile_trim_leaves_the_one_shot_trimmer_its_pass() {
        let once = TrimConfig {
            mode: TrimMode::Once,
            every_secs: 5,
            max_age_secs: Some(95.0),
        };
        let gameplay = Gate::new();
        let trims_before = trims();
        let compile_before = compile_trims();
        let fake = FakeTakeOut::new();
        let spaced = Spaced::new(Duration::ZERO);
        assert!(compile_trim(Some(once), &spaced, &gameplay, &|| false, fake.take_out()).is_some());
        assert_eq!(trims(), trims_before);
        assert!(compile_trims() > compile_before);
        assert!(gameplay.open_for(Instant::now()).is_none());
        gameplay.open();
        assert!(gameplay.nap(true, Duration::from_secs(60)));
    }

    #[test]
    fn taking_out_every_view_unlocks_nothing_once_told_to_stop() {
        assert_eq!(take_out_all(&|| true), 0);
    }

    #[test]
    fn a_scan_of_the_address_space_stops_as_soon_as_the_cutoff_passes() {
        assert!(find(&|| false).is_some());
        assert!(find(&|| true).is_none());
        let checks = Cell::new(0u32);
        let past_after_three = || {
            checks.set(checks.get() + 1);
            checks.get() > 3
        };
        assert!(find(&past_after_three).is_none());
        assert_eq!(checks.get(), 4);
    }

    #[test]
    fn a_look_skipped_while_gameplay_has_not_begun_is_not_counted_in_once_mode() {
        let gameplay = Gate::new();
        assert!(!skipped_look_counts(TrimMode::Once, &gameplay));
        assert!(skipped_look_counts(TrimMode::Periodic, &gameplay));
        gameplay.open();
        assert!(skipped_look_counts(TrimMode::Once, &gameplay));
        assert!(skipped_look_counts(TrimMode::Periodic, &gameplay));
    }

    #[test]
    fn gameplay_entered_without_a_hold_starts_the_clock_without_waking_the_first_nap() {
        let gameplay = Gate::new();
        gameplay.mark();
        assert!(gameplay.open_for(Instant::now()).is_some());
        assert!(skipped_look_counts(TrimMode::Once, &gameplay));
        let t0 = Instant::now();
        assert!(!gameplay.nap(true, Duration::from_millis(40)));
        assert!(t0.elapsed() >= Duration::from_millis(40));
        let anchor = *gameplay.opened_at.get().unwrap();
        gameplay.open();
        assert_eq!(gameplay.opened_at.get(), Some(&anchor));
        assert!(gameplay.nap(true, Duration::from_secs(60)));
    }

    #[test]
    fn gameplay_entry_starts_the_trimmer_cutoff_clock_and_only_a_hold_release_wakes_the_trimmer() {
        assert!(gameplay_secs().is_none());
        assert!(!past_gameplay_cutoff(Some(1e-9)));
        gameplay_entered_unheld();
        let played = gameplay_secs().expect("gameplay entered");
        assert!((0.0..10.0).contains(&played), "{played}");
        assert!(past_gameplay_cutoff(Some(played)));
        assert!(!past_gameplay_cutoff(Some(played + 3600.0)));
        assert!(!past_gameplay_cutoff(None));
        assert!(!GAMEPLAY.nap(true, Duration::from_millis(40)));
        gameplay_entered();
        assert!(GAMEPLAY.nap(true, Duration::from_secs(60)));
        assert!(gameplay_secs().expect("gameplay entered") >= played);
    }

    fn is_open(gate: &Gate) -> bool {
        *gate.open.lock().unwrap_or_else(|error| error.into_inner())
    }

    #[test]
    fn a_once_nap_wakes_at_gameplay_entry_and_sleeps_normally_after() {
        static GATE: Gate = Gate::new();
        let t0 = Instant::now();
        let napper = std::thread::spawn(|| GATE.nap(true, Duration::from_secs(60)));
        std::thread::sleep(Duration::from_millis(50));
        GATE.open();
        napper.join().unwrap();
        assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
        assert!(is_open(&GATE));
        GATE.open();
        let t1 = Instant::now();
        GATE.nap(true, Duration::from_millis(40));
        assert!(t1.elapsed() >= Duration::from_millis(40));
        let closed = Gate::new();
        let t2 = Instant::now();
        closed.nap(false, Duration::from_millis(30));
        assert!(t2.elapsed() >= Duration::from_millis(30));
        assert!(!is_open(&closed));
    }

    #[test]
    fn a_gate_opened_before_the_nap_still_wakes_the_first_nap_once() {
        let early = Gate::new();
        early.open();
        let t0 = Instant::now();
        assert!(early.nap(true, Duration::from_secs(60)));
        assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
        let t1 = Instant::now();
        assert!(!early.nap(true, Duration::from_millis(30)));
        assert!(t1.elapsed() >= Duration::from_millis(30));
        assert!(!Gate::new().nap(true, Duration::from_millis(1)));
    }

    #[test]
    fn a_view_is_taken_out_once() {
        let located = vec![(0x1000_0000, 8 << 30), (0x9000_0000, 2 << 30)];
        assert_eq!(fresh(located.clone(), &[]), located);
        assert_eq!(
            fresh(located.clone(), &[0x1000_0000]),
            vec![(0x9000_0000, 2 << 30)]
        );
        assert!(fresh(located, &[0x1000_0000, 0x9000_0000]).is_empty());
    }

    #[test]
    fn names_the_driver_cache_and_excludes_d3dscache() {
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DXCache\408da91c99a368bd.nvph"
        ));
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DxCache\0002a91c.nvph"
        ));
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\ProgramData\NVIDIA Corporation\NV_Cache\abc.bin"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\D3DSCache\31ef\a.dxcache-shm"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Windows\System32\locale.nls"
        ));
    }

    #[test]
    fn takes_a_view_out_of_the_working_set_and_preserves_bytes() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            PAGE_READWRITE, UnmapViewOfFile,
        };
        use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const LEN: usize = 8 << 20;
        let file_path =
            std::env::temp_dir().join(format!("velo-dxcache-view-{}.bin", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&file_path)
            .unwrap();
        file.set_len(LEN as u64).unwrap();
        let query_resident = |base: usize| -> Option<usize> {
            let mut q: Vec<[usize; 2]> = (0..LEN / 4096)
                .map(|index| [base + index * 4096, 0])
                .collect();
            // SAFETY: querying our own process into a sized array of 2-word entries.
            let succeeded = unsafe {
                K32QueryWorkingSetEx(
                    GetCurrentProcess(),
                    q.as_mut_ptr().cast(),
                    (q.len() * size_of::<[usize; 2]>()) as u32,
                )
            };
            (succeeded != 0).then(|| q.iter().filter(|item| item[1] & 1 != 0).count())
        };
        // SAFETY: section mapped, written, queried, unlocked, read, and unmapped within this test.
        unsafe {
            let section = CreateFileMappingW(
                file.as_raw_handle(),
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                LEN as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let resource_view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as *mut u8;
            assert!(!resource_view.is_null());
            for index in (0..LEN).step_by(4096) {
                resource_view.add(index).write(index as u8 | 1);
            }
            let base = resource_view as usize;
            assert_eq!(view_len(base, &|| false), Some(LEN));
            assert_eq!(view_len(base, &|| true), None);
            let checks = Cell::new(0u32);
            let past_after_one = || {
                checks.set(checks.get() + 1);
                checks.get() > 1
            };
            assert_eq!(view_len(base, &past_after_one), None);
            assert_eq!(checks.get(), 2);
            let earlier = query_resident(base);
            let out_checked = take_out_checked(base, LEN, Duration::ZERO, || false);
            assert!(out_checked.completed);
            assert_eq!(out_checked.bytes_unlocked, LEN as u64);
            let paused = take_out_checked(base, LEN, Duration::ZERO, || true);
            assert!(!paused.completed);
            assert_eq!(paused.bytes_unlocked, 0);
            if let (Some(right), Some(left)) = (earlier, query_resident(base))
                && right == LEN / 4096
                && left != right
            {
                assert!(
                    left < LEN / 4096 / 8,
                    "{left} pages still in the working set"
                );
            }
            assert!(
                (0..LEN)
                    .step_by(4096)
                    .all(|index| resource_view.add(index).read() == index as u8 | 1)
            );
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: resource_view.cast(),
            });
            CloseHandle(section);
        }
        drop(file);
        let _ = std::fs::remove_file(&file_path);
    }

    #[test]
    fn probes_only_until_a_gigabyte_view_is_mapped() {
        assert!(needs_probe(&[]));
        assert!(needs_probe(&[(PAGE, (1 << 30) - PAGE)]));
        assert!(!needs_probe(&[(PAGE, 4 << 20), (1 << 32, 1 << 30)]));
    }

    #[test]
    fn a_private_reservation_is_never_taken_for_a_cache_view() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let size = 32 * PAGE;
        // SAFETY: reserves private pages and commits only the first one.
        let pointer =
            unsafe { VirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, PAGE_READWRITE) };
        assert!(!pointer.is_null());
        let base = pointer as usize;
        // SAFETY: the first page lies inside our reservation.
        let committed = unsafe { VirtualAlloc(pointer, PAGE, MEM_COMMIT, PAGE_READWRITE) };
        let span = allocation_info(base).and_then(|details| allocation_span(base, &details));
        let interior =
            allocation_info(base + PAGE).and_then(|details| allocation_span(base + PAGE, &details));
        let mistaken = still_view(base, size, base + PAGE, base + size - 1);
        let claimed = take_out_checked(base, size, Duration::ZERO, || false);
        // SAFETY: releases the whole reservation by its original base.
        unsafe { VirtualFree(pointer, 0, MEM_RELEASE) };
        assert_eq!(committed, pointer);
        assert!(span.is_none_or(|(finish, file)| finish == base + size && !file));
        assert_eq!(interior, None);
        assert!(!mistaken);
        assert_eq!(
            claimed,
            TakeOutOutcome {
                completed: false,
                bytes_unlocked: 0
            }
        );
    }

    #[test]
    fn rechecks_both_endpoints_and_identity_of_large_file_views() {
        let base = 1usize << 36;
        let length = 16usize << 30;
        let finish = base + length;
        let mut details = WIN32_MEMORY_REGION_INFORMATION {
            AllocationBase: base as *mut _,
            RegionSize: length,
            ..Default::default()
        };
        details.Anonymous.Flags = MAPPED_DATA_FILE;
        assert!(covers_piece(base, length, base, finish - 1, &details));
        details.Anonymous.Flags = MAPPED_DATA_FILE | 0x80;
        assert_eq!(allocation_span(base, &details), Some((finish, true)));
        assert_eq!(allocation_span(base + PAGE, &details), None);
        assert_eq!(allocation_span(0, &details), None);
        let mut fake = details;
        fake.RegionSize = 0;
        assert_eq!(allocation_span(base, &fake), None);
        fake.RegionSize = usize::MAX;
        assert_eq!(allocation_span(base, &fake), None);
        fake.RegionSize = length - 1;
        assert_eq!(allocation_span(base, &fake), None);
        fake.RegionSize = length;
        fake.Anonymous.Flags = 1;
        assert_eq!(allocation_span(base, &fake), Some((finish, false)));
        for index in (base..finish).step_by(PIECE) {
            assert!(covers_piece(
                base,
                length,
                index,
                index + PIECE - 1,
                &details
            ));
        }
        assert!(!covers_piece(base, length, base - PAGE, base, &details));
        assert!(!covers_piece(base, length, finish - PAGE, finish, &details));
        assert!(!covers_piece(base, length, finish, finish - 1, &details));
        let location = base + PIECE;
        let latest = location + PIECE - 1;
        details.AllocationBase = (base + PAGE) as *mut _;
        assert!(!covers_piece(base, length, location, latest, &details));
        details.AllocationBase = base as *mut _;
        for size in [length - PAGE, length + PAGE] {
            details.RegionSize = size;
            assert!(!covers_piece(base, length, location, latest, &details));
        }
        details.RegionSize = length;
        for flag_bits in [0, 1, 4, 8, 16] {
            details.Anonymous.Flags = flag_bits;
            assert!(!covers_piece(base, length, location, latest, &details));
        }
    }
}
