//! Experimental DLSS 5 neural rendering over DLSS's upscaled picture, off unless `VELO_DLSS_NR` opts in.
//! A missing `nvngx_dlssnr.dll`, an unsupported GPU or an old driver turns it off for the run with a warning.

use crate::barriers;
use crate::cardzones;
use crate::dlss;
use crate::draw::State;
use crate::host;
use crate::host::Host;
use crate::hostmem;
use crate::hostmem::Pool;
use crate::mfg;
use crate::mfg::Arch;
use crate::residency;
use crate::residency::Priority;
use std::env;
use std::ffi::CString;
use std::ffi::OsString;
use std::ffi::c_void;
use std::mem;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use crate::barriers::{
    ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE, LAYOUT_COMMON,
    LAYOUT_UNORDERED_ACCESS,
};
use crate::dlss::{Map, Ngx, Params, result_text, succeeded};
use crate::host::HostList;

const FIRST: [u32; 6] = [0; 6];
const DLL_NAME: &str = "nvngx_dlssnr.dll";
const LATEWARP_FEATURE_ID: u32 = 15;

#[derive(Clone, Debug, PartialEq)]
struct Settings {
    intensity: f32,
    structure: f32,
    tone: f32,
    skin: f32,
    model: i32,
    preset: u32,
    auto_mask: bool,
    build: String,
    build_named: bool,
    feature: Option<u32>,
}

fn parse_enabled(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

fn parse_preset(value: Option<&str>) -> u32 {
    match value
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "a" | "1" => 1,
        "" | "b" | "2" | "default" => 2,
        _ => 2,
    }
}

fn parse_model(value: Option<&str>) -> i32 {
    match value
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "0" | "a" => 0,
        "1" | "b" => 1,
        "2" | "c" => 2,
        ascii_lowercase => ascii_lowercase.parse::<i32>().unwrap_or(2).clamp(0, 2),
    }
}

fn parse_auto_mask(value: Option<&str>) -> bool {
    match value
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "0" | "off" | "false" | "no" => false,
        "1" | "on" | "true" | "yes" | "" => true,
        other => !matches!(other.parse::<i32>(), Ok(0)),
    }
}

#[doc(hidden)]
pub fn resolve_build(value: Option<&str>, arch: Arch) -> String {
    match value
        .map(|this_value| this_value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("fp16") => "fp16".to_owned(),
        Some("fp8") => "fp8".to_owned(),
        Some("standard" | "std") => "standard".to_owned(),
        None | Some("" | "auto" | "default") => match arch {
            Arch::Ada | Arch::AmpereTuring => "fp16".to_owned(),
            Arch::Blackwell | Arch::Other => "standard".to_owned(),
        },
        Some(_) => "standard".to_owned(),
    }
}

fn parse_build(value: Option<&str>) -> String {
    resolve_build(value, mfg::arch())
}

fn build_named(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|this_value| {
        !this_value.is_empty()
            && !this_value.eq_ignore_ascii_case("auto")
            && !this_value.eq_ignore_ascii_case("default")
    })
}

fn build_folders(build: &str, named: bool, blackwell: bool) -> Vec<&str> {
    if build == "fp8" {
        vec!["fp8", "standard"]
    } else if named || blackwell {
        vec![build]
    } else if build == "fp16" {
        vec!["fp16", "standard"]
    } else {
        vec![build, "fp16"]
    }
}

fn number<T: std::str::FromStr>(name: &str, default: T) -> T {
    env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(default)
}

fn settings() -> Option<&'static Settings> {
    static S: OnceLock<Option<Settings>> = OnceLock::new();
    S.get_or_init(|| {
        if !parse_enabled(env::var("VELO_DLSS_NR").ok().as_deref()) {
            return None;
        }
        let preset_raw = env::var("VELO_DLSS_NR_PRESET")
            .ok()
            .filter(|item| !item.trim().is_empty())
            .or_else(|| env::var("VELO_DLSS_NR_NETWORK").ok());
        let s = Settings {
            intensity: number("VELO_DLSS_NR_INTENSITY", 0.09f32).clamp(0.0, 1.0),
            structure: number("VELO_DLSS_NR_STRUCTURE", 0.26f32).clamp(0.0, 1.0),
            tone: number("VELO_DLSS_NR_TONE", 0.16f32).clamp(0.0, 1.0),
            skin: number("VELO_DLSS_NR_SKIN", 0.18f32).clamp(0.0, 1.0),
            model: parse_model(env::var("VELO_DLSS_NR_MODEL").ok().as_deref()),
            preset: parse_preset(preset_raw.as_deref()),
            auto_mask: parse_auto_mask(env::var("VELO_DLSS_NR_AUTOMASK").ok().as_deref()),
            build: parse_build(env::var("VELO_DLSS_NR_BUILD").ok().as_deref()),
            build_named: build_named(env::var("VELO_DLSS_NR_BUILD").ok().as_deref()),
            feature: env::var("VELO_DLSS_NR_FEATURE").ok().and_then(|value| value.trim().parse().ok()),
        };
        tracing::info!(
            intensity = s.intensity,
            structure = s.structure,
            tone = s.tone,
            skin = s.skin,
            model = s.model,
            preset = if s.preset == 1 { "A" } else { "B" },
            auto_mask = s.auto_mask,
            build = %s.build,
            "DLSS 5 neural rendering (experimental): enabled (VELO_DLSS_NR); initialized on first DLSS frame"
        );
        Some(s)
    })
    .as_ref()
}

/// Whether DLSS 5 neural rendering was requested at startup.
#[inline]
pub fn wanted() -> bool {
    settings().is_some()
}

fn find_dll_dir(
    explicit: Option<&Path>,
    dlss_path: Option<&Path>,
    executable_folder: Option<&Path>,
    builds: &[&str],
) -> Option<PathBuf> {
    let mut folders: Vec<PathBuf> = Vec::new();
    if let Some(this_explicit) =
        explicit.filter(|this_explicit| !this_explicit.as_os_str().is_empty())
    {
        if this_explicit
            .file_name()
            .is_some_and(|value| value.eq_ignore_ascii_case(DLL_NAME))
        {
            if let Some(parent) = this_explicit.parent() {
                folders.push(parent.to_path_buf());
            }
        } else {
            folders.push(this_explicit.to_path_buf());
        }
    }
    if let Some(folder) = executable_folder {
        for build in builds {
            folders.push(folder.join("dlssnr").join(build));
        }
        folders.push(folder.join("dlssnr"));
        folders.push(folder.join("dlss-nr-compat"));
        if let Some(root) = folder.parent() {
            for build in builds {
                folders.push(root.join("dlssnr").join(build));
            }
            folders.push(root.join("dlssnr"));
        }
    }
    if let Some(this_dlss_path) =
        dlss_path.filter(|this_dlss_path| !this_dlss_path.as_os_str().is_empty())
    {
        folders.push(this_dlss_path.to_path_buf());
    }
    if let Some(folder) = executable_folder {
        folders.push(folder.join("dlss"));
        folders.push(folder.to_path_buf());
    }
    folders
        .into_iter()
        .find(|folder| folder.join(DLL_NAME).is_file())
}

fn probed_builds(settings: &Settings) -> Vec<&str> {
    let blackwell = host::host().is_some_and(Host::is_nvidia_blackwell)
        || matches!(crate::mfg::arch(), crate::mfg::Arch::Blackwell);
    build_folders(&settings.build, settings.build_named, blackwell)
}

fn explicit_dir(file_path: Option<OsString>, folder: Option<OsString>) -> Option<PathBuf> {
    [file_path, folder]
        .into_iter()
        .flatten()
        .find(|item| !item.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn ngx_dir() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    let settings_result = settings()?;
    DIR.get_or_init(|| {
        let explicit = explicit_dir(
            env::var_os("VELO_DLSS_NR_PATH"),
            env::var_os("VELO_DLSS_NR_DIR"),
        );
        let dlss_path = env::var("VELO_DLSS_PATH").ok().map(PathBuf::from);
        let executable_folder = env::current_exe()
            .ok()
            .and_then(|value| value.parent().map(Path::to_path_buf));
        let located = find_dll_dir(
            explicit.as_deref(),
            dlss_path.as_deref(),
            executable_folder.as_deref(),
            &probed_builds(settings_result),
        );
        if let Some(dir) = &located {
            tracing::info!(dir = %dir.display(), "DLSS 5 neural rendering: model folder");
        }
        located
    })
    .as_ref()
}

fn feature_candidates(located: u32, explicit: Option<u32>, latewarp_available: bool) -> Vec<u32> {
    if located != 0 {
        return vec![located];
    }
    if let Some(this_explicit) = explicit {
        return vec![this_explicit];
    }
    // NVSDK_NGX_Feature_Reserved18 (18) is DLSS 5 Neural Rendering; probe it first.
    if latewarp_available {
        vec![18, 14, 16, 17]
    } else {
        vec![18, 14, 16, 17, LATEWARP_FEATURE_ID]
    }
}

static LIVE: [AtomicU32; 6] = [const { AtomicU32::new(UNSET) }; 6];
const UNSET: u32 = u32::MAX;

/// Updates a live DLSS 5 parameter (`field`: 0 intensity, 1 structure, 2 tone, 3 characters, 4 look, 5 auto mask).
pub fn ask(field: u8, value: Option<f64>) {
    let Some(slot) = LIVE.get(usize::from(field)) else {
        return;
    };
    let map_result = value
        .map(|this_value| this_value as f32)
        .filter(|item| item.is_finite());
    slot.store(map_result.map_or(UNSET, f32::to_bits), Relaxed);
}

fn live(field: usize, begin: f32) -> f32 {
    match LIVE[field].load(Relaxed) {
        UNSET => begin,
        bit_pattern => f32::from_bits(bit_pattern),
    }
}

pub(crate) fn on() -> bool {
    settings().is_some() && GIVEN_UP.get().is_none()
}

static GIVEN_UP: OnceLock<String> = OnceLock::new();

fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::warn!("DLSS 5 neural rendering: off for this run: {why}");
    }
}

static FEATURE: AtomicU32 = AtomicU32::new(0);
static RUNS: AtomicU64 = AtomicU64::new(0);

struct Feature {
    handle: usize,
    params: usize,
    output: [u32; 2],
}

impl Drop for Feature {
    fn drop(&mut self) {
        let Some(ngx) = dlss::ngx() else {
            return;
        };
        let _held = dlss::lock();
        // SAFETY: handle and params came from NGX and no in-flight list references them.
        unsafe {
            (ngx.release)(self.handle as *mut c_void);
            (ngx.destroy)(self.params as *mut Params);
        }
    }
}

static MADE: Mutex<Option<Arc<Feature>>> = Mutex::new(None);
static COPY: Mutex<Option<ID3D12Resource>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Capabilities {
    available: Option<i32>,
    needs_newer_driver: Option<i32>,
    init_result: Option<i32>,
    latewarp_available: bool,
}

fn query_capabilities(ngx: &Ngx) -> Capabilities {
    let mut capabilities = ptr::null_mut();
    // SAFETY: NGX capability export writes the allocated parameter map pointer.
    if !succeeded(unsafe { (ngx.capability)(&mut capabilities) }) || capabilities.is_null() {
        return Capabilities::default();
    }
    let map = Map {
        params: capabilities,
        layout: ngx.layout,
    };
    let info = Capabilities {
        available: map.get_i32(c"DLSSNR.Available"),
        needs_newer_driver: map.get_i32(c"DLSSNR.NeedsUpdatedDriver"),
        init_result: map.get_i32(c"DLSSNR.FeatureInitResult"),
        latewarp_available: map
            .get_i32(c"Latewarp.Available")
            .is_some_and(|i32| i32 != 0),
    };
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        let init_hex = info
            .init_result
            .map(|this_initial_result| result_text(this_initial_result as u32));
        tracing::info!(
            available = ?info.available,
            needs_newer_driver = ?info.needs_newer_driver,
            init_result = ?info.init_result,
            init_result_text = ?init_hex,
            model_dir = ?ngx_dir().map(|p| p.display().to_string()),
            latewarp_available = info.latewarp_available,
            "DLSS 5 neural rendering: NGX capability report"
        );
    }
    // SAFETY: capability map owned by caller.
    unsafe { (ngx.destroy)(capabilities) };
    info
}

fn capability_block_reason(capabilities: Capabilities, explicit_feature: bool) -> Option<String> {
    if capabilities
        .needs_newer_driver
        .is_some_and(|this_needs_newer_driver| this_needs_newer_driver != 0)
    {
        return Some("NVIDIA driver update required for DLSS 5 neural rendering".to_owned());
    }
    if capabilities.available == Some(0) {
        const NGX_FEATURE_NOT_FOUND: i32 = 0xBAD0_0004u32 as i32;
        let detail = capabilities.init_result.map_or_else(
            || "none".to_owned(),
            |code| format!("{code} / {}", result_text(code as u32)),
        );
        let hint = if capabilities.init_result == Some(NGX_FEATURE_NOT_FOUND) {
            r" — NGX did not load nvngx_dlssnr.dll (verify a signed NVIDIA Blackwell nvngx_dlssnr.dll is in bin\dlssnr\ or bin\dlssnr\standard\; unsigned community openNR builds are rejected by signed NGX)"
        } else {
            ""
        };
        return Some(format!(
            "NGX reports DLSS 5 neural rendering unavailable on this GPU/driver (init_result={detail}{hint})"
        ));
    }
    if capabilities.available.is_none() && !explicit_feature {
        return Some(
            "NGX does not report DLSS 5 neural rendering support on this GPU/driver (VELO_DLSS_NR_FEATURE names a feature to try)"
                .to_owned(),
        );
    }
    None
}

fn make(ngx: &Ngx, settings: &Settings, list: *mut c_void, output: [u32; 2]) -> Option<Feature> {
    let capabilities = query_capabilities(ngx);
    if let Some(reason) = capability_block_reason(capabilities, settings.feature.is_some()) {
        give_up(reason);
        return None;
    }
    let tries = feature_candidates(
        FEATURE.load(Relaxed),
        settings.feature,
        capabilities.latewarp_available,
    );
    let mut latest = 0;
    for feature in tries {
        let mut parameters = ptr::null_mut();
        // SAFETY: NGX parameter map allocation under NGX lock.
        let result = unsafe { (ngx.allocate)(&mut parameters) };
        if !succeeded(result) || parameters.is_null() {
            give_up(format!(
                "NGX parameter map allocation failed ({})",
                result_text(result)
            ));
            return None;
        }
        let mapping = Map {
            params: parameters,
            layout: ngx.layout,
        };
        mapping.set_u32(c"CreationNodeMask", 1);
        mapping.set_u32(c"VisibilityNodeMask", 1);
        mapping.set_u32(c"Width", output[0]);
        mapping.set_u32(c"Height", output[1]);
        mapping.set_u32(c"DLSSNR.Width", output[0]);
        mapping.set_u32(c"DLSSNR.Height", output[1]);
        mapping.set_i32(c"DLSSNR.Hint.Render.Preset", settings.preset as i32);
        mapping.set_i32(c"FreeMemOnReleaseFeature", 1);
        let mut raw_handle = ptr::null_mut();
        // SAFETY: open host list, valid parameter map, and out pointer under NGX lock.
        let result = unsafe { (ngx.create)(list, feature as i32, parameters, &mut raw_handle) };
        if succeeded(result) && !raw_handle.is_null() {
            if FEATURE.swap(feature, Relaxed) != feature {
                tracing::info!(
                    feature,
                    output = format_args!("{}x{}", output[0], output[1]),
                    "DLSS 5 neural rendering: feature created"
                );
            }
            return Some(Feature {
                handle: raw_handle as usize,
                params: parameters as usize,
                output,
            });
        }
        latest = result;
        // SAFETY: parameter map from `allocate`.
        unsafe { (ngx.destroy)(parameters) };
    }
    give_up(format!(
        "NGX refused DLSS-NR feature creation (last {}); check GPU/driver support and {DLL_NAME} build ({})",
        result_text(latest),
        settings.build
    ));
    None
}

fn copy_for(device: &ID3D12Device, descriptor: &D3D12_RESOURCE_DESC) -> Option<ID3D12Resource> {
    let mut slot = COPY.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(this_slot) = slot.as_ref() {
        // SAFETY: live D3D12 resource.
        let d = unsafe { this_slot.GetDesc() };
        if (d.Width, d.Height, d.Format) == (descriptor.Width, descriptor.Height, descriptor.Format)
        {
            return Some(this_slot.clone());
        }
    }
    let made_descriptor = D3D12_RESOURCE_DESC {
        MipLevels: 1,
        Alignment: 0,
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..*descriptor
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut created: Option<ID3D12Resource> = None;
    // SAFETY: plain committed texture creation in COMMON state.
    let result = unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &made_descriptor,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut created,
        )
    };
    let created = match (result, created) {
        (Ok(()), Some(t)) => t,
        (result, _) => {
            give_up(format!(
                "color copy allocation failed ({}x{}: {result:?})",
                descriptor.Width, descriptor.Height
            ));
            return None;
        }
    };
    hostmem::committed(Pool::Sharpen, &heap, &created);
    residency::set_resource(device, &created, Priority::Critical);
    *slot = Some(created.clone());
    Some(created)
}

pub(crate) struct Frame {
    pub output: *mut c_void,
    pub depth: *mut c_void,
    pub vectors: *mut c_void,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    pub jitter: [f32; 2],
    pub reset: bool,
    pub depth_inverted: bool,
}

pub(crate) fn record(host_list: &HostList, current_state: &mut State, ngx: &Ngx, frame: &Frame) {
    let Some(s) = settings() else { return };
    if GIVEN_UP.get().is_some() {
        return;
    }
    if ngx_dir().is_none() {
        give_up(format!(
            "{DLL_NAME} not found (expected in VELO_DLSS_NR_PATH, VELO_DLSS_NR_DIR, bin\\dlssnr\\{}, bin\\dlssnr, VELO_DLSS_PATH or bin\\dlss)",
            probed_builds(s).join(", bin\\dlssnr\\")
        ));
        return;
    }
    if frame.output.is_null()
        || frame.depth.is_null()
        || frame.vectors.is_null()
        || frame.render[0] == 0
        || frame.render[1] == 0
    {
        return;
    }
    let Some(host) = host::host() else {
        return;
    };
    // SAFETY: device health query.
    if unsafe { host.device.GetDeviceRemovedReason() }.is_err() {
        return;
    }
    // SAFETY: host texture of the title's output, alive through this call.
    let Some(output) = (unsafe { ID3D12Resource::from_raw_borrowed(&frame.output) }) else {
        return;
    };
    // SAFETY: live D3D12 resource.
    let descriptor = unsafe { output.GetDesc() };
    let size = [descriptor.Width as u32, descriptor.Height];
    if size[0] == 0 || size[1] == 0 {
        return;
    }
    let raw_value = host_list.list.as_raw();
    let cached = MADE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .filter(|made| made.output == size)
        .cloned();
    let feature = if let Some(this_cached) = cached {
        this_cached
    } else {
        let created = {
            let _held = dlss::lock();
            host_list.foreign(|| make(ngx, s, raw_value, size))
        };
        current_state.after_foreign(host_list);
        let Some(created) = created else { return };
        let created = Arc::new(created);
        let previous = MADE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .replace(created.clone());
        if let Some(previous) = previous {
            host_list.hold(Box::new(previous));
        }
        created
    };
    let Some(duplicate) = copy_for(&host.device, &descriptor) else {
        return;
    };
    let location = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed pointer not released by D3D12_TEXTURE_COPY_LOCATION.
        pResource: unsafe { mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    let [output_there, output_back] =
        barriers::around(output, FIRST, LAYOUT_UNORDERED_ACCESS, ACCESS_COPY_SOURCE);
    let [copy_there, copy_back] =
        barriers::around(&duplicate, FIRST, LAYOUT_COMMON, ACCESS_COPY_DEST);
    let [read_there, read_back] =
        barriers::around(&duplicate, FIRST, LAYOUT_COMMON, ACCESS_SHADER_RESOURCE);
    cardzones::own(host_list, "layer: DLSS 5 neural rendering");
    let this_list = &host_list.list;
    // SAFETY: open command list; output and copy remain live until list execution finishes.
    unsafe {
        barriers::record_textures(this_list, &[output_there, copy_there]);
        this_list.CopyTextureRegion(&location(&duplicate), 0, 0, 0, &location(output), None);
        barriers::record_textures(this_list, &[output_back, copy_back]);
        barriers::record_textures(this_list, &[read_there]);
    }
    let mapping = Map {
        params: feature.params as *mut Params,
        layout: ngx.layout,
    };
    let result = {
        let _held = dlss::lock();
        mapping.set_resource(c"DLSSNR.Color", duplicate.as_raw());
        mapping.set_resource(c"DLSSNR.Output", frame.output);
        mapping.set_resource(c"DLSSNR.MVec", frame.vectors);
        mapping.set_resource(c"DLSSNR.Depth", frame.depth);
        for (name, [x, y, w, h]) in [
            ("Color", [0, 0, size[0], size[1]]),
            ("Output", [0, 0, size[0], size[1]]),
            ("MVec", [0, 0, frame.render[0], frame.render[1]]),
            ("Depth", [0, 0, frame.render[0], frame.render[1]]),
        ] {
            let lookup_key = |piece: &str| {
                CString::new(format!("DLSSNR.{name}Subrect{piece}")).unwrap_or_default()
            };
            mapping.set_u32(&lookup_key("BaseX"), x);
            mapping.set_u32(&lookup_key("BaseY"), y);
            mapping.set_u32(&lookup_key("Width"), w);
            mapping.set_u32(&lookup_key("Height"), h);
        }
        let factor = |amount: f32| if amount == 0.0 { 1.0 } else { amount };
        mapping.set_f32(c"DLSSNR.MVecScaleX", factor(frame.vectors_scale[0]));
        mapping.set_f32(c"DLSSNR.MVecScaleY", factor(frame.vectors_scale[1]));
        mapping.set_f32(c"Jitter.Offset.X", frame.jitter[0]);
        mapping.set_f32(c"Jitter.Offset.Y", frame.jitter[1]);
        mapping.set_i32(c"DLSSNR.Reset", i32::from(frame.reset));
        mapping.set_i32(c"DLSSNR.DepthInverted", i32::from(frame.depth_inverted));
        mapping.set_i32(c"DLSSNR.Enabled", 1);
        let auto_mask = live(5, if s.auto_mask { 1.0 } else { 0.0 }) >= 0.5;
        mapping.set_f32(c"DLSSNR.Intensity", live(0, s.intensity).clamp(0.0, 1.0));
        mapping.set_f32(
            c"DLSSNR.LocalStructureStrength",
            live(1, s.structure).clamp(0.0, 1.0),
        );
        mapping.set_f32(c"DLSSNR.LocalToneStrength", live(2, s.tone).clamp(0.0, 1.0));
        mapping.set_f32(
            c"DLSSNR.SkinStructureStrength",
            if auto_mask {
                live(3, s.skin).clamp(0.0, 1.0)
            } else {
                0.0
            },
        );
        mapping.set_i32(
            c"DLSSNR.Style",
            (live(4, s.model as f32).round() as i32).clamp(0, 2),
        );
        mapping.set_i32(c"DLSSNR.UseAutoMask", i32::from(auto_mask));
        // SAFETY: open host list, live feature, and parameter map under NGX lock.
        host_list.foreign(|| unsafe {
            (ngx.evaluate)(
                raw_value,
                feature.handle as *const c_void,
                mapping.params,
                ptr::null(),
            )
        })
    };
    barriers::record_textures(this_list, &[read_back]);
    host_list.keep(&duplicate);
    host_list.hold(Box::new(feature));
    current_state.after_foreign(host_list);
    if succeeded(result) {
        let add = RUNS.fetch_add(1, Relaxed);
        if add == 0 {
            tracing::info!(
                output = format_args!("{}x{}", size[0], size[1]),
                upscale = format_args!("{}x{}", frame.upscale[0], frame.upscale[1]),
                render = format_args!("{}x{}", frame.render[0], frame.render[1]),
                "DLSS 5 neural rendering: first frame evaluated"
            );
        }
    } else {
        give_up(format!("evaluation failed ({})", result_text(result)));
    }
}

/// Retires any cached DLSS 5 feature and scratch copy once in-flight
/// submissions finish (called when the last upscaler context is destroyed).
pub(crate) fn clear() {
    let created = MADE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(previous) = created {
        host::retire(previous);
    }
    let duplicate = COPY
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(duplicate) = duplicate {
        host::retire(duplicate);
    }
}

/// Status string for diagnostics and settings UI.
pub fn status() -> String {
    if settings().is_none() {
        return "Off (experimental): enable DLSS 5 Neural Rendering and restart to use.".to_owned();
    }
    match GIVEN_UP.get() {
        Some(reason) => format!("DLSS 5 neural rendering is off: {reason}."),
        None if RUNS.load(Relaxed) > 0 => "DLSS 5 neural rendering active.".to_owned(),
        None => "DLSS 5 neural rendering armed; waiting for first DLSS frame.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_opt_in_and_option_parsing() {
        assert!(!parse_enabled(None));
        assert!(!parse_enabled(Some("")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("off")));
        assert!(!parse_enabled(Some("false")));
        for item in ["1", "on", "ON", "true", "True", "yes"] {
            assert!(parse_enabled(Some(item)), "{item}");
        }
        assert_eq!(parse_preset(None), 2);
        assert_eq!(parse_preset(Some("b")), 2);
        assert_eq!(parse_preset(Some("A")), 1);
        assert_eq!(parse_preset(Some("1")), 1);
        assert_eq!(parse_model(None), 2);
        assert_eq!(parse_model(Some("a")), 0);
        assert_eq!(parse_model(Some("B")), 1);
        assert_eq!(parse_model(Some("c")), 2);
        assert_eq!(parse_model(Some("0")), 0);
        assert_eq!(parse_model(Some("9")), 2);
        assert!(parse_auto_mask(None));
        assert!(parse_auto_mask(Some("on")));
        assert!(parse_auto_mask(Some("1")));
        assert!(!parse_auto_mask(Some("off")));
        assert!(!parse_auto_mask(Some("0")));
        assert_eq!(resolve_build(None, crate::mfg::Arch::Ada), "fp16");
        assert_eq!(resolve_build(None, crate::mfg::Arch::AmpereTuring), "fp16");
        assert_eq!(resolve_build(Some(""), crate::mfg::Arch::Ada), "fp16");
        assert_eq!(resolve_build(None, crate::mfg::Arch::Blackwell), "standard");
        assert_eq!(resolve_build(None, crate::mfg::Arch::Other), "standard");
        assert_eq!(
            resolve_build(Some("standard"), crate::mfg::Arch::Ada),
            "standard"
        );
        assert_eq!(
            resolve_build(Some("FP16"), crate::mfg::Arch::Blackwell),
            "fp16"
        );
        assert_eq!(resolve_build(Some(" fp8 "), crate::mfg::Arch::Ada), "fp8");
        assert_eq!(
            resolve_build(Some("int4"), crate::mfg::Arch::Ada),
            "standard"
        );
    }

    #[test]
    fn an_unset_build_also_looks_in_the_fp16_folder_on_cards_before_blackwell() {
        assert!(!build_named(None));
        assert!(!build_named(Some("")));
        assert!(!build_named(Some("  ")));
        assert!(!build_named(Some("auto")));
        assert!(!build_named(Some("default")));
        assert_eq!(
            build_folders("standard", false, false),
            ["standard", "fp16"]
        );
        assert_eq!(build_folders("fp16", false, false), ["fp16", "standard"]);
    }

    #[test]
    fn a_blackwell_card_or_a_named_build_looks_in_its_own_folder_only() {
        assert_eq!(build_folders("standard", false, true), ["standard"]);
        assert!(build_named(Some("standard")));
        assert!(build_named(Some("FP16")));
        assert_eq!(build_folders("standard", true, false), ["standard"]);
        assert_eq!(build_folders("standard", true, true), ["standard"]);
        assert_eq!(build_folders("fp16", true, false), ["fp16"]);
        assert_eq!(build_folders("fp16", true, true), ["fp16"]);
    }

    #[test]
    fn the_fp16_only_install_is_found_when_no_build_is_named_and_not_when_standard_is() {
        let root = std::env::temp_dir().join(format!("velo-nr-fp16-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let fp16 = root.join("dlssnr").join("fp16");
        std::fs::create_dir_all(&fp16).unwrap();
        std::fs::write(fp16.join(DLL_NAME), b"stub").unwrap();
        let unset_before_blackwell = build_folders("standard", false, false);
        assert_eq!(
            find_dll_dir(None, None, Some(&root), &unset_before_blackwell),
            Some(fp16.clone())
        );
        assert_eq!(
            find_dll_dir(
                None,
                None,
                Some(&root),
                &build_folders("standard", true, false)
            ),
            None
        );
        assert_eq!(
            find_dll_dir(
                None,
                None,
                Some(&root),
                &build_folders("standard", false, true)
            ),
            None
        );

        let standard = root.join("dlssnr").join("standard");
        std::fs::create_dir_all(&standard).unwrap();
        std::fs::write(standard.join(DLL_NAME), b"stub").unwrap();
        assert_eq!(
            find_dll_dir(None, None, Some(&root), &unset_before_blackwell),
            Some(standard)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_launcher_nr_folder_and_fp8_build_are_found() {
        let os = |contents: &str| Some(std::ffi::OsString::from(contents));
        assert_eq!(explicit_dir(os("a"), os("b")), Some(PathBuf::from("a")));
        assert_eq!(explicit_dir(os(""), os("b")), Some(PathBuf::from("b")));
        assert_eq!(explicit_dir(None, os("b")), Some(PathBuf::from("b")));
        assert_eq!(explicit_dir(None, os("")), None);

        let root = std::env::temp_dir().join(format!("velo-nr-fp8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let fp8 = root.join("dlssnr").join("fp8");
        std::fs::create_dir_all(&fp8).unwrap();
        std::fs::write(fp8.join(DLL_NAME), b"stub").unwrap();
        let build = resolve_build(Some("fp8"), crate::mfg::Arch::Blackwell);
        let folders = build_folders(&build, build_named(Some("fp8")), true);
        assert_eq!(folders, ["fp8", "standard"]);
        assert_eq!(
            find_dll_dir(None, None, Some(&root), &folders),
            Some(fp8.clone())
        );
        let launcher = explicit_dir(None, Some(fp8.clone().into_os_string()));
        assert_eq!(
            find_dll_dir(launcher.as_deref(), None, None, &folders),
            Some(fp8)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn feature_probing_avoids_latewarp_collision() {
        assert_eq!(feature_candidates(0, None, true), vec![18, 14, 16, 17]);
        assert_eq!(feature_candidates(0, None, false), vec![18, 14, 16, 17, 15]);
        assert_eq!(feature_candidates(0, Some(16), true), vec![16]);
        assert_eq!(feature_candidates(17, None, true), vec![17]);
    }

    #[test]
    fn capabilities_block_missing_driver_or_unavailable_feature() {
        let capabilities = Capabilities {
            available: Some(1),
            needs_newer_driver: Some(0),
            init_result: Some(1),
            latewarp_available: false,
        };
        assert_eq!(capability_block_reason(capabilities, false), None);

        let old_drv = Capabilities {
            available: Some(1),
            needs_newer_driver: Some(1),
            init_result: None,
            latewarp_available: false,
        };
        assert!(
            capability_block_reason(old_drv, false)
                .unwrap()
                .contains("driver")
        );

        let unavail = Capabilities {
            available: Some(0),
            needs_newer_driver: Some(0),
            init_result: Some(-1160773621),
            latewarp_available: false,
        };
        assert!(
            capability_block_reason(unavail, false)
                .unwrap()
                .contains("unavailable")
        );

        let not_found = Capabilities {
            available: Some(0),
            needs_newer_driver: Some(0),
            init_result: Some(-1160773628), // 0xBAD00004 NVSDK_NGX_Result_FAIL_FeatureNotFound
            latewarp_available: false,
        };
        let reason = capability_block_reason(not_found, false).unwrap();
        assert!(
            reason.contains("0xbad00004") || reason.contains("0xBAD00004"),
            "{reason}"
        );
        assert!(reason.contains("nvngx_dlssnr.dll"), "{reason}");

        let unreported = Capabilities::default();
        assert!(
            capability_block_reason(unreported, false)
                .unwrap()
                .contains("does not report")
        );
        assert_eq!(capability_block_reason(unreported, true), None);
    }

    #[test]
    fn dll_discovery_prefers_build_folder_and_handles_missing_cleanly() {
        let root = std::env::temp_dir().join(format!(
            "velo-nr-test-{}-{}",
            std::process::id(),
            RUNS.load(Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(find_dll_dir(None, None, Some(&root), &["standard"]), None);

        let dlss = root.join("dlss");
        std::fs::create_dir_all(&dlss).unwrap();
        std::fs::write(dlss.join(DLL_NAME), b"stub").unwrap();
        assert_eq!(
            find_dll_dir(None, None, Some(&root), &["standard"]),
            Some(dlss.clone())
        );

        let fp16 = root.join("dlssnr").join("fp16");
        std::fs::create_dir_all(&fp16).unwrap();
        std::fs::write(fp16.join(DLL_NAME), b"stub").unwrap();
        assert_eq!(
            find_dll_dir(None, None, Some(&root), &["fp16"]),
            Some(fp16.clone())
        );
        assert_eq!(
            find_dll_dir(None, None, Some(&root), &["standard"]),
            Some(dlss)
        );

        // Root `dlssnr` beside `bin/` and `bin/dlss-nr-compat` fallback are also discovered.
        let nested_bin = root.join("nested").join("bin");
        let root_nr = root.join("nested").join("dlssnr");
        std::fs::create_dir_all(&nested_bin).unwrap();
        std::fs::create_dir_all(&root_nr).unwrap();
        std::fs::write(root_nr.join(DLL_NAME), b"stub").unwrap();
        assert_eq!(
            find_dll_dir(None, None, Some(&nested_bin), &["standard"]),
            Some(root_nr)
        );
        let compat = nested_bin.join("dlss-nr-compat");
        std::fs::create_dir_all(&compat).unwrap();
        std::fs::write(compat.join(DLL_NAME), b"stub").unwrap();
        assert_eq!(
            find_dll_dir(None, None, Some(&nested_bin), &["standard"]),
            Some(compat)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn live_override_roundtrip_and_reset() {
        ask(0, Some(0.42));
        assert!((live(0, 0.09) - 0.42).abs() < 1e-6);
        ask(0, Some(f64::NAN));
        assert!((live(0, 0.09) - 0.09).abs() < 1e-6);
        ask(0, None);
        assert!((live(0, 0.09) - 0.09).abs() < 1e-6);
    }

    #[test]
    fn clear_releases_cached_feature_cleanly() {
        let dummy = Arc::new(Feature {
            handle: 0,
            params: 0,
            output: [1920, 1080],
        });
        *MADE.lock().unwrap_or_else(|error| error.into_inner()) = Some(dummy);
        assert!(
            MADE.lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_some()
        );
        clear();
        assert!(
            MADE.lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_none()
        );
        // Idempotent when already empty.
        clear();
        assert!(
            MADE.lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_none()
        );
    }
}
