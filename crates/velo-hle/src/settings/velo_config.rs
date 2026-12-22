//! Unified v0.7.0 `velo.toml` parser, lossless atomic serializer, and engine-mapping helpers.
//!
//! Zero external dependencies (`Cargo.lock` stays untouched). Preserves unknown sections and
//! unknown keys losslessly, tolerates Notepad hand-edits (UTF-8 BOM, `#`/`;` comments,
//! unescaped Windows backslashes inside `"..."`, unquoted tokens, `on`/`off`/`1`/`0` bools),
//! and serializes strictly valid TOML v1.0 with `'...'` literal strings for Windows paths.

use super::SETTINGS;
use super::canonical;
use super::canonical::Canonical;
use super::env_value;
use crate::modules::gameinput;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::io::Write;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::Builder;
use std::time::{Duration, Instant};
use velo_gpu::frame::UNFOCUSED_FPS_VAR;
use velo_settings_core::registry;
use velo_settings_core::registry::SettingId;

/// Canonical section ordering for deterministic TOML output.
pub const CANONICAL_SECTIONS: &[&str] = &[
    "meta",
    "display",
    "graphics",
    "graphics.game",
    "controls",
    "controls.bindings",
    "addons",
    "ui",
    "achievements",
    "overrides",
];

/// Heatwave pipeline shader hashes skipped when `[graphics] heatwave = false`.
pub const HEATWAVE_SKIP_HASHES: &[&str] =
    &["0ae87df57872cddb", "a9f81cb27f8acf70", "731a39171b568298"];

static ACTIVE_CONFIG_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static IO_LOCK: Mutex<()> = Mutex::new(());
static READ_ONLY: Mutex<Option<PathBuf>> = Mutex::new(None);
static TMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// Sets (or clears) the active `velo.toml` path for this process.
pub fn set_active_path(file_path: Option<PathBuf>) {
    *ACTIVE_CONFIG_PATH
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = file_path;
}

/// Returns the active `velo.toml` path if `--config` or `VELO_CONFIG` enabled unified config.
pub fn active_path() -> Option<PathBuf> {
    ACTIVE_CONFIG_PATH
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// Resolves `--config <path>` with `VELO_CONFIG` env var fallback.
pub fn resolve_active_path(cli_config: Option<&Path>) -> Option<PathBuf> {
    if let Some(this_cli_config) = cli_config {
        if !this_cli_config.as_os_str().is_empty() {
            return Some(this_cli_config.to_path_buf());
        }
    }
    env::var_os("VELO_CONFIG")
        .map(PathBuf::from)
        .filter(|item| !item.as_os_str().is_empty())
}

#[derive(Clone, Debug, PartialEq)]
pub enum VeloValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<String>),
}

impl VeloValue {
    pub fn as_str(&self) -> Option<String> {
        match self {
            VeloValue::Str(contents) => Some(contents.clone()),
            VeloValue::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
            VeloValue::Int(int) => Some(int.to_string()),
            VeloValue::Float(float) => Some(format_float(*float)),
            VeloValue::Array(_) => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            VeloValue::Bool(b) => Some(*b),
            VeloValue::Int(0) => Some(false),
            VeloValue::Int(1) => Some(true),
            VeloValue::Str(contents) => parse_tolerant_bool(contents),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            VeloValue::Int(int) => Some(*int),
            VeloValue::Float(float) if float.is_finite() => Some(float.round() as i64),
            VeloValue::Str(contents) => contents.trim().parse::<i64>().ok(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            VeloValue::Float(float) if float.is_finite() => Some(*float),
            VeloValue::Int(int) => Some(*int as f64),
            VeloValue::Str(contents) => contents
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|item| item.is_finite()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<Vec<String>> {
        match self {
            VeloValue::Array(items) => Some(items.clone()),
            VeloValue::Str(contents) => {
                let items: Vec<String> = contents
                    .split(',')
                    .map(|item| item.trim().to_owned())
                    .filter(|item| !item.is_empty())
                    .collect();
                Some(items)
            }
            _ => None,
        }
    }
}

pub fn parse_tolerant_bool(contents: &str) -> Option<bool> {
    match contents.trim().to_ascii_lowercase().as_str() {
        "true" | "on" | "1" | "yes" => Some(true),
        "false" | "off" | "0" | "no" => Some(false),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct VeloSection {
    name: String,
    entries: Vec<(String, VeloValue)>,
}

/// Lossless, ordered TOML-subset document preserving unknown sections and keys.
#[derive(Clone, Debug, Default)]
pub struct VeloDocument {
    sections: Vec<VeloSection>,
    canonical: Option<Box<Canonical>>,
}

impl PartialEq for VeloDocument {
    fn eq(&self, another: &Self) -> bool {
        self.sections == another.sections
    }
}

impl VeloDocument {
    pub fn new() -> Self {
        Self::default()
    }

    /// Tolerant parser for `velo.toml` supporting UTF-8 BOM, `#`/`;` comments,
    /// `[section]`/`[section.sub]`, `'...'` literal strings, Windows-backslash-tolerant
    /// `"..."` strings, unquoted tokens, numbers, booleans, and string arrays.
    pub fn parse(contents: &str) -> Self {
        let contents = contents.strip_prefix('\u{FEFF}').unwrap_or(contents);
        let mut document = Self::new();
        let mut current_section = String::new();

        for raw_line in contents.lines() {
            let text_line = strip_comment_outside_quotes(raw_line).trim();
            if text_line.is_empty() {
                continue;
            }
            if text_line.starts_with('[')
                && text_line.ends_with(']')
                && !text_line.starts_with("[[")
            {
                let name = text_line[1..text_line.len() - 1].trim();
                if !name.is_empty() {
                    current_section = name.to_owned();
                    document.ensure_section(&current_section);
                }
                continue;
            }
            let Some((raw_key, raw_value)) = split_key_value(text_line) else {
                continue;
            };
            let lookup_key = unquote_key(raw_key.trim());
            if lookup_key.is_empty() {
                continue;
            }
            let value = parse_value(raw_value.trim());
            document.set(&current_section, &lookup_key, value);
        }
        document
    }

    pub fn load_file(file_path: &Path) -> io::Result<Self> {
        if let Some(document) = async_dirty_doc(file_path) {
            return Ok(document);
        }
        let contents = fs::read_to_string(file_path)?;
        Ok(Self::from_file_text(&contents))
    }

    /// Parses `velo.toml` text in any supported layout into the engine view of its canonical form.
    pub fn from_file_text(contents: &str) -> Self {
        canonical::load(contents)
    }

    /// Canonical `velo.toml` text with this document's edits folded onto the loaded file.
    pub fn to_file_text(&self) -> String {
        canonical::save(self)
    }

    /// This document in the shared canonical model, with every edit folded in.
    pub fn canonical_doc(&self) -> velo_settings_core::toml::VeloDoc {
        velo_settings_core::toml::VeloDoc::parse(&self.to_file_text())
    }

    pub(super) fn set_canonical(&mut self, canonical: Canonical) {
        self.canonical = Some(Box::new(canonical));
    }

    pub(super) fn canonical(&self) -> Option<&Canonical> {
        self.canonical.as_deref()
    }

    pub(super) fn changed_since(
        &self,
        earlier: &VeloDocument,
    ) -> Vec<(String, String, Option<VeloValue>)> {
        let mut changes = Vec::new();
        for section in &self.sections {
            for (lookup_key, value) in &section.entries {
                if earlier.get(&section.name, lookup_key) != Some(value) {
                    changes.push((
                        section.name.clone(),
                        lookup_key.clone(),
                        Some(value.clone()),
                    ));
                }
            }
        }
        for section in &earlier.sections {
            for (lookup_key, _) in &section.entries {
                if self.get(&section.name, lookup_key).is_none() {
                    changes.push((section.name.clone(), lookup_key.clone(), None));
                }
            }
        }
        changes
    }

    fn ensure_section(&mut self, section: &str) -> usize {
        if let Some(index) = self
            .sections
            .iter()
            .position(|this_section| this_section.name == section)
        {
            index
        } else {
            self.sections.push(VeloSection {
                name: section.to_owned(),
                entries: Vec::new(),
            });
            self.sections.len() - 1
        }
    }

    pub fn get(&self, section: &str, lookup_key: &str) -> Option<&VeloValue> {
        self.sections
            .iter()
            .find(|this_section| this_section.name == section)?
            .entries
            .iter()
            .find(|(k, _)| k == lookup_key)
            .map(|(_, v)| v)
    }

    pub fn get_str(&self, section: &str, lookup_key: &str) -> Option<String> {
        self.get(section, lookup_key).and_then(VeloValue::as_str)
    }

    pub fn get_bool(&self, section: &str, lookup_key: &str) -> Option<bool> {
        self.get(section, lookup_key).and_then(VeloValue::as_bool)
    }

    pub fn get_i64(&self, section: &str, lookup_key: &str) -> Option<i64> {
        self.get(section, lookup_key).and_then(VeloValue::as_i64)
    }

    pub fn get_f64(&self, section: &str, lookup_key: &str) -> Option<f64> {
        self.get(section, lookup_key).and_then(VeloValue::as_f64)
    }

    pub fn get_array(&self, section: &str, lookup_key: &str) -> Option<Vec<String>> {
        self.get(section, lookup_key).and_then(VeloValue::as_array)
    }

    pub fn set(&mut self, section: &str, lookup_key: &str, value: VeloValue) {
        let index = self.ensure_section(section);
        let entries = &mut self.sections[index].entries;
        if let Some((_, existing)) = entries.iter_mut().find(|(k, _)| k == lookup_key) {
            *existing = value;
        } else {
            entries.push((lookup_key.to_owned(), value));
        }
    }

    pub fn remove(&mut self, section: &str, lookup_key: &str) {
        if let Some(sec) = self
            .sections
            .iter_mut()
            .find(|this_section| this_section.name == section)
        {
            sec.entries.retain(|(k, _)| k != lookup_key);
        }
    }

    pub fn clear_section(&mut self, section: &str) -> bool {
        if let Some(sec) = self
            .sections
            .iter_mut()
            .find(|this_section| this_section.name == section)
        {
            let had = !sec.entries.is_empty();
            sec.entries.clear();
            had
        } else {
            false
        }
    }

    pub fn section_entries(&self, section: &str) -> Vec<(&str, &VeloValue)> {
        self.sections
            .iter()
            .find(|this_section| this_section.name == section)
            .map(|this_section| {
                this_section
                    .entries
                    .iter()
                    .map(|(k, v)| (k.as_str(), v))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Strict valid TOML v1.0 serializer preserving unknown sections and keys losslessly.
    pub fn serialize(&self) -> String {
        let mut output = String::new();
        let mut emitted = Vec::new();

        if let Some(root) = self.sections.iter().find(|section| section.name.is_empty()) {
            for (k, v) in &root.entries {
                output.push_str(&format_key(k));
                output.push_str(" = ");
                output.push_str(&format_value(v));
                output.push('\n');
            }
            if !root.entries.is_empty() {
                emitted.push("");
            }
        }

        for &sec_name in CANONICAL_SECTIONS {
            if let Some(sec) = self
                .sections
                .iter()
                .find(|section| section.name == sec_name)
            {
                if sec.entries.is_empty() {
                    continue;
                }
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push('[');
                output.push_str(&sec.name);
                output.push_str("]\n");
                for (k, v) in &sec.entries {
                    output.push_str(&format_key(k));
                    output.push_str(" = ");
                    output.push_str(&format_value(v));
                    output.push('\n');
                }
                emitted.push(sec_name);
            }
        }

        for sec in &self.sections {
            if sec.name.is_empty() || sec.entries.is_empty() || emitted.contains(&sec.name.as_str())
            {
                continue;
            }
            if !output.is_empty() {
                output.push('\n');
            }
            output.push('[');
            output.push_str(&sec.name);
            output.push_str("]\n");
            for (k, v) in &sec.entries {
                output.push_str(&format_key(k));
                output.push_str(" = ");
                output.push_str(&format_value(v));
                output.push('\n');
            }
        }

        output
    }

    /// Atomically writes `self` to `path` via sibling temp file + `sync_all` + replace.
    pub fn save_atomic(&self, file_path: &Path) -> io::Result<()> {
        let contents = self.to_file_text();
        write_atomic_bytes(file_path, contents.as_bytes())
    }
}

const ASYNC_COALESCE_DELAY: Duration = Duration::from_millis(250);
const ASYNC_ERROR_BACKOFF_INITIAL: Duration = Duration::from_secs(2);
const ASYNC_ERROR_BACKOFF_MAX: Duration = Duration::from_secs(30);

struct AsyncSlot {
    doc: VeloDocument,
    base: VeloDocument,
    dirty: bool,
    generation: u64,
    flushed_generation: u64,
    flush_count: u64,
    deadline: Instant,
    consecutive_errors: u32,
    backoff_until: Option<Instant>,
}

fn error_backoff_delay(consecutive_errors: u32, initial: Duration, maximum: Duration) -> Duration {
    let shift = consecutive_errors.saturating_sub(1).min(16);
    let mult = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
    initial.saturating_mul(mult).min(maximum)
}

fn record_async_write_error(
    writer: &AsyncWriter,
    file_path: &Path,
    current_time: Instant,
    initial: Duration,
    maximum: Duration,
) -> Option<(u32, Duration, bool)> {
    let mut lock_guard = writer
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let slot = lock_guard.get_mut(file_path)?;
    if !slot.dirty {
        return None;
    }
    let first_failure = slot.consecutive_errors == 0;
    let backoff_elapsed = slot.backoff_until.is_none_or(|until| current_time >= until);
    let should_warn = first_failure || backoff_elapsed;
    slot.consecutive_errors = slot.consecutive_errors.saturating_add(1);
    let backoff = error_backoff_delay(slot.consecutive_errors, initial, maximum);
    let next_deadline = current_time + backoff;
    slot.deadline = slot.deadline.max(next_deadline);
    slot.backoff_until = Some(next_deadline);
    Some((slot.consecutive_errors, backoff, should_warn))
}

struct AsyncWriter {
    state: Mutex<HashMap<PathBuf, AsyncSlot>>,
    cv: Condvar,
}

static ASYNC_WRITER: OnceLock<Arc<AsyncWriter>> = OnceLock::new();
static ASYNC_FLUSH_COUNT: AtomicU64 = AtomicU64::new(0);

fn async_writer() -> &'static Arc<AsyncWriter> {
    ASYNC_WRITER.get_or_init(|| {
        let writer = Arc::new(AsyncWriter {
            state: Mutex::new(HashMap::new()),
            cv: Condvar::new(),
        });
        let background = Arc::clone(&writer);
        let _ = Builder::new()
            .name("velo-lmb-writer".to_owned())
            .spawn(move || async_writer_loop(&background));
        writer
    })
}

fn async_dirty_doc(file_path: &Path) -> Option<VeloDocument> {
    let writer = ASYNC_WRITER.get()?;
    let lock_guard = writer
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    lock_guard
        .get(file_path)
        .filter(|slot| slot.dirty)
        .map(|slot| slot.doc.clone())
}

#[cfg(test)]
fn slot_flush_count(file_path: &Path) -> u64 {
    ASYNC_WRITER
        .get()
        .and_then(|writer| {
            let lock_guard = writer
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            lock_guard.get(file_path).map(|slot| slot.flush_count)
        })
        .unwrap_or(0)
}

fn flush_slot_under_io_lock_with(
    writer: &AsyncWriter,
    file_path: &Path,
    mut write_fn: impl FnMut(&Path, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let _io = IO_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    loop {
        let snapshot = {
            let lock_guard = writer
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match lock_guard.get(file_path) {
                Some(slot) if slot.dirty => Some((
                    canonical_changes(&slot.base, &slot.doc),
                    slot.doc.clone(),
                    slot.generation,
                )),
                _ => None,
            }
        };
        let Some((edits, flushed_doc, target_gen)) = snapshot else {
            return Ok(());
        };
        let merged = apply_canonical_edits(&disk_doc(file_path)?, edits);
        let contents = merged.to_file_text();
        let resource = write_fn(file_path, contents.as_bytes());
        let mut lock_guard = writer
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(slot) = lock_guard.get_mut(file_path) {
            match &resource {
                Ok(()) => {
                    ASYNC_FLUSH_COUNT.fetch_add(1, Ordering::Relaxed);
                    slot.flush_count = slot.flush_count.saturating_add(1);
                    slot.flushed_generation = slot.flushed_generation.max(target_gen);
                    slot.consecutive_errors = 0;
                    slot.backoff_until = None;
                    if slot.generation == target_gen {
                        let base = VeloDocument::from_file_text(&contents);
                        slot.base = base.clone();
                        slot.doc = base;
                        slot.dirty = false;
                        return Ok(());
                    }
                    rebase(slot, &flushed_doc, &contents);
                }
                Err(_) => return resource,
            }
        } else {
            return resource;
        }
    }
}

fn disk_doc(file_path: &Path) -> io::Result<VeloDocument> {
    match fs::read_to_string(file_path) {
        Ok(contents) => Ok(VeloDocument::from_file_text(&contents)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(VeloDocument::new()),
        Err(error) => Err(error),
    }
}

fn to_core_value(value: &VeloValue) -> velo_settings_core::toml::VeloValue {
    match value {
        VeloValue::Bool(b) => velo_settings_core::toml::VeloValue::Bool(*b),
        VeloValue::Int(int) => velo_settings_core::toml::VeloValue::Int(*int),
        VeloValue::Float(float) => velo_settings_core::toml::VeloValue::Float(*float),
        VeloValue::Str(contents) => velo_settings_core::toml::VeloValue::Str(contents.clone()),
        VeloValue::Array(items) => velo_settings_core::toml::VeloValue::Array(
            items
                .iter()
                .cloned()
                .map(velo_settings_core::toml::VeloValue::Str)
                .collect(),
        ),
    }
}

fn canonical_changes(
    earlier: &VeloDocument,
    later: &VeloDocument,
) -> Vec<(String, String, Option<VeloValue>)> {
    let before_raw = VeloDocument::parse(&earlier.to_file_text());
    let after_raw = VeloDocument::parse(&later.to_file_text());
    after_raw.changed_since(&before_raw)
}

fn apply_canonical_edits(
    disk: &VeloDocument,
    edits: Vec<(String, String, Option<VeloValue>)>,
) -> VeloDocument {
    if edits.is_empty() {
        return disk.clone();
    }
    let mut canonical = disk.canonical_doc();
    for (section, lookup_key, value) in edits {
        match value {
            Some(value) => canonical.set(&section, &lookup_key, to_core_value(&value)),
            None => {
                canonical.remove(&section, &lookup_key);
            }
        }
    }
    VeloDocument::from_file_text(&canonical.to_toml())
}

fn rebase(slot: &mut AsyncSlot, flushed_doc: &VeloDocument, stored: &str) {
    let base = VeloDocument::from_file_text(stored);
    let document = apply_canonical_edits(&base, canonical_changes(flushed_doc, &slot.doc));
    slot.base = base;
    slot.doc = document;
}

fn new_slot(document: VeloDocument, deadline: Instant) -> AsyncSlot {
    AsyncSlot {
        base: document.clone(),
        doc: document,
        dirty: false,
        generation: 0,
        flushed_generation: 0,
        flush_count: 0,
        deadline,
        consecutive_errors: 0,
        backoff_until: None,
    }
}

/// Keeps this session from writing `path` because another live velo process owns it.
pub fn refuse_writes(file_path: &Path) {
    *READ_ONLY.lock().unwrap_or_else(|error| error.into_inner()) = Some(file_path.to_path_buf());
}

fn writes_refused(file_path: &Path) -> io::Result<()> {
    match READ_ONLY
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_deref()
    {
        Some(owned) if owned == file_path => Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!(
                "{} belongs to another running velo; settings are read-only this session",
                file_path.display()
            ),
        )),
        _ => Ok(()),
    }
}

fn flush_slot_under_io_lock(writer: &AsyncWriter, file_path: &Path) -> io::Result<()> {
    flush_slot_under_io_lock_with(writer, file_path, write_atomic_bytes)
}

fn async_writer_loop_with(
    writer: &AsyncWriter,
    stop: Option<&AtomicBool>,
    initial_backoff: Duration,
    maximum_backoff: Duration,
    mut write_fn: impl FnMut(&Path, &[u8]) -> io::Result<()>,
    mut on_warn: impl FnMut(&Path, u32, Duration, &io::Error),
) {
    loop {
        let due_paths: Vec<PathBuf> = {
            let mut lock_guard = writer
                .state
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner());
            loop {
                if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    return;
                }
                let current_time = Instant::now();
                let mut due = Vec::new();
                let mut earliest: Option<Instant> = None;
                for (file_path, slot) in lock_guard.iter() {
                    if !slot.dirty {
                        continue;
                    }
                    if current_time >= slot.deadline {
                        due.push(file_path.clone());
                    } else {
                        earliest = Some(earliest.map_or(slot.deadline, |this_earliest| {
                            this_earliest.min(slot.deadline)
                        }));
                    }
                }
                if !due.is_empty() {
                    break due;
                }
                match earliest {
                    Some(deadline) => {
                        let wait = deadline.saturating_duration_since(Instant::now());
                        let (following, _) = writer
                            .cv
                            .wait_timeout(lock_guard, wait)
                            .unwrap_or_else(|this_error| this_error.into_inner());
                        lock_guard = following;
                    }
                    None => {
                        lock_guard = writer
                            .cv
                            .wait(lock_guard)
                            .unwrap_or_else(|this_error| this_error.into_inner());
                    }
                }
            }
        };
        for file_path in due_paths {
            if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return;
            }
            if let Err(error) = flush_slot_under_io_lock_with(writer, &file_path, &mut write_fn) {
                if let Some((failures, backoff, should_warn)) = record_async_write_error(
                    writer,
                    &file_path,
                    Instant::now(),
                    initial_backoff,
                    maximum_backoff,
                ) {
                    if should_warn {
                        on_warn(&file_path, failures, backoff, &error);
                    }
                }
            }
        }
    }
}

fn async_writer_loop(writer: &AsyncWriter) {
    async_writer_loop_with(
        writer,
        None,
        ASYNC_ERROR_BACKOFF_INITIAL,
        ASYNC_ERROR_BACKOFF_MAX,
        write_atomic_bytes,
        |path, failures, backoff, error| {
            tracing::warn!(
                path = %path.display(),
                failures,
                backoff_secs = backoff.as_secs(),
                %error,
                "velo.toml async background write failed; backing off"
            );
        },
    );
}

/// Mutates the in-memory `VeloDocument` for `path` immediately (zero disk flush on the
/// caller thread) and schedules a coalesced atomic disk write (`250 ms` debounce) on a
/// background writer thread.
pub fn update_async_returning<R>(
    file_path: &Path,
    mutate: impl FnOnce(&mut VeloDocument) -> R,
) -> io::Result<R> {
    writes_refused(file_path)?;
    let writer = async_writer();
    let mut lock_guard = writer
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let slot = if let Some(slot) = lock_guard.get_mut(file_path) {
        if !slot.dirty {
            let document = disk_doc(file_path)?;
            slot.base = document.clone();
            slot.doc = document;
        }
        slot
    } else {
        let document = disk_doc(file_path)?;
        lock_guard
            .entry(file_path.to_path_buf())
            .or_insert_with(|| new_slot(document, Instant::now()))
    };
    let result = mutate(&mut slot.doc);
    slot.dirty = true;
    slot.generation = slot.generation.wrapping_add(1);
    slot.deadline = Instant::now() + ASYNC_COALESCE_DELAY;
    drop(lock_guard);
    writer.cv.notify_one();
    Ok(result)
}

/// Mutates `path` in memory and schedules a coalesced atomic background write (`250 ms` debounce).
pub fn update_async(file_path: &Path, mutate: impl FnOnce(&mut VeloDocument)) -> io::Result<()> {
    update_async_returning(file_path, mutate)
}

/// Synchronously flushes all pending coalesced `velo.toml` writes to disk via atomic replace.
/// Safe to call on Settings close and clean process shutdown.
pub fn flush_velo_writes_sync() -> io::Result<()> {
    let Some(writer) = ASYNC_WRITER.get() else {
        return Ok(());
    };
    let dirty_paths: Vec<PathBuf> = {
        let lock_guard = writer
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        lock_guard
            .iter()
            .filter_map(|(file_path, slot)| slot.dirty.then(|| file_path.clone()))
            .collect()
    };
    let mut first_error: Option<io::Error> = None;
    for file_path in dirty_paths {
        if let Err(error) = flush_slot_under_io_lock(writer, &file_path) {
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn update_atomic_with(
    file_path: &Path,
    mutate: impl FnOnce(&mut VeloDocument),
    write_fn: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let _guard = IO_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(writer) = ASYNC_WRITER.get() {
        let (
            contents,
            target_gen,
            flushed_doc,
            previous_doc,
            previous_base,
            previous_dirty,
            was_new,
        ) = {
            let mut current_state = writer
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let was_new = !current_state.contains_key(file_path);
            let disk = disk_doc(file_path)?;
            let slot = current_state
                .entry(file_path.to_path_buf())
                .or_insert_with(|| new_slot(disk.clone(), Instant::now() + ASYNC_COALESCE_DELAY));
            let previous_doc = slot.doc.clone();
            let previous_base = slot.base.clone();
            let previous_dirty = slot.dirty;
            let mut merged = if slot.dirty {
                apply_canonical_edits(&disk, canonical_changes(&slot.base, &slot.doc))
            } else {
                disk.clone()
            };
            mutate(&mut merged);
            let flushed_doc = merged.clone();
            slot.doc = merged;
            slot.base = disk;
            slot.generation = slot.generation.wrapping_add(1);
            let target_gen = slot.generation;
            if !slot.dirty {
                slot.dirty = true;
                slot.deadline = Instant::now() + ASYNC_COALESCE_DELAY;
            }
            let contents = slot.doc.to_file_text();
            (
                contents,
                target_gen,
                flushed_doc,
                previous_doc,
                previous_base,
                previous_dirty,
                was_new,
            )
        };
        let resource = write_fn(file_path, contents.as_bytes());
        let mut current_state = writer
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match resource {
            Ok(()) => {
                if let Some(slot) = current_state.get_mut(file_path) {
                    slot.flushed_generation = slot.flushed_generation.max(target_gen);
                    slot.consecutive_errors = 0;
                    slot.backoff_until = None;
                    if slot.generation == target_gen {
                        let base = VeloDocument::from_file_text(&contents);
                        slot.base = base.clone();
                        slot.doc = base;
                        slot.dirty = false;
                    } else {
                        rebase(slot, &flushed_doc, &contents);
                    }
                }
                Ok(())
            }
            Err(error) => {
                if let Some(slot) = current_state.get_mut(file_path) {
                    if slot.generation == target_gen {
                        if was_new {
                            current_state.remove(file_path);
                        } else {
                            slot.doc = previous_doc;
                            slot.base = previous_base;
                            slot.dirty = previous_dirty;
                        }
                    }
                }
                Err(error)
            }
        }
    } else {
        let mut document = match fs::read_to_string(file_path) {
            Ok(contents) => VeloDocument::from_file_text(&contents),
            Err(error) if error.kind() == ErrorKind::NotFound => VeloDocument::new(),
            Err(error) => return Err(error),
        };
        mutate(&mut document);
        let contents = document.to_file_text();
        write_fn(file_path, contents.as_bytes())
    }
}

/// Atomically loads (or creates) `path`, applies `mutate`, and writes back under `IO_LOCK`.
/// Merges with any pending coalesced async edits for `path` so writes never race or drop.
pub fn update_atomic(file_path: &Path, mutate: impl FnOnce(&mut VeloDocument)) -> io::Result<()> {
    update_atomic_with(file_path, mutate, write_atomic_bytes)
}

/// Like `update_atomic`, but `mutate` edits the shared canonical model, so grouped keys such as
/// `upscaler`, `ray_reconstruction` and `fg_backend` keep exactly the values it gives them.
pub fn update_canonical_atomic(
    file_path: &Path,
    mutate: impl FnOnce(&mut velo_settings_core::toml::VeloDoc),
) -> io::Result<()> {
    update_atomic(file_path, |document| {
        let mut canonical = document.canonical_doc();
        mutate(&mut canonical);
        *document = VeloDocument::from_file_text(&canonical.to_toml());
    })
}

/// `path` in the shared canonical model, pending in-memory edits included; empty when missing.
pub fn canonical_snapshot(file_path: &Path) -> io::Result<velo_settings_core::toml::VeloDoc> {
    match VeloDocument::load_file(file_path) {
        Ok(document) => Ok(document.canonical_doc()),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Ok(velo_settings_core::toml::VeloDoc::new())
        }
        Err(error) => Err(error),
    }
}

/// Writes `bytes` to a sibling temp file, calls `sync_all`, and atomically replaces `path`.
pub fn write_atomic_bytes(file_path: &Path, raw_bytes: &[u8]) -> io::Result<()> {
    writes_refused(file_path)?;
    if let Some(parent) = file_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let file_name = file_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("velo.toml");
    let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let scratch_name = format!("{file_name}.tmp.{}.{nonce}", process::id());
    let scratch_path = file_path.with_file_name(scratch_name);

    let write_resource = (|| -> io::Result<()> {
        let mut file = File::create(&scratch_path)?;
        file.write_all(raw_bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_resource {
        let _ = fs::remove_file(&scratch_path);
        return Err(error);
    }

    if let Err(error) = replace_file_atomic(&scratch_path, file_path) {
        let _ = fs::remove_file(&scratch_path);
        return Err(error);
    }
    Ok(())
}

#[cfg(windows)]
fn replace_file_atomic(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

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
fn replace_file_atomic(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

fn strip_comment_outside_quotes(text_line: &str) -> &str {
    let raw_bytes = text_line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < raw_bytes.len() {
        let byte = raw_bytes[i];
        if in_single {
            if byte == b'\'' {
                in_single = false;
            }
        } else if in_double {
            if byte == b'\\' && i + 1 < raw_bytes.len() {
                if raw_bytes[i + 1] == b'"' || raw_bytes[i + 1] == b'\\' {
                    i += 2;
                    continue;
                }
            } else if byte == b'"' {
                in_double = false;
            }
        } else {
            match byte {
                b'\'' => in_single = true,
                b'"' => in_double = true,
                b'#' | b';' => return &text_line[..i],
                _ => {}
            }
        }
        i += 1;
    }
    text_line
}

fn split_key_value(text_line: &str) -> Option<(&str, &str)> {
    let raw_bytes = text_line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    for (index, &byte) in raw_bytes.iter().enumerate() {
        if in_single {
            if byte == b'\'' {
                in_single = false;
            }
        } else if in_double {
            if byte == b'"' && (index == 0 || raw_bytes[index - 1] != b'\\') {
                in_double = false;
            }
        } else {
            match byte {
                b'\'' => in_single = true,
                b'"' => in_double = true,
                b'=' => return Some((&text_line[..index], &text_line[index + 1..])),
                _ => {}
            }
        }
    }
    None
}

fn unquote_key(contents: &str) -> String {
    if contents.len() >= 2 && contents.starts_with('"') && contents.ends_with('"') {
        parse_double_quoted(&contents[1..contents.len() - 1])
    } else if contents.len() >= 2 && contents.starts_with('\'') && contents.ends_with('\'') {
        contents[1..contents.len() - 1].to_owned()
    } else {
        contents.to_owned()
    }
}

fn parse_double_quoted(nested: &str) -> String {
    let mut output = String::with_capacity(nested.len());
    let mut chars = nested.chars();
    while let Some(char) = chars.next() {
        if char == '\\' {
            match chars.next() {
                Some('"') => output.push('"'),
                Some('\\') => output.push('\\'),
                Some('n') => output.push('\n'),
                Some('r') => output.push('\r'),
                Some('t') => output.push('\t'),
                Some(another) => {
                    output.push('\\');
                    output.push(another);
                }
                None => output.push('\\'),
            }
        } else {
            output.push(char);
        }
    }
    output
}

fn parse_value(contents: &str) -> VeloValue {
    if contents.len() >= 2 && contents.starts_with('\'') && contents.ends_with('\'') {
        return VeloValue::Str(contents[1..contents.len() - 1].to_owned());
    }
    if contents.len() >= 2 && contents.starts_with('"') && contents.ends_with('"') {
        return VeloValue::Str(parse_double_quoted(&contents[1..contents.len() - 1]));
    }
    if contents.starts_with('[') && contents.ends_with(']') {
        return VeloValue::Array(parse_array(&contents[1..contents.len() - 1]));
    }
    let lower = contents.to_ascii_lowercase();
    if lower == "true" {
        return VeloValue::Bool(true);
    }
    if lower == "false" {
        return VeloValue::Bool(false);
    }
    if let Ok(i) = contents.parse::<i64>() {
        return VeloValue::Int(i);
    }
    if contents.contains('.') {
        if let Ok(f) = contents.parse::<f64>() {
            if f.is_finite() {
                return VeloValue::Float(f);
            }
        }
    }
    VeloValue::Str(contents.to_owned())
}

fn parse_array(nested: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = nested.chars().peekable();

    while let Some(char) = chars.next() {
        if in_single {
            if char == '\'' {
                in_single = false;
            }
            current.push(char);
        } else if in_double {
            if char == '\\' {
                current.push(char);
                if let Some(following) = chars.next() {
                    current.push(following);
                }
            } else {
                if char == '"' {
                    in_double = false;
                }
                current.push(char);
            }
        } else {
            match char {
                '\'' => {
                    in_single = true;
                    current.push(char);
                }
                '"' => {
                    in_double = true;
                    current.push(char);
                }
                ',' => {
                    push_array_item(&mut items, current.trim());
                    current.clear();
                }
                _ => current.push(char),
            }
        }
    }
    push_array_item(&mut items, current.trim());
    items
}

fn push_array_item(items: &mut Vec<String>, token: &str) {
    if token.is_empty() {
        return;
    }
    match parse_value(token) {
        VeloValue::Str(contents) => items.push(contents),
        value => {
            if let Some(this_value) = value.as_str() {
                items.push(this_value);
            }
        }
    }
}

fn format_key(lookup_key: &str) -> String {
    let bare_ok = !lookup_key.is_empty()
        && lookup_key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if bare_ok {
        lookup_key.to_owned()
    } else {
        format_string(lookup_key)
    }
}

fn format_string(contents: &str) -> String {
    let has_bs = contents.contains('\\');
    let has_sq = contents.contains('\'');
    let has_control = contents.contains('\n') || contents.contains('\r') || contents.contains('\t');
    if has_bs && !has_sq && !has_control {
        format!("'{contents}'")
    } else {
        let mut output = String::with_capacity(contents.len() + 2);
        output.push('"');
        for character in contents.chars() {
            match character {
                '\\' => output.push_str("\\\\"),
                '"' => output.push_str("\\\""),
                '\n' => output.push_str("\\n"),
                '\r' => output.push_str("\\r"),
                '\t' => output.push_str("\\t"),
                another => output.push(another),
            }
        }
        output.push('"');
        output
    }
}

fn format_float(amount: f64) -> String {
    if !amount.is_finite() {
        return "0.00".to_owned();
    }
    let scaled = amount * 100.0;
    if (scaled - scaled.round()).abs() < 1e-6 {
        format!("{amount:.2}")
    } else {
        let s = format!("{amount}");
        if s.contains('.') { s } else { format!("{s}.0") }
    }
}

fn format_value(velo_value: &VeloValue) -> String {
    match velo_value {
        VeloValue::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        VeloValue::Int(int) => int.to_string(),
        VeloValue::Float(float) => format_float(*float),
        VeloValue::Str(contents) => format_string(contents),
        VeloValue::Array(items) => {
            if items.is_empty() {
                "[]".to_owned()
            } else {
                let joined: Vec<String> = items.iter().map(|item| format_string(item)).collect();
                format!("[{}]", joined.join(", "))
            }
        }
    }
}

/// Canonical `(section, key)` where a `velo-game::settings::SETTINGS` key lives in `velo.toml`.
pub fn game_setting_location<'a>(lookup_key: &'a str) -> (&'static str, &'a str) {
    match lookup_key {
        "resolution" | "frame_rate" | "hdr_peak_nits" => ("display", lookup_key),
        "hdr_game_nits" => ("display", "hdr_paper_white"),
        "first_person" | "first_person_fov" => ("controls", lookup_key),
        "upscaler"
        | "upscaler_mode"
        | "rr_mode"
        | "frame_generator"
        | "frame_generation"
        | "reflex"
        | "vram_limit"
        | "tree_tessellation_enabled" => ("graphics", lookup_key),
        _ => ("graphics.game", lookup_key),
    }
}

/// Whole degrees `[controls] first_person_fov` accepts; `0` and anything else keep the game's own FOV.
pub const FIRST_PERSON_FOV_DEGREES: RangeInclusive<i64> = 60..=120;

/// Canonical `(section, key, engine_key)` for canonical game settings outside `[graphics.game]`.
pub const CANONICAL_GAME_KEYS: &[(&str, &str, &str)] = &[
    ("display", "resolution", "resolution"),
    ("display", "frame_rate", "frame_rate"),
    ("display", "hdr_peak_nits", "hdr_peak_nits"),
    ("display", "hdr_paper_white", "hdr_game_nits"),
    ("controls", "first_person", "first_person"),
    ("controls", "first_person_fov", "first_person_fov"),
    ("graphics", "upscaler", "upscaler"),
    ("graphics", "upscaler_mode", "upscaler_mode"),
    ("graphics", "rr_mode", "rr_mode"),
    ("graphics", "frame_generator", "frame_generator"),
    ("graphics", "frame_generation", "frame_generation"),
    ("graphics", "reflex", "reflex"),
    ("graphics", "vram_limit", "vram_limit"),
    (
        "graphics",
        "tree_tessellation_enabled",
        "tree_tessellation_enabled",
    ),
];

/// Converts an `velo.toml` value for a `SETTINGS` key into the text token expected by
/// `settings::parse(def, text)`. Returns `None` when the key should remain at engine default.
pub fn toml_to_engine_game_value(lookup_key: &str, velo_value: &VeloValue) -> Option<String> {
    match lookup_key {
        "resolution" => {
            let value = velo_value.as_str()?;
            let trim_result = value.trim();
            if trim_result.is_empty()
                || trim_result.eq_ignore_ascii_case("match_monitor")
                || trim_result.eq_ignore_ascii_case("default")
            {
                None
            } else {
                Some(trim_result.to_ascii_lowercase())
            }
        }
        "frame_rate" => {
            if let Some(i64) = velo_value.as_i64() {
                if i64 == 0 {
                    Some("unlimited".to_owned())
                } else {
                    Some(i64.to_string())
                }
            } else {
                let value = velo_value.as_str()?;
                let trim_result = value.trim();
                if trim_result.is_empty()
                    || trim_result == "0"
                    || trim_result.eq_ignore_ascii_case("unlimited")
                {
                    Some("unlimited".to_owned())
                } else {
                    Some(trim_result.to_owned())
                }
            }
        }
        "sync_interval" if velo_value.as_i64() == Some(0) => None,
        "hdr_peak_nits" => {
            if let Some(i64) = velo_value.as_i64() {
                if i64 <= 0 {
                    Some("display".to_owned())
                } else {
                    Some(i64.to_string())
                }
            } else {
                let value = velo_value.as_str()?;
                let trim_result = value.trim();
                if trim_result.is_empty()
                    || trim_result == "0"
                    || trim_result.eq_ignore_ascii_case("display")
                {
                    Some("display".to_owned())
                } else {
                    Some(trim_result.to_owned())
                }
            }
        }
        "hdr_game_nits" => {
            if let Some(i64) = velo_value.as_i64() {
                if (80..=500).contains(&i64) {
                    Some(i64.to_string())
                } else {
                    None
                }
            } else {
                let value = velo_value.as_str()?;
                let trim_result = value.trim();
                if trim_result.is_empty() || trim_result.eq_ignore_ascii_case("default") {
                    None
                } else {
                    Some(trim_result.to_owned())
                }
            }
        }
        "upscaler_mode" => {
            let value = velo_value.as_str()?;
            match value.trim().to_ascii_lowercase().as_str() {
                "" | "default" => None,
                "ultra-perf" | "ultra_perf" | "ultra performance" => {
                    Some("ultra performance".to_owned())
                }
                "perf" | "performance" => Some("performance".to_owned()),
                "ultra-quality" | "ultra_quality" | "ultra quality" => {
                    Some("ultra quality".to_owned())
                }
                ascii_lowercase => Some(ascii_lowercase.to_owned()),
            }
        }
        "rr_mode" => {
            let value = velo_value.as_str()?;
            match value.trim().to_ascii_lowercase().as_str() {
                "" | "default" | "auto" => None,
                "ultra-perf" | "ultra_perf" | "ultra performance" => {
                    Some("ultra performance".to_owned())
                }
                "perf" | "performance" => Some("performance".to_owned()),
                ascii_lowercase => Some(ascii_lowercase.to_owned()),
            }
        }
        "vram_limit" => {
            let value = velo_value.as_str()?;
            let ascii_lowercase = value.trim().to_ascii_lowercase();
            if ascii_lowercase.is_empty()
                || ascii_lowercase == "off"
                || ascii_lowercase == "0"
                || ascii_lowercase == "default"
            {
                Some("off".to_owned())
            } else if ascii_lowercase.ends_with('%') {
                Some(ascii_lowercase)
            } else {
                Some(format!("{ascii_lowercase}%"))
            }
        }
        "frame_generator"
            if velo_value
                .as_str()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("off")) =>
        {
            None
        }
        "first_person_fov" => {
            let degrees = velo_value.as_i64()?;
            FIRST_PERSON_FOV_DEGREES
                .contains(&degrees)
                .then(|| degrees.to_string())
        }
        "tree_tessellation_enabled" | "motion_blur" | "first_person" => {
            let as_bool_result = velo_value.as_bool()?;
            Some(if as_bool_result { "on" } else { "off" }.to_owned())
        }
        _ => {
            if let VeloValue::Bool(enabled) = velo_value {
                return Some(if *enabled { "on" } else { "off" }.to_owned());
            }
            let value = velo_value.as_str()?;
            let trim_result = value.trim();
            if trim_result.is_empty() || trim_result.eq_ignore_ascii_case("default") {
                None
            } else {
                Some(trim_result.to_owned())
            }
        }
    }
}

/// Converts an engine `SETTINGS` text choice into the canonical `VeloValue` for `velo.toml`.
/// Returns `None` when a `[graphics.game]` key is reset to `"default"` (remove from file).
pub fn engine_game_value_to_toml(lookup_key: &str, contents: &str) -> Option<VeloValue> {
    let trim_result = contents.trim();
    match lookup_key {
        "resolution" => {
            if trim_result.is_empty() || trim_result.eq_ignore_ascii_case("default") {
                Some(VeloValue::Str("match_monitor".to_owned()))
            } else {
                Some(VeloValue::Str(trim_result.to_ascii_lowercase()))
            }
        }
        "frame_rate" => {
            if trim_result.is_empty()
                || trim_result.eq_ignore_ascii_case("default")
                || trim_result.eq_ignore_ascii_case("unlimited")
            {
                Some(VeloValue::Int(0))
            } else if let Ok(n) = trim_result.parse::<i64>() {
                Some(VeloValue::Int(n))
            } else {
                Some(VeloValue::Str(trim_result.to_owned()))
            }
        }
        "hdr_peak_nits" => {
            if trim_result.is_empty()
                || trim_result.eq_ignore_ascii_case("default")
                || trim_result.eq_ignore_ascii_case("display")
            {
                Some(VeloValue::Int(0))
            } else if let Ok(n) = trim_result.parse::<i64>() {
                Some(VeloValue::Int(n))
            } else {
                Some(VeloValue::Str(trim_result.to_owned()))
            }
        }
        "hdr_game_nits" => {
            if trim_result.is_empty() || trim_result.eq_ignore_ascii_case("default") {
                Some(VeloValue::Int(203))
            } else if let Ok(n) = trim_result.parse::<i64>() {
                Some(VeloValue::Int(n))
            } else {
                Some(VeloValue::Str(trim_result.to_owned()))
            }
        }
        "upscaler" => {
            if trim_result.is_empty() || trim_result.eq_ignore_ascii_case("default") {
                Some(VeloValue::Str("dlss".to_owned()))
            } else {
                Some(VeloValue::Str(trim_result.to_ascii_lowercase()))
            }
        }
        "upscaler_mode" => match trim_result.to_ascii_lowercase().as_str() {
            "" | "default" => Some(VeloValue::Str("quality".to_owned())),
            "ultra performance" => Some(VeloValue::Str("ultra-perf".to_owned())),
            "performance" => Some(VeloValue::Str("perf".to_owned())),
            "ultra quality" | "ultra_quality" | "ultra-quality" => {
                Some(VeloValue::Str("ultra-quality".to_owned()))
            }
            ascii_lowercase => Some(VeloValue::Str(ascii_lowercase.to_owned())),
        },
        "rr_mode" => match trim_result.to_ascii_lowercase().as_str() {
            "" | "default" | "auto" => Some(VeloValue::Str("default".to_owned())),
            "ultra performance" => Some(VeloValue::Str("ultra-perf".to_owned())),
            "performance" => Some(VeloValue::Str("perf".to_owned())),
            ascii_lowercase => Some(VeloValue::Str(ascii_lowercase.to_owned())),
        },
        "frame_generator" => {
            if trim_result.is_empty() || trim_result.eq_ignore_ascii_case("default") {
                Some(VeloValue::Str("dlss".to_owned()))
            } else {
                Some(VeloValue::Str(trim_result.to_ascii_lowercase()))
            }
        }
        "frame_generation" => {
            if trim_result.is_empty() || trim_result.eq_ignore_ascii_case("default") {
                Some(VeloValue::Str("off".to_owned()))
            } else {
                Some(VeloValue::Str(trim_result.to_ascii_lowercase()))
            }
        }
        "reflex" => {
            if trim_result.is_empty() || trim_result.eq_ignore_ascii_case("default") {
                Some(VeloValue::Str("on".to_owned()))
            } else {
                Some(VeloValue::Str(trim_result.to_ascii_lowercase()))
            }
        }
        "vram_limit" => {
            let trimmed = trim_result.trim_end_matches('%').trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("default")
                || trimmed.eq_ignore_ascii_case("off")
            {
                Some(VeloValue::Str("off".to_owned()))
            } else {
                Some(VeloValue::Str(trimmed.to_owned()))
            }
        }
        "tree_tessellation_enabled" | "first_person" => Some(VeloValue::Bool(
            parse_tolerant_bool(trim_result).unwrap_or(false),
        )),
        "first_person_fov" => Some(VeloValue::Int(
            trim_result
                .parse::<i64>()
                .ok()
                .filter(|degrees| FIRST_PERSON_FOV_DEGREES.contains(degrees))
                .unwrap_or(0),
        )),
        _ => {
            if trim_result.is_empty() || trim_result.eq_ignore_ascii_case("default") {
                None
            } else {
                Some(VeloValue::Str(trim_result.to_owned()))
            }
        }
    }
}

/// Applies a single `SETTINGS` key edit to `doc`, placing canonical keys in `[display]`/`[graphics]`
/// and cleaning any duplicate copy in `[graphics.game]`.
pub fn set_game_setting(document: &mut VeloDocument, lookup_key: &str, contents: &str) {
    let (section, canonical_key) = game_setting_location(lookup_key);
    if section != "graphics.game" {
        document.remove("graphics.game", lookup_key);
    }
    match engine_game_value_to_toml(lookup_key, contents) {
        Some(value) => document.set(section, canonical_key, value),
        None => document.remove(section, canonical_key),
    }
}

/// Reads all `SETTINGS` entries from `doc` as `(engine_key, engine_value_text)`.
/// Canonical `[display]`/`[graphics]` entries win over duplicates in `[graphics.game]`.
pub fn read_game_settings(document: &VeloDocument) -> Vec<(String, String)> {
    let mut b_tree_map: BTreeMap<String, String> = BTreeMap::new();

    for (k, v) in document.section_entries("graphics.game") {
        if let Some(value) = toml_to_engine_game_value(k, v) {
            b_tree_map.insert(k.to_owned(), value);
        }
    }
    for &(sec, toml_key, engine_key) in CANONICAL_GAME_KEYS {
        if let Some(v) = document.get(sec, toml_key) {
            match toml_to_engine_game_value(engine_key, v) {
                Some(value) => {
                    b_tree_map.insert(engine_key.to_owned(), value);
                }
                None => {
                    b_tree_map.remove(engine_key);
                }
            }
        }
    }
    if !b_tree_map.contains_key("upscaler_mode") {
        let default = registry::setting(SettingId::UpscalerMode).default;
        if let Some(chosen_mode) =
            toml_to_engine_game_value("upscaler_mode", &VeloValue::Str(default.to_owned()))
        {
            b_tree_map.insert("upscaler_mode".to_owned(), chosen_mode);
        }
    }
    b_tree_map.into_iter().collect()
}

/// DLSS Super Resolution choices shared by the in-game menu and startup.
pub fn dlss_preset_choice(contents: &str) -> Option<&'static str> {
    Some(match contents.trim().to_ascii_lowercase().as_str() {
        "" | "auto" | "default" | "0" => "",
        "j" | "10" => "j",
        "k" | "11" => "k",
        "l" | "12" => "l",
        "m" | "13" => "m",
        _ => return None,
    })
}

/// Canonical controller prompt selector shared by the menu and startup plan.
pub(super) fn prompt_choice(contents: &str) -> Option<&'static str> {
    Some(match contents.trim().to_ascii_lowercase().as_str() {
        "auto" | "" => "",
        "xbox" => "xbox",
        "playstation" | "ps" | "ps4" | "ps5" | "dualsense" => "playstation",
        "keys" | "keycaps" | "keyboard" | "kb" | "kbm" | "mnk" => "keys",
        "steam" | "steamdeck" | "sc" => "steam",
        _ => return None,
    })
}

const MENU_BOOL_KEYS: &[(&str, &str, &str, bool)] = &[
    ("display", "vsync", "vsync", false),
    ("graphics", "heatwave", "heatwave", true),
    ("graphics", "vignette", "vignette", true),
    ("graphics", "aim_vignette", "aim_vignette", true),
    ("graphics", "weather_fix", "weather_fix", true),
    ("graphics", "rain_fix", "rain_fix", true),
    ("graphics", "rt_gi_ultra", "rt_gi_ultra", false),
    ("controls", "ds_touchpad_map", "ds_touchpad_map", true),
    ("controls", "ds_haptics", "ds_haptics", true),
    ("ui", "pad_chord", "overlay_pad_chord", true),
    ("ui", "shader_toast", "shader_toast", true),
];

pub(super) fn perf_overlay_style_choice(contents: &str) -> Option<&'static str> {
    match contents.trim().to_ascii_lowercase().as_str() {
        "" | "default" | "modern" | "0" => Some("modern"),
        "classic" | "v063" | "v0.6.3" | "legacy" | "1" => Some("classic"),
        _ => None,
    }
}

pub(super) fn panel_corner_choice(contents: &str) -> Option<&'static str> {
    match contents.trim().to_ascii_lowercase().as_str() {
        "" | "default" | "top-right" | "top_right" | "right" => Some("top-right"),
        "top-center" | "top_center" | "center" => Some("top-center"),
        "top-left" | "top_left" | "left" => Some("top-left"),
        "bottom-right" | "bottom_right" => Some("bottom-right"),
        "bottom-left" | "bottom_left" => Some("bottom-left"),
        _ => None,
    }
}

pub(super) const HDR_BRIGHTNESS_RANGE: (f64, f64) = (0.25, 4.0);

fn parse_sync_interval_setting(value: Option<&VeloValue>) -> Option<u32> {
    match value? {
        VeloValue::Int(int) if *int >= 0 => Some((*int).clamp(0, 4) as u32),
        VeloValue::Str(contents) => {
            let t = contents.trim().to_ascii_lowercase();
            if t.is_empty() || matches!(t.as_str(), "auto" | "default") {
                return None;
            }
            t.parse::<i64>()
                .ok()
                .filter(|&item| item >= 0)
                .map(|item| item.clamp(0, 4) as u32)
        }
        _ => None,
    }
}

fn forced_sync_interval(value: Option<&VeloValue>) -> Option<u32> {
    parse_sync_interval_setting(value).filter(|&refreshes| refreshes > 0)
}

pub(super) fn hdr_brightness_choice(raw_value: f64) -> Option<String> {
    let (minimum, maximum) = HDR_BRIGHTNESS_RANGE;
    (raw_value.is_finite() && (minimum..=maximum).contains(&raw_value))
        .then(|| format!("{raw_value:.2}"))
}

pub(super) fn sharpen_mode_choice(contents: &str) -> Option<&'static str> {
    Some(match contents.trim().to_ascii_lowercase().as_str() {
        "nis" | "nvidia" | "default" => "nis",
        "cas" | "fidelityfx" | "ffx" => "cas",
        _ => return None,
    })
}

pub(super) fn hud_mode(contents: &str) -> Option<&'static str> {
    Some(match contents.trim().to_ascii_lowercase().as_str() {
        "off" | "0" => "off",
        "compact" | "mini" | "small" => "compact",
        "expanded" | "medium" | "detail" | "detailed" | "full" | "1" => "expanded",
        _ => return None,
    })
}

fn get_section_ci<'a>(
    document: &'a VeloDocument,
    section: &str,
    lookup_key: &str,
) -> Option<&'a VeloValue> {
    document
        .sections
        .iter()
        .rev()
        .filter(|this_section| this_section.name.eq_ignore_ascii_case(section))
        .find_map(|this_section| {
            this_section
                .entries
                .iter()
                .rev()
                .find(|(k, _)| k.eq_ignore_ascii_case(lookup_key))
                .map(|(_, v)| v)
        })
}

/// Reads `[achievements]` settings out of `velo.toml`, falling back to defaults.
pub fn read_achievements_config(
    document: &VeloDocument,
) -> crate::achievements::AchievementsConfig {
    use crate::achievements::{AchievementsConfig, ToastPosition, ToastsMode};

    let mut config = AchievementsConfig::default();
    if let Some(enabled) =
        get_section_ci(document, "achievements", "enabled").and_then(VeloValue::as_bool)
    {
        config.enabled = enabled;
    }
    if let Some(toasts) =
        get_section_ci(document, "achievements", "toasts").and_then(VeloValue::as_str)
    {
        config.toasts = match toasts.trim().to_ascii_lowercase().as_str() {
            "on" | "always" | "yes" | "force" | "true" | "1" => ToastsMode::On,
            "off" | "never" | "no" | "false" | "0" => ToastsMode::Off,
            _ => ToastsMode::Auto,
        };
    }
    if let Some(sound) =
        get_section_ci(document, "achievements", "sound").and_then(VeloValue::as_bool)
    {
        config.sound = sound;
    }
    if let Some(vol) =
        get_section_ci(document, "achievements", "volume").and_then(VeloValue::as_i64)
    {
        config.volume = vol.clamp(0, 100) as u8;
    }
    if let Some(pos) =
        get_section_ci(document, "achievements", "position").and_then(VeloValue::as_str)
    {
        config.position = match pos.trim().to_ascii_lowercase().as_str() {
            "bottom_center" | "bottom-center" | "bottomcenter" => ToastPosition::BottomCenter,
            "top_right" | "top-right" | "topright" => ToastPosition::TopRight,
            "bottom_right" | "bottom-right" | "bottomright" => ToastPosition::BottomRight,
            _ => ToastPosition::TopCenter,
        };
    }
    if let Some(hide) =
        get_section_ci(document, "achievements", "hide_secrets").and_then(VeloValue::as_bool)
    {
        config.hide_secrets = hide;
    }
    if let Some(progress) =
        get_section_ci(document, "achievements", "progress_toasts").and_then(VeloValue::as_bool)
    {
        config.progress_toasts = progress;
    }
    config
}

/// Writes `[achievements]` settings into `velo.toml`.
pub fn write_achievements_config(
    document: &mut VeloDocument,
    config: &crate::achievements::AchievementsConfig,
) {
    document.set("achievements", "enabled", VeloValue::Bool(config.enabled));
    document.set(
        "achievements",
        "toasts",
        VeloValue::Str(config.toasts.as_toml_str().to_owned()),
    );
    document.set("achievements", "sound", VeloValue::Bool(config.sound));
    document.set(
        "achievements",
        "volume",
        VeloValue::Int(i64::from(config.volume.min(100))),
    );
    document.set(
        "achievements",
        "position",
        VeloValue::Str(config.position.as_toml_str().to_owned()),
    );
    document.set(
        "achievements",
        "hide_secrets",
        VeloValue::Bool(config.hide_secrets),
    );
    document.set(
        "achievements",
        "progress_toasts",
        VeloValue::Bool(config.progress_toasts),
    );
}

/// Reads legacy `menu_style.ini`-compatible values out of `velo.toml`.
pub fn read_menu_values(document: &VeloDocument) -> BTreeMap<String, String> {
    let mut output = BTreeMap::new();
    for &(section, lookup_key, menu_key, _) in MENU_BOOL_KEYS {
        if let Some(enabled) = document.get_bool(section, lookup_key) {
            output.insert(
                menu_key.to_owned(),
                if enabled { "1" } else { "0" }.to_owned(),
            );
        }
    }
    for lookup_key in ["preset", "pad_first_person"] {
        if let Some(choice) = document.get_str("controls", lookup_key) {
            output.insert(lookup_key.to_owned(), choice.trim().to_ascii_lowercase());
        }
    }
    if let Some(c) = document.get_str("meta", "console") {
        let c = c.trim().to_ascii_lowercase();
        if matches!(c.as_str(), "series-x" | "series-s") {
            output.insert("console".to_owned(), c);
        }
    }
    if let Some(b) = document.get_bool("display", "hdr") {
        if b {
            output.insert("hdr".to_owned(), "1".to_owned());
        }
    }
    if let Some(b) = document.get_bool("display", "stretch") {
        if b {
            output.insert("stretch".to_owned(), "1".to_owned());
        }
    }
    if let Some(wm) = document.get_str("display", "window_mode") {
        let wm = wm.trim().to_ascii_lowercase();
        if matches!(wm.as_str(), "borderless" | "windowed" | "fullscreen") {
            output.insert("display_mode".to_owned(), wm);
        }
    }
    if let Some(brightness) = document
        .get_f64("display", "hdr_brightness")
        .and_then(hdr_brightness_choice)
    {
        output.insert("hdr_brightness".to_owned(), brightness);
    }
    if let Some(chosen_mode) = document
        .get_str("graphics", "sharpen_mode")
        .as_deref()
        .and_then(sharpen_mode_choice)
    {
        output.insert("sharpen_mode".to_owned(), chosen_mode.to_owned());
    }
    if let Some(contents) = document.get_str("graphics", "rt_ultra") {
        let ascii_lowercase = contents.trim().to_ascii_lowercase();
        if !ascii_lowercase.is_empty() && ascii_lowercase != "off" {
            output.insert("rt_ultra".to_owned(), ascii_lowercase);
        }
    }
    if let Some(preset) = document
        .get_str("graphics", "dlss_preset")
        .as_deref()
        .and_then(dlss_preset_choice)
    {
        let stored = if preset.is_empty() { "default" } else { preset };
        output.insert("dlss_preset".to_owned(), stored.to_owned());
    }
    if let Some(contents) = document.get_str("graphics", "frame_warp") {
        if parse_tolerant_bool(&contents) == Some(true) {
            output.insert("frame_warp".to_owned(), "on".to_owned());
        }
    }
    if let Some(b) = document.get_bool("graphics", "dlss_nr") {
        if b {
            output.insert("dlss_nr".to_owned(), "1".to_owned());
        }
    }
    if let Some(b) = document.get_bool("graphics", "depth_of_field") {
        output.insert(
            "depth_of_field".to_owned(),
            if b { "on" } else { "off" }.to_owned(),
        );
    }
    if let Some(sl) = document
        .get_str("graphics", "streamline")
        .or_else(|| document.get_str("graphics", "fg_backend"))
    {
        let sl = sl.trim().to_ascii_lowercase();
        if matches!(sl.as_str(), "on" | "streamline") {
            output.insert("fg_backend".to_owned(), "streamline".to_owned());
        } else if matches!(sl.as_str(), "off" | "ngx") {
            output.insert("fg_backend".to_owned(), "ngx".to_owned());
        }
    }
    if let Some(mfg) = document.get_str("graphics", "mfg_unlocker") {
        match mfg.trim().to_ascii_lowercase().as_str() {
            "on" | "1" | "true" => {
                output.insert("mfg_unlocker".to_owned(), "1".to_owned());
            }
            "off" | "0" | "false" => {
                output.insert("mfg_unlocker".to_owned(), "0".to_owned());
            }
            _ => {}
        }
    }
    if let Some(i64) = document.get_i64("graphics", "stream_budget") {
        if i64 > 0 {
            output.insert("stream_budget".to_owned(), i64.to_string());
        }
    }
    if let Some(i64) = document.get_i64("graphics", "card_budget") {
        if i64 > 0 {
            output.insert("card_budget".to_owned(), i64.to_string());
        }
    }
    if let Some(choice) = document
        .get_str("controls", "prompts")
        .as_deref()
        .and_then(prompt_choice)
    {
        output.insert("prompts".to_owned(), choice.to_owned());
    }
    if let Some(b) = document.get_bool("controls", "ds_triggers") {
        output.insert(
            "ds_triggers".to_owned(),
            if b { "1" } else { "0" }.to_owned(),
        );
    }
    if let Some(choice) = document.get_str("controls", "ds_ps5_feel") {
        output.insert(
            "ds_ps5_feel".to_owned(),
            gameinput::ps5_feel_choice(&choice).to_owned(),
        );
    }
    if let Some(b) = document.get_bool("controls", "mixed_input") {
        output.insert(
            "mixed_input".to_owned(),
            if b { "on" } else { "off" }.to_owned(),
        );
    }
    // Prefer the launcher key; accept the earlier engine spelling on existing files.
    if let Some(chosen_mode) = document
        .get_str("ui", "perf_overlay")
        .or_else(|| document.get_str("ui", "overlay_hud"))
        .as_deref()
        .and_then(hud_mode)
    {
        output.insert("overlay_hud".to_owned(), chosen_mode.to_owned());
        let legacy = match chosen_mode {
            "compact" => "mini",
            "expanded" => "1",
            _ => "0",
        };
        output.insert("perf_overlay".to_owned(), legacy.to_owned());
    }
    if !output.contains_key("overlay_pad_chord")
        && let Some(legacy) = document.get_str("ui", "overlay_pad_chord")
    {
        output.insert("overlay_pad_chord".to_owned(), legacy);
    }
    if let Some(b) = document.get_bool("ui", "hud_specs") {
        output.insert("hud_specs".to_owned(), if b { "1" } else { "0" }.to_owned());
    }
    if let Some(style) = document
        .get_str("ui", "perf_overlay_style")
        .as_deref()
        .and_then(perf_overlay_style_choice)
    {
        output.insert("perf_overlay_style".to_owned(), style.to_owned());
    }
    if let Some(v) = document
        .get_str("ui", "panel_corner")
        .as_deref()
        .and_then(panel_corner_choice)
    {
        output.insert("panel_corner".to_owned(), v.to_owned());
    }
    if let Some(i64) = document.get_i64("ui", "panel_opacity") {
        output.insert("panel_opacity".to_owned(), i64.to_string());
    }
    if let Some(i64) = document.get_i64("ui", "panel_scale") {
        output.insert("panel_scale".to_owned(), i64.to_string());
    }
    if let Some(contents) = document.get_str("ui", "panel_color") {
        output.insert("panel_color".to_owned(), contents);
    }
    if let Some(b) = document.get_bool("ui", "advisor") {
        output.insert("advisor".to_owned(), if b { "1" } else { "0" }.to_owned());
    }
    if let Some(b) = document.get_bool("ui", "reduce_motion") {
        if b {
            output.insert("overlay_reduce_motion".to_owned(), "1".to_owned());
        }
    }
    if document.get_bool("ui", "boot_hint") == Some(false) {
        output.insert("overlay_hint".to_owned(), "0".to_owned());
    }
    for extra_ui_key in [
        "overlay_hint",
        "panel_small_detail",
        "see",
        "style",
        "text",
        "performance_preset_backup",
        "performance_preset_backup_upscaler_mode",
        "performance_preset_backup_texture_detail",
    ] {
        if let Some(contents) = document.get_str("ui", extra_ui_key) {
            output.insert(extra_ui_key.to_owned(), contents);
        }
    }
    output
}

/// Writes a `store::set_value` key/value pair into the canonical section of `velo.toml`.
pub fn set_menu_value(document: &mut VeloDocument, lookup_key: &str, contents: Option<&str>) {
    if let Some(&(section, canonical, _, default)) = MENU_BOOL_KEYS
        .iter()
        .find(|&&(_, _, menu, _)| menu == lookup_key)
    {
        document.set(
            section,
            canonical,
            VeloValue::Bool(contents.and_then(parse_tolerant_bool).unwrap_or(default)),
        );
        if canonical != lookup_key {
            document.remove(section, lookup_key);
        }
        return;
    }
    match lookup_key {
        "preset" => set_control_entry(document, lookup_key, contents),
        "pad_first_person" => document.set(
            "controls",
            lookup_key,
            VeloValue::Str(contents.unwrap_or("off").to_owned()),
        ),
        "console" => match contents {
            Some(this_text) => {
                document.set("meta", "console", VeloValue::Str(this_text.to_owned()))
            }
            None => document.set("meta", "console", VeloValue::Str("series-x".to_owned())),
        },
        "hdr" => document.set(
            "display",
            "hdr",
            VeloValue::Bool(contents.and_then(parse_tolerant_bool).unwrap_or(false)),
        ),
        "stretch" => document.set(
            "display",
            "stretch",
            VeloValue::Bool(contents.and_then(parse_tolerant_bool).unwrap_or(false)),
        ),
        "display_mode" => {
            let this_text = contents.unwrap_or("borderless");
            document.set(
                "display",
                "window_mode",
                VeloValue::Str(this_text.to_owned()),
            );
        }
        "rt_ultra" => {
            let this_contents = contents
                .filter(|this_text| !this_text.is_empty())
                .unwrap_or("off");
            document.set(
                "graphics",
                "rt_ultra",
                VeloValue::Str(this_contents.to_owned()),
            );
        }
        "dlss_preset" => {
            let preset = contents
                .and_then(dlss_preset_choice)
                .filter(|item| !item.is_empty())
                .unwrap_or("default");
            document.set("graphics", "dlss_preset", VeloValue::Str(preset.to_owned()));
        }
        "fg_backend" => {
            let v = match contents {
                Some("streamline") => "on",
                Some("ngx") => "off",
                Some("") | None => "auto",
                Some(another) => another,
            };
            document.set("graphics", "streamline", VeloValue::Str(v.to_owned()));
        }
        "frame_warp" => {
            let enabled = contents.and_then(parse_tolerant_bool).unwrap_or(false);
            document.set(
                "graphics",
                "frame_warp",
                VeloValue::Str(if enabled { "on" } else { "off" }.to_owned()),
            );
        }
        "hdr_brightness" => {
            let brightness = contents
                .and_then(|this_text| this_text.trim().parse::<f64>().ok())
                .filter(|item| hdr_brightness_choice(*item).is_some());
            document.set(
                "display",
                "hdr_brightness",
                VeloValue::Float(brightness.unwrap_or(1.0)),
            );
        }
        "sharpen_mode" => {
            let chosen_mode = contents.and_then(sharpen_mode_choice).unwrap_or("cas");
            document.set(
                "graphics",
                "sharpen_mode",
                VeloValue::Str(chosen_mode.to_owned()),
            );
        }
        "dlss_nr" => document.set(
            "graphics",
            "dlss_nr",
            VeloValue::Bool(contents.and_then(parse_tolerant_bool).unwrap_or(false)),
        ),
        "depth_of_field" => document.set(
            "graphics",
            "depth_of_field",
            VeloValue::Bool(contents.and_then(parse_tolerant_bool).unwrap_or(true)),
        ),
        "mfg_unlocker" => {
            let v = match contents {
                Some("1") | Some("on") => "on",
                Some("0") | Some("off") => "off",
                _ => "auto",
            };
            document.set("graphics", "mfg_unlocker", VeloValue::Str(v.to_owned()));
        }
        "stream_budget" => {
            let and_then_result = contents
                .and_then(|this_text| this_text.parse::<i64>().ok())
                .unwrap_or(0);
            document.set("graphics", "stream_budget", VeloValue::Int(and_then_result));
        }
        "card_budget" => {
            let and_then_result = contents
                .and_then(|this_text| this_text.parse::<i64>().ok())
                .unwrap_or(0);
            document.set("graphics", "card_budget", VeloValue::Int(and_then_result));
        }
        "prompts" => {
            let choice = contents
                .and_then(prompt_choice)
                .filter(|item| !item.is_empty())
                .unwrap_or("auto");
            document.set("controls", "prompts", VeloValue::Str(choice.to_owned()));
        }
        "ds_triggers" => document.set(
            "controls",
            "ds_triggers",
            VeloValue::Bool(contents.and_then(parse_tolerant_bool).unwrap_or(true)),
        ),
        "ds_ps5_feel" => {
            let choice = gameinput::ps5_feel_choice(contents.unwrap_or_default());
            document.set("controls", lookup_key, VeloValue::Str(choice.to_owned()));
        }
        "mixed_input" => document.set(
            "controls",
            "mixed_input",
            VeloValue::Bool(contents.and_then(parse_tolerant_bool).unwrap_or(true)),
        ),
        "perf_overlay" | "overlay_hud" => {
            let value = match contents.and_then(hud_mode) {
                Some("compact") => "mini",
                Some("expanded") => "medium",
                _ => "off",
            };
            document.set("ui", "perf_overlay", VeloValue::Str(value.to_owned()));
            document.remove("ui", "overlay_hud");
        }
        "hud_specs" => document.set(
            "ui",
            "hud_specs",
            VeloValue::Bool(contents.and_then(parse_tolerant_bool).unwrap_or(false)),
        ),
        "perf_overlay_style" => {
            let style = contents
                .and_then(perf_overlay_style_choice)
                .unwrap_or("modern");
            document.set("ui", "perf_overlay_style", VeloValue::Str(style.to_owned()));
        }
        "panel_corner" => {
            let corner = contents
                .and_then(panel_corner_choice)
                .unwrap_or("top-right");
            document.set("ui", "panel_corner", VeloValue::Str(corner.to_owned()));
        }
        "panel_opacity" => {
            let and_then_result = contents
                .and_then(|this_text| this_text.parse::<i64>().ok())
                .unwrap_or(75);
            document.set("ui", "panel_opacity", VeloValue::Int(and_then_result));
        }
        "panel_scale" => {
            let and_then_result = contents
                .and_then(|this_text| this_text.parse::<i64>().ok())
                .unwrap_or(100);
            document.set("ui", "panel_scale", VeloValue::Int(and_then_result));
        }
        "panel_color" => document.set(
            "ui",
            "panel_color",
            VeloValue::Str(contents.unwrap_or("graphite").to_owned()),
        ),
        "advisor" => document.set(
            "ui",
            "advisor",
            VeloValue::Bool(contents.and_then(parse_tolerant_bool).unwrap_or(true)),
        ),
        "overlay_reduce_motion" => {
            document.set(
                "ui",
                "reduce_motion",
                VeloValue::Bool(contents.and_then(parse_tolerant_bool).unwrap_or(false)),
            );
        }
        "overlay_hint" => {
            document.set(
                "ui",
                "boot_hint",
                VeloValue::Bool(contents.and_then(parse_tolerant_bool).unwrap_or(true)),
            );
            document.remove("ui", "overlay_hint");
        }
        another => match contents {
            Some(this_text) => document.set("ui", another, VeloValue::Str(this_text.to_owned())),
            None => document.remove("ui", another),
        },
    }
}

/// The variables `[graphics] low_memory = "on"` sets, the same bundle the launcher applies for Low RAM.
pub const LOW_MEMORY_VARS: [(&str, &str); 7] = [
    ("VELO_KEEP_DRAWN_PIPELINES", "1"),
    ("VELO_KEEP_LASTING_PIPELINES", "0"),
    ("VELO_SHED_DXIL", "1"),
    ("VELO_INFLATE_CACHE_MB", "0"),
    ("VELO_TEX_UPLOAD_BOUND_MB", "64"),
    ("VELO_COPY_SLABS_MB", "64"),
    ("VELO_WC_KEEP", "16"),
];

/// One change startup makes to the process environment, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartupEnv {
    /// An `[overrides]` entry left empty: the variable is removed and nothing else may set it.
    Unset(String),
    /// An `[overrides]` entry, applied without `set_by_menu` so its F10 row stays locked.
    Override(String, String),
    /// A normal `velo.toml` setting, applied with `set_by_menu` so its F10 row stays editable.
    Menu(&'static str, String),
}

/// Ordered startup environment variables derived from `velo.toml`.
#[derive(Clone, Debug, Default)]
pub struct VeloStartupPlan {
    /// Raw `[overrides]` entries applied WITHOUT `set_by_menu` (these lock F10 rows).
    pub overrides: Vec<(String, Option<String>)>,
    /// Normal `velo.toml` settings applied WITH `set_by_menu` (F10 rows stay 100% unlocked).
    pub menu_vars: Vec<(&'static str, String)>,
    pub heatwave_off: bool,
    pub stream_budget_mb: Option<u64>,
    pub card_budget_mb: Option<u64>,
    pub skodar_at_start: bool,
}

impl VeloStartupPlan {
    /// Whether `[overrides]` clears `var` with an empty entry.
    pub fn clears(&self, variable: &str) -> bool {
        self.overrides
            .iter()
            .any(|(lookup_key, value)| value.is_none() && lookup_key.eq_ignore_ascii_case(variable))
    }

    /// The environment changes startup makes, given which variables the process already has. The
    /// shell wins over `[overrides]`, `[overrides]` wins over normal settings, a cleared variable is
    /// never set again. The retired RR blend defaults off unless the file overrides it.
    /// Automatic frame pacing is skipped when a frame rate cap is already effective.
    pub fn resolve(&self, inherited: impl Fn(&str) -> bool) -> Vec<StartupEnv> {
        let mut output = Vec::new();
        let mut texts: Vec<String> = Vec::new();
        for (lookup_key, value) in &self.overrides {
            match value {
                None => output.push(StartupEnv::Unset(lookup_key.clone())),
                Some(value)
                    if !inherited(lookup_key)
                        && !texts
                            .iter()
                            .any(|contents| contents.eq_ignore_ascii_case(lookup_key)) =>
                {
                    texts.push(lookup_key.clone());
                    output.push(StartupEnv::Override(lookup_key.clone(), value.clone()));
                }
                Some(_) => {}
            }
        }
        let effective = |texts: &[String], variable: &str| {
            !self.clears(variable)
                && (inherited(variable)
                    || texts
                        .iter()
                        .any(|contents| contents.eq_ignore_ascii_case(variable)))
        };
        for (variable, value) in &self.menu_vars {
            if self.clears(variable) || effective(&texts, variable) {
                continue;
            }
            texts.push((*variable).to_owned());
            output.push(StartupEnv::Menu(variable, value.clone()));
        }
        if !self
            .overrides
            .iter()
            .any(|(lookup_key, _)| lookup_key.eq_ignore_ascii_case("VELO_RR_RT_BLEND"))
        {
            output.push(StartupEnv::Menu("VELO_RR_RT_BLEND", "off".to_owned()));
        }
        if effective(&texts, "VELO_FRAME_RATE") {
            let auto_pacing = |variable: &str, value: &str| {
                variable.eq_ignore_ascii_case("VELO_FRAME_PACING")
                    && value.trim().eq_ignore_ascii_case("auto")
            };
            output.retain(|change| match change {
                StartupEnv::Override(variable, value) => !auto_pacing(variable, value),
                StartupEnv::Menu(variable, value) => !auto_pacing(variable, value),
                StartupEnv::Unset(_) => true,
            });
        }
        output
    }
}

fn nr_fraction(value: &VeloValue) -> Option<String> {
    let fraction = match value {
        VeloValue::Int(percent) => *percent as f64 / 100.0,
        another => {
            let this_f64 = another.as_f64()?;
            if this_f64 > 1.0 {
                this_f64 / 100.0
            } else {
                this_f64
            }
        }
    };
    Some(format!("{:.2}", fraction.clamp(0.0, 1.0)))
}

pub fn build_startup_plan(document: &VeloDocument, bench: bool) -> VeloStartupPlan {
    let mut chosen_plan = VeloStartupPlan::default();

    for (k, v) in document.section_entries("overrides") {
        let val = v.as_str().unwrap_or_default();
        if val.trim().is_empty() {
            chosen_plan.overrides.push((k.to_owned(), None));
        } else {
            chosen_plan.overrides.push((k.to_owned(), Some(val)));
        }
    }

    let mut push = |variable: &'static str, contents: String| {
        if !contents.is_empty() {
            chosen_plan.menu_vars.push((variable, contents));
        }
    };

    if let Some(cache_folder) = document.get_str("meta", "cache_dir") {
        let trimmed = cache_folder.trim();
        if !trimmed.is_empty() {
            push("VELO_CACHE_DIR", trimmed.to_owned());
        }
    }

    if let Some(monitor) = document.get_str("display", "monitor") {
        let trim_result = monitor.trim();
        if !trim_result.is_empty() && !trim_result.eq_ignore_ascii_case("primary") {
            push("VELO_MONITOR", trim_result.to_owned());
        }
    }
    match document
        .get_str("display", "window_mode")
        .map(|contents| contents.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("windowed") => push("VELO_DISPLAY_MODE", "windowed".to_owned()),
        Some("fullscreen") => push("VELO_DISPLAY_MODE", "fullscreen".to_owned()),
        Some("borderless") | None => push("VELO_DISPLAY_MODE", "borderless".to_owned()),
        Some(_) => {}
    }
    let frame_rate = document.get_i64("display", "frame_rate").unwrap_or(0);
    if let Some(contents) = document.get_str("display", "frame_pacing") {
        if contents.trim().eq_ignore_ascii_case("auto_vrr") && frame_rate <= 0 {
            push("VELO_FRAME_PACING", "auto".to_owned());
        }
    }
    if let Some(vsync) = document.get_bool("display", "vsync") {
        push("VELO_VSYNC", if vsync { "1" } else { "0" }.to_owned());
    }
    if let Some(sync_interval) = forced_sync_interval(
        document
            .get("display", "sync_interval")
            .or_else(|| document.get("graphics.game", "sync_interval")),
    ) {
        push("VELO_SYNC_INTERVAL", sync_interval.to_string());
    }
    if let Some(no_tear) = document.get_bool("display", "no_tearing") {
        if no_tear {
            push("VELO_NO_TEARING", "1".to_owned());
        }
    }
    let header_on = document.get_bool("display", "hdr").unwrap_or(false);
    if !bench && header_on {
        push("VELO_HDR", "1".to_owned());
    }
    if let Some(header_auto) = document.get_bool("display", "hdr_auto") {
        push(
            "VELO_HDR_AUTO",
            if header_auto { "1" } else { "0" }.to_owned(),
        );
    }
    if let Some(contents) = document.get_str("display", "hdr_tonemap") {
        let ascii_lowercase = contents.trim().to_ascii_lowercase();
        if !ascii_lowercase.is_empty() {
            push("VELO_HDR_TONEMAP", ascii_lowercase);
        }
    }
    if let Some(pw) = document.get_i64("display", "hdr_paper_white") {
        if (80..=500).contains(&pw) {
            push("VELO_HDR_PAPER_WHITE", pw.to_string());
            push("VELO_HDR_GAME_NITS", pw.to_string());
        }
    }
    if let Some(peak) = document.get_i64("display", "hdr_peak_nits") {
        if peak > 0 {
            push("VELO_HDR_MAX_NITS", peak.to_string());
            push("VELO_HDR_PEAK_NITS", peak.to_string());
        }
    }
    if let Some(brightness) = document
        .get_f64("display", "hdr_brightness")
        .and_then(hdr_brightness_choice)
    {
        push("VELO_HDR_BRIGHTNESS", brightness);
    }
    if let Some(background_fps) = document
        .get_i64("display", "background_fps")
        .filter(|fps| *fps >= 0)
    {
        push(UNFOCUSED_FPS_VAR, background_fps.to_string());
    }
    if let Some(stretch) = document.get_bool("display", "stretch") {
        if stretch {
            push("VELO_STRETCH", "1".to_owned());
        }
    }

    // Publish renderer choices before any adapter, interposer or presenter can
    // snapshot startup state. The settings manager reads the same normalized
    // choices later and owns edits to them for the rest of the session.
    if !bench {
        for (lookup_key, value) in read_game_settings(document) {
            let Some(def) = SETTINGS
                .iter()
                .find(|definition| definition.key == lookup_key)
            else {
                continue;
            };
            if matches!(
                def.target,
                super::Target::FrameGeneration
                    | super::Target::FrameGenerator
                    | super::Target::Upscaler
                    | super::Target::UpscalerScale
                    | super::Target::RrScale
                    | super::Target::RrPreset
                    | super::Target::Reflex
                    | super::Target::Sharpening
            ) && let Some(variable) = def.env
                && env_value(def, &value).is_some()
            {
                push(variable, value);
            }
        }
    }

    let frame_generator = document
        .get_str("graphics", "frame_generator")
        .unwrap_or_else(|| "dlss".to_owned())
        .trim()
        .to_ascii_lowercase();
    let frame_warp_on = document
        .get_str("graphics", "frame_warp")
        .and_then(|contents| parse_tolerant_bool(&contents))
        .unwrap_or(false);
    // Legacy `frame_generator = "skodar"` aliases the unified Streamline DLSS-G backend.
    chosen_plan.skodar_at_start = false;

    if !bench {
        if let Some(preset) = document
            .get_str("graphics", "dlss_preset")
            .as_deref()
            .and_then(dlss_preset_choice)
            .filter(|item| !item.is_empty())
        {
            push("VELO_DLSS_PRESET", preset.to_owned());
        }
        if frame_warp_on {
            push("VELO_FRAME_WARP", "on".to_owned());
        }
        if let Some(rt_ultra) = document.get_str("graphics", "rt_ultra") {
            let r = rt_ultra.trim().to_ascii_lowercase();
            if matches!(r.as_str(), "auto" | "crisp" | "max" | "raw" | "rr") {
                push("VELO_RT_ULTRA", r);
            }
        }
        let dlss_nr_on = match document.get("graphics", "dlss_nr") {
            Some(VeloValue::Bool(b)) => *b,
            Some(VeloValue::Int(int)) => *int != 0,
            Some(VeloValue::Str(contents)) => parse_tolerant_bool(contents).unwrap_or(false),
            _ => false,
        };
        if dlss_nr_on {
            push("VELO_DLSS_NR", "1".to_owned());
            if let Some(b) = document.get_str("graphics", "dlss_nr_build") {
                let b = b.trim().to_ascii_lowercase();
                if matches!(b.as_str(), "fp8" | "fp16" | "standard") {
                    push("VELO_DLSS_NR_BUILD", b);
                }
            }
            for (lookup_key, variable) in [
                ("dlss_nr_intensity", "VELO_DLSS_NR_INTENSITY"),
                ("dlss_nr_structure", "VELO_DLSS_NR_STRUCTURE"),
                ("dlss_nr_tone", "VELO_DLSS_NR_TONE"),
                ("dlss_nr_skin", "VELO_DLSS_NR_SKIN"),
            ] {
                if let Some(fraction) = document.get("graphics", lookup_key).and_then(nr_fraction) {
                    push(variable, fraction);
                }
            }
        }
    }
    if document
        .get_bool("graphics", "frame_warp_with_fg")
        .unwrap_or(false)
    {
        push("VELO_FRAME_WARP_WITH_FG", "1".to_owned());
    }

    if let Some(camera) = document.get_str("graphics", "fg_camera") {
        let camera = camera.trim().to_ascii_lowercase();
        if matches!(camera.as_str(), "projection" | "synced" | "real") {
            push("VELO_FG_CAMERA", camera);
        }
    }

    let streamline = document
        .get_str("graphics", "streamline")
        .or_else(|| document.get_str("graphics", "fg_backend"))
        .unwrap_or_else(|| "auto".to_owned())
        .trim()
        .to_ascii_lowercase();
    if !frame_warp_on {
        match streamline.as_str() {
            "off" | "ngx" | "dlss_ngx" => push("VELO_FG_BACKEND", "ngx".to_owned()),
            "streamline" | "on" | "skodar" | "dlss_streamline" => {
                push("VELO_FG_BACKEND", "streamline".to_owned())
            }
            // Leave `VELO_FG_BACKEND` unset for `"auto"` so `slfg` keeps `PICKED_BY_DEFAULT = true`
            // (auto-activates Streamline on RTX 40/50 + HAGS, fails soft cleanly on RTX 20/30 / HAGS-off / AMD).
            _ => {}
        }
    }

    let mfg = document
        .get_str("graphics", "mfg_unlocker")
        .unwrap_or_else(|| "auto".to_owned())
        .trim()
        .to_ascii_lowercase();
    match mfg.as_str() {
        "on" | "1" | "true" => {
            if !frame_warp_on {
                push("VELO_MFG_UNLOCKER", "1".to_owned());
            } else {
                push("VELO_MFG_UNLOCKER", "0".to_owned());
            }
        }
        "off" | "0" | "false" => push("VELO_MFG_UNLOCKER", "0".to_owned()),
        _ => {
            if frame_warp_on {
                push("VELO_MFG_UNLOCKER", "0".to_owned());
            }
        }
    }

    let fg_explicit = document
        .get_str("graphics", "frame_generation")
        .map(|contents| contents.trim().to_ascii_lowercase());
    let xess_mult = match fg_explicit.as_deref() {
        Some("off" | "0") => Some("0"),
        Some("2x" | "2") => Some("2"),
        Some("3x" | "3") => Some("3"),
        Some("4x" | "4") => Some("4"),
        Some(another)
            if another
                .trim_end_matches('x')
                .parse::<u32>()
                .is_ok_and(|this_value| this_value > 4) =>
        {
            Some("4")
        }
        Some(_) => Some("2"),
        None => None,
    };
    let xess_fg = document
        .get_str("graphics", "xess_fg")
        .unwrap_or_else(|| "auto".to_owned())
        .trim()
        .to_ascii_lowercase();
    match xess_fg.as_str() {
        "2" | "2x" | "3" | "3x" | "4" | "4x" if !frame_warp_on => {
            let mult = if xess_mult == Some("0") {
                "0"
            } else {
                xess_fg.trim_end_matches('x')
            };
            push("VELO_XESS_FG", mult.to_owned());
        }
        "on" | "1" | "true" if !frame_warp_on => {
            push("VELO_XESS_FG", xess_mult.unwrap_or("2").to_owned());
        }
        "off" | "0" | "false" => push("VELO_XESS_FG", "0".to_owned()),
        "auto" if frame_generator == "xess" && !frame_warp_on => {
            push("VELO_XESS_FG", xess_mult.unwrap_or("2").to_owned());
        }
        _ => {}
    }

    if let Some(chosen_mode) = document
        .get_str("graphics", "sharpen_mode")
        .as_deref()
        .and_then(sharpen_mode_choice)
    {
        push("VELO_SHARPEN_MODE", chosen_mode.to_owned());
    }
    if document
        .get_bool("graphics", "rt_gi_ultra")
        .unwrap_or(false)
    {
        push("VELO_RT_GI_ULTRA", "1".to_owned());
    }
    if let Some(dof) = document.get_bool("graphics", "depth_of_field") {
        push("VELO_DOF", if dof { "1" } else { "0" }.to_owned());
    }
    if let Some(vig) = document.get_bool("graphics", "vignette") {
        push("VELO_VIGNETTE", if vig { "1" } else { "0" }.to_owned());
        if !vig {
            push("VELO_HDR_VIGNETTE", "0".to_owned());
        }
    }
    if let Some(avig) = document.get_bool("graphics", "aim_vignette") {
        push("VELO_AIM_VIGNETTE", if avig { "1" } else { "0" }.to_owned());
    }
    if document.get_bool("graphics", "heatwave") == Some(false) {
        chosen_plan.heatwave_off = true;
    }
    if document
        .get("graphics", "water_disturber_order")
        .and_then(VeloValue::as_bool)
        == Some(false)
    {
        push("VELO_WATER_DISTURBER_ORDER", "0".to_owned());
    }
    if let Some(contents) = document.get_str("graphics", "view_distance") {
        let trim_result = contents.trim();
        if !trim_result.is_empty() {
            push("VELO_LOD_SCALE_DEFAULT", trim_result.to_owned());
        }
    }
    if let Some(movies) = document.get_str("graphics", "movies") {
        match movies.trim().to_ascii_lowercase().as_str() {
            "intro" => push("VELO_SKIP_INTRO", "1".to_owned()),
            "off" => push("VELO_SKIP_BINK", "all".to_owned()),
            "once" => push("VELO_SKIP_BINK", "1".to_owned()),
            _ => {}
        }
    }
    if let Some(hair) = document.get_bool("graphics", "hair_tile_shadows") {
        push(
            "VELO_HAIR_TILE_SHADOWS",
            if hair { "1" } else { "0" }.to_owned(),
        );
    }
    if let Some(aniso) = document.get_bool("graphics", "aniso_16") {
        push("VELO_ANISO_16", if aniso { "1" } else { "0" }.to_owned());
    }
    if let Some(wfix) = document.get_bool("graphics", "weather_fix") {
        push("VELO_WEATHER_FIX", if wfix { "1" } else { "0" }.to_owned());
    }
    if let Some(rfix) = document.get_bool("graphics", "rain_fix") {
        push("VELO_RAIN_FIX", if rfix { "1" } else { "0" }.to_owned());
    }
    // Treat saved v0.8.0 half-resolution profiles as default. Users can
    // still force half resolution via [overrides].
    if document
        .get_str("graphics", "ui_half")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0"))
    {
        push("VELO_UI_HALF", "0".to_owned());
    }
    let low_memory_mode = document
        .get_str("graphics", "low_memory")
        .map(|contents| contents.trim().to_ascii_lowercase());
    let low_memory = low_memory_mode.as_deref() == Some("on");
    match low_memory_mode.as_deref() {
        Some("on") => {
            push("VELO_LOW_MEMORY", "1".to_owned());
            for (variable, value) in LOW_MEMORY_VARS {
                push(variable, value.to_owned());
            }
        }
        Some("off") => {
            push("VELO_LOW_MEMORY", "0".to_owned());
        }
        _ => {}
    }
    let prewarm = document
        .get_str("graphics", "prewarm_tier")
        .map(|contents| contents.trim().to_ascii_lowercase());
    match prewarm.as_deref() {
        Some(tier @ ("essential" | "fast" | "off")) => push("VELO_PREWARM_TIER", tier.to_owned()),
        Some("none") => push("VELO_PREWARM_TIER", "off".to_owned()),
        Some("full") | None if low_memory => push("VELO_PREWARM_TIER", "essential".to_owned()),
        Some("full") => push("VELO_PREWARM_TIER", "full".to_owned()),
        _ => {}
    }
    if let Some(contents) = document.get_str("graphics", "shader_replace") {
        match contents.trim().to_ascii_lowercase().as_str() {
            "on" | "1" => push("VELO_SHADER_REPLACE", "1".to_owned()),
            "off" | "0" => push("VELO_SHADER_REPLACE", "0".to_owned()),
            _ => {}
        }
    }
    if let Some(percent) = document
        .get_str("graphics", "vram_limit")
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|percent| (50..=95).contains(percent))
    {
        push("VELO_CARD_BUDGET_PERCENT", percent.to_string());
    }
    if let Some(sb) = document.get_i64("graphics", "stream_budget") {
        if (1..=65536).contains(&sb) {
            chosen_plan.stream_budget_mb = Some(sb as u64);
        }
    }
    if let Some(cb) = document.get_i64("graphics", "card_budget") {
        if (1..=65536).contains(&cb) {
            chosen_plan.card_budget_mb = Some(cb as u64);
        }
    }

    if let Some(mi) = document.get_bool("controls", "mixed_input") {
        push("VELO_MIXED_INPUT", if mi { "1" } else { "0" }.to_owned());
    }
    if let Some(choice) = document
        .get_str("controls", "prompts")
        .as_deref()
        .and_then(prompt_choice)
        && !choice.is_empty()
    {
        push("VELO_PROMPTS", choice.to_owned());
    }
    if let Some(enabled) = document.get_bool("controls", "ds_touchpad_map") {
        push(
            "VELO_DS_TOUCHPAD_MAP",
            if enabled { "1" } else { "0" }.to_owned(),
        );
    }
    if let Some(choice) = document.get_str("controls", "pad_first_person") {
        push("VELO_PAD_FIRST_PERSON", choice.trim().to_ascii_lowercase());
    }
    if let Some(b) = document.get_bool("controls", "ds_haptics") {
        push("VELO_DS_HAPTICS", if b { "1" } else { "0" }.to_owned());
    }
    if let Some(choice) = document.get_str("controls", "ds_ps5_feel") {
        let value = match gameinput::ps5_feel_choice(&choice) {
            "on" => Some("1"),
            "off" => Some("0"),
            _ => None,
        };
        if let Some(value) = value {
            push("VELO_DS_PS5_FEEL", value.to_owned());
        }
    }
    if let Some(g) = document
        .get_i64("controls", "ds_haptics_gain")
        .filter(|g| *g != 0)
    {
        push("VELO_HAPTICS_GAIN_DB", g.to_string());
    }
    if let Some(b) = document.get_bool("controls", "ds_triggers") {
        push("VELO_DS_TRIGGERS", if b { "1" } else { "0" }.to_owned());
    }
    if let Some(this_i64) = document.get_i64("controls", "ds_trigger_strength") {
        push(
            "VELO_DS_TRIGGER_STRENGTH",
            this_i64.clamp(0, 100).to_string(),
        );
    }
    if document.get_bool("controls", "ds_trigger_rumble") == Some(false) {
        push("VELO_DS_TRIGGER_RUMBLE", "0".to_owned());
    }
    if let Some(b) = document.get_bool("controls", "ds_speaker") {
        push("VELO_DS_SPEAKER", if b { "1" } else { "0" }.to_owned());
    }
    if let Some(f64) = document.get_f64("controls", "ds_speaker_gain") {
        let clamped = f64.clamp(-24.0, 24.0);
        if clamped.fract() == 0.0 {
            push("VELO_DS_SPEAKER_GAIN_DB", (clamped as i64).to_string());
        } else {
            push("VELO_DS_SPEAKER_GAIN_DB", format_float(clamped));
        }
    }
    if let Some(b) = document.get_bool("controls", "ds_police_radio") {
        push("VELO_DS_POLICE_RADIO", if b { "1" } else { "0" }.to_owned());
    }
    if document.get_bool("controls", "ds_lightbar") == Some(false) {
        push("VELO_DS_LIGHTBAR", "off".to_owned());
    }

    let mut owned: Vec<String> = Vec::new();
    let mut add_owned = |contents: &str| {
        let trim_result = contents.trim();
        if !trim_result.is_empty()
            && !owned
                .iter()
                .any(|this_owned| this_owned.eq_ignore_ascii_case(trim_result))
        {
            owned.push(trim_result.to_owned());
        }
    };
    if document
        .get_bool("addons", "ultimate_edition")
        .unwrap_or(false)
    {
        add_owned("9PN4LLBR8RCH");
    }
    if document
        .get_bool("addons", "vice_city_pack")
        .unwrap_or(false)
    {
        add_owned("9PLVSSH8849X");
    }
    if let Some(extra) = document.get_array("addons", "extra_ids") {
        for identifier in extra {
            add_owned(&identifier);
        }
    }
    if !owned.is_empty() {
        push("VELO_OWNED", owned.join(","));
    }

    if !bench {
        let menu = read_menu_values(document);
        if let Some(chosen_mode) = menu.get("perf_overlay") {
            push(
                "VELO_PERF_OVERLAY",
                if chosen_mode == "1" {
                    "medium".to_owned()
                } else {
                    chosen_mode.clone()
                },
            );
        }
        if let Some(chord) = menu.get("overlay_pad_chord") {
            push("VELO_OVERLAY_PAD_CHORD", chord.clone());
        }
    }
    if let Some(b) = document.get_bool("ui", "hud_specs") {
        if b {
            push("VELO_HUD_SPECS", "1".to_owned());
        }
    }
    if let Some(style) = document
        .get_str("ui", "perf_overlay_style")
        .as_deref()
        .and_then(perf_overlay_style_choice)
    {
        push("VELO_PERF_OVERLAY_STYLE", style.to_owned());
    }
    if let Some(b) = document.get_bool("ui", "shader_toast") {
        push("VELO_SHADER_TOAST", if b { "1" } else { "0" }.to_owned());
    }
    if let Some(pc) = document
        .get_str("ui", "panel_corner")
        .as_deref()
        .and_then(panel_corner_choice)
    {
        push("VELO_PANEL_CORNER", pc.to_owned());
    }
    if let Some(op) = document.get_i64("ui", "panel_opacity") {
        if matches!(op, 0 | 25 | 50 | 75 | 100) {
            push("VELO_PANEL_OPACITY", op.to_string());
        }
    }
    if let Some(sc) = document.get_i64("ui", "panel_scale") {
        if (50..=150).contains(&sc) {
            push("VELO_PANEL_SCALE", sc.to_string());
        }
    }
    if let Some(column) = document.get_str("ui", "panel_color") {
        let t = column.trim().to_ascii_lowercase();
        if matches!(
            t.as_str(),
            "graphite"
                | "navy"
                | "plum"
                | "petrol"
                | "forest"
                | "wine"
                | "violet"
                | "brown"
                | "midnight"
        ) {
            push("VELO_PANEL_COLOR", t);
        }
    }
    if document.get_bool("ui", "advisor") == Some(false) {
        push("VELO_NO_ADVISOR", "1".to_owned());
    }
    if document.get_bool("ui", "boot_hint") == Some(false) {
        push("VELO_OVERLAY_HINT", "0".to_owned());
    }

    chosen_plan
}

/// Appends `hashes` to a comma-separated `VELO_SKIP_PIPELINES` string without clobbering existing entries.
pub fn append_skip_pipelines(existing: Option<&str>, hashes: &[&str]) -> String {
    let mut pieces: Vec<String> = existing
        .unwrap_or("")
        .split([',', ';', ' ', '\t'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect();
    for &hashe in hashes {
        if !pieces.iter().any(|piece| piece.eq_ignore_ascii_case(hashe)) {
            pieces.push(hashe.to_owned());
        }
    }
    pieces.join(",")
}

/// Reads `[controls]` and `[controls.bindings]` from `velo.toml` as `controls.ini`-style key/value pairs.
pub fn read_controls_entries(
    document: &VeloDocument,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut controls = BTreeMap::new();
    let mut bindings = BTreeMap::new();

    if let Some(b) = document.get_bool("controls", "kbm_enabled") {
        controls.insert("enabled".to_owned(), if b { "1" } else { "0" }.to_owned());
    }
    if let Some(b) = document.get_bool("controls", "keyboard_driving") {
        controls.insert(
            "keyboard_driving".to_owned(),
            if b { "1" } else { "0" }.to_owned(),
        );
    }
    if let Some(f64) = document.get_f64("controls", "sensitivity") {
        controls.insert("sensitivity".to_owned(), format_float(f64));
    }
    if let Some(b) = document.get_bool("controls", "invert_y") {
        controls.insert("invert_y".to_owned(), if b { "1" } else { "0" }.to_owned());
    }
    if let Some(b) = document.get_bool("controls", "wheel_invert") {
        controls.insert(
            "wheel_invert".to_owned(),
            if b { "1" } else { "0" }.to_owned(),
        );
    }
    if let Some(b) = document.get_bool("controls", "native_aim") {
        controls.insert(
            "native_aim".to_owned(),
            if b { "1" } else { "0" }.to_owned(),
        );
    }
    if let Some(b) = document.get_bool("controls", "menu_mouse") {
        controls.insert(
            "menu_mouse".to_owned(),
            if b { "1" } else { "0" }.to_owned(),
        );
    }
    if let Some(contents) = document.get_str("controls", "preset") {
        let trim_result = contents.trim();
        if !trim_result.is_empty() {
            controls.insert("profile".to_owned(), trim_result.to_ascii_lowercase());
        }
    }
    if let Some(contents) = document.get_str("controls", "vehicle_auto_center") {
        let trim_result = contents.trim();
        if !trim_result.is_empty() {
            controls.insert(
                "vehicle_auto_center".to_owned(),
                trim_result.to_ascii_lowercase(),
            );
        }
    }
    if let Some(b) = document.get_bool("controls", "shift_sprint_toggle") {
        controls.insert(
            "shift_sprint_toggle".to_owned(),
            if b { "1" } else { "0" }.to_owned(),
        );
    }
    for (k, v) in document.section_entries("controls.bindings") {
        if let Some(s) = v.as_str() {
            bindings.insert(k.to_owned(), s);
        }
    }
    (controls, bindings)
}

/// Applies `controls.ini`-style key updates into `[controls]` / `[controls.bindings]` of `velo.toml`.
pub fn set_control_entry(document: &mut VeloDocument, lookup_key: &str, value: Option<&str>) {
    let trim_result = lookup_key.trim();
    match trim_result {
        "enabled" | "kbm_enabled" => {
            document.set(
                "controls",
                "kbm_enabled",
                VeloValue::Bool(value.and_then(parse_tolerant_bool).unwrap_or(true)),
            );
        }
        "keyboard_driving" => {
            document.set(
                "controls",
                "keyboard_driving",
                VeloValue::Bool(value.and_then(parse_tolerant_bool).unwrap_or(false)),
            );
        }
        "sensitivity" => {
            if let Some(f) = value
                .and_then(|this_value| this_value.trim().parse::<f64>().ok())
                .filter(|item| item.is_finite())
            {
                document.set("controls", "sensitivity", VeloValue::Float(f));
            }
        }
        "invert_y" => {
            document.set(
                "controls",
                "invert_y",
                VeloValue::Bool(value.and_then(parse_tolerant_bool).unwrap_or(false)),
            );
        }
        "wheel_invert" => {
            document.set(
                "controls",
                "wheel_invert",
                VeloValue::Bool(value.and_then(parse_tolerant_bool).unwrap_or(false)),
            );
        }
        "native_aim" => {
            document.set(
                "controls",
                "native_aim",
                VeloValue::Bool(value.and_then(parse_tolerant_bool).unwrap_or(true)),
            );
        }
        "menu_mouse" => {
            document.set(
                "controls",
                "menu_mouse",
                VeloValue::Bool(value.and_then(parse_tolerant_bool).unwrap_or(true)),
            );
        }
        "profile" | "preset" => {
            let ascii_lowercase = value.unwrap_or("default").trim().to_ascii_lowercase();
            let normalized = if ascii_lowercase == "modern" {
                "default".to_owned()
            } else {
                ascii_lowercase
            };
            document.set("controls", "preset", VeloValue::Str(normalized));
        }
        "vehicle_auto_center" => {
            if let Some(this_value) = value {
                document.set(
                    "controls",
                    "vehicle_auto_center",
                    VeloValue::Str(this_value.trim().to_owned()),
                );
            } else {
                document.remove("controls", "vehicle_auto_center");
            }
        }
        "shift_sprint_toggle" => {
            document.set(
                "controls",
                "shift_sprint_toggle",
                VeloValue::Bool(value.and_then(parse_tolerant_bool).unwrap_or(false)),
            );
        }
        _ => match value {
            Some(this_value) => document.set(
                "controls.bindings",
                trim_result,
                VeloValue::Str(this_value.to_owned()),
            ),
            None => document.remove("controls.bindings", trim_result),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs;
    use std::process;

    #[test]
    fn dlss_auto_leaves_startup_unset_and_preset_m_stays_explicit() {
        for (input, stored, environment) in [
            ("", "default", None),
            ("default", "default", None),
            ("m", "m", Some("m")),
        ] {
            let mut document = VeloDocument::new();
            set_menu_value(&mut document, "dlss_preset", Some(input));
            let document = VeloDocument::parse(&document.serialize());
            assert_eq!(
                document.get_str("graphics", "dlss_preset").as_deref(),
                Some(stored)
            );
            assert_eq!(read_menu_values(&document)["dlss_preset"], stored);
            let chosen_plan = build_startup_plan(&document, false);
            let actual = chosen_plan
                .menu_vars
                .iter()
                .find(|(lookup_key, _)| *lookup_key == "VELO_DLSS_PRESET");
            assert_eq!(actual.map(|(_, value)| value.as_str()), environment);
        }
    }

    #[test]
    fn native_pc_port_keys_roundtrip_and_reach_startup() {
        let mut document = VeloDocument::new();
        for (lookup_key, value) in [
            ("hdr_brightness", "1.35"),
            ("sharpen_mode", "cas"),
            ("ds_haptics", "0"),
            ("ds_triggers", "0"),
            ("display_mode", "fullscreen"),
            ("pad_first_person", "steam_grip"),
        ] {
            set_menu_value(&mut document, lookup_key, Some(value));
        }
        let document = VeloDocument::parse(&document.serialize());
        let menu = read_menu_values(&document);
        assert_eq!(menu["hdr_brightness"], "1.35");
        assert_eq!(menu["sharpen_mode"], "cas");
        assert_eq!(menu["ds_haptics"], "0");
        assert_eq!(menu["ds_triggers"], "0");
        assert_eq!(menu["display_mode"], "fullscreen");
        let chosen_plan = build_startup_plan(&document, false);
        let variables: BTreeMap<&str, &str> = chosen_plan
            .menu_vars
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect();
        assert_eq!(variables.get("VELO_HDR_BRIGHTNESS"), Some(&"1.35"));
        assert_eq!(variables.get("VELO_SHARPEN_MODE"), Some(&"cas"));
        assert_eq!(variables.get("VELO_DS_HAPTICS"), Some(&"0"));
        assert_eq!(variables.get("VELO_DS_TRIGGERS"), Some(&"0"));
        assert_eq!(
            document.get_str("controls", "pad_first_person").as_deref(),
            Some("steam_grip")
        );
    }

    #[test]
    fn cleared_pc_port_keys_fall_back_to_their_defaults() {
        let mut document = VeloDocument::new();
        for lookup_key in [
            "hdr_brightness",
            "sharpen_mode",
            "display_mode",
            "pad_first_person",
            "ds_haptics",
        ] {
            set_menu_value(&mut document, lookup_key, None);
        }
        set_menu_value(&mut document, "hdr_brightness", Some("9.0"));
        let document = VeloDocument::parse(&document.serialize());
        assert_eq!(document.get_f64("display", "hdr_brightness"), Some(1.0));
        assert_eq!(
            document.get_str("graphics", "sharpen_mode").as_deref(),
            Some("cas")
        );
        assert_eq!(
            document.get_str("display", "window_mode").as_deref(),
            Some("borderless")
        );
        assert_eq!(
            document.get_str("controls", "pad_first_person").as_deref(),
            Some("off")
        );
        assert_eq!(document.get_bool("controls", "ds_haptics"), Some(true));
        for (raw_value, expected) in [
            (0.5, Some("0.50")),
            (4.0, Some("4.00")),
            (0.2, None),
            (f64::NAN, None),
        ] {
            assert_eq!(hdr_brightness_choice(raw_value).as_deref(), expected);
        }
        for (raw_value, expected) in [
            ("NIS", Some("nis")),
            (" fidelityfx ", Some("cas")),
            ("xess", None),
        ] {
            assert_eq!(sharpen_mode_choice(raw_value), expected);
        }
    }

    #[test]
    fn parses_bom_comments_windows_paths_and_roundtrips_losslessly() {
        let raw_value = "\u{FEFF}# Top comment\n\
            [meta]\n\
            schema_version = 1 ; inline semicolon comment\n\
            game_dir = \"D:\\Games\\GTA6\\Content\" # unescaped Windows backslashes\n\
            cache_dir = 'C:\\Users\\Alice\\AppData\\Local\\velo\\cache-v07'\n\
            setup_done = on\n\
            custom_meta_keep = \"stay\"\n\
            \n\
            [display]\n\
            resolution = 2560x1080\n\
            hdr = true\n\
            hdr_peak_nits = 1200\n\
            \n\
            [addons]\n\
            ultimate_edition = true\n\
            extra_ids = [\"9AAA\", \"9BBB\"]\n\
            \n\
            [user.custom_section]\n\
            mystery_flag = 42\n";

        let document = VeloDocument::parse(raw_value);
        assert_eq!(document.get_i64("meta", "schema_version"), Some(1));
        assert_eq!(
            document.get_str("meta", "game_dir").as_deref(),
            Some(r"D:\Games\GTA6\Content")
        );
        assert_eq!(
            document.get_str("meta", "cache_dir").as_deref(),
            Some(r"C:\Users\Alice\AppData\Local\velo\cache-v07")
        );
        assert_eq!(document.get_bool("meta", "setup_done"), Some(true));
        assert_eq!(
            document.get_str("display", "resolution").as_deref(),
            Some("2560x1080")
        );
        assert_eq!(document.get_i64("display", "hdr_peak_nits"), Some(1200));
        assert_eq!(
            document.get_array("addons", "extra_ids"),
            Some(vec!["9AAA".to_owned(), "9BBB".to_owned()])
        );
        assert_eq!(
            document.get_i64("user.custom_section", "mystery_flag"),
            Some(42)
        );

        let serialized = document.serialize();
        assert!(
            serialized.contains("game_dir = 'D:\\Games\\GTA6\\Content'"),
            "{serialized}"
        );
        assert!(
            serialized.contains("custom_meta_keep = \"stay\""),
            "{serialized}"
        );
        assert!(
            serialized.contains("[user.custom_section]\nmystery_flag = 42"),
            "{serialized}"
        );

        let reparsed = VeloDocument::parse(&serialized);
        assert_eq!(
            reparsed.get_str("meta", "game_dir"),
            document.get_str("meta", "game_dir")
        );
        assert_eq!(
            reparsed.get_i64("user.custom_section", "mystery_flag"),
            Some(42)
        );
        assert_eq!(
            reparsed.get_str("meta", "custom_meta_keep").as_deref(),
            Some("stay")
        );
    }

    #[test]
    fn a_dirty_flush_keeps_what_another_writer_saved_and_writes_only_this_sessions_edits() {
        let folder = env::temp_dir().join(format!(
            "velo-lmb-merge-test-{}",
            TMP_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::create_dir_all(&folder);
        let file_path = folder.join("velo.toml");
        fs::write(&file_path, "[graphics]\nvignette = true\n").unwrap();
        let writer = AsyncWriter {
            state: Mutex::new(HashMap::new()),
            cv: Condvar::new(),
        };
        let mut slot = new_slot(disk_doc(&file_path).unwrap(), Instant::now());
        slot.doc
            .set("display", "hdr_peak_nits", VeloValue::Int(900));
        slot.dirty = true;
        slot.generation = 1;
        writer.state.lock().unwrap().insert(file_path.clone(), slot);
        fs::write(
            &file_path,
            "[graphics]\nvignette = false\n[ui]\nhud_specs = true\n",
        )
        .unwrap();

        flush_slot_under_io_lock_with(&writer, &file_path, write_atomic_bytes).unwrap();

        let disk = VeloDocument::parse(&fs::read_to_string(&file_path).unwrap());
        assert_eq!(disk.get_i64("display", "hdr_peak_nits"), Some(900));
        assert_eq!(disk.get_bool("graphics", "vignette"), Some(false));
        assert_eq!(disk.get_bool("ui", "hud_specs"), Some(true));
        let current_state = writer.state.lock().unwrap();
        let slot = current_state.get(&file_path).unwrap();
        assert!(!slot.dirty);
        assert_eq!(slot.doc.get_bool("graphics", "vignette"), Some(false));
        drop(current_state);
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn an_atomic_update_over_pending_edits_keeps_what_another_writer_saved() {
        let folder = env::temp_dir().join(format!(
            "velo-lmb-merge-test-{}",
            TMP_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::create_dir_all(&folder);
        let file_path = folder.join("velo.toml");
        fs::write(&file_path, "[graphics]\nvignette = true\n").unwrap();
        update_async(&file_path, |document| {
            document.set("display", "hdr_peak_nits", VeloValue::Int(900))
        })
        .unwrap();
        fs::write(
            &file_path,
            "[graphics]\nvignette = false\n[ui]\nhud_specs = true\n",
        )
        .unwrap();

        update_atomic(&file_path, |document| {
            document.set("display", "hdr_paper_white_nits", VeloValue::Int(240))
        })
        .unwrap();

        let disk = VeloDocument::parse(&fs::read_to_string(&file_path).unwrap());
        assert_eq!(disk.get_i64("display", "hdr_peak_nits"), Some(900));
        assert_eq!(disk.get_i64("display", "hdr_paper_white_nits"), Some(240));
        assert_eq!(disk.get_bool("graphics", "vignette"), Some(false));
        assert_eq!(disk.get_bool("ui", "hud_specs"), Some(true));
        flush_velo_writes_sync().unwrap();
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn async_writer_coalesces_burst_edits_and_flushes_synchronously_without_loss() {
        let folder = env::temp_dir().join(format!(
            "velo-lmb-async-test-{}",
            TMP_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::create_dir_all(&folder);
        let file_path = folder.join("velo.toml");
        fs::write(
            &file_path,
            "[graphics]
vignette = true
",
        )
        .unwrap();

        let flushes_before = slot_flush_count(&file_path);
        for index in 0..20i64 {
            update_async(&file_path, |document| {
                document.set(
                    "display",
                    "hdr_peak_nits",
                    VeloValue::Int(400 + index * 100),
                );
            })
            .unwrap();
        }
        // In-memory read-after-write immediately reflects the 20th edit before disk flush.
        let memory = VeloDocument::load_file(&file_path).unwrap();
        assert_eq!(memory.get_i64("display", "hdr_peak_nits"), Some(2300));
        assert_eq!(memory.get_bool("graphics", "vignette"), Some(true));

        // Explicit sync flush writes atomically to disk immediately with zero data loss.
        flush_velo_writes_sync().unwrap();
        let disk = VeloDocument::parse(&fs::read_to_string(&file_path).unwrap());
        assert_eq!(disk.get_i64("display", "hdr_peak_nits"), Some(2300));
        assert_eq!(disk.get_bool("graphics", "vignette"), Some(true));
        let flushes_after_sync = slot_flush_count(&file_path);
        assert!(flushes_after_sync >= flushes_before + 1);

        // Background coalescing: 10 rapid edits coalesce into 1 disk write after the 250ms debounce.
        let before_background = slot_flush_count(&file_path);
        for index in 0..10i64 {
            update_async(&file_path, |document| {
                document.set(
                    "display",
                    "hdr_paper_white_nits",
                    VeloValue::Int(100 + index * 20),
                );
            })
            .unwrap();
        }
        std::thread::sleep(Duration::from_millis(450));
        let disk_background = VeloDocument::parse(&fs::read_to_string(&file_path).unwrap());
        assert_eq!(
            disk_background.get_i64("display", "hdr_paper_white_nits"),
            Some(280)
        );
        assert_eq!(
            slot_flush_count(&file_path) - before_background,
            1,
            "10 rapid writes should coalesce into a single background flush"
        );
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn atomic_update_preserves_unknowns_and_canonical_game_keys() {
        let folder = env::temp_dir().join(format!("velo-lmb-cfg-{}", process::id()));
        let _ = fs::remove_dir_all(&folder);
        let file_path = folder.join("velo.toml");
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            &file_path,
            "[meta]\nschema_version = 1\n[graphics.game]\nupscaler = \"fsr\"\nshadow_quality = \"high\"\n[custom]\nkeep = \"yes\"\n",
        )
        .unwrap();

        update_atomic(&file_path, |document| {
            set_game_setting(document, "upscaler", "dlss-rr");
            set_game_setting(document, "resolution", "2560x1080");
            set_menu_value(document, "dlss_preset", Some("m"));
        })
        .unwrap();

        let reloaded = VeloDocument::load_file(&file_path).unwrap();
        assert_eq!(
            reloaded.get_str("graphics", "upscaler").as_deref(),
            Some("dlss-rr")
        );
        assert_eq!(
            reloaded.get("graphics.game", "upscaler"),
            None,
            "duplicate cleaned"
        );
        assert_eq!(
            reloaded
                .get_str("graphics.game", "shadow_quality")
                .as_deref(),
            Some("high")
        );
        assert_eq!(
            reloaded.get_str("display", "resolution").as_deref(),
            Some("2560x1080")
        );
        assert_eq!(
            reloaded.get_str("graphics", "dlss_preset").as_deref(),
            Some("m")
        );
        assert_eq!(reloaded.get_str("custom", "keep").as_deref(), Some("yes"));

        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn startup_plan_turns_the_water_disturber_order_off_only_when_saved_off() {
        for (stored, expected) in [
            ("false", Some("0")),
            ("\"off\"", Some("0")),
            ("0", Some("0")),
            ("true", None),
            ("\"on\"", None),
        ] {
            let document =
                VeloDocument::parse(&format!("[graphics]\nwater_disturber_order = {stored}\n"));
            let chosen_plan = build_startup_plan(&document, false);
            let actual = chosen_plan
                .menu_vars
                .iter()
                .find(|(k, _)| *k == "VELO_WATER_DISTURBER_ORDER")
                .map(|(_, v)| v.as_str());
            assert_eq!(actual, expected, "{stored}");
        }
        let chosen_plan = build_startup_plan(&VeloDocument::parse(""), false);
        assert!(
            chosen_plan
                .menu_vars
                .iter()
                .all(|(k, _)| *k != "VELO_WATER_DISTURBER_ORDER")
        );
    }

    #[test]
    fn startup_plan_separates_overrides_and_keeps_mfg_off_for_skodar_and_frame_warp() {
        let document = VeloDocument::parse(
            "[display]\n\
             hdr = true\n\
             hdr_peak_nits = 1400\n\
             vsync = true\n\
             [graphics]\n\
             dlss_preset = \"m\"\n\
             frame_generator = \"skodar\"\n\
             frame_generation = \"4x\"\n\
             streamline = \"auto\"\n\
             mfg_unlocker = \"auto\"\n\
             heatwave = false\n\
             [addons]\n\
             ultimate_edition = true\n\
             vice_city_pack = true\n\
             extra_ids = [\"9PN4LLBR8RCH\", \"9EXTRA\"]\n\
             [ui]\n\
             hud_specs = true\n\
             [overrides]\n\
             VELO_CUSTOM_PIN = \"42\"\n\
             VELO_CLEAR_ME = \"\"\n",
        );

        let chosen_plan = build_startup_plan(&document, false);
        assert!(
            !chosen_plan.skodar_at_start,
            "skodar is retired and aliases unified Streamline"
        );
        assert!(chosen_plan.heatwave_off);
        assert_eq!(
            chosen_plan.overrides,
            vec![
                ("VELO_CUSTOM_PIN".to_owned(), Some("42".to_owned())),
                ("VELO_CLEAR_ME".to_owned(), None),
            ]
        );
        let menu_map: BTreeMap<&str, &str> = chosen_plan
            .menu_vars
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect();
        assert_eq!(menu_map.get("VELO_DLSS_PRESET"), Some(&"m"));
        assert_eq!(
            menu_map.get("VELO_MFG_UNLOCKER"),
            None,
            "aliased skodar does not conflict with MFG"
        );
        assert_eq!(
            menu_map.get("VELO_FG_BACKEND"),
            None,
            "streamline=auto leaves VELO_FG_BACKEND unset for soft fallback"
        );
        assert_eq!(menu_map.get("VELO_HUD_SPECS"), Some(&"1"));
        assert_eq!(menu_map.get("VELO_HDR"), Some(&"1"));
        assert_eq!(menu_map.get("VELO_HDR_PEAK_NITS"), Some(&"1400"));
        assert_eq!(
            menu_map.get("VELO_OWNED"),
            Some(&"9PN4LLBR8RCH,9PLVSSH8849X,9EXTRA")
        );

        let appended = append_skip_pipelines(Some("deadbeef"), HEATWAVE_SKIP_HASHES);
        assert_eq!(
            appended,
            "deadbeef,0ae87df57872cddb,a9f81cb27f8acf70,731a39171b568298"
        );
    }

    #[test]
    fn the_startup_plan_uses_the_saved_fg_camera_and_honors_overrides() {
        for camera in ["projection", "synced", "real"] {
            let document = VeloDocument::parse(&format!("[graphics]\nfg_camera = \"{camera}\"\n"));
            assert!(
                build_startup_plan(&document, false)
                    .resolve(|_| false)
                    .contains(&StartupEnv::Menu("VELO_FG_CAMERA", camera.to_owned()))
            );
        }
        let document = VeloDocument::parse(
            "[graphics]\nfg_camera = \"synced\"\n[overrides]\nVELO_FG_CAMERA = \"real\"\n",
        );
        let environment = build_startup_plan(&document, false).resolve(|_| false);
        assert!(environment.contains(&StartupEnv::Override(
            "VELO_FG_CAMERA".to_owned(),
            "real".to_owned()
        )));
        assert!(
            !environment
                .iter()
                .any(|change| matches!(change, StartupEnv::Menu("VELO_FG_CAMERA", _)))
        );
    }

    #[test]
    fn the_startup_plan_takes_the_canonical_fg_backend_names() {
        for (fg_backend, desired) in [
            ("dlss_ngx", Some("ngx")),
            ("dlss_streamline", Some("streamline")),
            ("ngx", Some("ngx")),
            ("streamline", Some("streamline")),
            ("auto", None),
        ] {
            let document =
                VeloDocument::parse(&format!("[graphics]\nfg_backend = \"{fg_backend}\"\n"));
            let chosen_plan = build_startup_plan(&document, false);
            let pushed = chosen_plan
                .menu_vars
                .iter()
                .find(|(k, _)| *k == "VELO_FG_BACKEND")
                .map(|(_, v)| v.as_str());
            assert_eq!(pushed, desired, "{fg_backend}");
        }
    }

    fn startup(document: &str, inherited: &[&str]) -> Vec<StartupEnv> {
        let chosen_plan = build_startup_plan(&VeloDocument::parse(document), false);
        chosen_plan.resolve(|variable| {
            inherited
                .iter()
                .any(|this_inherited| this_inherited.eq_ignore_ascii_case(variable))
        })
    }

    fn set_by(changes: &[StartupEnv], variable: &str) -> Option<String> {
        changes.iter().find_map(|change| match change {
            StartupEnv::Override(k, v) if k.eq_ignore_ascii_case(variable) => Some(v.clone()),
            StartupEnv::Menu(k, v) if k.eq_ignore_ascii_case(variable) => Some(v.clone()),
            _ => None,
        })
    }

    #[test]
    fn numeric_hdr_vignette_survives_unrelated_native_and_f10_writes() {
        let mut document = VeloDocument::parse(
            "[graphics]\nvignette = true\n[graphics.game]\nhdr_vignette = \"0.50\"\nmotion_blur = \"on\"\n",
        );
        set_menu_value(&mut document, "sharpen_mode", Some("cas"));
        set_menu_value(&mut document, "display_mode", Some("fullscreen"));
        set_menu_value(&mut document, "vignette", Some("1"));
        set_menu_value(&mut document, "ds_haptics", Some("0"));
        set_game_setting(&mut document, "upscaler", "dlss");
        set_game_setting(&mut document, "hdr_peak_nits", "1500");
        set_game_setting(&mut document, "motion_blur", "off");
        let document = VeloDocument::parse(&document.serialize());
        assert_eq!(
            document.get_str("graphics.game", "hdr_vignette").as_deref(),
            Some("0.50")
        );
        let game: BTreeMap<String, String> = read_game_settings(&document).into_iter().collect();
        assert_eq!(game.get("hdr_vignette").map(String::as_str), Some("0.50"));
        assert_eq!(game.get("hdr_peak_nits").map(String::as_str), Some("1500"));
    }

    #[test]
    fn a_sparse_file_starts_at_the_registry_upscaler_mode_and_saved_modes_and_overrides_still_win()
    {
        let chosen_mode = |contents: &str| {
            read_game_settings(&VeloDocument::parse(contents))
                .into_iter()
                .find(|(k, _)| k == "upscaler_mode")
                .map(|(_, v)| v)
        };
        for sparse in [
            "",
            "[graphics]\nupscaler = \"dlss\"\n",
            "[graphics]\nupscaler_mode = \"\"\n",
            "[graphics]\nupscaler_mode = \"default\"\n",
        ] {
            assert_eq!(
                chosen_mode(sparse).as_deref(),
                Some("quality"),
                "{sparse:?}"
            );
            assert_eq!(
                set_by(&startup(sparse, &[]), "VELO_UPSCALER_SCALE").as_deref(),
                Some("quality"),
                "{sparse:?}"
            );
        }
        for (stored, engine) in [
            ("perf", "performance"),
            ("ultra-quality", "ultra quality"),
            ("balanced", "balanced"),
        ] {
            let contents = format!("[graphics]\nupscaler_mode = \"{stored}\"\n");
            assert_eq!(chosen_mode(&contents).as_deref(), Some(engine), "{stored}");
            assert_eq!(
                set_by(&startup(&contents, &[]), "VELO_UPSCALER_SCALE").as_deref(),
                Some(engine),
                "{stored}"
            );
        }
        let pinned = "[overrides]\nVELO_UPSCALER_SCALE = \"performance\"\n";
        assert_eq!(
            set_by(&startup(pinned, &[]), "VELO_UPSCALER_SCALE").as_deref(),
            Some("performance")
        );
    }

    #[test]
    fn first_person_fov_round_trips_through_controls_and_defaults_to_off() {
        let game = |contents: &str| -> BTreeMap<String, String> {
            read_game_settings(&VeloDocument::parse(contents))
                .into_iter()
                .collect()
        };
        assert_eq!(game("").get("first_person_fov"), None);
        assert_eq!(
            game("[controls]\nfirst_person_fov = 0\n").get("first_person_fov"),
            None
        );
        for degrees in [60, 95, 120] {
            let read = game(&format!("[controls]\nfirst_person_fov = {degrees}\n"));
            assert_eq!(
                read.get("first_person_fov").map(String::as_str),
                Some(degrees.to_string().as_str())
            );
        }
        for invalid in ["59", "121", "-1", "\"wide\"", "true"] {
            assert_eq!(
                game(&format!("[controls]\nfirst_person_fov = {invalid}\n"))
                    .get("first_person_fov"),
                None,
                "{invalid}"
            );
        }

        let mut document = VeloDocument::parse("[graphics.game]\nfirst_person_fov = 80\n");
        set_game_setting(&mut document, "first_person_fov", "95");
        let document = VeloDocument::parse(&document.serialize());
        assert_eq!(
            document.get("controls", "first_person_fov"),
            Some(&VeloValue::Int(95))
        );
        assert_eq!(document.get("graphics.game", "first_person_fov"), None);
        assert_eq!(
            read_game_settings(&document)
                .into_iter()
                .find(|(k, _)| k == "first_person_fov")
                .map(|(_, v)| v)
                .as_deref(),
            Some("95")
        );

        let mut document = document;
        set_game_setting(&mut document, "first_person_fov", "default");
        let document = VeloDocument::parse(&document.serialize());
        assert_eq!(
            document.get("controls", "first_person_fov"),
            Some(&VeloValue::Int(0))
        );
        assert!(
            read_game_settings(&document)
                .iter()
                .all(|(k, _)| k != "first_person_fov")
        );
        assert!(
            startup("[controls]\nfirst_person_fov = 95\n", &[])
                .iter()
                .all(|change| !format!("{change:?}").contains("FOV"))
        );
    }

    #[test]
    fn auto_vrr_pacing_never_joins_an_effective_frame_rate() {
        let auto_vrr = "[display]\nframe_pacing = \"auto_vrr\"\nframe_rate = 0\n";
        assert_eq!(
            set_by(&startup(auto_vrr, &[]), "VELO_FRAME_PACING").as_deref(),
            Some("auto")
        );
        assert_eq!(
            set_by(
                &startup(auto_vrr, &["VELO_FRAME_RATE"]),
                "VELO_FRAME_PACING"
            ),
            None
        );
        let pinned = format!(
            "{auto_vrr}[overrides]\nVELO_FRAME_RATE = \"141\"\nVELO_FRAME_PACING = \"auto\"\n"
        );
        let changes = startup(&pinned, &[]);
        assert_eq!(set_by(&changes, "VELO_FRAME_RATE").as_deref(), Some("141"));
        assert_eq!(set_by(&changes, "VELO_FRAME_PACING"), None);
        let cleared = format!("{auto_vrr}[overrides]\nVELO_FRAME_RATE = \"\"\n");
        assert_eq!(
            set_by(
                &startup(&cleared, &["VELO_FRAME_RATE"]),
                "VELO_FRAME_PACING"
            )
            .as_deref(),
            Some("auto")
        );
    }

    #[test]
    fn saved_ui_half_defaults_unless_explicitly_overridden() {
        let graphics = "[graphics]\nui_half = \"half\"\n";
        let stored = startup(graphics, &[]);
        assert_eq!(set_by(&stored, "VELO_UI_HALF"), None);
        let forced = startup(
            &format!("{graphics}[overrides]\nVELO_UI_HALF = \"1\"\n"),
            &[],
        );
        assert_eq!(set_by(&forced, "VELO_UI_HALF").as_deref(), Some("1"));

        let upgraded = VeloDocument::from_file_text(graphics);
        assert_eq!(
            upgraded.get_str("graphics", "ui_half").as_deref(),
            Some("default")
        );
        assert_eq!(
            set_by(
                &build_startup_plan(&upgraded, false).resolve(|_| false),
                "VELO_UI_HALF"
            ),
            None
        );
    }

    #[test]
    fn an_empty_override_keeps_its_variable_unset_through_every_startup_export() {
        for lookup_key in ["VELO_SHARPEN_MODE", "velo_sharpen_mode"] {
            let changes = startup(
                &format!("[graphics]\nsharpen_mode = \"cas\"\n[overrides]\n{lookup_key} = \"\"\n"),
                &[],
            );
            assert_eq!(
                changes.first(),
                Some(&StartupEnv::Unset(lookup_key.to_owned()))
            );
            assert_eq!(set_by(&changes, "VELO_SHARPEN_MODE"), None);
        }
        let low = "[graphics]\nlow_memory = \"on\"\nheatwave = false\n[overrides]\nVELO_WC_KEEP = \"\"\nVELO_SKIP_PIPELINES = \"\"\n";
        let chosen_plan = build_startup_plan(&VeloDocument::parse(low), false);
        assert!(chosen_plan.clears("velo_skip_pipelines"));
        assert_eq!(
            set_by(&chosen_plan.resolve(|_| false), "VELO_WC_KEEP"),
            None
        );
        assert_eq!(
            set_by(&chosen_plan.resolve(|_| false), "VELO_SHED_DXIL").as_deref(),
            Some("1")
        );
    }

    #[test]
    fn dualsense_rows_export_what_the_pad_code_reads() {
        let variables = |document: &str| startup(&format!("[controls]\n{document}"), &[]);
        let custom = variables(
            "ds_haptics_gain = -6\nds_trigger_strength = 50\nds_trigger_rumble = false\nds_lightbar = false\n",
        );
        assert_eq!(
            set_by(&custom, "VELO_HAPTICS_GAIN_DB").as_deref(),
            Some("-6")
        );
        assert_eq!(set_by(&custom, "VELO_DS_HAPTICS_GAIN_DB"), None);
        assert_eq!(
            set_by(&custom, "VELO_DS_TRIGGER_STRENGTH").as_deref(),
            Some("50")
        );
        assert_eq!(
            set_by(&custom, "VELO_DS_TRIGGER_RUMBLE").as_deref(),
            Some("0")
        );
        assert_eq!(set_by(&custom, "VELO_DS_LIGHTBAR").as_deref(), Some("off"));
        let defaults = variables(
            "ds_haptics_gain = 0\nds_trigger_strength = 100\nds_trigger_rumble = true\nds_lightbar = true\n",
        );
        assert_eq!(set_by(&defaults, "VELO_HAPTICS_GAIN_DB"), None);
        assert_eq!(set_by(&defaults, "VELO_DS_TRIGGER_RUMBLE"), None);
        assert_eq!(set_by(&defaults, "VELO_DS_LIGHTBAR"), None);
    }

    #[test]
    fn neural_rendering_percentages_reach_the_runtime_as_fractions() {
        let changes = startup(
            "[graphics]\ndlss_nr = true\ndlss_nr_build = \"fp8\"\ndlss_nr_intensity = 100\ndlss_nr_structure = 50\ndlss_nr_tone = 5\ndlss_nr_skin = 0.25\n",
            &[],
        );
        for (variable, expected) in [
            ("VELO_DLSS_NR_BUILD", "fp8"),
            ("VELO_DLSS_NR_INTENSITY", "1.00"),
            ("VELO_DLSS_NR_STRUCTURE", "0.50"),
            ("VELO_DLSS_NR_TONE", "0.05"),
            ("VELO_DLSS_NR_SKIN", "0.25"),
        ] {
            assert_eq!(
                set_by(&changes, variable).as_deref(),
                Some(expected),
                "{variable}"
            );
        }
        for (raw_value, expected) in [
            (VeloValue::Int(250), "1.00"),
            (VeloValue::Str("75".into()), "0.75"),
            (VeloValue::Float(-3.0), "0.00"),
        ] {
            assert_eq!(nr_fraction(&raw_value).as_deref(), Some(expected));
        }
    }

    #[test]
    fn background_cap_uses_the_frame_clock_variable() {
        let changes = startup("[display]\nbackground_fps = 30\n", &[]);
        assert_eq!(
            set_by(&changes, "VELO_UNFOCUSED_FPS").as_deref(),
            Some("30")
        );
        assert_eq!(set_by(&changes, "VELO_BACKGROUND_FPS"), None);
        assert_eq!(
            velo_gpu::frame::parse_unfocused_fps(
                set_by(&changes, velo_gpu::frame::UNFOCUSED_FPS_VAR).as_deref()
            ),
            Some(30)
        );
    }

    #[test]
    fn low_memory_applies_the_launcher_bundle_and_prewarm_off_is_kept() {
        let low = startup(
            "[graphics]\nlow_memory = \"on\"\nprewarm_tier = \"full\"\n",
            &["VELO_COPY_SLABS_MB"],
        );
        for (variable, value) in LOW_MEMORY_VARS
            .into_iter()
            .filter(|(variable, _)| *variable != "VELO_COPY_SLABS_MB")
        {
            assert_eq!(set_by(&low, variable).as_deref(), Some(value), "{variable}");
        }
        assert_eq!(set_by(&low, "VELO_COPY_SLABS_MB"), None);
        assert_eq!(
            set_by(&low, "VELO_PREWARM_TIER").as_deref(),
            Some("essential")
        );
        let auto = startup(
            "[graphics]\nlow_memory = \"auto\"\nprewarm_tier = \"full\"\n",
            &[],
        );
        assert_eq!(set_by(&auto, "VELO_SHED_DXIL"), None);
        assert_eq!(set_by(&auto, "VELO_PREWARM_TIER").as_deref(), Some("full"));
        for (tier, expected) in [("off", "off"), ("none", "off"), ("fast", "fast")] {
            let document = format!("[graphics]\nlow_memory = \"on\"\nprewarm_tier = \"{tier}\"\n");
            assert_eq!(
                set_by(&startup(&document, &[]), "VELO_PREWARM_TIER").as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn vram_limit_exports_a_percentage_and_respects_startup_priority() {
        const VAR: &str = "VELO_CARD_BUDGET_PERCENT";
        const CAPPED: &str = "[graphics]\nvram_limit = '80'\n";
        assert_eq!(set_by(&startup(CAPPED, &[]), VAR).as_deref(), Some("80"));
        assert_eq!(set_by(&startup(CAPPED, &[VAR]), VAR), None);

        let overridden = format!("{CAPPED}[overrides]\nvelo_card_budget_percent = '90'\n");
        let changes = startup(&overridden, &[]);
        assert!(changes.contains(&StartupEnv::Override(
            "velo_card_budget_percent".to_owned(),
            "90".to_owned()
        )));
        assert!(
            !changes
                .iter()
                .any(|change| matches!(change, StartupEnv::Menu(VAR, _)))
        );

        let cleared = format!("{CAPPED}[overrides]\n{VAR} = ''\n");
        assert!(startup(&cleared, &[]).contains(&StartupEnv::Unset(VAR.to_owned())));
        assert_eq!(set_by(&startup(&cleared, &[]), VAR), None);
    }

    #[test]
    fn vram_limit_off_or_outside_bounds_does_not_export_a_percentage() {
        for value in ["off", "49", "96"] {
            let contents = format!("[graphics]\nvram_limit = '{value}'\n");
            assert_eq!(
                set_by(&startup(&contents, &[]), "VELO_CARD_BUDGET_PERCENT"),
                None
            );
        }
    }

    #[test]
    fn a_missing_window_mode_starts_borderless_like_the_launcher() {
        assert_eq!(
            set_by(&startup("[display]\n", &[]), "VELO_DISPLAY_MODE").as_deref(),
            Some("borderless")
        );
        assert_eq!(
            set_by(
                &startup("[display]\nwindow_mode = \"windowed\"\n", &[]),
                "VELO_DISPLAY_MODE"
            )
            .as_deref(),
            Some("windowed")
        );
    }

    #[test]
    fn preset_parity_ps5_pro_applies_and_boots_expected_settings() {
        use velo_settings_core::presets::{BUILTIN_PRESETS, apply_preset, detect_active_preset};
        use velo_settings_core::toml::VeloDoc;

        let ps5 = BUILTIN_PRESETS
            .iter()
            .find(|builtin_preset| builtin_preset.name == "ps5_pro")
            .expect("ps5_pro");
        let mut document =
            VeloDoc::parse("[graphics]\nlod_scale = \"4\"\n[display]\nframe_rate = 90\n");
        apply_preset(&mut document, ps5);
        assert_eq!(
            detect_active_preset(&document, &*BUILTIN_PRESETS),
            "ps5_pro"
        );
        assert_eq!(
            document.get("graphics", "lod_scale"),
            None,
            "quality key cleared by preset"
        );
        assert_eq!(
            document.get("display", "frame_rate"),
            Some(&velo_settings_core::toml::VeloValue::Int(90)),
            "personal key preserved"
        );

        let loaded = VeloDocument::from_file_text(&document.to_toml());
        let read: BTreeMap<String, String> = read_game_settings(&loaded).into_iter().collect();
        assert_eq!(
            read.get("volumetrics_quality").map(String::as_str),
            Some("high")
        );

        let launcher = include_str!(
            "../../../../packaging/frontier-launcher/bin/presets/launcher/PS5 Pro.ini"
        );
        let snapshots = [
            include_str!("preset_parity/launcher_s.txt"),
            include_str!("preset_parity/launcher_x.txt"),
        ];
        for (lookup_key, value, encoded) in
            [("rr_raw", "on", "b:true"), ("rt_ultra", "crisp", "s:crisp")]
        {
            let ini_line = format!("launcher.{lookup_key} = {value}");
            assert!(
                launcher.lines().any(|text_line| text_line == ini_line),
                "{ini_line}"
            );
            let snapshot_line = format!("ps5-pro|graphics|{lookup_key}|{encoded}");
            for snapshot in snapshots {
                assert!(
                    snapshot.lines().any(|text_line| text_line == snapshot_line),
                    "{snapshot_line}"
                );
            }
        }
        for lookup_key in [
            "directional_shadow_quality",
            "local_shadow_quality",
            "ped_max_texture_quality",
            "ped_prop_max_texture_quality",
            "weapon_max_texture_quality",
            "max_tex_upgrades_per_frame",
        ] {
            let value = read
                .get(lookup_key)
                .unwrap_or_else(|| panic!("missing boot value for {lookup_key}"));
            let ini_line = format!("{lookup_key} = {value}");
            assert!(
                launcher.lines().any(|text_line| text_line == ini_line),
                "{ini_line}"
            );
            let snapshot_line = format!("ps5-pro|graphics.game|{lookup_key}|s:{value}");
            for snapshot in snapshots {
                assert!(
                    snapshot.lines().any(|text_line| text_line == snapshot_line),
                    "{snapshot_line}"
                );
            }
        }
    }

    #[test]
    fn boot_hint_and_low_memory_off_emit_expected_startup_vars() {
        let rr_override = startup(
            "[graphics]\nrr_raw = true\n[overrides]\nVELO_RR_RAW = '1'\nVELO_RR_RAW_TITLE = 'hooks'\n",
            &[],
        );
        assert_eq!(set_by(&rr_override, "VELO_RR_RAW").as_deref(), Some("1"));
        assert_eq!(
            set_by(&rr_override, "VELO_RR_RAW_TITLE").as_deref(),
            Some("hooks")
        );

        let hint_off = startup("[ui]\nboot_hint = false\n", &[]);
        assert_eq!(set_by(&hint_off, "VELO_OVERLAY_HINT").as_deref(), Some("0"));
        let hint_on = startup("[ui]\nboot_hint = true\n", &[]);
        assert_eq!(set_by(&hint_on, "VELO_OVERLAY_HINT"), None);

        let lm_off = startup("[graphics]\nlow_memory = \"off\"\n", &[]);
        assert_eq!(set_by(&lm_off, "VELO_LOW_MEMORY").as_deref(), Some("0"));
        assert_eq!(set_by(&lm_off, "VELO_SHED_DXIL"), None);
        let lm_auto = startup("[graphics]\nlow_memory = \"auto\"\n", &[]);
        assert_eq!(set_by(&lm_auto, "VELO_LOW_MEMORY"), None);
        let lm_on = startup("[graphics]\nlow_memory = \"on\"\n", &[]);
        assert_eq!(set_by(&lm_on, "VELO_LOW_MEMORY").as_deref(), Some("1"));
    }

    #[test]
    fn achievements_section_round_trips_and_clamps_values() {
        use crate::achievements::{AchievementsConfig, ToastPosition, ToastsMode};

        let mut document = VeloDocument::new();
        assert_eq!(
            read_achievements_config(&document),
            AchievementsConfig::default()
        );

        let custom = AchievementsConfig {
            enabled: true,
            toasts: ToastsMode::On,
            sound: false,
            volume: 85,
            position: ToastPosition::BottomRight,
            hide_secrets: false,
            progress_toasts: true,
        };
        write_achievements_config(&mut document, &custom);
        let contents = document.serialize();
        assert!(contents.contains("[achievements]"));
        let reparsed = VeloDocument::parse(&contents);
        assert_eq!(read_achievements_config(&reparsed), custom);

        let noisy = VeloDocument::parse(
            "[achievements]\nenabled = off\ntoasts = off\nsound = 0\nvolume = 250\nposition = bottom_center\nhide_secrets = false\nprogress_toasts = on\n",
        );
        let parsed = read_achievements_config(&noisy);
        assert!(!parsed.enabled);
        assert_eq!(parsed.toasts, ToastsMode::Off);
        assert!(!parsed.sound);
        assert_eq!(parsed.volume, 100);
        assert_eq!(parsed.position, ToastPosition::BottomCenter);
        assert!(!parsed.hide_secrets);
        assert!(parsed.progress_toasts);

        // Unified toast aliases + case-insensitive section/key matching.
        for (raw_value, expected) in [
            ("auto", ToastsMode::Auto),
            ("AUTO", ToastsMode::Auto),
            ("on", ToastsMode::On),
            ("always", ToastsMode::On),
            ("ALWAYS", ToastsMode::On),
            ("yes", ToastsMode::On),
            ("force", ToastsMode::On),
            ("true", ToastsMode::On),
            ("1", ToastsMode::On),
            ("off", ToastsMode::Off),
            ("never", ToastsMode::Off),
            ("NEVER", ToastsMode::Off),
            ("no", ToastsMode::Off),
            ("false", ToastsMode::Off),
            ("0", ToastsMode::Off),
        ] {
            let alias_doc =
                VeloDocument::parse(&format!("[Achievements]\nTOASTS = \"{raw_value}\"\n"));
            assert_eq!(
                read_achievements_config(&alias_doc).toasts,
                expected,
                "alias {raw_value}"
            );
        }
    }

    #[test]
    fn async_writer_backs_off_on_persistent_error_and_recovers_on_success() {
        // Production backoff schedule doubles from 2s up to 30s.
        assert_eq!(
            error_backoff_delay(1, ASYNC_ERROR_BACKOFF_INITIAL, ASYNC_ERROR_BACKOFF_MAX),
            Duration::from_secs(2)
        );
        assert_eq!(
            error_backoff_delay(2, ASYNC_ERROR_BACKOFF_INITIAL, ASYNC_ERROR_BACKOFF_MAX),
            Duration::from_secs(4)
        );
        assert_eq!(
            error_backoff_delay(3, ASYNC_ERROR_BACKOFF_INITIAL, ASYNC_ERROR_BACKOFF_MAX),
            Duration::from_secs(8)
        );
        assert_eq!(
            error_backoff_delay(4, ASYNC_ERROR_BACKOFF_INITIAL, ASYNC_ERROR_BACKOFF_MAX),
            Duration::from_secs(16)
        );
        assert_eq!(
            error_backoff_delay(5, ASYNC_ERROR_BACKOFF_INITIAL, ASYNC_ERROR_BACKOFF_MAX),
            Duration::from_secs(30)
        );
        assert_eq!(
            error_backoff_delay(9, ASYNC_ERROR_BACKOFF_INITIAL, ASYNC_ERROR_BACKOFF_MAX),
            Duration::from_secs(30)
        );

        let writer = Arc::new(AsyncWriter {
            state: Mutex::new(HashMap::new()),
            cv: Condvar::new(),
        });
        let file_path = PathBuf::from("mock-readonly-velo.toml");
        {
            let mut lock_guard = writer.state.lock().unwrap();
            let mut document = VeloDocument::new();
            document.set("graphics", "vignette", VeloValue::Bool(false));
            lock_guard.insert(
                file_path.clone(),
                AsyncSlot {
                    base: VeloDocument::new(),
                    doc: document,
                    dirty: true,
                    generation: 1,
                    flushed_generation: 0,
                    flush_count: 0,
                    deadline: Instant::now(),
                    consecutive_errors: 0,
                    backoff_until: None,
                },
            );
        }

        let stop = Arc::new(AtomicBool::new(false));
        let allow_success = Arc::new(AtomicBool::new(false));
        let attempts = Arc::new(AtomicU64::new(0));
        let warns = Arc::new(AtomicU64::new(0));

        let background_writer = Arc::clone(&writer);
        let background_stop = Arc::clone(&stop);
        let background_allow = Arc::clone(&allow_success);
        let background_attempts = Arc::clone(&attempts);
        let background_warns = Arc::clone(&warns);
        let raw_handle = std::thread::spawn(move || {
            async_writer_loop_with(
                &background_writer,
                Some(&background_stop),
                Duration::from_millis(60),
                Duration::from_millis(240),
                move |_p, _bytes| {
                    background_attempts.fetch_add(1, Ordering::Relaxed);
                    if background_allow.load(Ordering::Acquire) {
                        Ok(())
                    } else {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "simulated read-only velo.toml",
                        ))
                    }
                },
                move |_p, _failures, _backoff, _err| {
                    background_warns.fetch_add(1, Ordering::Relaxed);
                },
            );
        });

        // Over ~220ms with 60ms -> 120ms -> 240ms backoff, persistent failure must only
        // attempt ~2-3 times (never hot-spin hundreds/thousands of times).
        std::thread::sleep(Duration::from_millis(220));
        let count_during_failure = attempts.load(Ordering::Relaxed);
        let warns_during_failure = warns.load(Ordering::Relaxed);
        assert!(
            (1..=4).contains(&count_during_failure),
            "expected exponential backoff (1..=4 attempts), got {count_during_failure}"
        );
        assert!(
            (1..=count_during_failure).contains(&warns_during_failure),
            "expected warnings on first failure and post-backoff only, got {warns_during_failure}"
        );
        // Slot stays dirty so a final sync flush on exit can still make one last attempt.
        {
            let lock_guard = writer.state.lock().unwrap();
            let slot = lock_guard.get(&file_path).unwrap();
            assert!(slot.dirty);
            assert!(slot.consecutive_errors >= 1);
            assert!(slot.deadline > Instant::now());
        }

        // Flip to writable and verify explicit sync flush clears dirty & resets error backoff.
        allow_success.store(true, Ordering::Release);
        flush_slot_under_io_lock_with(&writer, &file_path, |_p, _bytes| Ok(())).unwrap();
        {
            let lock_guard = writer.state.lock().unwrap();
            let slot = lock_guard.get(&file_path).unwrap();
            assert!(!slot.dirty);
            assert_eq!(slot.consecutive_errors, 0);
            assert!(slot.backoff_until.is_none());
        }

        stop.store(true, Ordering::Release);
        writer.cv.notify_all();
        raw_handle.join().unwrap();
    }

    fn canonical_test_path(name: &str) -> PathBuf {
        let folder = env::temp_dir().join(format!(
            "velo-lmb-canonical-{name}-{}-{}",
            process::id(),
            TMP_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder.join("velo.toml")
    }

    #[test]
    fn a_canonical_upscaler_and_ray_reconstruction_edit_is_written_as_given() {
        let file_path = canonical_test_path("rr");
        fs::write(
            &file_path,
            "[graphics]\nupscaler = \"fsr\"\nray_reconstruction = false\n",
        )
        .unwrap();
        update_canonical_atomic(&file_path, |document| {
            document.set("graphics", "upscaler", "dlss");
            document.set(
                "graphics",
                "ray_reconstruction",
                velo_settings_core::toml::VeloValue::Bool(true),
            );
        })
        .unwrap();
        let stored =
            velo_settings_core::toml::VeloDoc::parse(&fs::read_to_string(&file_path).unwrap());
        assert_eq!(
            stored
                .get("graphics", "upscaler")
                .and_then(|value| value.as_str()),
            Some("dlss")
        );
        assert_eq!(
            stored
                .get("graphics", "ray_reconstruction")
                .and_then(|value| value.as_bool()),
            Some(true)
        );
        let snapshot = canonical_snapshot(&file_path).unwrap();
        assert_eq!(
            snapshot
                .get("graphics", "ray_reconstruction")
                .and_then(|value| value.as_bool()),
            Some(true)
        );
        let _ = fs::remove_dir_all(file_path.parent().unwrap());
    }

    #[test]
    fn a_canonical_fg_backend_survives_a_later_legacy_frame_generation_edit() {
        let file_path = canonical_test_path("fg");
        fs::write(&file_path, "[graphics]\nfg_backend = \"auto\"\n").unwrap();
        update_canonical_atomic(&file_path, |document| {
            document.set("graphics", "fg_backend", "dlss_ngx")
        })
        .unwrap();
        update_atomic(&file_path, |document| {
            set_game_setting(document, "frame_generation", "3x")
        })
        .unwrap();
        let stored =
            velo_settings_core::toml::VeloDoc::parse(&fs::read_to_string(&file_path).unwrap());
        assert_eq!(
            stored
                .get("graphics", "fg_backend")
                .and_then(|value| value.as_str()),
            Some("dlss_ngx")
        );
        assert_eq!(canonical_snapshot(&file_path).unwrap(), stored);
        assert!(
            canonical_snapshot(&file_path.with_file_name("missing.toml"))
                .unwrap()
                .get("graphics", "fg_backend")
                .is_none()
        );
        let _ = fs::remove_dir_all(file_path.parent().unwrap());
    }

    #[test]
    fn a_canonical_edit_keeps_every_other_key_overrides_and_raw_block_entries() {
        use velo_settings_core::toml::{VeloDoc, VeloValue as Core};
        let random_seed = "[meta]\nprofile = \"custom\"\n\n[display]\nhdr_peak_nits = 1500\n\n[graphics]\nupscaler = \"dlss\"\nray_reconstruction = true\nfg_backend = \"dlss_ngx\"\nfg_multiplier = \"3x\"\nlatency_mode = \"frame_warp\"\nview_distance = 1.25\ntree_tessellation = true\nsharpening = 0.4\n\n[raw_block]\nmirror_quality = \"high\"\n\n[overrides]\nVELO_TEST_OVERRIDE = \"1\"\n";
        let file_path = canonical_test_path("lossless");
        fs::write(&file_path, random_seed).unwrap();
        update_canonical_atomic(&file_path, |document| {
            document.set("graphics", "texture_detail", "1 level down")
        })
        .unwrap();
        let mut expected = VeloDoc::parse(random_seed);
        expected.set(
            "graphics",
            "texture_detail",
            Core::Str("1 level down".to_owned()),
        );
        let stored = VeloDoc::parse(&fs::read_to_string(&file_path).unwrap());
        assert_eq!(stored, expected);
        update_canonical_atomic(&file_path, |document| {
            document.set("raw_block", "particle_quality", "low")
        })
        .unwrap();
        expected.set("raw_block", "particle_quality", Core::Str("low".to_owned()));
        assert_eq!(
            VeloDoc::parse(&fs::read_to_string(&file_path).unwrap()),
            expected
        );
        assert_eq!(canonical_snapshot(&file_path).unwrap(), expected);
        let _ = fs::remove_dir_all(file_path.parent().unwrap());
    }

    #[test]
    fn update_atomic_preserves_concurrent_async_update_during_fsync_window() {
        let folder = env::temp_dir().join(format!(
            "velo-lmb-atomic-race-test-{}",
            TMP_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::create_dir_all(&folder);
        let file_path = folder.join("velo.toml");
        fs::write(&file_path, "[graphics]\nvignette = true\n").unwrap();

        // Prime the async slot for this path and flush it clean first.
        update_async(&file_path, |document| {
            document.set("graphics", "vignette", VeloValue::Bool(true));
        })
        .unwrap();
        flush_velo_writes_sync().unwrap();

        // Run update_atomic_with and inject a concurrent update_async right inside the
        // fsync window (while writer.state is unlocked and generation can advance).
        let path_for_async = file_path.clone();
        update_atomic_with(
            &file_path,
            |document| {
                document.set("controls", "mouse_sens", VeloValue::Int(42));
            },
            |p, raw_bytes| {
                write_atomic_bytes(p, raw_bytes)?;
                update_async(&path_for_async, |document| {
                    document.set("display", "hdr_peak_nits", VeloValue::Int(1400));
                })?;
                Ok(())
            },
        )
        .unwrap();

        // Because slot.generation advanced during fsync, dirty must stay true!
        assert!(
            async_dirty_doc(&file_path).is_some(),
            "dirty flag must stay set when update_async advanced generation during fsync"
        );

        // Flushing now must preserve BOTH the atomic edit and the concurrent async edit.
        flush_velo_writes_sync().unwrap();
        let on_disk = VeloDocument::parse(&fs::read_to_string(&file_path).unwrap());
        assert_eq!(on_disk.get_i64("controls", "mouse_sens"), Some(42));
        assert_eq!(on_disk.get_i64("display", "hdr_peak_nits"), Some(1400));
        assert_eq!(on_disk.get_bool("graphics", "vignette"), Some(true));
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_legacy_blend_is_off_unless_the_file_overrides_it() {
        let input = "[graphics]\nrr_raw = true\nrr_rt_blend = 'on'\n";
        let var = "VELO_RR_RT_BLEND";
        for inherited in [&[][..], &[var][..]] {
            let changes = startup(input, inherited);
            assert_eq!(set_by(&changes, var).as_deref(), Some("off"));
        }

        let pinned = format!("{input}\n[overrides]\nVELO_RR_RT_BLEND = 'on'\n");
        let changes = startup(&pinned, &[]);
        assert!(changes.contains(&StartupEnv::Override(var.to_owned(), "on".to_owned())));
        assert!(
            !changes
                .iter()
                .any(|entry| matches!(entry, StartupEnv::Menu(key, _) if *key == var))
        );
    }

    #[test]
    fn rr_rt_blend_accepts_legacy_values_without_enabling_them() {
        let variable = "VELO_RR_RT_BLEND";
        assert_eq!(set_by(&startup("", &[]), variable).as_deref(), Some("off"));
        for value in ["off", "on", "auto", "1", "true", "0.5", "strip", "raw"] {
            let contents = format!("[graphics]\nrr_rt_blend = \"{value}\"\n");
            assert_eq!(
                set_by(&startup(&contents, &[variable]), variable).as_deref(),
                Some("off"),
                "{value}"
            );
            let document = VeloDocument::from_file_text(&contents);
            assert_eq!(
                document.get_str("graphics", "rr_rt_blend").as_deref(),
                Some("off"),
                "{value}"
            );
        }
    }

    #[test]
    fn aim_vignette_round_trips_and_leaves_var_unset_when_absent_so_vignette_off_disables_it() {
        let mut document = VeloDocument::new();
        set_menu_value(&mut document, "vignette", Some("1"));
        set_menu_value(&mut document, "aim_vignette", Some("0"));
        let reparsed = VeloDocument::parse(&document.serialize());
        assert_eq!(reparsed.get_bool("graphics", "vignette"), Some(true));
        assert_eq!(reparsed.get_bool("graphics", "aim_vignette"), Some(false));
        let menu = read_menu_values(&reparsed);
        assert_eq!(menu.get("vignette").map(String::as_str), Some("1"));
        assert_eq!(menu.get("aim_vignette").map(String::as_str), Some("0"));
        let chosen_plan = build_startup_plan(&reparsed, false);
        assert!(
            chosen_plan
                .menu_vars
                .contains(&("VELO_VIGNETTE", "1".to_owned()))
        );
        assert!(
            chosen_plan
                .menu_vars
                .contains(&("VELO_AIM_VIGNETTE", "0".to_owned()))
        );

        // When only `[graphics] vignette = false` is written (launcher default when turning
        // Dark Edges off), `VELO_AIM_VIGNETTE` is omitted so `VELO_VIGNETTE=0` also disables
        // AimVignette unless the user explicitly overrides `VELO_AIM_VIGNETTE=1`.
        let only_vig_off = VeloDocument::parse("[graphics]\nvignette = false\n");
        let plan_off = build_startup_plan(&only_vig_off, false);
        assert!(
            plan_off
                .menu_vars
                .contains(&("VELO_VIGNETTE", "0".to_owned()))
        );
        assert!(
            !plan_off
                .menu_vars
                .iter()
                .any(|(k, _)| *k == "VELO_AIM_VIGNETTE")
        );

        // Explicit `[graphics] aim_vignette = true` emits `VELO_AIM_VIGNETTE=1`.
        set_menu_value(&mut document, "vignette", Some("0"));
        set_menu_value(&mut document, "aim_vignette", None);
        let toggled = VeloDocument::parse(&document.serialize());
        assert_eq!(toggled.get_bool("graphics", "vignette"), Some(false));
        assert_eq!(toggled.get_bool("graphics", "aim_vignette"), Some(true));
        let plan_explicit = build_startup_plan(&toggled, false);
        assert!(
            plan_explicit
                .menu_vars
                .contains(&("VELO_VIGNETTE", "0".to_owned()))
        );
        assert!(
            plan_explicit
                .menu_vars
                .contains(&("VELO_AIM_VIGNETTE", "1".to_owned()))
        );
    }

    #[test]
    fn perf_overlay_aliases_map_detailed_detail_full_and_compact_consistently() {
        for raw_value in [
            "expanded",
            "medium",
            "detail",
            "detailed",
            "full",
            "1",
            " Detailed ",
        ] {
            assert_eq!(hud_mode(raw_value), Some("expanded"), "{raw_value:?}");
            let document = VeloDocument::parse(&format!("[ui]\nperf_overlay = \"{raw_value}\"\n"));
            let menu = read_menu_values(&document);
            assert_eq!(
                menu.get("overlay_hud").map(String::as_str),
                Some("expanded"),
                "{raw_value:?}"
            );
            assert_eq!(
                menu.get("perf_overlay").map(String::as_str),
                Some("1"),
                "{raw_value:?}"
            );
        }
        for raw_value in ["compact", "mini", "small"] {
            assert_eq!(hud_mode(raw_value), Some("compact"), "{raw_value:?}");
        }
        for raw_value in ["off", "0"] {
            assert_eq!(hud_mode(raw_value), Some("off"), "{raw_value:?}");
        }
    }

    #[test]
    fn xess_fg_emits_multiplier_two_to_four_and_respects_frame_generation_off() {
        let xess_variable = |toml: &str| {
            let document = VeloDocument::parse(toml);
            let chosen_plan = build_startup_plan(&document, false);
            chosen_plan
                .menu_vars
                .iter()
                .rev()
                .find(|(k, _)| *k == "VELO_XESS_FG")
                .map(|(_, v)| v.clone())
        };
        assert_eq!(
            xess_variable("[graphics]\nframe_generator = \"xess\"\nframe_generation = \"2x\"\n"),
            Some("2".to_owned())
        );
        assert_eq!(
            xess_variable("[graphics]\nframe_generator = \"xess\"\nframe_generation = \"3x\"\n"),
            Some("3".to_owned())
        );
        assert_eq!(
            xess_variable("[graphics]\nframe_generator = \"xess\"\nframe_generation = \"4x\"\n"),
            Some("4".to_owned())
        );
        assert_eq!(
            xess_variable("[graphics]\nframe_generator = \"xess\"\nframe_generation = \"off\"\n"),
            Some("0".to_owned())
        );
        assert_eq!(
            xess_variable("[graphics]\nframe_generator = \"xess\"\n"),
            Some("2".to_owned())
        );
        assert_eq!(
            xess_variable("[graphics]\nxess_fg = \"on\"\nframe_generation = \"3x\"\n"),
            Some("3".to_owned())
        );
        assert_eq!(
            xess_variable("[graphics]\nxess_fg = \"on\"\n"),
            Some("2".to_owned())
        );
        assert_eq!(
            xess_variable("[graphics]\nxess_fg = \"on\"\nframe_generation = \"off\"\n"),
            Some("0".to_owned())
        );
        assert_eq!(
            xess_variable("[graphics]\nxess_fg = \"off\"\nframe_generation = \"4x\"\n"),
            Some("0".to_owned())
        );
    }

    #[test]
    fn sync_interval_reads_display_or_game_table_and_clamps_to_dxgi_range() {
        let sync_variable = |toml: &str| {
            let document = VeloDocument::parse(toml);
            let chosen_plan = build_startup_plan(&document, false);
            chosen_plan
                .menu_vars
                .iter()
                .rev()
                .find(|(k, _)| *k == "VELO_SYNC_INTERVAL")
                .map(|(_, v)| v.clone())
        };
        assert_eq!(
            sync_variable("[display]\nsync_interval = 2\n"),
            Some("2".to_owned())
        );
        assert_eq!(
            sync_variable("[display]\nsync_interval = \"2\"\n"),
            Some("2".to_owned())
        );
        assert_eq!(sync_variable("[display]\nsync_interval = 0\n"), None);
        assert_eq!(
            sync_variable("[display]\nsync_interval = 9\n"),
            Some("4".to_owned())
        );
        assert_eq!(sync_variable("[display]\nsync_interval = \"auto\"\n"), None);
        assert_eq!(sync_variable("[display]\nsync_interval = -1\n"), None);
        assert_eq!(
            sync_variable("[graphics.game]\nsync_interval = \"2\"\n"),
            Some("2".to_owned())
        );
        assert_eq!(
            sync_variable("[display]\nsync_interval = 3\n[graphics.game]\nsync_interval = \"2\"\n"),
            Some("3".to_owned())
        );
    }

    fn presented(toml: &str) -> (Option<String>, Option<String>) {
        let changes = build_startup_plan(&VeloDocument::parse(toml), false).resolve(|_| false);
        let variable = |name: &str| {
            changes.iter().find_map(|change| match change {
                StartupEnv::Menu(variable, value) if *variable == name => Some(value.clone()),
                StartupEnv::Override(variable, value) if variable == name => Some(value.clone()),
                _ => None,
            })
        };
        (variable("VELO_VSYNC"), variable("VELO_SYNC_INTERVAL"))
    }

    #[test]
    fn vsync_on_stays_on_when_the_saved_sync_interval_is_unset_zero_or_auto() {
        let contents = |value: &str| Some(value.to_owned());
        for sync in [
            "",
            "sync_interval = 0\n",
            "sync_interval = \"0\"\n",
            "sync_interval = \"auto\"\n",
            "sync_interval = \"\"\n",
        ] {
            assert_eq!(
                presented(&format!("[display]\nvsync = true\n{sync}")),
                (contents("1"), None),
                "{sync:?}"
            );
            assert_eq!(
                presented(&format!("[display]\nvsync = false\n{sync}")),
                (contents("0"), None),
                "{sync:?}"
            );
            assert_eq!(
                presented(&format!("[display]\nvsync = true\n[graphics.game]\n{sync}")),
                (contents("1"), None),
                "{sync:?}"
            );
        }
    }

    #[test]
    fn a_saved_sync_interval_of_one_or_more_and_an_explicit_override_still_reach_the_runtime() {
        let contents = |value: &str| Some(value.to_owned());
        assert_eq!(
            presented("[display]\nvsync = true\nsync_interval = 2\n"),
            (contents("1"), contents("2"))
        );
        assert_eq!(
            presented("[display]\nvsync = false\nsync_interval = 2\n"),
            (contents("0"), contents("2"))
        );
        assert_eq!(
            presented("[display]\nvsync = true\nsync_interval = 1\n"),
            (contents("1"), contents("1"))
        );
        assert_eq!(
            presented(
                "[display]\nvsync = true\nsync_interval = 0\n[overrides]\nVELO_SYNC_INTERVAL = \"0\"\n"
            ),
            (contents("1"), contents("0"))
        );
    }

    #[test]
    fn overrides_reach_the_runtime_verbatim_after_a_canonical_rewrite_and_the_boot_migration() {
        let random_seed = "[graphics]\nvignette = true\n\n[overrides]\nVELO_RR_RAW = 1\nVELO_WEATHER = \"varied\"\nVELO_WEATHER_VARIANCE = 0.5\nVELO_TEXTURE_BIAS = \"nyquist\"\n";
        let file_path = canonical_test_path("overrides-pass");
        fs::write(&file_path, random_seed).unwrap();
        update_canonical_atomic(&file_path, |document| {
            document.set(
                "graphics",
                "vignette",
                velo_settings_core::toml::VeloValue::Bool(false),
            )
        })
        .unwrap();
        super::super::boot::migrate_file(&file_path).unwrap();
        let document = VeloDocument::load_file(&file_path).unwrap();
        let overrides: BTreeMap<String, String> = build_startup_plan(&document, false)
            .resolve(|_| false)
            .into_iter()
            .filter_map(|change| match change {
                StartupEnv::Override(variable, value) => Some((variable, value)),
                _ => None,
            })
            .collect();
        let b_tree_map: BTreeMap<String, String> = [
            ("VELO_RR_RAW", "1"),
            ("VELO_TEXTURE_BIAS", "nyquist"),
            ("VELO_WEATHER", "varied"),
            ("VELO_WEATHER_VARIANCE", "0.50"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
        assert_eq!(overrides, b_tree_map);
        assert_eq!(document.get_bool("graphics", "vignette"), Some(false));
        let _ = fs::remove_dir_all(file_path.parent().unwrap());
    }

    #[test]
    fn an_unlimited_frame_rate_survives_saving_other_f10_rows_and_saves_as_zero() {
        let file_path = canonical_test_path("unlimited-fps");
        fs::write(
            &file_path,
            "[display]\nframe_rate = 0\nvsync = true\n\n[graphics]\nupscaler_mode = \"perf\"\n",
        )
        .unwrap();
        update_atomic(&file_path, |document| {
            set_game_setting(document, "upscaler_mode", "quality");
            set_game_setting(document, "frame_generation", "4x");
            set_menu_value(document, "prompts", Some("steam"));
        })
        .unwrap();
        let stored = VeloDocument::load_file(&file_path).unwrap();
        assert_eq!(stored.get_i64("display", "frame_rate"), Some(0));
        let displayed: BTreeMap<String, String> = read_game_settings(&stored).into_iter().collect();
        assert_eq!(
            displayed.get("frame_rate").map(String::as_str),
            Some("unlimited")
        );
        update_atomic(&file_path, |document| {
            set_game_setting(document, "frame_rate", "60")
        })
        .unwrap();
        update_atomic(&file_path, |document| {
            set_game_setting(document, "frame_rate", "unlimited")
        })
        .unwrap();
        assert_eq!(
            VeloDocument::load_file(&file_path)
                .unwrap()
                .get_i64("display", "frame_rate"),
            Some(0)
        );
        let _ = fs::remove_dir_all(file_path.parent().unwrap());
    }

    #[test]
    fn dlss_nr_accepts_bool_int_and_string_switches() {
        for toml in [
            "[graphics]\ndlss_nr = true\n",
            "[graphics]\ndlss_nr = \"true\"\n",
            "[graphics]\ndlss_nr = \"on\"\n",
            "[graphics]\ndlss_nr = \"1\"\n",
            "[graphics]\ndlss_nr = 1\n",
        ] {
            let document = VeloDocument::parse(toml);
            let chosen_plan = build_startup_plan(&document, false);
            assert!(
                chosen_plan
                    .menu_vars
                    .iter()
                    .any(|(k, v)| *k == "VELO_DLSS_NR" && v == "1"),
                "expected VELO_DLSS_NR=1 for {toml:?}"
            );
        }
    }

    #[test]
    fn perf_overlay_style_corner_and_shader_toast_round_trip() {
        let variable_of = |toml: &str, name: &str| {
            let document = VeloDocument::parse(toml);
            let chosen_plan = build_startup_plan(&document, false);
            chosen_plan
                .menu_vars
                .iter()
                .rev()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(
            variable_of(
                "[ui]\nperf_overlay_style = \"v063\"\n",
                "VELO_PERF_OVERLAY_STYLE"
            ),
            Some("classic".to_owned())
        );
        assert_eq!(
            variable_of(
                "[ui]\nperf_overlay_style = \"legacy\"\n",
                "VELO_PERF_OVERLAY_STYLE"
            ),
            Some("classic".to_owned())
        );
        assert_eq!(
            variable_of(
                "[ui]\nperf_overlay_style = \"modern\"\n",
                "VELO_PERF_OVERLAY_STYLE"
            ),
            Some("modern".to_owned())
        );
        assert_eq!(
            variable_of("[ui]\npanel_corner = \"top_center\"\n", "VELO_PANEL_CORNER"),
            Some("top-center".to_owned())
        );
        assert_eq!(
            variable_of("[ui]\npanel_corner = \"top-left\"\n", "VELO_PANEL_CORNER"),
            Some("top-left".to_owned())
        );
        assert_eq!(
            variable_of("[ui]\nshader_toast = false\n", "VELO_SHADER_TOAST"),
            Some("0".to_owned())
        );
        assert_eq!(
            variable_of("[ui]\nshader_toast = true\n", "VELO_SHADER_TOAST"),
            Some("1".to_owned())
        );
        let mut document = VeloDocument::parse("");
        set_menu_value(&mut document, "perf_overlay_style", Some("classic"));
        set_menu_value(&mut document, "panel_corner", Some("top-center"));
        set_menu_value(&mut document, "shader_toast", Some("0"));
        let values = read_menu_values(&document);
        assert_eq!(
            values.get("perf_overlay_style").map(String::as_str),
            Some("classic")
        );
        assert_eq!(
            values.get("panel_corner").map(String::as_str),
            Some("top-center")
        );
        assert_eq!(values.get("shader_toast").map(String::as_str), Some("0"));
    }

    #[test]
    fn dualsense_speaker_off_and_plus_12db_gain_export_cleanly() {
        let document = VeloDocument::parse(
            "[controls]\nds_speaker = false\nds_speaker_gain = 12\nds_police_radio = false\n",
        );
        let chosen_plan = build_startup_plan(&document, false);
        let find = |contents: &str| {
            chosen_plan
                .menu_vars
                .iter()
                .rev()
                .find(|(n, _)| *n == contents)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(find("VELO_DS_SPEAKER"), Some("0"));
        assert_eq!(find("VELO_DS_SPEAKER_GAIN_DB"), Some("12"));
        assert_eq!(find("VELO_DS_POLICE_RADIO"), Some("0"));

        let float_doc = VeloDocument::parse("[controls]\nds_speaker_gain = 12.0\n");
        let float_plan = build_startup_plan(&float_doc, false);
        let value = float_plan
            .menu_vars
            .iter()
            .rev()
            .find(|(n, _)| *n == "VELO_DS_SPEAKER_GAIN_DB")
            .map(|(_, v)| v.as_str());
        assert_eq!(value, Some("12"));
    }

    #[test]
    fn weather_fix_and_rain_fix_round_trip_and_export_startup_env() {
        let mut document = VeloDocument::new();
        set_menu_value(&mut document, "weather_fix", Some("0"));
        set_menu_value(&mut document, "rain_fix", Some("0"));
        let reparsed = VeloDocument::parse(&document.serialize());
        assert_eq!(reparsed.get_bool("graphics", "weather_fix"), Some(false));
        assert_eq!(reparsed.get_bool("graphics", "rain_fix"), Some(false));
        let menu = read_menu_values(&reparsed);
        assert_eq!(menu.get("weather_fix").map(String::as_str), Some("0"));
        assert_eq!(menu.get("rain_fix").map(String::as_str), Some("0"));
        let chosen_plan = build_startup_plan(&reparsed, false);
        assert!(
            chosen_plan
                .menu_vars
                .contains(&("VELO_WEATHER_FIX", "0".to_owned()))
        );
        assert!(
            chosen_plan
                .menu_vars
                .contains(&("VELO_RAIN_FIX", "0".to_owned()))
        );

        // Resetting to None writes default true for both keys.
        set_menu_value(&mut document, "weather_fix", None);
        set_menu_value(&mut document, "rain_fix", None);
        let enabled = VeloDocument::parse(&document.serialize());
        assert_eq!(enabled.get_bool("graphics", "weather_fix"), Some(true));
        assert_eq!(enabled.get_bool("graphics", "rain_fix"), Some(true));
        let chosen_plan = build_startup_plan(&enabled, false);
        assert!(
            chosen_plan
                .menu_vars
                .contains(&("VELO_WEATHER_FIX", "1".to_owned()))
        );
        assert!(
            chosen_plan
                .menu_vars
                .contains(&("VELO_RAIN_FIX", "1".to_owned()))
        );

        // Built-in core presets own PresetScope::Quality keys including rain_fix & weather_fix.
        let high = velo_settings_core::presets::BUILTIN_PRESETS
            .iter()
            .find(|builtin_preset| builtin_preset.name == "high_end_pc")
            .expect("high_end_pc");
        let mut canon = velo_settings_core::toml::VeloDoc::parse(
            "[graphics]
rain_fix = false
[display]
frame_rate = 90
",
        );
        velo_settings_core::presets::apply_preset(&mut canon, high);
        let custom = VeloDocument::from_file_text(&canon.to_toml());
        assert_eq!(custom.get_bool("graphics", "rain_fix"), Some(true));
        assert_eq!(custom.get_bool("graphics", "weather_fix"), Some(true));
        assert_eq!(custom.get_i64("display", "frame_rate"), Some(90));
    }

    const SPARSE: &str = "[meta]\nlast_version = \"0.8.0\"\n";

    fn every_registry_default() -> String {
        use velo_settings_core::registry::{Kind, REGISTRY};
        let mut sections: BTreeMap<&str, String> = BTreeMap::new();
        for definition in REGISTRY {
            let literal = match definition.kind {
                Kind::Text => continue,
                Kind::Bool => parse_tolerant_bool(definition.default).unwrap().to_string(),
                Kind::IntRange { .. } => definition.default.parse::<i64>().unwrap().to_string(),
                Kind::FloatStep { .. } => {
                    format!("{:?}", definition.default.parse::<f64>().unwrap())
                }
                Kind::Enum(_) => format!("{:?}", definition.default),
            };
            let content = sections.entry(definition.section).or_default();
            content.push_str(&format!("{} = {literal}\n", definition.key));
        }
        sections
            .into_iter()
            .map(|(section, content)| format!("[{section}]\n{content}\n"))
            .collect()
    }

    type Startup = (
        Vec<(&'static str, String)>,
        Vec<(String, Option<String>)>,
        (bool, Option<u64>, Option<u64>, bool),
    );

    fn planned(contents: &str, bench: bool) -> Startup {
        let chosen_plan = build_startup_plan(&VeloDocument::from_file_text(contents), bench);
        let (mut menu, mut overrides) = (chosen_plan.menu_vars, chosen_plan.overrides);
        menu.sort();
        overrides.sort();
        (
            menu,
            overrides,
            (
                chosen_plan.heatwave_off,
                chosen_plan.stream_budget_mb,
                chosen_plan.card_budget_mb,
                chosen_plan.skodar_at_start,
            ),
        )
    }

    fn game(contents: &str) -> BTreeMap<String, String> {
        read_game_settings(&VeloDocument::from_file_text(contents))
            .into_iter()
            .collect()
    }

    fn menu_var(startup: &Startup, variable: &str) -> Option<String> {
        startup
            .0
            .iter()
            .find(|(name, _)| *name == variable)
            .map(|(_, value)| value.clone())
    }

    #[test]
    fn a_sparse_file_starts_exactly_like_one_that_spells_out_every_registry_default() {
        let full = every_registry_default();
        for bench in [false, true] {
            assert_eq!(
                planned(SPARSE, bench),
                planned(&full, bench),
                "bench={bench}"
            );
        }
        assert_eq!(game(SPARSE), game(&full));

        let sparse = planned(SPARSE, false);
        let set = |variable: &str| menu_var(&sparse, variable);
        assert_eq!(set("VELO_SKIP_INTRO").as_deref(), Some("1"));
        assert_eq!(set("VELO_VSYNC").as_deref(), Some("0"));
        assert_eq!(set("VELO_UNFOCUSED_FPS").as_deref(), Some("30"));
        assert_eq!(set("VELO_HDR_PAPER_WHITE").as_deref(), Some("203"));
        assert_eq!(set("VELO_SHARPEN_MODE").as_deref(), Some("cas"));
        assert_eq!(set("VELO_LOD_SCALE_DEFAULT").as_deref(), Some("1.00"));
        assert_eq!(set("VELO_DS_TRIGGER_STRENGTH").as_deref(), Some("100"));
        assert_eq!(set("VELO_PAD_FIRST_PERSON").as_deref(), Some("off"));
        assert_eq!(set("VELO_PREWARM_TIER").as_deref(), Some("full"));
        assert_eq!(set("VELO_SYNC_INTERVAL"), None);
        let settings = game(SPARSE);
        assert_eq!(
            settings.get("frame_rate").map(String::as_str),
            Some("unlimited")
        );
        assert_eq!(
            settings.get("upscaler_mode").map(String::as_str),
            Some("quality")
        );
        assert_eq!(settings.get("motion_blur").map(String::as_str), Some("on"));
        assert_eq!(settings.get("gamma").map(String::as_str), Some("15"));
        assert_eq!(settings.get("sync_interval"), None);
        assert_eq!(
            game("[display]\nsync_interval = 2\n")
                .get("sync_interval")
                .map(String::as_str),
            Some("2")
        );
    }

    #[test]
    fn explicit_values_and_overrides_still_win_over_registry_defaults() {
        let intro = |contents: &str| menu_var(&planned(contents, false), "VELO_SKIP_INTRO");
        assert_eq!(intro("[graphics]\nmovies = \"all\"\n"), None);
        assert_eq!(
            game("[display]\nframe_rate = 60\n")
                .get("frame_rate")
                .map(String::as_str),
            Some("60")
        );
        let vsync = planned(
            "[display]\nvsync = true\n[overrides]\nVELO_UNFOCUSED_FPS = \"0\"\n",
            false,
        );
        assert_eq!(menu_var(&vsync, "VELO_VSYNC").as_deref(), Some("1"));
        let resolved = build_startup_plan(
            &VeloDocument::from_file_text("[overrides]\nVELO_UNFOCUSED_FPS = \"0\"\n"),
            false,
        )
        .resolve(|variable| variable == "VELO_SKIP_INTRO");
        assert!(resolved.contains(&StartupEnv::Override(
            "VELO_UNFOCUSED_FPS".to_owned(),
            "0".to_owned()
        )));
        assert!(!resolved.iter().any(|change| matches!(change, StartupEnv::Menu(var, _) if *var == "VELO_UNFOCUSED_FPS" || *var == "VELO_SKIP_INTRO")));
    }

    #[test]
    fn registry_defaults_stay_out_of_the_saved_file() {
        let loaded = VeloDocument::from_file_text(SPARSE);
        assert_eq!(
            loaded.to_file_text(),
            velo_settings_core::toml::VeloDoc::parse(SPARSE).to_toml()
        );
        let mut edited = loaded.clone();
        edited.set("display", "vsync", VeloValue::Bool(true));
        let stored = velo_settings_core::toml::VeloDoc::parse(&edited.to_file_text());
        let mut expected = velo_settings_core::toml::VeloDoc::parse(SPARSE);
        expected.set(
            "display",
            "vsync",
            velo_settings_core::toml::VeloValue::Bool(true),
        );
        assert_eq!(stored.to_toml(), expected.to_toml());
    }
}
