use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use crate::registry::{SettingId, setting};
use crate::toml::{VeloDoc, VeloValue, migrate_in_place, parse_tolerant_bool};

macro_rules! tokens {
    ($name:ident, $default:ident, $($variant:ident => $text:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum $name { $($variant),+ }
        impl Default for $name {
            fn default() -> Self { Self::$default }
        }
        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
            pub fn from_token(token: &str) -> Option<Self> {
                match token { $($text => Some(Self::$variant)),+, _ => None }
            }
        }
    };
}

tokens!(Upscaler, Dlss, Off => "off", Dlss => "dlss", Fsr => "fsr", DittoSr => "dittosr", Xess => "xess");
tokens!(FgMultiplier, Off, Off => "off", X2 => "2x", X3 => "3x", X4 => "4x", X5 => "5x", X6 => "6x");
tokens!(LatencyMode, Reflex, Off => "off", Reflex => "reflex", ReflexBoost => "reflex_boost", FrameWarp => "frame_warp");
tokens!(MfgUnlocker, Auto, Auto => "auto", Off => "off", On => "on");
tokens!(DlssNrBuild, Auto, Auto => "auto", Fp8 => "fp8", Fp16 => "fp16");

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FgBackend {
    #[default]
    Auto,
    Off,
    DlssStreamline,
    DlssNgx,
    Fsr,
    Xess,
    Mvfg,
}

impl FgBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
            Self::DlssStreamline => "dlss_streamline",
            Self::DlssNgx => "dlss_ngx",
            Self::Fsr => "fsr",
            Self::Xess => "xess",
            Self::Mvfg => "mvfg",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Off => "Off",
            Self::DlssStreamline => "Streamline (Skodar)",
            Self::DlssNgx => "DLSS NGX",
            Self::Fsr => "FSR",
            Self::Xess => "XeSS",
            Self::Mvfg => "MVFG",
        }
    }

    /// Parses a canonical token. Retired `"skodar"` is silently aliased to
    /// `DlssStreamline` so legacy configs never fail and can never bypass Reflex.
    pub fn from_token(token: &str) -> Option<Self> {
        match token {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            "dlss_streamline" | "skodar" => Some(Self::DlssStreamline),
            "dlss_ngx" => Some(Self::DlssNgx),
            "fsr" => Some(Self::Fsr),
            "xess" => Some(Self::Xess),
            "mvfg" => Some(Self::Mvfg),
            _ => None,
        }
    }

    /// Case-insensitive parser accepting canonical tokens plus legacy aliases
    /// (`skodar`, `streamline`, `sl`, `on`, `ngx`, `native`).
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "streamline" | "sl" | "on" | "skodar" => Some(Self::DlssStreamline),
            "ngx" | "native" => Some(Self::DlssNgx),
            ascii_lowercase => Self::from_token(ascii_lowercase),
        }
    }
}

impl FgMultiplier {
    pub const fn factor(self) -> u8 {
        match self {
            Self::Off => 1,
            Self::X2 => 2,
            Self::X3 => 3,
            Self::X4 => 4,
            Self::X5 => 5,
            Self::X6 => 6,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    #[default]
    Other,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NvidiaArch {
    Blackwell50,
    Ada40,
    Ampere30,
    Turing20,
    Older,
    #[default]
    None,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PipelineIntent {
    pub upscaler: Upscaler,
    pub ray_reconstruction: bool,
    pub fg_backend: FgBackend,
    pub fg_multiplier: FgMultiplier,
    /// On also represents the forced legacy/environment setting.
    pub mfg_unlocker: MfgUnlocker,
    pub latency_mode: LatencyMode,
    pub frame_warp_with_fg: bool,
    pub dlss_nr: bool,
    pub dlss_nr_build: DlssNrBuild,
    pub hdr: bool,
    pub vsync: bool,
    /// A zero cap means automatic/unlimited.
    pub frame_rate: u32,
    /// Environment variable names or canonical keys whose values have already
    /// been substituted by the caller. A name alone conveys no override value.
    pub overridden_keys: BTreeSet<String>,
}

impl Default for PipelineIntent {
    fn default() -> Self {
        Self::from_velo(&VeloDoc::new())
    }
}

impl PipelineIntent {
    /// Read settings and inherited defaults from either current or legacy TOML.
    /// Callers with environment overrides should use [`resolve_pipeline_intent`].
    pub fn from_velo(document: &VeloDoc) -> Self {
        use SettingId::*;
        let mut document = document.clone();
        migrate_in_place(&mut document);
        let value = |identifier| {
            let definition = setting(identifier);
            document
                .get(definition.section, definition.key)
                .and_then(VeloValue::scalar_text)
                .unwrap_or_else(|| definition.default.to_owned())
        };
        let flag = |identifier| parse_tolerant_bool(&value(identifier)).unwrap_or(false);
        Self {
            upscaler: crate::pipeline::Upscaler::from_token(&value(Upscaler)).unwrap_or_default(),
            ray_reconstruction: flag(RayReconstruction),
            fg_backend: crate::pipeline::FgBackend::from_token(&value(FgBackend))
                .unwrap_or_default(),
            fg_multiplier: crate::pipeline::FgMultiplier::from_token(&value(FgMultiplier))
                .unwrap_or_default(),
            mfg_unlocker: crate::pipeline::MfgUnlocker::from_token(&value(MfgUnlocker))
                .unwrap_or_default(),
            latency_mode: crate::pipeline::LatencyMode::from_token(&value(LatencyMode))
                .unwrap_or_default(),
            frame_warp_with_fg: flag(FrameWarpWithFg),
            dlss_nr: flag(DlssNr),
            dlss_nr_build: crate::pipeline::DlssNrBuild::from_token(&value(DlssNrBuild))
                .unwrap_or_default(),
            hdr: flag(Hdr),
            vsync: flag(Vsync),
            frame_rate: value(FrameRate).parse().unwrap_or_default(),
            overridden_keys: BTreeSet::new(),
        }
    }
}

fn env_multiplier_token(value: &str) -> String {
    match value {
        "off" | "false" | "no" | "0" | "1" | "1x" => "off".to_owned(),
        "on" | "true" | "yes" | "2" | "2x" => "2x".to_owned(),
        "3" | "3x" => "3x".to_owned(),
        "4" | "4x" => "4x".to_owned(),
        "5" | "5x" => "5x".to_owned(),
        "6" | "6x" => "6x".to_owned(),
        _ => value.to_owned(),
    }
}

fn env_switched_off(value: &str) -> bool {
    matches!(value, "auto" | "off" | "0" | "false" | "no")
}

fn env_names_another_generator(value: &str) -> bool {
    matches!(
        value,
        "fsr"
            | "mvfg"
            | "dlss"
            | "dlss_ngx"
            | "ngx"
            | "native"
            | "dlss_streamline"
            | "streamline"
            | "sl"
            | "skodar"
            | "on"
            | "off"
            | "0"
            | "false"
            | "no"
    )
}

fn env_warp_enabled(value: &str) -> bool {
    matches!(value, "1" | "2" | "on" | "true" | "yes" | "native" | "ngx")
}

/// Single canonical pipeline intent builder shared by engine and launcher.
///
/// Applies environment / `[overrides]` variables on top of `doc` using one deterministic
/// set of parsing rules (covering `VELO_UPSCALER=0/false`, `VELO_FG_BACKEND=sl/native/skodar`,
/// `VELO_FRAME_GENERATOR`, `VELO_FRAME_GENERATION=1`, `VELO_FRAME_WARP=yes/2`, etc.).
pub fn resolve_pipeline_intent(
    document: &VeloDoc,
    environment_lookup: impl Fn(&str) -> Option<String>,
) -> PipelineIntent {
    use SettingId::*;
    let environment = |name: &str| {
        environment_lookup(name)
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty())
    };
    let mut effective = document.clone();
    migrate_in_place(&mut effective);
    let set = |document: &mut VeloDoc, identifier, value: VeloValue| {
        let definition = setting(identifier);
        document.set(definition.section, definition.key, value);
    };
    let mut overridden = BTreeSet::new();
    let mut mfg_override: Option<crate::pipeline::MfgUnlocker> = None;

    for (identifier, name) in [
        (Upscaler, "VELO_UPSCALER"),
        (Hdr, "VELO_HDR"),
        (Vsync, "VELO_VSYNC"),
        (MfgUnlocker, "VELO_MFG_UNLOCKER"),
        (FrameWarpWithFg, "VELO_FRAME_WARP_WITH_FG"),
        (DlssNr, "VELO_DLSS_NR"),
        (DlssNrBuild, "VELO_DLSS_NR_BUILD"),
        (RayReconstruction, "VELO_DLSS_RR"),
        (FrameRate, "VELO_FRAME_RATE"),
    ] {
        let Some(value) = environment(name) else {
            continue;
        };
        overridden.insert(name.to_owned());
        if identifier == MfgUnlocker {
            mfg_override = match parse_tolerant_bool(&value) {
                Some(true) => Some(crate::pipeline::MfgUnlocker::On),
                Some(false) => Some(crate::pipeline::MfgUnlocker::Off),
                None => crate::pipeline::MfgUnlocker::from_token(&value),
            };
            continue;
        }
        let token = match (identifier, parse_tolerant_bool(&value)) {
            (Upscaler, Some(false)) => "off",
            (Upscaler, _) if matches!(value.as_str(), "dlss-rr" | "dlss_rr") => "dlss",
            _ => value.as_str(),
        };
        set(&mut effective, identifier, token.into());
        if identifier == Upscaler {
            set(
                &mut effective,
                RayReconstruction,
                VeloValue::Bool(matches!(value.as_str(), "dlss-rr" | "dlss_rr")),
            );
        }
    }

    let generator = environment("VELO_FRAME_GENERATOR");
    let backend = environment("VELO_FG_BACKEND");
    let another_generator = generator
        .as_deref()
        .or(backend.as_deref())
        .is_some_and(env_names_another_generator);
    let xess =
        environment("VELO_XESS_FG").filter(|value| !another_generator && !env_switched_off(value));
    if let Some(value) = backend {
        let token = match value.as_str() {
            // These values disable Streamline while MVFG still presents its own frames.
            "off" | "0" | "false" | "no" | "native" | "auto"
                if generator.as_deref() == Some("mvfg") =>
            {
                overridden.insert("VELO_FRAME_GENERATOR".to_owned());
                "mvfg"
            }
            "on" | "streamline" | "sl" | "skodar" => "dlss_streamline",
            "ngx" | "native" => "dlss_ngx",
            "0" | "false" | "no" => "off",
            value => value,
        };
        set(&mut effective, FgBackend, token.into());
        overridden.insert("VELO_FG_BACKEND".to_owned());
    } else if xess.is_some() {
        set(&mut effective, FgBackend, "xess".into());
        overridden.insert("VELO_XESS_FG".to_owned());
    } else if let Some(value) = generator {
        let token = match value.as_str() {
            "dlss" => "auto",
            "skodar" => "dlss_streamline",
            value => value,
        };
        set(&mut effective, FgBackend, token.into());
        overridden.insert("VELO_FRAME_GENERATOR".to_owned());
    }
    if let Some(value) = environment("VELO_FRAME_GENERATION").or(xess) {
        set(
            &mut effective,
            FgMultiplier,
            env_multiplier_token(&value).as_str().into(),
        );
        overridden.insert("VELO_FRAME_GENERATION".to_owned());
    }

    let warp = environment("VELO_FRAME_WARP");
    if warp.as_deref().is_some_and(env_warp_enabled) {
        set(&mut effective, LatencyMode, "frame_warp".into());
        overridden.insert("VELO_FRAME_WARP".to_owned());
    } else if let Some(reflex) = environment("VELO_REFLEX") {
        let token = match reflex.as_str() {
            "on" | "1" | "true" | "yes" | "reflex" => "reflex",
            "boost" | "2" | "reflex_boost" => "reflex_boost",
            "0" | "false" | "off" | "no" => "off",
            "frame_warp" if warp.is_some() => "reflex",
            token => token,
        };
        set(&mut effective, LatencyMode, token.into());
        overridden.insert("VELO_REFLEX".to_owned());
        if warp.is_some() {
            overridden.insert("VELO_FRAME_WARP".to_owned());
        }
    } else if warp.is_some() {
        if effective
            .get("graphics", "latency_mode")
            .and_then(VeloValue::as_str)
            == Some("frame_warp")
        {
            set(
                &mut effective,
                LatencyMode,
                setting(LatencyMode).default.into(),
            );
        }
        overridden.insert("VELO_FRAME_WARP".to_owned());
    }

    let mut intent = PipelineIntent::from_velo(&effective);
    if let Some(mfg) = mfg_override {
        intent.mfg_unlocker = mfg;
    }
    intent.overridden_keys = overridden;
    intent
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SystemCaps {
    pub gpu_vendor: GpuVendor,
    pub nvidia_arch: NvidiaArch,
    pub vram_mib: u32,
    pub hags_enabled: bool,
    pub has_streamline_dll: bool,
    pub has_dlssg_dll: bool,
    pub has_mfg_unlocker_dll: bool,
    pub has_xess_fg_dll: bool,
    pub has_dlss5_fp8: bool,
    pub has_dlss5_fp16: bool,
    pub hdr_capable: bool,
    pub vrr_capable: bool,
    /// Set when the display refresh is known. A 60 fps cap can also limit MFG.
    pub refresh_hz: Option<u32>,
}

/// Pure filesystem DLL probe result for a runtime `bin/` directory.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InstallDllProbe {
    pub has_streamline_interposer: bool,
    pub has_streamline_common: bool,
    pub has_streamline_dlssg: bool,
    pub has_streamline_reflex: bool,
    pub has_streamline_pcl: bool,
    pub has_dlssg_dll: bool,
    pub has_external_mfg_dll: bool,
    pub has_xess_fg_dll: bool,
    pub has_dlss5_fp8: bool,
    pub has_dlss5_fp16_or_standard: bool,
    pub has_external_dlss5_override_dir: bool,
}

const STREAMLINE_REQUIRED_DLLS: [&str; 5] = [
    "sl.interposer.dll",
    "sl.common.dll",
    "sl.dlss_g.dll",
    "sl.reflex.dll",
    "sl.pcl.dll",
];

/// Probes runtime DLL layout under `bin_dir` using the single canonical layout
/// shared by engine and launcher:
/// - Streamline (`bin/streamline`, `bin/dlss`, `VELO_DLSS_PATH`, `bin`) requires all 5 DLLs
///   including `sl.pcl.dll`. Use [`probe_install_dlls_with_overrides`] to also honor
///   `VELO_STREAMLINE_DIR`.
/// - MFG unlocker checks only `bin/mfg/{winmm,MFGUnlocker}.dll` and `bin/MFGUnlocker.dll`
///   (never root-level `mfg/`).
pub fn probe_install_dlls(
    bin_folder: &Path,
    dlss_override_folder: Option<&Path>,
    nr_override_folder: Option<&Path>,
) -> InstallDllProbe {
    probe_install_dlls_with_overrides(bin_folder, None, dlss_override_folder, nr_override_folder)
}

/// Probes runtime DLL layout under `bin_dir` with explicit `VELO_STREAMLINE_DIR`,
/// `VELO_DLSS_PATH`, and `VELO_DLSS_NR_{PATH,DIR}` overrides, matching `slfg::dir_in`
/// and `nvidia::streamline_dir`.
pub fn probe_install_dlls_with_overrides(
    bin_folder: &Path,
    streamline_override_dir: Option<&Path>,
    dlss_override_folder: Option<&Path>,
    nr_override_folder: Option<&Path>,
) -> InstallDllProbe {
    let exists = |relative: &[&str]| {
        relative
            .iter()
            .fold(bin_folder.to_path_buf(), |file_path, piece| {
                file_path.join(piece)
            })
            .is_file()
    };
    let dlss_folder = dlss_override_folder.map(|file_path| {
        if file_path.is_file() {
            file_path.parent().unwrap_or(file_path)
        } else {
            file_path
        }
    });
    let sl_folder = if let Some(folder) = streamline_override_dir {
        Some(folder.to_path_buf())
    } else {
        let mut candidates = vec![bin_folder.join("streamline"), bin_folder.join("dlss")];
        if let Some(folder) = dlss_folder {
            candidates.push(folder.to_path_buf());
        }
        candidates.push(bin_folder.to_path_buf());
        candidates
            .into_iter()
            .find(|folder| folder.join("sl.interposer.dll").is_file())
    };
    let has_sl = |library: &str| {
        sl_folder
            .as_ref()
            .is_some_and(|folder| folder.join(library).is_file())
    };
    let nr_override = nr_override_folder.is_some_and(|folder| {
        if folder.is_file() {
            true
        } else {
            folder.join("nvngx_dlssnr.dll").is_file()
        }
    });
    InstallDllProbe {
        has_streamline_interposer: has_sl(STREAMLINE_REQUIRED_DLLS[0]),
        has_streamline_common: has_sl(STREAMLINE_REQUIRED_DLLS[1]),
        has_streamline_dlssg: has_sl(STREAMLINE_REQUIRED_DLLS[2]),
        has_streamline_reflex: has_sl(STREAMLINE_REQUIRED_DLLS[3]),
        has_streamline_pcl: has_sl(STREAMLINE_REQUIRED_DLLS[4]),
        has_dlssg_dll: exists(&["streamline", "nvngx_dlssg.dll"])
            || exists(&["dlss", "nvngx_dlssg.dll"])
            || exists(&["nvngx_dlssg.dll"])
            || dlss_folder.is_some_and(|folder| folder.join("nvngx_dlssg.dll").is_file()),
        has_external_mfg_dll: exists(&["mfg", "winmm.dll"])
            || exists(&["mfg", "MFGUnlocker.dll"])
            || exists(&["MFGUnlocker.dll"]),
        has_xess_fg_dll: exists(&["xess", "libxess_fg.dll"]) || exists(&["libxess_fg.dll"]),
        has_dlss5_fp8: exists(&["dlssnr", "fp8", "nvngx_dlssnr.dll"]),
        has_dlss5_fp16_or_standard: exists(&["dlssnr", "fp16", "nvngx_dlssnr.dll"])
            || exists(&["dlssnr", "standard", "nvngx_dlssnr.dll"]),
        has_external_dlss5_override_dir: nr_override,
    }
}

/// Canonical raw hardware + OS + DLL probe shared by engine and launcher.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawHardwareProbe {
    /// PCI vendor ID (`0x10DE` NVIDIA, `0x1002` AMD, `0x8086` Intel).
    /// `None` means DXGI/GPU probe failed and fails open to NVIDIA Blackwell.
    pub vendor_id: Option<u32>,
    /// Detected NVIDIA architecture when `vendor_id == Some(0x10DE)`.
    /// Preserves `NvidiaArch::Turing20` (never collapses RTX 20 into Ampere30).
    pub nvidia_arch: Option<NvidiaArch>,
    pub vram_mib: u32,
    pub hags_registry_value: Option<bool>,
    pub is_windows_11_or_newer: bool,
    pub dlls: InstallDllProbe,
    pub hdr_capable: Option<bool>,
    pub vrr_capable: Option<bool>,
    pub refresh_hz: Option<u32>,
}

/// Canonical normalization from [`RawHardwareProbe`] into [`SystemCaps`].
///
/// Resolves all 5 engine-vs-launcher capability divergences:
/// 1. Preserves `NvidiaArch::Turing20` on RTX 20 cards.
/// 2. Fails open to `(GpuVendor::Nvidia, NvidiaArch::Blackwell50)` when `vendor_id` is `None`.
/// 3. Zeroes `nvidia_arch` to `NvidiaArch::None` on non-NVIDIA vendors.
/// 4. Requires all 5 Streamline DLLs (including `sl.pcl.dll`) for `has_streamline_dll`.
/// 5. Uses `bin/mfg/`-only `has_external_mfg_dll` plus built-in Ada40 MFG support.
pub fn normalize_caps(probe: &RawHardwareProbe) -> SystemCaps {
    let (gpu_vendor, nvidia_arch) = match probe.vendor_id {
        Some(0x10DE) => (
            GpuVendor::Nvidia,
            probe.nvidia_arch.unwrap_or(NvidiaArch::Older),
        ),
        Some(0x1002) => (GpuVendor::Amd, NvidiaArch::None),
        Some(0x8086) => (GpuVendor::Intel, NvidiaArch::None),
        Some(_) => (GpuVendor::Other, NvidiaArch::None),
        None => (GpuVendor::Nvidia, NvidiaArch::Blackwell50),
    };
    let this_dlls = probe.dlls;
    let has_streamline_library = this_dlls.has_streamline_interposer
        && this_dlls.has_streamline_common
        && this_dlls.has_streamline_dlssg
        && this_dlls.has_streamline_reflex
        && this_dlls.has_streamline_pcl;
    SystemCaps {
        gpu_vendor,
        nvidia_arch,
        vram_mib: probe.vram_mib,
        hags_enabled: probe
            .hags_registry_value
            .unwrap_or(probe.is_windows_11_or_newer),
        has_streamline_dll: has_streamline_library,
        has_dlssg_dll: this_dlls.has_dlssg_dll,
        has_mfg_unlocker_dll: this_dlls.has_external_mfg_dll
            || (gpu_vendor == GpuVendor::Nvidia && nvidia_arch == NvidiaArch::Ada40),
        has_xess_fg_dll: this_dlls.has_xess_fg_dll,
        has_dlss5_fp8: this_dlls.has_dlss5_fp8 || this_dlls.has_external_dlss5_override_dir,
        has_dlss5_fp16: this_dlls.has_dlss5_fp16_or_standard
            || this_dlls.has_external_dlss5_override_dir,
        hdr_capable: probe.hdr_capable.unwrap_or(true),
        vrr_capable: probe.vrr_capable.unwrap_or(true),
        refresh_hz: probe.refresh_hz,
    }
}

/// Legacy hardware/runtime facts struct kept for transition callers; prefer [`RawHardwareProbe`]
/// + [`normalize_caps`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawSystemFacts {
    pub gpu_vendor: GpuVendor,
    pub nvidia_arch: NvidiaArch,
    pub vram_mib: u32,
    pub hags_registry_value: Option<bool>,
    pub is_windows_11_or_newer: bool,
    pub has_streamline_interposer: bool,
    pub has_streamline_dlssg: bool,
    pub has_dlssg_dll: bool,
    pub has_external_mfg_dll: bool,
    pub has_xess_fg_dll: bool,
    pub has_dlss5_fp8: bool,
    pub has_dlss5_fp16_or_standard: bool,
    /// An explicit override directory containing the NR DLL.
    pub has_external_dlss5_override_dir: bool,
    pub hdr_capable: Option<bool>,
    pub vrr_capable: Option<bool>,
    pub refresh_hz: Option<u32>,
}

pub fn caps_from_facts(known_facts: &RawSystemFacts) -> SystemCaps {
    SystemCaps {
        gpu_vendor: known_facts.gpu_vendor,
        nvidia_arch: known_facts.nvidia_arch,
        vram_mib: known_facts.vram_mib,
        hags_enabled: known_facts
            .hags_registry_value
            .unwrap_or(known_facts.is_windows_11_or_newer),
        has_streamline_dll: known_facts.has_streamline_interposer
            && known_facts.has_streamline_dlssg,
        has_dlssg_dll: known_facts.has_dlssg_dll,
        has_mfg_unlocker_dll: known_facts.has_external_mfg_dll
            || known_facts.nvidia_arch == NvidiaArch::Ada40,
        has_xess_fg_dll: known_facts.has_xess_fg_dll,
        has_dlss5_fp8: known_facts.has_dlss5_fp8 || known_facts.has_external_dlss5_override_dir,
        has_dlss5_fp16: known_facts.has_dlss5_fp16_or_standard
            || known_facts.has_external_dlss5_override_dir,
        hdr_capable: known_facts.hdr_capable.unwrap_or(true),
        vrr_capable: known_facts.vrr_capable.unwrap_or(true),
        refresh_hz: known_facts.refresh_hz,
    }
}

impl SystemCaps {
    fn rtx(&self) -> bool {
        self.gpu_vendor == GpuVendor::Nvidia
            && matches!(
                self.nvidia_arch,
                NvidiaArch::Blackwell50
                    | NvidiaArch::Ada40
                    | NvidiaArch::Ampere30
                    | NvidiaArch::Turing20
            )
    }

    fn native_fg(&self) -> bool {
        self.rtx()
            && matches!(
                self.nvidia_arch,
                NvidiaArch::Blackwell50 | NvidiaArch::Ada40
            )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FixPatch {
    SetUpscaler(Upscaler),
    SetRayReconstruction(bool),
    SetFgBackend(FgBackend),
    SetFgMultiplier(FgMultiplier),
    SetMfgUnlocker(MfgUnlocker),
    SetLatencyMode(LatencyMode),
    SetDlssNr(bool),
    SetHdr(bool),
}

pub fn apply_fix(intent: &mut PipelineIntent, fix: &FixPatch) {
    match *fix {
        FixPatch::SetUpscaler(value) => intent.upscaler = value,
        FixPatch::SetRayReconstruction(value) => intent.ray_reconstruction = value,
        FixPatch::SetFgBackend(value) => intent.fg_backend = value,
        FixPatch::SetFgMultiplier(value) => intent.fg_multiplier = value,
        FixPatch::SetMfgUnlocker(value) => intent.mfg_unlocker = value,
        FixPatch::SetLatencyMode(value) => intent.latency_mode = value,
        FixPatch::SetDlssNr(value) => intent.dlss_nr = value,
        FixPatch::SetHdr(value) => intent.hdr = value,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FeatureStatus {
    Active,
    Off,
    Adjusted {
        reason: String,
    },
    Blocked {
        reason: String,
        fix: Option<FixPatch>,
    },
    OverriddenByEnv {
        env_var: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeatureTruth {
    pub requested: String,
    pub effective: String,
    pub status: FeatureStatus,
}

impl FeatureTruth {
    fn resolved(requested: &str, effective: &str, reason: Option<&str>) -> Self {
        let status = match reason {
            Some(reason) => FeatureStatus::Adjusted {
                reason: reason.into(),
            },
            None if effective == "off" => FeatureStatus::Off,
            None => FeatureStatus::Active,
        };
        Self {
            requested: requested.into(),
            effective: effective.into(),
            status,
        }
    }

    fn blocked(requested: &str, reason: &str, fix: Option<FixPatch>) -> Self {
        Self {
            requested: requested.into(),
            effective: "off".into(),
            status: FeatureStatus::Blocked {
                reason: reason.into(),
                fix,
            },
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffectivePipeline {
    pub upscaler: FeatureTruth,
    pub ray_reconstruction: FeatureTruth,
    pub frame_gen: FeatureTruth,
    pub mfg_unlocker: FeatureTruth,
    pub dlss5_nr: FeatureTruth,
    pub latency: FeatureTruth,
    pub frame_warp: FeatureTruth,
    pub hdr: FeatureTruth,
    pub fg_backend: FgBackend,
    pub fg_multiplier: FgMultiplier,
}

impl EffectivePipeline {
    pub fn format_boot_receipt(&self) -> String {
        let mut receipt = String::from("Settings pipeline\n");
        for (name, truth) in [
            ("Upscaler", &self.upscaler),
            ("Ray Reconstruction", &self.ray_reconstruction),
            ("Frame generation", &self.frame_gen),
            ("MFG Unlocker", &self.mfg_unlocker),
            ("DLSS 5 NR", &self.dlss5_nr),
            ("Latency", &self.latency),
            ("Frame Warp", &self.frame_warp),
            ("HDR", &self.hdr),
        ] {
            let _ = write!(
                receipt,
                "{name}: {} -> {}",
                truth.requested, truth.effective
            );
            match &truth.status {
                FeatureStatus::Blocked { reason, .. } => {
                    let _ = write!(receipt, " (blocked: {reason})");
                }
                FeatureStatus::Adjusted { reason } => {
                    let _ = write!(receipt, " ({reason})");
                }
                FeatureStatus::OverriddenByEnv {
                    env_var: environment_variable,
                } => {
                    let _ = write!(receipt, " (environment: {environment_variable})");
                }
                FeatureStatus::Active | FeatureStatus::Off => {}
            }
            receipt.push('\n');
        }
        receipt
    }
}

const UPSCALER: &[(&str, &str)] = &[("upscaler", "VELO_UPSCALER")];
const RR: &[(&str, &str)] = &[
    ("ray_reconstruction", "VELO_DLSS_RR"),
    ("upscaler", "VELO_UPSCALER"),
];
const FG_BACKEND: &[(&str, &str)] = &[
    ("fg_backend", "VELO_FG_BACKEND"),
    ("frame_generator", "VELO_FRAME_GENERATOR"),
    ("xess_fg", "VELO_XESS_FG"),
];
const FG_MULT: &[(&str, &str)] = &[
    ("fg_multiplier", "VELO_FRAME_GENERATION"),
    ("frame_generation", "VELO_FRAME_GENERATION"),
];
const MFG: &[(&str, &str)] = &[("mfg_unlocker", "VELO_MFG_UNLOCKER")];
const LATENCY: &[(&str, &str)] = &[
    ("latency_mode", "VELO_REFLEX"),
    ("frame_warp", "VELO_FRAME_WARP"),
];
const WARP_WITH_FG: &[(&str, &str)] = &[("frame_warp_with_fg", "VELO_FRAME_WARP_WITH_FG")];
const NR_SWITCH: &[(&str, &str)] = &[("dlss_nr", "VELO_DLSS_NR")];
const NR_BUILD: &[(&str, &str)] = &[("dlss_nr_build", "VELO_DLSS_NR_BUILD")];
const HDR: &[(&str, &str)] = &[("hdr", "VELO_HDR")];

impl PipelineIntent {
    fn overridden(&self, names: &[(&str, &'static str)]) -> Option<&'static str> {
        names.iter().find_map(|(lookup_key, environment)| {
            (self.overridden_keys.contains(*lookup_key)
                || self.overridden_keys.contains(*environment))
            .then_some(*environment)
        })
    }

    fn fix(&self, keys: &[(&str, &'static str)], patch: FixPatch) -> Option<FixPatch> {
        self.overridden(keys).is_none().then_some(patch)
    }

    fn mark_override(&self, truth: &mut FeatureTruth, keys: &[(&str, &'static str)]) {
        if matches!(truth.status, FeatureStatus::Active | FeatureStatus::Off)
            && let Some(variable) = self.overridden(keys)
        {
            truth.status = FeatureStatus::OverriddenByEnv {
                env_var: variable.to_owned(),
            };
        }
    }
}

fn token(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

fn fg_requirements(backend: FgBackend, capabilities: &SystemCaps) -> Option<&'static str> {
    match backend {
        FgBackend::DlssStreamline | FgBackend::DlssNgx if !capabilities.rtx() => Some(
            "Select a frame generator supported by your GPU. This backend requires an NVIDIA RTX GPU",
        ),
        FgBackend::DlssStreamline | FgBackend::DlssNgx if !capabilities.hags_enabled => {
            Some("Enable hardware-accelerated GPU scheduling (HAGS) or turn off frame generation")
        }
        FgBackend::DlssStreamline if !capabilities.has_streamline_dll => {
            Some("Install the Streamline DLLs in bin/streamline or turn off frame generation")
        }
        FgBackend::DlssStreamline | FgBackend::DlssNgx if !capabilities.has_dlssg_dll => {
            Some("Install the DLSS-G DLL (nvngx_dlssg.dll) or turn off frame generation")
        }
        FgBackend::DlssNgx if !capabilities.native_fg() => {
            Some("Select a different backend. Native NGX frame generation requires RTX 40 or 50")
        }
        FgBackend::Xess if !capabilities.has_xess_fg_dll => {
            Some("Install libxess_fg.dll in bin/xess or turn off frame generation")
        }
        _ => None,
    }
}

fn legacy_mfg_available(intent: &PipelineIntent, capabilities: &SystemCaps) -> bool {
    capabilities.has_mfg_unlocker_dll
        && intent.mfg_unlocker != MfgUnlocker::Off
        && intent.latency_mode != LatencyMode::FrameWarp
}

fn auto_backend(intent: &PipelineIntent, capabilities: &SystemCaps) -> FgBackend {
    if intent.upscaler == Upscaler::Xess && capabilities.has_xess_fg_dll {
        return FgBackend::Xess;
    }
    if intent.upscaler == Upscaler::Dlss {
        if fg_requirements(FgBackend::DlssStreamline, capabilities).is_none()
            && (capabilities.native_fg() || legacy_mfg_available(intent, capabilities))
        {
            return FgBackend::DlssStreamline;
        }
        if fg_requirements(FgBackend::DlssNgx, capabilities).is_none() {
            return FgBackend::DlssNgx;
        }
    }
    FgBackend::Fsr
}

struct FrameGeneration {
    backend: FgBackend,
    multiplier: FgMultiplier,
    truth: FeatureTruth,
    unlocker: bool,
}

fn frame_generation(intent: &PipelineIntent, capabilities: &SystemCaps) -> FrameGeneration {
    let requested = intent.fg_multiplier;
    let backend = if intent.fg_backend == FgBackend::Auto {
        auto_backend(intent, capabilities)
    } else {
        intent.fg_backend
    };
    let make_off = |truth| FrameGeneration {
        backend: FgBackend::Off,
        multiplier: FgMultiplier::Off,
        truth,
        unlocker: false,
    };
    if requested == FgMultiplier::Off {
        return make_off(FeatureTruth::resolved("off", "off", None));
    }
    let requested_text = format!("{} {}", intent.fg_backend.as_str(), requested.as_str());
    let disable = || intent.fix(FG_MULT, FixPatch::SetFgMultiplier(FgMultiplier::Off));
    let upscaling = match intent.upscaler {
        Upscaler::Off => false,
        Upscaler::Dlss => capabilities.rtx(),
        _ => true,
    };
    if !upscaling {
        return make_off(FeatureTruth::blocked(
            &requested_text,
            "Frame generation requires an active upscaler (use DLSS + DLAA, FSR, or XeSS for native resolution)",
            disable(),
        ));
    }
    if backend == FgBackend::Off {
        return make_off(FeatureTruth::blocked(
            &requested_text,
            "Frame generation backend is off. Select a backend or turn off the multiplier",
            intent.fix(FG_MULT, FixPatch::SetFgMultiplier(FgMultiplier::Off)),
        ));
    }
    if let Some(reason) = fg_requirements(backend, capabilities) {
        return make_off(FeatureTruth::blocked(&requested_text, reason, disable()));
    }

    let unlocker_floor = match (backend, capabilities.nvidia_arch) {
        (FgBackend::DlssStreamline, NvidiaArch::Ampere30 | NvidiaArch::Turing20) => 2,
        (FgBackend::DlssStreamline, NvidiaArch::Ada40) => 3,
        _ => u8::MAX,
    };
    let has_legacy_mfg = legacy_mfg_available(intent, capabilities);
    if unlocker_floor == 2 && !has_legacy_mfg {
        return make_off(FeatureTruth::blocked(
            &requested_text,
            "Streamline on RTX 20/30 requires the external MFG Unlocker in bin/mfg, enabled with Frame Warp off",
            disable(),
        ));
    }
    let limit_for_pacing = intent.vsync
        && capabilities
            .refresh_hz
            .or_else(|| (intent.frame_rate != 0).then_some(intent.frame_rate))
            .is_some_and(|hz| hz <= 60);
    let mfg_needs_unlocker = requested.factor() >= unlocker_floor;
    if mfg_needs_unlocker
        && !has_legacy_mfg
        && intent.mfg_unlocker == MfgUnlocker::On
        && !limit_for_pacing
    {
        let fix = intent
            .fix(FG_MULT, FixPatch::SetFgMultiplier(FgMultiplier::X2))
            .or_else(disable);
        return make_off(FeatureTruth::blocked(
            &requested_text,
            "Forced MFG needs a compatible unlocker DLL in bin/mfg and Frame Warp off. Use 2x",
            fix,
        ));
    }

    let (multiplier, reason) = if requested.factor() < 3 {
        (requested, None)
    } else if limit_for_pacing {
        (
            FgMultiplier::X2,
            Some("VSync at 60 Hz or below limits frame generation to 2x"),
        )
    } else {
        match backend {
            FgBackend::DlssStreamline if mfg_needs_unlocker && !has_legacy_mfg => (
                FgMultiplier::X2,
                Some("3x and higher need the MFG Unlocker enabled and Frame Warp off on RTX 40"),
            ),
            FgBackend::DlssNgx | FgBackend::Fsr => {
                (FgMultiplier::X2, Some("This backend supports up to 2x"))
            }
            FgBackend::Xess if capabilities.gpu_vendor != GpuVendor::Intel => {
                (FgMultiplier::X2, Some("XeSS 3x and 4x require Intel Arc"))
            }
            FgBackend::Xess if requested.factor() > 4 => (
                FgMultiplier::X4,
                Some("XeSS supports up to 4x on Intel Arc"),
            ),
            _ => (requested, None),
        }
    };
    let unlocker = has_legacy_mfg && multiplier.factor() >= unlocker_floor;
    let effective = format!("{} {}", backend.as_str(), multiplier.as_str());
    FrameGeneration {
        backend,
        multiplier,
        truth: FeatureTruth::resolved(&requested_text, &effective, reason),
        unlocker,
    }
}

fn resolve_nr(intent: &PipelineIntent, capabilities: &SystemCaps, dlss: bool) -> FeatureTruth {
    if !intent.dlss_nr {
        return FeatureTruth::resolved("off", "off", None);
    }
    let requested = intent.dlss_nr_build.as_str();
    let off = || intent.fix(NR_SWITCH, FixPatch::SetDlssNr(false));
    if !capabilities.rtx() {
        return FeatureTruth::blocked(
            requested,
            "Use an NVIDIA RTX GPU or disable DLSS 5 NR",
            off(),
        );
    }
    let blackwell = capabilities.nvidia_arch == NvidiaArch::Blackwell50;
    let (build, reason) = match intent.dlss_nr_build {
        DlssNrBuild::Auto if blackwell && capabilities.has_dlss5_fp8 => ("fp8", None),
        DlssNrBuild::Auto if capabilities.has_dlss5_fp16 && blackwell => {
            ("fp16", Some("Using FP16 because bin/dlssnr/fp8 is missing"))
        }
        DlssNrBuild::Auto if capabilities.has_dlss5_fp16 => ("fp16", None),
        DlssNrBuild::Fp8 if blackwell && capabilities.has_dlss5_fp8 => ("fp8", None),
        DlssNrBuild::Fp8 if !blackwell && capabilities.has_dlss5_fp16 => {
            ("fp16", Some("RTX 20/30/40 requires FP16"))
        }
        DlssNrBuild::Fp16 if capabilities.has_dlss5_fp16 => ("fp16", None),
        DlssNrBuild::Auto if blackwell => {
            return FeatureTruth::blocked(
                requested,
                "Install the model in bin/dlssnr/fp8 or bin/dlssnr/fp16",
                off(),
            );
        }
        DlssNrBuild::Fp8 if blackwell => {
            return FeatureTruth::blocked(
                requested,
                "Install the FP8 model in bin/dlssnr/fp8 or select an installed build",
                off(),
            );
        }
        _ => {
            return FeatureTruth::blocked(
                requested,
                "Install the FP16 model in bin/dlssnr/fp16",
                off(),
            );
        }
    };
    if !dlss {
        let fix = intent
            .fix(UPSCALER, FixPatch::SetUpscaler(Upscaler::Dlss))
            .or_else(off);
        return FeatureTruth::blocked(requested, "Select DLSS upscaling to enable DLSS 5 NR", fix);
    }
    FeatureTruth::resolved(requested, build, reason)
}

/// Resolve settings against an already collected capability snapshot.
pub fn resolve_pipeline(intent: &PipelineIntent, capabilities: &SystemCaps) -> EffectivePipeline {
    let upscale_token = intent.upscaler.as_str();
    let mut upscaler = if intent.upscaler == Upscaler::Dlss && !capabilities.rtx() {
        FeatureTruth::blocked(
            upscale_token,
            "Select FSR or XeSS. DLSS requires an NVIDIA RTX GPU",
            intent.fix(UPSCALER, FixPatch::SetUpscaler(Upscaler::Fsr)),
        )
    } else {
        FeatureTruth::resolved(upscale_token, upscale_token, None)
    };
    let dlss = upscaler.effective == "dlss";
    let mut ray_reconstruction = if intent.ray_reconstruction && !dlss {
        let fix = if capabilities.rtx() {
            intent.fix(UPSCALER, FixPatch::SetUpscaler(Upscaler::Dlss))
        } else {
            None
        }
        .or_else(|| intent.fix(&RR[..1], FixPatch::SetRayReconstruction(false)));
        FeatureTruth::blocked(
            "on",
            "Select DLSS upscaling or turn off Ray Reconstruction",
            fix,
        )
    } else {
        FeatureTruth::resolved(
            token(intent.ray_reconstruction),
            token(intent.ray_reconstruction),
            None,
        )
    };

    let FrameGeneration {
        backend,
        multiplier,
        truth: mut frame_gen,
        unlocker,
    } = frame_generation(intent, capabilities);
    let wants_warp = intent.latency_mode == LatencyMode::FrameWarp;
    let mut mfg_unlocker = if unlocker {
        FeatureTruth::resolved(intent.mfg_unlocker.as_str(), "on", None)
    } else if intent.mfg_unlocker == MfgUnlocker::On {
        FeatureTruth::blocked(
            "on",
            "Use Streamline at 2x or higher on RTX 20/30 or 3x or higher on RTX 40, with the unlocker available and Frame Warp off",
            intent.fix(MFG, FixPatch::SetMfgUnlocker(MfgUnlocker::Off)),
        )
    } else {
        FeatureTruth::resolved("off", "off", None)
    };
    let mut frame_warp = if wants_warp && !capabilities.rtx() {
        FeatureTruth::blocked(
            "on",
            "Frame Warp requires an NVIDIA RTX GPU. Set latency mode to Off on this GPU",
            intent.fix(LATENCY, FixPatch::SetLatencyMode(LatencyMode::Off)),
        )
    } else if wants_warp && backend != FgBackend::Off && !intent.frame_warp_with_fg {
        FeatureTruth::blocked(
            "on",
            "Set the frame generation multiplier to Off or allow Frame Warp with FG",
            intent.fix(FG_MULT, FixPatch::SetFgMultiplier(FgMultiplier::Off)),
        )
    } else {
        FeatureTruth::resolved(token(wants_warp), token(wants_warp), None)
    };

    let latency_token = intent.latency_mode.as_str();
    let reflex_required = matches!(backend, FgBackend::DlssStreamline | FgBackend::DlssNgx);
    let mut latency = if reflex_required
        && !matches!(
            intent.latency_mode,
            LatencyMode::Reflex | LatencyMode::ReflexBoost
        ) {
        FeatureTruth::resolved(
            latency_token,
            "reflex",
            Some("DLSS frame generation requires Reflex"),
        )
    } else if wants_warp && frame_warp.effective == "off" {
        FeatureTruth {
            requested: latency_token.into(),
            ..frame_warp.clone()
        }
    } else if capabilities.gpu_vendor != GpuVendor::Nvidia
        && intent.latency_mode != LatencyMode::Off
    {
        FeatureTruth::blocked(
            latency_token,
            "Reflex requires an NVIDIA GPU. Set latency mode to Off",
            intent.fix(LATENCY, FixPatch::SetLatencyMode(LatencyMode::Off)),
        )
    } else {
        FeatureTruth::resolved(latency_token, latency_token, None)
    };

    let mut dlss5_nr = resolve_nr(intent, capabilities, dlss);
    let mut header = if intent.hdr && !capabilities.hdr_capable {
        FeatureTruth::blocked(
            "on",
            "Select an HDR-capable display or turn off HDR",
            intent.fix(HDR, FixPatch::SetHdr(false)),
        )
    } else {
        FeatureTruth::resolved(token(intent.hdr), token(intent.hdr), None)
    };

    for (truth, keys) in [
        (&mut upscaler, UPSCALER),
        (&mut ray_reconstruction, &RR[..1]),
    ] {
        intent.mark_override(truth, keys);
    }
    intent.mark_override(&mut frame_gen, FG_BACKEND);
    intent.mark_override(&mut frame_gen, FG_MULT);
    intent.mark_override(&mut mfg_unlocker, MFG);
    intent.mark_override(&mut latency, LATENCY);
    intent.mark_override(&mut frame_warp, LATENCY);
    intent.mark_override(&mut frame_warp, WARP_WITH_FG);
    intent.mark_override(&mut dlss5_nr, NR_SWITCH);
    intent.mark_override(&mut dlss5_nr, NR_BUILD);
    intent.mark_override(&mut header, HDR);

    EffectivePipeline {
        upscaler,
        ray_reconstruction,
        frame_gen,
        mfg_unlocker,
        dlss5_nr,
        latency,
        frame_warp,
        hdr: header,
        fg_backend: backend,
        fg_multiplier: multiplier,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_hags_uses_the_windows_default() {
        let mut known_facts = RawSystemFacts::default();
        assert!(!caps_from_facts(&known_facts).hags_enabled);
        known_facts.is_windows_11_or_newer = true;
        assert!(caps_from_facts(&known_facts).hags_enabled);
        known_facts.hags_registry_value = Some(false);
        assert!(!caps_from_facts(&known_facts).hags_enabled);
        known_facts.is_windows_11_or_newer = false;
        known_facts.hags_registry_value = Some(true);
        assert!(caps_from_facts(&known_facts).hags_enabled);
    }

    #[test]
    fn ada_has_builtin_mfg() {
        let mut known_facts = RawSystemFacts {
            gpu_vendor: GpuVendor::Nvidia,
            nvidia_arch: NvidiaArch::Ada40,
            ..RawSystemFacts::default()
        };
        assert!(caps_from_facts(&known_facts).has_mfg_unlocker_dll);
        known_facts.nvidia_arch = NvidiaArch::Ampere30;
        assert!(!caps_from_facts(&known_facts).has_mfg_unlocker_dll);
        known_facts.has_external_mfg_dll = true;
        assert!(caps_from_facts(&known_facts).has_mfg_unlocker_dll);
    }

    #[test]
    fn rtx_20_and_30_need_the_external_unlocker_even_at_2x() {
        let config = VeloDoc::parse("[graphics]\nfg_backend = 'auto'\nfg_multiplier = '2x'\n");
        let mut intent = PipelineIntent::from_velo(&config);
        let mut known_facts = RawSystemFacts {
            gpu_vendor: GpuVendor::Nvidia,
            has_streamline_interposer: true,
            has_streamline_dlssg: true,
            has_dlssg_dll: true,
            has_external_mfg_dll: true,
            hags_registry_value: Some(true),
            ..RawSystemFacts::default()
        };
        for arch in [NvidiaArch::Ampere30, NvidiaArch::Turing20] {
            known_facts.nvidia_arch = arch;
            let effective = resolve_pipeline(&intent, &caps_from_facts(&known_facts));
            assert_eq!(effective.fg_backend, FgBackend::DlssStreamline);
            assert_eq!(effective.fg_multiplier, FgMultiplier::X2);
            assert_eq!(effective.mfg_unlocker.effective, "on");
        }

        known_facts.has_external_mfg_dll = false;
        known_facts.nvidia_arch = NvidiaArch::Ampere30;
        let capabilities = caps_from_facts(&known_facts);
        assert_eq!(
            resolve_pipeline(&intent, &capabilities).fg_backend,
            FgBackend::Fsr
        );
        intent.fg_backend = FgBackend::DlssStreamline;
        let effective = resolve_pipeline(&intent, &capabilities);
        assert_eq!(effective.fg_backend, FgBackend::Off);
        assert!(matches!(
            effective.frame_gen.status,
            FeatureStatus::Blocked { ref reason, .. } if reason.contains("external MFG Unlocker")
        ));
    }

    #[test]
    fn dlss5_standard_folder_counts_as_fp16() {
        let mut known_facts = RawSystemFacts {
            has_dlss5_fp16_or_standard: true,
            ..RawSystemFacts::default()
        };
        let capabilities = caps_from_facts(&known_facts);
        assert!(capabilities.has_dlss5_fp16);
        assert!(!capabilities.has_dlss5_fp8);
        known_facts.has_dlss5_fp16_or_standard = false;
        known_facts.has_external_dlss5_override_dir = true;
        let capabilities = caps_from_facts(&known_facts);
        assert!(capabilities.has_dlss5_fp16);
        assert!(capabilities.has_dlss5_fp8);
    }

    #[test]
    fn streamline_requires_its_interposer_and_dlssg_plugin() {
        let mut known_facts = RawSystemFacts {
            has_streamline_interposer: true,
            has_dlssg_dll: true,
            ..RawSystemFacts::default()
        };
        assert!(!caps_from_facts(&known_facts).has_streamline_dll);
        assert!(caps_from_facts(&known_facts).has_dlssg_dll);
        known_facts.has_streamline_dlssg = true;
        assert!(caps_from_facts(&known_facts).has_streamline_dll);
        known_facts.has_streamline_interposer = false;
        assert!(!caps_from_facts(&known_facts).has_streamline_dll);
    }

    #[test]
    fn unknown_display_caps_fail_open() {
        let known_facts = RawSystemFacts::default();
        let capabilities = caps_from_facts(&known_facts);
        assert!(capabilities.hdr_capable);
        assert!(capabilities.vrr_capable);
        let capabilities = caps_from_facts(&RawSystemFacts {
            hdr_capable: Some(false),
            vrr_capable: Some(false),
            ..known_facts
        });
        assert!(!capabilities.hdr_capable);
        assert!(!capabilities.vrr_capable);
    }
}
