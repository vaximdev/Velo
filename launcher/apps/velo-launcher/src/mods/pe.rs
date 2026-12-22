//! Minimal pure-Rust PE validator and proxy marker sniffer (zero extra crates).
//!
//! Validates DOS `MZ` + NT `PE\0\0` + COFF machine (`0x8664` x64 vs `0x014C` x86),
//! `IMAGE_FILE_DLL` (`0x2000`), and identifies VISE `xinput1_4.dll`, ReShade
//! `dxgi.dll`/`d3d12.dll`, ViceHook forwarders, and OptiScaler proxies.

use crate::clean;
use anyhow::{Result, bail, ensure};
use std::{fs, io::Read, path::Path};

const IMAGE_FILE_MACHINE_I386: u16 = 0x014C;
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_FILE_DLL: u16 = 0x2000;
const MAX_SNIFF_BYTES: u64 = 4 << 20; // 4 MiB bounded marker scan

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeArch {
    X64,
    X86,
    Other(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyIdentity {
    None,
    ViseXinput,
    ReShade,
    ViceHookForwarder,
    OptiScaler,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeInfo {
    pub arch: PeArch,
    pub is_dll: bool,
    pub identity: ProxyIdentity,
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|pair| pair == needle)
}

fn contains_utf16le(haystack: &[u8], ascii_needle: &str) -> bool {
    let mut wide = Vec::with_capacity(ascii_needle.len() * 2);
    for byte in ascii_needle.bytes() {
        wide.push(byte);
        wide.push(0);
    }
    contains_subslice(haystack, &wide)
}

pub fn inspect_bytes(raw_bytes: &[u8]) -> Result<PeInfo> {
    ensure!(
        raw_bytes.len() >= 0x40,
        "File is too small to be a Windows PE binary"
    );
    ensure!(
        &raw_bytes[0..2] == b"MZ",
        "Missing DOS MZ header (not a valid Windows DLL)"
    );
    let pe_off = u32::from_le_bytes(raw_bytes[0x3C..0x40].try_into().unwrap()) as usize;
    ensure!(
        pe_off >= 0x40
            && pe_off
                .checked_add(24)
                .is_some_and(|finish| finish <= raw_bytes.len()),
        "Corrupt or truncated PE header offset"
    );
    ensure!(
        &raw_bytes[pe_off..pe_off + 4] == b"PE\0\0",
        "Missing PE signature (not a valid Windows DLL)"
    );

    let machine = u16::from_le_bytes(raw_bytes[pe_off + 4..pe_off + 6].try_into().unwrap());
    let characteristics =
        u16::from_le_bytes(raw_bytes[pe_off + 22..pe_off + 24].try_into().unwrap());
    let arch = match machine {
        IMAGE_FILE_MACHINE_AMD64 => PeArch::X64,
        IMAGE_FILE_MACHINE_I386 => PeArch::X86,
        another => PeArch::Other(another),
    };
    let is_library = (characteristics & IMAGE_FILE_DLL) != 0;

    let scan = &raw_bytes[..raw_bytes.len().min(MAX_SNIFF_BYTES as usize)];
    let identity = if arch == PeArch::X64
        && is_library
        && contains_subslice(scan, b"vise_core_bootstrap")
        && contains_utf16le(scan, "VISE_XINPUT_NO_BOOTSTRAP")
    {
        ProxyIdentity::ViseXinput
    } else if contains_subslice(scan, b"ReShadeRegisterAddon")
        || contains_subslice(scan, b"ReShadeLogMessage")
        || (contains_subslice(scan, b"ReShade")
            && (contains_subslice(scan, b"D3D12CreateDevice")
                || contains_subslice(scan, b"CreateDXGIFactory")))
    {
        ProxyIdentity::ReShade
    } else if contains_utf16le(scan, "ViceHookLoader.log")
        && (contains_utf16le(scan, "ViceHook.dll") || contains_subslice(scan, b"ViceHook.dll"))
    {
        ProxyIdentity::ViceHookForwarder
    } else if contains_subslice(scan, b"OptiScaler") || contains_utf16le(scan, "OptiScaler.ini") {
        ProxyIdentity::OptiScaler
    } else {
        ProxyIdentity::None
    };

    Ok(PeInfo {
        arch,
        is_dll: is_library,
        identity,
    })
}

pub fn inspect_file(file_path: &Path) -> Result<PeInfo> {
    clean(file_path)?;
    let file = fs::File::open(file_path)?;
    ensure!(file.metadata()?.is_file(), "Target is not a regular file");
    let mut buffer = Vec::new();
    file.take(MAX_SNIFF_BYTES).read_to_end(&mut buffer)?;
    inspect_bytes(&buffer)
}

pub fn validate_x64_dll_bytes(raw_bytes: &[u8]) -> Result<PeInfo> {
    let details = inspect_bytes(raw_bytes)?;
    match details.arch {
        PeArch::X86 => bail!("32-bit x86 DLLs cannot load in 64-bit Velo (need 64-bit x64 build)"),
        PeArch::Other(another) => {
            bail!("Unsupported PE architecture 0x{another:04X} (expected 64-bit x64)")
        }
        PeArch::X64 => {}
    }
    ensure!(
        details.is_dll,
        "File is a Windows executable, not a DLL/plugin"
    );
    Ok(details)
}

pub fn validate_x64_dll(file_path: &Path) -> Result<PeInfo> {
    clean(file_path)?;
    let file = fs::File::open(file_path)?;
    ensure!(file.metadata()?.is_file(), "Target is not a regular file");
    let mut buffer = Vec::new();
    file.take(MAX_SNIFF_BYTES).read_to_end(&mut buffer)?;
    validate_x64_dll_bytes(&buffer)
}

pub fn is_vise_xinput_proxy(file_path: &Path) -> bool {
    inspect_file(file_path).is_ok_and(|details| details.identity == ProxyIdentity::ViseXinput)
}

pub fn is_reshade_dll(file_path: &Path) -> bool {
    inspect_file(file_path).is_ok_and(|details| {
        details.arch == PeArch::X64 && details.is_dll && details.identity == ProxyIdentity::ReShade
    })
}

pub fn is_vicehook_forwarder(file_path: &Path) -> bool {
    inspect_file(file_path)
        .is_ok_and(|details| details.identity == ProxyIdentity::ViceHookForwarder)
}

#[cfg(test)]
pub(crate) fn synthetic_pe(machine: u16, is_library: bool, payload: &[u8]) -> Vec<u8> {
    let mut buffer = vec![0u8; 0x80 + 24 + payload.len()];
    buffer[0..2].copy_from_slice(b"MZ");
    buffer[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    buffer[0x80..0x84].copy_from_slice(b"PE\0\0");
    buffer[0x84..0x86].copy_from_slice(&machine.to_le_bytes());
    let chars: u16 = if is_library { IMAGE_FILE_DLL } else { 0x0002 };
    buffer[0x80 + 22..0x80 + 24].copy_from_slice(&chars.to_le_bytes());
    buffer[0x80 + 24..].copy_from_slice(payload);
    buffer
}

#[cfg(test)]
pub(crate) fn synthetic_vise_xinput() -> Vec<u8> {
    let mut payload = b"vise_core_bootstrap\0".to_vec();
    for item in b"VISE_XINPUT_NO_BOOTSTRAP\0" {
        payload.push(*item);
        payload.push(0);
    }
    synthetic_pe(IMAGE_FILE_MACHINE_AMD64, true, &payload)
}

#[cfg(test)]
pub(crate) fn synthetic_reshade_dll() -> Vec<u8> {
    synthetic_pe(
        IMAGE_FILE_MACHINE_AMD64,
        true,
        b"ReShadeRegisterAddon\0D3D12CreateDevice\0",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pe_validates_x64_rejects_x86_and_corrupt() {
        let x64 = synthetic_pe(IMAGE_FILE_MACHINE_AMD64, true, b"hello");
        let details = validate_x64_dll_bytes(&x64).unwrap();
        assert_eq!(details.arch, PeArch::X64);
        assert!(details.is_dll);
        assert_eq!(details.identity, ProxyIdentity::None);

        let x86 = synthetic_pe(IMAGE_FILE_MACHINE_I386, true, b"hello");
        let error = validate_x64_dll_bytes(&x86).unwrap_err();
        assert!(format!("{error:#}").contains("32-bit"));

        let executable = synthetic_pe(IMAGE_FILE_MACHINE_AMD64, false, b"hello");
        assert!(validate_x64_dll_bytes(&executable).is_err());

        assert!(inspect_bytes(b"not a pe").is_err());
        assert!(inspect_bytes(&[b'M', b'Z', 0, 0]).is_err());
    }

    #[test]
    fn pe_identifies_vise_reshade_and_vicehook() {
        let vise = synthetic_vise_xinput();
        assert_eq!(
            validate_x64_dll_bytes(&vise).unwrap().identity,
            ProxyIdentity::ViseXinput
        );

        let reshade = synthetic_reshade_dll();
        assert_eq!(
            validate_x64_dll_bytes(&reshade).unwrap().identity,
            ProxyIdentity::ReShade
        );

        let mut vh_payload = Vec::new();
        for item in b"ViceHookLoader.log\0ViceHook.dll\0" {
            vh_payload.push(*item);
            vh_payload.push(0);
        }
        let vh = synthetic_pe(IMAGE_FILE_MACHINE_AMD64, true, &vh_payload);
        assert_eq!(
            validate_x64_dll_bytes(&vh).unwrap().identity,
            ProxyIdentity::ViceHookForwarder
        );
    }
}
