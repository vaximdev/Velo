//! Windows runtime hygiene, preflight health checks (`logs/system.log`),
//! VRAM-aware profile recommendation, and post-crash decoder (`pipelines-in-flight.txt`).

use super::*;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use velo_settings::velo_config::VeloConfig;

pub const MIN_NVIDIA_DRIVER: (u32, u32) = (576, 0);
pub const MIN_NV_HEAP_MIB: u32 = 2048;
pub const MIN_PAGEFILE_MIB: u64 = 24_576; // 24 GB

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HealthSeverity {
    Ok,
    Tip,
    Warning,
    Critical,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthCheck {
    pub id: String,
    pub title: String,
    pub severity: HealthSeverity,
    pub detail: String,
    pub action: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthReport {
    pub checks: Vec<HealthCheck>,
    pub system_log: String,
}

impl HealthReport {
    pub fn issue_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|check| {
                matches!(
                    check.severity,
                    HealthSeverity::Critical | HealthSeverity::Warning
                )
            })
            .count()
    }
}

/// Recommend an initial quality profile based on GPU dedicated VRAM (MiB):
/// - `<= 6656` (6 GB) -> `"low-end"`
/// - `<= 8704` (8 GB) -> `"series-s"`
/// - `<= 12800` (12 GB) -> `"series-x"`
/// - `<= 18432` (16 GB) -> `"ps5-pro"`
/// - `> 18432` (20-24+ GB) -> `"high-end"`
pub fn recommended_profile_for_vram(vram_mib: Option<usize>) -> &'static str {
    match vram_mib {
        Some(this_vram_mib) if this_vram_mib > 0 && this_vram_mib <= 6656 => "low-end",
        Some(this_vram_mib) if this_vram_mib > 0 && this_vram_mib <= 8704 => "series-s",
        Some(this_vram_mib) if this_vram_mib > 0 && this_vram_mib <= 12800 => "series-x",
        Some(this_vram_mib) if this_vram_mib > 0 && this_vram_mib <= 18432 => "ps5-pro",
        Some(this_vram_mib) if this_vram_mib > 18432 => "high-end",
        _ => "series-x",
    }
}

/// Returns `true` if the NVIDIA driver string parses to a version strictly below `576.00`.
pub fn is_nvidia_driver_outdated(driver: &str) -> bool {
    discover::parse_driver_version(driver)
        .is_some_and(|driver_version| driver_version < MIN_NVIDIA_DRIVER)
}

/// Write `HKCU\Software\Microsoft\DirectX\UserGpuPreferences` (`GpuPreference=2;`)
/// for `velo.exe`, `velo-znver5.exe`, and `velo-alderlake.exe` so hybrid laptops
/// always select the high-performance dGPU.
pub fn ensure_gpu_preference(executable_paths: &[PathBuf]) -> Result<usize> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::{
            Win32::System::Registry::*,
            core::{HSTRING, w},
        };
        let mut hkey = HKEY::default();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\DirectX\\UserGpuPreferences"),
                Some(0),
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
        };
        if status.is_err() {
            return Ok(0);
        }
        let value_w: Vec<u16> = "GpuPreference=2;\0".encode_utf16().collect();
        let value_bytes =
            unsafe { std::slice::from_raw_parts(value_w.as_ptr().cast::<u8>(), value_w.len() * 2) };
        let mut stored = 0usize;
        for executable in executable_paths {
            if !executable.is_absolute() {
                continue;
            }
            let name_w: Vec<u16> = executable
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect();
            let name = HSTRING::from_wide(&name_w[..name_w.len() - 1]);
            let r = unsafe { RegSetValueExW(hkey, &name, Some(0), REG_SZ, Some(value_bytes)) };
            if r.is_ok() {
                stored += 1;
            }
        }
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        Ok(stored)
    }
    #[cfg(not(windows))]
    {
        let _ = executable_paths;
        Ok(0)
    }
}

/// Register `velo*.exe` in `HKCU\System\GameConfigStore\Children` so Windows Game Mode
/// and Ryzen 9 X3D dual-CCD core parking treat the game process properly.
pub fn ensure_game_bar_registration(executable_paths: &[PathBuf]) -> Result<usize> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::{
            Win32::System::Registry::*,
            core::{HSTRING, w},
        };
        let mut registered = 0usize;
        for executable in executable_paths {
            let Some(leaf) = executable.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if !executable.is_absolute() {
                continue;
            }
            let subkey = format!(
                "System\\GameConfigStore\\Children\\VeloLauncher-{}",
                leaf.replace('.', "_")
            );
            let mut hkey = HKEY::default();
            let current_state = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(&subkey),
                    Some(0),
                    None,
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut hkey,
                    None,
                )
            };
            if current_state.is_err() {
                continue;
            }
            let executable_w: Vec<u16> = executable
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect();
            let executable_bytes = unsafe {
                std::slice::from_raw_parts(
                    executable_w.as_ptr().cast::<u8>(),
                    executable_w.len() * 2,
                )
            };
            let flag_bits: u32 = 0x11;
            let flags_bytes = flag_bits.to_le_bytes();
            let ok1 = unsafe {
                RegSetValueExW(
                    hkey,
                    w!("MatchedExeFullPath"),
                    Some(0),
                    REG_SZ,
                    Some(executable_bytes),
                )
            }
            .is_ok();
            let ok2 = unsafe {
                RegSetValueExW(hkey, w!("Flags"), Some(0), REG_DWORD, Some(&flags_bytes))
            }
            .is_ok();
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            if ok1 && ok2 {
                registered += 1;
            }
        }
        Ok(registered)
    }
    #[cfg(not(windows))]
    {
        let _ = executable_paths;
        Ok(0)
    }
}

/// Collect all runtime executable paths present under `<root>/bin/` for registry registration.
pub fn runtime_exe_paths(root: &Path) -> Vec<PathBuf> {
    ["velo.exe", "velo-znver5.exe", "velo-alderlake.exe"]
        .into_iter()
        .map(|leaf| root.join("bin").join(leaf))
        .filter(|item| item.is_file())
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RamSmbiosInfo {
    pub memory_type: u8,
    pub configured_mhz: u32,
}

impl RamSmbiosInfo {
    pub fn likely_missing_xmp(&self) -> bool {
        match self.memory_type {
            // DDR4 (0x1A): base JEDEC 2133 MT/s
            0x1A => self.configured_mhz > 0 && self.configured_mhz <= 2133,
            // DDR5 (0x22): base JEDEC 4800 MT/s
            0x22 => self.configured_mhz > 0 && self.configured_mhz <= 4800,
            _ => false,
        }
    }
}

/// Parse SMBIOS raw table data (`RSMB` payload, after 8-byte `RawSMBIOSData` header) for
/// Type 17 Memory Device entries to inspect configured DRAM speed.
pub fn parse_smbios_ram(smbios_table: &[u8]) -> Option<RamSmbiosInfo> {
    let mut i = 0usize;
    let mut best: Option<RamSmbiosInfo> = None;
    while i + 4 <= smbios_table.len() {
        let category = smbios_table[i];
        let length = smbios_table[i + 1] as usize;
        if length < 4 || i + length > smbios_table.len() {
            break;
        }
        if category == 17 && length >= 0x17 {
            let size_field = u16::from_le_bytes([smbios_table[i + 0x0C], smbios_table[i + 0x0D]]);
            if size_field > 0 && size_field != 0xFFFF {
                let mem_type = smbios_table[i + 0x12];
                let speed =
                    u16::from_le_bytes([smbios_table[i + 0x15], smbios_table[i + 0x16]]) as u32;
                let configured = if length >= 0x22 {
                    let c =
                        u16::from_le_bytes([smbios_table[i + 0x20], smbios_table[i + 0x21]]) as u32;
                    if c > 0 && c != 0xFFFF { c } else { speed }
                } else {
                    speed
                };
                if configured > 0 && configured != 0xFFFF {
                    let ram_smbios_details = RamSmbiosInfo {
                        memory_type: mem_type,
                        configured_mhz: configured,
                    };
                    if best.is_none_or(|this_best| {
                        ram_smbios_details.configured_mhz > this_best.configured_mhz
                    }) {
                        best = Some(ram_smbios_details);
                    }
                }
            }
        }
        // Skip string-set terminator (double NUL)
        let mut following = i + length;
        while following + 1 < smbios_table.len() {
            if smbios_table[following] == 0 && smbios_table[following + 1] == 0 {
                following += 2;
                break;
            }
            following += 1;
        }
        if following <= i {
            break;
        }
        i = following;
    }
    best
}

#[cfg(windows)]
fn query_smbios_ram() -> Option<RamSmbiosInfo> {
    use windows::Win32::System::SystemInformation::*;
    const RSMB: FIRMWARE_TABLE_PROVIDER = FIRMWARE_TABLE_PROVIDER(0x52534D42); // 'RSMB'
    unsafe {
        let length = GetSystemFirmwareTable(RSMB, 0, None) as usize;
        if length <= 8 || length > (1 << 20) {
            return None;
        }
        let mut buffer = vec![0u8; length];
        let actual = GetSystemFirmwareTable(RSMB, 0, Some(&mut buffer)) as usize;
        if actual <= 8 {
            return None;
        }
        parse_smbios_ram(&buffer[8..actual])
    }
}

#[cfg(not(windows))]
fn query_smbios_ram() -> Option<RamSmbiosInfo> {
    None
}

/// Rates the Windows commit limit (RAM plus pagefile) against the 24 GB shader compilation needs.
/// A fixed pagefile already written for the system drive turns the warning into a reboot reminder.
pub fn pagefile_check(
    commit_mib: u64,
    ram_mib: u64,
    planned: Option<pagefile::Pagefile>,
) -> HealthCheck {
    let identifier = "system.pagefile".to_owned();
    let gb = |mib: u64| mib as f64 / 1024.0;
    if commit_mib >= MIN_PAGEFILE_MIB {
        return HealthCheck {
            id: identifier,
            title: format!("Commit limit {:.1} GB", gb(commit_mib)),
            severity: HealthSeverity::Ok,
            detail: format!("Total commit limit ({commit_mib} MiB) meets 24 GB recommendation."),
            action: None,
        };
    }
    if let Some(planned) =
        planned.filter(|planned| ram_mib + planned.size.initial_mib >= MIN_PAGEFILE_MIB)
    {
        return HealthCheck {
            id: identifier,
            title: planned.summary(),
            severity: HealthSeverity::Tip,
            detail: format!(
                "The commit limit is still {:.1} GB. After the restart it is at least {:.1} GB, enough for shader compilation.",
                gb(commit_mib),
                gb(ram_mib + planned.size.initial_mib)
            ),
            action: Some("Reboot Windows once".into()),
        };
    }
    HealthCheck {
        id: identifier,
        title: format!("Low commit limit ({:.1} GB)", gb(commit_mib)),
        severity: HealthSeverity::Warning,
        detail: format!(
            "Windows can hand out only RAM + pagefile ({commit_mib} MiB here, the commit limit). Compiling the game's shaders needs about 24 GB of it; below that the game can crash with out-of-memory. Fix pagefile (Admin) sets a 16-32 GB pagefile on the system drive and keeps 8 GB of disk free; reboot once afterwards. Manual opens the Windows performance options."
        ),
        action: Some("Increase Windows pagefile to >= 24 GB".into()),
    }
}

pub fn run_health_checks(
    root: &Path,
    cfg: &VeloConfig,
    hardware: &discover::Hardware,
    nv_heap_mib: Option<u32>,
    game_folder: Option<&Path>,
) -> Result<HealthReport> {
    let mut checks = game_folder.map(game_file_checks).unwrap_or_default();
    let vendor = hardware.vendor_name();
    let fg_on = matches!(
        cfg.graphics.frame_generation.as_str(),
        "2x" | "3x" | "4x" | "5x" | "6x"
    );

    // 1. NVIDIA driver check (< 576.00)
    if vendor == "nvidia" {
        match hardware.driver_version.as_deref() {
            Some(version) if is_nvidia_driver_outdated(version) => {
                checks.push(HealthCheck {
                    id: "driver.nvidia".into(),
                    title: format!("Older NVIDIA driver ({version})"),
                    severity: HealthSeverity::Warning,
                    detail: format!(
                        "NVIDIA driver {version} is older than recommended (576.00+). Updating is recommended if you hit DXGI or DLSS issues."
                    ),
                    action: Some("Update NVIDIA driver to 576.00+".into()),
                });
            }
            Some(version) => {
                checks.push(HealthCheck {
                    id: "driver.nvidia".into(),
                    title: format!("NVIDIA driver {version}"),
                    severity: HealthSeverity::Ok,
                    detail: format!("Driver {version} is supported."),
                    action: None,
                });
            }
            None => {}
        }

        match nv_heap_mib {
            Some(megabytes) if megabytes < MIN_NV_HEAP_MIB => {
                checks.push(HealthCheck {
                    id: "nvidia.shader_heap".into(),
                    title: format!("NVIDIA shader heap too small ({megabytes} MiB)"),
                    severity: HealthSeverity::Warning,
                    detail: format!(
                        "Current NVIDIA shader heap is {megabytes} MiB (< {MIN_NV_HEAP_MIB} MiB). Increase it to prevent 0x887A0005 Device Removed crashes."
                    ),
                    action: Some("Fix NVIDIA shader heap".into()),
                });
            }
            Some(megabytes) => {
                checks.push(HealthCheck {
                    id: "nvidia.shader_heap".into(),
                    title: format!("NVIDIA shader heap {megabytes} MiB"),
                    severity: HealthSeverity::Ok,
                    detail: format!("Shader heap ({megabytes} MiB) is adequate."),
                    action: None,
                });
            }
            None => {}
        }
    }

    // 3. Windows pagefile / commit limit check (< 24 GB)
    if let Some(commit_mib) = hardware.pagefile_mib {
        checks.push(pagefile_check(
            commit_mib,
            hardware.ram_mib,
            pagefile::planned_on_system_drive(),
        ));
    }

    // 4. HAGS check when FG is enabled
    if fg_on && hardware.hags_enabled == Some(false) {
        checks.push(HealthCheck {
            id: "windows.hags".into(),
            title: "Hardware-accelerated GPU scheduling (HAGS) is Off".into(),
            severity: HealthSeverity::Warning,
            detail: "Frame Generation requires Windows Hardware-accelerated GPU scheduling (HAGS) to be enabled.".into(),
            action: Some("Enable HAGS in Windows Graphics Settings".into()),
        });
    }

    // 5. Windows Developer Mode diagnostic perf tip (clank: avoids D3D background-caching CPU overhead)
    if hardware.developer_mode == Some(false) {
        if fg_on {
            checks.push(HealthCheck {
                id: "windows.developer_mode".into(),
                title: "Windows Developer Mode is Off".into(),
                severity: HealthSeverity::Warning,
                detail: "Enable Windows Developer Mode for Frame Generation and to avoid D3D12 background-caching CPU overhead.".into(),
                action: Some("Open Windows Developer Settings".into()),
            });
        } else {
            checks.push(HealthCheck {
                id: "windows.developer_mode".into(),
                title: "Perf tip: Enable Windows Developer Mode".into(),
                severity: HealthSeverity::Tip,
                detail: "Enabling Windows Developer Mode avoids D3D12 background-caching CPU overhead (non-blocking).".into(),
                action: Some("Open Windows Developer Settings".into()),
            });
        }
    }

    // 6. RAM XMP / EXPO SMBIOS speed check
    let ram_details = query_smbios_ram();
    if let Some(ram) = ram_details
        && ram.likely_missing_xmp()
    {
        checks.push(HealthCheck {
            id: "system.ram_xmp".into(),
            title: format!("RAM running at base JEDEC speed ({} MT/s)", ram.configured_mhz),
            severity: HealthSeverity::Warning,
            detail: "Memory appears to be running at stock JEDEC speed without XMP/EXPO enabled, which reduces CPU frame times.".into(),
            action: Some("Enable XMP/EXPO in BIOS".into()),
        });
    }

    // 8. Windows Power Saver plan
    if hardware.power_saver_active == Some(true) {
        checks.push(HealthCheck {
            id: "windows.power_plan".into(),
            title: "Windows Power Plan is set to Power Saver".into(),
            severity: HealthSeverity::Warning,
            detail: "Power Saver throttles CPU boost clocks and increases frame-time stutter. Switch to Balanced or High Performance.".into(),
            action: Some("Open Windows Power Settings".into()),
        });
    }

    // Build logs/system.log
    let on_off = |value: Option<bool>| {
        value.map_or(
            "unknown",
            |this_value| if this_value { "on" } else { "off" },
        )
    };
    let mut log = String::new();
    log.push_str(&format!(
        "gpu={}\nvendor={}\narch={}\nvram_mib={}\ndriver={}\nram_mib={}\npagefile_mib={}\nhags={}\ndev_mode={}\nrecommended_profile={}\nvbs={}\nhvci={}\npower_saver={}\n",
        hardware.gpu.as_deref().unwrap_or("unknown"),
        vendor,
        hardware.arch_name(),
        hardware.dedicated_mib.unwrap_or(0),
        hardware.driver_version.as_deref().unwrap_or("unknown"),
        hardware.ram_mib,
        hardware.pagefile_mib.unwrap_or(0),
        on_off(hardware.hags_enabled),
        on_off(hardware.developer_mode),
        recommended_profile_for_vram(hardware.dedicated_mib),
        on_off(hardware.vbs_enabled),
        on_off(hardware.hvci_enabled),
        on_off(hardware.power_saver_active),
    ));
    if let Some(ram) = ram_details {
        log.push_str(&format!(
            "smbios_ram_type=0x{:02X} configured_mhz={}\n",
            ram.memory_type, ram.configured_mhz
        ));
    }
    for this_monitor in &hardware.monitors {
        log.push_str(&format!(
            "monitor[{}]={} {}x{}@{}Hz primary={} hdr={}\n",
            this_monitor.index,
            this_monitor.device,
            this_monitor.width,
            this_monitor.height,
            this_monitor.refresh,
            this_monitor.primary,
            this_monitor
                .hdr_capable
                .map_or("unknown", |header| if header { "true" } else { "false" }),
        ));
    }
    for this_check in &checks {
        log.push_str(&format!(
            "check[{}] {:?}: {}\n",
            this_check.id, this_check.severity, this_check.title
        ));
    }

    let logs_folder = inside(root, Path::new("logs"))?;
    fs::create_dir_all(&logs_folder)?;
    atomic(&logs_folder.join("system.log"), log.as_bytes())?;

    Ok(HealthReport {
        checks,
        system_log: log,
    })
}

fn game_file_checks(dir: &Path) -> Vec<HealthCheck> {
    let files = discover::game_files(dir);
    let mut checks = Vec::new();
    if !files.missing.is_empty() {
        let names = files.missing.join(", ");
        checks.push(HealthCheck {
            id: "game.files".into(),
            title: format!("Game folder is missing {names}"),
            severity: HealthSeverity::Critical,
            detail: format!(
                "{} has no {names}. The game closes a few seconds after it starts without them.",
                dir.display()
            ),
            action: Some("Verify or reinstall the game files".into()),
        });
    }
    if files.ttpf_bytes != Some(discover::TTPF_BYTES) {
        let located = files.ttpf_bytes.map_or_else(
            || "missing".to_string(),
            |raw_bytes| format!("{raw_bytes} bytes"),
        );
        checks.push(HealthCheck {
            id: "game.build".into(),
            title: "Unsupported game build".into(),
            severity: HealthSeverity::Warning,
            detail: format!(
                "{} is {located}; the supported build has {} bytes.",
                discover::TTPF,
                discover::TTPF_BYTES
            ),
            action: Some("Install the supported game build".into()),
        });
    }
    if !files.appdata {
        checks.push(HealthCheck {
            id: "game.appdata".into(),
            title: format!("Game folder is missing {}", discover::APPDATA_RPF),
            severity: HealthSeverity::Warning,
            detail: format!("{} has no {}.", dir.display(), discover::APPDATA_RPF),
            action: Some("Verify or reinstall the game files".into()),
        });
    }
    if checks.is_empty() {
        checks.push(HealthCheck {
            id: "game.files".into(),
            title: "Game files present".into(),
            severity: HealthSeverity::Ok,
            detail: format!("{} holds every file the game needs.", dir.display()),
            action: None,
        });
    }
    checks
}

// ---------------------------------------------------------------------------
// Crash Decoder & 1-Click Remediation API
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CrashAction {
    CleanLaunchMods,
    SkipFaultingShaders(Vec<String>),
    SwitchToV3Cpu,
    FixNvidiaHeap,
    ClearShaderCache,
    CreateBugReport,
    RestoreLastSettings,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashDiagnosis {
    pub exit_code: u32,
    pub code_hex: String,
    pub title: String,
    pub summary: String,
    pub faulting_pipelines: Vec<String>,
    #[serde(default)]
    pub mods_active: bool,
    pub actions: Vec<CrashAction>,
}

/// Parse 16-hex shader pipeline hashes from `logs/pipelines-in-flight.txt`.
pub fn parse_pipelines_in_flight(contents: &str) -> Vec<String> {
    static HEX16: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)\b(?:0x)?([0-9a-f]{16})\b").unwrap());
    let mut hashes = Vec::new();
    for limit in HEX16.captures_iter(contents) {
        let ascii_lowercase = limit[1].to_ascii_lowercase();
        if !hashes.contains(&ascii_lowercase) {
            hashes.push(ascii_lowercase);
        }
    }
    hashes
}

/// Decode a non-zero game exit code and inspect `logs/pipelines-in-flight.txt`
/// to produce an actionable recovery card for Stage 2 UI.
pub fn decode_crash(exit_code: i32, root: &Path) -> CrashDiagnosis {
    let code = exit_code as u32;
    let code_hex = format!("0x{code:08X}");

    let faulting_pipelines = inside(root, Path::new("logs/pipelines-in-flight.txt"))
        .ok()
        .and_then(|value| read(&value, 256 << 10).ok())
        .map(|item| parse_pipelines_in_flight(&String::from_utf8_lossy(&item)))
        .unwrap_or_default();

    let (title, summary, mut actions) = match code {
        0x887A0005 | 0x887A0006 => (
            "GPU Device Removed / Hung (DXGI)".to_string(),
            format!(
                "The GPU driver reset or timed out. Check your NVIDIA shader heap (>= {MIN_NV_HEAP_MIB} MiB) and GPU driver (>= {}.{:02}), or clear the shader cache.",
                MIN_NVIDIA_DRIVER.0, MIN_NVIDIA_DRIVER.1
            ),
            vec![
                CrashAction::FixNvidiaHeap,
                CrashAction::ClearShaderCache,
                CrashAction::CreateBugReport,
            ],
        ),
        0xC0000409 => (
            "Stack Buffer Overrun (0xC0000409)".to_string(),
            "The runtime exited with STATUS_STACK_BUFFER_OVERRUN. This is often caused by conflicting overlays, outdated drivers, or a corrupted shader cache.".to_string(),
            vec![
                CrashAction::ClearShaderCache,
                CrashAction::RestoreLastSettings,
                CrashAction::CreateBugReport,
            ],
        ),
        0xC000001D => (
            "CPU Instruction Set Mismatch (0xC000001D)".to_string(),
            "An illegal CPU instruction was encountered (commonly launching bin\\velo-znver5.exe directly on an Intel or non-Zen 5 CPU). Launch through velo-launcher.exe or switch to the universal x86-64-v3 binary (bin\\velo.exe).".to_string(),
            vec![CrashAction::SwitchToV3Cpu, CrashAction::CreateBugReport],
        ),
        0x4E4F4350 => (
            "Unsupported CPU (NOCP / Missing AVX2+FMA)".to_string(),
            "This CPU does not advertise required x86-64-v3 (AVX2/FMA) features needed by the runtime.".to_string(),
            vec![CrashAction::CreateBugReport],
        ),
        0xC0000005 => (
            "Access Violation (0xC0000005)".to_string(),
            "The game crashed with a memory access violation. Try clearing the shader cache or restoring your last working settings.".to_string(),
            vec![
                CrashAction::ClearShaderCache,
                CrashAction::RestoreLastSettings,
                CrashAction::CreateBugReport,
            ],
        ),
        _ => (
            format!("Game exited unexpectedly ({code_hex})"),
            "The game closed with a non-zero exit code. Review logs or create a problem report.".to_string(),
            vec![
                CrashAction::ClearShaderCache,
                CrashAction::RestoreLastSettings,
                CrashAction::CreateBugReport,
            ],
        ),
    };

    if !faulting_pipelines.is_empty() {
        actions.insert(
            0,
            CrashAction::SkipFaultingShaders(faulting_pipelines.clone()),
        );
    }

    let mods_active = inside(root, Path::new("logs/session.json"))
        .ok()
        .and_then(|value| read(&value, 65536).ok())
        .and_then(|value| serde_json::from_slice::<serde_json::Value>(&value).ok())
        .is_some_and(|value| {
            value["mods_active"].as_bool().unwrap_or(false)
                && !value["clean_launch"].as_bool().unwrap_or(false)
        });

    let mut summary = summary;
    if mods_active {
        actions.insert(0, CrashAction::CleanLaunchMods);
        summary.push_str(
            " Mods or VISE were active during this session — try Relaunch Without Mods to rule out a mod crash.",
        );
    }

    CrashDiagnosis {
        exit_code: code,
        code_hex,
        title,
        summary,
        faulting_pipelines,
        mods_active,
        actions,
    }
}

/// 1-click remediation: append faulting pipeline hashes into `velo.toml` `[overrides]`
/// `VELO_SKIP_PIPELINES` without clobbering existing entries.
pub fn apply_skip_pipelines(root: &Path, hashes: &[String]) -> Result<Vec<String>> {
    let mut config = store::load_velo(root)?;
    let mut merged: Vec<String> = config
        .overrides
        .get("VELO_SKIP_PIPELINES")
        .map(|item| {
            item.split(',')
                .map(|this_item| this_item.trim().to_ascii_lowercase())
                .filter(|this_item| !this_item.is_empty())
                .collect()
        })
        .unwrap_or_default();
    for hashe in hashes {
        let norm = hashe.trim().to_ascii_lowercase();
        if !norm.is_empty() && !merged.contains(&norm) {
            merged.push(norm);
        }
    }
    if !merged.is_empty() {
        config
            .overrides
            .insert("VELO_SKIP_PIPELINES".into(), merged.join(","));
        store::save_velo(root, &config, "Skipped faulting shader pipeline(s)")?;
    }
    Ok(merged)
}

/// 1-click remediation: force universal `x86-64-v3` binary (`velo.exe`) in `velo.toml` `[overrides]`.
pub fn apply_force_v3(root: &Path) -> Result<()> {
    let mut config = store::load_velo(root)?;
    config
        .overrides
        .insert("VELO_CPU_VARIANT".into(), "x86-64-v3".into());
    store::save_velo(root, &config, "Forced x86-64-v3 CPU binary")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_game_dir(root: &Path) -> Result<PathBuf> {
        let folder = root.join("Game");
        fs::create_dir_all(folder.join("data/ttdb/graphics"))?;
        for name in [
            "bink2scarlett.DLL",
            "libHttpClient.GDK.dll",
            "XboxBvhBuilder.dll",
            "amd_fidelityfx_loader_xbox.dll",
            "MicrosoftGame.config",
            "game.exe",
        ] {
            fs::write(folder.join(name), [])?;
        }
        fs::File::create(folder.join(discover::TTPF))?.set_len(discover::TTPF_BYTES)?;
        fs::write(folder.join(discover::APPDATA_RPF), [])?;
        Ok(folder)
    }

    fn game_checks(folder: &Path) -> Result<Vec<HealthCheck>> {
        let tempdir_result = tempfile::tempdir()?;
        let hardware = discover::Hardware::default();
        let summary = run_health_checks(
            tempdir_result.path(),
            &VeloConfig::default(),
            &hardware,
            None,
            Some(folder),
        )?;
        Ok(summary
            .checks
            .into_iter()
            .filter(|check| check.id.starts_with("game."))
            .collect())
    }

    fn issues(checks: &[HealthCheck]) -> Vec<(&str, HealthSeverity)> {
        checks
            .iter()
            .filter(|check| check.severity != HealthSeverity::Ok)
            .map(|check| (check.id.as_str(), check.severity))
            .collect()
    }

    #[test]
    fn a_complete_game_folder_has_no_issues_whatever_the_name_case() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let checks = game_checks(&valid_game_dir(tempdir_result.path())?)?;
        assert_eq!(issues(&checks), []);
        assert_eq!(checks.len(), 1);
        assert_eq!(
            (checks[0].id.as_str(), checks[0].severity),
            ("game.files", HealthSeverity::Ok)
        );
        Ok(())
    }

    #[test]
    fn missing_gdk_files_are_critical_and_named() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let folder = valid_game_dir(tempdir_result.path())?;
        fs::remove_file(folder.join("XboxBvhBuilder.dll"))?;
        fs::remove_file(folder.join("MicrosoftGame.config"))?;
        fs::remove_file(folder.join("amd_fidelityfx_loader_xbox.dll"))?;
        fs::create_dir(folder.join("amd_fidelityfx_loader_xbox.dll"))?;
        let checks = game_checks(&folder)?;
        assert_eq!(issues(&checks), [("game.files", HealthSeverity::Critical)]);
        assert_eq!(
            checks[0].title,
            "Game folder is missing XboxBvhBuilder.dll, amd_fidelityfx_loader_xbox.dll, MicrosoftGame.Config"
        );
        for present in ["Bink2Scarlett.dll", "libHttpClient.GDK.dll"] {
            assert!(!checks[0].detail.contains(present), "{present}");
        }
        Ok(())
    }

    #[test]
    fn a_ttpf_of_another_size_or_none_warns_about_the_build() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let folder = valid_game_dir(tempdir_result.path())?;
        let ttpf = folder.join(discover::TTPF);
        for length in [discover::TTPF_BYTES - 1, discover::TTPF_BYTES + 4096, 0] {
            fs::File::options()
                .write(true)
                .open(&ttpf)?
                .set_len(length)?;
            let checks = game_checks(&folder)?;
            assert_eq!(
                issues(&checks),
                [("game.build", HealthSeverity::Warning)],
                "{length}"
            );
            assert!(
                checks[0].detail.contains(&format!("is {length} bytes")),
                "{length}"
            );
        }
        fs::remove_file(&ttpf)?;
        let checks = game_checks(&folder)?;
        assert_eq!(issues(&checks), [("game.build", HealthSeverity::Warning)]);
        assert!(checks[0].detail.contains("is missing"));
        Ok(())
    }

    #[test]
    fn a_missing_appdata0_rpf_warns_without_blocking() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let folder = valid_game_dir(tempdir_result.path())?;
        fs::remove_file(folder.join(discover::APPDATA_RPF))?;
        let checks = game_checks(&folder)?;
        assert_eq!(issues(&checks), [("game.appdata", HealthSeverity::Warning)]);
        assert_eq!(checks[0].title, "Game folder is missing appdata0.rpf");
        Ok(())
    }

    #[test]
    fn vram_auto_preset_thresholds() {
        assert_eq!(recommended_profile_for_vram(Some(6144)), "low-end");
        assert_eq!(recommended_profile_for_vram(Some(6656)), "low-end");
        assert_eq!(recommended_profile_for_vram(Some(8192)), "series-s");
        assert_eq!(recommended_profile_for_vram(Some(8704)), "series-s");
        assert_eq!(recommended_profile_for_vram(Some(12288)), "series-x");
        assert_eq!(recommended_profile_for_vram(Some(16384)), "ps5-pro");
        assert_eq!(recommended_profile_for_vram(Some(24576)), "high-end");
        assert_eq!(recommended_profile_for_vram(None), "series-x");
    }

    #[test]
    fn vbs_and_memory_integrity_stay_out_of_the_health_checklist_and_in_the_system_log()
    -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let quiet = run_health_checks(
            tempdir_result.path(),
            &VeloConfig::default(),
            &discover::Hardware::default(),
            None,
            None,
        )?;
        for (hvci, vbs, logged) in [
            (Some(true), Some(true), ["vbs=on", "hvci=on"]),
            (Some(true), None, ["vbs=unknown", "hvci=on"]),
            (Some(false), Some(true), ["vbs=on", "hvci=off"]),
            (Some(false), Some(false), ["vbs=off", "hvci=off"]),
        ] {
            let hardware = discover::Hardware {
                hvci_enabled: hvci,
                vbs_enabled: vbs,
                ..Default::default()
            };
            let summary = run_health_checks(
                tempdir_result.path(),
                &VeloConfig::default(),
                &hardware,
                None,
                None,
            )?;
            assert_eq!(summary.checks, quiet.checks, "hvci={hvci:?} vbs={vbs:?}");
            assert_eq!(summary.issue_count(), quiet.issue_count());
            for check in &summary.checks {
                let displayed = format!(
                    "{} {} {} {}",
                    check.id,
                    check.title,
                    check.detail,
                    check.action.as_deref().unwrap_or_default()
                )
                .to_ascii_lowercase();
                for data_word in [
                    "vbs",
                    "hvci",
                    "memory integrity",
                    "virtualization",
                    "core isolation",
                ] {
                    assert!(!displayed.contains(data_word), "{displayed}");
                }
            }
            for text_line in logged {
                assert!(
                    summary.system_log.contains(text_line),
                    "{}",
                    summary.system_log
                );
            }
        }
        Ok(())
    }

    #[test]
    fn optional_tips_do_not_count_as_health_issues() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let quiet = discover::Hardware::default();
        let baseline = run_health_checks(
            tempdir_result.path(),
            &VeloConfig::default(),
            &quiet,
            None,
            None,
        )?
        .issue_count();
        let saver = discover::Hardware {
            power_saver_active: Some(true),
            ..Default::default()
        };
        assert_eq!(
            run_health_checks(
                tempdir_result.path(),
                &VeloConfig::default(),
                &saver,
                None,
                None
            )?
            .issue_count(),
            baseline + 1
        );
        let total = |check: HealthCheck| {
            HealthReport {
                checks: vec![check],
                system_log: String::new(),
            }
            .issue_count()
        };
        let planned = pagefile::plan('C', 16_384, 500_000).ok();
        assert_eq!(total(pagefile_check(16_384, 16_384, None)), 1);
        assert_eq!(total(pagefile_check(16_384, 16_384, planned)), 0);
        assert_eq!(total(pagefile_check(32_768, 16_384, None)), 0);
        Ok(())
    }

    #[test]
    fn pagefile_check_warns_explains_and_turns_into_a_reboot_reminder_once_fixed() {
        let low = pagefile_check(18_432, 16_384, None);
        assert_eq!(low.id, "system.pagefile");
        assert_eq!(low.severity, HealthSeverity::Warning);
        assert_eq!(low.title, "Low commit limit (18.0 GB)");
        for piece in [
            "RAM + pagefile (18432 MiB here, the commit limit)",
            "shaders needs about 24 GB",
            "crash with out-of-memory",
            "Fix pagefile (Admin) sets a 16-32 GB pagefile on the system drive",
            "reboot once",
        ] {
            assert!(low.detail.contains(piece), "{}", low.detail);
        }

        let planned = pagefile::plan('C', 16_384, 500_000).ok();
        let waiting = pagefile_check(18_432, 16_384, planned);
        assert_eq!(waiting.id, "system.pagefile");
        assert_eq!(waiting.severity, HealthSeverity::Tip);
        assert_eq!(
            waiting.title,
            "Pagefile set to 16-32 GB on C: — reboot Windows once to apply"
        );
        assert_eq!(
            waiting.detail,
            "The commit limit is still 18.0 GB. After the restart it is at least 32.0 GB, enough for shader compilation."
        );

        let too_small = pagefile::configured(
            &["C:\\pagefile.sys 2048 4096".encode_utf16().collect()],
            'C',
        );
        assert!(too_small.is_some());
        assert_eq!(
            pagefile_check(18_432, 16_384, too_small).severity,
            HealthSeverity::Warning
        );
        assert_eq!(
            pagefile_check(18_432, 0, planned).severity,
            HealthSeverity::Warning
        );

        let fine = pagefile_check(24_576, 16_384, planned);
        assert_eq!(fine.severity, HealthSeverity::Ok);
        assert_eq!(fine.title, "Commit limit 24.0 GB");
    }

    #[test]
    fn health_checks_flag_every_real_problem_on_a_misconfigured_rig() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let mut config = VeloConfig::default();
        config.graphics.frame_generation = "2x".into();
        let hardware = discover::Hardware {
            vendor: Some(0x10de),
            gpu: Some("NVIDIA GeForce RTX 4080".into()),
            dedicated_mib: Some(16384),
            driver_version: Some("572.42".into()),
            ram_mib: 32768,
            pagefile_mib: Some(16384),
            hags_enabled: Some(false),
            developer_mode: Some(false),
            ..Default::default()
        };
        let summary = run_health_checks(root, &config, &hardware, Some(512), None)?;
        assert!(
            summary
                .checks
                .iter()
                .any(|check| check.id == "driver.nvidia"
                    && check.severity == HealthSeverity::Warning)
        );
        assert!(
            summary
                .checks
                .iter()
                .any(|check| check.id == "nvidia.shader_heap"
                    && check.severity == HealthSeverity::Warning)
        );
        assert!(summary.checks.iter().any(
            |check| check.id == "system.pagefile" && check.severity == HealthSeverity::Warning
        ));
        assert!(
            summary.checks.iter().any(
                |check| check.id == "windows.hags" && check.severity == HealthSeverity::Warning
            )
        );
        assert!(
            summary
                .checks
                .iter()
                .any(|check| check.id == "windows.developer_mode"
                    && check.severity == HealthSeverity::Warning
                    && check.detail.contains("D3D12 background-caching"))
        );
        assert!(root.join("logs/system.log").is_file());

        // Without FG, Developer Mode off surfaces a non-blocking Tip explaining D3D caching overhead
        let mut config_no_fg = VeloConfig::default();
        config_no_fg.graphics.frame_generation = "off".into();
        let tip_report = run_health_checks(root, &config_no_fg, &hardware, Some(2048), None)?;
        assert!(
            tip_report
                .checks
                .iter()
                .any(|check| check.id == "windows.developer_mode"
                    && check.severity == HealthSeverity::Tip
                    && check.detail.contains("D3D12 background-caching"))
        );
        let mut hw_device_on = hardware.clone();
        hw_device_on.developer_mode = Some(true);
        let clean_report = run_health_checks(root, &config_no_fg, &hw_device_on, Some(2048), None)?;
        assert!(
            !clean_report
                .checks
                .iter()
                .any(|check| check.id == "windows.developer_mode")
        );
        Ok(())
    }

    #[test]
    fn shader_heap_below_2048_mib_warns_and_2048_is_adequate() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let hardware = discover::Hardware {
            vendor: Some(0x10de),
            dedicated_mib: Some(8192),
            ..Default::default()
        };
        assert_eq!(
            nv_heap::target(hardware.vendor, hardware.dedicated_mib),
            Some(MIN_NV_HEAP_MIB)
        );
        let heap_check = |mib: u32| -> Result<HealthCheck> {
            run_health_checks(root, &VeloConfig::default(), &hardware, Some(mib), None)?
                .checks
                .into_iter()
                .find(|this_check| this_check.id == "nvidia.shader_heap")
                .context("shader heap check")
        };
        for too_small in [512, 1024, 2047] {
            let check = heap_check(too_small)?;
            assert_eq!(check.severity, HealthSeverity::Warning, "{too_small}");
            assert!(check.detail.contains("(< 2048 MiB)"), "{}", check.detail);
            assert_eq!(check.action.as_deref(), Some("Fix NVIDIA shader heap"));
        }
        for adequate in [2048, 4096] {
            let check = heap_check(adequate)?;
            assert_eq!(check.severity, HealthSeverity::Ok, "{adequate}");
            assert_eq!(check.action, None, "{adequate}");
        }
        let dxgi = decode_crash(0x887A0005u32 as i32, root);
        assert!(
            dxgi.summary.contains("shader heap (>= 2048 MiB)"),
            "{}",
            dxgi.summary
        );
        Ok(())
    }

    #[test]
    fn crash_decoder_handles_all_codes_and_pipelines_in_flight() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("logs"))?;
        fs::write(
            root.join("logs/pipelines-in-flight.txt"),
            "slot 0: 0x0ae87df57872cddb (PS)\nslot 1: A9F81CB27F8ACF70\n",
        )?;

        let dxgi = decode_crash(0x887A0005u32 as i32, root);
        assert_eq!(dxgi.code_hex, "0x887A0005");
        assert_eq!(
            dxgi.faulting_pipelines,
            vec!["0ae87df57872cddb", "a9f81cb27f8acf70"]
        );
        assert!(matches!(
            dxgi.actions[0],
            CrashAction::SkipFaultingShaders(_)
        ));
        assert!(dxgi.actions.contains(&CrashAction::FixNvidiaHeap));

        let stack = decode_crash(0xC0000409u32 as i32, root);
        assert!(stack.title.contains("Stack Buffer Overrun"));

        let isa = decode_crash(0xC000001Du32 as i32, root);
        assert!(isa.actions.contains(&CrashAction::SwitchToV3Cpu));

        // 1-click remediations persist cleanly into velo.toml
        apply_skip_pipelines(root, &dxgi.faulting_pipelines)?;
        apply_force_v3(root)?;
        let stored = store::load_velo(root)?;
        assert_eq!(
            stored.overrides["VELO_SKIP_PIPELINES"],
            "0ae87df57872cddb,a9f81cb27f8acf70"
        );
        assert_eq!(stored.overrides["VELO_CPU_VARIANT"], "x86-64-v3");
        Ok(())
    }

    #[test]
    fn smbios_type17_ram_speed_parsing() {
        // Minimal valid SMBIOS Type 17 record (len=0x22) for DDR5 @ 4800 MT/s
        let mut record = vec![0u8; 0x24];
        record[0] = 17;
        record[1] = 0x22;
        record[0x0C..0x0E].copy_from_slice(&16384u16.to_le_bytes()); // 16 GB stick
        record[0x12] = 0x22; // DDR5
        record[0x15..0x17].copy_from_slice(&4800u16.to_le_bytes());
        record[0x20..0x22].copy_from_slice(&4800u16.to_le_bytes());
        // double NUL terminator already at 0x22, 0x23
        let smbios_ram = parse_smbios_ram(&record).unwrap();
        assert_eq!(smbios_ram.configured_mhz, 4800);
        assert!(smbios_ram.likely_missing_xmp());
    }

    #[test]
    fn crash_decoder_recommends_clean_launch_when_mods_active() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("logs"))?;
        fs::write(
            root.join("logs/session.json"),
            r#"{"mods_active":true,"clean_launch":false,"exit_code":-1073741819}"#,
        )?;
        let diagnostics = decode_crash(0xC0000005u32 as i32, root);
        assert!(diagnostics.mods_active);
        assert_eq!(diagnostics.actions[0], CrashAction::CleanLaunchMods);
        assert!(diagnostics.summary.contains("Relaunch Without Mods"));
        Ok(())
    }
    #[test]
    fn device_removed_crash_hint_uses_min_nvidia_driver_floor() {
        let folder = tempfile::tempdir().unwrap();
        let diagnostics = decode_crash(0x887A0005_u32 as i32, folder.path());
        assert!(
            diagnostics.summary.contains("576.00"),
            "expected MIN_NVIDIA_DRIVER (576.00) in summary: {}",
            diagnostics.summary
        );
        assert!(
            !diagnostics.summary.contains("621.01"),
            "stale 621.01 floor must not appear in summary: {}",
            diagnostics.summary
        );
    }
}
