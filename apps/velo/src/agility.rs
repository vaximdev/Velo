//! Microsoft's Agility SDK runtime for the host device.
//!
//! The D3D12 loader reads two data exports of the program,
//! `D3D12SDKVersion` and `D3D12SDKPath`, and loads that version's
//! `D3D12Core.dll` (and `d3d12SDKLayers.dll`, the debug layer of the same
//! version) from the path, relative to the program, in place of the
//! system's. `build.rs` exports them. The layer needs it for buffer views
//! by byte offset (`velo_gpu` `byteviews`): the system's runtime of
//! Windows 11 24H2 has no `ID3D12Device15`.
//!
//! With the exports and no such folder the loader makes no device, so the
//! two files (the package `Microsoft.Direct3D.D3D12` on nuget.org, its
//! `build/native/bin/x64`; both redistributable) go into `D3D12\` beside
//! `velo.exe`. vkd3d-proton reads neither export.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// The version of the runtime in `D3D12\` (`D3D12_SDK_VERSION` of package
/// 1.620.2), or what [`choose`] puts in its place before Direct3D 12 is
/// loaded. (An atomic: the same bytes as a `u32`, in memory that can be
/// written.)
#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKVersion: AtomicU32 = AtomicU32::new(620);

/// Windows reads [`D3D12SDKVersion`] when `d3d12.dll` is loaded; `build.rs`
/// has that load wait for its first use, so this, first thing in `main`,
/// sets the version Windows reads:
///
/// - `VELO_AGILITY=0`: Windows' own runtime (System32's `D3D12Core.dll`,
///   by the version it exports), so a device removal that goes with the
///   Agility SDK's runtime can be told from one that does not. Buffer views
///   are then made by element (that runtime has no `ID3D12Device15`).
/// - no `D3D12\D3D12Core.dll` beside the program: Windows' own, in place
///   of a loader that makes no device.
/// - a `D3D12Core.dll` there of another version than 620: that version
///   (asking for 620 of a 1.618 or 1.614 file makes Windows refuse
///   Direct3D 12 altogether, 0x887E0003).
pub fn choose() {
    let off = env::var("VELO_AGILITY").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "system"));
    let core = env::current_exe().ok().and_then(|value| {
        value
            .parent()
            .map(|item| item.join("D3D12").join("D3D12Core.dll"))
    });
    let raw_bytes = core.as_ref().and_then(|this_core| fs::read(this_core).ok());
    let (version, reason) = match (off, raw_bytes.as_deref().map(agility_version)) {
        (true, _) => (os_runtime(), "VELO_AGILITY=0"),
        (false, None) => (os_runtime(), "no D3D12\\D3D12Core.dll beside velo.exe"),
        (false, Some(None)) => (
            os_runtime(),
            "D3D12\\D3D12Core.dll is no Agility SDK runtime",
        ),
        (false, Some(Some(620))) => return,
        (false, Some(Some(v))) => (v, "the version of D3D12\\D3D12Core.dll"),
    };
    D3D12SDKVersion.store(version, Ordering::Relaxed);
    eprintln!("D3D12 runtime: asking Windows for SDK version {version} ({reason})");
}

/// The Agility SDK version of a `D3D12Core.dll` (its file version is
/// `1.<sdk>.<patch>.0`, e.g. 1.620.2.0): from its `VS_FIXEDFILEINFO`.
fn agility_version(library: &[u8]) -> Option<u32> {
    let signature = 0xFEEF_04BD_u32.to_le_bytes();
    let location = library.windows(4).position(|pair| pair == signature)?;
    let most = u32::from_le_bytes(library.get(location + 8..location + 12)?.try_into().ok()?);
    let (major, minor) = (most >> 16, most & 0xffff);
    (major == 1 && minor >= 600).then_some(minor)
}

/// The version Windows' own runtime exports (System32's `D3D12Core.dll`);
/// asking for it, or less, keeps that runtime. 4 (the first Agility SDK's)
/// where the file is missing or unreadable.
fn os_runtime() -> u32 {
    let system = env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| r"C:\Windows".into());
    fs::read(system.join("System32").join("D3D12Core.dll"))
        .ok()
        .and_then(|library| exported_sdk_version(&library))
        // Wine's own exports the name as code, not as the version.
        .filter(|item| (4..10_000).contains(item))
        .unwrap_or(4)
}

/// The `D3D12SDKVersion` a `D3D12Core.dll` exports (a PE32+ data export).
fn exported_sdk_version(library: &[u8]) -> Option<u32> {
    let u16_at = |location: usize| {
        Some(u16::from_le_bytes(
            library.get(location..location + 2)?.try_into().ok()?,
        ))
    };
    let u32_at = |location: usize| {
        Some(u32::from_le_bytes(
            library.get(location..location + 4)?.try_into().ok()?,
        ))
    };
    let pe = u32_at(0x3c)? as usize;
    (library.get(pe..pe + 4)? == b"PE\0\0").then_some(())?;
    let sections = usize::from(u16_at(pe + 6)?);
    let optional = pe + 24;
    let table = optional + usize::from(u16_at(pe + 20)?);
    // PE32+ only: the export directory is the first data directory, at 112.
    (u16_at(optional)? == 0x20b).then_some(())?;
    let displacement = |image_offset: u32| -> Option<usize> {
        (0..sections).find_map(|index| {
            let s = table + index * 40;
            let (size, va, raw_size, raw_value) = (
                u32_at(s + 8)?,
                u32_at(s + 12)?,
                u32_at(s + 16)?,
                u32_at(s + 20)?,
            );
            (va <= image_offset && image_offset < va + size.max(raw_size))
                .then(|| (image_offset - va + raw_value) as usize)
        })
    };
    let exports = displacement(u32_at(optional + 112)?)?;
    // NumberOfNames, AddressOfFunctions, AddressOfNames, AddressOfNameOrdinals.
    let total = u32_at(exports + 24)? as usize;
    let functions_at = displacement(u32_at(exports + 28)?)?;
    let names_at = displacement(u32_at(exports + 32)?)?;
    let ordinals_at = displacement(u32_at(exports + 36)?)?;
    (0..total).find_map(|index| {
        let name = displacement(u32_at(names_at + 4 * index)?)?;
        if library.get(name..name + 16)? != b"D3D12SDKVersion\0" {
            return None;
        }
        let ordinal = usize::from(u16_at(ordinals_at + 2 * index)?);
        u32_at(displacement(u32_at(functions_at + 4 * ordinal)?)?)
    })
}

/// A pointer to a constant string, as the export is declared in C
/// (`const char*`).
#[repr(transparent)]
pub struct Path(*const u8);
// SAFETY: it points to a constant.
unsafe impl Sync for Path {}

#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKPath: Path = Path(c".\\D3D12\\".as_ptr().cast());

#[cfg(test)]
mod tests {
    use super::*;

    /// A file version `1.<sdk>.2.0` as `VS_FIXEDFILEINFO` holds it.
    fn fixed(major: u32, minor: u32) -> Vec<u8> {
        let mut raw_bytes = vec![0u8; 32];
        raw_bytes.extend_from_slice(&0xFEEF_04BD_u32.to_le_bytes());
        raw_bytes.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
        raw_bytes.extend_from_slice(&((major << 16) | minor).to_le_bytes());
        raw_bytes.extend_from_slice(&0x0002_0000_u32.to_le_bytes());
        raw_bytes
    }

    #[test]
    fn agility_runtimes_are_read_by_their_file_version() {
        assert_eq!(agility_version(&fixed(1, 620)), Some(620));
        assert_eq!(agility_version(&fixed(1, 614)), Some(614));
    }

    #[test]
    fn a_system_file_version_is_no_agility_runtime() {
        assert_eq!(agility_version(&fixed(10, 0)), None);
        assert_eq!(agility_version(b"no version here"), None);
    }

    #[test]
    fn a_file_that_is_no_pe_exports_no_version() {
        assert_eq!(exported_sdk_version(&[0u8; 256]), None);
        assert_eq!(exported_sdk_version(b"MZ"), None);
    }
}
