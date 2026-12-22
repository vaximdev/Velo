//! Runtime `NVTEX1` final-form texture store reader & request-log JSONL recorder.
//!
//! Strictly **default-OFF** behind two environment variables:
//! - `VELO_NVTEX_RECORD=<path.jsonl>`: append-only, buffered, lock-light deduplicated
//!   JSONL recorder emitting the exact `RequestLogEntry` schema expected by
//!   `native-vi-baker store-bake --request-log <path.jsonl>`. Never blocks streaming
//!   threads on disk I/O; flushes cleanly on shutdown.
//! - `VELO_NVTEX_STORE=<path.nvtex>`: read-only memory-mapped `NVTEX1` store reader.
//!   Verifies `NVTEX1\0\0` magic + header/index BLAKE3 checksums at startup and
//!   full-chain BLAKE3 + D3D12 `MipFootprint` invariants on lookup. On hit, copies
//!   pre-decoded, pre-untiled D3D12 linear-BCn subresources directly into upload
//!   memory, bypassing Xbox archive read, zlib inflate, BCPack decode, and Xbox
//!   `Layout::detile` / `untile_sw4kb`. Fails closed to the stock Xbox path on any
//!   missing, unsupported, or corrupt store/entry.
//!
//! **Codec note (`--locked`):** The workspace `Cargo.lock` includes `zlib-rs` (SIMD
//! AVX2/SSE4.2 inflate) and does **not** include a `zstd` crate. To preserve
//! `--locked` without mutating `Cargo.lock`, this runtime reader natively serves
//! `Compression::None` (zero-copy mmap slice) and `Compression::Zlib` (`zlib-rs`),
//! and fails closed cleanly to the stock Xbox path if an entry uses `Compression::Zstd`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, RwLock, mpsc};
use std::thread::Builder;
use std::thread::JoinHandle;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};

pub const NVTEX_MAGIC: &[u8; 8] = b"NVTEX1\0\0";
pub const NVTEX_VERSION: u32 = 1;
pub const HEADER_BYTES: usize = 64;
pub const ENTRY_MAGIC: &[u8; 4] = b"NVTE";
pub const INDEX_MAGIC: &[u8; 4] = b"NVIX";

/// Standard D3D12 `CopyTextureRegion` row-pitch alignment (256 bytes).
pub const D3D12_TEXTURE_DATA_PITCH_ALIGNMENT: u32 = 256;
/// Standard D3D12 `CopyTextureRegion` subresource placement alignment (512 bytes).
pub const D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT: u64 = 512;

pub const TEXTURE_KEY_BYTES: usize = 68;
pub const RECORD_HEADER_BYTES: usize = 156;
pub const MIP_FOOTPRINT_BYTES: usize = 72;
pub const INDEX_ENTRY_BYTES: usize = 160;

/// Bounded queue depth for the background JSONL recorder thread so streaming
/// threads never block on disk sync or flush.
const RECORDER_CHANNEL_CAP: usize = 4096;
/// Write buffer size for the append-only JSONL recorder (256 KiB).
const RECORDER_BUF_BYTES: usize = 256 << 10;

/// `NVTEX1` payload compression codec IDs (wire-compatible with `native-vi-baker`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Compression {
    None = 0,
    Zlib = 1,
    Zstd = 2,
}

impl Compression {
    pub fn from_u8(number: u8) -> Result<Self> {
        match number {
            0 => Ok(Self::None),
            1 => Ok(Self::Zlib),
            2 => Ok(Self::Zstd),
            another => bail!("unknown NVTEX1 compression codec id: {another}"),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Zlib => "zlib",
            Self::Zstd => "zstd",
        }
    }
}

/// Source asset encoding emitted into the JSONL request log (matches
/// `native-vi-asset-baker::texture_bake::InputEncoding` 1-to-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEncoding {
    RawTiled,
    ZlibTiled,
    Bcpack,
    ZlibBcpack,
}

impl InputEncoding {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RawTiled => "raw_tiled",
            Self::ZlibTiled => "zlib_tiled",
            Self::Bcpack => "bcpack",
            Self::ZlibBcpack => "zlib_bcpack",
        }
    }

    /// Maps DirectStorage request option flags (`zlib`, `bc` format 0..=7) to the
    /// exact `native-vi-baker` `InputEncoding`. Returns `None` for unsupported `bc > 7`.
    pub const fn from_dstorage_options(zlib: bool, bc: u8) -> Option<Self> {
        match (zlib, bc) {
            (false, 0) => Some(Self::RawTiled),
            (true, 0) => Some(Self::ZlibTiled),
            (false, 1..=7) => Some(Self::Bcpack),
            (true, 1..=7) => Some(Self::ZlibBcpack),
            _ => None,
        }
    }
}

/// Content-addressing key for an `NVTEX1` entry:
/// `(file_identity_hash, offset, raw_size, format, width, height, mips, swizzle_mode)`.
///
/// Exact 68-byte little-endian layout matching `native-vi-asset-baker/src/store.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureKey {
    pub file_identity_hash: [u8; 32],
    pub offset: u64,
    pub raw_size: u64,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub mips: u32,
    pub swizzle_mode: u32,
}

impl TextureKey {
    pub fn to_bytes(&self) -> [u8; TEXTURE_KEY_BYTES] {
        let mut buffer = [0u8; TEXTURE_KEY_BYTES];
        buffer[0..32].copy_from_slice(&self.file_identity_hash);
        buffer[32..40].copy_from_slice(&self.offset.to_le_bytes());
        buffer[40..48].copy_from_slice(&self.raw_size.to_le_bytes());
        buffer[48..52].copy_from_slice(&self.format.to_le_bytes());
        buffer[52..56].copy_from_slice(&self.width.to_le_bytes());
        buffer[56..60].copy_from_slice(&self.height.to_le_bytes());
        buffer[60..64].copy_from_slice(&self.mips.to_le_bytes());
        buffer[64..68].copy_from_slice(&self.swizzle_mode.to_le_bytes());
        buffer
    }

    pub fn from_bytes(buffer: &[u8]) -> Result<Self> {
        if buffer.len() < TEXTURE_KEY_BYTES {
            bail!(
                "truncated TextureKey: {} < {TEXTURE_KEY_BYTES}",
                buffer.len()
            );
        }
        let mut file_identity_hash = [0u8; 32];
        file_identity_hash.copy_from_slice(&buffer[0..32]);
        Ok(Self {
            file_identity_hash,
            offset: u64::from_le_bytes(buffer[32..40].try_into().unwrap()),
            raw_size: u64::from_le_bytes(buffer[40..48].try_into().unwrap()),
            format: u32::from_le_bytes(buffer[48..52].try_into().unwrap()),
            width: u32::from_le_bytes(buffer[52..56].try_into().unwrap()),
            height: u32::from_le_bytes(buffer[56..60].try_into().unwrap()),
            mips: u32::from_le_bytes(buffer[60..64].try_into().unwrap()),
            swizzle_mode: u32::from_le_bytes(buffer[64..68].try_into().unwrap()),
        })
    }

    pub fn key_hash(&self) -> [u8; 32] {
        *blake3::hash(&self.to_bytes()).as_bytes()
    }
}

/// Exact D3D12 `D3D12_PLACED_SUBRESOURCE_FOOTPRINT` layout + per-mip BLAKE3 hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MipFootprint {
    pub mip_level: u32,
    pub width_texels: u32,
    pub height_texels: u32,
    pub width_blocks: u32,
    pub height_blocks: u32,
    pub row_pitch: u32,
    pub subresource_offset: u64,
    pub subresource_size: u64,
    pub mip_blake3: [u8; 32],
}

impl MipFootprint {
    pub fn from_bytes(buffer: &[u8]) -> Result<Self> {
        if buffer.len() < MIP_FOOTPRINT_BYTES {
            bail!(
                "truncated MipFootprint: {} < {MIP_FOOTPRINT_BYTES}",
                buffer.len()
            );
        }
        let mut mip_blake3 = [0u8; 32];
        mip_blake3.copy_from_slice(&buffer[40..72]);
        Ok(Self {
            mip_level: u32::from_le_bytes(buffer[0..4].try_into().unwrap()),
            width_texels: u32::from_le_bytes(buffer[4..8].try_into().unwrap()),
            height_texels: u32::from_le_bytes(buffer[8..12].try_into().unwrap()),
            width_blocks: u32::from_le_bytes(buffer[12..16].try_into().unwrap()),
            height_blocks: u32::from_le_bytes(buffer[16..20].try_into().unwrap()),
            row_pitch: u32::from_le_bytes(buffer[20..24].try_into().unwrap()),
            subresource_offset: u64::from_le_bytes(buffer[24..32].try_into().unwrap()),
            subresource_size: u64::from_le_bytes(buffer[32..40].try_into().unwrap()),
            mip_blake3,
        })
    }
}

/// Compact fixed-size entry inside the `NVIX` tail index table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexEntry {
    pub key_hash: [u8; 32],
    pub key: TextureKey,
    pub record_offset: u64,
    pub payload_offset: u64,
    pub uncompressed_size: u64,
    pub stored_size: u64,
    pub codec: Compression,
    pub mip_count: u16,
    pub full_chain_blake3_prefix: [u8; 24],
}

impl IndexEntry {
    pub fn from_bytes(buffer: &[u8]) -> Result<Self> {
        if buffer.len() < INDEX_ENTRY_BYTES {
            bail!(
                "truncated IndexEntry: {} < {INDEX_ENTRY_BYTES}",
                buffer.len()
            );
        }
        let mut key_hash = [0u8; 32];
        key_hash.copy_from_slice(&buffer[0..32]);
        let lookup_key = TextureKey::from_bytes(&buffer[32..100])?;
        let mut full_chain_blake3_prefix = [0u8; 24];
        full_chain_blake3_prefix.copy_from_slice(&buffer[136..160]);
        Ok(Self {
            key_hash,
            key: lookup_key,
            record_offset: u64::from_le_bytes(buffer[100..108].try_into().unwrap()),
            payload_offset: u64::from_le_bytes(buffer[108..116].try_into().unwrap()),
            uncompressed_size: u64::from_le_bytes(buffer[116..124].try_into().unwrap()),
            stored_size: u64::from_le_bytes(buffer[124..132].try_into().unwrap()),
            codec: Compression::from_u8(buffer[132])?,
            mip_count: u16::from_le_bytes(buffer[134..136].try_into().unwrap()),
            full_chain_blake3_prefix,
        })
    }
}

/// Parsed `NVTE` record header + D3D12 footprints from an `NVTEX1` store.
#[derive(Debug, Clone)]
pub struct StoredEntry {
    pub key: TextureKey,
    pub key_hash: [u8; 32],
    pub codec: Compression,
    pub footprints: Vec<MipFootprint>,
    pub uncompressed_size: u64,
    pub stored_size: u64,
    pub full_chain_blake3: [u8; 32],
    pub record_offset: u64,
    pub payload_offset: u64,
}

/// Zero-copy borrowed slice (for `Compression::None`) or owned decompressed
/// buffer (for `Compression::Zlib`) holding a verified linear D3D12 mip chain.
#[derive(Debug)]
pub enum LinearChain<'a> {
    Borrowed(&'a [u8]),
    Owned(Vec<u8>),
}

impl AsRef<[u8]> for LinearChain<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Borrowed(slice) => slice,
            Self::Owned(buffer) => buffer.as_slice(),
        }
    }
}

/// Outcome of a verified `NVTEX1` store lookup.
#[derive(Debug)]
pub enum LookupResult<'a> {
    /// Entry not present in the store (normal cache miss -> stock Xbox path).
    Miss,
    /// Entry present, decompressed, footprint-validated, and BLAKE3-verified.
    Hit {
        entry: StoredEntry,
        linear: LinearChain<'a>,
    },
    /// Entry corrupt, truncated, mismatched, or using an unsupported codec (`zstd`).
    /// Callers MUST fail closed cleanly back to the stock Xbox path.
    CorruptOrUnsupported(String),
}

/// Host file path + 32-byte BLAKE3 file identity hash cached once on
/// `IDStorageFactory::OpenFile` when `nvtex_store::is_active()`.
#[derive(Debug, Clone)]
pub struct FileIdentity {
    pub path: Box<str>,
    pub hash: [u8; 32],
}

impl FileIdentity {
    /// Computes the exact same `file_identity_hash` as
    /// `native-vi-asset-baker::texture_bake::compute_file_identity_hash`:
    /// `BLAKE3(canonical_path || file_size_le || mtime_ns_le)`.
    pub fn from_open_file(host_path: &str, file: &File) -> Option<Self> {
        let meta = file.metadata().ok()?;
        let path_obj = Path::new(host_path);
        let canonical = fs::canonicalize(path_obj).unwrap_or_else(|_| path_obj.to_path_buf());
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
            .map_or(0u128, |value| value.as_nanos());
        let mut hasher = blake3::Hasher::new();
        hasher.update(canonical.to_string_lossy().as_bytes());
        hasher.update(&meta.len().to_le_bytes());
        hasher.update(&mtime_ns.to_le_bytes());
        Some(Self {
            path: host_path.into(),
            hash: *hasher.finalize().as_bytes(),
        })
    }

    /// Computes `FileIdentity` from a filesystem path directly.
    pub fn from_path(file_path: &Path) -> Result<Self> {
        let file = File::open(file_path)
            .with_context(|| format!("opening file for identity hash: {}", file_path.display()))?;
        let display = file_path.to_string_lossy();
        Self::from_open_file(&display, &file)
            .ok_or_else(|| anyhow::anyhow!("stat failed for {}", file_path.display()))
    }
}

/// Fast SIMD-accelerated zlib inflate (with RFC 1950 header) verifying exact
/// output length and clean `StreamEnd` (matches `native-vi-baker/src/store.rs`).
pub fn inflate_zlib_exact(source: &[u8], expected_length: usize) -> Result<Vec<u8>> {
    let mut current_state = zlib_rs::Inflate::new(true, 15);
    let mut output = Vec::new();
    output
        .try_reserve_exact(expected_length)
        .map_err(|this_error| {
            anyhow::anyhow!(
                "NVTEX1 zlib inflate allocation failed for {expected_length} bytes: {this_error}"
            )
        })?;
    output.resize(expected_length, 0);
    let (mut in_position, mut out_position) = (0usize, 0usize);
    loop {
        if out_position == expected_length {
            let mut extra = [0u8; 1];
            let status = current_state
                .decompress(
                    &source[in_position..],
                    &mut extra,
                    zlib_rs::InflateFlush::NoFlush,
                )
                .map_err(|this_error| anyhow::anyhow!("zlib_rs error: {this_error:?}"))?;
            if status == zlib_rs::Status::StreamEnd
                && current_state.total_out() as usize == expected_length
            {
                return Ok(output);
            }
            bail!(
                "NVTEX1 zlib inflate did not reach StreamEnd at expected length {expected_length} \
                 (status={status:?}, total_out={})",
                current_state.total_out()
            );
        }
        let status = current_state
            .decompress(
                &source[in_position..],
                &mut output[out_position..],
                zlib_rs::InflateFlush::NoFlush,
            )
            .map_err(|this_error| anyhow::anyhow!("zlib_rs error: {this_error:?}"))?;
        let next_in = current_state.total_in() as usize;
        let next_out = current_state.total_out() as usize;
        match status {
            zlib_rs::Status::StreamEnd => {
                if next_out != expected_length {
                    bail!(
                        "NVTEX1 zlib inflate truncated: got {next_out}, expected {expected_length}"
                    );
                }
                return Ok(output);
            }
            zlib_rs::Status::Ok if next_in != in_position || next_out != out_position => {
                in_position = next_in;
                out_position = next_out;
            }
            zlib_rs::Status::Ok | zlib_rs::Status::BufError => {
                bail!(
                    "NVTEX1 zlib inflate stalled at in={in_position}/{}, out={out_position}/{expected_length}",
                    source.len()
                );
            }
        }
    }
}

/// Read-only memory-mapped backing for an `NVTEX1` store.
#[cfg(windows)]
struct StoreBacking {
    mapping: windows_sys::Win32::Foundation::HANDLE,
    view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

// SAFETY: Read-only fixed file mapping; `as_slice` hands out shared immutable
// slices only, and `Drop` unmaps only after all references have ended.
#[cfg(windows)]
unsafe impl Send for StoreBacking {}
#[cfg(windows)]
unsafe impl Sync for StoreBacking {}

#[cfg(windows)]
impl StoreBacking {
    fn open(file_path: &Path) -> Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
        };

        let file = File::open(file_path)
            .with_context(|| format!("opening NVTEX1 store at {}", file_path.display()))?;
        let file_length = file
            .metadata()
            .with_context(|| format!("stat NVTEX1 store at {}", file_path.display()))?
            .len();
        if file_length < HEADER_BYTES as u64 {
            bail!("NVTEX1 store truncated: {file_length} < {HEADER_BYTES}");
        }
        let length = usize::try_from(file_length).map_err(|_| {
            anyhow::anyhow!("NVTEX1 store size exceeds address space: {file_length}")
        })?;

        let mapping = unsafe {
            CreateFileMappingW(
                file.as_raw_handle().cast(),
                ptr::null(),
                PAGE_READONLY,
                (file_length >> 32) as u32,
                file_length as u32,
                ptr::null(),
            )
        };
        if mapping.is_null() {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("CreateFileMappingW failed for {}", file_path.display()));
        }
        let resource_view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, length) };
        if resource_view.Value.is_null() {
            let error = std::io::Error::last_os_error();
            // SAFETY: `mapping` was created above and is valid.
            unsafe { CloseHandle(mapping) };
            return Err(error)
                .with_context(|| format!("MapViewOfFile failed for {}", file_path.display()));
        }
        Ok(Self {
            mapping,
            view: resource_view,
            len: length,
        })
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
        // SAFETY: `view.Value` is a valid read-only mapping of `self.len` bytes
        // for the lifetime of `self`.
        unsafe { std::slice::from_raw_parts(self.view.Value.cast::<u8>(), self.len) }
    }
}

#[cfg(windows)]
impl Drop for StoreBacking {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        // SAFETY: `view` and `mapping` were created in `StoreBacking::open`
        // and are released once here.
        unsafe {
            UnmapViewOfFile(self.view);
            CloseHandle(self.mapping);
        }
    }
}

#[cfg(not(windows))]
struct StoreBacking(Vec<u8>);

#[cfg(not(windows))]
impl StoreBacking {
    fn open(file_path: &Path) -> Result<Self> {
        let payload = fs::read(file_path)
            .with_context(|| format!("reading NVTEX1 store at {}", file_path.display()))?;
        if payload.len() < HEADER_BYTES {
            bail!("NVTEX1 store truncated: {} < {HEADER_BYTES}", payload.len());
        }
        Ok(Self(payload))
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

/// Thread-safe, zero-copy memory-mapped `NVTEX1` reader.
///
/// All integrity verification (magic, version, index BLAKE3 checksum, bounds)
/// runs eagerly in [`Self::open`]. Per-entry lookups are completely lock-free.
pub struct NvTexStoreReader {
    backing: StoreBacking,
    pub default_codec: Compression,
    entries: Vec<IndexEntry>,
    by_hash: HashMap<[u8; 32], usize>,
}

impl NvTexStoreReader {
    pub fn open(file_path: &Path) -> Result<Self> {
        let backing = StoreBacking::open(file_path)?;
        let data = backing.as_slice();
        if data.len() < HEADER_BYTES {
            bail!("NVTEX1 store truncated: {} < {HEADER_BYTES}", data.len());
        }
        if &data[0..8] != NVTEX_MAGIC {
            bail!("invalid NVTEX1 magic");
        }
        let version = u32::from_le_bytes(data[8..12].try_into().unwrap());
        if version != NVTEX_VERSION {
            bail!("unsupported NVTEX1 version: {version}");
        }
        let default_codec_raw = u32::from_le_bytes(data[12..16].try_into().unwrap());
        let default_codec_u8 = u8::try_from(default_codec_raw)
            .map_err(|_| anyhow::anyhow!("invalid NVTEX1 default codec: {default_codec_raw}"))?;
        let default_codec = Compression::from_u8(default_codec_u8)?;

        let entry_count = usize::try_from(u64::from_le_bytes(data[16..24].try_into().unwrap()))
            .map_err(|_| anyhow::anyhow!("NVTEX1 entry_count overflow"))?;
        let index_offset = usize::try_from(u64::from_le_bytes(data[24..32].try_into().unwrap()))
            .map_err(|_| anyhow::anyhow!("NVTEX1 index_offset overflow"))?;
        let index_bytes = usize::try_from(u64::from_le_bytes(data[32..40].try_into().unwrap()))
            .map_err(|_| anyhow::anyhow!("NVTEX1 index_bytes overflow"))?;
        let expected_index_hash = &data[40..64];

        let index_end = index_offset
            .checked_add(index_bytes)
            .ok_or_else(|| anyhow::anyhow!("NVTEX1 index range overflow"))?;
        let index_slice = data
            .get(index_offset..index_end)
            .ok_or_else(|| anyhow::anyhow!("NVTEX1 index out of bounds"))?;
        let actual_index_hash = blake3::hash(index_slice);
        if &actual_index_hash.as_bytes()[..24] != expected_index_hash {
            bail!("NVTEX1 index checksum mismatch (store header/index corrupted)");
        }
        if index_slice.len() < 12 || &index_slice[0..4] != INDEX_MAGIC {
            bail!("invalid NVIX index magic");
        }
        let index_count =
            usize::try_from(u64::from_le_bytes(index_slice[4..12].try_into().unwrap()))
                .map_err(|_| anyhow::anyhow!("NVIX entry count overflow"))?;
        if index_count != entry_count {
            bail!("NVTEX1 entry count mismatch: header={entry_count}, index={index_count}");
        }
        let expected_index_bytes = entry_count
            .checked_mul(INDEX_ENTRY_BYTES)
            .and_then(|value| value.checked_add(12))
            .ok_or_else(|| anyhow::anyhow!("NVTEX1 index size overflow"))?;
        if index_slice.len() != expected_index_bytes {
            bail!(
                "NVTEX1 index size mismatch: got {}, expected {expected_index_bytes}",
                index_slice.len()
            );
        }

        let mut entries = Vec::with_capacity(entry_count);
        let mut by_hash = HashMap::with_capacity(entry_count);
        for this_index in 0..entry_count {
            let off = 12 + this_index * INDEX_ENTRY_BYTES;
            let record = IndexEntry::from_bytes(&index_slice[off..off + INDEX_ENTRY_BYTES])?;
            if record.key.key_hash() != record.key_hash {
                bail!("NVIX entry {this_index} key_hash does not match TextureKey");
            }
            let payload_end = (record.payload_offset as usize)
                .checked_add(record.stored_size as usize)
                .ok_or_else(|| anyhow::anyhow!("NVIX entry {this_index} payload range overflow"))?;
            if record.record_offset as usize >= index_offset || payload_end > index_offset {
                bail!("NVIX entry {this_index} points outside data region");
            }
            by_hash.insert(record.key_hash, this_index);
            entries.push(record);
        }

        Ok(Self {
            backing,
            default_codec,
            entries,
            by_hash,
        })
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn file_size(&self) -> usize {
        self.backing.as_slice().len()
    }

    #[inline]
    pub fn get_index(&self, key_hash: &[u8; 32]) -> Option<&IndexEntry> {
        self.by_hash.get(key_hash).map(|&item| &self.entries[item])
    }

    fn read_entry_at(&self, record_offset: u64) -> Result<StoredEntry> {
        let data = self.backing.as_slice();
        let off = usize::try_from(record_offset)
            .map_err(|_| anyhow::anyhow!("NVTE record_offset overflow"))?;
        let header_end = off
            .checked_add(RECORD_HEADER_BYTES)
            .ok_or_else(|| anyhow::anyhow!("NVTE header range overflow"))?;
        let header = data
            .get(off..header_end)
            .ok_or_else(|| anyhow::anyhow!("NVTE record header out of bounds"))?;
        if &header[0..4] != ENTRY_MAGIC {
            bail!("invalid NVTE record magic at offset {record_offset}");
        }
        let codec = Compression::from_u8(header[4])?;
        let mip_count = u16::from_le_bytes(header[6..8].try_into().unwrap()) as usize;
        let lookup_key = TextureKey::from_bytes(&header[8..76])?;
        let mut key_hash = [0u8; 32];
        key_hash.copy_from_slice(&header[76..108]);
        let uncompressed_size = u64::from_le_bytes(header[108..116].try_into().unwrap());
        let stored_size = u64::from_le_bytes(header[116..124].try_into().unwrap());
        let mut full_chain_blake3 = [0u8; 32];
        full_chain_blake3.copy_from_slice(&header[124..156]);

        let fp_bytes = mip_count
            .checked_mul(MIP_FOOTPRINT_BYTES)
            .ok_or_else(|| anyhow::anyhow!("NVTE footprints size overflow"))?;
        let fp_end = header_end
            .checked_add(fp_bytes)
            .ok_or_else(|| anyhow::anyhow!("NVTE footprints end overflow"))?;
        let fp_slice = data
            .get(header_end..fp_end)
            .ok_or_else(|| anyhow::anyhow!("NVTE mip footprints out of bounds"))?;

        let mut footprints = Vec::with_capacity(mip_count);
        for this_index in 0..mip_count {
            let p = this_index * MIP_FOOTPRINT_BYTES;
            let fp = MipFootprint::from_bytes(&fp_slice[p..p + MIP_FOOTPRINT_BYTES])?;
            if fp.mip_level != this_index as u32 {
                bail!(
                    "NVTE mip_level mismatch at index {this_index}: got {}",
                    fp.mip_level
                );
            }
            if fp.row_pitch == 0 || fp.row_pitch % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT != 0 {
                bail!(
                    "NVTE mip {this_index} row_pitch {} violates 256-byte D3D12 alignment",
                    fp.row_pitch
                );
            }
            if fp.subresource_offset % D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT != 0 {
                bail!(
                    "NVTE mip {this_index} subresource_offset {} violates 512-byte D3D12 alignment",
                    fp.subresource_offset
                );
            }
            let expected_sub = u64::from(fp.row_pitch)
                .checked_mul(u64::from(fp.height_blocks))
                .ok_or_else(|| {
                    anyhow::anyhow!("NVTE mip {this_index} subresource_size overflow")
                })?;
            if fp.subresource_size != expected_sub {
                bail!(
                    "NVTE mip {this_index} subresource_size {} != row_pitch*height_blocks ({expected_sub})",
                    fp.subresource_size
                );
            }
            let sub_end = fp
                .subresource_offset
                .checked_add(fp.subresource_size)
                .ok_or_else(|| anyhow::anyhow!("NVTE mip {this_index} range overflow"))?;
            if sub_end > uncompressed_size {
                bail!(
                    "NVTE mip {this_index} extends past uncompressed_size ({sub_end} > {uncompressed_size})"
                );
            }
            footprints.push(fp);
        }

        let stored_usize = usize::try_from(stored_size)
            .map_err(|_| anyhow::anyhow!("NVTE stored_size overflow"))?;
        let payload_end = fp_end
            .checked_add(stored_usize)
            .ok_or_else(|| anyhow::anyhow!("NVTE payload end overflow"))?;
        if payload_end > data.len() {
            bail!("NVTE payload out of bounds at offset {fp_end}");
        }

        Ok(StoredEntry {
            key: lookup_key,
            key_hash,
            codec,
            footprints,
            uncompressed_size,
            stored_size,
            full_chain_blake3,
            record_offset,
            payload_offset: fp_end as u64,
        })
    }

    /// Looks up `key`, validates record metadata & footprints, decompresses
    /// (`none` zero-copy or `zlib` via `zlib-rs`), and verifies full-chain BLAKE3.
    pub fn lookup_verified(&self, lookup_key: &TextureKey) -> LookupResult<'_> {
        let key_hash = lookup_key.key_hash();
        let Some(index) = self.get_index(&key_hash) else {
            return LookupResult::Miss;
        };
        if index.key != *lookup_key {
            return LookupResult::CorruptOrUnsupported(
                "NVIX index key mismatch on hash collision or corruption".into(),
            );
        }
        let record = match self.read_entry_at(index.record_offset) {
            Ok(entry_at) => entry_at,
            Err(error) => return LookupResult::CorruptOrUnsupported(format!("{error:#}")),
        };
        if record.key_hash != key_hash || record.key != *lookup_key {
            return LookupResult::CorruptOrUnsupported(
                "NVTE record key/hash disagrees with lookup key".into(),
            );
        }
        if record.uncompressed_size != index.uncompressed_size
            || record.stored_size != index.stored_size
            || record.codec != index.codec
            || record.payload_offset != index.payload_offset
            || record.footprints.len() != index.mip_count as usize
        {
            return LookupResult::CorruptOrUnsupported(
                "NVTE record header disagrees with checksummed NVIX index".into(),
            );
        }
        if record.footprints.len() != lookup_key.mips as usize {
            return LookupResult::CorruptOrUnsupported(format!(
                "NVTE mip count {} != requested {}",
                record.footprints.len(),
                lookup_key.mips
            ));
        }
        if record.full_chain_blake3[..24] != index.full_chain_blake3_prefix {
            return LookupResult::CorruptOrUnsupported(
                "NVTE full_chain_blake3 disagrees with NVIX index".into(),
            );
        }

        let begin = record.payload_offset as usize;
        let finish = begin + record.stored_size as usize;
        let encoded = &self.backing.as_slice()[begin..finish];
        let expected_length = match usize::try_from(record.uncompressed_size) {
            Ok(n) => n,
            Err(_) => {
                return LookupResult::CorruptOrUnsupported(
                    "NVTE uncompressed_size exceeds address space".into(),
                );
            }
        };

        let linear = match record.codec {
            Compression::None => {
                if encoded.len() != expected_length {
                    return LookupResult::CorruptOrUnsupported(format!(
                        "NVTEX1 uncompressed payload length mismatch: got {}, expected {expected_length}",
                        encoded.len()
                    ));
                }
                LinearChain::Borrowed(encoded)
            }
            Compression::Zlib => match inflate_zlib_exact(encoded, expected_length) {
                Ok(buffer) => LinearChain::Owned(buffer),
                Err(error) => return LookupResult::CorruptOrUnsupported(format!("{error:#}")),
            },
            Compression::Zstd => {
                return LookupResult::CorruptOrUnsupported(
                    "NVTEX1 zstd codec is unsupported in --locked runtime build \
                     (bake with --compress none or --compress zlib)"
                        .into(),
                );
            }
        };

        let actual = *blake3::hash(linear.as_ref()).as_bytes();
        if actual != record.full_chain_blake3 {
            return LookupResult::CorruptOrUnsupported(format!(
                "NVTEX1 full-chain BLAKE3 mismatch for key {}: expected {}, got {}",
                hex_encode(&record.key_hash[..8]),
                hex_encode(&record.full_chain_blake3[..8]),
                hex_encode(&actual[..8]),
            ));
        }

        LookupResult::Hit {
            entry: record,
            linear,
        }
    }
}

/// Copies one verified mip level from a linear `NVTEX1` chain into a caller-owned
/// D3D12 upload subresource buffer, strictly respecting `dst_total_bytes` (so the
/// final row never overruns `GetCopyableFootprints`'s `(rows-1)*RowPitch + row_bytes`).
///
/// # Safety
/// `dst_ptr` must be valid for writes of `dst_total_bytes` bytes and non-overlapping
/// with `linear`.
pub unsafe fn copy_mip_into_upload(
    mip_footprint: &MipFootprint,
    linear: &[u8],
    target_pointer: *mut u8,
    target_row_pitch: u32,
    target_rows: u32,
    target_row_bytes: u64,
    target_total_bytes: u64,
) -> Result<u64> {
    if mip_footprint.height_blocks != target_rows {
        bail!(
            "mip {} row count mismatch: store={} vs d3d12={target_rows}",
            mip_footprint.mip_level,
            mip_footprint.height_blocks
        );
    }
    if target_rows == 0 || target_row_bytes == 0 {
        return Ok(0);
    }
    if target_row_bytes > u64::from(mip_footprint.row_pitch)
        || target_row_bytes > u64::from(target_row_pitch)
    {
        bail!(
            "mip {} row_bytes {target_row_bytes} exceeds row_pitch (store={}, d3d12={target_row_pitch})",
            mip_footprint.mip_level,
            mip_footprint.row_pitch
        );
    }
    let minimum_target_bytes = u64::from(target_rows - 1)
        .checked_mul(u64::from(target_row_pitch))
        .and_then(|value| value.checked_add(target_row_bytes))
        .ok_or_else(|| anyhow::anyhow!("d3d12 footprint size overflow"))?;
    if target_total_bytes < minimum_target_bytes {
        bail!(
            "mip {} dst_total_bytes {target_total_bytes} < required {minimum_target_bytes}",
            mip_footprint.mip_level
        );
    }

    let source_start = usize::try_from(mip_footprint.subresource_offset)
        .map_err(|_| anyhow::anyhow!("subresource_offset overflow"))?;
    let source_size = usize::try_from(mip_footprint.subresource_size)
        .map_err(|_| anyhow::anyhow!("subresource_size overflow"))?;
    let source_end = source_start
        .checked_add(source_size)
        .ok_or_else(|| anyhow::anyhow!("src range overflow"))?;
    let source = linear.get(source_start..source_end).ok_or_else(|| {
        anyhow::anyhow!(
            "mip {} slice out of bounds in linear chain",
            mip_footprint.mip_level
        )
    })?;

    if mip_footprint.row_pitch == target_row_pitch {
        let copy_length = usize::try_from(target_total_bytes.min(mip_footprint.subresource_size))
            .map_err(|_| anyhow::anyhow!("copy_len overflow"))?;
        // SAFETY: caller guarantees `dst_ptr` is valid for `dst_total_bytes >= copy_len`
        // bytes and non-overlapping with `src`.
        unsafe {
            ptr::copy_nonoverlapping(source.as_ptr(), target_pointer, copy_length);
        }
        Ok(copy_length as u64)
    } else {
        let source_pitch = mip_footprint.row_pitch as usize;
        let target_pitch = target_row_pitch as usize;
        let row_bytes =
            usize::try_from(target_row_bytes).map_err(|_| anyhow::anyhow!("row_bytes overflow"))?;
        for table_row in 0..target_rows as usize {
            let s_off = table_row * source_pitch;
            let d_off = table_row * target_pitch;
            // SAFETY: checked `dst_total_bytes >= (dst_rows-1)*dst_pitch + row_bytes`
            // and `src.len() == dst_rows * src_pitch`.
            unsafe {
                ptr::copy_nonoverlapping(
                    source.as_ptr().add(s_off),
                    target_pointer.add(d_off),
                    row_bytes,
                );
            }
        }
        Ok(u64::from(target_rows) * target_row_bytes)
    }
}

/// One record emitted to `VELO_NVTEX_RECORD=<path.jsonl>`, matching
/// `native-vi-asset-baker/src/texture_bake.rs::RequestLogEntry` 1-to-1.
#[derive(Debug, Clone)]
pub struct RequestLogRecord<'a> {
    pub file_path: &'a str,
    pub file_identity_hash: [u8; 32],
    pub offset: u64,
    pub raw_size: u64,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub mips: u32,
    pub swizzle_mode: u32,
    pub encoding: InputEncoding,
    pub bcpack_format: Option<u8>,
    pub intermediate_size: Option<usize>,
}

/// Formats a `RequestLogRecord` as a single JSONL line (without trailing `\n`)
/// accepted verbatim by `native-vi-baker store-bake --request-log <jsonl>`.
pub fn format_request_log_jsonl(record: &RequestLogRecord<'_>) -> String {
    let mut with_capacity_result = String::with_capacity(256);
    with_capacity_result.push_str("{\"file_path\":\"");
    push_json_escaped(&mut with_capacity_result, record.file_path);
    with_capacity_result.push_str("\",\"file_identity_hash\":\"");
    with_capacity_result.push_str(&hex_encode(&record.file_identity_hash));
    with_capacity_result.push_str("\",\"offset\":");
    with_capacity_result.push_str(&record.offset.to_string());
    with_capacity_result.push_str(",\"raw_size\":");
    with_capacity_result.push_str(&record.raw_size.to_string());
    with_capacity_result.push_str(",\"format\":\"");
    with_capacity_result.push_str(&format_name_for_log(record.format));
    with_capacity_result.push_str("\",\"width\":");
    with_capacity_result.push_str(&record.width.to_string());
    with_capacity_result.push_str(",\"height\":");
    with_capacity_result.push_str(&record.height.to_string());
    with_capacity_result.push_str(",\"mips\":");
    with_capacity_result.push_str(&record.mips.to_string());
    with_capacity_result.push_str(",\"swizzle_mode\":\"");
    with_capacity_result.push_str(&swizzle_name_for_log(record.swizzle_mode));
    with_capacity_result.push_str("\",\"encoding\":\"");
    with_capacity_result.push_str(record.encoding.as_str());
    with_capacity_result.push('"');
    if let Some(bc) = record.bcpack_format {
        with_capacity_result.push_str(",\"bcpack_format\":");
        with_capacity_result.push_str(&bc.to_string());
    }
    if let Some(inter) = record.intermediate_size {
        with_capacity_result.push_str(",\"intermediate_size\":");
        with_capacity_result.push_str(&inter.to_string());
    }
    with_capacity_result.push('}');
    with_capacity_result
}

/// Maps DXGI format id to the canonical name parsed by `native-vi-baker`'s
/// `parse_dxgi_format` (falling back to numeric DXGI id string for custom formats).
pub fn format_name_for_log(dxgi: u32) -> Cow<'static, str> {
    match dxgi {
        28 => Cow::Borrowed("R8G8B8A8_UNORM"),
        29 => Cow::Borrowed("R8G8B8A8_UNORM_SRGB"),
        71 => Cow::Borrowed("BC1_UNORM"),
        72 => Cow::Borrowed("BC1_UNORM_SRGB"),
        74 => Cow::Borrowed("BC2_UNORM"),
        77 => Cow::Borrowed("BC3_UNORM"),
        78 => Cow::Borrowed("BC3_UNORM_SRGB"),
        80 => Cow::Borrowed("BC4_UNORM"),
        81 => Cow::Borrowed("BC4_SNORM"),
        83 => Cow::Borrowed("BC5_UNORM"),
        84 => Cow::Borrowed("BC5_SNORM"),
        95 => Cow::Borrowed("BC6H_UF16"),
        96 => Cow::Borrowed("BC6H_SF16"),
        98 => Cow::Borrowed("BC7_UNORM"),
        99 => Cow::Borrowed("BC7_UNORM_SRGB"),
        another => Cow::Owned(another.to_string()),
    }
}

/// Maps Xbox GFX10 swizzle mode id to the canonical name parsed by
/// `native-vi-baker`'s `parse_swizzle` (falling back to numeric id string).
pub fn swizzle_name_for_log(swizzle: u32) -> Cow<'static, str> {
    match swizzle {
        0 => Cow::Borrowed("LINEAR"),
        1 => Cow::Borrowed("SW_256B_S"),
        2 => Cow::Borrowed("SW_256B_D"),
        5 => Cow::Borrowed("SW_4KB_S"),
        6 => Cow::Borrowed("SW_4KB_D"),
        9 => Cow::Borrowed("SW_64KB_S"),
        10 => Cow::Borrowed("SW_64KB_D"),
        another => Cow::Owned(another.to_string()),
    }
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
            this_character => contents.push(this_character),
        }
    }
}

pub fn hex_encode(raw_bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut with_capacity_result = String::with_capacity(raw_bytes.len() * 2);
    for &byte in raw_bytes {
        with_capacity_result.push(HEX[(byte >> 4) as usize] as char);
        with_capacity_result.push(HEX[(byte & 0xf) as usize] as char);
    }
    with_capacity_result
}

enum RecordMsg {
    Line(String),
    Flush(mpsc::SyncSender<()>),
}

/// Append-only, buffered, lock-light deduplicated JSONL request-log recorder.
///
/// Streaming threads only perform an in-memory `key_hash` dedup lookup and a
/// non-blocking `try_send`; all file writes and flushes run on a single
/// background writer thread.
pub struct NvTexRecorder {
    seen: Mutex<HashSet<[u8; 32]>>,
    tx: RwLock<Option<mpsc::SyncSender<RecordMsg>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    recorded: AtomicU64,
    deduped: AtomicU64,
    dropped: AtomicU64,
}

impl NvTexRecorder {
    pub fn open(file_path: &Path) -> Result<Self> {
        if let Some(parent) = file_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "creating parent dir for NVTEX record log {}",
                    file_path.display()
                )
            })?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(file_path)
            .with_context(|| format!("opening NVTEX record log at {}", file_path.display()))?;
        let (tx, rx) = mpsc::sync_channel::<RecordMsg>(RECORDER_CHANNEL_CAP);
        let worker_thread = Builder::new()
            .name("nvtex-record".into())
            .spawn(move || {
                let mut writer = BufWriter::with_capacity(RECORDER_BUF_BYTES, file);
                let mut write_failed = false;
                let mut is_dirty = false;
                let mut waiting = rx.recv().ok();
                while let Some(notice) = waiting {
                    match notice {
                        RecordMsg::Line(text_line) => {
                            if !write_failed {
                                if writer.write_all(text_line.as_bytes()).is_err()
                                    || writer.write_all(b"\n").is_err()
                                {
                                    write_failed = true;
                                    is_dirty = false;
                                    tracing::warn!(
                                        "nvtex: request-log write failed; dropping subsequent records"
                                    );
                                } else {
                                    is_dirty = true;
                                }
                            }
                        }
                        RecordMsg::Flush(ack) => {
                            if !write_failed && is_dirty {
                                let _ = writer.flush();
                                is_dirty = false;
                            }
                            let _ = ack.send(());
                        }
                    }
                    // Coalesce bursts in the 256 KiB BufWriter, then flush as soon as the queue goes idle.
                    waiting = match rx.try_recv() {
                        Ok(following) => Some(following),
                        Err(mpsc::TryRecvError::Empty) => {
                            if !write_failed && is_dirty {
                                let _ = writer.flush();
                                is_dirty = false;
                            }
                            rx.recv().ok()
                        }
                        Err(mpsc::TryRecvError::Disconnected) => None,
                    };
                }
                if !write_failed && is_dirty {
                    let _ = writer.flush();
                }
            })
            .context("spawning nvtex-record writer thread")?;

        Ok(Self {
            seen: Mutex::new(HashSet::new()),
            tx: RwLock::new(Some(tx)),
            worker: Mutex::new(Some(worker_thread)),
            recorded: AtomicU64::new(0),
            deduped: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        })
    }

    /// Records `rec` deduplicated by `key.key_hash()`. Never blocks on disk I/O.
    pub fn record(&self, lookup_key: &TextureKey, rec: &RequestLogRecord<'_>) -> bool {
        let key_hash = lookup_key.key_hash();
        let inserted = {
            let mut visited = self.seen.lock().unwrap_or_else(|error| error.into_inner());
            visited.insert(key_hash)
        };
        if !inserted {
            self.deduped.fetch_add(1, Relaxed);
            return false;
        }
        let text_line = format_request_log_jsonl(rec);
        let lock_guard = self.tx.read().unwrap_or_else(|error| error.into_inner());
        let Some(tx) = lock_guard.as_ref() else {
            self.dropped.fetch_add(1, Relaxed);
            return false;
        };
        match tx.try_send(RecordMsg::Line(text_line)) {
            Ok(()) => {
                self.recorded.fetch_add(1, Relaxed);
                true
            }
            Err(_) => {
                self.seen
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .remove(&key_hash);
                self.dropped.fetch_add(1, Relaxed);
                false
            }
        }
    }

    /// Flushes all currently queued lines to disk without closing the recorder.
    pub fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        let dispatched = {
            let lock_guard = self.tx.read().unwrap_or_else(|error| error.into_inner());
            lock_guard
                .as_ref()
                .is_some_and(|tx| tx.send(RecordMsg::Flush(ack_tx)).is_ok())
        };
        if dispatched {
            let _ = ack_rx.recv();
        }
    }

    /// Flushes all buffered lines and stops the background writer thread cleanly.
    pub fn flush_and_close(&self) {
        let old_tx = {
            let mut lock_guard = self.tx.write().unwrap_or_else(|error| error.into_inner());
            lock_guard.take()
        };
        drop(old_tx);
        let raw_handle = {
            let mut lock_guard = self
                .worker
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            lock_guard.take()
        };
        if let Some(this_handle) = raw_handle {
            let _ = this_handle.join();
        }
    }

    pub fn counts(&self) -> (u64, u64, u64) {
        (
            self.recorded.load(Relaxed),
            self.deduped.load(Relaxed),
            self.dropped.load(Relaxed),
        )
    }
}

impl Drop for NvTexRecorder {
    fn drop(&mut self) {
        self.flush_and_close();
    }
}

// ---------------------------------------------------------------------------
// Global strictly default-OFF runtime state & telemetry counters
// ---------------------------------------------------------------------------

struct EnvConfig {
    store_path: Option<PathBuf>,
    record_path: Option<PathBuf>,
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    let raw_value = env::var_os(name)?;
    let trimmed = raw_value.to_string_lossy();
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn env_config() -> &'static EnvConfig {
    static CONFIG: OnceLock<EnvConfig> = OnceLock::new();
    CONFIG.get_or_init(|| EnvConfig {
        store_path: non_empty_env("VELO_NVTEX_STORE"),
        record_path: non_empty_env("VELO_NVTEX_RECORD"),
    })
}

/// Fast-path check: `true` iff `VELO_NVTEX_STORE` or `VELO_NVTEX_RECORD` is set.
/// Strictly `false` when unset (default-OFF -> zero I/O, zero allocations, zero path changes).
#[inline]
pub fn is_active() -> bool {
    let config = env_config();
    config.store_path.is_some() || config.record_path.is_some()
}

/// Whether `VELO_NVTEX_STORE` was configured.
#[inline]
pub fn store_enabled() -> bool {
    env_config().store_path.is_some()
}

/// Whether `VELO_NVTEX_RECORD` was configured.
#[inline]
pub fn record_enabled() -> bool {
    env_config().record_path.is_some()
}

/// Atomic runtime counters logged at shutdown when `nvtex_store` is active.
pub struct NvTexStats {
    pub nvtex_hits: AtomicU64,
    pub nvtex_misses: AtomicU64,
    pub nvtex_bytes_served: AtomicU64,
    pub nvtex_bcpack_bypassed: AtomicU64,
    pub nvtex_detile_bypassed: AtomicU64,
    pub nvtex_corrupt_fallbacks: AtomicU64,
}

impl NvTexStats {
    const fn new() -> Self {
        Self {
            nvtex_hits: AtomicU64::new(0),
            nvtex_misses: AtomicU64::new(0),
            nvtex_bytes_served: AtomicU64::new(0),
            nvtex_bcpack_bypassed: AtomicU64::new(0),
            nvtex_detile_bypassed: AtomicU64::new(0),
            nvtex_corrupt_fallbacks: AtomicU64::new(0),
        }
    }
}

static STATS: NvTexStats = NvTexStats::new();
static GLOBAL_STORE: OnceLock<Option<NvTexStoreReader>> = OnceLock::new();
static GLOBAL_RECORDER: OnceLock<Option<NvTexRecorder>> = OnceLock::new();
static WARNED_CORRUPT: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_DONE: AtomicBool = AtomicBool::new(false);

pub fn stats() -> &'static NvTexStats {
    &STATS
}

/// Lazily opens and verifies the `VELO_NVTEX_STORE` file (once). Returns `None`
/// (fail-closed to stock Xbox path) if unset, missing, or corrupted.
pub fn global_store() -> Option<&'static NvTexStoreReader> {
    let path = env_config().store_path.as_ref()?;
    GLOBAL_STORE
        .get_or_init(|| match NvTexStoreReader::open(path) {
            Ok(reader) => {
                tracing::info!(
                    path = %path.display(),
                    entries = reader.len(),
                    file_bytes = reader.file_size(),
                    default_codec = reader.default_codec.as_str(),
                    "nvtex: opened verified NVTEX1 store (VELO_NVTEX_STORE)"
                );
                Some(reader)
            }
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %format!("{error:#}"),
                    "nvtex: failed to open/verify NVTEX1 store; failing closed to stock Xbox path"
                );
                None
            }
        })
        .as_ref()
}

/// Lazily opens the `VELO_NVTEX_RECORD` append-only JSONL recorder (once).
/// Returns `None` if unset or unwritable.
pub fn global_recorder() -> Option<&'static NvTexRecorder> {
    let path = env_config().record_path.as_ref()?;
    GLOBAL_RECORDER
        .get_or_init(|| match NvTexRecorder::open(path) {
            Ok(record) => {
                tracing::info!(
                    path = %path.display(),
                    "nvtex: recording streamed texture requests (VELO_NVTEX_RECORD)"
                );
                Some(record)
            }
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %format!("{error:#}"),
                    "nvtex: failed to open request-log recorder; recording disabled"
                );
                None
            }
        })
        .as_ref()
}

/// Records one streamed texture request if `VELO_NVTEX_RECORD` is active.
pub fn record_request(lookup_key: &TextureKey, rec: &RequestLogRecord<'_>) {
    if let Some(recorder) = global_recorder() {
        recorder.record(lookup_key, rec);
    }
}

/// Records a cache hit that bypassed Xbox detile (and optionally BCPack).
#[inline]
pub fn record_hit(bytes_served: u64, had_bcpack: bool) {
    STATS.nvtex_hits.fetch_add(1, Relaxed);
    STATS.nvtex_bytes_served.fetch_add(bytes_served, Relaxed);
    if had_bcpack {
        STATS.nvtex_bcpack_bypassed.fetch_add(1, Relaxed);
    }
    STATS.nvtex_detile_bypassed.fetch_add(1, Relaxed);
}

/// Records a cache miss (falls back cleanly to stock Xbox path).
#[inline]
pub fn record_miss() {
    STATS.nvtex_misses.fetch_add(1, Relaxed);
}

/// Records a fail-closed fallback caused by a corrupt/mismatched/unsupported entry.
#[inline]
pub fn record_corrupt_fallback(reason: &str) {
    STATS.nvtex_misses.fetch_add(1, Relaxed);
    STATS.nvtex_corrupt_fallbacks.fetch_add(1, Relaxed);
    if !WARNED_CORRUPT.swap(true, Relaxed) {
        tracing::warn!(
            reason,
            "nvtex: corrupt or unsupported NVTEX1 entry; failing closed to stock Xbox path (logged once)"
        );
    }
}

/// Flushes the JSONL request recorder (if active) and logs session counters.
/// Completely silent no-op when both `VELO_NVTEX_STORE` and `VELO_NVTEX_RECORD`
/// are unset (default-OFF).
pub fn shutdown() {
    if !is_active() {
        return;
    }
    if SHUTDOWN_DONE.swap(true, Relaxed) {
        return;
    }
    let rec_counts = if let Some(Some(recorder)) = GLOBAL_RECORDER.get() {
        recorder.flush_and_close();
        Some(recorder.counts())
    } else {
        None
    };
    let hits = STATS.nvtex_hits.load(Relaxed);
    let misses = STATS.nvtex_misses.load(Relaxed);
    let bytes = STATS.nvtex_bytes_served.load(Relaxed);
    let bcpack_bypassed = STATS.nvtex_bcpack_bypassed.load(Relaxed);
    let detile_bypassed = STATS.nvtex_detile_bypassed.load(Relaxed);
    let corrupt_fallbacks = STATS.nvtex_corrupt_fallbacks.load(Relaxed);
    let (recorded, deduped, dropped) = rec_counts.unwrap_or((0, 0, 0));
    tracing::info!(
        nvtex_hits = hits,
        nvtex_misses = misses,
        nvtex_bytes_served = bytes,
        nvtex_bcpack_bypassed = bcpack_bypassed,
        nvtex_detile_bypassed = detile_bypassed,
        nvtex_corrupt_fallbacks = corrupt_fallbacks,
        nvtex_recorded = recorded,
        nvtex_record_deduped = deduped,
        nvtex_record_dropped = dropped,
        "nvtex: session summary"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::env;
    use std::io::{Seek, SeekFrom};
    use std::process;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use velo_formats::bcpack::{self, TABLES_SIZE, Tables};
    use velo_formats::texture::{Dimension, Layout, Swizzle, Texture, TextureDesc};

    static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_path(marker: &str, ext: &str) -> PathBuf {
        let add = TEMP_SEQ.fetch_add(1, Relaxed);
        env::temp_dir().join(format!("velo-nvtex-{marker}-{}-{add}.{ext}", process::id()))
    }

    // Minimal wire-identical NVTEX1 writer for hermetic tests (matches
    // `native-vi-asset-baker/src/store.rs::NvTexStoreWriter` byte-for-byte).
    struct TestEntrySpec {
        key: TextureKey,
        codec: Compression,
        footprints: Vec<MipFootprint>,
        linear: Vec<u8>,
    }

    fn compress_payload(codec: Compression, raw_bytes: &[u8]) -> Vec<u8> {
        match codec {
            Compression::None => raw_bytes.to_vec(),
            Compression::Zlib => {
                let mut target = vec![0u8; zlib_rs::compress_bound(raw_bytes.len())];
                let (packed, rc) =
                    zlib_rs::compress_slice(&mut target, raw_bytes, zlib_rs::DeflateConfig::new(6));
                assert_eq!(rc, zlib_rs::ReturnCode::Ok, "zlib compress_slice");
                packed.to_vec()
            }
            Compression::Zstd => {
                // Synthetic non-empty placeholder for fail-closed unsupported codec test.
                vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x01, 0x02, 0x03]
            }
        }
    }

    fn write_test_nvtex_store(
        file_path: &Path,
        default_codec: Compression,
        specs: &[TestEntrySpec],
    ) -> Vec<u64> {
        let mut file = File::create(file_path).expect("create test nvtex");
        file.write_all(&[0u8; HEADER_BYTES]).unwrap();
        let mut cursor = HEADER_BYTES as u64;
        let mut index_entries: Vec<[u8; INDEX_ENTRY_BYTES]> = Vec::with_capacity(specs.len());
        let mut payload_offsets = Vec::with_capacity(specs.len());

        for specification in specs {
            let padding = (16 - (cursor % 16)) % 16;
            if padding > 0 {
                file.write_all(&[0u8; 16][..padding as usize]).unwrap();
                cursor += padding;
            }
            let record_offset = cursor;
            let key_hash = specification.key.key_hash();
            let full_chain_blake3 = *blake3::hash(&specification.linear).as_bytes();
            let payload = compress_payload(specification.codec, &specification.linear);
            let uncompressed_size = specification.linear.len() as u64;
            let stored_size = payload.len() as u64;
            let mip_count = specification.footprints.len() as u16;

            let mut rec_header = [0u8; RECORD_HEADER_BYTES];
            rec_header[0..4].copy_from_slice(ENTRY_MAGIC);
            rec_header[4] = specification.codec as u8;
            rec_header[5] = 0;
            rec_header[6..8].copy_from_slice(&mip_count.to_le_bytes());
            rec_header[8..76].copy_from_slice(&specification.key.to_bytes());
            rec_header[76..108].copy_from_slice(&key_hash);
            rec_header[108..116].copy_from_slice(&uncompressed_size.to_le_bytes());
            rec_header[116..124].copy_from_slice(&stored_size.to_le_bytes());
            rec_header[124..156].copy_from_slice(&full_chain_blake3);
            file.write_all(&rec_header).unwrap();
            cursor += RECORD_HEADER_BYTES as u64;

            for footprint in &specification.footprints {
                let mut fb = [0u8; MIP_FOOTPRINT_BYTES];
                fb[0..4].copy_from_slice(&footprint.mip_level.to_le_bytes());
                fb[4..8].copy_from_slice(&footprint.width_texels.to_le_bytes());
                fb[8..12].copy_from_slice(&footprint.height_texels.to_le_bytes());
                fb[12..16].copy_from_slice(&footprint.width_blocks.to_le_bytes());
                fb[16..20].copy_from_slice(&footprint.height_blocks.to_le_bytes());
                fb[20..24].copy_from_slice(&footprint.row_pitch.to_le_bytes());
                fb[24..32].copy_from_slice(&footprint.subresource_offset.to_le_bytes());
                fb[32..40].copy_from_slice(&footprint.subresource_size.to_le_bytes());
                fb[40..72].copy_from_slice(&footprint.mip_blake3);
                file.write_all(&fb).unwrap();
                cursor += MIP_FOOTPRINT_BYTES as u64;
            }

            let payload_offset = cursor;
            payload_offsets.push(payload_offset);
            file.write_all(&payload).unwrap();
            cursor += stored_size;

            let mut index = [0u8; INDEX_ENTRY_BYTES];
            index[0..32].copy_from_slice(&key_hash);
            index[32..100].copy_from_slice(&specification.key.to_bytes());
            index[100..108].copy_from_slice(&record_offset.to_le_bytes());
            index[108..116].copy_from_slice(&payload_offset.to_le_bytes());
            index[116..124].copy_from_slice(&uncompressed_size.to_le_bytes());
            index[124..132].copy_from_slice(&stored_size.to_le_bytes());
            index[132] = specification.codec as u8;
            index[133] = 0;
            index[134..136].copy_from_slice(&mip_count.to_le_bytes());
            index[136..160].copy_from_slice(&full_chain_blake3[..24]);
            index_entries.push(index);
        }

        let padding = (16 - (cursor % 16)) % 16;
        if padding > 0 {
            file.write_all(&[0u8; 16][..padding as usize]).unwrap();
            cursor += padding;
        }
        let index_offset = cursor;
        let mut index_buffer = Vec::with_capacity(12 + index_entries.len() * INDEX_ENTRY_BYTES);
        index_buffer.extend_from_slice(INDEX_MAGIC);
        index_buffer.extend_from_slice(&(index_entries.len() as u64).to_le_bytes());
        for index in &index_entries {
            index_buffer.extend_from_slice(index);
        }
        let index_bytes = index_buffer.len() as u64;
        let index_hash = blake3::hash(&index_buffer);
        file.write_all(&index_buffer).unwrap();

        let mut header = [0u8; HEADER_BYTES];
        header[0..8].copy_from_slice(NVTEX_MAGIC);
        header[8..12].copy_from_slice(&NVTEX_VERSION.to_le_bytes());
        header[12..16].copy_from_slice(&(default_codec as u32).to_le_bytes());
        header[16..24].copy_from_slice(&(index_entries.len() as u64).to_le_bytes());
        header[24..32].copy_from_slice(&index_offset.to_le_bytes());
        header[32..40].copy_from_slice(&index_bytes.to_le_bytes());
        header[40..64].copy_from_slice(&index_hash.as_bytes()[..24]);
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&header).unwrap();
        file.flush().unwrap();
        payload_offsets
    }

    fn compute_footprints(layout: &Layout) -> (Vec<MipFootprint>, u64) {
        let mut fps = Vec::with_capacity(layout.mips.len());
        let mut cursor = 0u64;
        for (index, this_mip) in layout.mips.iter().enumerate() {
            let mip = index as u32;
            let width_texels = (layout.desc.width >> mip).max(1);
            let height_texels = (layout.desc.height >> mip).max(1);
            let row_pitch = (this_mip.width * layout.desc.element_bytes)
                .next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
            let subresource_offset =
                cursor.next_multiple_of(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT);
            let subresource_size = u64::from(row_pitch) * u64::from(this_mip.height);
            cursor = subresource_offset + subresource_size;
            fps.push(MipFootprint {
                mip_level: mip,
                width_texels,
                height_texels,
                width_blocks: this_mip.width,
                height_blocks: this_mip.height,
                row_pitch,
                subresource_offset,
                subresource_size,
                mip_blake3: [0u8; 32],
            });
        }
        (fps, cursor)
    }

    fn detile_all_mips(
        tiled: &[u8],
        descriptor: &TextureDesc,
    ) -> (Vec<u8>, Vec<MipFootprint>, Layout) {
        let texture = Texture::new(descriptor).expect("Texture::new");
        let layout = texture.planes[0].layout.clone();
        let (mut fps, total) = compute_footprints(&layout);
        let mut linear = vec![0u8; total as usize];
        for fp in &mut fps {
            let s = fp.subresource_offset as usize;
            let e = s + fp.subresource_size as usize;
            layout
                .detile(
                    tiled,
                    fp.mip_level,
                    0,
                    &mut linear[s..e],
                    fp.row_pitch as usize,
                    0,
                )
                .expect("detile");
            fp.mip_blake3 = *blake3::hash(&linear[s..e]).as_bytes();
        }
        (linear, fps, layout)
    }

    fn synthetic_tiled(descriptor: &TextureDesc, random_seed: u64) -> Vec<u8> {
        let texture = Texture::new(descriptor).expect("Texture::new");
        let layout = &texture.planes[0].layout;
        let (fps, total) = compute_footprints(layout);
        let mut linear = vec![0u8; total as usize];
        let mut tiled = vec![0u8; layout.size as usize];
        let element = layout.desc.element_bytes as usize;
        for fp in &fps {
            let s = fp.subresource_offset as usize;
            let e = s + fp.subresource_size as usize;
            let mip_slice = &mut linear[s..e];
            let rp = fp.row_pitch as usize;
            for index in 0..fp.height_blocks as usize {
                for bx in 0..fp.width_blocks as usize {
                    let mut x = random_seed
                        ^ (u64::from(descriptor.format) << 40)
                        ^ (u64::from(fp.mip_level) << 32)
                        ^ (u64::from(index as u32) << 16)
                        ^ u64::from(bx as u32);
                    let target =
                        &mut mip_slice[index * rp + bx * element..index * rp + (bx + 1) * element];
                    for chunk in target.chunks_mut(8) {
                        x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
                        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                        chunk.copy_from_slice(&x.to_le_bytes()[..chunk.len()]);
                    }
                }
            }
            layout
                .tile(&mut tiled, fp.mip_level, 0, mip_slice, rp, 0)
                .expect("tile");
        }
        tiled
    }

    // Minimal valid BC4 BCPack encoder matching `native-vi-baker::bcpack_test_encoder`
    // so our test exercises live `velo_formats::bcpack::decode` + `Layout::detile`.
    fn uniform_bcpack_tables() -> Tables {
        const MODELS: usize = 128;
        const BUCKETS: usize = 9;
        let mut with_capacity_result = Vec::with_capacity(TABLES_SIZE);
        for index in 0..MODELS {
            let g = index / 16;
            for this_index in 0..BUCKETS {
                let number: u16 = if this_index < g + 2 { 1 << (15 - g) } else { 0 };
                with_capacity_result.extend_from_slice(&number.to_le_bytes());
            }
        }
        with_capacity_result.extend((0..=255u8).map(|index| index & 0x77));
        with_capacity_result.extend(0..64u8);
        with_capacity_result.extend(0..=255u8);
        with_capacity_result.extend((0..64u8).map(|index| (index & 7) | ((index >> 3) << 4)));
        with_capacity_result.extend(0..64u8);
        for code in 0..512u16 {
            let control: u16 = if code == 0 { 0x46 } else { 0 };
            with_capacity_result.extend_from_slice(&control.to_le_bytes());
        }
        with_capacity_result.resize(TABLES_SIZE, 0);
        Tables::parse(&with_capacity_result).expect("parse uniform BCPack tables")
    }

    fn encode_bc4_bcpack_stream(block_count: usize, random_seed: u64) -> (Vec<u8>, Vec<u8>) {
        const LOW: u32 = 1 << 24;
        const BC4_LANES: [u8; 12] = [7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5];
        const BC4_CODE: [u64; 8] = [0, 2, 3, 4, 5, 6, 7, 1];

        fn fragment(group: u8, syms: &[u8]) -> Vec<u8> {
            let f = 1u32 << (15 - group);
            let mut low = LOW;
            let mut raw_bytes = Vec::new();
            for &this_sym in syms.iter().rev() {
                let (freq, begin) = if this_sym == 0 {
                    (f - 1, 1)
                } else {
                    (f, u32::from(this_sym) * f)
                };
                while low >= (freq << 16) {
                    raw_bytes.push(low as u8);
                    low >>= 8;
                }
                low = ((low / freq) << 16) + low % freq + begin;
            }
            raw_bytes.extend_from_slice(&low.to_le_bytes());
            raw_bytes.reverse();
            let mut output = vec![0];
            if raw_bytes.len() > 256 {
                output[0] |= 0x20;
                let n = raw_bytes.len() - 257;
                output.extend_from_slice(&[n as u8, (n >> 8) as u8]);
            } else {
                output.push((raw_bytes.len() - 1) as u8);
            }
            output.extend(raw_bytes);
            output
        }

        fn zigzag(number: i32) -> u8 {
            if number >= 0 {
                (2 * number) as u8
            } else {
                (-2 * number - 1) as u8
            }
        }

        let mut records = Vec::with_capacity(block_count);
        let mut expected = Vec::with_capacity(block_count * 8);
        for index in 0..block_count {
            let mut h = random_seed ^ (index as u64);
            h = h.wrapping_add(0x9e37_79b9_7f4a_7c15);
            h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            h ^= h >> 31;
            let e0 = ((h & 0x7f) as i32) - 64;
            let e1 = (((h >> 8) & 0x7f) as i32) - 64;
            let mut rec = [0u8; 12];
            rec[2] = zigzag(e0);
            rec[3] = zigzag(e1);
            let mut bit_pattern = 0u64;
            for pair in 0..8 {
                let p0 = ((h >> (16 + pair * 3)) & 7) as usize;
                let p1 = ((h >> (20 + pair * 3)) & 7) as usize;
                rec[4 + pair] = (p0 as u8) | ((p1 as u8) << 3);
                bit_pattern |= BC4_CODE[p0] << (16 + 3 * (2 * pair));
                bit_pattern |= BC4_CODE[p1] << (16 + 3 * (2 * pair + 1));
            }
            let e0_u8 = (e0 + 128) as u8;
            let e1_u8 = (e1 + 128) as u8;
            let block = u64::from(e0_u8) | (u64::from(e1_u8) << 8) | bit_pattern;
            expected.extend_from_slice(&block.to_le_bytes());
            records.push(rec);
        }

        let mut queues: Vec<VecDeque<u8>> = (0..BC4_LANES.len())
            .map(|index| {
                let syms: Vec<u8> = records.iter().map(|record| record[index]).collect();
                let mut raw_bytes = fragment(BC4_LANES[index], &syms);
                raw_bytes.extend([0, 1, 0, 0]);
                raw_bytes.into()
            })
            .collect();

        const ROUND_BYTES: usize = 8;
        #[derive(Clone, Copy, Default)]
        struct Lane {
            width: u8,
            phase: u8,
            group: u8,
            long: bool,
            reset: bool,
            left: u32,
            x: u32,
            latch: Option<u8>,
            out: Option<u8>,
            need: bool,
            stalled: bool,
        }
        impl Lane {
            fn step(&mut self) {
                if self.phase < 3 {
                    let Some(this_latch) = self.latch.take() else {
                        return;
                    };
                    self.need = true;
                    match self.phase {
                        0 => {
                            self.group = self.width - (this_latch >> 6);
                            self.reset = (this_latch & 0x10) != 0;
                            self.long = (this_latch & 0x20) != 0;
                            self.left = 0;
                            self.phase = 1;
                        }
                        1 if self.long => {
                            self.left = u32::from(this_latch);
                            self.phase = 2;
                        }
                        1 => {
                            self.left = u32::from(this_latch) + 1;
                            self.phase = 3;
                        }
                        _ => {
                            self.left = (u32::from(this_latch) << 8 | self.left) + 257;
                            self.phase = 3;
                        }
                    }
                    return;
                }
                let mut x = self.x;
                if x < LOW
                    && let Some(this_latch) = self.latch.take()
                {
                    self.left = self.left.wrapping_sub(1);
                    x = (x << 8) | u32::from(this_latch);
                }
                self.need = self.left != 0 && self.latch.is_none();
                if x > LOW {
                    let f = 1u32 << (15 - self.group);
                    let slot = x & 0xffff;
                    let (sym, freq, rem) = if slot < f {
                        (0u32, f - 1, slot.wrapping_sub(1))
                    } else {
                        let s = slot / f;
                        (s, f, slot - s * f)
                    };
                    self.x = (x >> 16).wrapping_mul(freq).wrapping_add(rem);
                    self.out = Some(sym as u8);
                } else if self.left != 0 {
                    self.x = x;
                } else {
                    self.phase = 0;
                    self.need = self.latch.is_none();
                    if self.reset {
                        self.x = 0;
                    }
                }
            }
        }

        let mut lanes = [Lane::default(); 12];
        for (lane, &bc4_lane) in lanes.iter_mut().zip(BC4_LANES.iter()) {
            lane.width = bc4_lane;
            lane.need = true;
        }
        let full = (1u32 << 12) - 1;
        let (mut position, mut finished) = (0usize, 0u32);
        let mut output = Vec::new();
        while position < block_count {
            let mut claimed = 0usize;
            for (index, lane) in lanes.iter_mut().enumerate() {
                let bit = 1u32 << index;
                let earlier = claimed;
                if !lane.stalled {
                    lane.step();
                }
                let waiting = lane.out.is_some() && (finished & bit) != 0;
                if lane.need && !waiting && claimed < ROUND_BYTES {
                    let pop_front_result = queues[index].pop_front().expect("lane queue empty");
                    output.push(pop_front_result);
                    lane.latch = Some(pop_front_result);
                    claimed += 1;
                }
                lane.stalled = (lane.need && earlier >= ROUND_BYTES) || waiting;
                if !lane.stalled && lane.out.take().is_some() {
                    finished |= bit;
                }
            }
            if finished == full {
                position += 1;
                finished = 0;
            }
        }
        (output, expected)
    }

    /// Test 1: Strictly default-OFF when `VELO_NVTEX_RECORD` and `VELO_NVTEX_STORE`
    /// are unset -> 0 I/O, 0 store/recorder init, 0 path changes.
    #[test]
    fn nvtex_default_off_performs_zero_io_and_no_path_changes() {
        assert!(
            env::var_os("VELO_NVTEX_STORE").is_none() && env::var_os("VELO_NVTEX_RECORD").is_none(),
            "test expects default-OFF environment"
        );
        assert!(!is_active());
        assert!(!store_enabled());
        assert!(!record_enabled());
        assert!(global_store().is_none());
        assert!(global_recorder().is_none());
        shutdown(); // silent no-op
    }

    /// Test 2: Record -> `NVTEX1` readback round-trip is 100% bit-exact against live
    /// `velo_formats::bcpack::decode` + `Layout::detile` across BC7, BC4, and RGBA8
    /// (covering both `none` and `zlib` codecs, D3D12 upload copy, and JSONL schema).
    #[test]
    fn nvtex_record_and_readback_roundtrip_bit_exact_bc7_bc4_rgba8() {
        let log_path = temp_path("roundtrip-log", "jsonl");
        let store_none_path = temp_path("roundtrip-none", "nvtex");
        let store_zlib_path = temp_path("roundtrip-zlib", "nvtex");
        let file_id = *blake3::hash(b"synthetic-gta6-textures.rpf").as_bytes();

        // 1) BC7_UNORM 256x128 SW_64KB_S (9 mips, non-square)
        let descriptor_bc7 = TextureDesc {
            dimension: Dimension::Tex2d,
            width: 256,
            height: 128,
            depth_or_array: 1,
            mips: 0,
            format: 98,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        };
        let tiled_bc7 = synthetic_tiled(&descriptor_bc7, 0xbc70_0001);
        let (linear_bc7, fps_bc7, layout_bc7) = detile_all_mips(&tiled_bc7, &descriptor_bc7);
        let key_bc7 = TextureKey {
            file_identity_hash: file_id,
            offset: 4096,
            raw_size: tiled_bc7.len() as u64,
            format: 98,
            width: 256,
            height: 128,
            mips: layout_bc7.mips.len() as u32,
            swizzle_mode: Swizzle::SW_64KB_S.0,
        };

        // 2) BC4_UNORM 128x128 SW_4KB_S decoded LIVE via `velo_formats::bcpack::decode`!
        let descriptor_bc4 = TextureDesc {
            dimension: Dimension::Tex2d,
            width: 128,
            height: 128,
            depth_or_array: 1,
            mips: 0,
            format: 80,
            samples: 1,
            swizzle: Swizzle::SW_4KB_S,
        };
        let layout_bc4 = Texture::new(&descriptor_bc4).unwrap().planes[0]
            .layout
            .clone();
        let bc4_blocks = (layout_bc4.size as usize) / 8;
        let (bc4_stream, bc4_expected_tiled) = encode_bc4_bcpack_stream(bc4_blocks, 0x4444_1234);
        let tables = uniform_bcpack_tables();
        let mut live_bc4_tiled = vec![0u8; layout_bc4.size as usize];
        bcpack::decode(4, &bc4_stream, &mut live_bc4_tiled, &tables).expect("live bcpack decode");
        assert_eq!(live_bc4_tiled, bc4_expected_tiled);
        let (linear_bc4, fps_bc4, _) = detile_all_mips(&live_bc4_tiled, &descriptor_bc4);
        let key_bc4 = TextureKey {
            file_identity_hash: file_id,
            offset: 131_072,
            raw_size: bc4_stream.len() as u64,
            format: 80,
            width: 128,
            height: 128,
            mips: layout_bc4.mips.len() as u32,
            swizzle_mode: Swizzle::SW_4KB_S.0,
        };

        // 3) R8G8B8A8_UNORM 192x108 SW_4KB_D (8 mips, non-pow2!)
        let descriptor_rgba = TextureDesc {
            dimension: Dimension::Tex2d,
            width: 192,
            height: 108,
            depth_or_array: 1,
            mips: 0,
            format: 28,
            samples: 1,
            swizzle: Swizzle::SW_4KB_D,
        };
        let tiled_rgba = synthetic_tiled(&descriptor_rgba, 0x8888_aaaa);
        let (linear_rgba, fps_rgba, layout_rgba) = detile_all_mips(&tiled_rgba, &descriptor_rgba);
        let key_rgba = TextureKey {
            file_identity_hash: file_id,
            offset: 262_144,
            raw_size: tiled_rgba.len() as u64,
            format: 28,
            width: 192,
            height: 108,
            mips: layout_rgba.mips.len() as u32,
            swizzle_mode: Swizzle::SW_4KB_D.0,
        };

        // Record JSONL (including a duplicate to verify dedup and Windows backslash escaping).
        let recorder = NvTexRecorder::open(&log_path).expect("open recorder");
        let rec_bc7 = RequestLogRecord {
            file_path: r"D:\GTA6\x64\textures.rpf",
            file_identity_hash: file_id,
            offset: key_bc7.offset,
            raw_size: key_bc7.raw_size,
            format: key_bc7.format,
            width: key_bc7.width,
            height: key_bc7.height,
            mips: key_bc7.mips,
            swizzle_mode: key_bc7.swizzle_mode,
            encoding: InputEncoding::RawTiled,
            bcpack_format: None,
            intermediate_size: None,
        };
        let rec_bc4 = RequestLogRecord {
            file_path: r"D:\GTA6\x64\textures.rpf",
            file_identity_hash: file_id,
            offset: key_bc4.offset,
            raw_size: key_bc4.raw_size,
            format: key_bc4.format,
            width: key_bc4.width,
            height: key_bc4.height,
            mips: key_bc4.mips,
            swizzle_mode: key_bc4.swizzle_mode,
            encoding: InputEncoding::Bcpack,
            bcpack_format: Some(4),
            intermediate_size: None,
        };
        let rec_rgba = RequestLogRecord {
            file_path: r"D:\GTA6\x64\textures.rpf",
            file_identity_hash: file_id,
            offset: key_rgba.offset,
            raw_size: key_rgba.raw_size,
            format: key_rgba.format,
            width: key_rgba.width,
            height: key_rgba.height,
            mips: key_rgba.mips,
            swizzle_mode: key_rgba.swizzle_mode,
            encoding: InputEncoding::ZlibTiled,
            bcpack_format: None,
            intermediate_size: None,
        };
        assert!(recorder.record(&key_bc7, &rec_bc7));
        assert!(
            !recorder.record(&key_bc7, &rec_bc7),
            "duplicate must be deduped"
        );
        assert!(recorder.record(&key_bc4, &rec_bc4));
        assert!(recorder.record(&key_rgba, &rec_rgba));
        recorder.flush_and_close();
        assert_eq!(recorder.counts(), (3, 1, 0));

        let log_text = std::fs::read_to_string(&log_path).expect("read jsonl");
        let lines: Vec<&str> = log_text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains(r#""file_path":"D:\\GTA6\\x64\\textures.rpf""#));
        assert!(lines[0].contains(r#""format":"BC7_UNORM""#));
        assert!(lines[0].contains(r#""swizzle_mode":"SW_64KB_S""#));
        assert!(lines[0].contains(r#""encoding":"raw_tiled""#));
        assert!(lines[1].contains(r#""format":"BC4_UNORM""#));
        assert!(lines[1].contains(r#""encoding":"bcpack""#));
        assert!(lines[1].contains(r#""bcpack_format":4"#));
        assert!(lines[2].contains(r#""format":"R8G8B8A8_UNORM""#));
        assert!(lines[2].contains(r#""swizzle_mode":"SW_4KB_D""#));
        assert!(lines[2].contains(r#""encoding":"zlib_tiled""#));

        // Write both `none` and `zlib` NVTEX1 stores and verify 100% bit-exact readback.
        for (store_path, codec) in [
            (&store_none_path, Compression::None),
            (&store_zlib_path, Compression::Zlib),
        ] {
            let specs = vec![
                TestEntrySpec {
                    key: key_bc7,
                    codec,
                    footprints: fps_bc7.clone(),
                    linear: linear_bc7.clone(),
                },
                TestEntrySpec {
                    key: key_bc4,
                    codec,
                    footprints: fps_bc4.clone(),
                    linear: linear_bc4.clone(),
                },
                TestEntrySpec {
                    key: key_rgba,
                    codec,
                    footprints: fps_rgba.clone(),
                    linear: linear_rgba.clone(),
                },
            ];
            write_test_nvtex_store(store_path, codec, &specs);
            let reader = NvTexStoreReader::open(store_path).expect("open NVTEX1");
            assert_eq!(reader.len(), 3);
            assert_eq!(reader.default_codec, codec);

            for (lookup_key, expected_linear, layout, expected_tiled) in [
                (&key_bc7, &linear_bc7, &layout_bc7, &tiled_bc7),
                (&key_bc4, &linear_bc4, &layout_bc4, &live_bc4_tiled),
                (&key_rgba, &linear_rgba, &layout_rgba, &tiled_rgba),
            ] {
                let LookupResult::Hit { entry, linear } = reader.lookup_verified(lookup_key) else {
                    panic!("expected NVTEX1 hit for format {}", lookup_key.format);
                };
                assert_eq!(linear.as_ref(), expected_linear.as_slice());
                assert_eq!(entry.footprints.len(), layout.mips.len());

                // Verify every mip level against live `Layout::detile` AND D3D12
                // `copy_mip_into_upload` with tight `(rows-1)*pitch + row_bytes` tail!
                for footprint in &entry.footprints {
                    let row_bytes =
                        u64::from(footprint.width_blocks) * u64::from(layout.desc.element_bytes);
                    let tight_total = u64::from(footprint.height_blocks - 1)
                        * u64::from(footprint.row_pitch)
                        + row_bytes;
                    let mut upload_buffer = vec![0xAAu8; tight_total as usize + 64];
                    let copied = unsafe {
                        copy_mip_into_upload(
                            footprint,
                            linear.as_ref(),
                            upload_buffer.as_mut_ptr(),
                            footprint.row_pitch,
                            footprint.height_blocks,
                            row_bytes,
                            tight_total,
                        )
                    }
                    .expect("copy_mip_into_upload");
                    assert_eq!(copied, tight_total);
                    // Guard sentinel past `tight_total` must never be overwritten!
                    assert!(
                        upload_buffer[tight_total as usize..]
                            .iter()
                            .all(|&item| item == 0xAA),
                        "copy_mip_into_upload overran tight D3D12 footprint"
                    );

                    // Also verify row-by-row copy path when dst row pitch differs.
                    let alt_pitch = footprint.row_pitch + 256;
                    let alt_total =
                        u64::from(footprint.height_blocks - 1) * u64::from(alt_pitch) + row_bytes;
                    let mut alt_buffer = vec![0x55u8; alt_total as usize + 32];
                    let alt_copied = unsafe {
                        copy_mip_into_upload(
                            footprint,
                            linear.as_ref(),
                            alt_buffer.as_mut_ptr(),
                            alt_pitch,
                            footprint.height_blocks,
                            row_bytes,
                            alt_total,
                        )
                    }
                    .expect("copy_mip_into_upload alt pitch");
                    assert_eq!(alt_copied, u64::from(footprint.height_blocks) * row_bytes);
                    assert!(
                        alt_buffer[alt_total as usize..]
                            .iter()
                            .all(|&item| item == 0x55)
                    );

                    // Compare every valid row byte against a fresh live `Layout::detile`.
                    let mut live_mip = vec![0u8; footprint.subresource_size as usize];
                    layout
                        .detile(
                            expected_tiled,
                            footprint.mip_level,
                            0,
                            &mut live_mip,
                            footprint.row_pitch as usize,
                            0,
                        )
                        .expect("live detile");
                    for index in 0..footprint.height_blocks as usize {
                        let off = index * footprint.row_pitch as usize;
                        let alt_off = index * alt_pitch as usize;
                        assert_eq!(
                            &upload_buffer[off..off + row_bytes as usize],
                            &live_mip[off..off + row_bytes as usize],
                            "bit-exact mismatch format={} mip={} row={index}",
                            lookup_key.format,
                            footprint.mip_level
                        );
                        assert_eq!(
                            &alt_buffer[alt_off..alt_off + row_bytes as usize],
                            &live_mip[off..off + row_bytes as usize],
                            "alt-pitch mismatch format={} mip={} row={index}",
                            lookup_key.format,
                            footprint.mip_level
                        );
                    }
                }
            }
        }

        let _ = std::fs::remove_file(&log_path);
        let _ = std::fs::remove_file(&store_none_path);
        let _ = std::fs::remove_file(&store_zlib_path);
    }

    /// Test 3: Positive-control mutant / corruption fail-closed proof:
    /// bad magic, flipped header/index bit, flipped payload bit (both `none` and `zlib`),
    /// and unsupported `zstd` codec all fail closed cleanly without panicking.
    #[test]
    fn nvtex_corrupt_header_index_payload_and_zstd_fail_closed() {
        let descriptor = TextureDesc {
            dimension: Dimension::Tex2d,
            width: 128,
            height: 64,
            depth_or_array: 1,
            mips: 0,
            format: 98,
            samples: 1,
            swizzle: Swizzle::SW_4KB_S,
        };
        let tiled = synthetic_tiled(&descriptor, 0xdead_beef);
        let (linear, fps, layout) = detile_all_mips(&tiled, &descriptor);
        let key = TextureKey {
            file_identity_hash: *blake3::hash(b"mutant-test.rpf").as_bytes(),
            offset: 0,
            raw_size: tiled.len() as u64,
            format: 98,
            width: 128,
            height: 64,
            mips: layout.mips.len() as u32,
            swizzle_mode: Swizzle::SW_4KB_S.0,
        };

        // 1) Missing file -> fail closed.
        let missing = temp_path("does-not-exist", "nvtex");
        assert!(NvTexStoreReader::open(&missing).is_err());

        // 2) Bad magic -> fail closed.
        let p_magic = temp_path("bad-magic", "nvtex");
        write_test_nvtex_store(
            &p_magic,
            Compression::None,
            &[TestEntrySpec {
                key,
                codec: Compression::None,
                footprints: fps.clone(),
                linear: linear.clone(),
            }],
        );
        {
            let mut raw_bytes = std::fs::read(&p_magic).unwrap();
            raw_bytes[0] ^= 0x01;
            std::fs::write(&p_magic, &raw_bytes).unwrap();
        }
        assert!(NvTexStoreReader::open(&p_magic).is_err());

        // 3) 1-bit flip in tail index -> caught by header BLAKE3 checksum!
        let p_index = temp_path("bad-index", "nvtex");
        write_test_nvtex_store(
            &p_index,
            Compression::None,
            &[TestEntrySpec {
                key,
                codec: Compression::None,
                footprints: fps.clone(),
                linear: linear.clone(),
            }],
        );
        {
            let mut raw_bytes = std::fs::read(&p_index).unwrap();
            let latest = raw_bytes.len() - 5;
            raw_bytes[latest] ^= 0x80;
            std::fs::write(&p_index, &raw_bytes).unwrap();
        }
        assert!(NvTexStoreReader::open(&p_index).is_err());

        // 4) 1-bit flip inside uncompressed payload -> caught by `full_chain_blake3`!
        let p_pay_none = temp_path("bad-payload-none", "nvtex");
        let offsets_none = write_test_nvtex_store(
            &p_pay_none,
            Compression::None,
            &[TestEntrySpec {
                key,
                codec: Compression::None,
                footprints: fps.clone(),
                linear: linear.clone(),
            }],
        );
        {
            let mut raw_bytes = std::fs::read(&p_pay_none).unwrap();
            let victim = offsets_none[0] as usize + 777;
            raw_bytes[victim] ^= 0x01;
            std::fs::write(&p_pay_none, &raw_bytes).unwrap();
        }
        {
            let reader = NvTexStoreReader::open(&p_pay_none).expect("index itself is intact");
            assert!(
                matches!(
                    reader.lookup_verified(&key),
                    LookupResult::CorruptOrUnsupported(_)
                ),
                "1-bit payload mutant must fail closed"
            );
        }

        // 5) 1-bit flip inside zlib payload -> fails closed!
        let p_pay_zlib = temp_path("bad-payload-zlib", "nvtex");
        let offsets_zlib = write_test_nvtex_store(
            &p_pay_zlib,
            Compression::Zlib,
            &[TestEntrySpec {
                key,
                codec: Compression::Zlib,
                footprints: fps.clone(),
                linear: linear.clone(),
            }],
        );
        {
            let mut raw_bytes = std::fs::read(&p_pay_zlib).unwrap();
            let victim = offsets_zlib[0] as usize + 16;
            raw_bytes[victim] ^= 0x40;
            std::fs::write(&p_pay_zlib, &raw_bytes).unwrap();
        }
        {
            let reader = NvTexStoreReader::open(&p_pay_zlib).expect("index itself is intact");
            assert!(
                matches!(
                    reader.lookup_verified(&key),
                    LookupResult::CorruptOrUnsupported(_)
                ),
                "zlib payload mutant must fail closed"
            );
        }

        // 6) P1-1 mutant: flip high bit of unchecksummed NVTE header `uncompressed_size`
        // (`hdr[115] ^= 0x40`) on a zlib record -> caught by NVIX cross-check (never OOM/panics!).
        let p_header_size = temp_path("bad-nvte-hdr-size", "nvtex");
        write_test_nvtex_store(
            &p_header_size,
            Compression::Zlib,
            &[TestEntrySpec {
                key,
                codec: Compression::Zlib,
                footprints: fps.clone(),
                linear: linear.clone(),
            }],
        );
        {
            let mut raw_bytes = std::fs::read(&p_header_size).unwrap();
            // First NVTE record starts immediately at HEADER_BYTES (64, already 16-byte aligned).
            assert_eq!(&raw_bytes[HEADER_BYTES..HEADER_BYTES + 4], ENTRY_MAGIC);
            raw_bytes[HEADER_BYTES + 115] ^= 0x40;
            std::fs::write(&p_header_size, &raw_bytes).unwrap();
        }
        {
            let reader = NvTexStoreReader::open(&p_header_size).expect("tail index is intact");
            match reader.lookup_verified(&key) {
                LookupResult::CorruptOrUnsupported(notice) => {
                    assert!(
                        notice.contains("NVIX"),
                        "expected NVIX cross-check rejection, got: {notice}"
                    );
                }
                another => panic!(
                    "expected CorruptOrUnsupported on NVTE header size mutant, got {another:?}"
                ),
            }
        }
        // Direct `inflate_zlib_exact` safety check: impossibly large length returns Err, never aborts.
        assert!(inflate_zlib_exact(&[0x78, 0x9c], isize::MAX as usize).is_err());

        // 7) Unsupported `zstd` codec entry -> fails closed cleanly without panicking!
        let p_zstd = temp_path("unsupported-zstd", "nvtex");
        write_test_nvtex_store(
            &p_zstd,
            Compression::Zstd,
            &[TestEntrySpec {
                key,
                codec: Compression::Zstd,
                footprints: fps,
                linear,
            }],
        );
        {
            let reader = NvTexStoreReader::open(&p_zstd).expect("header/index valid");
            match reader.lookup_verified(&key) {
                LookupResult::CorruptOrUnsupported(notice) => {
                    assert!(
                        notice.contains("zstd"),
                        "expected zstd diagnostic, got: {notice}"
                    );
                }
                another => panic!("expected CorruptOrUnsupported for zstd, got {another:?}"),
            }
        }

        for item in [
            &p_magic,
            &p_index,
            &p_pay_none,
            &p_pay_zlib,
            &p_header_size,
            &p_zstd,
        ] {
            let _ = std::fs::remove_file(item);
        }
    }

    /// Test 5 (P1-2): Recorder flushes its 256 KiB BufWriter automatically once idle
    /// (so normal TerminateProcess quits or crashes never lose buffered JSONL entries),
    /// and `flush_and_close()` cleanly drains and is idempotent.
    #[test]
    fn nvtex_recorder_idle_flush_and_idempotent_shutdown_persist_all_lines() {
        let log_path = temp_path("idle-flush-log", "jsonl");
        let file_id = *blake3::hash(b"idle-flush-test.rpf").as_bytes();
        let recorder = NvTexRecorder::open(&log_path).expect("open recorder");

        let emit = |displacement: u64| {
            let lookup_key = TextureKey {
                file_identity_hash: file_id,
                offset: displacement,
                raw_size: 4096,
                format: 98,
                width: 64,
                height: 64,
                mips: 7,
                swizzle_mode: Swizzle::SW_4KB_S.0,
            };
            let rec = RequestLogRecord {
                file_path: r"D:\GTA6\x64\idle_flush.rpf",
                file_identity_hash: file_id,
                offset: displacement,
                raw_size: 4096,
                format: 98,
                width: 64,
                height: 64,
                mips: 7,
                swizzle_mode: Swizzle::SW_4KB_S.0,
                encoding: InputEncoding::RawTiled,
                bcpack_format: None,
                intermediate_size: None,
            };
            assert!(recorder.record(&lookup_key, &rec));
        };

        // Emit 3 tiny lines (<1 KiB, far below 256 KiB BufWriter threshold) and do NOT
        // call `flush()` or `flush_and_close()`; the idle-flush loop must persist them.
        for index in 0..3u64 {
            emit(index * 4096);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut idle_lines = 0usize;
        while std::time::Instant::now() < deadline {
            if let Ok(contents) = std::fs::read_to_string(&log_path) {
                idle_lines = contents.lines().count();
                if idle_lines == 3 {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            idle_lines, 3,
            "buffered JSONL lines must flush to disk once writer queue goes idle"
        );

        // Emit 2 more lines and verify `flush_and_close()` drains cleanly and is idempotent.
        emit(3 * 4096);
        emit(4 * 4096);
        recorder.flush_and_close();
        recorder.flush_and_close();
        assert_eq!(recorder.counts(), (5, 0, 0));

        let final_text = std::fs::read_to_string(&log_path).expect("read final jsonl");
        assert_eq!(final_text.lines().count(), 5);
        let _ = std::fs::remove_file(&log_path);
    }

    /// Test 4: 8 concurrent streaming/Subrender threads performing lookups +
    /// deduplicated request recording simultaneously -> race-free, 0 errors.
    #[test]
    fn nvtex_concurrent_8_thread_lookups_and_recording_race_free() {
        let store_path = temp_path("mt8-store", "nvtex");
        let log_path = temp_path("mt8-log", "jsonl");
        let file_id = *blake3::hash(b"mt8-streaming.rpf").as_bytes();

        let mut specs = Vec::new();
        let mut expected = Vec::new();
        for index in 0..8u32 {
            let (fmt, swz) = match index % 3 {
                0 => (98u32, Swizzle::SW_64KB_S),
                1 => (80u32, Swizzle::SW_4KB_S),
                _ => (28u32, Swizzle::SW_4KB_D),
            };
            let descriptor = TextureDesc {
                dimension: Dimension::Tex2d,
                width: 64 + (index % 4) * 32,
                height: 64,
                depth_or_array: 1,
                mips: 0,
                format: fmt,
                samples: 1,
                swizzle: swz,
            };
            let tiled = synthetic_tiled(&descriptor, 0x1000 + u64::from(index));
            let (linear, fps, layout) = detile_all_mips(&tiled, &descriptor);
            let lookup_key = TextureKey {
                file_identity_hash: file_id,
                offset: u64::from(index) * 65_536,
                raw_size: tiled.len() as u64,
                format: fmt,
                width: descriptor.width,
                height: descriptor.height,
                mips: layout.mips.len() as u32,
                swizzle_mode: swz.0,
            };
            let codec = if index % 2 == 0 {
                Compression::None
            } else {
                Compression::Zlib
            };
            expected.push((lookup_key, linear.clone()));
            specs.push(TestEntrySpec {
                key: lookup_key,
                codec,
                footprints: fps,
                linear,
            });
        }

        write_test_nvtex_store(&store_path, Compression::Zlib, &specs);
        let reader = Arc::new(NvTexStoreReader::open(&store_path).expect("open mt8 store"));
        let recorder = Arc::new(NvTexRecorder::open(&log_path).expect("open mt8 recorder"));
        let expected = Arc::new(expected);

        let mut handles = Vec::new();
        for thread_id in 0..8usize {
            let reader = Arc::clone(&reader);
            let recorder = Arc::clone(&recorder);
            let expected = Arc::clone(&expected);
            handles.push(std::thread::spawn(move || {
                for items in 0..40usize {
                    let index = (thread_id + items) % expected.len();
                    let (lookup_key, want) = &expected[index];
                    let LookupResult::Hit { linear, .. } = reader.lookup_verified(lookup_key)
                    else {
                        panic!("thread {thread_id} iter {items} missed key {index}");
                    };
                    assert_eq!(linear.as_ref(), want.as_slice());

                    let rec = RequestLogRecord {
                        file_path: r"D:\GTA6\x64\mt8.rpf",
                        file_identity_hash: lookup_key.file_identity_hash,
                        offset: lookup_key.offset,
                        raw_size: lookup_key.raw_size,
                        format: lookup_key.format,
                        width: lookup_key.width,
                        height: lookup_key.height,
                        mips: lookup_key.mips,
                        swizzle_mode: lookup_key.swizzle_mode,
                        encoding: InputEncoding::RawTiled,
                        bcpack_format: None,
                        intermediate_size: None,
                    };
                    recorder.record(lookup_key, &rec);
                }
                // Also verify a guaranteed cache miss is race-free.
                let mut miss_key = expected[0].0;
                miss_key.offset = 0xFFFF_FFFF;
                assert!(matches!(
                    reader.lookup_verified(&miss_key),
                    LookupResult::Miss
                ));
            }));
        }
        for raw_handle in handles {
            raw_handle.join().expect("worker thread panicked");
        }

        recorder.flush_and_close();
        let (recorded, deduped, discarded) = recorder.counts();
        assert_eq!(recorded, 8, "8 unique textures recorded across 8 threads");
        assert_eq!(deduped, 8 * 40 - 8, "all 312 repeats deduplicated");
        assert_eq!(discarded, 0);

        let log_text = std::fs::read_to_string(&log_path).expect("read mt8 log");
        assert_eq!(log_text.lines().count(), 8);

        drop(reader);
        let _ = std::fs::remove_file(&store_path);
        let _ = std::fs::remove_file(&log_path);
    }
}
