//! Atomic JSON startup & shader-prewarm progress writer (`--progress-file` / `VELO_PROGRESS_FILE`).
//!
//! Polled by `velo-launcher.exe` on the Launching screen until `phase == "window_ready"`.
//! Zero external dependencies; writes atomically via sibling temp file + `sync_all` + replace,
//! throttled to ~4 Hz within the same phase and immediate on phase transitions.

use std::env;
use std::fs;
use std::fs::File;
use std::io;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const THROTTLE: Duration = Duration::from_millis(250);

struct ProgressState {
    path: PathBuf,
    last_phase: String,
    last_sent: Option<Instant>,
}

static STATE: Mutex<Option<ProgressState>> = Mutex::new(None);
static WINDOW_READY_EMITTED: AtomicBool = AtomicBool::new(false);
static NONCE: AtomicU64 = AtomicU64::new(1);

/// Initializes the progress writer from `VELO_PROGRESS_FILE` if set and non-empty.
pub fn init_from_env() {
    let file_path = env::var_os("VELO_PROGRESS_FILE")
        .map(PathBuf::from)
        .filter(|item| !item.as_os_str().is_empty());
    set_path(file_path);
}

/// Sets (or clears) the active progress JSON output path.
pub fn set_path(file_path: Option<PathBuf>) {
    let mut lock_guard = STATE.lock().unwrap_or_else(|error| error.into_inner());
    *lock_guard = file_path.map(|this_file_path| ProgressState {
        path: this_file_path,
        last_phase: String::new(),
        last_sent: None,
    });
    WINDOW_READY_EMITTED.store(false, Ordering::Relaxed);
}

/// Formats a single progress JSON payload.
pub fn format_json(phase: &str, finished: u64, total: u64, notice: &str, pid: u32) -> String {
    let mut output = String::with_capacity(128);
    output.push_str("{\"phase\":\"");
    push_json_escaped(&mut output, phase);
    output.push_str("\",\"done\":");
    output.push_str(&finished.to_string());
    output.push_str(",\"total\":");
    output.push_str(&total.to_string());
    output.push_str(",\"message\":\"");
    push_json_escaped(&mut output, notice);
    output.push_str("\",\"pid\":");
    output.push_str(&pid.to_string());
    output.push('}');
    output
}

fn push_json_escaped(contents: &mut String, this_text: &str) {
    for character in this_text.chars() {
        match character {
            '"' => contents.push_str("\\\""),
            '\\' => contents.push_str("\\\\"),
            '\n' => contents.push_str("\\n"),
            '\r' => contents.push_str("\\r"),
            '\t' => contents.push_str("\\t"),
            this_character if (this_character as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(contents, "\\u{:04x}", this_character as u32);
            }
            another => contents.push(another),
        }
    }
}

/// Emits a progress update if a progress file is configured.
/// Phase transitions and completion (`total > 0 && done >= total`) flush immediately;
/// repeated updates within the same phase are throttled to ~4 Hz.
pub fn emit(phase: &str, done: u64, total: u64, notice: &str) {
    let path = {
        let mut lock_guard = STATE
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        let Some(current_state) = lock_guard.as_mut() else {
            return;
        };
        let current_time = Instant::now();
        let phase_changed = current_state.last_phase != phase;
        let finished = total > 0 && done >= total;
        let throttle_ok = current_state
            .last_sent
            .is_none_or(|previous| current_time.duration_since(previous) >= THROTTLE);
        if !phase_changed && !finished && !throttle_ok {
            return;
        }
        current_state.last_phase.clear();
        current_state.last_phase.push_str(phase);
        current_state.last_sent = Some(current_time);
        current_state.path.clone()
    };

    let json = format_json(phase, done, total, notice, process::id());
    if let Err(e) = write_atomic(&path, json.as_bytes()) {
        tracing::debug!(path = %path.display(), error = %e, "progress file write skipped");
    }
}

/// Emits `"window_ready"` once when the game window presents its first frame.
pub fn emit_window_ready_once() {
    if !WINDOW_READY_EMITTED.swap(true, Ordering::AcqRel) {
        emit("window_ready", 1, 1, "Game window ready");
    }
}

fn write_atomic(file_path: &Path, raw_bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = file_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let name = file_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("progress.json");
    let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
    let scratch = file_path.with_file_name(format!("{name}.tmp.{}.{nonce}", process::id()));
    let resource = (|| -> io::Result<()> {
        let mut file = File::create(&scratch)?;
        file.write_all(raw_bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = resource {
        let _ = fs::remove_file(&scratch);
        return Err(error);
    }
    if let Err(error) = replace_file(&scratch, file_path) {
        let _ = fs::remove_file(&scratch);
        return Err(error);
    }
    Ok(())
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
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
    // SAFETY: NUL-terminated UTF-16 paths valid for the duration of the Win32 call.
    let succeeded = unsafe {
        MoveFileExW(
            source_w.as_ptr(),
            target_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_valid_escaped_json_and_emits_atomically() {
        let format_json_result = format_json(
            "prewarm",
            412,
            1280,
            "Warming \"shaders\" (412 / 1280)...",
            12345,
        );
        assert_eq!(
            format_json_result,
            r#"{"phase":"prewarm","done":412,"total":1280,"message":"Warming \"shaders\" (412 / 1280)...","pid":12345}"#
        );

        let folder = std::env::temp_dir().join(format!("velo-prog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let file_path = folder.join("prewarm-progress.json");
        set_path(Some(file_path.clone()));

        emit("starting", 0, 0, "Starting engine...");
        let text1 = std::fs::read_to_string(&file_path).unwrap();
        assert!(text1.contains("\"phase\":\"starting\""), "{text1}");

        emit("loading_cache", 10, 100, "Loading cache...");
        let text2 = std::fs::read_to_string(&file_path).unwrap();
        assert!(text2.contains("\"phase\":\"loading_cache\""), "{text2}");
        assert!(text2.contains("\"done\":10,\"total\":100"), "{text2}");

        emit_window_ready_once();
        let text3 = std::fs::read_to_string(&file_path).unwrap();
        assert!(text3.contains("\"phase\":\"window_ready\""), "{text3}");

        set_path(None);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
