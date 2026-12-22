//! Effective runtime truth builder for `state/runtime_truth.json`.
//!
//! Collects:
//! - Every `perf_flags.rs` switch with effective value + source (`default` | `env` | `velo_toml`)
//! - Requested vs effective clamped F10/engine settings
//! - Live `dlss` / `dlssfg` / `skodar` / `slfg` / `xefg` / `reflex` status & counters
//! - `shader_replace` BLAKE3 identity + `loaded[]` / `refused[]` / `skipped[]` / `excluded_nvidia[]`
//! - Scrubbed loaded DLL/mod inventory (`name`, canonical bucket `<INSTALL>|<MODS>|<SYS32>|<DRIVER>|<EXTERNAL>`,
//!   `file_version`, `size`, `sha256`, `winmm_proxy` flag)
//! - NVIDIA driver version + `nv_heap` MB + HAGS / TDR registry keys

use crate::dlss;
use crate::dlssfg;
use crate::framewarp;
use crate::overlay::ingame;
use crate::perf_flags;
use crate::reflex;
use crate::shader_replace;
use crate::slfg;
use crate::tdr;
use crate::xefg;
use std::collections::HashSet;
use std::env;
use std::fmt::Write;
use std::path::Path;

use velo_ingame_ui::settings::SettingId;

use crate::burst_diff::json_escape;

/// Host/app-supplied metadata registered at startup by `apps/velo`.
#[derive(Clone, Debug, Default)]
pub struct HostRuntimeMeta {
    pub winmm_proxy: bool,
    pub mfg_loaded: bool,
    pub gpu_name: Option<String>,
    pub driver_version: Option<String>,
    pub driver_outdated: bool,
    pub nv_heap_mb: Option<u32>,
}

/// One loaded process module with canonical scrubbed location tag (never raw user paths).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LoadedModule {
    pub(crate) name: String,
    pub(crate) bucket: &'static str,
    pub(crate) location: String,
    pub(crate) file_version: Option<String>,
    pub(crate) size: u64,
    pub(crate) sha256: Option<String>,
}

/// Classifies a raw module path into canonical privacy-safe buckets BEFORE serialization:
/// `<INSTALL>\...`, `<MODS>\...`, `<SYS32>\...`, `<DRIVER>\...`, or `<EXTERNAL>\<filename>`.
pub(crate) fn canonicalize_module_path(
    file_path: &Path,
    install_root: &Path,
) -> (&'static str, String) {
    let string_lossy = file_path.to_string_lossy();
    let lower = string_lossy.to_ascii_lowercase().replace('/', "\\");
    let root_norm = install_root
        .to_string_lossy()
        .to_ascii_lowercase()
        .replace('/', "\\");
    let root_trim = root_norm.trim_end_matches('\\');
    let fname = file_path
        .file_name()
        .map(|item| item.to_string_lossy().into_owned())
        .unwrap_or_else(|| "unknown.dll".to_owned());

    if !root_trim.is_empty() && lower.starts_with(root_trim) {
        let remainder = string_lossy[root_trim.len()..].trim_start_matches(['\\', '/']);
        let rest_lower = remainder.to_ascii_lowercase();
        if rest_lower.starts_with("mods\\")
            || rest_lower.starts_with("mods/")
            || rest_lower.starts_with("bin\\mods\\")
        {
            return (
                "<MODS>",
                format!("<MODS>\\{}", remainder.replace('/', "\\")),
            );
        }
        return (
            "<INSTALL>",
            format!("<INSTALL>\\{}", remainder.replace('/', "\\")),
        );
    }
    if lower.contains("\\windows\\system32\\driverstore\\")
        || lower.contains("\\driverstore\\filerepository\\")
    {
        return ("<DRIVER>", format!("<DRIVER>\\{fname}"));
    }
    if lower.contains("\\windows\\system32\\")
        || lower.contains("\\windows\\syswow64\\")
        || lower.contains("\\windows\\winsxs\\")
    {
        return ("<SYS32>", format!("<SYS32>\\{fname}"));
    }
    ("<EXTERNAL>", format!("<EXTERNAL>\\{fname}"))
}

/// Enumerates loaded process modules on Windows via `EnumProcessModules` + `GetModuleFileNameExW`,
/// computing PE file version (`dlssfg::file_version`) and SHA-256 for non-system DLLs.
#[cfg(windows)]
pub(crate) fn enumerate_loaded_modules(install_root: &Path) -> Vec<LoadedModule> {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::ProcessStatus::{EnumProcessModules, GetModuleFileNameExW};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut handles: Vec<HMODULE> = vec![std::ptr::null_mut(); 512];
    let mut needed = 0u32;
    let process = unsafe { GetCurrentProcess() };
    let succeeded = unsafe {
        EnumProcessModules(
            process,
            handles.as_mut_ptr(),
            (handles.len() * std::mem::size_of::<HMODULE>()) as u32,
            &mut needed,
        )
    };
    if succeeded == 0 {
        return Vec::new();
    }
    let total = ((needed as usize) / std::mem::size_of::<HMODULE>()).min(handles.len());
    let mut output = Vec::with_capacity(total);
    let mut buffer = vec![0u16; 1024];

    for &hmod in &handles[..total] {
        if hmod.is_null() {
            continue;
        }
        let length = unsafe {
            GetModuleFileNameExW(process, hmod, buffer.as_mut_ptr(), buffer.len() as u32)
        } as usize;
        if length == 0 || length >= buffer.len() {
            continue;
        }
        let path_text = String::from_utf16_lossy(&buffer[..length]);
        let file_path = Path::new(&path_text);
        let name = file_path
            .file_name()
            .map(|item| item.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (bucket, location) = canonicalize_module_path(file_path, install_root);
        let size = std::fs::metadata(file_path)
            .map(|item| item.len())
            .unwrap_or(0);
        // Hash and parse PE version for non-system DLLs (and Streamline/NV/DLSS/proxy DLLs up to 64 MiB).
        let is_interesting = bucket != "<SYS32>"
            || name.to_ascii_lowercase().contains("winmm")
            || name.to_ascii_lowercase().contains("nvngx")
            || name.to_ascii_lowercase().contains("sl.");
        let (file_version, sha256) = if is_interesting && size > 0 && size <= (64 << 20) {
            match std::fs::read(file_path) {
                Ok(raw_bytes) => {
                    let version = dlssfg::file_version(&raw_bytes)
                        .map(|[left, right, c, d]| format!("{left}.{right}.{c}.{d}"));
                    let digest = sha256_hex(&raw_bytes);
                    (version, Some(digest))
                }
                Err(_) => (None, None),
            }
        } else {
            (None, None)
        };
        output.push(LoadedModule {
            name,
            bucket,
            location,
            file_version,
            size,
            sha256,
        });
    }
    output.sort_by(|first, second| {
        first
            .name
            .to_ascii_lowercase()
            .cmp(&second.name.to_ascii_lowercase())
    });
    output
}

#[cfg(not(windows))]
pub(crate) fn enumerate_loaded_modules(_install_root: &Path) -> Vec<LoadedModule> {
    Vec::new()
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest (zero external crates).
pub(crate) fn sha256_hex(raw_bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_length = (raw_bytes.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(raw_bytes.len() + 72);
    padded.extend_from_slice(raw_bytes);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_length.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for index in 0..16 {
            w[index] = u32::from_be_bytes([
                chunk[4 * index],
                chunk[4 * index + 1],
                chunk[4 * index + 2],
                chunk[4 * index + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let [
            mut left,
            mut right,
            mut c,
            mut d,
            mut e,
            mut f,
            mut g,
            mut hh,
        ] = h;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let character = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(character)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = left.rotate_right(2) ^ left.rotate_right(13) ^ left.rotate_right(22);
            let maj = (left & right) ^ (left & c) ^ (right & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = right;
            right = left;
            left = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(left);
        h[1] = h[1].wrapping_add(right);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut output = String::with_capacity(64);
    for data_word in h {
        let _ = write!(output, "{data_word:08x}");
    }
    output
}

/// Builds the full `state/runtime_truth.json` payload (caller applies `Scrub::text()`).
pub(crate) fn build_json(
    install_root: &Path,
    velo_variables: &HashSet<String>,
    host_metadata: &HostRuntimeMeta,
    modules_override: Option<&[LoadedModule]>,
) -> String {
    let mut output = String::with_capacity(16 * 1024);
    let _ = writeln!(output, "{{");

    // 1. Perf flags with provenance (default | env | velo_toml)
    let flag_bits = perf_flags::snapshot();
    let _ = writeln!(output, "  \"perf_flags\": [");
    for (index, flag) in flag_bits.iter().enumerate() {
        let source = if velo_variables.contains(flag.name) {
            "velo_toml"
        } else if env::var_os(flag.name).is_some() {
            "env"
        } else {
            "default"
        };
        let comma = if index + 1 < flag_bits.len() { "," } else { "" };
        let _ = writeln!(
            output,
            "    {{\"name\": \"{}\", \"label\": \"{}\", \"value\": {}, \"default_on\": {}, \"source\": \"{source}\"}}{comma}",
            flag.name,
            json_escape(flag.label),
            flag.value,
            flag.default_on
        );
    }
    let _ = writeln!(output, "  ],");

    // 2. Requested vs effective F10/engine settings
    let _ = writeln!(output, "  \"settings\": {{");
    if let Some((snap, _display, _stats)) = ingame::bundle_view() {
        let _ = writeln!(output, "    \"overlay_active\": true,");
        let _ = writeln!(output, "    \"items\": {{");
        for (index, identifier) in SettingId::ALL.iter().enumerate() {
            let comma = if index + 1 < SettingId::ALL.len() {
                ","
            } else {
                ""
            };
            let _ = writeln!(
                output,
                "      \"{}\": \"{}\"{comma}",
                json_escape(identifier.spec().label),
                json_escape(&snap.label(*identifier))
            );
        }
        let _ = writeln!(output, "    }}");
    } else {
        let _ = writeln!(output, "    \"overlay_active\": false,");
        let _ = writeln!(output, "    \"items\": {{}}");
    }
    let _ = writeln!(output, "  }},");

    // 3. Live upscaler / FG / Reflex status & counters
    let sl_counts = slfg::driving_counts();
    let dlssfg_running = dlssfg::running().map(|item| item.name());
    let xefg_status = xefg::status();
    let _ = writeln!(output, "  \"upscaler_and_fg\": {{");
    let _ = writeln!(
        output,
        "    \"dlss\": {{\"wanted\": {}, \"live\": {}, \"effective_upscaler\": {}, \"rr_active\": {}, \"status\": \"{}\"}},",
        dlss::wanted(),
        dlss::live(),
        dlss::effective_upscaler(),
        dlss::rr_active(),
        json_escape(&dlss::status()),
    );
    let _ = writeln!(
        output,
        "    \"dlssfg\": {{\"running\": {}, \"generated_each\": {}, \"skodar_asked\": {}, \"status\": \"{}\", \"counters\": {}}},",
        dlssfg_running.map_or_else(
            || "null".to_owned(),
            |this_dlssfg_running| format!("\"{this_dlssfg_running}\"")
        ),
        dlssfg::generated_each(),
        false,
        json_escape(&dlssfg::status()),
        dlssfg::counters_json(),
    );
    let _ = writeln!(
        output,
        "    \"slfg\": {{\"live\": {}, \"ready\": {}, \"is_on\": {}, \"shown_per_frame\": {}, \"status\": {}, \"driving_counts\": [{}, {}, {}, {}, {}]}},",
        slfg::live(),
        slfg::ready(),
        slfg::is_on(),
        slfg::shown_per_frame(),
        slfg::status().map_or_else(
            || "null".to_owned(),
            |this_value| format!("\"{}\"", json_escape(&this_value))
        ),
        sl_counts[0],
        sl_counts[1],
        sl_counts[2],
        sl_counts[3],
        sl_counts[4],
    );
    let _ = writeln!(
        output,
        "    \"xefg\": {{\"on\": {}, \"presents\": {}, \"shown_each\": {}, \"status\": {}}},",
        xefg::on(),
        xefg::presents(),
        xefg::shown_each(),
        xefg_status.map_or_else(
            || "null".to_owned(),
            |(s, c)| format!("{{\"label\": \"{}\", \"count\": {c}}}", json_escape(&s))
        ),
    );
    let _ = writeln!(
        output,
        "    \"reflex\": {{\"status\": \"{}\", \"frame_warp_wanted\": {}}}",
        json_escape(&reflex::status()),
        framewarp::wanted(),
    );
    let _ = writeln!(output, "  }},");

    // 4. shader_replace manifest
    let sr = shader_replace::snapshot();
    let _ = writeln!(output, "  \"shader_replace\": {{");
    let _ = writeln!(output, "    \"switched_off\": {},", sr.switched_off);
    let _ = writeln!(output, "    \"dir_exists\": {},", sr.dir_exists);
    let _ = writeln!(output, "    \"identity_blake3\": \"{}\",", sr.identity_hex);
    let _ = writeln!(
        output,
        "    \"counts\": {{\"loaded\": {}, \"replaced\": {}, \"refused\": {}, \"untranslated\": {}, \"without_translation\": {}, \"skipped\": {}, \"excluded_nvidia\": {}}},",
        sr.loaded.len(),
        sr.replaced_count,
        sr.refused_count,
        sr.untranslated_count,
        sr.without_translation_count,
        sr.skipped.len(),
        sr.excluded_nvidia.len()
    );
    write_json_str_list(&mut output, "    \"loaded\"", &sr.loaded, ",");
    write_json_str_list(&mut output, "    \"refused\"", &sr.refused, ",");
    write_json_str_list(&mut output, "    \"skipped\"", &sr.skipped, ",");
    write_json_str_list(
        &mut output,
        "    \"excluded_nvidia\"",
        &sr.excluded_nvidia,
        "",
    );
    let _ = writeln!(output, "  }},");

    // 5. GPU driver, nv_heap, HAGS, TDR
    let hw_sch_mode = tdr::dword("HwSchMode");
    let tdr_delay = tdr::dword("TdrDelay");
    let tdr_level = tdr::dword("TdrLevel");
    let _ = writeln!(output, "  \"driver_and_system\": {{");
    let _ = writeln!(
        output,
        "    \"gpu_name\": {},",
        host_metadata.gpu_name.as_deref().map_or_else(
            || "null".to_owned(),
            |this_gpu_name| format!("\"{}\"", json_escape(this_gpu_name))
        )
    );
    let _ = writeln!(
        output,
        "    \"nvidia_driver\": {},",
        host_metadata.driver_version.as_deref().map_or_else(
            || "null".to_owned(),
            |this_driver_version| format!("\"{}\"", json_escape(this_driver_version))
        )
    );
    let _ = writeln!(
        output,
        "    \"nvidia_driver_outdated\": {},",
        host_metadata.driver_outdated
    );
    let _ = writeln!(
        output,
        "    \"nv_heap_mb\": {},",
        host_metadata.nv_heap_mb.map_or_else(
            || "null".to_owned(),
            |this_nv_heap_mb| this_nv_heap_mb.to_string()
        )
    );
    let _ = writeln!(
        output,
        "    \"hw_sch_mode\": {},",
        opt_u32_json(hw_sch_mode)
    );
    let _ = writeln!(output, "    \"tdr_delay\": {},", opt_u32_json(tdr_delay));
    let _ = writeln!(output, "    \"tdr_level\": {},", opt_u32_json(tdr_level));
    let _ = writeln!(
        output,
        "    \"winmm_proxy\": {},",
        host_metadata.winmm_proxy
    );
    let _ = writeln!(output, "    \"mfg_loaded\": {}", host_metadata.mfg_loaded);
    let _ = writeln!(output, "  }},");

    // 6. Loaded DLL / mod inventory (canonical bucketed paths only!)
    let owned_modules;
    let modules = match modules_override {
        Some(this_modules_override) => this_modules_override,
        None => {
            owned_modules = enumerate_loaded_modules(install_root);
            &owned_modules
        }
    };
    let _ = writeln!(output, "  \"loaded_modules\": [");
    for (index, module) in modules.iter().enumerate() {
        let comma = if index + 1 < modules.len() { "," } else { "" };
        let version = module.file_version.as_deref().map_or_else(
            || "null".to_owned(),
            |this_file_version| format!("\"{}\"", json_escape(this_file_version)),
        );
        let sha = module.sha256.as_deref().map_or_else(
            || "null".to_owned(),
            |this_sha256| format!("\"{this_sha256}\""),
        );
        let _ = writeln!(
            output,
            "    {{\"name\": \"{}\", \"bucket\": \"{}\", \"location\": \"{}\", \"file_version\": {version}, \"size\": {}, \"sha256\": {sha}}}{comma}",
            json_escape(&module.name),
            module.bucket,
            json_escape(&module.location),
            module.size,
        );
    }
    let _ = writeln!(output, "  ]");
    let _ = writeln!(output, "}}");
    output
}

fn opt_u32_json(v: Option<u32>) -> String {
    v.map_or_else(|| "null".to_owned(), |x| x.to_string())
}

fn write_json_str_list(contents: &mut String, lookup_key: &str, items: &[String], trailing: &str) {
    let _ = write!(contents, "{lookup_key}: [");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            contents.push_str(", ");
        }
        let _ = write!(contents, "\"{}\"", json_escape(item));
    }
    let _ = writeln!(contents, "]{trailing}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_fips_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn module_paths_are_bucketed_and_never_leak_user_dirs() {
        let root = Path::new(r"C:\Users\Quintessa\Games\ViceCity");
        assert_eq!(
            canonicalize_module_path(
                Path::new(r"C:\Users\Quintessa\Games\ViceCity\bin\velo.exe"),
                root
            ),
            ("<INSTALL>", r"<INSTALL>\bin\velo.exe".to_owned())
        );
        assert_eq!(
            canonicalize_module_path(
                Path::new(r"C:\Users\Quintessa\Games\ViceCity\mods\winmm.dll"),
                root
            ),
            ("<MODS>", r"<MODS>\mods\winmm.dll".to_owned())
        );
        assert_eq!(
            canonicalize_module_path(Path::new(r"C:\Windows\System32\d3d12.dll"), root),
            ("<SYS32>", r"<SYS32>\d3d12.dll".to_owned())
        );
        assert_eq!(
            canonicalize_module_path(Path::new(r"C:\Users\Quintessa\SecretTools\hook.dll"), root),
            ("<EXTERNAL>", r"<EXTERNAL>\hook.dll".to_owned())
        );
    }

    #[test]
    fn runtime_truth_json_emits_perf_flags_sources_and_modules() {
        let mut lmb = HashSet::new();
        lmb.insert("VELO_WDDM_BATCH".to_owned());
        let metadata = HostRuntimeMeta {
            winmm_proxy: true,
            mfg_loaded: false,
            gpu_name: Some("NVIDIA GeForce RTX 5090".into()),
            driver_version: Some("621.01".into()),
            driver_outdated: false,
            nv_heap_mb: Some(1024),
        };
        let mods = vec![LoadedModule {
            name: "winmm.dll".into(),
            bucket: "<MODS>",
            location: r"<MODS>\mods\winmm.dll".into(),
            file_version: Some("1.0.0.0".into()),
            size: 12345,
            sha256: Some(sha256_hex(b"proxy")),
        }];
        let json = build_json(Path::new(r"C:\Games\Velo"), &lmb, &metadata, Some(&mods));
        assert!(json.contains("\"VELO_WDDM_BATCH\""));
        assert!(json.contains("\"source\": \"velo_toml\""));
        assert!(json.contains("\"winmm_proxy\": true"));
        assert!(json.contains("\"nv_heap_mb\": 1024"));
        assert!(json.contains("\"shader_replace\""));
        assert!(json.contains("\"loaded_modules\""));
        assert!(json.contains(r"<MODS>\\mods\\winmm.dll"));
    }
}
