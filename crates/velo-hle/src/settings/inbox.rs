//! Opt-in 1-boot live settings cycler (`VELO_SETTINGS_INBOX`).
//!
//! When `VELO_SETTINGS_INBOX` is unset or empty:
//! - [`start`] is a `OnceLock` no-op (zero threads, zero allocations).
//! - [`poll_present`] exits after a single relaxed `AtomicBool` load.
//! - `VELO_SETTINGS_INBOX` intentionally does **not** trigger `bench_mode()`, so live
//!   settings and launcher/guardrail checks execute the real `OverlaySettings` paths.
//!
//! When `VELO_SETTINGS_INBOX=<path>` is non-empty:
//! - A background thread (`velo-settings-inbox`) polls `<path>` every 100 ms, reads its
//!   UTF-8 text, removes `<path>` immediately (retrying transient Windows sharing
//!   violations), parses directives and `key = value` lines, and enqueues the batch onto
//!   an internal mailbox.
//! - On the engine/present thread ([`poll_present`]), each batch is applied safely through
//!   `OverlaySettings` / `State` / `velo_gpu::hot_swap` without writing `velo.toml` unless
//!   `@persist = true`.
//! - If any key triggered a reset (`When::FrameReset` or reset-bearing `diag.*`),
//!   [`poll_present`] waits across subsequent presents (at least 2 presents, up to
//!   `@settle_timeout_ms`, default 6000 ms) for reset/upscaler/FG/raw settle before
//!   atomically writing `<path>.done.tmp` -> `<path>.done` (`velo.settings_inbox.v1` JSON)
//!   and updating [`last_inbox_seq`].

use super::Pick;
use super::QUEUED;
use super::audit;
use super::dof_enabled;
use super::frame_generation_needs_streamline_restart;
use super::frame_generator_awaits_restart;
use super::rain_fix_enabled;
use super::set_dof_enabled;
use super::set_rain_fix_enabled;
use crate::achievements;
use crate::modules::gameinput;
use std::cell::OnceCell;
use std::collections::VecDeque;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::fs::File;
use std::io;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};
use velo_game::prompts::hook;
use velo_gpu::frame;
use velo_gpu::overlay::ingame;
use velo_gpu::overlay::panels;
use velo_gpu::overlay::perf;
use velo_gpu::overlay::perf::Size;
use velo_gpu::overlay::perf::Style;
use velo_gpu::sharpen;
use velo_gpu::tonemap;
use velo_ingame_ui::host::LockReason;

use velo_game::settings::When as EngineWhen;
use velo_gpu::dlss;
use velo_gpu::hot_swap::{self, LiveProbe};
use velo_gpu::mv_flicker;
use velo_gpu::rrdecode;
use velo_gpu::rrhit;
use velo_gpu::rrraw::state as rrraw;
use velo_gpu::sampler;
use velo_ingame_ui::SettingId as UiSettingId;
use velo_ingame_ui::settings::value as ui_value;
use velo_settings_core::presets::{BUILTIN_PRESETS, apply_preset};
use velo_settings_core::registry::{
    BlockKind, Kind, RAW_BLOCK_REGISTRY, REGISTRY, RawBlockDef, SettingDef, SettingId as CoreId,
    When as CoreWhen,
};
use velo_settings_core::toml::{VeloValue, parse_tolerant_bool};

use super::overlay;
use super::{State, state, store, velo_config};
use crate::modules::gameinput::mouse;

pub const SCHEMA: &str = "velo.settings_inbox.v1";
pub const ENV_VAR: &str = "VELO_SETTINGS_INBOX";

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const DEFAULT_SETTLE_TIMEOUT_MS: u64 = 6_000;
const MIN_SETTLE_PRESENTS: u64 = 2;
const MAX_INBOX_BYTES: u64 = 256 * 1024;
const IO_RETRY_ATTEMPTS: usize = 10;
const IO_RETRY_DELAY: Duration = Duration::from_millis(10);

static INBOX_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static STARTED: Once = Once::new();
static LAST_INBOX_SEQ: AtomicU64 = AtomicU64::new(0);
static PRESENT_COUNT: AtomicU64 = AtomicU64::new(0);
static MAILBOX: OnceLock<Mutex<VecDeque<ParsedBatch>>> = OnceLock::new();
static CONTROLLER: OnceLock<Mutex<Controller>> = OnceLock::new();

fn inbox_path() -> Option<&'static Path> {
    INBOX_PATH
        .get_or_init(|| {
            env::var_os("VELO_SETTINGS_INBOX")
                .filter(|item| !item.is_empty())
                .map(PathBuf::from)
        })
        .as_deref()
}

fn mailbox() -> &'static Mutex<VecDeque<ParsedBatch>> {
    MAILBOX.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn controller() -> &'static Mutex<Controller> {
    CONTROLLER.get_or_init(|| Mutex::new(Controller::new()))
}

/// Last inbox batch sequence number settled and written to `.done` (`0` if none yet).
pub fn last_inbox_seq() -> u64 {
    LAST_INBOX_SEQ.load(Ordering::Relaxed)
}

/// Returns `<path>.done` for an inbox path `<path>`.
pub fn done_path_for(file_path: &Path) -> PathBuf {
    let mut os_string = file_path.as_os_str().to_os_string();
    os_string.push(".done");
    PathBuf::from(os_string)
}

/// Alias for [`done_path_for`] (keeps `dd205c6` callers compatible).
pub fn done_path(file_path: &Path) -> PathBuf {
    done_path_for(file_path)
}

fn done_tmp_path_for(file_path: &Path) -> PathBuf {
    let mut os_string = file_path.as_os_str().to_os_string();
    os_string.push(".done.tmp");
    PathBuf::from(os_string)
}

fn processing_path_for(file_path: &Path) -> PathBuf {
    let mut os_string = file_path.as_os_str().to_os_string();
    os_string.push(".processing");
    PathBuf::from(os_string)
}

/// Starts the background `velo-settings-inbox` polling thread if `VELO_SETTINGS_INBOX`
/// is set and non-empty. Completely zero-cost no-op when unset.
pub fn start() {
    let Some(path) = inbox_path() else {
        return;
    };
    STARTED.call_once(|| {
        STOP.store(false, Ordering::Release);
        ENABLED.store(true, Ordering::Release);
        hot_swap::set_inbox_enabled(true);
        let poll_path = path.to_path_buf();
        if let Err(err) = Builder::new()
            .name("velo-settings-inbox".to_owned())
            .spawn(move || poll_loop(poll_path))
        {
            tracing::warn!(error = %err, "settings_inbox: failed to spawn polling thread");
            ENABLED.store(false, Ordering::Release);
            hot_swap::set_inbox_enabled(false);
        } else {
            tracing::info!(path = %path.display(), "settings_inbox: polling thread started");
        }
    });
}

/// Alias for [`start`] called from `settings::load()`. Idempotent via `STARTED: Once`.
pub fn start_if_configured() {
    start();
}

/// Signals the background inbox polling thread to exit cleanly on shutdown.
pub fn stop() {
    STOP.store(true, Ordering::Release);
}

/// Called once per present on the engine/present thread.
/// Zero-overhead single relaxed atomic check when `VELO_SETTINGS_INBOX` is unset.
#[inline]
pub fn poll_present() {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let Some(file_path) = inbox_path() else {
        return;
    };
    let present_sequence = PRESENT_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    let audit_dirty = {
        let mut control = controller()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut lock_guard = state();
        control.poll_present_with(
            file_path,
            present_sequence,
            Instant::now(),
            LiveProbe::now(),
            lock_guard.as_mut(),
            || {
                mailbox()
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .pop_front()
            },
        )
    };
    if audit_dirty {
        audit::changed();
    }
}

fn poll_loop(file_path: PathBuf) {
    while !STOP.load(Ordering::Acquire) {
        if let Some(batch) = try_consume_file(&file_path) {
            mailbox()
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push_back(batch);
        }
        thread::sleep(POLL_INTERVAL);
    }
}

enum ClaimError {
    NotFound,
    Io(io::Error),
}

fn claim_file_with_retry(source: &Path, target: &Path) -> Result<(), ClaimError> {
    for attempt in 0..IO_RETRY_ATTEMPTS {
        match replace_file(source, target) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(ClaimError::NotFound),
            Err(error) if is_transient_io_err(&error) && attempt + 1 < IO_RETRY_ATTEMPTS => {
                thread::sleep(IO_RETRY_DELAY);
            }
            Err(error) => return Err(ClaimError::Io(error)),
        }
    }
    Err(ClaimError::Io(io::Error::new(
        ErrorKind::PermissionDenied,
        "sharing violation claiming inbox file",
    )))
}

fn try_consume_file(path: &Path) -> Option<ParsedBatch> {
    let processing = processing_path_for(path);
    match claim_file_with_retry(path, &processing) {
        Ok(()) => {}
        Err(ClaimError::NotFound) => return None,
        Err(ClaimError::Io(err)) => {
            tracing::debug!(path = %path.display(), error = %err, "settings_inbox: transient claim error");
            return None;
        }
    }
    let raw_value = match read_capped_with_retry(&processing, MAX_INBOX_BYTES) {
        Ok(raw_bytes) => raw_bytes,
        Err(ReadError::NotFound) => return None,
        Err(ReadError::TooLarge) => {
            if let Err(err) = remove_file_with_retry(&processing) {
                tracing::warn!(path = %processing.display(), error = %err, "settings_inbox: failed to remove oversized processing file");
            }
            return Some(ParsedBatch::file_error(format!(
                "inbox file exceeds {MAX_INBOX_BYTES} byte limit"
            )));
        }
        Err(ReadError::Io(err)) => {
            tracing::warn!(path = %processing.display(), error = %err, "settings_inbox: failed to read claimed inbox file");
            if let Err(rm_err) = remove_file_with_retry(&processing) {
                tracing::warn!(path = %processing.display(), error = %rm_err, "settings_inbox: failed to remove unreadable processing file");
            }
            return Some(ParsedBatch::file_error(format!(
                "failed to read inbox file: {err}"
            )));
        }
    };
    if let Err(err) = remove_file_with_retry(&processing) {
        tracing::warn!(path = %processing.display(), error = %err, "settings_inbox: failed to remove processing file");
    }
    match String::from_utf8(raw_value) {
        Ok(contents) => Some(parse_batch(&contents)),
        Err(err) => Some(ParsedBatch::file_error(format!(
            "inbox file is not valid UTF-8: {err}"
        ))),
    }
}

enum ReadError {
    NotFound,
    TooLarge,
    Io(io::Error),
}

fn is_transient_io_err(err: &io::Error) -> bool {
    matches!(err.kind(), ErrorKind::PermissionDenied)
        || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

fn read_capped_with_retry(file_path: &Path, limit: u64) -> Result<Vec<u8>, ReadError> {
    for attempt in 0..IO_RETRY_ATTEMPTS {
        match File::open(file_path) {
            Ok(file) => {
                let mut buffer = Vec::new();
                match file.take(limit + 1).read_to_end(&mut buffer) {
                    Ok(_) => {
                        if buffer.len() as u64 > limit {
                            return Err(ReadError::TooLarge);
                        }
                        return Ok(buffer);
                    }
                    Err(error)
                        if is_transient_io_err(&error) && attempt + 1 < IO_RETRY_ATTEMPTS =>
                    {
                        thread::sleep(IO_RETRY_DELAY);
                    }
                    Err(error) => return Err(ReadError::Io(error)),
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(ReadError::NotFound),
            Err(error) if is_transient_io_err(&error) && attempt + 1 < IO_RETRY_ATTEMPTS => {
                thread::sleep(IO_RETRY_DELAY);
            }
            Err(error) => return Err(ReadError::Io(error)),
        }
    }
    Err(ReadError::Io(io::Error::new(
        ErrorKind::PermissionDenied,
        "sharing violation reading inbox file",
    )))
}

fn remove_file_with_retry(file_path: &Path) -> io::Result<()> {
    for attempt in 0..IO_RETRY_ATTEMPTS {
        match fs::remove_file(file_path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) if is_transient_io_err(&error) && attempt + 1 < IO_RETRY_ATTEMPTS => {
                thread::sleep(IO_RETRY_DELAY);
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        ErrorKind::PermissionDenied,
        "exhausted retries removing inbox file",
    ))
}

fn write_done_atomic(inbox_path: &Path, json: &str) -> io::Result<()> {
    let scratch = done_tmp_path_for(inbox_path);
    let target = done_path_for(inbox_path);
    fs::write(&scratch, json.as_bytes())?;
    for attempt in 0..IO_RETRY_ATTEMPTS {
        match replace_file(&scratch, &target) {
            Ok(()) => return Ok(()),
            Err(error) if is_transient_io_err(&error) && attempt + 1 < IO_RETRY_ATTEMPTS => {
                thread::sleep(IO_RETRY_DELAY);
            }
            Err(error) => return Err(error),
        }
    }
    replace_file(&scratch, &target)
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(src: *const u16, dst: *const u16, flags: u32) -> i32;
    }
    let source_w: Vec<u16> = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let target_w: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: NUL-terminated UTF-16 paths valid for the duration of MoveFileExW.
    let succeeded = unsafe {
        MoveFileExW(
            source_w.as_ptr(),
            target_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING,
        )
    };
    if succeeded != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

// ---------------------------------------------------------------------------
// Parsing & key resolution
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedEntry {
    pub raw_key: String,
    pub requested: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ParsedBatch {
    pub seq: Option<u64>,
    pub persist: bool,
    pub settle_timeout_ms: u64,
    pub entries: Vec<ParsedEntry>,
    pub pre_errors: Vec<SettingResult>,
}

impl ParsedBatch {
    fn file_error(notice: String) -> Self {
        Self {
            seq: None,
            persist: false,
            settle_timeout_ms: DEFAULT_SETTLE_TIMEOUT_MS,
            entries: Vec::new(),
            pre_errors: vec![SettingResult::bad("@file", "", notice)],
        }
    }
}

fn strip_matching_quotes(contents: &str) -> &str {
    let trimmed = contents.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

/// Parses an inbox payload into directives (`@seq`, `@persist`, `@settle_timeout_ms`)
/// and `key = value` entries. Blank lines and `#` comment lines are ignored.
pub(crate) fn parse_batch(contents: &str) -> ParsedBatch {
    let contents = contents.strip_prefix('\u{FEFF}').unwrap_or(contents);
    let mut batch = ParsedBatch {
        seq: None,
        persist: false,
        settle_timeout_ms: DEFAULT_SETTLE_TIMEOUT_MS,
        entries: Vec::new(),
        pre_errors: Vec::new(),
    };

    for raw_line in contents.lines() {
        let text_line = raw_line.trim();
        if text_line.is_empty() || text_line.starts_with('#') {
            continue;
        }
        let Some((lhs, rhs)) = text_line.split_once('=') else {
            batch.pre_errors.push(SettingResult::bad(
                text_line,
                "",
                "invalid syntax: expected 'key = value'",
            ));
            continue;
        };
        let lookup_key = lhs.trim();
        let value = strip_matching_quotes(rhs);
        if lookup_key.is_empty() {
            batch.pre_errors.push(SettingResult::bad(
                "",
                value,
                "invalid syntax: empty key before '='",
            ));
            continue;
        }
        if let Some(directive) = lookup_key.strip_prefix('@') {
            match directive.to_ascii_lowercase().as_str() {
                "seq" => match value.parse::<u64>() {
                    Ok(n) => batch.seq = Some(n),
                    Err(_) => batch.pre_errors.push(SettingResult::bad(
                        "@seq",
                        value,
                        format!("invalid @seq integer: {value:?}"),
                    )),
                },
                "persist" => match parse_tolerant_bool(value) {
                    Some(tolerant_bool) => batch.persist = tolerant_bool,
                    None => batch.pre_errors.push(SettingResult::bad(
                        "@persist",
                        value,
                        format!("invalid @persist boolean: {value:?} (expected true or false)"),
                    )),
                },
                "settle_timeout_ms" => match value.parse::<u64>() {
                    Ok(millis) => batch.settle_timeout_ms = millis,
                    Err(_) => batch.pre_errors.push(SettingResult::bad(
                        "@settle_timeout_ms",
                        value,
                        format!("invalid @settle_timeout_ms integer: {value:?}"),
                    )),
                },
                ascii_lowercase => batch.pre_errors.push(SettingResult::bad(
                    format!("@{ascii_lowercase}"),
                    value,
                    format!("unknown directive '@{ascii_lowercase}'"),
                )),
            }
            continue;
        }
        batch.entries.push(ParsedEntry {
            raw_key: lookup_key.to_owned(),
            requested: value.to_owned(),
        });
    }

    batch
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DiagKey {
    RrPreset,
    RrMask,
    RrHitDistance,
    RrHitFilter,
    RrRaw,
    RrRawKeep,
    RrRawGuides,
    RrRawSpecmv,
    MvFlicker,
}

impl DiagKey {
    #[cfg(test)]
    pub const ALL: [Self; 9] = [
        Self::RrPreset,
        Self::RrMask,
        Self::RrHitDistance,
        Self::RrHitFilter,
        Self::RrRaw,
        Self::RrRawKeep,
        Self::RrRawGuides,
        Self::RrRawSpecmv,
        Self::MvFlicker,
    ];

    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::RrPreset => "diag.rr_preset",
            Self::RrMask => "diag.rr_mask",
            Self::RrHitDistance => "diag.rr_hit_distance",
            Self::RrHitFilter => "diag.rr_hit_filter",
            Self::RrRaw => "diag.rr_raw",
            Self::RrRawKeep => "diag.rr_raw_keep",
            Self::RrRawGuides => "diag.rr_raw_guides",
            Self::RrRawSpecmv => "diag.rr_raw_specmv",
            Self::MvFlicker => "diag.mv_flicker",
        }
    }

    fn from_key(lookup_key: &str) -> Option<Self> {
        let lower = lookup_key.trim().to_ascii_lowercase();
        let short = lower.strip_prefix("diag.").unwrap_or(&lower);
        match short {
            "rr_preset" => Some(Self::RrPreset),
            "rr_mask" => Some(Self::RrMask),
            "rr_hit_distance" => Some(Self::RrHitDistance),
            "rr_hit_filter" => Some(Self::RrHitFilter),
            "rr_raw" => Some(Self::RrRaw),
            "rr_raw_keep" => Some(Self::RrRawKeep),
            "rr_raw_guides" => Some(Self::RrRawGuides),
            "rr_raw_specmv" => Some(Self::RrRawSpecmv),
            "mv_flicker" => Some(Self::MvFlicker),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ResolvedKey {
    Registry(&'static SettingDef),
    RawBlock(&'static RawBlockDef),
    Preset,
    Diag(DiagKey),
    Ambiguous,
    Unknown,
}

pub(crate) fn resolve_key(contents: &str) -> ResolvedKey {
    let trimmed = contents.trim();
    if trimmed.eq_ignore_ascii_case("graphics_preset") {
        return ResolvedKey::Preset;
    }
    if let Some((section, lookup_key)) = trimmed.split_once('.') {
        if section.eq_ignore_ascii_case("diag") {
            return DiagKey::from_key(trimmed).map_or(ResolvedKey::Unknown, ResolvedKey::Diag);
        }
        if section.eq_ignore_ascii_case("raw_block") {
            return RAW_BLOCK_REGISTRY
                .iter()
                .find(|raw_definition| raw_definition.key.eq_ignore_ascii_case(lookup_key))
                .map_or(ResolvedKey::Unknown, ResolvedKey::RawBlock);
        }
        return REGISTRY
            .iter()
            .find(|definition| {
                definition.section.eq_ignore_ascii_case(section)
                    && definition.key.eq_ignore_ascii_case(lookup_key)
            })
            .map_or(ResolvedKey::Unknown, ResolvedKey::Registry);
    }

    let diagnostics = DiagKey::from_key(trimmed);
    let mut located: Option<&'static SettingDef> = None;
    for definition in REGISTRY {
        if definition.key.eq_ignore_ascii_case(trimmed) {
            if located.is_some() || diagnostics.is_some() {
                return ResolvedKey::Ambiguous;
            }
            located = Some(definition);
        }
    }
    if let Some(this_diagnostics) = diagnostics {
        return ResolvedKey::Diag(this_diagnostics);
    }
    located.map_or(ResolvedKey::Unknown, ResolvedKey::Registry)
}

// ---------------------------------------------------------------------------
// Results & JSON serialization (`velo.settings_inbox.v1`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ApplyStatus {
    Now,
    Reset,
    Start,
    Bad,
}

impl ApplyStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Now => "now",
            Self::Reset => "reset",
            Self::Start => "start",
            Self::Bad => "bad",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SettingResult {
    pub key: String,
    pub requested: String,
    pub status: ApplyStatus,
    pub effective: Option<String>,
    pub error: Option<String>,
}

impl SettingResult {
    fn ok(
        lookup_key: impl Into<String>,
        requested: impl Into<String>,
        status: ApplyStatus,
        effective: Option<String>,
    ) -> Self {
        Self {
            key: lookup_key.into(),
            requested: requested.into(),
            status,
            effective,
            error: None,
        }
    }

    fn start(
        lookup_key: impl Into<String>,
        requested: impl Into<String>,
        effective: Option<String>,
    ) -> Self {
        Self {
            key: lookup_key.into(),
            requested: requested.into(),
            status: ApplyStatus::Start,
            effective,
            error: None,
        }
    }

    fn bad(
        lookup_key: impl Into<String>,
        requested: impl Into<String>,
        error: impl Into<String>,
    ) -> Self {
        Self {
            key: lookup_key.into(),
            requested: requested.into(),
            status: ApplyStatus::Bad,
            effective: None,
            error: Some(error.into()),
        }
    }
}

fn push_json_str(contents: &mut String, this_text: &str) {
    contents.push('"');
    for character in this_text.chars() {
        match character {
            '"' => contents.push_str("\\\""),
            '\\' => contents.push_str("\\\\"),
            '\n' => contents.push_str("\\n"),
            '\r' => contents.push_str("\\r"),
            '\t' => contents.push_str("\\t"),
            this_character if (this_character as u32) < 0x20 => {
                let _ = write!(contents, "\\u{:04x}", this_character as u32);
            }
            this_character => contents.push(this_character),
        }
    }
    contents.push('"');
}

fn push_json_opt_str(contents: &mut String, this_text: Option<&str>) {
    match this_text {
        Some(this_this_text) => push_json_str(contents, this_this_text),
        None => contents.push_str("null"),
    }
}

pub(crate) fn format_done_json(
    sequence: u64,
    pid: u32,
    applied_millis: u64,
    reset_count: u64,
    settled: bool,
    results: &[SettingResult],
) -> String {
    let mut output = String::with_capacity(256 + results.len() * 96);
    output.push_str("{\n  \"schema\": ");
    push_json_str(&mut output, SCHEMA);
    let _ = write!(
        output,
        ",\n  \"seq\": {sequence},\n  \"pid\": {pid},\n  \"applied_ms\": {applied_millis},\n  \"reset_count\": {reset_count},\n  \"settled\": {},\n  \"results\": [",
        if settled { "true" } else { "false" }
    );
    for (index, result) in results.iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        output.push_str("\n    {\"key\": ");
        push_json_str(&mut output, &result.key);
        output.push_str(", \"requested\": ");
        push_json_str(&mut output, &result.requested);
        output.push_str(", \"status\": ");
        push_json_str(&mut output, result.status.as_str());
        output.push_str(", \"effective\": ");
        push_json_opt_str(&mut output, result.effective.as_deref());
        output.push_str(", \"error\": ");
        push_json_opt_str(&mut output, result.error.as_deref());
        output.push('}');
    }
    if !results.is_empty() {
        output.push_str("\n  ");
    }
    output.push_str("]\n}\n");
    output
}

// ---------------------------------------------------------------------------
// Settle state machine & controller
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ResetExpectations {
    any_reset: bool,
    expect_upscaler_reset: bool,
    expect_dlss_reset: bool,
    target_upscaler: Option<u32>,
    expected_fg: Option<u32>,
    expect_block_reset: bool,
    expected_raw: Option<rrraw::Request>,
}

struct PendingDone {
    seq: u64,
    started_at: Instant,
    settle_timeout: Duration,
    ready_present_seq: Option<u64>,
    required_reset_gen: u64,
    upscaler_switch_observed: bool,
    expect: ResetExpectations,
    results: Vec<SettingResult>,
}

struct DeferredBatch {
    batch: ParsedBatch,
    seq: u64,
    queued_at: Instant,
}

fn batch_requires_state(batch: &ParsedBatch) -> bool {
    batch
        .entries
        .iter()
        .any(|record| match resolve_key(&record.raw_key) {
            ResolvedKey::Registry(definition) => {
                if record.raw_key.trim().eq_ignore_ascii_case("preset")
                    && is_builtin_preset(&record.requested)
                {
                    return false;
                }
                let norm = normalize_registry_value(definition, &record.requested);
                definition.accepts(&norm) && definition.when != CoreWhen::Restart
            }
            ResolvedKey::Diag(_)
            | ResolvedKey::RawBlock(_)
            | ResolvedKey::Preset
            | ResolvedKey::Unknown
            | ResolvedKey::Ambiguous => false,
        })
}

struct Controller {
    next_auto_seq: u64,
    deferred: Option<DeferredBatch>,
    pending: Option<PendingDone>,
    unwritten_done: Option<String>,
}

impl Controller {
    fn new() -> Self {
        Self {
            next_auto_seq: 0,
            deferred: None,
            pending: None,
            unwritten_done: None,
        }
    }

    fn poll_present_with<F>(
        &mut self,
        path: &Path,
        present_sequence: u64,
        current_time: Instant,
        probe: LiveProbe,
        mut current_state: Option<&mut State>,
        mut next_batch: F,
    ) -> bool
    where
        F: FnMut() -> Option<ParsedBatch>,
    {
        if let Some(json) = self.unwritten_done.as_deref() {
            match write_done_atomic(path, json) {
                Ok(()) => self.unwritten_done = None,
                Err(err) => {
                    tracing::debug!(path = %path.display(), error = %err, "settings_inbox: retrying .done write");
                    return false;
                }
            }
        }

        if self.pending.is_some() {
            let had_pending = self.pending.is_some();
            self.advance_pending(path, present_sequence, current_time, probe);
            return had_pending && self.pending.is_none();
        }

        let (batch, seq, queued_at, timed_out_waiting_init) =
            if let Some(definition) = self.deferred.as_ref() {
                if current_state.is_some() {
                    let this_deferred = self.deferred.take().unwrap();
                    (
                        this_deferred.batch,
                        this_deferred.seq,
                        this_deferred.queued_at,
                        false,
                    )
                } else if current_time.saturating_duration_since(definition.queued_at)
                    >= Duration::from_millis(definition.batch.settle_timeout_ms)
                {
                    let this_deferred = self.deferred.take().unwrap();
                    (
                        this_deferred.batch,
                        this_deferred.seq,
                        this_deferred.queued_at,
                        true,
                    )
                } else {
                    return false;
                }
            } else {
                let Some(batch) = next_batch() else {
                    return false;
                };
                let seq = match batch.seq {
                    Some(sequence) => {
                        self.next_auto_seq = self.next_auto_seq.max(sequence);
                        sequence
                    }
                    None => {
                        self.next_auto_seq = self.next_auto_seq.saturating_add(1);
                        self.next_auto_seq
                    }
                };
                let needs_state = current_state.is_none() && batch_requires_state(&batch);
                if needs_state && batch.settle_timeout_ms > 0 {
                    self.deferred = Some(DeferredBatch {
                        batch,
                        seq,
                        queued_at: current_time,
                    });
                    return false;
                }
                (batch, seq, current_time, needs_state)
            };

        let (results, expect) = apply_batch(&batch, current_state.as_deref_mut());

        if !expect.any_reset {
            let applied_millis = current_time
                .saturating_duration_since(queued_at)
                .as_millis()
                .min(u128::from(u64::MAX)) as u64;
            let reset_count = dlss::reset_count();
            let settled = !timed_out_waiting_init;
            LAST_INBOX_SEQ.store(seq, Ordering::Release);
            let json = format_done_json(
                seq,
                process::id(),
                applied_millis,
                reset_count,
                settled,
                &results,
            );
            self.write_or_queue_done(path, json);
            return true;
        }

        let target_own = expect.target_upscaler.unwrap_or(probe.upscaler_mode) == dlss::OWN;
        let expect_dlss_reset = expect.expect_dlss_reset && !target_own;
        let required_reset_gen = if expect_dlss_reset {
            dlss::request_reset()
        } else {
            0
        };

        self.pending = Some(PendingDone {
            seq,
            started_at: current_time,
            settle_timeout: Duration::from_millis(batch.settle_timeout_ms),
            ready_present_seq: probe.world_live.then_some(present_sequence),
            required_reset_gen,
            upscaler_switch_observed: !expect.expect_upscaler_reset,
            expect: ResetExpectations {
                expect_dlss_reset,
                ..expect
            },
            results,
        });
        true
    }

    fn advance_pending(
        &mut self,
        file_path: &Path,
        present_sequence: u64,
        current_time: Instant,
        probe: LiveProbe,
    ) {
        let mut finished: Option<bool> = None;
        if let Some(waiting) = self.pending.as_mut() {
            let elapsed = current_time.saturating_duration_since(waiting.started_at);
            let timed_out = elapsed >= waiting.settle_timeout;

            if waiting.ready_present_seq.is_none() {
                if probe.world_live {
                    waiting.ready_present_seq = Some(present_sequence);
                } else if timed_out {
                    finished = Some(false);
                } else {
                    return;
                }
            }

            if finished.is_none() {
                let waited = present_sequence.saturating_sub(waiting.ready_present_seq.unwrap());
                let raw_check = check_raw_settled(waiting.expect.expected_raw, probe.raw);
                if let Err(rejected) = raw_check {
                    for result in &mut waiting.results {
                        if result.key.starts_with("diag.rr_raw")
                            && result.status == ApplyStatus::Reset
                        {
                            result.error = Some(rejected.clone());
                        }
                    }
                    finished = Some(false);
                } else if waited >= MIN_SETTLE_PRESENTS {
                    if !probe.live_gpu {
                        let block_settled =
                            !waiting.expect.expect_block_reset || !QUEUED.load(Ordering::Acquire);
                        if raw_check == Ok(true) && block_settled {
                            finished = Some(true);
                        } else if timed_out {
                            finished = Some(false);
                        }
                    } else {
                        let upscaler_settled = !waiting.expect.expect_upscaler_reset
                            || !probe.dlss_live
                            || !probe.has_pending_reset;
                        if upscaler_settled && !waiting.upscaler_switch_observed {
                            waiting.upscaler_switch_observed = true;
                            waiting.required_reset_gen =
                                waiting.required_reset_gen.max(probe.reset_req_gen);
                        }
                        let reset_settled = !waiting.expect.expect_dlss_reset
                            || probe.upscaler_mode == dlss::OWN
                            || probe.evaluated_count == 0
                            || (waiting.upscaler_switch_observed
                                && probe.reset_done_gen >= waiting.required_reset_gen);
                        let fg_settled = waiting
                            .expect
                            .expected_fg
                            .is_none_or(|expected| probe.fg_generated == expected);
                        let block_settled =
                            !waiting.expect.expect_block_reset || !QUEUED.load(Ordering::Acquire);
                        if upscaler_settled
                            && reset_settled
                            && fg_settled
                            && block_settled
                            && raw_check == Ok(true)
                        {
                            finished = Some(true);
                        } else if timed_out {
                            finished = Some(false);
                        }
                    }
                } else if timed_out {
                    finished = Some(false);
                }
            }
        }

        let Some(settled) = finished else {
            return;
        };
        let Some(mut waiting) = self.pending.take() else {
            return;
        };
        refresh_post_settle_effective(&mut waiting.results, probe);
        let applied_millis = current_time
            .saturating_duration_since(waiting.started_at)
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        let reset_count = dlss::reset_count();
        LAST_INBOX_SEQ.store(waiting.seq, Ordering::Release);
        let json = format_done_json(
            waiting.seq,
            process::id(),
            applied_millis,
            reset_count,
            settled,
            &waiting.results,
        );
        self.write_or_queue_done(file_path, json);
    }

    fn write_or_queue_done(&mut self, path: &Path, json: String) {
        if let Err(err) = write_done_atomic(path, &json) {
            tracing::warn!(path = %path.display(), error = %err, "settings_inbox: deferring .done write");
            self.unwritten_done = Some(json);
        }
    }
}

fn check_raw_settled(request: Option<rrraw::Request>, probe: rrraw::Probe) -> Result<bool, String> {
    let Some(request) = request else {
        return Ok(true);
    };
    if let (Some(requested), Some((rejected, reason))) = (request.keep, probe.keep_refused)
        && requested == rejected
    {
        return Err(format!("rr_raw_keep {requested:03x} refused: {reason}"));
    }
    Ok(request
        .wanted
        .is_none_or(|expected| probe.settled(expected))
        && request.keep.is_none_or(|keep| probe.knobs.keep == keep)
        && request
            .guides
            .is_none_or(|guides| probe.knobs.guides == guides)
        && request
            .specmv
            .is_none_or(|specmv| probe.knobs.specmv == specmv))
}

fn refresh_post_settle_effective(results: &mut [SettingResult], probe: LiveProbe) {
    for result in results {
        if result.status != ApplyStatus::Reset {
            continue;
        }
        match result.key.as_str() {
            "diag.rr_raw" => {
                result.effective = Some(if probe.raw.engaged { "1" } else { "0" }.to_owned());
            }
            "diag.rr_raw_keep" => {
                result.effective = Some(format!("{:03x}", probe.raw.knobs.keep));
            }
            "diag.rr_raw_guides" => {
                result.effective = Some(
                    if probe.raw.knobs.guides {
                        "surfaces"
                    } else {
                        "none"
                    }
                    .to_owned(),
                );
            }
            "diag.rr_raw_specmv" => {
                result.effective = Some(if probe.raw.knobs.specmv { "1" } else { "0" }.to_owned());
            }
            "diag.rr_preset" => {
                result.effective = Some(dlss::effective_rr_preset().to_owned());
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Batch application across all 104 REGISTRY settings + 8 diag.* keys
// ---------------------------------------------------------------------------

fn apply_batch(
    batch: &ParsedBatch,
    mut current_state: Option<&mut State>,
) -> (Vec<SettingResult>, ResetExpectations) {
    let mut results = batch.pre_errors.clone();
    let mut expect = ResetExpectations::default();

    // Collect diag.rr_raw* requests so multiple raw lines stage atomically together.
    let mut raw_request = rrraw::Request::default();
    let mut raw_result_indices: Vec<(usize, DiagKey)> = Vec::new();

    for record in &batch.entries {
        match resolve_key(&record.raw_key) {
            ResolvedKey::Unknown => {
                results.push(SettingResult::bad(
                    &record.raw_key,
                    &record.requested,
                    format!("unknown setting: {}", record.raw_key),
                ));
            }
            ResolvedKey::Ambiguous => {
                results.push(SettingResult::bad(
                    &record.raw_key,
                    &record.requested,
                    format!(
                        "ambiguous short setting key: {} (use section.key)",
                        record.raw_key
                    ),
                ));
            }
            ResolvedKey::Diag(diagnostics) => match diagnostics {
                DiagKey::RrRaw
                | DiagKey::RrRawKeep
                | DiagKey::RrRawGuides
                | DiagKey::RrRawSpecmv => {
                    match parse_diag_raw_field(diagnostics, &record.requested, &mut raw_request) {
                        Ok(()) => {
                            let index = results.len();
                            results.push(SettingResult::ok(
                                diagnostics.canonical_name(),
                                &record.requested,
                                ApplyStatus::Reset,
                                None,
                            ));
                            raw_result_indices.push((index, diagnostics));
                        }
                        Err(err) => results.push(SettingResult::bad(
                            diagnostics.canonical_name(),
                            &record.requested,
                            err,
                        )),
                    }
                }
                _ => {
                    let resource = apply_diag_non_raw(diagnostics, &record.requested, &mut expect);
                    results.push(resource);
                }
            },
            ResolvedKey::Preset => {
                let resource = apply_preset_command(
                    &record.requested,
                    batch.persist,
                    current_state.as_deref_mut(),
                );
                results.push(resource);
            }
            ResolvedKey::RawBlock(raw_definition) => {
                let resource = apply_raw_block_setting(
                    raw_definition,
                    &record.requested,
                    batch.persist,
                    current_state.as_deref_mut(),
                );
                results.push(resource);
            }
            ResolvedKey::Registry(definition) => {
                if record.raw_key.trim().eq_ignore_ascii_case("preset")
                    && is_builtin_preset(&record.requested)
                {
                    let resource = apply_preset_command(
                        &record.requested,
                        batch.persist,
                        current_state.as_deref_mut(),
                    );
                    results.push(resource);
                } else if definition.id == CoreId::GraphicsPreset
                    && is_builtin_preset(&record.requested)
                {
                    let mut resource = apply_preset_command(
                        &record.requested,
                        batch.persist,
                        current_state.as_deref_mut(),
                    );
                    resource.key = canonical_key(definition);
                    results.push(resource);
                } else {
                    let resource = apply_registry_setting(
                        definition,
                        &record.requested,
                        batch.persist,
                        current_state.as_deref_mut(),
                        &mut expect,
                    );
                    results.push(resource);
                }
            }
        }
    }

    if !raw_result_indices.is_empty() {
        match rrraw::stage(raw_request) {
            Ok(()) => {
                expect.any_reset = true;
                expect.expected_raw = Some(raw_request);
                let probe = rrraw::probe();
                for (index, diagnostics) in raw_result_indices {
                    results[index].effective = Some(match diagnostics {
                        DiagKey::RrRaw => if probe.engaged { "1" } else { "0" }.to_owned(),
                        DiagKey::RrRawKeep => format!("{:03x}", probe.knobs.keep),
                        DiagKey::RrRawGuides => if probe.knobs.guides {
                            "surfaces"
                        } else {
                            "none"
                        }
                        .to_owned(),
                        DiagKey::RrRawSpecmv => {
                            if probe.knobs.specmv { "1" } else { "0" }.to_owned()
                        }
                        _ => unreachable!(),
                    });
                }
            }
            Err(refusal) => {
                let notice = hot_swap::raw_refusal_message(refusal).to_owned();
                for (index, _) in raw_result_indices {
                    results[index].status = ApplyStatus::Bad;
                    results[index].effective = None;
                    results[index].error = Some(notice.clone());
                }
            }
        }
    }

    (results, expect)
}

fn parse_diag_raw_field(
    diagnostics: DiagKey,
    contents: &str,
    request: &mut rrraw::Request,
) -> Result<(), String> {
    match diagnostics {
        DiagKey::RrRaw => {
            let ok_or_else_result = rrraw::parse_switch(contents)
                .or_else(|| parse_tolerant_bool(contents))
                .ok_or_else(|| {
                    format!("invalid diag.rr_raw: {contents:?} (expected 0/1/off/on)")
                })?;
            request.wanted = Some(ok_or_else_result);
            Ok(())
        }
        DiagKey::RrRawKeep => {
            let bit_mask = rrraw::parse_keep(contents).map_err(|reason| {
                format!(
                    "invalid diag.rr_raw_keep: {contents:?} ({reason}; nonzero hex mask up to 12 bits)"
                )
            })?;
            request.keep = Some(bit_mask);
            Ok(())
        }
        DiagKey::RrRawGuides => {
            let guides = rrraw::parse_guides(contents).ok_or_else(|| {
                format!("invalid diag.rr_raw_guides: {contents:?} (expected surfaces or none)")
            })?;
            request.guides = Some(guides);
            Ok(())
        }
        DiagKey::RrRawSpecmv => {
            let ok_or_else_result = rrraw::parse_switch(contents)
                .or_else(|| parse_tolerant_bool(contents))
                .ok_or_else(|| {
                    format!("invalid diag.rr_raw_specmv: {contents:?} (expected 0/1/off/on)")
                })?;
            request.specmv = Some(ok_or_else_result);
            Ok(())
        }
        _ => unreachable!(),
    }
}

fn apply_diag_non_raw(
    diagnostics: DiagKey,
    contents: &str,
    expect: &mut ResetExpectations,
) -> SettingResult {
    let lookup_key = diagnostics.canonical_name();
    match diagnostics {
        DiagKey::RrPreset => match hot_swap::parse_rr_preset(contents) {
            Ok(preset) => {
                dlss::ask_rr_preset(Some(preset));
                expect.any_reset = true;
                expect.expect_upscaler_reset = true;
                expect.expect_dlss_reset = true;
                SettingResult::ok(
                    lookup_key,
                    contents,
                    ApplyStatus::Reset,
                    Some(dlss::effective_rr_preset().to_owned()),
                )
            }
            Err(error) => SettingResult::bad(lookup_key, contents, error),
        },
        DiagKey::RrMask => match hot_swap::parse_rr_mask(contents) {
            Ok(bit_mask) => {
                dlss::set_rr_mask_mode(bit_mask);
                SettingResult::ok(
                    lookup_key,
                    contents,
                    ApplyStatus::Now,
                    Some(dlss::rr_mask_mode_name(dlss::rr_mask_mode()).to_owned()),
                )
            }
            Err(error) => SettingResult::bad(lookup_key, contents, error),
        },
        DiagKey::RrHitDistance => match parse_tolerant_bool(contents) {
            Some(tolerant_bool) => {
                rrhit::set_hit_distance_enabled(tolerant_bool);
                SettingResult::ok(
                    lookup_key,
                    contents,
                    ApplyStatus::Now,
                    Some(
                        if rrhit::hit_distance_enabled() {
                            "on"
                        } else {
                            "off"
                        }
                        .to_owned(),
                    ),
                )
            }
            None => SettingResult::bad(
                lookup_key,
                contents,
                format!("invalid diag.rr_hit_distance: {contents:?} (expected bool)"),
            ),
        },
        DiagKey::RrHitFilter => match hot_swap::parse_hit_filter(contents) {
            Ok(filter) => {
                rrdecode::set_hit_filter(filter);
                SettingResult::ok(
                    lookup_key,
                    contents,
                    ApplyStatus::Now,
                    Some(rrdecode::hit_filter_name(rrdecode::hit_filter()).to_owned()),
                )
            }
            Err(error) => SettingResult::bad(lookup_key, contents, error),
        },
        DiagKey::MvFlicker => match mv_flicker::parse_mode(contents) {
            Some(chosen_mode) => {
                mv_flicker::set_mode(chosen_mode);
                SettingResult::ok(
                    lookup_key,
                    contents,
                    ApplyStatus::Now,
                    Some(mv_flicker::mode_name(mv_flicker::mode()).to_owned()),
                )
            }
            None => SettingResult::bad(
                lookup_key,
                contents,
                format!("invalid diag.mv_flicker: {contents:?} (expected 0/1/2/off/on/verbose)"),
            ),
        },
        _ => unreachable!(),
    }
}

fn canonical_key(definition: &SettingDef) -> String {
    format!("{}.{}", definition.section, definition.key)
}

/// Normalizes accepted aliases (e.g. `performance` -> `perf`, `compact` -> `mini`,
/// `game` -> `vanilla`, `unlimited` -> `0`, `display` -> `0`) to the canonical
/// `velo-settings-core::REGISTRY` token before calling `def.accepts(...)`.
fn normalize_registry_value(definition: &SettingDef, contents: &str) -> String {
    let trim_result = contents.trim();
    match definition.id {
        CoreId::UpscalerMode => match trim_result.to_ascii_lowercase().as_str() {
            "performance" => "perf".to_owned(),
            "ultra performance" | "ultra_performance" | "ultra_perf" => "ultra-perf".to_owned(),
            "ultra quality" | "ultra_quality" => "ultra-quality".to_owned(),
            "dlaa" => "native".to_owned(),
            ascii_lowercase => ascii_lowercase.to_owned(),
        },
        CoreId::RrMode => match trim_result.to_ascii_lowercase().as_str() {
            "performance" => "perf".to_owned(),
            "ultra performance" | "ultra_performance" | "ultra_perf" => "ultra-perf".to_owned(),
            "ultra quality" | "ultra_quality" => "ultra-quality".to_owned(),
            "dlaa" => "native".to_owned(),
            "auto" => "default".to_owned(),
            ascii_lowercase => ascii_lowercase.to_owned(),
        },
        CoreId::HdrTonemap if trim_result.eq_ignore_ascii_case("game") => "vanilla".to_owned(),
        CoreId::PerfOverlay => match trim_result.to_ascii_lowercase().as_str() {
            "compact" | "small" => "mini".to_owned(),
            "expanded" => "medium".to_owned(),
            ascii_lowercase => ascii_lowercase.to_owned(),
        },
        CoreId::FrameRate if trim_result.eq_ignore_ascii_case("unlimited") => "0".to_owned(),
        CoreId::HdrPeakNits if trim_result.eq_ignore_ascii_case("display") => "0".to_owned(),
        CoreId::Sharpening if trim_result.eq_ignore_ascii_case("off") => "0".to_owned(),
        _ => trim_result.to_owned(),
    }
}

fn apply_registry_setting(
    definition: &'static SettingDef,
    contents: &str,
    persist: bool,
    current_state: Option<&mut State>,
    expect: &mut ResetExpectations,
) -> SettingResult {
    let lookup_key = canonical_key(definition);
    let normalized = normalize_registry_value(definition, contents);

    if !definition.accepts(&normalized) {
        return SettingResult::bad(
            lookup_key,
            contents,
            format!(
                "invalid value {contents:?} for {}.{}",
                definition.section, definition.key
            ),
        );
    }

    // All 59 When::Restart settings (including graphics.rr_raw) are recognized and reported as
    // "start". With @persist = false (the default), nothing on disk is touched. With @persist = true,
    // persist atomically to velo.toml through the unified canonical document path.
    if definition.when == CoreWhen::Restart {
        if !persist {
            return SettingResult::start(lookup_key, contents, None);
        }
        let Some(velo_value) = typed_registry_value(definition, &normalized) else {
            return SettingResult::bad(
                lookup_key,
                contents,
                format!(
                    "invalid value {contents:?} for {}.{}",
                    definition.section, definition.key
                ),
            );
        };
        if let Err(error) = persist_canonical_entry(
            current_state,
            definition.section,
            definition.key,
            Some(velo_value),
        ) {
            return SettingResult::bad(lookup_key, contents, error);
        }
        return SettingResult::start(lookup_key, contents, Some(normalized));
    }

    let Some(this_state) = current_state else {
        return SettingResult::bad(lookup_key, contents, "settings state is not initialized");
    };

    apply_live_or_reset_setting(
        this_state,
        definition,
        &lookup_key,
        contents,
        &normalized,
        persist,
        expect,
    )
}

fn typed_registry_value(definition: &SettingDef, token: &str) -> Option<VeloValue> {
    match definition.kind {
        Kind::Bool => parse_tolerant_bool(token).map(VeloValue::Bool),
        Kind::IntRange { .. } => token.parse::<i64>().ok().map(VeloValue::Int),
        Kind::FloatStep { .. } => token.parse::<f64>().ok().map(VeloValue::Float),
        Kind::Enum(_) | Kind::Text => Some(VeloValue::Str(token.to_owned())),
    }
}

fn persist_canonical_entry(
    current_state: Option<&mut State>,
    section: &str,
    lookup_key: &str,
    value: Option<VeloValue>,
) -> Result<(), String> {
    let Some(velo_path) = velo_config::active_path() else {
        return Err("no active velo.toml".to_owned());
    };
    let _ = velo_config::flush_velo_writes_sync();
    velo_config::update_canonical_atomic(&velo_path, |document| match value {
        Some(this_value) => document.set(section, lookup_key, this_value),
        None => {
            document.remove(section, lookup_key);
        }
    })
    .map_err(|error| format!("failed to persist {section}.{lookup_key}: {error}"))?;
    if let Some(this_state) = current_state {
        this_state.store.canon_doc = OnceCell::new();
    }
    Ok(())
}

fn is_builtin_preset(contents: &str) -> bool {
    let norm = contents.trim().to_ascii_lowercase().replace('-', "_");
    BUILTIN_PRESETS
        .iter()
        .any(|builtin_preset| builtin_preset.name.eq_ignore_ascii_case(&norm))
}

fn apply_preset_command(
    contents: &str,
    persist: bool,
    current_state: Option<&mut State>,
) -> SettingResult {
    let norm = contents.trim().to_ascii_lowercase().replace('-', "_");
    let Some(preset) = BUILTIN_PRESETS
        .iter()
        .find(|builtin_preset| builtin_preset.name.eq_ignore_ascii_case(&norm))
    else {
        return SettingResult::bad("preset", contents, format!("unknown preset: {contents:?}"));
    };
    if !persist {
        return SettingResult::start("preset", contents, Some(preset.name.clone()));
    }
    let Some(velo_path) = velo_config::active_path() else {
        return SettingResult::bad("preset", contents, "no active velo.toml");
    };
    let _ = velo_config::flush_velo_writes_sync();
    if let Err(error) = velo_config::update_canonical_atomic(&velo_path, |document| {
        apply_preset(document, preset);
        document.set("meta", "profile", preset.name.as_str());
    }) {
        return SettingResult::bad(
            "preset",
            contents,
            format!("failed to persist preset: {error}"),
        );
    }
    if let Some(this_state) = current_state {
        this_state.store.canon_doc = OnceCell::new();
        this_state.store.template = None;
    }
    SettingResult::start("preset", contents, Some(preset.name.clone()))
}

fn apply_raw_block_setting(
    raw_definition: &'static RawBlockDef,
    raw_value: &str,
    persist: bool,
    current_state: Option<&mut State>,
) -> SettingResult {
    let lookup_key = format!("raw_block.{}", raw_definition.key);
    let trimmed = raw_value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        if persist
            && let Err(error) =
                persist_canonical_entry(current_state, "raw_block", raw_definition.key, None)
        {
            return SettingResult::bad(lookup_key, raw_value, error);
        }
        return SettingResult::start(lookup_key, raw_value, Some("default".to_owned()));
    }
    let canonical = if raw_definition.kind == BlockKind::Bool {
        match parse_tolerant_bool(trimmed) {
            Some(true) => "on",
            Some(false) => "off",
            None => {
                return SettingResult::bad(
                    lookup_key,
                    raw_value,
                    format!(
                        "invalid boolean {raw_value:?} for raw_block.{}",
                        raw_definition.key
                    ),
                );
            }
        }
    } else if let Some(choice) = raw_definition
        .choices
        .iter()
        .find(|this_choice| this_choice.text.eq_ignore_ascii_case(trimmed))
    {
        choice.text
    } else {
        return SettingResult::bad(
            lookup_key,
            raw_value,
            format!(
                "invalid value {raw_value:?} for raw_block.{}",
                raw_definition.key
            ),
        );
    };
    if persist
        && let Err(error) = persist_canonical_entry(
            current_state,
            "raw_block",
            raw_definition.key,
            Some(VeloValue::from(canonical)),
        )
    {
        return SettingResult::bad(lookup_key, raw_value, error);
    }
    SettingResult::start(lookup_key, raw_value, Some(canonical.to_owned()))
}

fn lock_error(reason: LockReason, definition: &SettingDef) -> String {
    format!(
        "setting {}.{} is locked ({})",
        definition.section,
        definition.key,
        reason.label()
    )
}

fn check_ui_lock(
    current_state: &State,
    ui_id: UiSettingId,
    definition: &SettingDef,
) -> Result<(), String> {
    if let Some(reason) = overlay::lock_reason(current_state, ui_id) {
        return Err(lock_error(reason, definition));
    }
    Ok(())
}

fn opt_pick_index(
    current_state: &State,
    number: usize,
    contents: Option<&str>,
) -> Result<Pick, String> {
    match contents {
        None => Ok(None),
        Some(this_contents) => current_state.opts[number]
            .def
            .choices
            .iter()
            .position(|this_choice| this_choice.text.eq_ignore_ascii_case(this_contents))
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "choice {this_contents:?} unavailable for {}",
                    current_state.opts[number].def.key
                )
            }),
    }
}

fn apply_opt_setting(
    current_state: &mut State,
    definition: &SettingDef,
    opt_key: &str,
    pick_text: Option<&str>,
    persist: bool,
) -> Result<(ApplyStatus, Option<String>), String> {
    let map_error_result = overlay::opt(current_state, opt_key)
        .map_err(|_| format!("engine option {opt_key} unavailable"))?;
    if let Some(reason) = store::opt_lock(current_state, map_error_result) {
        return Err(lock_error(reason, definition));
    }
    let choice = opt_pick_index(current_state, map_error_result, pick_text)?;
    let when = current_state.opts[map_error_result].when_for(current_state.live, choice);
    if matches!(when, EngineWhen::Start(_)) {
        return Ok((
            ApplyStatus::Start,
            overlay::effective(&current_state.opts[map_error_result]).map(str::to_owned),
        ));
    }
    let _ = overlay::set_pick(current_state, map_error_result, pick_text)
        .map_err(|error| format!("failed to apply {opt_key}: {error:?}"))?;
    if persist {
        current_state
            .store
            .ephemeral_opts
            .remove(current_state.opts[map_error_result].def.key);
        store::persist_pick(current_state, map_error_result)
            .map_err(|error| format!("failed to persist {opt_key}: {error}"))?;
    } else {
        current_state
            .store
            .ephemeral_opts
            .insert(current_state.opts[map_error_result].def.key);
    }
    let status = match when {
        EngineWhen::Now => ApplyStatus::Now,
        EngineWhen::Reset => ApplyStatus::Reset,
        EngineWhen::Start(_) => ApplyStatus::Start,
    };
    let eff = overlay::effective(&current_state.opts[map_error_result]).map(str::to_owned);
    Ok((status, eff))
}

fn apply_kept_cache_and_persist(
    current_state: &mut State,
    store_key: &'static str,
    kept_value: &'static str,
    persist: bool,
) -> Result<(), String> {
    if persist {
        current_state.store.edited.insert(store_key);
        let destination = (!kept_value.is_empty()).then_some(kept_value);
        store::write_value(current_state, store_key, destination)
            .map_err(|error| format!("failed to persist {store_key}: {error}"))?;
    }
    Ok(())
}

fn bool_str(enabled: bool) -> String {
    if enabled { "on" } else { "off" }.to_owned()
}

fn canonical_scale_token(engine_text: &str) -> String {
    match engine_text.trim().to_ascii_lowercase().as_str() {
        "" | "default" => "default".to_owned(),
        "performance" => "perf".to_owned(),
        "ultra performance" => "ultra-perf".to_owned(),
        "ultra quality" => "ultra-quality".to_owned(),
        ascii_lowercase => ascii_lowercase.to_owned(),
    }
}

fn engine_scale_token(canonical: &str) -> Option<&'static str> {
    match canonical.to_ascii_lowercase().as_str() {
        "default" => None,
        "native" => Some("native"),
        "ultra-quality" => Some("ultra quality"),
        "quality" => Some("quality"),
        "balanced" => Some("balanced"),
        "perf" => Some("performance"),
        "ultra-perf" => Some("ultra performance"),
        _ => None,
    }
}

fn parse_bool_checked(
    lower: &str,
    lookup_key: &str,
    contents: &str,
) -> Result<bool, SettingResult> {
    parse_tolerant_bool(lower).ok_or_else(|| {
        SettingResult::bad(
            lookup_key,
            contents,
            format!("invalid boolean {contents:?} for {lookup_key}"),
        )
    })
}

fn apply_live_or_reset_setting(
    current_state: &mut State,
    definition: &'static SettingDef,
    lookup_key: &str,
    raw_value: &str,
    norm: &str,
    persist: bool,
    expect: &mut ResetExpectations,
) -> SettingResult {
    let lower = norm.to_ascii_lowercase();
    match definition.id {
        // ---- 10 FrameReset settings ----
        CoreId::Upscaler => {
            let target_code = match lower.as_str() {
                "off" => dlss::OWN,
                "dlss" => dlss::DLSS,
                "fsr" => dlss::FSR,
                "dittosr" => dlss::DITTO,
                "xess" => dlss::XESS,
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("unsupported upscaler: {raw_value:?}"),
                    );
                }
            };
            match apply_opt_setting(current_state, definition, "upscaler", Some(&lower), persist) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((_, eff)) => {
                    expect.any_reset = true;
                    expect.expect_upscaler_reset = true;
                    expect.target_upscaler = Some(target_code);
                    if target_code != dlss::OWN {
                        expect.expect_dlss_reset = true;
                    }
                    let canonical_effective = eff.map(|this_effective| {
                        if this_effective == "dlss-rr" {
                            "dlss".to_owned()
                        } else {
                            this_effective
                        }
                    });
                    SettingResult::ok(
                        lookup_key,
                        raw_value,
                        ApplyStatus::Reset,
                        canonical_effective.or(Some(lower)),
                    )
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::UpscalerMode => {
            let Some(engine_tok) = engine_scale_token(&lower) else {
                return SettingResult::bad(
                    lookup_key,
                    raw_value,
                    format!("invalid upscaler_mode: {raw_value:?}"),
                );
            };
            match apply_opt_setting(
                current_state,
                definition,
                "upscaler_mode",
                Some(engine_tok),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(
                    lookup_key,
                    raw_value,
                    eff.map(|this_effective| canonical_scale_token(&this_effective)),
                ),
                Ok((_, eff)) => {
                    expect.any_reset = true;
                    expect.expect_upscaler_reset = true;
                    expect.expect_dlss_reset = true;
                    SettingResult::ok(
                        lookup_key,
                        raw_value,
                        ApplyStatus::Reset,
                        eff.map(|this_effective| canonical_scale_token(&this_effective))
                            .or(Some(lower)),
                    )
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::DlssPreset => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::DlssPreset, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let retained = match lower.as_str() {
                "default" => "",
                "j" => "j",
                "k" => "k",
                "l" => "l",
                "m" => "m",
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid dlss_preset: {raw_value:?}"),
                    );
                }
            };
            dlss::set_sr_preset(retained);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "dlss_preset", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            expect.any_reset = true;
            expect.expect_upscaler_reset = true;
            expect.expect_dlss_reset = true;
            let eff = if retained.is_empty() {
                "default"
            } else {
                retained
            }
            .to_owned();
            SettingResult::ok(lookup_key, raw_value, ApplyStatus::Reset, Some(eff))
        }
        CoreId::RayReconstruction => {
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let v = u8::from(on);
            let o = match overlay::opt(current_state, "upscaler") {
                Ok(o) => o,
                Err(_) => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        "upscaler option unavailable",
                    );
                }
            };
            if let Some(reason) = store::opt_lock(current_state, o) {
                return SettingResult::bad(lookup_key, raw_value, lock_error(reason, definition));
            }
            let target_text = match overlay::rr_text(current_state, u16::from(v)) {
                Ok(t) => t,
                Err(_) => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        "ray_reconstruction requires upscaler=dlss",
                    );
                }
            };
            if let Some(contents) = target_text {
                match apply_opt_setting(
                    current_state,
                    definition,
                    "upscaler",
                    Some(contents),
                    persist,
                ) {
                    Ok((ApplyStatus::Start, _)) => {
                        let current = overlay::chosen(&current_state.opts[o])
                            .is_some_and(|value| value.eq_ignore_ascii_case("dlss-rr"));
                        return SettingResult::start(
                            lookup_key,
                            raw_value,
                            Some(bool_str(current)),
                        );
                    }
                    Ok(_) => {
                        expect.any_reset = true;
                        expect.expect_upscaler_reset = true;
                        expect.expect_dlss_reset = true;
                        expect.target_upscaler = Some(if on { dlss::DLSS_RR } else { dlss::DLSS });
                    }
                    Err(error) => return SettingResult::bad(lookup_key, raw_value, error),
                }
            }
            let current = overlay::chosen(&current_state.opts[o])
                .is_some_and(|value| value.eq_ignore_ascii_case("dlss-rr"));
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Reset,
                Some(bool_str(current)),
            )
        }
        CoreId::RrMode => {
            let pick_text = if lower == "default" {
                None
            } else {
                match engine_scale_token(&lower) {
                    Some(tok) => Some(tok),
                    None => {
                        return SettingResult::bad(
                            lookup_key,
                            raw_value,
                            format!("invalid rr_mode: {raw_value:?}"),
                        );
                    }
                }
            };
            match apply_opt_setting(current_state, definition, "rr_mode", pick_text, persist) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(
                    lookup_key,
                    raw_value,
                    eff.map(|this_effective| canonical_scale_token(&this_effective)),
                ),
                Ok((_, eff)) => {
                    expect.any_reset = true;
                    expect.expect_upscaler_reset = true;
                    expect.expect_dlss_reset = true;
                    let output = if pick_text.is_none() {
                        "default".to_owned()
                    } else {
                        eff.map_or_else(
                            || lower.clone(),
                            |this_effective| canonical_scale_token(&this_effective),
                        )
                    };
                    SettingResult::ok(lookup_key, raw_value, ApplyStatus::Reset, Some(output))
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::FgMultiplier => {
            let generated = match lower.as_str() {
                "off" => 0u32,
                "2x" => 1,
                "3x" => 2,
                "4x" => 3,
                "5x" => 4,
                "6x" => 5,
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid fg_multiplier: {raw_value:?}"),
                    );
                }
            };
            if generated > 0
                && (frame_generation_needs_streamline_restart() || frame_generator_awaits_restart())
            {
                let current = overlay::opt(current_state, "frame_generation")
                    .ok()
                    .and_then(|value| {
                        overlay::effective(&current_state.opts[value]).map(str::to_owned)
                    });
                return SettingResult::start(lookup_key, raw_value, current);
            }
            match apply_opt_setting(
                current_state,
                definition,
                "frame_generation",
                Some(&lower),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((_, eff)) => {
                    expect.any_reset = true;
                    expect.expected_fg = Some(generated);
                    SettingResult::ok(
                        lookup_key,
                        raw_value,
                        ApplyStatus::Reset,
                        eff.or(Some(lower)),
                    )
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::MotionBlur => {
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let choice = if on { "on" } else { "off" };
            match apply_opt_setting(
                current_state,
                definition,
                "motion_blur",
                Some(choice),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((_, eff)) => {
                    expect.any_reset = true;
                    expect.expect_block_reset = true;
                    SettingResult::ok(
                        lookup_key,
                        raw_value,
                        ApplyStatus::Reset,
                        eff.or_else(|| Some(bool_str(on))),
                    )
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::ScalingMode => {
            let choice = (lower != "default").then_some(lower.as_str());
            match apply_opt_setting(current_state, definition, "scaling_mode", choice, persist) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((_, eff)) => {
                    expect.any_reset = true;
                    expect.expect_block_reset = true;
                    let output = if choice.is_none() {
                        "default".to_owned()
                    } else {
                        eff.unwrap_or(lower)
                    };
                    SettingResult::ok(lookup_key, raw_value, ApplyStatus::Reset, Some(output))
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::Taa => {
            let choice = (lower != "default").then_some(lower.as_str());
            match apply_opt_setting(current_state, definition, "taa", choice, persist) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((_, eff)) => {
                    expect.any_reset = true;
                    expect.expect_block_reset = true;
                    let output = if choice.is_none() {
                        "default".to_owned()
                    } else {
                        eff.unwrap_or(lower)
                    };
                    SettingResult::ok(lookup_key, raw_value, ApplyStatus::Reset, Some(output))
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::SyncInterval => {
            let parse_result: i64 = lower.parse().unwrap_or(-1);
            let pick_str = (parse_result > 0).then(|| parse_result.to_string());
            match apply_opt_setting(
                current_state,
                definition,
                "sync_interval",
                pick_str.as_deref(),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(
                    lookup_key,
                    raw_value,
                    eff.or_else(|| Some("0".to_owned())),
                ),
                Ok((_, eff)) => {
                    expect.any_reset = true;
                    expect.expect_block_reset = true;
                    let output = if parse_result == 0 {
                        "0".to_owned()
                    } else {
                        eff.unwrap_or_else(|| parse_result.to_string())
                    };
                    SettingResult::ok(lookup_key, raw_value, ApplyStatus::Reset, Some(output))
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }

        // ---- 36 Live settings ----
        CoreId::LatencyMode => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::Reflex, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let current_effective = |state: &State| -> Option<String> {
                if overlay::frame_warp_on(state) {
                    return Some("frame_warp".to_owned());
                }
                overlay::opt(state, "reflex")
                    .ok()
                    .and_then(|value| overlay::effective(&state.opts[value]))
                    .map(|item| match item {
                        "off" => "off",
                        "boost" => "reflex_boost",
                        _ => "reflex",
                    })
                    .map(str::to_owned)
            };
            // Runtime Takes::Start: entering or leaving frame_warp requires restart; never mutate.
            if lower == "frame_warp" || overlay::frame_warp_on(current_state) {
                return SettingResult::start(
                    lookup_key,
                    raw_value,
                    current_effective(current_state),
                );
            }
            let reflex_pick = match lower.as_str() {
                "off" => "off",
                "reflex" => "on",
                "reflex_boost" => "boost",
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid latency_mode: {raw_value:?}"),
                    );
                }
            };
            match apply_opt_setting(
                current_state,
                definition,
                "reflex",
                Some(reflex_pick),
                persist,
            ) {
                Ok((ApplyStatus::Start, _)) => {
                    SettingResult::start(lookup_key, raw_value, current_effective(current_state))
                }
                Ok((status, _)) => SettingResult::ok(lookup_key, raw_value, status, Some(lower)),
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::Sharpening => {
            let parse_result: f64 = lower.parse().unwrap_or(0.0);
            let choice = if parse_result.abs() < 1e-6 {
                "off".to_owned()
            } else if (parse_result - 1.0).abs() < 1e-6 {
                "1".to_owned()
            } else {
                format!("{parse_result:.1}")
            };
            match apply_opt_setting(
                current_state,
                definition,
                "upscaler_sharpening",
                Some(&choice),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((status, eff)) => {
                    let output = eff.map(|this_effective| {
                        if this_effective == "off" {
                            "0".to_owned()
                        } else {
                            this_effective
                        }
                    });
                    SettingResult::ok(lookup_key, raw_value, status, output)
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::SharpenMode => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::SharpenMode, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let (v, retained) = match lower.as_str() {
                "nis" => (ui_value::SHARPEN_NIS, "nis"),
                "cas" => (ui_value::SHARPEN_CAS, "cas"),
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid sharpen_mode: {raw_value:?}"),
                    );
                }
            };
            let Some(chosen_mode) = overlay::sharpen_mode(v) else {
                return SettingResult::bad(
                    lookup_key,
                    raw_value,
                    format!("invalid sharpen_mode: {raw_value:?}"),
                );
            };
            sharpen::set_mode(chosen_mode);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "sharpen_mode", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(retained.to_owned()),
            )
        }
        CoreId::TextureDetail => {
            match apply_opt_setting(
                current_state,
                definition,
                "texture_detail",
                Some(&lower),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((status, eff)) => {
                    SettingResult::ok(lookup_key, raw_value, status, eff.or(Some(lower)))
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::TextureBias => {
            sampler::set_nvidia_curve(false);
            match apply_opt_setting(
                current_state,
                definition,
                "texture_bias",
                Some(&lower),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((status, eff)) => {
                    SettingResult::ok(lookup_key, raw_value, status, eff.or(Some(lower)))
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::DepthOfField => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::DepthOfField, definition)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let retained = if on { "on" } else { "off" };
            set_dof_enabled(on);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "depth_of_field", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(bool_str(dof_enabled())),
            )
        }
        CoreId::Vignette => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::Vignette, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            if !overlay::vignette_live() {
                let current = bool_str(tonemap::vignette_strength() > 0.0);
                return SettingResult::start(lookup_key, raw_value, Some(current));
            }
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let retained = if on { "1" } else { "0" };
            tonemap::set_vignette_off(!on);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "vignette", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(lookup_key, raw_value, ApplyStatus::Now, Some(bool_str(on)))
        }
        CoreId::Gamma => {
            let parse_result: i64 = lower.parse().unwrap_or(15);
            let tok = parse_result.to_string();
            match apply_opt_setting(current_state, definition, "gamma", Some(&tok), persist) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((status, eff)) => {
                    SettingResult::ok(lookup_key, raw_value, status, eff.or(Some(tok)))
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::MotionBlurScale => {
            let parse_result: f64 = lower.parse().unwrap_or(1.0);
            let tok = format_clean_float(parse_result);
            match apply_opt_setting(
                current_state,
                definition,
                "motion_blur_scale",
                Some(&tok),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((status, eff)) => {
                    SettingResult::ok(lookup_key, raw_value, status, eff.or(Some(tok)))
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::MotionBlurLimit => {
            let parse_result: f64 = lower.parse().unwrap_or(16.0);
            let tok = format_clean_float(parse_result);
            match apply_opt_setting(
                current_state,
                definition,
                "motion_blur_limit",
                Some(&tok),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((status, eff)) => {
                    SettingResult::ok(lookup_key, raw_value, status, eff.or(Some(tok)))
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::WindowMode => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::WindowMode, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let kept: &'static str = match lower.as_str() {
                "borderless" => "borderless",
                "fullscreen" => "fullscreen",
                "windowed" => "windowed",
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid window_mode: {raw_value:?}"),
                    );
                }
            };
            if !velo_gpu::set_borderless(matches!(kept, "borderless" | "fullscreen")) {
                return SettingResult::start(lookup_key, raw_value, None);
            }
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "display_mode", kept, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(kept.to_owned()),
            )
        }
        CoreId::FrameRate => {
            let parse_result: i64 = lower.parse().unwrap_or(0);
            let opt_tok = match parse_result {
                0 | 1000 => Some("unlimited"),
                30 => Some("30"),
                40 => Some("40"),
                60 => Some("60"),
                120 => Some("120"),
                240 => Some("240"),
                _ => None,
            };
            if let Some(tok) = opt_tok {
                match apply_opt_setting(current_state, definition, "frame_rate", Some(tok), persist)
                {
                    Ok((ApplyStatus::Start, eff)) => {
                        let output = eff.map(|this_effective| {
                            if this_effective == "unlimited" {
                                "0".to_owned()
                            } else {
                                this_effective
                            }
                        });
                        SettingResult::start(lookup_key, raw_value, output)
                    }
                    Ok((status, eff)) => {
                        let output = eff.map(|this_effective| {
                            if this_effective == "unlimited" {
                                "0".to_owned()
                            } else {
                                this_effective
                            }
                        });
                        SettingResult::ok(lookup_key, raw_value, status, output)
                    }
                    Err(error) => SettingResult::bad(lookup_key, raw_value, error),
                }
            } else {
                // Arbitrary integer in 1..=999 allowed by REGISTRY: apply live frame interval directly.
                let o = match overlay::opt(current_state, "frame_rate") {
                    Ok(o) => o,
                    Err(_) => {
                        return SettingResult::bad(
                            lookup_key,
                            raw_value,
                            "frame_rate option unavailable",
                        );
                    }
                };
                if let Some(reason) = store::opt_lock(current_state, o) {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        lock_error(reason, definition),
                    );
                }
                if !current_state.live {
                    return SettingResult::start(
                        lookup_key,
                        raw_value,
                        overlay::effective(&current_state.opts[o]).map(str::to_owned),
                    );
                }
                store::apply_continuous(current_state, o, parse_result as f64);
                frame::apply_live_fps(Some(parse_result as u32));
                if persist
                    && let Some(velo_path) = velo_config::active_path()
                    && let Err(error) = velo_config::update_atomic(&velo_path, |document| {
                        document.set(
                            "display",
                            "frame_rate",
                            velo_config::VeloValue::Int(parse_result),
                        );
                    })
                {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("failed to persist frame_rate: {error}"),
                    );
                }
                SettingResult::ok(
                    lookup_key,
                    raw_value,
                    ApplyStatus::Now,
                    Some(parse_result.to_string()),
                )
            }
        }
        CoreId::Vsync => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::Vsync, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let retained = if on { "1" } else { "0" };
            velo_gpu::set_vsync(on);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "vsync", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(lookup_key, raw_value, ApplyStatus::Now, Some(bool_str(on)))
        }
        CoreId::HdrTonemap => {
            let engine_tok = if lower == "vanilla" {
                "game"
            } else {
                lower.as_str()
            };
            match apply_opt_setting(
                current_state,
                definition,
                "hdr_tonemap",
                Some(engine_tok),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => {
                    let output = eff.map(|this_effective| {
                        if this_effective == "game" {
                            "vanilla".to_owned()
                        } else {
                            this_effective
                        }
                    });
                    SettingResult::start(lookup_key, raw_value, output)
                }
                Ok((status, eff)) => {
                    let output = eff.map(|this_effective| {
                        if this_effective == "game" {
                            "vanilla".to_owned()
                        } else {
                            this_effective
                        }
                    });
                    SettingResult::ok(lookup_key, raw_value, status, output.or(Some(lower)))
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::HdrPeakNits => {
            let parse_result: i64 = lower.parse().unwrap_or(0);
            let exact_tok = if parse_result == 0 {
                "display".to_owned()
            } else {
                parse_result.to_string()
            };
            let o = match overlay::opt(current_state, "hdr_peak_nits") {
                Ok(o) => o,
                Err(_) => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        "hdr_peak_nits option unavailable",
                    );
                }
            };
            if let Some(reason) = store::opt_lock(current_state, o) {
                return SettingResult::bad(lookup_key, raw_value, lock_error(reason, definition));
            }
            if opt_pick_index(current_state, o, Some(&exact_tok)).is_ok() {
                match apply_opt_setting(
                    current_state,
                    definition,
                    "hdr_peak_nits",
                    Some(&exact_tok),
                    persist,
                ) {
                    Ok((ApplyStatus::Start, eff)) => {
                        let output = eff.map(|this_effective| {
                            if this_effective == "display" {
                                "0".to_owned()
                            } else {
                                this_effective
                            }
                        });
                        SettingResult::start(lookup_key, raw_value, output)
                    }
                    Ok((status, eff)) => {
                        let output = eff.map(|this_effective| {
                            if this_effective == "display" {
                                "0".to_owned()
                            } else {
                                this_effective
                            }
                        });
                        SettingResult::ok(lookup_key, raw_value, status, output)
                    }
                    Err(error) => SettingResult::bad(lookup_key, raw_value, error),
                }
            } else {
                store::apply_continuous(current_state, o, parse_result as f64);
                if persist
                    && let Some(velo_path) = velo_config::active_path()
                    && let Err(error) = velo_config::update_atomic(&velo_path, |document| {
                        document.set(
                            "display",
                            "hdr_peak_nits",
                            velo_config::VeloValue::Int(parse_result),
                        );
                    })
                {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("failed to persist hdr_peak_nits: {error}"),
                    );
                }
                SettingResult::ok(
                    lookup_key,
                    raw_value,
                    ApplyStatus::Now,
                    Some(parse_result.to_string()),
                )
            }
        }
        CoreId::HdrPaperWhite => {
            let parse_result: i64 = lower.parse().unwrap_or(203);
            let tok = parse_result.to_string();
            let o = match overlay::opt(current_state, "hdr_game_nits") {
                Ok(o) => o,
                Err(_) => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        "hdr_game_nits option unavailable",
                    );
                }
            };
            if let Some(reason) = store::opt_lock(current_state, o) {
                return SettingResult::bad(lookup_key, raw_value, lock_error(reason, definition));
            }
            if opt_pick_index(current_state, o, Some(&tok)).is_ok() {
                match apply_opt_setting(
                    current_state,
                    definition,
                    "hdr_game_nits",
                    Some(&tok),
                    persist,
                ) {
                    Ok((ApplyStatus::Start, eff)) => {
                        SettingResult::start(lookup_key, raw_value, eff)
                    }
                    Ok((status, eff)) => {
                        SettingResult::ok(lookup_key, raw_value, status, eff.or(Some(tok)))
                    }
                    Err(error) => SettingResult::bad(lookup_key, raw_value, error),
                }
            } else {
                store::apply_continuous(current_state, o, parse_result as f64);
                if persist
                    && let Some(velo_path) = velo_config::active_path()
                    && let Err(error) = velo_config::update_atomic(&velo_path, |document| {
                        document.set(
                            "display",
                            "hdr_paper_white",
                            velo_config::VeloValue::Int(parse_result),
                        );
                    })
                {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("failed to persist hdr_paper_white: {error}"),
                    );
                }
                SettingResult::ok(lookup_key, raw_value, ApplyStatus::Now, Some(tok))
            }
        }
        CoreId::HdrBrightness => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::HdrBrightness, definition)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let Some(index) = overlay::brightness_index(&lower) else {
                return SettingResult::bad(
                    lookup_key,
                    raw_value,
                    format!("invalid hdr_brightness: {raw_value:?}"),
                );
            };
            let retained = overlay::HDR_BRIGHTNESS_STEPS[index];
            let parsed: f32 = match retained.parse() {
                Ok(v) => v,
                Err(_) => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid hdr_brightness: {raw_value:?}"),
                    );
                }
            };
            tonemap::set_brightness(parsed);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "hdr_brightness", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(format_clean_float(f64::from(parsed))),
            )
        }
        CoreId::KbmEnabled => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::KbmEnabled, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let resource = if persist {
                mouse::set_live_enabled(on).map(|_| ())
            } else {
                mouse::set_live_enabled_ephemeral(on)
            };
            match resource {
                Ok(()) => SettingResult::ok(
                    lookup_key,
                    raw_value,
                    ApplyStatus::Now,
                    Some(bool_str(mouse::live_enabled())),
                ),
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::KeyboardDriving => {
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            if persist {
                if let Err(error) = mouse::set_keyboard_driving(on) {
                    return SettingResult::bad(lookup_key, raw_value, error);
                }
            } else {
                mouse::set_keyboard_driving_ephemeral(on);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(bool_str(mouse::keyboard_driving_wanted())),
            )
        }
        CoreId::Prompts => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::Prompts, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let (v, retained, eff) = match lower.as_str() {
                "auto" => (0u8, "", "auto"),
                "xbox" => (1, "xbox", "xbox"),
                "playstation" => (2, "playstation", "playstation"),
                "keys" => (3, "keys", "keys"),
                "steam" => (4, "steam", "steam"),
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid prompts: {raw_value:?}"),
                    );
                }
            };
            hook::set_mode(v);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "prompts", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(eff.to_owned()),
            )
        }
        CoreId::ControlPreset => {
            let Some(profile) = mouse::Profile::parse(&lower) else {
                return SettingResult::bad(
                    lookup_key,
                    raw_value,
                    format!("invalid controls.preset: {raw_value:?}"),
                );
            };
            let retained: &'static str = match lower.as_str() {
                "default" => "default",
                "classic" => "classic",
                "vodka" => "vodka",
                "custom" => "custom",
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid controls.preset: {raw_value:?}"),
                    );
                }
            };
            if persist {
                if let Err(error) = mouse::set_profile(profile) {
                    return SettingResult::bad(lookup_key, raw_value, error);
                }
            } else {
                mouse::set_profile_ephemeral(profile);
            }
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "preset", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(retained.to_owned()),
            )
        }
        CoreId::FirstPerson => {
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let choice = if on { "on" } else { "off" };
            match apply_opt_setting(
                current_state,
                definition,
                "first_person",
                Some(choice),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(lookup_key, raw_value, eff),
                Ok((status, eff)) => SettingResult::ok(
                    lookup_key,
                    raw_value,
                    status,
                    eff.or_else(|| Some(bool_str(on))),
                ),
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::PadFirstPerson => {
            if let Err(error) =
                check_ui_lock(current_state, UiSettingId::PadFirstPerson, definition)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let (v, retained): (u8, &'static str) = match lower.as_str() {
                "off" => (0, "off"),
                "square_dpad_down" => (1, "square_dpad_down"),
                "stick_clicks" => (2, "stick_clicks"),
                "steam_grip" => (3, "steam_grip"),
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid pad_first_person: {raw_value:?}"),
                    );
                }
            };
            gameinput::set_pad_first_person(v);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "pad_first_person", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(retained.to_owned()),
            )
        }
        CoreId::DsHaptics => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::DsHaptics, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let retained = if on { "1" } else { "0" };
            gameinput::set_haptics(on);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "ds_haptics", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(lookup_key, raw_value, ApplyStatus::Now, Some(bool_str(on)))
        }
        CoreId::DsTriggers => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::DsTriggers, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let retained = if on { "1" } else { "0" };
            gameinput::set_adaptive_triggers(on);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "ds_triggers", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(lookup_key, raw_value, ApplyStatus::Now, Some(bool_str(on)))
        }
        CoreId::DsTouchpadMap => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::TouchpadMap, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let retained = if on { "1" } else { "0" };
            gameinput::set_touchpad_map(on);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "ds_touchpad_map", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(lookup_key, raw_value, ApplyStatus::Now, Some(bool_str(on)))
        }
        CoreId::PerfOverlay => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::PerfHud, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let (v, retained, eff) = match lower.as_str() {
                "off" => (ui_value::HUD_OFF, "off", "off"),
                "mini" => (ui_value::HUD_COMPACT, "compact", "mini"),
                "medium" => (ui_value::HUD_EXPANDED, "expanded", "medium"),
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid perf_overlay: {raw_value:?}"),
                    );
                }
            };
            ingame::set_hud_mode(v as u8);
            if !ingame::usable() || perf::classic_pinned() {
                perf::set_size(Size::of(u32::from(v)));
            }
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "overlay_hud", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(eff.to_owned()),
            )
        }
        CoreId::PerfOverlayStyle => {
            if let Err(error) =
                check_ui_lock(current_state, UiSettingId::PerfOverlayStyle, definition)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let (v, retained): (u8, &'static str) = match lower.as_str() {
                "modern" => (0, "modern"),
                "classic" => (1, "classic"),
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid perf_overlay_style: {raw_value:?}"),
                    );
                }
            };
            let style = Style::from_choice(v);
            perf::set_style(style);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "perf_overlay_style", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(retained.to_owned()),
            )
        }
        CoreId::PanelCorner => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::PerfCorner, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let retained: &'static str = match lower.as_str() {
                "top-right" => "top-right",
                "top-center" => "top-center",
                "top-left" => "top-left",
                "bottom-right" => "bottom-right",
                "bottom-left" => "bottom-left",
                _ => {
                    return SettingResult::bad(
                        lookup_key,
                        raw_value,
                        format!("invalid panel_corner: {raw_value:?}"),
                    );
                }
            };
            let _ = panels::set("panel_corner", retained);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "panel_corner", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(retained.to_owned()),
            )
        }
        CoreId::ShaderToast => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::ShaderToast, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let retained = if on { "1" } else { "0" };
            perf::set_shader_toast(on);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "shader_toast", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(lookup_key, raw_value, ApplyStatus::Now, Some(bool_str(on)))
        }
        CoreId::ReduceMotion => {
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let retained = if on { "1" } else { "" };
            if let Err(error) = apply_kept_cache_and_persist(
                current_state,
                "overlay_reduce_motion",
                retained,
                persist,
            ) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(lookup_key, raw_value, ApplyStatus::Now, Some(bool_str(on)))
        }
        CoreId::BootHint => {
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let retained = if on { "" } else { "0" };
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "overlay_hint", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(lookup_key, raw_value, ApplyStatus::Now, Some(bool_str(on)))
        }
        CoreId::PadChord => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::PadChord, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let retained = if on { "1" } else { "0" };
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "overlay_pad_chord", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(lookup_key, raw_value, ApplyStatus::Now, Some(bool_str(on)))
        }
        CoreId::AchievementsEnabled => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::Achievements, definition)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let mut cfg = achievements::config();
            cfg.enabled = on;
            achievements::set_config(cfg);
            if persist && let Err(error) = achievements::update_config(cfg) {
                return SettingResult::bad(
                    lookup_key,
                    raw_value,
                    format!("failed to persist achievements.enabled: {error}"),
                );
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(bool_str(achievements::config().enabled)),
            )
        }
        CoreId::FirstPersonFov => {
            let parse_result: i64 = lower.parse().unwrap_or(0);
            let choice = (parse_result != 0).then(|| parse_result.to_string());
            match apply_opt_setting(
                current_state,
                definition,
                "first_person_fov",
                choice.as_deref(),
                persist,
            ) {
                Ok((ApplyStatus::Start, eff)) => SettingResult::start(
                    lookup_key,
                    raw_value,
                    eff.or_else(|| Some("0".to_owned())),
                ),
                Ok((status, eff)) => {
                    let output = if parse_result == 0 {
                        "0".to_owned()
                    } else {
                        eff.unwrap_or_else(|| parse_result.to_string())
                    };
                    SettingResult::ok(lookup_key, raw_value, status, Some(output))
                }
                Err(error) => SettingResult::bad(lookup_key, raw_value, error),
            }
        }
        CoreId::RainFix => {
            if let Err(error) = check_ui_lock(current_state, UiSettingId::RainFix, definition) {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            let on = match parse_bool_checked(&lower, lookup_key, raw_value) {
                Ok(bool_checked) => bool_checked,
                Err(error) => return error,
            };
            let retained = if on { "1" } else { "0" };
            set_rain_fix_enabled(on);
            if let Err(error) =
                apply_kept_cache_and_persist(current_state, "rain_fix", retained, persist)
            {
                return SettingResult::bad(lookup_key, raw_value, error);
            }
            SettingResult::ok(
                lookup_key,
                raw_value,
                ApplyStatus::Now,
                Some(bool_str(rain_fix_enabled())),
            )
        }
        // All remaining variants in REGISTRY are When::Restart and handled above.
        _ => SettingResult::start(lookup_key, raw_value, None),
    }
}

fn format_clean_float(amount: f64) -> String {
    if (amount - amount.round()).abs() < 1e-6 {
        format!("{}", amount.round() as i64)
    } else {
        let mut s = format!("{amount:.4}");
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::super::Opt;
    use super::super::file::File;
    use super::*;
    use std::env;
    use std::fs;
    use std::process;
    use velo_game::settings::SETTINGS;
    use velo_gpu::dlssfg;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    struct ActiveVeloGuard(Option<PathBuf>);
    impl Drop for ActiveVeloGuard {
        fn drop(&mut self) {
            velo_config::set_active_path(self.0.take());
        }
    }

    struct FgResetGuard;
    impl Drop for FgResetGuard {
        fn drop(&mut self) {
            dlssfg::ask_generator(None);
            dlssfg::ask(0);
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let folder =
            env::temp_dir().join(format!("velo-settings-inbox-test-{}-{name}", process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("scratch dir");
        folder
    }

    fn fresh_state(file_path: PathBuf) -> State {
        let contents = fs::read_to_string(&file_path).unwrap_or_default();
        let file = File::parse(&contents);
        let opts = SETTINGS
            .iter()
            .map(|definition| {
                let desired = file
                    .entries()
                    .find(|item| item.key == definition.key)
                    .and_then(|this_value| {
                        definition
                            .choices
                            .iter()
                            .position(|choice| choice.text == this_value.value)
                    });
                Opt {
                    def: definition,
                    wanted: desired,
                    running: desired,
                    launch_value: None,
                    queued: None,
                    title: None,
                    env: None,
                }
            })
            .collect();
        State {
            path: file_path,
            file,
            opts,
            store: store::Store::default(),
            manager: None,
            live: true,
            applied: false,
        }
    }

    fn probe_headless() -> LiveProbe {
        LiveProbe {
            live_gpu: false,
            world_live: true,
            dlss_live: false,
            has_pending_reset: false,
            upscaler_mode: dlss::DLSS,
            render_scale: 0.667,
            evaluated_count: 10,
            reset_req_gen: 0,
            reset_done_gen: 0,
            fg_generated: 0,
            raw: rrraw::probe(),
        }
    }

    #[test]
    fn parser_handles_directives_comments_aliases_and_errors() {
        let contents = "\u{FEFF}
# Comment line
@seq = 42
@persist = true
@settle_timeout_ms = 2500

graphics.upscaler_mode = balanced
sharpening = 0.4
texture_detail = \"1 level down\"
diag.rr_mask = responsivity
bad_line_without_equals
@unknown_dir = 1
@seq = not_a_number
@persist = maybe
";
        let batch = parse_batch(contents);
        assert_eq!(batch.seq, Some(42));
        assert!(batch.persist);
        assert_eq!(batch.settle_timeout_ms, 2500);
        assert_eq!(batch.entries.len(), 4);
        assert_eq!(batch.entries[0].raw_key, "graphics.upscaler_mode");
        assert_eq!(batch.entries[0].requested, "balanced");
        assert_eq!(batch.entries[1].raw_key, "sharpening");
        assert_eq!(batch.entries[1].requested, "0.4");
        assert_eq!(batch.entries[2].raw_key, "texture_detail");
        assert_eq!(batch.entries[2].requested, "1 level down");
        assert_eq!(batch.entries[3].raw_key, "diag.rr_mask");
        assert_eq!(batch.entries[3].requested, "responsivity");
        assert_eq!(batch.pre_errors.len(), 4);
        for err in &batch.pre_errors {
            assert_eq!(err.status, ApplyStatus::Bad);
            assert!(err.error.is_some());
        }
    }

    #[test]
    fn parser_defaults_persist_false_and_timeout_6000() {
        let batch = parse_batch("upscaler_mode = quality\n");
        assert_eq!(batch.seq, None);
        assert!(!batch.persist);
        assert_eq!(batch.settle_timeout_ms, 6_000);
        assert_eq!(batch.entries.len(), 1);
        assert!(batch.pre_errors.is_empty());
    }

    #[test]
    fn registry_counts_and_unambiguous_resolution_cover_all_settings_and_diagnostics() {
        let live_count = REGISTRY
            .iter()
            .filter(|registry| registry.when == CoreWhen::Live)
            .count();
        let reset_count = REGISTRY
            .iter()
            .filter(|registry| registry.when == CoreWhen::FrameReset)
            .count();
        let restart_count = REGISTRY
            .iter()
            .filter(|registry| registry.when == CoreWhen::Restart)
            .count();
        assert_eq!(REGISTRY.len(), 107);
        assert_eq!(live_count, 36);
        assert_eq!(reset_count, 10);
        assert_eq!(restart_count, 61);

        for def in REGISTRY {
            let full = format!("{}.{}", def.section, def.key);
            assert!(
                matches!(resolve_key(&full), ResolvedKey::Registry(d) if d.id == def.id),
                "canonical key {full} failed to resolve"
            );
            if def.id == CoreId::RrRaw {
                // Bare `rr_raw` exists in both `graphics.rr_raw` and `diag.rr_raw`.
                assert!(matches!(resolve_key(def.key), ResolvedKey::Ambiguous));
            } else {
                assert!(
                    matches!(resolve_key(def.key), ResolvedKey::Registry(d) if d.id == def.id),
                    "short key {} failed to resolve unambiguously",
                    def.key
                );
            }
        }

        assert_eq!(DiagKey::ALL.len(), 9);
        for diag in DiagKey::ALL {
            let full = diag.canonical_name();
            let short = full.strip_prefix("diag.").unwrap();
            assert!(matches!(resolve_key(full), ResolvedKey::Diag(d) if d == diag));
            if diag == DiagKey::RrRaw {
                assert!(matches!(resolve_key(short), ResolvedKey::Ambiguous));
            } else {
                assert!(matches!(resolve_key(short), ResolvedKey::Diag(d) if d == diag));
            }
        }

        assert!(matches!(
            resolve_key("graphics_preset"),
            ResolvedKey::Preset
        ));
        assert!(matches!(
            resolve_key("raw_block.shadow_alpha_shadow_quality"),
            ResolvedKey::RawBlock(_)
        ));
        assert!(matches!(
            resolve_key("graphics.nonexistent"),
            ResolvedKey::Unknown
        ));
        assert!(matches!(
            resolve_key("diag.nonexistent"),
            ResolvedKey::Unknown
        ));
    }

    #[test]
    fn classification_live_reset_start_frame_warp_and_bad() {
        let _lock = TEST_LOCK
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        let _fg_guard = FgResetGuard;
        // Use native MVFG generator (live-switchable 2x..6x without Streamline proxy).
        dlssfg::ask_generator(Some(3));
        let folder = scratch("classify");
        let mut fresh_state_result = fresh_state(folder.join("settings.ini"));

        let batch = parse_batch(
            "
            @seq = 7
            # Live settings
            graphics.sharpening = 0.5
            sharpen_mode = cas
            display.gamma = 20
            ui.shader_toast = off
            graphics.latency_mode = reflex_boost
            # Runtime Takes::Start on a Live setting (LatencyMode = frame_warp)
            graphics.latency_mode = frame_warp
            # FrameReset settings (block + dlss_preset + fg_multiplier)
            graphics.motion_blur = off
            graphics.dlss_preset = k
            graphics.fg_multiplier = 6x
            # Restart settings
            graphics.rt_ultra = max
            display.hdr = on
            # Bad: unknown, invalid value, out of range
            graphics.does_not_exist = 1
            graphics.sharpening = 9.9
            display.gamma = 99
            ",
        );

        let (results, expect) = apply_batch(&batch, Some(&mut fresh_state_result));
        let by_index = |number: usize| &results[number];

        assert_eq!(by_index(0).key, "graphics.sharpening");
        assert_eq!(by_index(0).status, ApplyStatus::Now);
        assert_eq!(by_index(0).effective.as_deref(), Some("0.5"));

        assert_eq!(by_index(1).key, "graphics.sharpen_mode");
        assert_eq!(by_index(1).status, ApplyStatus::Now);
        assert_eq!(by_index(1).effective.as_deref(), Some("cas"));

        assert_eq!(by_index(2).key, "display.gamma");
        assert_eq!(by_index(2).status, ApplyStatus::Now);
        assert_eq!(by_index(2).effective.as_deref(), Some("20"));

        assert_eq!(by_index(3).key, "ui.shader_toast");
        assert_eq!(by_index(3).status, ApplyStatus::Now);
        assert_eq!(by_index(3).effective.as_deref(), Some("off"));

        assert_eq!(by_index(4).key, "graphics.latency_mode");
        assert_eq!(by_index(4).status, ApplyStatus::Now);
        assert_eq!(by_index(4).effective.as_deref(), Some("reflex_boost"));

        // LatencyMode = frame_warp -> "start", and must NOT overwrite reflex back to "on" or enable frame_warp.
        assert_eq!(by_index(5).key, "graphics.latency_mode");
        assert_eq!(by_index(5).status, ApplyStatus::Start);
        assert_eq!(by_index(5).effective.as_deref(), Some("reflex_boost"));
        assert!(!overlay::frame_warp_on(&fresh_state_result));

        assert_eq!(by_index(6).key, "graphics.motion_blur");
        assert_eq!(by_index(6).status, ApplyStatus::Reset);
        assert!(expect.expect_block_reset);

        assert_eq!(by_index(7).key, "graphics.dlss_preset");
        assert_eq!(by_index(7).status, ApplyStatus::Reset);
        assert_eq!(by_index(7).effective.as_deref(), Some("k"));
        assert!(expect.expect_upscaler_reset);

        assert_eq!(by_index(8).key, "graphics.fg_multiplier");
        assert_eq!(by_index(8).status, ApplyStatus::Reset);
        assert_eq!(by_index(8).effective.as_deref(), Some("6x"));
        assert_eq!(expect.expected_fg, Some(5));

        assert_eq!(by_index(9).key, "graphics.rt_ultra");
        assert_eq!(by_index(9).status, ApplyStatus::Start);

        assert_eq!(by_index(10).key, "display.hdr");
        assert_eq!(by_index(10).status, ApplyStatus::Start);

        assert_eq!(by_index(11).status, ApplyStatus::Bad);
        assert!(
            by_index(11)
                .error
                .as_deref()
                .unwrap()
                .contains("unknown setting")
        );

        assert_eq!(by_index(12).status, ApplyStatus::Bad);
        assert!(by_index(12).error.is_some());

        assert_eq!(by_index(13).status, ApplyStatus::Bad);
        assert!(by_index(13).error.is_some());

        super::super::QUEUED.store(false, Ordering::Release);
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn env_locked_setting_returns_bad_with_clear_error() {
        let _lock = TEST_LOCK
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        let folder = scratch("env-lock");
        let mut fresh_state_result = fresh_state(folder.join("settings.ini"));
        fresh_state_result.store.lock_policy.launch = true;
        let opt_result = overlay::opt(&fresh_state_result, "upscaler_sharpening").unwrap();
        fresh_state_result.opts[opt_result].env = Some(("0.3".to_owned(), 0.3));

        let batch = parse_batch("graphics.sharpening = 0.8\n");
        let (results, _) = apply_batch(&batch, Some(&mut fresh_state_result));
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, ApplyStatus::Bad);
        assert!(
            results[0].error.as_deref().unwrap_or("").contains("locked"),
            "{:?}",
            results[0]
        );
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn settings_inbox_never_triggers_bench_mode() {
        for (k, v) in [
            ("VELO_SETTINGS_INBOX", r"C:\velo\qa\inbox.txt"),
            ("VELO_QA_REMOTE", "1"),
            ("VELO_BENCH_ROUTE", r"C:\velo\qa\route.txt"),
            ("VELO_ENFORCE_PIPELINE", "1"),
        ] {
            assert!(
                !velo_gpu::overlay::ingame::bench_mode([(k.to_owned(), v.to_owned())]),
                "{k} must not trigger bench_mode"
            );
        }
    }

    #[test]
    fn atomic_file_round_trip_deletes_inbox_and_writes_done_json() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let folder = scratch("roundtrip");
        let inbox = folder.join("inbox.txt");
        let tmp = folder.join("inbox.tmp");
        let finished = done_path_for(&inbox);
        let mut fresh_state_result = fresh_state(folder.join("settings.ini"));

        fs::write(
            &tmp,
            "@seq = 101\n@persist = false\ngraphics.sharpening = 0.2\ndiag.rr_mask = off\n",
        )
        .unwrap();
        fs::rename(&tmp, &inbox).unwrap();
        assert!(inbox.exists());

        let consumed = try_consume_file(&inbox).expect("batch consumed");
        assert!(
            !inbox.exists(),
            "inbox file must be removed immediately after read"
        );

        let mut control = Controller::new();
        let mut queue = VecDeque::from([consumed]);
        let current_time = Instant::now();
        control.poll_present_with(
            &inbox,
            1,
            current_time,
            probe_headless(),
            Some(&mut fresh_state_result),
            || queue.pop_front(),
        );

        assert!(
            finished.exists(),
            "done file must be written atomically at {}",
            finished.display()
        );
        let contents = fs::read_to_string(&finished).unwrap();
        assert!(
            contents.contains("\"schema\": \"velo.settings_inbox.v1\""),
            "{contents}"
        );
        assert!(contents.contains("\"seq\": 101"), "{contents}");
        assert!(contents.contains("\"settled\": true"), "{contents}");
        assert!(
            contents.contains("\"key\": \"graphics.sharpening\""),
            "{contents}"
        );
        assert!(contents.contains("\"status\": \"now\""), "{contents}");
        assert!(contents.contains("\"key\": \"diag.rr_mask\""), "{contents}");
        assert_eq!(last_inbox_seq(), 101);

        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn reset_batch_waits_for_settle_barrier_and_reports_timeout() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let _fg_guard = FgResetGuard;
        // Enable live-switchable MVFG so fg_multiplier = 3x/4x exercises Reset + fg_settled barrier.
        dlssfg::ask_generator(Some(3));
        let folder = scratch("settle");
        let inbox = folder.join("inbox.txt");
        let finished = done_path_for(&inbox);
        let mut fresh_state_result = fresh_state(folder.join("settings.ini"));

        let batch = parse_batch(
            "@seq = 202\n@settle_timeout_ms = 500\ngraphics.dlss_preset = l\ngraphics.fg_multiplier = 3x\n",
        );
        let mut control = Controller::new();
        let mut queue = VecDeque::from([batch]);
        let t0 = Instant::now();

        let mut probe = LiveProbe {
            live_gpu: true,
            world_live: true,
            dlss_live: true,
            has_pending_reset: true,
            upscaler_mode: dlss::DLSS,
            render_scale: 0.667,
            evaluated_count: 100,
            reset_req_gen: 10,
            reset_done_gen: 10,
            fg_generated: 0,
            raw: rrraw::probe(),
        };

        // Present 1: applies batch, arms pending settle (must NOT write .done yet).
        control.poll_present_with(&inbox, 1, t0, probe, Some(&mut fresh_state_result), || {
            queue.pop_front()
        });
        assert!(!finished.exists());
        let required = control
            .pending
            .as_ref()
            .expect("pending settle")
            .required_reset_gen;
        assert!(required > 0);

        // Present 2 (waited=1 < 2): still waiting.
        control.poll_present_with(
            &inbox,
            2,
            t0 + Duration::from_millis(16),
            probe,
            Some(&mut fresh_state_result),
            || None,
        );
        assert!(!finished.exists());

        // Present 3 (waited=2), but still has_pending_reset=true and fg_generated=0 != 2: still waiting.
        control.poll_present_with(
            &inbox,
            3,
            t0 + Duration::from_millis(32),
            probe,
            Some(&mut fresh_state_result),
            || None,
        );
        assert!(!finished.exists());

        // Present 4: upscaler settled + reset_done_gen >= required, but fg_generated still 0: still waiting.
        probe.has_pending_reset = false;
        probe.reset_req_gen = required;
        probe.reset_done_gen = required;
        control.poll_present_with(
            &inbox,
            4,
            t0 + Duration::from_millis(48),
            probe,
            Some(&mut fresh_state_result),
            || None,
        );
        assert!(!finished.exists());

        // Present 5: fg_generated == 2 -> settled!
        probe.fg_generated = 2;
        control.poll_present_with(
            &inbox,
            5,
            t0 + Duration::from_millis(64),
            probe,
            Some(&mut fresh_state_result),
            || None,
        );
        assert!(finished.exists());
        let contents = fs::read_to_string(&finished).unwrap();
        assert!(contents.contains("\"seq\": 202"), "{contents}");
        assert!(contents.contains("\"settled\": true"), "{contents}");
        assert_eq!(last_inbox_seq(), 202);

        // Now verify timeout sets "settled": false instead of hanging.
        let _ = fs::remove_file(&finished);
        let batch2 =
            parse_batch("@seq = 203\n@settle_timeout_ms = 100\ngraphics.fg_multiplier = 4x\n");
        let mut queue2 = VecDeque::from([batch2]);
        probe.fg_generated = 2; // never reaches 3
        control.poll_present_with(
            &inbox,
            10,
            t0 + Duration::from_millis(100),
            probe,
            Some(&mut fresh_state_result),
            || queue2.pop_front(),
        );
        assert!(!finished.exists());
        control.poll_present_with(
            &inbox,
            12,
            t0 + Duration::from_millis(250),
            probe,
            Some(&mut fresh_state_result),
            || None,
        );
        assert!(finished.exists());
        let text2 = fs::read_to_string(&finished).unwrap();
        assert!(text2.contains("\"seq\": 203"), "{text2}");
        assert!(text2.contains("\"settled\": false"), "{text2}");

        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn persist_false_never_touches_velo_toml_or_settings_files() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let folder = scratch("no-persist");
        let ini_path = folder.join("settings.ini");
        let menu_path = folder.join("menu_style.ini");
        let velo_path = folder.join("velo.toml");
        let original_lmb = "[graphics]\nsharpening = 0.0\n";
        fs::write(&velo_path, original_lmb).unwrap();

        let _velo_guard = ActiveVeloGuard(velo_config::active_path());
        velo_config::set_active_path(Some(velo_path.clone()));

        let mut fresh_state_result = fresh_state(ini_path.clone());

        let batch = parse_batch(
            "
            @seq = 301
            @persist = false
            graphics.sharpening = 0.7
            graphics.sharpen_mode = cas
            graphics.depth_of_field = off
            graphics.rain_fix = off
            display.vsync = on
            display.hdr_brightness = 1.25
            ui.perf_overlay = medium
            ui.panel_corner = bottom-left
            ui.shader_toast = off
            ui.reduce_motion = on
            ui.boot_hint = off
            ui.pad_chord = off
            controls.prompts = xbox
            controls.keyboard_driving = on
            controls.preset = classic
            achievements.enabled = off
            ",
        );

        let (results, _) = apply_batch(&batch, Some(&mut fresh_state_result));
        for this_result in &results {
            assert_eq!(
                this_result.status,
                ApplyStatus::Now,
                "unexpected result: {this_result:?}"
            );
        }
        let _ = velo_config::flush_velo_writes_sync();

        assert_eq!(
            fs::read_to_string(&velo_path).unwrap(),
            original_lmb,
            "@persist = false must never modify velo.toml"
        );
        assert!(
            !ini_path.exists(),
            "@persist = false must not create settings.ini"
        );
        assert!(
            !menu_path.exists(),
            "@persist = false must not create menu_style.ini"
        );

        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn all_46_live_and_reset_settings_plus_diag_apply_cleanly() {
        let _lock = TEST_LOCK
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        let _gpu = store::GPU_SYNC_LOCK
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        let sync_before = velo_gpu::explicit_sync_interval();
        let folder = scratch("all-46");
        let mut fresh_state_result = fresh_state(folder.join("settings.ini"));

        // Verify all 8 diag keys: 4 non-raw apply cleanly; rr_raw* fails closed when boot is not armed.
        let diagnostics_batch = parse_batch(
            "
            diag.rr_preset = f
            diag.rr_mask = responsivity
            diag.rr_hit_distance = off
            diag.rr_hit_filter = nearest
            diag.rr_raw = 1
            diag.rr_raw_keep = fff
            diag.rr_raw_guides = surfaces
            diag.rr_raw_specmv = 1
            diag.mv_flicker = verbose
            ",
        );
        let (diagnostics_resource, diagnostics_expect) =
            apply_batch(&diagnostics_batch, Some(&mut fresh_state_result));
        assert_eq!(diagnostics_resource[0].status, ApplyStatus::Reset);
        assert_eq!(diagnostics_resource[1].status, ApplyStatus::Now);
        assert_eq!(
            diagnostics_resource[1].effective.as_deref(),
            Some("responsivity")
        );
        assert_eq!(diagnostics_resource[2].status, ApplyStatus::Now);
        assert_eq!(diagnostics_resource[2].effective.as_deref(), Some("off"));
        assert_eq!(diagnostics_resource[3].status, ApplyStatus::Now);
        assert_eq!(
            diagnostics_resource[3].effective.as_deref(),
            Some("nearest")
        );
        assert!(diagnostics_expect.expect_upscaler_reset);
        // Unarmed test boot: rr_raw* must be refused fail-closed as "bad" with refusal reason.
        for item in &diagnostics_resource[4..8] {
            assert_eq!(item.status, ApplyStatus::Bad, "{item:?}");
            assert!(
                item.error.as_deref().unwrap_or("").contains("VELO_RR_RAW"),
                "{item:?}"
            );
        }
        assert_eq!(diagnostics_resource[8].status, ApplyStatus::Now);
        assert_eq!(
            diagnostics_resource[8].effective.as_deref(),
            Some("verbose")
        );
        assert_eq!(mv_flicker::mode(), 2);
        let bad_mvf = parse_batch(
            "diag.mv_flicker = bogus
",
        );
        let (bad_mvf_resource, _) = apply_batch(&bad_mvf, Some(&mut fresh_state_result));
        assert_eq!(bad_mvf_resource[0].status, ApplyStatus::Bad);
        // Reset diag globals back to defaults.
        dlss::set_rr_mask_mode(dlss::RrMaskMode::Bias);
        rrhit::set_hit_distance_enabled(true);
        rrdecode::set_hit_filter(rrdecode::HitFilter::Bilateral3);
        dlss::ask_rr_preset(None);
        mv_flicker::set_mode(0);

        // Exercise remaining Live + FrameReset settings not covered in the classification test:
        // FrameRate (discrete + arbitrary), HdrPeakNits, HdrPaperWhite, HdrTonemap, FirstPerson,
        // FirstPersonFov, MotionBlurScale, MotionBlurLimit, ScalingMode, Taa, SyncInterval,
        // TextureDetail, TextureBias, PadFirstPerson, DsHaptics, DsTriggers, DsTouchpadMap,
        // PerfOverlayStyle, KbmEnabled, WindowMode, Vignette, Upscaler/UpscalerMode/RayReconstruction/RrMode.
        let sweep = parse_batch(
            "
            display.frame_rate = 60
            display.frame_rate = 90
            display.hdr_peak_nits = 1000
            display.hdr_peak_nits = 813
            display.hdr_paper_white = 250
            display.hdr_paper_white = 475
            display.hdr_tonemap = renodrt
            controls.first_person = on
            controls.first_person_fov = 95
            graphics.motion_blur_scale = 0.5
            graphics.motion_blur_limit = 24
            graphics.scaling_mode = 3/4
            graphics.taa = 1
            display.sync_interval = 2
            graphics.texture_detail = 1 level down
            graphics.texture_bias = 0.5
            controls.pad_first_person = stick_clicks
            controls.ds_haptics = off
            controls.ds_triggers = off
            controls.ds_touchpad_map = off
            ui.perf_overlay_style = classic
            graphics.upscaler = dlss
            graphics.upscaler_mode = balanced
            graphics.ray_reconstruction = on
            graphics.rr_mode = perf
            ",
        );
        let (resource, _) = apply_batch(&sweep, Some(&mut fresh_state_result));
        assert_eq!(resource.len(), 25);
        for item in &resource {
            assert_ne!(
                item.status,
                ApplyStatus::Bad,
                "valid setting should never return bad: {item:?}"
            );
        }
        // Check block-backed FrameReset settings returned Reset (s.live == true):
        assert_eq!(resource[11].key, "graphics.scaling_mode");
        assert_eq!(resource[11].status, ApplyStatus::Reset);
        assert_eq!(resource[12].key, "graphics.taa");
        assert_eq!(resource[12].status, ApplyStatus::Reset);
        assert_eq!(resource[13].key, "display.sync_interval");
        assert_eq!(resource[13].status, ApplyStatus::Reset);
        assert_eq!(velo_gpu::explicit_sync_interval(), Some(2));
        let (off, _) = apply_batch(
            &parse_batch("display.sync_interval = 0\n"),
            Some(&mut fresh_state_result),
        );
        assert_eq!(off[0].status, ApplyStatus::Reset, "{:?}", off[0]);
        assert_eq!(off[0].effective.as_deref(), Some("0"));
        assert_eq!(velo_gpu::explicit_sync_interval(), None);
        velo_gpu::set_sync_interval(sync_before);

        // Verify ray_reconstruction=on rejects non-DLSS upscaler cleanly as "bad".
        let opt_result = overlay::opt(&fresh_state_result, "upscaler").unwrap();
        fresh_state_result.opts[opt_result].wanted = fresh_state_result.opts[opt_result]
            .def
            .choices
            .iter()
            .position(|choice| choice.text == "fsr");
        let rr_bad = parse_batch("graphics.ray_reconstruction = on\n");
        let (rr_resource, _) = apply_batch(&rr_bad, Some(&mut fresh_state_result));
        assert_eq!(rr_resource[0].status, ApplyStatus::Bad);
        assert!(
            rr_resource[0]
                .error
                .as_deref()
                .unwrap_or("")
                .contains("upscaler=dlss")
        );

        super::super::QUEUED.store(false, Ordering::Release);
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn atomic_claim_renames_and_prevents_double_processing() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let folder = scratch("atomic-claim");
        let inbox = folder.join("inbox.txt");
        let processing = processing_path_for(&inbox);

        fs::write(&inbox, "@seq = 401\ngraphics.sharpening = 0.5\n").unwrap();

        let first = try_consume_file(&inbox).expect("first consume must claim and parse");
        assert_eq!(first.seq, Some(401));
        assert_eq!(first.entries.len(), 1);
        assert!(!inbox.exists(), "claimed inbox file must be moved away");
        assert!(
            !processing.exists(),
            "processing file must be deleted after read"
        );

        // Second poll must never double-process.
        assert!(try_consume_file(&inbox).is_none());

        // Verify remove_file_with_retry surfaces an error instead of returning Ok(()) when removal fails.
        let folder_target = folder.join("cannot_remove_as_file");
        fs::create_dir_all(&folder_target).unwrap();
        fs::write(folder_target.join("nested.txt"), "keep").unwrap();
        assert!(
            remove_file_with_retry(&folder_target).is_err(),
            "remove_file_with_retry must return Err when removal fails"
        );

        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn pre_init_batch_defers_until_overlay_state_ready_and_succeeds() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let folder = scratch("pre-init-defer");
        let inbox = folder.join("inbox.txt");
        let finished = done_path_for(&inbox);
        let ini_path = folder.join("settings.ini");

        let mut fresh_state_result = fresh_state(ini_path);
        let mut control = Controller::new();
        let t0 = Instant::now();
        let probe = LiveProbe::now();

        // Batch arrives while OverlaySettings state is still None during boot.
        let mut vec_deque = VecDeque::from([parse_batch(
            "@seq = 501\n@settle_timeout_ms = 2000\ngraphics.sharpening = 0.6\n",
        )]);
        control.poll_present_with(&inbox, 1, t0, probe, None, || vec_deque.pop_front());
        assert!(
            vec_deque.is_empty(),
            "batch should be popped into deferred slot"
        );
        assert!(
            !finished.exists(),
            "must not emit bad immediately before init"
        );

        // Still None at +500ms -> stays deferred, no .done yet.
        control.poll_present_with(
            &inbox,
            2,
            t0 + Duration::from_millis(500),
            probe,
            None,
            || None,
        );
        assert!(
            !finished.exists(),
            "must stay deferred while within @settle_timeout_ms"
        );

        // OverlaySettings initializes at +800ms -> deferred batch applies cleanly!
        control.poll_present_with(
            &inbox,
            3,
            t0 + Duration::from_millis(800),
            probe,
            Some(&mut fresh_state_result),
            || None,
        );
        assert!(
            finished.exists(),
            ".done must be written once state initializes"
        );
        let contents = fs::read_to_string(&finished).unwrap();
        assert!(contents.contains("\"seq\": 501"), "{contents}");
        assert!(contents.contains("\"settled\": true"), "{contents}");
        assert!(contents.contains("\"status\": \"now\""), "{contents}");
        assert!(!contents.contains("\"status\": \"bad\""), "{contents}");

        // Second pre-init batch that NEVER receives state must time out at @settle_timeout_ms.
        let _ = fs::remove_file(&finished);
        let mut q2 = VecDeque::from([parse_batch(
            "@seq = 502\n@settle_timeout_ms = 300\ngraphics.sharpening = 0.4\n",
        )]);
        control.poll_present_with(
            &inbox,
            4,
            t0 + Duration::from_millis(1000),
            probe,
            None,
            || q2.pop_front(),
        );
        assert!(!finished.exists());
        control.poll_present_with(
            &inbox,
            5,
            t0 + Duration::from_millis(1350),
            probe,
            None,
            || None,
        );
        assert!(finished.exists());
        let text2 = fs::read_to_string(&finished).unwrap();
        assert!(text2.contains("\"seq\": 502"), "{text2}");
        assert!(text2.contains("\"settled\": false"), "{text2}");
        assert!(
            text2.contains("settings state is not initialized"),
            "{text2}"
        );

        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn ephemeral_controls_menu_and_blur_scale_do_not_leak_on_subsequent_persisted_write() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let folder = scratch("no-ephemeral-leak");
        let ini_path = folder.join("settings.ini");
        let menu_path = super::super::menu_path(&ini_path);
        let velo_path = folder.join("velo.toml");

        // --- Case 1: Menu/kept key + MotionBlurScale in settings.ini / menu_style.ini (no velo.toml) ---
        let _velo_guard = ActiveVeloGuard(velo_config::active_path());
        velo_config::set_active_path(None);

        let mut fresh_state_result = fresh_state(ini_path.clone());
        let ephem_menu = parse_batch(
            "@persist = false\nui.shader_toast = off\ngraphics.motion_blur_scale = 0.5\n",
        );
        let (resource, _) = apply_batch(&ephem_menu, Some(&mut fresh_state_result));
        assert_eq!(resource[0].status, ApplyStatus::Now);
        assert_eq!(resource[1].status, ApplyStatus::Now);
        assert!(
            !fresh_state_result.store.edited.contains("shader_toast"),
            "ephemeral write must not mark edited"
        );
        assert!(
            store::value(&fresh_state_result, "shader_toast").is_none(),
            "ephemeral write must not mutate store cached values"
        );
        assert!(
            fresh_state_result
                .store
                .ephemeral_opts
                .contains("motion_blur_scale")
        );

        // Now perform a persisted write of a DIFFERENT kept key -> shader_toast must NOT leak into menu_style.ini!
        let persist_other = parse_batch("@persist = true\nui.panel_corner = bottom-left\n");
        let (res2, _) = apply_batch(&persist_other, Some(&mut fresh_state_result));
        assert_eq!(res2[0].status, ApplyStatus::Now);
        let menu_text = fs::read_to_string(&menu_path).unwrap_or_default();
        assert!(
            menu_text.contains("panel_corner = bottom-left"),
            "{menu_text}"
        );
        assert!(
            !menu_text.contains("shader_toast"),
            "ephemeral shader_toast leaked into menu_style.ini: {menu_text}"
        );

        // Now persist MotionBlur toggle via overlay::OverlayHost / overlay::apply + persist -> ephemeral
        // motion_blur_scale must NOT be serialized into settings.ini!
        let mut host = overlay::OverlaySettings;
        {
            let mut state_result = super::super::state();
            // Swap our test state into global state temporarily to test OverlayHost::persist_setting.
            let previous = state_result.replace(fresh_state_result);
            drop(state_result);
            // Choice 2 in BLUR_STEPS is 0.5 (same scale, blur=on).
            let _ = velo_ingame_ui::host::OverlayHost::apply_live_setting(
                &mut host,
                UiSettingId::MotionBlur,
                2,
                velo_ingame_ui::When::Reset,
            );
            let persist_resource = velo_ingame_ui::host::OverlayHost::persist_setting(
                &mut host,
                UiSettingId::MotionBlur,
                2,
            );
            assert!(
                persist_resource.is_ok(),
                "persist MotionBlur failed: {persist_resource:?}"
            );
            let mut state_result = super::super::state();
            fresh_state_result = state_result.take().unwrap();
            *state_result = previous;
        }
        let ini_text = fs::read_to_string(&ini_path).unwrap_or_default();
        assert!(ini_text.contains("motion_blur = on"), "{ini_text}");
        assert!(
            !ini_text.contains("motion_blur_scale"),
            "ephemeral motion_blur_scale leaked into settings.ini: {ini_text}"
        );

        // --- Case 2: Controls keys with @persist = false followed by persisted controls write to velo.toml ---
        fs::write(&velo_path, "[controls]\nsensitivity = 1.0\n").unwrap();
        velo_config::set_active_path(Some(velo_path.clone()));

        // Establish known persisted baseline in mouse store + velo.toml.
        mouse::set_keyboard_driving(false).unwrap();
        mouse::set_profile(mouse::Profile::Modern).unwrap();
        let baseline_enabled = mouse::live_enabled();
        let _ = velo_config::flush_velo_writes_sync();

        // Apply ephemeral controls tweaks via inbox (@persist = false).
        let ephem_control = parse_batch(&format!(
            "@persist = false\ncontrols.kbm_enabled = {}\ncontrols.keyboard_driving = on\ncontrols.preset = classic\n",
            if baseline_enabled { "off" } else { "on" }
        ));
        let (cres, _) = apply_batch(&ephem_control, Some(&mut fresh_state_result));
        for cre in &cres {
            assert_eq!(cre.status, ApplyStatus::Now, "{cre:?}");
        }
        // Live runtime getters reflect ephemeral values.
        assert_eq!(mouse::live_enabled(), !baseline_enabled);
        assert!(mouse::keyboard_driving_wanted());
        assert_eq!(mouse::profile(), mouse::Profile::Classic);

        // Now persist an UNRELATED controls setting (sensitivity) to velo.toml!
        mouse::set_sensitivity(1.75).unwrap();
        let _ = velo_config::flush_velo_writes_sync();

        let velo_text = fs::read_to_string(&velo_path).unwrap();
        let document = velo_config::VeloDocument::parse(&velo_text);
        // Sparse canonical serialization omits default values (`kbm_enabled = true`,
        // `keyboard_driving = false`), so verify the effective persisted values did not
        // absorb the non-default ephemeral overrides.
        assert_eq!(
            document.get_bool("controls", "kbm_enabled").unwrap_or(true),
            baseline_enabled,
            "ephemeral kbm_enabled leaked into velo.toml:\n{velo_text}"
        );
        assert_eq!(
            document
                .get_bool("controls", "keyboard_driving")
                .unwrap_or(false),
            false,
            "ephemeral keyboard_driving leaked into velo.toml:\n{velo_text}"
        );
        assert_ne!(
            document.get("controls", "preset"),
            Some(&velo_config::VeloValue::Str("classic".to_owned())),
            "ephemeral preset=classic leaked into velo.toml:\n{velo_text}"
        );
        // Live runtime getters must STILL reflect the active ephemeral overrides!
        assert_eq!(mouse::live_enabled(), !baseline_enabled);
        assert!(mouse::keyboard_driving_wanted());
        assert_eq!(mouse::profile(), mouse::Profile::Classic);

        mouse::clear_ephemeral_overrides_for_test();
        super::super::QUEUED.store(false, Ordering::Release);
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn unified_inbox_supports_rr_raw_preset_scope_and_ephemeral_isolation() {
        let _lock = TEST_LOCK
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        let folder = scratch("unified-preset-rr-raw");
        let lmb = folder.join("velo.toml");
        let random_seed = "[graphics]\nlod_scale = \"4\"\nupscaler_mode = \"quality\"\n\n[display]\nframe_rate = 90\n";
        fs::write(&lmb, random_seed).unwrap();
        velo_config::set_active_path(Some(lmb.clone()));
        let mut fresh_state_result = fresh_state(folder.join("settings.ini"));

        // 1. @persist = false: graphics.rr_raw and preset = ps5_pro report Start without writing velo.toml;
        //    display.hdr_paper_white = 550 is rejected (aligned 80..=500 range); bare rr_raw is Ambiguous.
        let eph = parse_batch(
            "
            @persist = false
            graphics.rr_raw = on
            preset = ps5_pro
            preset = does_not_exist
            display.hdr_paper_white = 550
            rr_raw = 1
            ",
        );
        let (resource, _) = apply_batch(&eph, Some(&mut fresh_state_result));
        assert_eq!(resource[0].key, "graphics.rr_raw");
        assert_eq!(resource[0].status, ApplyStatus::Start);
        assert_eq!(resource[1].key, "preset");
        assert_eq!(resource[1].status, ApplyStatus::Start);
        assert_eq!(resource[1].effective.as_deref(), Some("ps5_pro"));
        assert_eq!(resource[2].status, ApplyStatus::Bad);
        assert_eq!(resource[3].status, ApplyStatus::Bad);
        assert_eq!(resource[4].status, ApplyStatus::Bad);
        assert!(
            resource[4]
                .error
                .as_deref()
                .unwrap_or("")
                .contains("ambiguous")
        );
        assert_eq!(
            fs::read_to_string(&lmb).unwrap(),
            random_seed,
            "@persist = false must not mutate velo.toml"
        );

        // 2. @persist = true: graphics.rr_raw persists to velo.toml.
        let batch = parse_batch("@persist = true\ngraphics.rr_raw = on\n");
        let (r1, _) = apply_batch(&batch, Some(&mut fresh_state_result));
        assert_eq!(r1[0].status, ApplyStatus::Start);
        let after_rr = velo_settings_core::toml::VeloDoc::parse(&fs::read_to_string(&lmb).unwrap());
        assert_eq!(
            after_rr.get("graphics", "rr_raw"),
            Some(&VeloValue::Bool(true))
        );

        // 3. @persist = true: PS5 Pro enables Beer RR, clears leaked LOD scale,
        //    and preserves the user's frame rate cap.
        let p2 = parse_batch("@persist = true\npreset = ps5_pro\n");
        let (r2, _) = apply_batch(&p2, Some(&mut fresh_state_result));
        assert_eq!(r2[0].status, ApplyStatus::Start);
        assert_eq!(r2[0].effective.as_deref(), Some("ps5_pro"));
        let after_preset =
            velo_settings_core::toml::VeloDoc::parse(&fs::read_to_string(&lmb).unwrap());
        assert_eq!(
            after_preset.get("graphics", "lod_scale"),
            None,
            "preset must clear leaked lod_scale"
        );
        assert_eq!(
            after_preset.get("graphics", "rr_raw"),
            Some(&VeloValue::Bool(true))
        );
        assert_eq!(
            after_preset
                .get("graphics", "rt_ultra")
                .and_then(VeloValue::as_str),
            Some("crisp")
        );
        assert_eq!(
            after_preset
                .get("graphics", "rr_rt_blend")
                .and_then(VeloValue::as_str),
            Some("off")
        );
        assert_eq!(
            after_preset
                .get("meta", "profile")
                .and_then(VeloValue::as_str),
            Some("ps5_pro")
        );
        assert_eq!(
            after_preset.get("display", "frame_rate"),
            Some(&VeloValue::Int(90)),
            "UserPersonal frame_rate must survive preset switch"
        );

        velo_config::set_active_path(None);
        let _ = fs::remove_dir_all(&folder);
    }
}
