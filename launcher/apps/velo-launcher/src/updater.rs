//! Background release update checker (dynamic `winhttp.dll` FFI, zero new crates)
//! and atomic staged zip updater with mandatory `SHA256SUMS.txt` verification,
//! GTA HUB split-part reassembly, Windows `.old` self-replace + rollback, and
//! strict preservation of user files (`velo.toml`, `saves/`, `data/`, `mods/`,
//! `mfg/`, `bin/mfg/`, `bin/dlssnr/`, `logs/`, and shader caches), pre-update
//! `velo.toml` backup snapshots, and user-initiated rollback to the previous version.

use super::*;
use crate::discover;
use crate::launch;
use crate::store;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::io;
use std::io::Cursor;
use std::io::ErrorKind;
use std::io::{Seek, SeekFrom};
use std::path::Component;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
use velo_settings::{legacy::parse_engine_version, semver::Version};

/// Primary GitHub Releases API endpoint (all releases; drafts ignored).
pub const DEFAULT_RELEASE_API: &str = "https://updates.velo.invalid/api/releases";
/// Automatic fallback GTA HUB Gitea Releases API endpoint.
pub const DEFAULT_FALLBACK_RELEASE_API: &str = "https://mirror.velo.invalid/api/releases";
/// Default web releases page used for Release Notes fallback.
pub const DEFAULT_RELEASES_PAGE: &str = "https://updates.velo.invalid/releases";

pub const EXTERNAL_UPDATER_VAR: &str = "RECOMPLAUNCHER";
const MAX_API_BYTES: usize = 4 << 20;
const MAX_SUMS_BYTES: usize = 2 << 20;
const MAX_DOWNLOAD_BYTES: usize = 2 << 30;
const MAX_ENTRY_BYTES: u64 = 512 << 20;
const MAX_TOTAL_EXTRACTED_BYTES: u64 = 3 << 30;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Auto,
    Stable,
    Experimental,
}

impl UpdateChannel {
    pub fn parse(contents: &str) -> Self {
        match contents.trim().to_ascii_lowercase().as_str() {
            "stable" => Self::Stable,
            "experimental" | "preview" | "beta" | "prerelease" | "pre" => Self::Experimental,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Stable => "stable",
            Self::Experimental => "experimental",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Stable => "Stable",
            Self::Experimental => "Experimental",
        }
    }

    /// `"auto"` tracks prereleases when currently running a prerelease (e.g.
    /// `v0.7.0-experimental`) and tracks stable when running a stable release.
    pub fn includes_prereleases(self, current: &Version) -> bool {
        match self {
            Self::Stable => false,
            Self::Experimental => true,
            Self::Auto => !current.pre.is_empty(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAssetPart {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: String,
    pub notes: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub html_url: Option<String>,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_sha256: Option<String>,
    #[serde(default)]
    pub asset_parts: Vec<ReleaseAssetPart>,
    #[serde(default)]
    pub checksums_url: Option<String>,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub source: Option<String>,
}

impl ReleaseInfo {
    pub fn has_download(&self) -> bool {
        self.asset_url.is_some() || !self.asset_parts.is_empty()
    }

    pub fn release_page_url(&self) -> String {
        if let Some(url) = self
            .html_url
            .as_deref()
            .map(str::trim)
            .filter(|item| item.starts_with("https://"))
        {
            return url.to_string();
        }
        if self.tag.trim().is_empty() {
            DEFAULT_RELEASES_PAGE.into()
        } else {
            format!("{DEFAULT_RELEASES_PAGE}/tag/{}", self.tag.trim())
        }
    }

    /// Compact single-line changelog preview suitable for the Home banner.
    pub fn notes_preview(&self, maximum_chars: usize) -> String {
        let mut pieces = Vec::new();
        for text_line in self.notes.lines() {
            let trimmed = text_line
                .trim()
                .trim_start_matches('#')
                .trim()
                .trim_start_matches(['-', '*', '•'])
                .trim();
            if trimmed.is_empty() || trimmed.starts_with("```") {
                continue;
            }
            let cleaned = trimmed.replace(['`', '*'], "");
            let cleaned = cleaned.trim();
            if !cleaned.is_empty() {
                pieces.push(cleaned.to_string());
                if pieces.len() >= 2 {
                    break;
                }
            }
        }
        let joined = pieces.join(" · ");
        if joined.chars().count() <= maximum_chars {
            joined
        } else {
            let mut contents: String = joined
                .chars()
                .take(maximum_chars.saturating_sub(1))
                .collect();
            contents.push('…');
            contents
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdateStatus {
    UpToDate(String),
    UpdateAvailable(ReleaseInfo),
    Skipped(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateApplyReport {
    pub files_updated: usize,
    pub awaiting_exit: bool,
    #[serde(default)]
    pub relaunch_exe: Option<PathBuf>,
    pub preserved_paths: Vec<String>,
    #[serde(default)]
    pub velo_backup_path: Option<PathBuf>,
    #[serde(default)]
    pub rolled_back: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackInfo {
    pub from_version: String,
    pub to_version: String,
    pub created_at: i64,
    pub paths: Vec<PathBuf>,
    pub has_velo_backup: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpdateStage {
    #[default]
    Idle,
    Checking,
    Downloading,
    Verifying,
    Extracting,
    Applying,
    Restarting,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateProgress {
    pub stage: UpdateStage,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
    pub detail: String,
}

impl UpdateProgress {
    pub fn fraction(&self) -> Option<f32> {
        match self.stage {
            UpdateStage::Downloading => self
                .bytes_total
                .filter(|&this_bytes_total| this_bytes_total > 0)
                .map(|this_bytes_total| {
                    (self.bytes_done as f32 / this_bytes_total as f32).clamp(0.0, 1.0)
                }),
            UpdateStage::Verifying => Some(0.92),
            UpdateStage::Extracting => Some(0.95),
            UpdateStage::Applying => Some(0.98),
            UpdateStage::Restarting => Some(1.0),
            UpdateStage::Idle | UpdateStage::Checking => None,
        }
    }

    pub fn summary(&self) -> String {
        match self.stage {
            UpdateStage::Idle => String::new(),
            UpdateStage::Checking => {
                if self.detail.is_empty() {
                    "Checking for updates…".into()
                } else {
                    self.detail.clone()
                }
            }
            UpdateStage::Downloading => match self
                .bytes_total
                .filter(|&this_bytes_total| this_bytes_total > 0)
            {
                Some(total) => {
                    let pct = ((self.bytes_done as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
                    format!(
                        "Downloading update · {} / {} ({:.0}%)",
                        format_bytes(self.bytes_done),
                        format_bytes(total),
                        pct
                    )
                }
                None if self.bytes_done > 0 => {
                    format!("Downloading update · {}", format_bytes(self.bytes_done))
                }
                None => "Downloading update…".into(),
            },
            UpdateStage::Verifying => "Verifying SHA-256 checksum…".into(),
            UpdateStage::Extracting => "Extracting update safely…".into(),
            UpdateStage::Applying => "Applying update & preserving user files…".into(),
            UpdateStage::Restarting => "Restarting updated launcher…".into(),
        }
    }
}

pub fn format_bytes(raw_bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = raw_bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KB", b / KIB)
    } else {
        format!("{raw_bytes} B")
    }
}

fn set_progress(
    progress: Option<&Arc<Mutex<UpdateProgress>>>,
    stage: UpdateStage,
    bytes_done: u64,
    bytes_total: Option<u64>,
    detail: impl Into<String>,
) {
    if let Some(this_progress) = progress
        && let Ok(mut lock_guard) = this_progress.lock()
    {
        lock_guard.stage = stage;
        lock_guard.bytes_done = bytes_done;
        lock_guard.bytes_total = bytes_total;
        lock_guard.detail = detail.into();
    }
}

#[derive(Clone, Debug, Default)]
pub struct UpdateCheckOptions<'a> {
    pub channel: UpdateChannel,
    pub skipped_version: Option<&'a str>,
    pub ignore_skipped: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CliUpdateCheckOutput {
    pub status: String,
    pub installed_version: String,
    pub channel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_name: Option<String>,
    pub split_parts: usize,
    pub has_checksums: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Resolve the currently installed version from `bin/version.json`, falling back
/// to the compiled launcher crate version (`env!("CARGO_PKG_VERSION")`).
pub fn installed_version(root: &Path) -> String {
    if let Ok(manifest) = discover::read_version_manifest(root) {
        let trim_result = manifest.version.trim();
        if !trim_result.is_empty() {
            return trim_result.to_string();
        }
    }
    format!("v{}", env!("CARGO_PKG_VERSION"))
}

pub fn format_display_version(contents: &str) -> String {
    let trimmed = contents.trim();
    if trimmed.is_empty() {
        return format!("v{}", env!("CARGO_PKG_VERSION"));
    }
    if trimmed.starts_with('v') || trimmed.starts_with('V') {
        trimmed.to_string()
    } else {
        format!("v{trimmed}")
    }
}

pub fn compare_versions(contents: &str, this_text: &str) -> Option<Ordering> {
    let engine_version = parse_engine_version(contents)?;
    let vb = parse_engine_version(this_text)?;
    Some(engine_version.cmp(&vb))
}

pub trait HttpClient {
    fn get_bytes(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>>;

    fn get_bytes_with_headers(
        &self,
        url: &str,
        max_bytes: usize,
        _headers: &[(&str, &str)],
    ) -> Result<Vec<u8>> {
        self.get_bytes(url, max_bytes)
    }

    fn get_bytes_with_progress(
        &self,
        url: &str,
        max_bytes: usize,
        headers: &[(&str, &str)],
        on_progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<Vec<u8>> {
        let bytes = self.get_bytes_with_headers(url, max_bytes, headers)?;
        let len = bytes.len() as u64;
        on_progress(len, Some(len));
        Ok(bytes)
    }
}

/// Zero-dependency HTTP client backed by dynamic `winhttp.dll` FFI on Windows.
pub struct WinHttpClient;

impl HttpClient for WinHttpClient {
    fn get_bytes(&self, url: &str, maximum_bytes: usize) -> Result<Vec<u8>> {
        self.get_bytes_with_headers(url, maximum_bytes, &[])
    }

    fn get_bytes_with_headers(
        &self,
        url: &str,
        maximum_bytes: usize,
        headers: &[(&str, &str)],
    ) -> Result<Vec<u8>> {
        self.get_bytes_with_progress(url, maximum_bytes, headers, &mut |_, _| {})
    }

    fn get_bytes_with_progress(
        &self,
        url: &str,
        maximum_bytes: usize,
        headers: &[(&str, &str)],
        on_progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<Vec<u8>> {
        #[cfg(windows)]
        {
            winhttp_get(url, maximum_bytes, headers, on_progress)
        }
        #[cfg(not(windows))]
        {
            let _ = (url, maximum_bytes, headers, on_progress);
            bail!("WinHTTP transport is only available on Windows")
        }
    }
}

#[cfg(windows)]
fn winhttp_get(
    url: &str,
    maximum_bytes: usize,
    headers: &[(&str, &str)],
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Vec<u8>> {
    use std::ffi::c_void;
    use windows::{
        Win32::{
            Foundation::FreeLibrary,
            System::LibraryLoader::{GetProcAddress, LoadLibraryW},
        },
        core::{PCSTR, w},
    };

    type HInternet = *mut c_void;
    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    #[repr(C)]
    struct UrlComponents {
        dw_struct_size: u32,
        lpsz_scheme: *mut u16,
        dw_scheme_length: u32,
        n_scheme: i32,
        lpsz_host_name: *mut u16,
        dw_host_name_length: u32,
        n_port: u16,
        lpsz_user_name: *mut u16,
        dw_user_name_length: u32,
        lpsz_password: *mut u16,
        dw_password_length: u32,
        lpsz_url_path: *mut u16,
        dw_url_path_length: u32,
        lpsz_extra_info: *mut u16,
        dw_extra_info_length: u32,
    }

    type FnOpen =
        unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> HInternet;
    type FnSetTimeouts = unsafe extern "system" fn(HInternet, i32, i32, i32, i32) -> i32;
    type FnConnect = unsafe extern "system" fn(HInternet, *const u16, u16, u32) -> HInternet;
    type FnOpenRequest = unsafe extern "system" fn(
        HInternet,
        *const u16,
        *const u16,
        *const u16,
        *const u16,
        *const *const u16,
        u32,
    ) -> HInternet;
    type FnSendRequest = unsafe extern "system" fn(
        HInternet,
        *const u16,
        u32,
        *const c_void,
        u32,
        u32,
        usize,
    ) -> i32;
    type FnReceiveResponse = unsafe extern "system" fn(HInternet, *mut c_void) -> i32;
    type FnQueryHeaders = unsafe extern "system" fn(
        HInternet,
        u32,
        *const u16,
        *mut c_void,
        *mut u32,
        *mut u32,
    ) -> i32;
    type FnQueryDataAvailable = unsafe extern "system" fn(HInternet, *mut u32) -> i32;
    type FnReadData = unsafe extern "system" fn(HInternet, *mut c_void, u32, *mut u32) -> i32;
    type FnCloseHandle = unsafe extern "system" fn(HInternet) -> i32;
    type FnCrackUrl = unsafe extern "system" fn(*const u16, u32, u32, *mut UrlComponents) -> i32;

    ensure!(
        url.starts_with("https://"),
        "Updater only permits HTTPS URLs"
    );

    unsafe {
        let hmod = LoadLibraryW(w!("winhttp.dll")).context("Failed to load winhttp.dll")?;
        struct LibGuard(windows::Win32::Foundation::HMODULE);
        impl Drop for LibGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = FreeLibrary(self.0);
                }
            }
        }
        let _lib = LibGuard(hmod);

        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let f = GetProcAddress(hmod, PCSTR(concat!($name, "\0").as_ptr()))
                    .with_context(|| format!("Missing WinHTTP symbol {}", $name))?;
                std::mem::transmute::<_, $ty>(f)
            }};
        }

        let p_open: FnOpen = sym!("WinHttpOpen", FnOpen);
        let p_timeouts: FnSetTimeouts = sym!("WinHttpSetTimeouts", FnSetTimeouts);
        let p_connect: FnConnect = sym!("WinHttpConnect", FnConnect);
        let p_open_request: FnOpenRequest = sym!("WinHttpOpenRequest", FnOpenRequest);
        let p_send: FnSendRequest = sym!("WinHttpSendRequest", FnSendRequest);
        let p_recv: FnReceiveResponse = sym!("WinHttpReceiveResponse", FnReceiveResponse);
        let p_headers: FnQueryHeaders = sym!("WinHttpQueryHeaders", FnQueryHeaders);
        let p_avail: FnQueryDataAvailable = sym!("WinHttpQueryDataAvailable", FnQueryDataAvailable);
        let p_read: FnReadData = sym!("WinHttpReadData", FnReadData);
        let p_close: FnCloseHandle = sym!("WinHttpCloseHandle", FnCloseHandle);
        let p_crack: FnCrackUrl = sym!("WinHttpCrackUrl", FnCrackUrl);

        struct HandleGuard(HInternet, FnCloseHandle);
        impl Drop for HandleGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        (self.1)(self.0);
                    }
                }
            }
        }

        let url_w: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
        let mut host_buffer = vec![0u16; 512];
        let mut path_buffer = vec![0u16; 4096];
        let mut extra_buffer = vec![0u16; 4096];
        let mut comp = UrlComponents {
            dw_struct_size: std::mem::size_of::<UrlComponents>() as u32,
            lpsz_scheme: std::ptr::null_mut(),
            dw_scheme_length: 0,
            n_scheme: 0,
            lpsz_host_name: host_buffer.as_mut_ptr(),
            dw_host_name_length: host_buffer.len() as u32,
            n_port: 0,
            lpsz_user_name: std::ptr::null_mut(),
            dw_user_name_length: 0,
            lpsz_password: std::ptr::null_mut(),
            dw_password_length: 0,
            lpsz_url_path: path_buffer.as_mut_ptr(),
            dw_url_path_length: path_buffer.len() as u32,
            lpsz_extra_info: extra_buffer.as_mut_ptr(),
            dw_extra_info_length: extra_buffer.len() as u32,
        };
        ensure!(
            p_crack(url_w.as_ptr(), 0, 0, &mut comp) != 0,
            "WinHttpCrackUrl failed"
        );
        host_buffer.truncate(comp.dw_host_name_length as usize);
        let host_display = String::from_utf16_lossy(&host_buffer);
        host_buffer.push(0);
        let mut full_path = path_buffer[..comp.dw_url_path_length as usize].to_vec();
        full_path.extend_from_slice(&extra_buffer[..comp.dw_extra_info_length as usize]);
        if full_path.is_empty() {
            full_path.push(b'/' as u16);
        }
        full_path.push(0);

        let ua_text = format!("Velo-Launcher/{}\0", env!("CARGO_PKG_VERSION"));
        let ua: Vec<u16> = ua_text.encode_utf16().collect();
        let h_session = p_open(
            ua.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        );
        ensure!(!h_session.is_null(), "WinHttpOpen failed");
        let _g_session = HandleGuard(h_session, p_close);
        // Short timeouts (5s connect / 10s read) for metadata checks so startup never hangs;
        // longer read timeout for large binary downloads.
        let (resolve_millis, connect_millis, send_millis, recv_millis) =
            if maximum_bytes <= MAX_API_BYTES {
                (5_000, 5_000, 8_000, 10_000)
            } else {
                (5_000, 10_000, 15_000, 60_000)
            };
        let _ = p_timeouts(
            h_session,
            resolve_millis,
            connect_millis,
            send_millis,
            recv_millis,
        );

        let port = if comp.n_port == 0 { 443 } else { comp.n_port };
        let h_conn = p_connect(h_session, host_buffer.as_ptr(), port, 0);
        ensure!(
            !h_conn.is_null(),
            "WinHttpConnect failed for {host_display}"
        );
        let _g_conn = HandleGuard(h_conn, p_close);

        let verb: Vec<u16> = "GET\0".encode_utf16().collect();
        let h_request = p_open_request(
            h_conn,
            verb.as_ptr(),
            full_path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        ensure!(!h_request.is_null(), "WinHttpOpenRequest failed");
        let _g_req = HandleGuard(h_request, p_close);

        let header_block: Vec<u16> = if headers.is_empty() {
            Vec::new()
        } else {
            let mut joined = String::new();
            for (k, v) in headers {
                joined.push_str(k);
                joined.push_str(": ");
                joined.push_str(v);
                joined.push_str("\r\n");
            }
            joined.encode_utf16().chain(Some(0)).collect()
        };
        let (header_pointer, header_length) = if header_block.is_empty() {
            (std::ptr::null(), 0u32)
        } else {
            (header_block.as_ptr(), (header_block.len() - 1) as u32)
        };
        ensure!(
            p_send(
                h_request,
                header_pointer,
                header_length,
                std::ptr::null(),
                0,
                0,
                0
            ) != 0,
            "WinHttpSendRequest failed for {host_display}"
        );
        ensure!(
            p_recv(h_request, std::ptr::null_mut()) != 0,
            "WinHttpReceiveResponse failed for {host_display}"
        );

        let mut status: u32 = 0;
        let mut status_length = std::mem::size_of::<u32>() as u32;
        ensure!(
            p_headers(
                h_request,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&mut status as *mut u32).cast(),
                &mut status_length,
                std::ptr::null_mut(),
            ) != 0,
            "WinHttpQueryHeaders failed"
        );
        ensure!(status == 200, "HTTP {status} from {host_display}");

        let mut content_length: Option<u64> = None;
        let mut cl_buffer = [0u16; 32];
        let mut cl_bytes = (cl_buffer.len() * std::mem::size_of::<u16>()) as u32;
        if p_headers(
            h_request,
            WINHTTP_QUERY_CONTENT_LENGTH,
            std::ptr::null(),
            cl_buffer.as_mut_ptr().cast(),
            &mut cl_bytes,
            std::ptr::null_mut(),
        ) != 0
        {
            let units = (cl_bytes as usize) / std::mem::size_of::<u16>();
            if let Ok(parsed) = String::from_utf16_lossy(&cl_buffer[..units])
                .trim()
                .parse::<u64>()
            {
                ensure!(
                    parsed as usize <= maximum_bytes,
                    "Download exceeded limit ({maximum_bytes} bytes)"
                );
                content_length = Some(parsed);
            }
        }

        let mut output = match content_length {
            Some(cl) if (cl as usize) <= (64 << 20) => Vec::with_capacity(cl as usize),
            _ => Vec::new(),
        };
        on_progress(0, content_length);
        loop {
            let mut avail: u32 = 0;
            ensure!(
                p_avail(h_request, &mut avail) != 0,
                "WinHttpQueryDataAvailable failed"
            );
            if avail == 0 {
                break;
            }
            let to_read = (avail as usize).min(65536);
            ensure!(
                output.len().saturating_add(to_read) <= maximum_bytes,
                "Download exceeded limit ({maximum_bytes} bytes)"
            );
            let mut chunk = vec![0u8; to_read];
            let mut actual: u32 = 0;
            ensure!(
                p_read(
                    h_request,
                    chunk.as_mut_ptr().cast(),
                    to_read as u32,
                    &mut actual
                ) != 0,
                "WinHttpReadData failed"
            );
            if actual == 0 {
                break;
            }
            output.extend_from_slice(&chunk[..actual as usize]);
            on_progress(output.len() as u64, content_length);
        }
        Ok(output)
    }
}

fn source_label(url: &str) -> String {
    let lower = url.to_ascii_lowercase();
    if lower.contains("api.github.com") || lower.contains("github.com") {
        "github".into()
    } else if lower.contains("git.gtahub.st") || lower.contains("gtahub.st") {
        "gtahub".into()
    } else {
        url.strip_prefix("https://")
            .unwrap_or(url)
            .split('/')
            .next()
            .unwrap_or("custom")
            .to_string()
    }
}

fn api_headers_for(url: &str) -> &'static [(&'static str, &'static str)] {
    if url.to_ascii_lowercase().contains("api.github.com") {
        &[
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
        ]
    } else {
        &[("Accept", "application/json")]
    }
}

fn zip_asset_priority(lower_name: &str) -> u8 {
    if lower_name.contains("pdb") || lower_name.contains("symbols") {
        return 0;
    }
    if lower_name.starts_with("velo") || lower_name.starts_with("velo") {
        3
    } else if lower_name.starts_with("velo") {
        2
    } else {
        1
    }
}

/// Split `<base>.zip.<digits>` (e.g. `Velo-v0.7.1.zip.001`) into `(base_zip_name, part_num)`.
fn parse_split_zip_part(name: &str) -> Option<(String, u32)> {
    let (prefix, ext) = name.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 4 || !ext.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if !prefix.to_ascii_lowercase().ends_with(".zip") {
        return None;
    }
    let part_number = ext.parse::<u32>().ok()?;
    if part_number == 0 {
        return None;
    }
    Some((prefix.to_string(), part_number))
}

fn is_checksums_asset(lower_name: &str) -> u8 {
    if lower_name == "sha256sums.txt" {
        3
    } else if lower_name.ends_with(".sha256sums.txt") || lower_name.ends_with("-sha256sums.txt") {
        2
    } else if lower_name.contains("sha256") && lower_name.ends_with(".txt") {
        1
    } else {
        0
    }
}

fn extract_inline_sha256(asset: &serde_json::Value) -> Option<String> {
    asset
        .get("digest")
        .or_else(|| asset.get("sha256"))
        .and_then(|value| value.as_str())
        .map(|item| {
            item.strip_prefix("sha256:")
                .unwrap_or(item)
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|item| velo_settings::hash(item))
}

fn parse_release_value(value: &serde_json::Value) -> Result<Option<ReleaseInfo>> {
    if value
        .get("draft")
        .and_then(|this_value| this_value.as_bool())
        .unwrap_or(false)
    {
        return Ok(None);
    }
    let marker = value
        .get("tag_name")
        .and_then(|this_value| this_value.as_str())
        .context("Missing tag_name in release JSON")?
        .trim()
        .to_string();
    let ver =
        parse_engine_version(&marker).with_context(|| format!("Invalid semver tag '{marker}'"))?;
    let prerelease = value
        .get("prerelease")
        .and_then(|this_value| this_value.as_bool())
        .unwrap_or(false)
        || !ver.pre.is_empty();
    let notes = value
        .get("body")
        .and_then(|this_value| this_value.as_str())
        .unwrap_or("")
        .to_string();
    let html_url = value
        .get("html_url")
        .and_then(|this_value| this_value.as_str())
        .map(str::trim)
        .filter(|item| item.starts_with("https://"))
        .map(str::to_string);

    let mut best_zip: Option<(u8, String, String, Option<String>, Option<u64>)> = None;
    let mut split_groups: BTreeMap<String, (String, Vec<(u32, ReleaseAssetPart)>)> =
        BTreeMap::new();
    let mut best_sums: Option<(u8, String)> = None;

    if let Some(assets) = value
        .get("assets")
        .and_then(|this_value| this_value.as_array())
    {
        for asset in assets {
            let name = asset
                .get("name")
                .and_then(|this_value| this_value.as_str())
                .unwrap_or("")
                .trim();
            let url = asset
                .get("browser_download_url")
                .and_then(|this_value| this_value.as_str())
                .unwrap_or("")
                .trim();
            if name.is_empty() || url.is_empty() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            let size = asset.get("size").and_then(|this_value| this_value.as_u64());
            let inline_sha = extract_inline_sha256(asset);

            let sums_priority = is_checksums_asset(&lower);
            if sums_priority > 0 {
                if best_sums.as_ref().is_none_or(|(p, _)| sums_priority > *p) {
                    best_sums = Some((sums_priority, url.to_string()));
                }
                continue;
            }

            if lower.ends_with(".zip") {
                let priority = zip_asset_priority(&lower);
                if priority > 0 && best_zip.as_ref().is_none_or(|(p, ..)| priority > *p) {
                    best_zip = Some((
                        priority,
                        name.to_string(),
                        url.to_string(),
                        inline_sha,
                        size,
                    ));
                }
                continue;
            }

            if let Some((base_name, part_number)) = parse_split_zip_part(name) {
                let lookup_key = base_name.to_ascii_lowercase();
                let record = split_groups
                    .entry(lookup_key)
                    .or_insert_with(|| (base_name, Vec::new()));
                record.1.push((
                    part_number,
                    ReleaseAssetPart {
                        name: name.to_string(),
                        url: url.to_string(),
                        size,
                        sha256: inline_sha,
                    },
                ));
            }
        }
    }

    let checksums_url = best_sums.map(|(_, u)| u);
    let mut asset_name = None;
    let mut asset_url = None;
    let mut asset_sha256 = None;
    let mut asset_parts = Vec::new();
    let mut total_bytes = None;

    // Pick the highest-priority valid contiguous split-part group (`.zip.001`, `.zip.002`, ...).
    let mut best_split: Option<(u8, String, Vec<ReleaseAssetPart>)> = None;
    for (lower_base, (base_name, mut pieces)) in split_groups {
        let priority = zip_asset_priority(&lower_base);
        if priority == 0 || pieces.is_empty() {
            continue;
        }
        pieces.sort_by_key(|(number, _)| *number);
        // Enforce contiguous 1..=N without duplicates or gaps.
        let contiguous = pieces
            .iter()
            .enumerate()
            .all(|(index, (number, _))| *number == (index as u32) + 1);
        if !contiguous {
            continue;
        }
        let ordered: Vec<ReleaseAssetPart> = pieces.into_iter().map(|(_, p)| p).collect();
        if best_split.as_ref().is_none_or(|(p, ..)| priority > *p) {
            best_split = Some((priority, base_name, ordered));
        }
    }

    let prefer_split = match (&best_zip, &best_split) {
        (None, Some(_)) => true,
        (Some((zip_priority, ..)), Some((split_priority, ..))) => *split_priority > *zip_priority,
        _ => false,
    };

    if prefer_split {
        if let Some((_, base_name, ordered)) = best_split {
            total_bytes = ordered.iter().try_fold(0u64, |accumulated, p| {
                p.size
                    .map(|this_size| accumulated.saturating_add(this_size))
            });
            asset_url = ordered.first().map(|item| item.url.clone());
            asset_name = Some(base_name);
            asset_parts = ordered;
        }
    } else if let Some((_, name, url, sha, size)) = best_zip {
        asset_name = Some(name);
        asset_url = Some(url);
        asset_sha256 = sha;
        total_bytes = size;
    }

    Ok(Some(ReleaseInfo {
        tag: marker,
        version: ver.to_string(),
        notes,
        prerelease,
        html_url,
        asset_name,
        asset_url,
        asset_sha256,
        asset_parts,
        checksums_url,
        total_bytes,
        source: None,
    }))
}

/// Parse a single GitHub / Gitea release JSON object into `ReleaseInfo` (rejects drafts).
pub fn parse_release_json(raw_bytes: &[u8]) -> Result<ReleaseInfo> {
    let value: serde_json::Value =
        serde_json::from_slice(raw_bytes).context("Invalid release JSON")?;
    parse_release_value(&value)?.context("Release is a draft")
}

/// Parse a GitHub / Gitea `/releases` JSON array (or single `/releases/latest` object),
/// ignoring drafts and entries with non-semver tags.
pub fn parse_releases_json(raw_bytes: &[u8]) -> Result<Vec<ReleaseInfo>> {
    let value: serde_json::Value =
        serde_json::from_slice(raw_bytes).context("Invalid releases JSON")?;
    match value {
        serde_json::Value::Array(items) => {
            let mut output = Vec::new();
            for item in &items {
                if let Ok(Some(release_value)) = parse_release_value(item) {
                    output.push(release_value);
                }
            }
            Ok(output)
        }
        serde_json::Value::Object(_) => Ok(parse_release_value(&value)?.into_iter().collect()),
        _ => bail!("Expected JSON array or object from releases API"),
    }
}

/// Choose the highest-SemVer release eligible for `channel` given `current_ver`.
pub fn select_best_release(
    releases: &[ReleaseInfo],
    current_version: &Version,
    channel: UpdateChannel,
) -> Option<ReleaseInfo> {
    let allow_pre = channel.includes_prereleases(current_version);
    let mut best: Option<(Version, ReleaseInfo)> = None;
    for release in releases {
        if release.prerelease && !allow_pre {
            continue;
        }
        let Ok(ver) = Version::parse(&release.version) else {
            continue;
        };
        let replace = match &best {
            None => true,
            Some((best_version, best_details)) => {
                ver > *best_version
                    || (ver == *best_version
                        && release.has_download()
                        && !best_details.has_download())
            }
        };
        if replace {
            best = Some((ver, release.clone()));
        }
    }
    best.map(|(_, details)| details)
}

/// Parse GNU `sha256sum` format (`<64-hex>  <filename>` or `<64-hex> *<filename>`).
/// Rejects malformed lines so corrupt `SHA256SUMS.txt` files abort verification cleanly.
pub fn parse_sha256sums(contents: &str) -> Result<BTreeMap<String, String>> {
    let stripped = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut output = BTreeMap::new();
    for (index, raw_value) in stripped.lines().enumerate() {
        let text_line = raw_value.trim();
        if text_line.is_empty() || text_line.starts_with('#') {
            continue;
        }
        let mut pieces = text_line.splitn(2, |c: char| c.is_ascii_whitespace());
        let hash = pieces.next().unwrap_or("").trim().to_ascii_lowercase();
        let remainder = pieces.next().unwrap_or("").trim();
        let file = remainder
            .trim_start_matches('*')
            .trim_start_matches("./")
            .replace('\\', "/");
        ensure!(
            velo_settings::hash(&hash),
            "SHA256SUMS.txt line {} has invalid SHA-256 digest",
            index + 1
        );
        ensure!(
            !file.is_empty(),
            "SHA256SUMS.txt line {} is missing a filename",
            index + 1
        );
        output.insert(file, hash);
    }
    ensure!(
        !output.is_empty(),
        "SHA256SUMS.txt contains no checksum entries"
    );
    Ok(output)
}

pub fn lookup_sha256(sums: &BTreeMap<String, String>, filename: &str) -> Option<String> {
    let norm = filename.trim().trim_start_matches("./").replace('\\', "/");
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    // Prefer exact case-insensitive path match, then basename match.
    sums.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(&norm))
        .or_else(|| {
            sums.iter()
                .find(|(k, _)| k.rsplit('/').next().unwrap_or(k).eq_ignore_ascii_case(base))
        })
        .map(|(_, v)| v.clone())
}

pub fn startup_check_allowed(external_updater: Option<&std::ffi::OsStr>) -> bool {
    external_updater
        .is_none_or(|this_external_updater| this_external_updater != std::ffi::OsStr::new("1"))
}

fn version_matches_skipped(latest_version: &Version, latest_tag: &str, skipped: &str) -> bool {
    let trim_result = skipped.trim();
    if trim_result.is_empty() {
        return false;
    }
    if let Some(engine_version) = parse_engine_version(trim_result) {
        return engine_version == *latest_version;
    }
    trim_result.eq_ignore_ascii_case(latest_tag.trim())
}

fn fetch_releases_from(url: &str, client: &dyn HttpClient) -> Result<Vec<ReleaseInfo>> {
    let headers = api_headers_for(url);
    let payload = client.get_bytes_with_headers(url, MAX_API_BYTES, headers)?;
    let mut releases = parse_releases_json(&payload)?;
    let label = source_label(url);
    for release in &mut releases {
        release.source = Some(label.clone());
    }
    Ok(releases)
}

/// Background or manual update check comparing `current_version` against `release_api`
/// (with automatic `fallback_api` on network/HTTP/parse errors or empty results).
pub fn check_for_updates_with_options(
    current_version: &str,
    release_api: &str,
    fallback_api: Option<&str>,
    opts: &UpdateCheckOptions<'_>,
    client: &dyn HttpClient,
) -> Result<UpdateStatus> {
    let Some(current_ver) = parse_engine_version(current_version) else {
        return Ok(UpdateStatus::Skipped(format!(
            "Unrecognized local version '{current_version}'"
        )));
    };

    let primary_resource = fetch_releases_from(release_api, client);
    let chosen = match primary_resource {
        Ok(releases) => {
            if let Some(best) = select_best_release(&releases, &current_ver, opts.channel) {
                Some(best)
            } else if let Some(fb) =
                fallback_api.filter(|this_fallback_api| !this_fallback_api.trim().is_empty())
            {
                match fetch_releases_from(fb, client) {
                    Ok(fb_releases) => {
                        select_best_release(&fb_releases, &current_ver, opts.channel)
                    }
                    Err(_) => None,
                }
            } else {
                None
            }
        }
        Err(primary_error) => {
            if let Some(fb) =
                fallback_api.filter(|this_fallback_api| !this_fallback_api.trim().is_empty())
            {
                let fb_releases = fetch_releases_from(fb, client).with_context(|| {
                    format!("Primary ({primary_error:#}) and fallback release checks failed")
                })?;
                select_best_release(&fb_releases, &current_ver, opts.channel)
            } else {
                return Err(primary_error);
            }
        }
    };

    let Some(details) = chosen else {
        return Ok(UpdateStatus::UpToDate(current_ver.to_string()));
    };
    let latest_version = Version::parse(&details.version)?;
    if latest_version > current_ver {
        if !opts.ignore_skipped
            && opts
                .skipped_version
                .is_some_and(|sk| version_matches_skipped(&latest_version, &details.tag, sk))
        {
            return Ok(UpdateStatus::Skipped(format!("Skipped {}", details.tag)));
        }
        Ok(UpdateStatus::UpdateAvailable(details))
    } else {
        Ok(UpdateStatus::UpToDate(current_ver.to_string()))
    }
}

/// Passive background update check with default channel (`Auto`), comparing `current_version`
/// against `release_api` (with automatic `fallback_api` on primary error).
pub fn check_for_updates(
    current_version: &str,
    release_api: &str,
    fallback_api: Option<&str>,
    client: &dyn HttpClient,
) -> Result<UpdateStatus> {
    check_for_updates_with_options(
        current_version,
        release_api,
        fallback_api,
        &UpdateCheckOptions::default(),
        client,
    )
}

/// Execute a headless update check (for `--check-update` CLI) and return a structured result.
pub fn run_cli_check(
    root: &Path,
    channel_override: Option<&str>,
    client: &dyn HttpClient,
) -> Result<CliUpdateCheckOutput> {
    let installed = installed_version(root);
    let config = store::load_velo(root).unwrap_or_default();
    let channel = UpdateChannel::parse(channel_override.unwrap_or(&config.updates.channel));
    let opts = UpdateCheckOptions {
        channel,
        skipped_version: None,
        ignore_skipped: true,
    };
    let status = check_for_updates_with_options(
        &installed,
        DEFAULT_RELEASE_API,
        Some(DEFAULT_FALLBACK_RELEASE_API),
        &opts,
        client,
    )?;
    Ok(match status {
        UpdateStatus::UpToDate(ver) => CliUpdateCheckOutput {
            status: "up_to_date".into(),
            installed_version: format_display_version(&ver),
            channel: channel.as_str().into(),
            latest_tag: None,
            latest_version: Some(ver),
            source: None,
            release_url: None,
            asset_name: None,
            split_parts: 0,
            has_checksums: false,
            detail: None,
        },
        UpdateStatus::UpdateAvailable(update_available) => CliUpdateCheckOutput {
            status: "update_available".into(),
            installed_version: format_display_version(&installed),
            channel: channel.as_str().into(),
            latest_tag: Some(update_available.tag.clone()),
            latest_version: Some(update_available.version.clone()),
            source: update_available.source.clone(),
            release_url: Some(update_available.release_page_url()),
            asset_name: update_available.asset_name.clone(),
            split_parts: update_available.asset_parts.len(),
            has_checksums: update_available.checksums_url.is_some()
                || update_available.asset_sha256.is_some(),
            detail: Some(update_available.notes_preview(140)),
        },
        UpdateStatus::Skipped(reason) => CliUpdateCheckOutput {
            status: "skipped".into(),
            installed_version: format_display_version(&installed),
            channel: channel.as_str().into(),
            latest_tag: None,
            latest_version: None,
            source: None,
            release_url: None,
            asset_name: None,
            split_parts: 0,
            has_checksums: false,
            detail: Some(reason),
        },
    })
}

fn map_idle_error(error: anyhow::Error) -> anyhow::Error {
    let notice = format!("{error:#}");
    if notice.contains("game already running") {
        anyhow::anyhow!("Close GTA VI before applying the update")
    } else {
        error
    }
}

/// Refuse to update while `velo.exe` / `velo-znver5.exe` / `velo-alderlake.exe` is running.
pub fn ensure_idle_for_update(root: &Path) -> Result<()> {
    launch::ensure_idle(root).map_err(map_idle_error)
}

/// Download a release archive (single `.zip` or GTA HUB `.zip.001`/`.zip.002`/`.zip.003` split parts)
/// into a temporary file under `root`, and MANDATORILY verify its SHA-256 against
/// `SHA256SUMS.txt` (and/or inline release digest) BEFORE returning.
/// On any mismatch or corruption, the temp file is automatically deleted.
pub fn download_and_verify_release(
    root: &Path,
    release_details: &ReleaseInfo,
    client: &dyn HttpClient,
    progress: Option<&Arc<Mutex<UpdateProgress>>>,
) -> Result<(tempfile::NamedTempFile, String)> {
    ensure_idle_for_update(root)?;
    ensure!(
        release_details.has_download(),
        "Release {} has no downloadable Windows archive",
        release_details.tag
    );

    set_progress(
        progress,
        UpdateStage::Checking,
        0,
        release_details.total_bytes,
        "Fetching SHA256SUMS.txt…",
    );
    let sums = match &release_details.checksums_url {
        Some(url) => {
            let raw_bytes = client
                .get_bytes(url, MAX_SUMS_BYTES)
                .context("Failed to download SHA256SUMS.txt for update verification")?;
            let contents =
                std::str::from_utf8(&raw_bytes).context("SHA256SUMS.txt is not valid UTF-8")?;
            Some(parse_sha256sums(contents).context("Corrupt SHA256SUMS.txt")?)
        }
        None => None,
    };

    let mut temporary = tempfile::Builder::new()
        .prefix(".update-download-")
        .suffix(".zip.tmp")
        .tempfile_in(root)?;

    if !release_details.asset_parts.is_empty() {
        let base_name = release_details
            .asset_name
            .as_deref()
            .context("Split release archive missing base filename")?;
        let expected_combined = sums
            .as_ref()
            .and_then(|this_sums| lookup_sha256(this_sums, base_name))
            .or_else(|| release_details.asset_sha256.clone());

        if let (Some(from_sums), Some(inline)) = (
            sums.as_ref()
                .and_then(|this_sums| lookup_sha256(this_sums, base_name)),
            release_details.asset_sha256.as_deref(),
        ) {
            ensure!(
                from_sums.eq_ignore_ascii_case(inline),
                "Conflicting SHA-256 digests between SHA256SUMS.txt and release API for {base_name}"
            );
        }

        let mut per_part_expected: Vec<Option<String>> =
            Vec::with_capacity(release_details.asset_parts.len());
        for piece in &release_details.asset_parts {
            let from_sums = sums
                .as_ref()
                .and_then(|this_sums| lookup_sha256(this_sums, &piece.name));
            if let (Some(left), Some(right)) = (from_sums.as_deref(), piece.sha256.as_deref()) {
                ensure!(
                    left.eq_ignore_ascii_case(right),
                    "Conflicting SHA-256 digests for split part {}",
                    piece.name
                );
            }
            per_part_expected.push(from_sums.or_else(|| piece.sha256.clone()));
        }
        let all_parts_have_sha = per_part_expected
            .iter()
            .all(|this_per_part_expected| this_per_part_expected.is_some());
        ensure!(
            expected_combined.is_some() || all_parts_have_sha,
            "Update verification aborted: SHA256SUMS.txt is missing digests for split release {base_name}"
        );

        let mut combined_hasher = Sha256::new();
        let mut cumulative_done: u64 = 0;
        let total_known = release_details.total_bytes;

        for (index, piece) in release_details.asset_parts.iter().enumerate() {
            let mut on_part_progress = |part_done: u64, _part_total: Option<u64>| {
                set_progress(
                    progress,
                    UpdateStage::Downloading,
                    cumulative_done.saturating_add(part_done),
                    total_known,
                    format!(
                        "Downloading part {}/{} ({})",
                        index + 1,
                        release_details.asset_parts.len(),
                        piece.name
                    ),
                );
            };
            let part_bytes = client
                .get_bytes_with_progress(&piece.url, MAX_DOWNLOAD_BYTES, &[], &mut on_part_progress)
                .with_context(|| format!("Failed to download split part {}", piece.name))?;

            set_progress(
                progress,
                UpdateStage::Verifying,
                cumulative_done.saturating_add(part_bytes.len() as u64),
                total_known,
                format!("Verifying {}…", piece.name),
            );
            if let Some(expected_part) = &per_part_expected[index] {
                let actual_part = format!("{:x}", Sha256::digest(&part_bytes));
                ensure!(
                    actual_part.eq_ignore_ascii_case(expected_part),
                    "Update SHA-256 verification failed for {}: expected {expected_part}, got {actual_part}",
                    piece.name
                );
            }

            combined_hasher.update(&part_bytes);
            temporary.write_all(&part_bytes)?;
            cumulative_done = cumulative_done.saturating_add(part_bytes.len() as u64);
        }

        let combined_sha = format!("{:x}", combined_hasher.finalize());
        if let Some(expected) = expected_combined {
            ensure!(
                combined_sha.eq_ignore_ascii_case(&expected),
                "Reassembled update SHA-256 mismatch for {base_name}: expected {expected}, got {combined_sha}"
            );
        }
        temporary.as_file().sync_all()?;
        return Ok((temporary, combined_sha));
    }

    // Single-file `.zip` download with mandatory SHA-256 check.
    let url = release_details
        .asset_url
        .as_deref()
        .context("Release missing archive download URL")?;
    let asset_name = release_details
        .asset_name
        .as_deref()
        .unwrap_or("release.zip");
    let from_sums = sums
        .as_ref()
        .and_then(|this_sums| lookup_sha256(this_sums, asset_name));
    if let (Some(left), Some(right)) = (
        from_sums.as_deref(),
        release_details.asset_sha256.as_deref(),
    ) {
        ensure!(
            left.eq_ignore_ascii_case(right),
            "Conflicting SHA-256 digests between SHA256SUMS.txt and release API for {asset_name}"
        );
    }
    let expected = from_sums
        .or_else(|| release_details.asset_sha256.clone())
        .with_context(|| {
            format!(
                "Update verification aborted: SHA256SUMS.txt is missing a SHA-256 digest for {asset_name}"
            )
        })?;

    let mut on_progress = |finished: u64, total: Option<u64>| {
        set_progress(
            progress,
            UpdateStage::Downloading,
            finished,
            total.or(release_details.total_bytes),
            format!("Downloading {asset_name}…"),
        );
    };
    let raw_bytes = client
        .get_bytes_with_progress(url, MAX_DOWNLOAD_BYTES, &[], &mut on_progress)
        .with_context(|| format!("Failed to download {asset_name}"))?;

    set_progress(
        progress,
        UpdateStage::Verifying,
        raw_bytes.len() as u64,
        Some(raw_bytes.len() as u64),
        "Verifying SHA-256 checksum…",
    );
    let actual = format!("{:x}", Sha256::digest(&raw_bytes));
    ensure!(
        actual.eq_ignore_ascii_case(&expected),
        "Update SHA-256 mismatch for {asset_name}: expected {expected}, got {actual}"
    );

    temporary.write_all(&raw_bytes)?;
    temporary.as_file().sync_all()?;
    Ok((temporary, actual))
}

/// Download, verify `SHA256SUMS.txt`, extract safely, and atomically apply `info` to `root`.
pub fn download_and_apply_update(
    root: &Path,
    release_details: &ReleaseInfo,
    client: &dyn HttpClient,
    progress: Option<&Arc<Mutex<UpdateProgress>>>,
) -> Result<UpdateApplyReport> {
    let (mut temporary_zip, verified_sha) =
        download_and_verify_release(root, release_details, client, progress)?;
    temporary_zip.as_file_mut().seek(SeekFrom::Start(0))?;
    let running = current_running_exe_in(root);
    let summary = apply_staged_update_reader(
        root,
        temporary_zip.as_file_mut(),
        Some(&verified_sha),
        running.as_deref(),
        progress,
        replace_staged_file,
        replace_staged_file,
    )?;
    if summary.awaiting_exit {
        set_progress(
            progress,
            UpdateStage::Restarting,
            0,
            None,
            "Restarting updated launcher…",
        );
    }
    Ok(summary)
}

fn is_protected_user_path(relative: &Path) -> bool {
    for comp in relative.components() {
        let seg = comp.as_os_str().to_string_lossy().to_ascii_lowercase();
        if seg == "achievements.json"
            || seg == "achievements.txt"
            || seg == "achievements-catalog.tsv"
            || seg == "achievement-icons"
            || seg == "achievement-sound.wav"
            || (seg.starts_with("achievements-backup-") && seg.ends_with(".json"))
        {
            return true;
        }
    }
    let mut comps = relative.components();
    let Some(first) = comps.next() else {
        return true;
    };
    let string_lossy = first.as_os_str().to_string_lossy();
    let lower_first = string_lossy.to_ascii_lowercase();
    if lower_first == "data"
        || lower_first == "saves"
        || lower_first == "velo.toml"
        || lower_first == "settings-backup"
        || lower_first == "logs"
        || lower_first == "cache"
        || lower_first.starts_with("cache-")
        || lower_first == "mods"
        || lower_first == "mfg"
    {
        return true;
    }
    if lower_first == "bin"
        && let Some(second) = comps.next()
    {
        let child = second.as_os_str().to_string_lossy().to_ascii_lowercase();
        if child == "dlssnr"
            || child == "mfg"
            || child.starts_with("xinput1_4.dll")
            || child.starts_with("vise")
            || child.starts_with("vicehook.dll")
            || child == "plugins"
            || child == "scripts"
            || child == "mods"
            || child.starts_with("dxgi.dll")
            || child.starts_with("d3d12.dll")
            || child.starts_with("reshade")
            || child == "reshade-presets"
            || child.contains(".addon")
        {
            return true;
        }
    }
    false
}

/// Reject raw zip entry names containing Zip-Slip traversal, absolute/UNC paths,
/// Windows drive prefixes, or null bytes before trusting platform path parsing.
fn validate_raw_zip_entry_name(raw_name: &str) -> Result<()> {
    ensure!(
        !raw_name.is_empty() && !raw_name.contains('\0'),
        "Unsafe path in update archive"
    );
    ensure!(
        !raw_name.starts_with('/') && !raw_name.starts_with('\\') && !raw_name.contains(':'),
        "Unsafe absolute or drive-prefixed path in update archive: {raw_name}"
    );
    for seg in raw_name.split(['/', '\\']) {
        ensure!(
            seg != "..",
            "Zip-Slip path traversal rejected in update archive: {raw_name}"
        );
    }
    Ok(())
}

fn old_backup_path(executable: &Path) -> PathBuf {
    let mut name = executable.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    executable.with_file_name(name)
}

fn paths_refer_to_same_file(file_path: &Path, this_path: &Path) -> bool {
    let (Ok(ca), Ok(cb)) = (file_path.canonicalize(), this_path.canonicalize()) else {
        return false;
    };
    if cfg!(windows) {
        ca.to_string_lossy()
            .eq_ignore_ascii_case(&cb.to_string_lossy())
    } else {
        ca == cb
    }
}

fn current_running_exe_in(root: &Path) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let current = env::current_exe().ok()?.canonicalize().ok()?;
    let canon_root = root.canonicalize().ok()?;
    let current_text = current.to_string_lossy();
    let root_text = canon_root.to_string_lossy();
    let in_root = if cfg!(windows) {
        current_text
            .to_ascii_lowercase()
            .starts_with(&root_text.to_ascii_lowercase())
    } else {
        current.starts_with(&canon_root)
    };
    in_root.then_some(current)
}

fn replace_staged_file(source: &Path, target: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows::{Win32::Storage::FileSystem::*, core::HSTRING};
        unsafe {
            MoveFileExW(
                &HSTRING::from(source),
                &HSTRING::from(target),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
            .map_err(|error| io::Error::from_raw_os_error(error.code().0))
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(source, target)
    }
}

fn hash_reader<R: io::Read + Seek>(reader: &mut R) -> Result<String> {
    reader.seek(SeekFrom::Start(0))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let this_reader = reader.read(&mut buffer)?;
        if this_reader == 0 {
            break;
        }
        hasher.update(&buffer[..this_reader]);
    }
    reader.seek(SeekFrom::Start(0))?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// Verify SHA-256 (if supplied), extract a release `.zip` into a sibling staging folder
/// inside `root`, and atomically replace files while strictly preserving user files
/// (`velo.toml`, `saves/`, `data/`, `mods/`, `bin/dlssnr/`, `logs/`, and shader caches).
pub fn apply_staged_update(
    root: &Path,
    zip_bytes: &[u8],
    expected_sha256: Option<&str>,
) -> Result<UpdateApplyReport> {
    let mut cursor = Cursor::new(zip_bytes);
    let running = current_running_exe_in(root);
    apply_staged_update_reader(
        root,
        &mut cursor,
        expected_sha256,
        running.as_deref(),
        None,
        replace_staged_file,
        replace_staged_file,
    )
}

fn is_version_manifest_rel(relative: &Path) -> bool {
    relative
        .to_string_lossy()
        .replace('\\', "/")
        .eq_ignore_ascii_case("bin/version.json")
}

fn apply_staged_update_reader<R, F, G>(
    root: &Path,
    reader: &mut R,
    expected_sha256: Option<&str>,
    running_executable: Option<&Path>,
    progress: Option<&Arc<Mutex<UpdateProgress>>>,
    install_fn: F,
    restore_fn: G,
) -> Result<UpdateApplyReport>
where
    R: io::Read + Seek,
    F: Fn(&Path, &Path) -> io::Result<()>,
    G: Fn(&Path, &Path) -> io::Result<()>,
{
    if let Some(expected) = expected_sha256 {
        set_progress(
            progress,
            UpdateStage::Verifying,
            0,
            None,
            "Verifying SHA-256 checksum…",
        );
        let actual = hash_reader(reader)?;
        ensure!(
            actual.eq_ignore_ascii_case(expected.trim()),
            "Update SHA-256 mismatch: expected {expected}, got {actual}"
        );
    } else {
        reader.seek(SeekFrom::Start(0))?;
    }

    set_progress(
        progress,
        UpdateStage::Extracting,
        0,
        None,
        "Validating update archive…",
    );
    let mut archive = zip::ZipArchive::new(reader).context("Invalid or corrupt update ZIP")?;
    let mut top_folders = BTreeSet::new();
    let mut all_have_top = !archive.is_empty();
    for index in 0..archive.len() {
        let record = archive.by_index(index)?;
        validate_raw_zip_entry_name(record.name())?;
        ensure!(
            !record.is_symlink(),
            "Symlinks are not permitted in update archives"
        );
        let Some(relative) = record.enclosed_name() else {
            bail!("Unsafe path in update archive");
        };
        let mut comps = relative.components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(first)), Some(_)) => {
                top_folders.insert(first.to_os_string());
            }
            (Some(Component::Normal(first)), None) if record.is_dir() => {
                top_folders.insert(first.to_os_string());
            }
            _ => {
                all_have_top = false;
            }
        }
    }
    let strip_prefix_folder =
        (all_have_top && top_folders.len() == 1).then(|| top_folders.into_iter().next().unwrap());

    let _lock = lock(root, ".launcher-start.lock")?;
    ensure_idle_for_update(root)?;
    let waiting = inside(root, Path::new(PENDING))?;
    ensure!(
        !waiting.try_exists()?,
        "An update is pending. Restart the launcher."
    );

    let stage = tempfile::Builder::new()
        .prefix(".update-stage-")
        .tempdir_in(root)?;
    let files = stage.path().join("files");
    fs::create_dir(&files)?;
    fs::create_dir(stage.path().join("before"))?;

    let mut summary = UpdateApplyReport::default();
    let mut paths = Vec::new();
    let mut names = BTreeSet::new();
    let mut total_extracted: u64 = 0;

    for index in 0..archive.len() {
        let mut record = archive.by_index(index)?;
        validate_raw_zip_entry_name(record.name())?;
        ensure!(
            !record.is_symlink(),
            "Symlinks are not permitted in update archives"
        );
        if !record.is_file() {
            continue;
        }
        let raw_value = record
            .enclosed_name()
            .context("Unsafe path in update archive")?;
        let relative = match &strip_prefix_folder {
            Some(prefix) => raw_value.strip_prefix(prefix)?,
            None => raw_value.as_path(),
        };
        if is_protected_user_path(relative) {
            summary
                .preserved_paths
                .push(relative.to_string_lossy().into_owned());
            continue;
        }
        validate_target(relative)?;
        ensure!(
            names.insert(relative.to_string_lossy().replace('\\', "/").to_lowercase()),
            "Duplicate update path"
        );
        let size = record.size();
        ensure!(size <= MAX_ENTRY_BYTES, "Update file too large");
        total_extracted = total_extracted.saturating_add(size);
        ensure!(
            total_extracted <= MAX_TOTAL_EXTRACTED_BYTES,
            "Update archive exceeds maximum extracted size"
        );
        let staged = inside(&files, relative)?;
        fs::create_dir_all(staged.parent().context("stage parent")?)?;
        let mut output = fs::File::create_new(&staged)?;
        ensure!(
            io::copy(&mut (&mut record).take(size + 1), &mut output)? == size,
            "Incomplete update file"
        );
        output.sync_all()?;
        paths.push(relative.to_owned());
    }
    ensure!(!paths.is_empty(), "No installable files");
    paths.sort();

    // Determine whether one of the target files is the currently running launcher binary.
    let mut self_relative: Option<PathBuf> = None;
    for relative in &paths {
        let target = inside(root, relative)?;
        let is_self = running_executable.is_some_and(|run| paths_refer_to_same_file(&target, run));
        if is_self {
            self_relative = Some(relative.clone());
        }
        preflight_target(&target, is_self)?;
        if is_self {
            let old_executable = old_backup_path(&target);
            if old_executable.try_exists()? {
                fs::remove_file(&old_executable).with_context(|| {
                    format!(
                        "Cannot clear previous launcher backup {}",
                        old_executable.display()
                    )
                })?;
            }
        }
    }

    set_progress(
        progress,
        UpdateStage::Applying,
        0,
        None,
        "Applying update & preserving user files…",
    );

    // Order swaps: ordinary files first, then running launcher via `.old` rename,
    // and `bin/version.json` LAST so an interrupted update never advertises the new version.
    let mut ordered_paths: Vec<PathBuf> = paths
        .iter()
        .filter(|relative| {
            self_relative.as_ref() != Some(*relative) && !is_version_manifest_rel(relative)
        })
        .cloned()
        .collect();
    if let Some(sr) = &self_relative {
        ordered_paths.push(sr.clone());
    }
    for relative in &paths {
        if self_relative.as_ref() != Some(relative) && is_version_manifest_rel(relative) {
            ordered_paths.push(relative.clone());
        }
    }

    // Capture pre-update version metadata and snapshot `velo.toml` before applying.
    let from_version = installed_version(root);
    let to_version = read_version_from_json(&files.join("bin/version.json")).unwrap_or_default();
    let mut has_velo_backup = false;
    let velo_source = root.join("velo.toml");
    if velo_source.is_file() {
        let stage_velo = stage.path().join("velo.toml.bak");
        fs::copy(&velo_source, &stage_velo)?;
        fs::OpenOptions::new()
            .write(true)
            .open(&stage_velo)?
            .sync_all()?;
        has_velo_backup = true;
        if let Ok(backup_path) = backup_velo_snapshot(root, &velo_source, "pre-update") {
            summary.velo_backup_path = Some(backup_path);
        }
    }

    // Back up EVERY existing target (including `self_rel`) into `stage/before/` before
    // promoting the stage to the crash-recoverable `.launcher-update` journal.
    for relative in &ordered_paths {
        let target = inside(root, relative)?;
        if target.try_exists()? {
            let old = inside(&stage.path().join("before"), relative)?;
            fs::create_dir_all(old.parent().context("backup parent")?)?;
            fs::copy(&target, &old)?;
            fs::OpenOptions::new().write(true).open(&old)?.sync_all()?;
            let staged = inside(&files, relative)?;
            fs::set_permissions(staged, target.metadata()?.permissions())?;
        }
    }
    let rollback_details = RollbackInfo {
        from_version,
        to_version,
        created_at: unix_epoch_now(),
        paths: ordered_paths.clone(),
        has_velo_backup,
    };
    atomic(
        &stage.path().join("rollback.json"),
        &serde_json::to_vec(&rollback_details)?,
    )?;
    atomic(
        &stage.path().join("plan.json"),
        &serde_json::to_vec(&ordered_paths)?,
    )?;
    atomic(&stage.path().join("applying"), b"1")?;
    fs::rename(stage.path(), &waiting)?;
    let _ = stage.keep();

    let pending_files = waiting.join("files");
    let pending_before = waiting.join("before");
    let mut applied_non_self: Vec<PathBuf> = Vec::new();
    let mut self_swap: Option<(PathBuf, PathBuf)> = None;

    let swap_result: Result<()> = (|| {
        for relative in &ordered_paths {
            let source = inside(&pending_files, relative)?;
            let target = inside(root, relative)?;
            fs::create_dir_all(target.parent().context("install folder")?)?;
            if self_relative.as_ref() == Some(relative) {
                let old_executable = old_backup_path(&target);
                // Windows permits renaming a running executable on the same NTFS volume.
                install_fn(&target, &old_executable).with_context(|| {
                    format!("Back up running launcher to {}", old_executable.display())
                })?;
                self_swap = Some((target.clone(), old_executable.clone()));
                install_fn(&source, &target)
                    .with_context(|| format!("Install updated {}", target.display()))?;
            } else {
                install_fn(&source, &target)
                    .with_context(|| format!("Replace {}", target.display()))?;
                applied_non_self.push(relative.clone());
            }
        }
        Ok(())
    })();

    if let Err(error) = swap_result {
        let mut rollback_errs: Vec<String> = Vec::new();
        // Roll back self-replaced launcher directly via atomic replace (never pre-delete `dst`).
        if let Some((target, old_executable)) = self_swap {
            if old_executable.try_exists().unwrap_or(false) {
                if let Err(re) = restore_fn(&old_executable, &target) {
                    rollback_errs.push(format!("restore {}: {re}", target.display()));
                }
            } else if let Some(sr) = &self_relative {
                match inside(&pending_before, sr) {
                    Ok(before_executable) if before_executable.try_exists().unwrap_or(false) => {
                        if let Err(re) =
                            restore_from_backup(&before_executable, &target, &restore_fn)
                        {
                            rollback_errs.push(format!("restore {}: {re:#}", target.display()));
                        }
                    }
                    Ok(_) => rollback_errs
                        .push(format!("missing launcher backup for {}", target.display())),
                    Err(re) => rollback_errs.push(format!("resolve launcher backup: {re:#}")),
                }
            }
        }
        // Roll back every replaced non-self file and remove newly added files, tracking all errors.
        for relative in applied_non_self.iter().rev() {
            let step: Result<()> = (|| {
                let target = inside(root, relative)?;
                let old = inside(&pending_before, relative)?;
                if old.try_exists()? {
                    restore_from_backup(&old, &target, &restore_fn)?;
                } else if target.try_exists()? {
                    fs::remove_file(&target)
                        .with_context(|| format!("remove added {}", target.display()))?;
                }
                Ok(())
            })();
            if let Err(re) = step {
                rollback_errs.push(format!("{}: {re:#}", relative.display()));
            }
        }

        if rollback_errs.is_empty() {
            let rolled_back = root.join(format!(".update-rolledback-{}", nonce()));
            if fs::rename(&waiting, &rolled_back).is_ok() {
                let _ = fs::remove_dir_all(&rolled_back);
            }
            return Err(error.context(
                "Update failed and rolled back cleanly; original installation preserved",
            ));
        }
        let retained = retain_failed(root, &waiting).unwrap_or_else(|_| waiting.clone());
        return Err(error.context(format!(
            "Update failed and rollback was INCOMPLETE ({}); original backups preserved in {}",
            rollback_errs.join("; "),
            retained.display()
        )));
    }

    atomic(&waiting.join("committed"), b"1")?;
    preserve_rollback_point(root, &waiting)?;

    summary.files_updated = ordered_paths.len();
    if let Some((target, _)) = self_swap {
        summary.awaiting_exit = true;
        summary.relaunch_exe = Some(target);
    }
    Ok(summary)
}

/// Silently delete leftover `velo-launcher.exe.old` (and `<current_exe>.old` + legacy
/// helper binary) left over from a completed previous self-update.
/// Never fails launcher startup.
pub fn cleanup_old_binaries(root: &Path) {
    let mut candidates = BTreeSet::new();
    candidates.insert(root.join("velo-launcher.exe.old"));
    candidates.insert(root.join(".velo-update-helper.exe"));
    if let Ok(current) = env::current_exe()
        && let (Ok(canon_root), Ok(canon_current)) = (root.canonicalize(), current.canonicalize())
        && canon_current.parent() == Some(canon_root.as_path())
    {
        candidates.insert(old_backup_path(&root.join(current.file_name().unwrap())));
    }
    for file_path in candidates {
        if !file_path.is_file() {
            continue;
        }
        for attempt in 0..5 {
            match fs::remove_file(&file_path) {
                Ok(()) => break,
                Err(error) if error.kind() == ErrorKind::NotFound => break,
                Err(error) if error.kind() == ErrorKind::PermissionDenied && attempt < 4 => {
                    thread::sleep(Duration::from_millis(40));
                }
                Err(_) => break,
            }
        }
    }
}

/// Spawn the newly updated launcher executable detached so the old process can exit cleanly.
pub fn relaunch_launcher(executable: &Path) -> Result<()> {
    ensure!(
        executable.is_file(),
        "Updated launcher missing at {}",
        executable.display()
    );
    let mut command = Command::new(executable);
    if let Some(folder) = executable.parent() {
        command.current_dir(folder);
    }
    command
        .spawn()
        .with_context(|| format!("Failed to relaunch {}", executable.display()))?;
    Ok(())
}

const PENDING: &str = ".launcher-update";
const ROLLBACK_DIR: &str = ".update-rollback";

fn unix_epoch_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_secs() as i64)
}

fn read_version_from_json(file_path: &Path) -> Option<String> {
    let raw_bytes = read(file_path, 64 * 1024).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&raw_bytes).ok()?;
    value
        .get("version")
        .and_then(|this_value| this_value.as_str())
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToString::to_string)
}

fn backup_velo_snapshot(root: &Path, velo_source: &Path, marker: &str) -> Result<PathBuf> {
    let folder = inside(root, Path::new("settings-backup"))?;
    fs::create_dir_all(&folder)?;
    let target = folder.join(format!("{marker}-velo-{}.toml", nonce()));
    fs::copy(velo_source, &target)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&target)?
        .sync_all()?;
    Ok(target)
}

fn preserve_rollback_point(root: &Path, waiting: &Path) -> Result<()> {
    let _ = fs::remove_dir_all(waiting.join("files"));
    let rollback_folder = inside(root, Path::new(ROLLBACK_DIR))?;
    if rollback_folder.try_exists()? {
        let stale = root.join(format!(".update-rollback-old-{}", nonce()));
        if fs::rename(&rollback_folder, &stale).is_ok() {
            let _ = fs::remove_dir_all(&stale);
        } else {
            let _ = fs::remove_dir_all(&rollback_folder);
        }
    }
    if fs::rename(waiting, &rollback_folder).is_err() {
        let committed = root.join(format!(".update-complete-{}", nonce()));
        fs::rename(waiting, &committed)?;
        let _ = fs::remove_dir_all(&committed);
    }
    Ok(())
}

/// Returns metadata about the retained rollback snapshot from the previous completed update,
/// if intact and safe to apply.
pub fn available_rollback(root: &Path) -> Option<RollbackInfo> {
    let folder = inside(root, Path::new(ROLLBACK_DIR)).ok()?;
    if !folder.join("committed").is_file() || !folder.join("rollback.json").is_file() {
        return None;
    }
    let raw_bytes = read(&folder.join("rollback.json"), 4 << 20).ok()?;
    let rollback_details: RollbackInfo = serde_json::from_slice(&raw_bytes).ok()?;
    if rollback_details.paths.is_empty()
        || rollback_details
            .paths
            .iter()
            .any(|relative| validate_target(relative).is_err())
    {
        return None;
    }
    Some(rollback_details)
}

/// Roll back the most recently applied update using `.update-rollback/` (restoring replaced
/// binaries via `.old` self-replace when needed, removing files added by the update, and
/// optionally restoring the pre-update `velo.toml` snapshot).
pub fn rollback_previous_update(root: &Path, restore_velo: bool) -> Result<UpdateApplyReport> {
    let running = env::current_exe().ok();
    rollback_previous_update_with(root, restore_velo, running.as_deref(), replace_staged_file)
}

fn rollback_previous_update_with<F>(
    root: &Path,
    restore_velo: bool,
    running_executable: Option<&Path>,
    restore_fn: F,
) -> Result<UpdateApplyReport>
where
    F: Fn(&Path, &Path) -> io::Result<()>,
{
    let _lock = lock(root, ".launcher-start.lock")?;
    ensure_idle_for_update(root)?;
    let details =
        available_rollback(root).context("No previous update backup available to roll back")?;
    let rb_folder = inside(root, Path::new(ROLLBACK_DIR))?;
    let before_folder = rb_folder.join("before");

    let mut self_relative: Option<PathBuf> = None;
    for relative in &details.paths {
        validate_target(relative)?;
        let target = inside(root, relative)?;
        let is_self = running_executable.is_some_and(|run| paths_refer_to_same_file(&target, run));
        if is_self {
            self_relative = Some(relative.clone());
        }
        preflight_target(&target, is_self)?;
        if is_self {
            let old_executable = old_backup_path(&target);
            if old_executable.try_exists()? {
                fs::remove_file(&old_executable).with_context(|| {
                    format!(
                        "Cannot clear previous launcher backup {}",
                        old_executable.display()
                    )
                })?;
            }
        }
    }

    // Restore ordinary files first, then running launcher via `.old` rename, then `bin/version.json` LAST.
    let mut ordered: Vec<PathBuf> = details
        .paths
        .iter()
        .filter(|relative| {
            self_relative.as_ref() != Some(*relative) && !is_version_manifest_rel(relative)
        })
        .cloned()
        .collect();
    if let Some(sr) = &self_relative {
        ordered.push(sr.clone());
    }
    for relative in &details.paths {
        if self_relative.as_ref() != Some(relative) && is_version_manifest_rel(relative) {
            ordered.push(relative.clone());
        }
    }

    let mut summary = UpdateApplyReport {
        rolled_back: true,
        ..Default::default()
    };
    let mut self_relaunch: Option<PathBuf> = None;

    for relative in &ordered {
        let target = inside(root, relative)?;
        let backup = inside(&before_folder, relative)?;
        if self_relative.as_ref() == Some(relative) {
            if backup.try_exists()? {
                let old_executable = old_backup_path(&target);
                restore_fn(&target, &old_executable).with_context(|| {
                    format!("Back up current launcher to {}", old_executable.display())
                })?;
                restore_from_backup(&backup, &target, &restore_fn)?;
                self_relaunch = Some(target);
            }
        } else if backup.try_exists()? {
            fs::create_dir_all(target.parent().context("restore folder")?)?;
            restore_from_backup(&backup, &target, &restore_fn)?;
        } else if target.try_exists()? {
            fs::remove_file(&target)
                .with_context(|| format!("Remove file added by update: {}", target.display()))?;
        }
    }

    let velo_bak = rb_folder.join("velo.toml.bak");
    if restore_velo && velo_bak.is_file() {
        let velo_target = inside(root, Path::new("velo.toml"))?;
        if velo_target.is_file() {
            if let Ok(saved_current) = backup_velo_snapshot(root, &velo_target, "pre-rollback") {
                summary.velo_backup_path = Some(saved_current);
            }
        }
        let raw_bytes = read(&velo_bak, 16 << 20)?;
        atomic(&velo_target, &raw_bytes)?;
    }

    let retired = root.join(format!(".update-rollback-done-{}", nonce()));
    if fs::rename(&rb_folder, &retired).is_ok() {
        let _ = fs::remove_dir_all(&retired);
    } else {
        let _ = fs::remove_dir_all(&rb_folder);
    }

    summary.files_updated = ordered.len();
    if let Some(executable) = self_relaunch {
        summary.awaiting_exit = true;
        summary.relaunch_exe = Some(executable);
    }
    Ok(summary)
}
#[cfg(windows)]
const HELPER: &str = ".velo-update-helper.exe";

fn validate_target(relative: &Path) -> Result<()> {
    ensure!(!relative.as_os_str().is_empty() && !is_protected_user_path(relative));
    for component in relative.components() {
        let Component::Normal(name) = component else {
            bail!("Unsafe update path")
        };
        let name = name.to_str().context("Non-Unicode update path")?;
        ensure!(
            !name.starts_with('.') && !name.ends_with([' ', '.']) && !name.contains([':', '\\']),
            "Reserved update path"
        );
    }
    Ok(())
}

fn preflight_target(target: &Path, running_image: bool) -> Result<()> {
    if target.try_exists()? {
        let md = target.metadata()?;
        ensure!(
            md.is_file() && !md.permissions().readonly(),
            "Cannot replace {}",
            target.display()
        );
        if !running_image {
            let mut options = fs::OpenOptions::new();
            options.write(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                // GENERIC_WRITE | DELETE. An open handle denying deletion prevents replacement.
                options.access_mode(0x40000000 | 0x00010000);
            }
            let raw_handle = options
                .open(target)
                .with_context(|| format!("File in use: {}", target.display()))?;
            raw_handle
                .try_lock()
                .with_context(|| format!("File locked: {}", target.display()))?;
        }
    }
    let parent = target
        .ancestors()
        .skip(1)
        .find(|item| item.exists())
        .context("Missing install folder")?;
    tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("Cannot write {}", parent.display()))?;
    Ok(())
}

fn restore_from_backup<G>(backup: &Path, target: &Path, restore_fn: &G) -> Result<()>
where
    G: Fn(&Path, &Path) -> io::Result<()>,
{
    let parent = target.parent().context("destination parent")?;
    let temporary = tempfile::NamedTempFile::new_in(parent)?;
    fs::copy(backup, temporary.path())?;
    temporary.as_file().sync_all()?;
    let temporary_path = temporary.into_temp_path();
    restore_fn(&temporary_path, target).with_context(|| format!("restore {}", target.display()))?;
    Ok(())
}

fn retain_failed(root: &Path, waiting: &Path) -> Result<PathBuf> {
    let destination = root.join(format!(".update-failed-{}", nonce()));
    fs::rename(waiting, &destination)?;
    Ok(destination)
}

fn rollback(root: &Path, waiting: &Path, paths: &[PathBuf]) -> Result<()> {
    for relative in paths.iter().rev() {
        let staged = inside(&waiting.join("files"), relative)?;
        let target = inside(root, relative)?;
        let previous = inside(&waiting.join("before"), relative)?;
        let old_executable = old_backup_path(&target);
        if staged.try_exists()?
            && (target.try_exists()?
                || (!previous.try_exists()? && !old_executable.try_exists()?))
        {
            continue;
        }
        if old_executable.try_exists()? && !target.try_exists()? {
            replace_staged_file(&old_executable, &target)
                .with_context(|| format!("restore {}", target.display()))?;
        } else if previous.try_exists()? {
            restore_from_backup(&previous, &target, &replace_staged_file)?;
        } else if target.try_exists()? {
            fs::remove_file(target)?;
        }
    }
    Ok(())
}

fn install_files(
    root: &Path,
    waiting: &Path,
    paths: &[PathBuf],
    install: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<()> {
    for relative in paths {
        let target = inside(root, relative)?;
        preflight_target(&target, false)?;
        if target.try_exists()? {
            let previous = inside(&waiting.join("before"), relative)?;
            fs::create_dir_all(previous.parent().context("backup parent")?)?;
            fs::copy(&target, &previous)?;
            fs::OpenOptions::new()
                .write(true)
                .open(&previous)?
                .sync_all()?;
            let staged = inside(&waiting.join("files"), relative)?;
            fs::set_permissions(staged, target.metadata()?.permissions())?;
        }
    }
    atomic(&waiting.join("applying"), b"1")?;
    for relative in paths {
        let source = inside(&waiting.join("files"), relative)?;
        let target = inside(root, relative)?;
        fs::create_dir_all(target.parent().context("install folder")?)?;
        install(&source, &target).with_context(|| format!("Replace {}", target.display()))?;
    }
    atomic(&waiting.join("committed"), b"1")
}

fn finish_pending(root: &Path) -> Result<()> {
    let waiting = inside(root, Path::new(PENDING))?;
    if !waiting.try_exists()? {
        return Ok(());
    }
    let paths: Vec<PathBuf> = serde_json::from_slice(&read(&waiting.join("plan.json"), 4 << 20)?)?;
    for relative in &paths {
        validate_target(relative)?;
    }
    if !waiting.join("committed").try_exists()? {
        let result = if waiting.join("applying").try_exists()? {
            Err(anyhow::anyhow!("Interrupted update"))
        } else {
            install_files(root, &waiting, &paths, replace_staged_file)
        };
        if let Err(error) = result {
            if waiting.join("applying").try_exists()? {
                rollback(root, &waiting, &paths)
                    .with_context(|| format!("Recovery pending after {error:#}"))?;
            }
            retain_failed(root, &waiting)?;
            return Err(error.context("Update stopped. Original installation preserved"));
        }
    }
    if waiting.join("rollback.json").is_file() {
        preserve_rollback_point(root, &waiting)?;
    } else {
        let committed = root.join(format!(".update-complete-{}", nonce()));
        fs::rename(waiting, &committed)?;
        let _ = fs::remove_dir_all(committed);
    }
    Ok(())
}

#[cfg(windows)]
fn start_update_helper(root: &Path) -> Result<()> {
    let helper = inside(root, Path::new(HELPER))?;
    let executable = env::current_exe()?;
    // The helper is a copy of the installed launcher. The downloaded executable is never run here.
    if !helper.try_exists()? || read(&helper, 64 << 20)? != read(&executable, 64 << 20)? {
        atomic(&helper, &read(&executable, 64 << 20)?)?;
    }
    Command::new(helper)
        .arg("--finish-update")
        .arg(std::process::id().to_string())
        .spawn()?;
    Ok(())
}

#[cfg(windows)]
pub fn finish_after_exit(root: &Path, parent: u32) -> Result<()> {
    use windows::Win32::{Foundation::*, System::Threading::*};
    ensure!(
        env::current_exe()?
            .file_name()
            .is_some_and(|value| value == HELPER)
    );
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, parent) {
            Ok(raw_handle) => {
                let wait = WaitForSingleObject(raw_handle, INFINITE);
                CloseHandle(raw_handle)?;
                ensure!(wait == WAIT_OBJECT_0, "Could not wait for launcher exit");
            }
            Err(error)
                if error.code()
                    == windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let _lock = lock(root, ".launcher-start.lock")?;
    ensure_idle_for_update(root)?;
    finish_pending(root)?;
    let launcher = root.join("velo-launcher.exe");
    if launcher.is_file() {
        let _ = relaunch_launcher(&launcher);
    }
    Ok(())
}

/// Complete or recover any interrupted update journal and clean up `.old` launcher backups.
pub fn resume_update(root: &Path) -> Result<bool> {
    if !inside(root, Path::new(PENDING))?.try_exists()? {
        cleanup_old_binaries(root);
        return Ok(false);
    }
    let _lock = lock(root, ".launcher-start.lock")?;
    ensure_idle_for_update(root)?;
    #[cfg(windows)]
    start_update_helper(root)?;
    #[cfg(not(windows))]
    finish_pending(root)?;
    Ok(cfg!(windows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct MockHttp {
        responses: Map<Result<Vec<u8>, String>>,
    }
    impl HttpClient for MockHttp {
        fn get_bytes(&self, url: &str, _max_bytes: usize) -> Result<Vec<u8>> {
            match self.responses.get(url) {
                Some(Ok(response)) => Ok(response.clone()),
                Some(Err(error)) => bail!("{error}"),
                None => bail!("404 {url}"),
            }
        }
    }

    fn update_archive(paths: &[&str]) -> Result<Vec<u8>> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for relative in paths {
            zip.start_file(
                format!("release/{relative}"),
                zip::write::SimpleFileOptions::default(),
            )?;
            zip.write_all(b"new")?;
        }
        Ok(zip.finish()?.into_inner())
    }

    fn custom_archive(entries: &[(&str, &[u8])]) -> Result<Vec<u8>> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        for (name, payload) in entries {
            zip.start_file(*name, opts)?;
            zip.write_all(payload)?;
        }
        Ok(zip.finish()?.into_inner())
    }

    #[test]
    fn default_endpoints_target_github_primary_and_gtahub_fallback() {
        assert_eq!(
            DEFAULT_RELEASE_API,
            "https://updates.velo.invalid/api/releases"
        );
        assert_eq!(
            DEFAULT_FALLBACK_RELEASE_API,
            "https://mirror.velo.invalid/api/releases"
        );
    }

    #[test]
    fn semver_and_prerelease_ordering_matches_spec() {
        let ordered = [
            "v0.6.3",
            "v0.7.0-experimental",
            "v0.7.0-experimental.2",
            "v0.7.0-hotfix1",
            "v0.7.0",
            "v0.7.1",
        ];
        for pair in ordered.windows(2) {
            assert_eq!(
                compare_versions(pair[0], pair[1]),
                Some(std::cmp::Ordering::Less),
                "expected {} < {}",
                pair[0],
                pair[1]
            );
            assert_eq!(
                compare_versions(pair[1], pair[0]),
                Some(std::cmp::Ordering::Greater),
                "expected {} > {}",
                pair[1],
                pair[0]
            );
        }
        assert_eq!(
            compare_versions("v0.7.0-experimental.2", "0.7.0-experimental.2"),
            Some(std::cmp::Ordering::Equal)
        );
    }

    #[test]
    fn channel_auto_stable_experimental_and_draft_filtering() -> Result<()> {
        let payload = br#"[
            {
                "tag_name": "v0.8.0-draft",
                "draft": true,
                "prerelease": false,
                "body": "Secret draft",
                "assets": [{"name": "Velo-v0.8.0-draft.zip", "browser_download_url": "https://example.test/draft.zip"}]
            },
            {
                "tag_name": "v0.7.0-experimental.2",
                "draft": false,
                "prerelease": true,
                "html_url": "https://updates.velo.invalid/releases/tag/v0.7.0-experimental.2",
                "body": "Experimental fixes",
                "assets": [
                    {"name": "Velo-v0.7.0-experimental.2.zip", "browser_download_url": "https://example.test/exp2.zip"},
                    {"name": "SHA256SUMS.txt", "browser_download_url": "https://example.test/exp2-sums.txt"}
                ]
            },
            {
                "tag_name": "v0.7.0",
                "draft": false,
                "prerelease": false,
                "body": "Stable release",
                "assets": [{"name": "Velo-v0.7.0.zip", "browser_download_url": "https://example.test/070.zip"}]
            },
            {
                "tag_name": "v0.7.1-experimental",
                "draft": false,
                "prerelease": true,
                "body": "Next experimental",
                "assets": [{"name": "Velo-v0.7.1-experimental.zip", "browser_download_url": "https://example.test/071exp.zip"}]
            }
        ]"#;
        let client = MockHttp {
            responses: Map::from([(DEFAULT_RELEASE_API.into(), Ok(payload.to_vec()))]),
        };

        // Running prerelease + Auto channel receives newer experimental (and ignores draft).
        let exp_auto = check_for_updates_with_options(
            "v0.7.0-experimental",
            DEFAULT_RELEASE_API,
            None,
            &UpdateCheckOptions {
                channel: UpdateChannel::Auto,
                skipped_version: None,
                ignore_skipped: false,
            },
            &client,
        )?;
        match exp_auto {
            UpdateStatus::UpdateAvailable(update_available) => {
                assert_eq!(update_available.tag, "v0.7.1-experimental");
                assert!(update_available.prerelease);
            }
            another => panic!("expected v0.7.1-experimental, got {another:?}"),
        }

        // Running stable v0.7.0 + Auto channel stays on stable (ignores v0.7.1-experimental & draft).
        let stable_auto = check_for_updates_with_options(
            "v0.7.0",
            DEFAULT_RELEASE_API,
            None,
            &UpdateCheckOptions {
                channel: UpdateChannel::Auto,
                skipped_version: None,
                ignore_skipped: false,
            },
            &client,
        )?;
        assert_eq!(stable_auto, UpdateStatus::UpToDate("0.7.0".into()));

        // Running stable v0.7.0 + Experimental channel receives v0.7.1-experimental.
        let stable_exp = check_for_updates_with_options(
            "v0.7.0",
            DEFAULT_RELEASE_API,
            None,
            &UpdateCheckOptions {
                channel: UpdateChannel::Experimental,
                skipped_version: None,
                ignore_skipped: false,
            },
            &client,
        )?;
        match stable_exp {
            UpdateStatus::UpdateAvailable(update_available) => {
                assert_eq!(update_available.tag, "v0.7.1-experimental")
            }
            another => panic!("expected experimental update, got {another:?}"),
        }

        // Running v0.7.0-experimental + Stable channel promotes directly to stable v0.7.0.
        let exp_to_stable = check_for_updates_with_options(
            "v0.7.0-experimental",
            DEFAULT_RELEASE_API,
            None,
            &UpdateCheckOptions {
                channel: UpdateChannel::Stable,
                skipped_version: None,
                ignore_skipped: false,
            },
            &client,
        )?;
        match exp_to_stable {
            UpdateStatus::UpdateAvailable(update_available) => {
                assert_eq!(update_available.tag, "v0.7.0");
                assert!(!update_available.prerelease);
            }
            another => panic!("expected stable v0.7.0, got {another:?}"),
        }

        // Skipped version suppresses v0.7.1-experimental on auto check, but NOT when newer or manual.
        let skipped = check_for_updates_with_options(
            "v0.7.0",
            DEFAULT_RELEASE_API,
            None,
            &UpdateCheckOptions {
                channel: UpdateChannel::Experimental,
                skipped_version: Some("v0.7.1-experimental"),
                ignore_skipped: false,
            },
            &client,
        )?;
        assert!(matches!(skipped, UpdateStatus::Skipped(_)));

        let manual = check_for_updates_with_options(
            "v0.7.0",
            DEFAULT_RELEASE_API,
            None,
            &UpdateCheckOptions {
                channel: UpdateChannel::Experimental,
                skipped_version: Some("v0.7.1-experimental"),
                ignore_skipped: true,
            },
            &client,
        )?;
        assert!(matches!(manual, UpdateStatus::UpdateAvailable(_)));

        let newer_not_skipped = check_for_updates_with_options(
            "v0.7.0",
            DEFAULT_RELEASE_API,
            None,
            &UpdateCheckOptions {
                channel: UpdateChannel::Experimental,
                skipped_version: Some("v0.7.0-experimental.2"),
                ignore_skipped: false,
            },
            &client,
        )?;
        assert!(matches!(
            newer_not_skipped,
            UpdateStatus::UpdateAvailable(_)
        ));
        Ok(())
    }

    #[test]
    fn github_rate_limit_falls_back_to_gtahub_split_zip_and_reassembles() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("bin/dlssnr"))?;
        fs::create_dir_all(root.join("saves"))?;
        fs::create_dir_all(root.join("data/2053159A"))?;
        fs::create_dir_all(root.join("mods"))?;
        fs::create_dir_all(root.join("logs"))?;
        fs::write(root.join("velo.toml"), "[meta]\nprofile = \"high-end\"\n")?;
        fs::write(root.join("saves/s1.sav"), b"save-root")?;
        fs::write(root.join("bin/dlssnr/custom.bin"), b"keep-dlssnr")?;
        fs::write(root.join("logs/launcher.log"), b"keep-log")?;
        fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;

        let full_zip = custom_archive(&[
            (
                "Velo-v0.7.1/bin/version.json",
                br#"{"version":"v0.7.1"}"#.as_slice(),
            ),
            ("Velo-v0.7.1/bin/velo.exe", b"new-engine-binary"),
            ("Velo-v0.7.1/velo.toml", b"EVIL"),
            ("Velo-v0.7.1/saves/s1.sav", b"EVIL"),
            ("Velo-v0.7.1/bin/dlssnr/custom.bin", b"EVIL"),
            ("Velo-v0.7.1/logs/launcher.log", b"EVIL"),
        ])?;
        let chunk = (full_zip.len() / 3).max(1);
        let p1 = full_zip[..chunk].to_vec();
        let p2 = full_zip[chunk..chunk * 2].to_vec();
        let p3 = full_zip[chunk * 2..].to_vec();
        let sha_full = format!("{:x}", Sha256::digest(&full_zip));
        let sha_p1 = format!("{:x}", Sha256::digest(&p1));
        let sha_p2 = format!("{:x}", Sha256::digest(&p2));
        let sha_p3 = format!("{:x}", Sha256::digest(&p3));
        let sums_txt = format!(
            "{sha_full}  Velo-v0.7.1.zip\n\
             {sha_p1}  Velo-v0.7.1.zip.001\n\
             {sha_p2}  Velo-v0.7.1.zip.002\n\
             {sha_p3}  Velo-v0.7.1.zip.003\n"
        );

        // Intentionally return parts out-of-order in JSON to verify numeric part sorting!
        let gtahub_json = format!(
            r###"[{{
                "tag_name": "v0.7.1",
                "draft": false,
                "prerelease": false,
                "html_url": "https://mirror.velo.invalid/releases/tag/v0.7.1",
                "body": "## Highlights\n- Fixed shader stalls\n- Auto updater",
                "assets": [
                    {{"name": "Velo-v0.7.1.zip.003", "size": {}, "browser_download_url": "https://git.gtahub.st/dl/p3"}},
                    {{"name": "Velo-v0.7.1.SHA256SUMS.txt", "browser_download_url": "https://git.gtahub.st/dl/sums"}},
                    {{"name": "Velo-v0.7.1.zip.001", "size": {}, "browser_download_url": "https://git.gtahub.st/dl/p1"}},
                    {{"name": "Velo-v0.7.1.zip.002", "size": {}, "browser_download_url": "https://git.gtahub.st/dl/p2"}}
                ]
            }}]"###,
            p3.len(),
            p1.len(),
            p2.len()
        );

        let client = MockHttp {
            responses: Map::from([
                (
                    DEFAULT_RELEASE_API.into(),
                    Err("HTTP 403 from api.github.com".into()),
                ),
                (
                    DEFAULT_FALLBACK_RELEASE_API.into(),
                    Ok(gtahub_json.into_bytes()),
                ),
                (
                    "https://git.gtahub.st/dl/sums".into(),
                    Ok(sums_txt.into_bytes()),
                ),
                ("https://git.gtahub.st/dl/p1".into(), Ok(p1.clone())),
                ("https://git.gtahub.st/dl/p2".into(), Ok(p2.clone())),
                ("https://git.gtahub.st/dl/p3".into(), Ok(p3.clone())),
            ]),
        };

        let status = check_for_updates(
            "v0.7.0",
            DEFAULT_RELEASE_API,
            Some(DEFAULT_FALLBACK_RELEASE_API),
            &client,
        )?;
        let UpdateStatus::UpdateAvailable(update_available) = status else {
            panic!("expected UpdateAvailable, got {status:?}");
        };
        assert_eq!(
            update_available.source.as_deref(),
            Some("mirror.velo.invalid")
        );
        assert_eq!(
            update_available.asset_name.as_deref(),
            Some("Velo-v0.7.1.zip")
        );
        assert_eq!(update_available.asset_parts.len(), 3);
        assert_eq!(update_available.asset_parts[0].name, "Velo-v0.7.1.zip.001");
        assert_eq!(update_available.asset_parts[1].name, "Velo-v0.7.1.zip.002");
        assert_eq!(update_available.asset_parts[2].name, "Velo-v0.7.1.zip.003");
        assert_eq!(update_available.total_bytes, Some(full_zip.len() as u64));

        // Tamper part 2 -> MUST abort before extracting anything and clean up temp files!
        let mut tampered_p2 = p2.clone();
        tampered_p2[0] ^= 0xFF;
        let bad_client = MockHttp {
            responses: Map::from([
                (
                    "https://git.gtahub.st/dl/sums".into(),
                    Ok(format!(
                        "{sha_full}  Velo-v0.7.1.zip\n\
                         {sha_p1}  Velo-v0.7.1.zip.001\n\
                         {sha_p2}  Velo-v0.7.1.zip.002\n\
                         {sha_p3}  Velo-v0.7.1.zip.003\n"
                    )
                    .into_bytes()),
                ),
                ("https://git.gtahub.st/dl/p1".into(), Ok(p1)),
                ("https://git.gtahub.st/dl/p2".into(), Ok(tampered_p2)),
                ("https://git.gtahub.st/dl/p3".into(), Ok(p3)),
            ]),
        };
        let error =
            download_and_apply_update(root, &update_available, &bad_client, None).unwrap_err();
        assert!(format!("{error:#}").contains("SHA-256"), "{error:#}");
        assert_eq!(
            fs::read_to_string(root.join("bin/version.json"))?,
            r#"{"version":"v0.7.0"}"#
        );
        assert!(!fs::read_dir(root)?.flatten().any(|item| {
            item.file_name()
                .to_string_lossy()
                .starts_with(".update-download-")
        }));

        // Good download -> reassembles, verifies, extracts, preserves all user files!
        let prog = Arc::new(Mutex::new(UpdateProgress::default()));
        let summary = download_and_apply_update(root, &update_available, &client, Some(&prog))?;
        assert_eq!(summary.files_updated, 2);
        assert_eq!(summary.preserved_paths.len(), 4);
        assert_eq!(
            fs::read_to_string(root.join("bin/version.json"))?,
            r#"{"version":"v0.7.1"}"#
        );
        assert_eq!(fs::read(root.join("bin/velo.exe"))?, b"new-engine-binary");
        assert_eq!(
            fs::read_to_string(root.join("velo.toml"))?,
            "[meta]\nprofile = \"high-end\"\n"
        );
        assert_eq!(fs::read(root.join("saves/s1.sav"))?, b"save-root");
        assert_eq!(
            fs::read(root.join("bin/dlssnr/custom.bin"))?,
            b"keep-dlssnr"
        );
        assert_eq!(fs::read(root.join("logs/launcher.log"))?, b"keep-log");
        Ok(())
    }

    #[test]
    fn missing_or_corrupt_sha256sums_aborts_online_download_without_extracting() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("bin"))?;
        fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;

        let zip_bytes =
            custom_archive(&[("bin/version.json", br#"{"version":"v0.7.1"}"#.as_slice())])?;

        let no_digest = ReleaseInfo {
            tag: "v0.7.1".into(),
            version: "0.7.1".into(),
            notes: String::new(),
            prerelease: false,
            html_url: None,
            asset_name: Some("Velo-v0.7.1.zip".into()),
            asset_url: Some("https://example.test/release.zip".into()),
            asset_sha256: None,
            asset_parts: vec![],
            checksums_url: None,
            total_bytes: None,
            source: Some("github".into()),
        };
        let client = MockHttp {
            responses: Map::from([
                ("https://example.test/release.zip".into(), Ok(zip_bytes)),
                (
                    "https://example.test/bad-sums.txt".into(),
                    Ok(b"not-a-valid-sha  Velo-v0.7.1.zip\n".to_vec()),
                ),
            ]),
        };
        assert!(download_and_apply_update(root, &no_digest, &client, None).is_err());
        assert_eq!(
            fs::read_to_string(root.join("bin/version.json"))?,
            r#"{"version":"v0.7.0"}"#
        );

        let mut corrupt_sums = no_digest.clone();
        corrupt_sums.checksums_url = Some("https://example.test/bad-sums.txt".into());
        assert!(download_and_apply_update(root, &corrupt_sums, &client, None).is_err());
        assert_eq!(
            fs::read_to_string(root.join("bin/version.json"))?,
            r#"{"version":"v0.7.0"}"#
        );
        Ok(())
    }

    #[test]
    fn zip_slip_traversal_and_absolute_paths_are_rejected() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("install");
        fs::create_dir_all(root.join("bin"))?;
        fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;

        for evil in [
            "../escape.exe",
            "release/../../escape.exe",
            "release\\..\\..\\escape.exe",
            "/etc/passwd",
            "C:\\Windows\\System32\\evil.dll",
        ] {
            let zip_bytes = custom_archive(&[(evil, b"pwn")])?;
            let error = apply_staged_update(&root, &zip_bytes, None);
            assert!(error.is_err(), "expected Zip-Slip rejection for {evil}");
            assert!(!tempdir_result.path().join("escape.exe").exists());
        }
        Ok(())
    }

    #[test]
    fn self_replace_renames_to_old_relaunches_and_rolls_back_on_mid_swap_failure() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("bin"))?;
        let launcher = root.join("velo-launcher.exe");
        fs::write(&launcher, b"old-launcher-exe")?;
        fs::write(root.join("bin/velo.exe"), b"old-engine")?;
        fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;

        let zip_bytes = custom_archive(&[
            ("release/velo-launcher.exe", b"new-launcher-exe"),
            ("release/bin/velo.exe", b"new-engine"),
            (
                "release/bin/version.json",
                br#"{"version":"v0.7.1"}"#.as_slice(),
            ),
        ])?;
        let sha = format!("{:x}", Sha256::digest(&zip_bytes));

        // 1. Mid-swap failure right after velo-launcher.exe -> velo-launcher.exe.old MUST roll back cleanly!
        let mut cursor = Cursor::new(&zip_bytes);
        let fail_resource = apply_staged_update_reader(
            root,
            &mut cursor,
            Some(&sha),
            Some(&launcher),
            None,
            |source, target| {
                if target == launcher
                    && source
                        .file_name()
                        .is_some_and(|value| value == "velo-launcher.exe")
                {
                    return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
                }
                fs::rename(source, target)
            },
            |source, target| fs::rename(source, target),
        );
        assert!(fail_resource.is_err());
        assert!(format!("{:#}", fail_resource.unwrap_err()).contains("rolled back cleanly"));
        assert_eq!(fs::read(&launcher)?, b"old-launcher-exe");
        assert!(!root.join("velo-launcher.exe.old").exists());
        assert!(!root.join(PENDING).exists());
        assert_eq!(fs::read(root.join("bin/velo.exe"))?, b"old-engine");
        assert_eq!(
            fs::read_to_string(root.join("bin/version.json"))?,
            r#"{"version":"v0.7.0"}"#
        );

        // 2. Failure on final `bin/version.json` AFTER launcher swap restores launcher atomically without pre-delete.
        let mut cursor_v = Cursor::new(&zip_bytes);
        let fail_version = apply_staged_update_reader(
            root,
            &mut cursor_v,
            Some(&sha),
            Some(&launcher),
            None,
            |source, target| {
                if target.ends_with("version.json") {
                    return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
                }
                fs::rename(source, target)
            },
            |source, target| fs::rename(source, target),
        );
        assert!(fail_version.is_err());
        assert_eq!(fs::read(&launcher)?, b"old-launcher-exe");
        assert_eq!(fs::read(root.join("bin/velo.exe"))?, b"old-engine");
        assert_eq!(
            fs::read_to_string(root.join("bin/version.json"))?,
            r#"{"version":"v0.7.0"}"#
        );

        // 3. Successful self-replace creates .old backup, installs new launcher + bin/, clears journal, requests restart.
        let mut cursor2 = Cursor::new(&zip_bytes);
        let summary = apply_staged_update_reader(
            root,
            &mut cursor2,
            Some(&sha),
            Some(&launcher),
            None,
            |source, target| fs::rename(source, target),
            |source, target| fs::rename(source, target),
        )?;
        assert!(!root.join(PENDING).exists());
        assert_eq!(summary.files_updated, 3);
        assert!(summary.awaiting_exit);
        assert_eq!(summary.relaunch_exe.as_deref(), Some(launcher.as_path()));
        assert_eq!(fs::read(&launcher)?, b"new-launcher-exe");
        assert_eq!(
            fs::read(root.join("velo-launcher.exe.old"))?,
            b"old-launcher-exe"
        );
        assert_eq!(fs::read(root.join("bin/velo.exe"))?, b"new-engine");
        assert_eq!(
            fs::read_to_string(root.join("bin/version.json"))?,
            r#"{"version":"v0.7.1"}"#
        );

        // 3. Startup cleanup silently removes leftover velo-launcher.exe.old.
        cleanup_old_binaries(root);
        assert!(!root.join("velo-launcher.exe.old").exists());
        assert_eq!(fs::read(&launcher)?, b"new-launcher-exe");
        Ok(())
    }

    #[test]
    fn later_readonly_target_preserves_entire_install() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let files = ["bin/velo.exe", "bin/version.json", "velo-launcher.exe"];
        fs::create_dir(root.join("bin"))?;
        for relative in files {
            fs::write(root.join(relative), b"old")?;
        }
        let latest = root.join(files[2]);
        let initial = latest.metadata()?.permissions();
        let mut readonly = initial.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&latest, readonly)?;
        let result = apply_staged_update(root, &update_archive(&files)?, None);
        fs::set_permissions(latest, initial)?;
        assert!(result.is_err());
        for relative in files {
            assert_eq!(fs::read(root.join(relative))?, b"old");
        }
        Ok(())
    }

    #[test]
    fn interrupted_batch_restores_replaced_files_and_removes_new_files() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let waiting = root.join(PENDING);
        let paths: Vec<PathBuf> = [
            "bin/addon.dll",
            "bin/velo.exe",
            "bin/version.json",
            "velo-launcher.exe",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        fs::create_dir(root.join("bin"))?;
        fs::create_dir_all(waiting.join("files/bin"))?;
        fs::create_dir(waiting.join("before"))?;
        for relative in &paths {
            fs::write(waiting.join("files").join(relative), b"new")?;
            if relative != &paths[0] {
                fs::write(root.join(relative), b"original")?;
            }
        }
        atomic(&waiting.join("plan.json"), &serde_json::to_vec(&paths)?)?;
        let fault = install_files(root, &waiting, &paths, |source, target| {
            if target.ends_with("velo-launcher.exe") {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            fs::rename(source, target)
        });
        assert!(fault.is_err());
        assert_eq!(fs::read(root.join("bin/version.json"))?, b"new");
        assert!(finish_pending(root).is_err());
        assert!(!root.join(&paths[0]).exists());
        for relative in &paths[1..] {
            assert_eq!(fs::read(root.join(relative))?, b"original");
        }
        assert!(!waiting.exists());
        assert!(fs::read_dir(root)?.flatten().any(|item| {
            item.file_name()
                .to_string_lossy()
                .starts_with(".update-failed-")
        }));
        Ok(())
    }

    #[test]
    fn startup_check_yields_only_to_recomplauncher_one() {
        use std::ffi::OsStr;
        assert_eq!(EXTERNAL_UPDATER_VAR, "RECOMPLAUNCHER");
        assert!(!startup_check_allowed(Some(OsStr::new("1"))));
        for another in ["", "0", "true", "11", " 1"] {
            assert!(
                startup_check_allowed(Some(OsStr::new(another))),
                "{another:?}"
            );
        }
        assert!(startup_check_allowed(None));
    }

    #[test]
    fn semver_update_check_and_fallback() -> Result<()> {
        let primary = "https://primary.test/latest";
        let fallback = "https://fallback.test/latest";
        let content = br#"{
            "tag_name": "v0.7.2",
            "body": "Bugfixes and faster prewarm",
            "assets": [
                {"name": "velo-v0.7.2.zip", "browser_download_url": "https://fallback.test/velo-v0.7.2.zip"}
            ]
        }"#;
        let client = MockHttp {
            responses: Map::from([
                (primary.into(), Err("timeout".into())),
                (fallback.into(), Ok(content.to_vec())),
            ]),
        };

        let status = check_for_updates("v0.7.0", primary, Some(fallback), &client)?;
        match status {
            UpdateStatus::UpdateAvailable(update_available) => {
                assert_eq!(update_available.tag, "v0.7.2");
                assert_eq!(update_available.version, "0.7.2");
                assert_eq!(
                    update_available.asset_name.as_deref(),
                    Some("velo-v0.7.2.zip")
                );
            }
            another => panic!("expected UpdateAvailable, got {another:?}"),
        }

        let same = check_for_updates("v0.7.2", fallback, None, &client)?;
        assert_eq!(same, UpdateStatus::UpToDate("0.7.2".into()));

        let newer = check_for_updates("v0.7.3", fallback, None, &client)?;
        assert_eq!(newer, UpdateStatus::UpToDate("0.7.3".into()));
        Ok(())
    }

    #[test]
    fn staged_update_verifies_sha256_and_strictly_preserves_data_and_velo_toml() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("data/1234ABCD/saves"))?;
        fs::create_dir_all(root.join("bin"))?;
        fs::write(root.join("velo.toml"), "[meta]\nprofile = \"ps5-pro\"\n")?;
        fs::write(root.join("data/1234ABCD/saves/slot0.sav"), b"keep-save")?;
        fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;

        let mut zip_buffer = Cursor::new(Vec::new());
        {
            let mut zip_writer = zip::ZipWriter::new(&mut zip_buffer);
            let opts = zip::write::SimpleFileOptions::default();
            zip_writer.start_file("velo-v0.7.2/bin/version.json", opts)?;
            zip_writer.write_all(br#"{"version":"v0.7.2"}"#)?;
            zip_writer.start_file("velo-v0.7.2/velo.toml", opts)?;
            zip_writer.write_all(b"SHOULD NOT OVERWRITE")?;
            zip_writer.start_file("velo-v0.7.2/data/1234ABCD/saves/slot0.sav", opts)?;
            zip_writer.write_all(b"SHOULD NOT OVERWRITE SAVE")?;
            zip_writer.finish()?;
        }
        let zip_bytes = zip_buffer.into_inner();
        let good_sha = format!("{:x}", Sha256::digest(&zip_bytes));

        // Bad SHA-256 must be rejected
        assert!(apply_staged_update(root, &zip_bytes, Some(&"0".repeat(64))).is_err());

        // A crash marker must not block a verified update.
        let marker = velo_settings_core::lock::lock_path(&root.join("velo.toml"));
        fs::write(&marker, b"corrupt")?;
        let summary = apply_staged_update(root, &zip_bytes, Some(&good_sha))?;
        assert!(!marker.exists());
        assert_eq!(summary.files_updated, 1);
        assert_eq!(summary.preserved_paths.len(), 2);
        assert_eq!(
            fs::read_to_string(root.join("bin/version.json"))?,
            r#"{"version":"v0.7.2"}"#
        );
        assert_eq!(
            fs::read_to_string(root.join("velo.toml"))?,
            "[meta]\nprofile = \"ps5-pro\"\n"
        );
        assert_eq!(
            fs::read(root.join("data/1234ABCD/saves/slot0.sav"))?,
            b"keep-save"
        );
        Ok(())
    }

    #[test]
    fn updater_preserves_user_files_dlssnr_saves_mods_vise_and_reshade_paths() {
        for protected in [
            "velo.toml",
            "saves/slot0.sav",
            "data/2053159A/saves/slot0.sav",
            "logs/play.log",
            "cache/pipeline.bin",
            "cache-v071/pipeline.bin",
            "mods/custom.dll",
            "bin/dlssnr/nvngx_dlss.dll",
            "bin/dlssnr/preset.bin",
            "bin/xinput1_4.dll",
            "bin/xinput1_4.dll.off",
            "bin/vise_core.dll",
            "bin/vise.ini",
            "bin/ViceHook.dll",
            "bin/plugins/vise-menu.asi",
            "bin/scripts/sprint.luau",
            "bin/mods/stream/car.ztd",
            "bin/dxgi.dll",
            "bin/d3d12.dll.disabled",
            "bin/ReShade.ini",
            "bin/reshade-presets/custom.ini",
            "bin/hdr-velo.addon64",
            "achievements.json",
            "achievements.txt",
            "achievements-catalog.tsv",
            "achievement-icons/1.png",
            "achievement-sound.wav",
            "data/2053159A/achievements.json",
            "data/2053159A/achievements.txt",
            "data/2053159A/achievements-catalog.tsv",
            "data/2053159A/achievement-icons/14.jpg",
            "data/2053159A/achievements-backup-20261217-120000.json",
            "data/achievement-sound.wav",
            "bin/achievements.json",
        ] {
            assert!(
                is_protected_user_path(Path::new(protected)),
                "must protect {protected}"
            );
        }
        for updatable in [
            "bin/velo.exe",
            "bin/velo-znver5.exe",
            "bin/version.json",
            "bin/SDL3.dll",
            "velo-launcher.exe",
        ] {
            assert!(
                !is_protected_user_path(Path::new(updatable)),
                "must allow updating {updatable}"
            );
        }
    }

    #[test]
    fn running_game_error_maps_to_clear_close_gta_vi_message() {
        let mapped = map_idle_error(anyhow::anyhow!(
            "game already running at this installation since 12345"
        ));
        assert_eq!(
            format!("{mapped:#}"),
            "Close GTA VI before applying the update"
        );
    }

    #[test]
    fn run_cli_check_reports_structured_update_status_without_network() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("bin"))?;
        fs::write(
            root.join("bin/version.json"),
            br#"{"version":"v0.7.0-experimental"}"#,
        )?;

        let payload = br#"[{
            "tag_name": "v0.7.0-experimental.2",
            "draft": false,
            "prerelease": true,
            "html_url": "https://updates.velo.invalid/releases/tag/v0.7.0-experimental.2",
            "body": "- Smoother frame pacing",
            "assets": [
                {"name": "Velo-v0.7.0-experimental.2.zip", "browser_download_url": "https://example.test/exp2.zip"},
                {"name": "SHA256SUMS.txt", "browser_download_url": "https://example.test/sums.txt"}
            ]
        }]"#;
        let client = MockHttp {
            responses: Map::from([(DEFAULT_RELEASE_API.into(), Ok(payload.to_vec()))]),
        };

        let auto_out = run_cli_check(root, None, &client)?;
        assert_eq!(auto_out.status, "update_available");
        assert_eq!(auto_out.channel, "auto");
        assert_eq!(
            auto_out.latest_tag.as_deref(),
            Some("v0.7.0-experimental.2")
        );
        assert!(auto_out.has_checksums);

        let stable_out = run_cli_check(root, Some("stable"), &client)?;
        assert_eq!(stable_out.status, "up_to_date");
        assert_eq!(stable_out.channel, "stable");
        Ok(())
    }

    #[test]
    fn incomplete_rollback_retains_backups_and_reports_incomplete_error() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("bin"))?;
        let launcher = root.join("velo-launcher.exe");
        fs::write(&launcher, b"old-launcher")?;
        fs::write(root.join("bin/velo.exe"), b"old-engine")?;
        fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;

        let zip_bytes = custom_archive(&[
            ("release/velo-launcher.exe", b"new-launcher"),
            ("release/bin/velo.exe", b"new-engine"),
            (
                "release/bin/version.json",
                br#"{"version":"v0.7.1"}"#.as_slice(),
            ),
        ])?;
        let sha = format!("{:x}", Sha256::digest(&zip_bytes));

        // Fail on bin/version.json AND fail rollback restore of velo-launcher.exe:
        // must keep new launcher intact (never pre-deleted), retain `.update-failed-*` with
        // `before/` backups, and report INCOMPLETE rollback (never "rolled back cleanly").
        let mut cursor = Cursor::new(&zip_bytes);
        let error = apply_staged_update_reader(
            root,
            &mut cursor,
            Some(&sha),
            Some(&launcher),
            None,
            |source, target| {
                if target.ends_with("version.json") {
                    return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
                }
                fs::rename(source, target)
            },
            |source, target| {
                if target == launcher {
                    return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
                }
                fs::rename(source, target)
            },
        )
        .unwrap_err();
        let notice = format!("{error:#}");
        assert!(notice.contains("INCOMPLETE"), "{notice}");
        assert!(!notice.contains("rolled back cleanly"), "{notice}");
        // Launcher file must STILL exist (not pre-deleted before restore attempt).
        assert_eq!(fs::read(&launcher)?, b"new-launcher");
        // Engine file rolled back cleanly, version.json stayed at v0.7.0.
        assert_eq!(fs::read(root.join("bin/velo.exe"))?, b"old-engine");
        assert_eq!(
            fs::read_to_string(root.join("bin/version.json"))?,
            r#"{"version":"v0.7.0"}"#
        );
        // Retained `.update-failed-*` directory still holds the intact original backups!
        let retained = fs::read_dir(root)?
            .flatten()
            .map(|item| item.path())
            .find(|item| {
                item.file_name()
                    .is_some_and(|value| value.to_string_lossy().starts_with(".update-failed-"))
            })
            .context("expected retained .update-failed-* backup dir")?;
        assert_eq!(
            fs::read(retained.join("before/velo-launcher.exe"))?,
            b"old-launcher"
        );
        assert_eq!(
            fs::read(retained.join("before/bin/velo.exe"))?,
            b"old-engine"
        );
        Ok(())
    }

    #[test]
    fn crash_between_launcher_renames_recovers_from_on_disk_journal() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let waiting = root.join(PENDING);
        let paths: Vec<PathBuf> = ["bin/velo.exe", "velo-launcher.exe", "bin/version.json"]
            .iter()
            .map(PathBuf::from)
            .collect();
        fs::create_dir_all(root.join("bin"))?;
        fs::create_dir_all(waiting.join("files/bin"))?;
        fs::create_dir_all(waiting.join("before/bin"))?;

        // Simulate crash right after bin/velo.exe swapped and velo-launcher.exe -> .old,
        // BEFORE new velo-launcher.exe or bin/version.json moved in.
        fs::write(root.join("bin/velo.exe"), b"new-engine")?;
        fs::write(root.join("velo-launcher.exe.old"), b"old-launcher")?;
        fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;
        fs::write(waiting.join("before/bin/velo.exe"), b"old-engine")?;
        fs::write(waiting.join("before/velo-launcher.exe"), b"old-launcher")?;
        fs::write(
            waiting.join("before/bin/version.json"),
            br#"{"version":"v0.7.0"}"#,
        )?;
        // staged bin/velo.exe already moved out; staged launcher & version.json still remain
        fs::write(waiting.join("files/velo-launcher.exe"), b"new-launcher")?;
        fs::write(
            waiting.join("files/bin/version.json"),
            br#"{"version":"v0.7.1"}"#.as_slice(),
        )?;
        atomic(&waiting.join("plan.json"), &serde_json::to_vec(&paths)?)?;
        atomic(&waiting.join("applying"), b"1")?;

        assert!(finish_pending(root).is_err());
        assert_eq!(fs::read(root.join("velo-launcher.exe"))?, b"old-launcher");
        assert!(!root.join("velo-launcher.exe.old").exists());
        assert_eq!(fs::read(root.join("bin/velo.exe"))?, b"old-engine");
        assert_eq!(
            fs::read_to_string(root.join("bin/version.json"))?,
            r#"{"version":"v0.7.0"}"#
        );
        Ok(())
    }

    fn make_zip(entries: &[(&str, &[u8])]) -> Result<Vec<u8>> {
        use std::io::Write;
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut zip_writer = zip::ZipWriter::new(&mut buffer);
            let opts = zip::write::SimpleFileOptions::default();
            for (name, raw_bytes) in entries {
                zip_writer.start_file(*name, opts)?;
                zip_writer.write_all(raw_bytes)?;
            }
            zip_writer.finish()?;
        }
        Ok(buffer.into_inner())
    }

    #[test]
    fn mfg_and_bin_mfg_are_protected_during_update() -> Result<()> {
        assert!(is_protected_user_path(Path::new("mfg/unlocker.dll")));
        assert!(is_protected_user_path(Path::new("MFG/config.ini")));
        assert!(is_protected_user_path(Path::new("bin/mfg/nvngx_dlssg.dll")));
        assert!(is_protected_user_path(Path::new("bin/MFG/sl.dlss_g.dll")));
        assert!(!is_protected_user_path(Path::new("bin/velo.exe")));

        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("mfg"))?;
        fs::create_dir_all(root.join("bin/mfg"))?;
        fs::write(root.join("mfg/unlocker.dll"), b"user-root-mfg")?;
        fs::write(root.join("bin/mfg/nvngx_dlssg.dll"), b"user-bin-mfg")?;
        fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;

        let zip_bytes = make_zip(&[
            (
                "Velo-v0.7.1/bin/version.json",
                br#"{"version":"v0.7.1"}"#.as_slice(),
            ),
            ("Velo-v0.7.1/mfg/unlocker.dll", b"WIPED".as_slice()),
            ("Velo-v0.7.1/bin/mfg/nvngx_dlssg.dll", b"WIPED".as_slice()),
        ])?;
        let mut cursor = Cursor::new(zip_bytes);
        let summary = apply_staged_update_reader(
            root,
            &mut cursor,
            None,
            None,
            None,
            replace_staged_file,
            replace_staged_file,
        )?;
        assert_eq!(summary.files_updated, 1);
        assert_eq!(summary.preserved_paths.len(), 2);
        assert_eq!(fs::read(root.join("mfg/unlocker.dll"))?, b"user-root-mfg");
        assert_eq!(
            fs::read(root.join("bin/mfg/nvngx_dlssg.dll"))?,
            b"user-bin-mfg"
        );
        Ok(())
    }

    #[test]
    fn update_creates_velo_backup_and_user_rollback_restores_previous_version_and_velo()
    -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("bin"))?;
        fs::write(root.join("velo-launcher.exe"), b"old-launcher-v070")?;
        fs::write(root.join("bin/velo.exe"), b"old-engine-v070")?;
        fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;
        fs::write(
            root.join("velo.toml"),
            br#"[meta]
profile = "ps5-pro"
"#,
        )?;

        let zip_bytes = make_zip(&[
            (
                "Velo-v0.7.1/velo-launcher.exe",
                b"new-launcher-v071".as_slice(),
            ),
            ("Velo-v0.7.1/bin/velo.exe", b"new-engine-v071".as_slice()),
            (
                "Velo-v0.7.1/bin/added_in_v071.bin",
                b"brand-new-file".as_slice(),
            ),
            (
                "Velo-v0.7.1/bin/version.json",
                br#"{"version":"v0.7.1"}"#.as_slice(),
            ),
        ])?;
        let mut cursor = Cursor::new(zip_bytes);
        let executable = root.join("velo-launcher.exe");
        let summary = apply_staged_update_reader(
            root,
            &mut cursor,
            None,
            Some(&executable),
            None,
            replace_staged_file,
            replace_staged_file,
        )?;
        assert_eq!(summary.files_updated, 4);
        assert!(summary.awaiting_exit);
        assert_eq!(summary.relaunch_exe.as_deref(), Some(executable.as_path()));
        let backup = summary
            .velo_backup_path
            .as_ref()
            .context("expected pre-update velo backup")?;
        assert!(backup.is_file());
        assert_eq!(
            fs::read(backup)?,
            br#"[meta]
profile = "ps5-pro"
"#
        );

        let rb_details = available_rollback(root).context("expected rollback snapshot")?;
        assert_eq!(rb_details.from_version, "v0.7.0");
        assert_eq!(rb_details.to_version, "v0.7.1");
        assert!(rb_details.has_velo_backup);

        // User edits velo.toml after updating, then decides to roll back.
        fs::write(
            root.join("velo.toml"),
            br#"[meta]
profile = "high-end"
"#,
        )?;

        let rb_report =
            rollback_previous_update_with(root, true, Some(&executable), replace_staged_file)?;
        assert!(rb_report.rolled_back);
        assert!(rb_report.awaiting_exit);
        assert_eq!(
            rb_report.relaunch_exe.as_deref(),
            Some(executable.as_path())
        );
        assert_eq!(
            fs::read(root.join("velo-launcher.exe"))?,
            b"old-launcher-v070"
        );
        assert_eq!(
            fs::read(root.join("velo-launcher.exe.old"))?,
            b"new-launcher-v071".as_slice()
        );
        assert_eq!(fs::read(root.join("bin/velo.exe"))?, b"old-engine-v070");
        assert_eq!(
            fs::read(root.join("bin/version.json"))?,
            br#"{"version":"v0.7.0"}"#
        );
        assert!(!root.join("bin/added_in_v071.bin").exists());
        assert_eq!(
            fs::read(root.join("velo.toml"))?,
            br#"[meta]
profile = "ps5-pro"
"#
        );
        assert!(available_rollback(root).is_none());
        Ok(())
    }
}
