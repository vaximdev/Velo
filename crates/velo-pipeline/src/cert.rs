//! Translation certificates (`VICCERT2`): the containers whose translation a new build
//! produces byte for byte as an older build did, so a record kept under the older build's key
//! may be served under the new one after both the complete certificate checksum and the record's
//! payload hash are verified.

use std::collections::HashMap;
use std::collections::HashSet;
use std::error;
use std::fmt::{self, Write as _};
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::{Read, Write as _};
use std::path::Path;
use std::process;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

pub const MAGIC: &[u8; 8] = b"VICCERT2";
pub const HEADER_LEN: usize = 8 + 32 + 32 + 32 + 4;
pub const ENTRY_LEN: usize = 32 + 1 + 1 + 32 + 32 + 32;
/// Trailing BLAKE3 integrity checksum covering the entire header and entry table.
pub const CHECKSUM_LEN: usize = blake3::OUT_LEN;
pub const MAX_ENTRIES: u32 = 1 << 20;
/// Flag bits an entry may carry: the translation's program flags and [`FLAG_QUAD_MASK`].
pub const KNOWN_FLAGS: u8 = 0b1000_0011;
/// The entry is the quad mask variant's translation, not the program's own.
pub const FLAG_QUAD_MASK: u8 = 0b1000_0000;
/// Header line for deterministic text manifests consumed by [`Cert::from_manifests`].
pub const MANIFEST_MAGIC: &str = "VICMAN1";
/// Build-generated provenance manifest filename required inside verified payload directories.
pub const PROVENANCE_FILE: &str = "manifest.vicman";

const INTEGRITY_DOMAIN: &[u8] = b"velo-viccert2-integrity-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CertEntry {
    pub container_blake3: [u8; 32],
    pub wave32: u8,
    pub flags: u8,
    pub rules_old: [u8; 32],
    pub rules_new: [u8; 32],
    pub translated_blake3: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cert {
    pub old_build: [u8; 32],
    pub new_build: [u8; 32],
    pub host_profile_digest: [u8; 32],
    pub entries: Vec<CertEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CertError {
    TooShort(usize),
    BadMagic,
    BadChecksum,
    TooManyEntries(u32),
    Length { expected: usize, actual: usize },
    BadWave32 { entry: usize, value: u8 },
    UnknownFlags { entry: usize, value: u8 },
    Duplicate { entry: usize },
    SameBuild,
    HostProfileMismatch,
    MissingProvenance(String),
    ProvenanceMismatch(String),
    Manifest(String),
    Io(String),
}

impl fmt::Display for CertError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort(length) => write!(
                formatter,
                "{length} bytes is shorter than a VICCERT2 header"
            ),
            Self::BadMagic => write!(formatter, "not a VICCERT2 certificate"),
            Self::BadChecksum => write!(formatter, "VICCERT2 integrity checksum mismatch"),
            Self::TooManyEntries(too_many_entries) => write!(
                formatter,
                "{too_many_entries} entries is more than {MAX_ENTRIES}"
            ),
            Self::Length { expected, actual } => {
                write!(formatter, "expected {expected} bytes, found {actual}")
            }
            Self::BadWave32 {
                entry: record,
                value,
            } => {
                write!(
                    formatter,
                    "entry {record}: wave32 byte {value} is not 0 or 1"
                )
            }
            Self::UnknownFlags {
                entry: record,
                value,
            } => {
                write!(formatter, "entry {record}: unknown flag bits {value:#04x}")
            }
            Self::Duplicate { entry: record } => {
                write!(
                    formatter,
                    "entry {record}: a second entry for the same lookup"
                )
            }
            Self::SameBuild => write!(formatter, "old and new build are the same"),
            Self::HostProfileMismatch => {
                write!(
                    formatter,
                    "old and new manifests were built for different host profiles"
                )
            }
            Self::MissingProvenance(notice) => {
                write!(formatter, "missing build-generated provenance: {notice}")
            }
            Self::ProvenanceMismatch(notice) => {
                write!(formatter, "provenance mismatch: {notice}")
            }
            Self::Manifest(notice) => write!(formatter, "invalid translation manifest: {notice}"),
            Self::Io(e) => write!(formatter, "{e}"),
        }
    }
}

impl error::Error for CertError {}

/// What a translation is looked up by under the new build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CertLookup {
    pub container_blake3: [u8; 32],
    pub wave32: u8,
    pub flags: u8,
    pub rules_new: [u8; 32],
}

impl CertEntry {
    pub fn lookup(&self) -> CertLookup {
        CertLookup {
            container_blake3: self.container_blake3,
            wave32: self.wave32,
            flags: self.flags,
            rules_new: self.rules_new,
        }
    }

    /// Whether `payload` is the translation this entry certifies.
    pub fn certifies(&self, payload: &[u8]) -> bool {
        *blake3::hash(payload).as_bytes() == self.translated_blake3
    }
}

fn take<const N: usize>(raw_bytes: &[u8], location: &mut usize) -> [u8; N] {
    let output = raw_bytes[*location..*location + N]
        .try_into()
        .expect("bounds checked by the caller");
    *location += N;
    output
}

fn integrity_checksum(content: &[u8]) -> [u8; CHECKSUM_LEN] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(INTEGRITY_DOMAIN.len() as u64).to_le_bytes());
    hasher.update(INTEGRITY_DOMAIN);
    hasher.update(&(content.len() as u64).to_le_bytes());
    hasher.update(content);
    *hasher.finalize().as_bytes()
}

impl Cert {
    pub fn encode(&self) -> Vec<u8> {
        let mut output =
            Vec::with_capacity(HEADER_LEN + self.entries.len() * ENTRY_LEN + CHECKSUM_LEN);
        output.extend_from_slice(MAGIC);
        output.extend_from_slice(&self.old_build);
        output.extend_from_slice(&self.new_build);
        output.extend_from_slice(&self.host_profile_digest);
        output.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for record in &self.entries {
            output.extend_from_slice(&record.container_blake3);
            output.push(record.wave32);
            output.push(record.flags);
            output.extend_from_slice(&record.rules_old);
            output.extend_from_slice(&record.rules_new);
            output.extend_from_slice(&record.translated_blake3);
        }
        let checksum = integrity_checksum(&output);
        output.extend_from_slice(&checksum);
        output
    }

    pub fn decode(raw_bytes: &[u8]) -> Result<Self, CertError> {
        if raw_bytes.len() < HEADER_LEN {
            return Err(CertError::TooShort(raw_bytes.len()));
        }
        if &raw_bytes[..8] != MAGIC {
            return Err(CertError::BadMagic);
        }
        let mut location = 8;
        let old_build = take::<32>(raw_bytes, &mut location);
        let new_build = take::<32>(raw_bytes, &mut location);
        let host_profile_digest = take::<32>(raw_bytes, &mut location);
        let total = u32::from_le_bytes(take::<4>(raw_bytes, &mut location));
        if total > MAX_ENTRIES {
            return Err(CertError::TooManyEntries(total));
        }
        let body_length = HEADER_LEN + total as usize * ENTRY_LEN;
        let expected = body_length + CHECKSUM_LEN;
        if raw_bytes.len() != expected {
            return Err(CertError::Length {
                expected,
                actual: raw_bytes.len(),
            });
        }
        let (content, trailer) = raw_bytes.split_at(body_length);
        if integrity_checksum(content) != trailer {
            return Err(CertError::BadChecksum);
        }
        if old_build == new_build {
            return Err(CertError::SameBuild);
        }
        let mut entries = Vec::with_capacity(total as usize);
        let mut visited = HashSet::with_capacity(total as usize);
        for record in 0..total as usize {
            let cert_entry = CertEntry {
                container_blake3: take::<32>(content, &mut location),
                wave32: take::<1>(content, &mut location)[0],
                flags: take::<1>(content, &mut location)[0],
                rules_old: take::<32>(content, &mut location),
                rules_new: take::<32>(content, &mut location),
                translated_blake3: take::<32>(content, &mut location),
            };
            if cert_entry.wave32 > 1 {
                return Err(CertError::BadWave32 {
                    entry: record,
                    value: cert_entry.wave32,
                });
            }
            if cert_entry.flags & !KNOWN_FLAGS != 0 {
                return Err(CertError::UnknownFlags {
                    entry: record,
                    value: cert_entry.flags,
                });
            }
            if !visited.insert(cert_entry.lookup()) {
                return Err(CertError::Duplicate { entry: record });
            }
            entries.push(cert_entry);
        }
        Ok(Self {
            old_build,
            new_build,
            host_profile_digest,
            entries,
        })
    }

    /// Reads and decodes the certificate at `path`, refusing a file longer than the largest
    /// certificate before reading it.
    pub fn read(file_path: &Path) -> Result<Self, CertError> {
        let maximum = HEADER_LEN + MAX_ENTRIES as usize * ENTRY_LEN + CHECKSUM_LEN;
        let file = File::open(file_path).map_err(|error| CertError::Io(error.to_string()))?;
        let length = file
            .metadata()
            .map_err(|error| CertError::Io(error.to_string()))?
            .len();
        if length > maximum as u64 {
            return Err(CertError::Length {
                expected: maximum,
                actual: length.min(usize::MAX as u64) as usize,
            });
        }
        let mut raw_bytes = Vec::with_capacity(length as usize);
        file.take(maximum as u64 + 1)
            .read_to_end(&mut raw_bytes)
            .map_err(|error| CertError::Io(error.to_string()))?;
        Self::decode(&raw_bytes)
    }

    /// The certificate's entries for this build and host, or `None` when it was made for
    /// another build or another host profile.
    pub fn arm(self, current_build: &[u8; 32], host_profile_digest: &[u8; 32]) -> Option<Armed> {
        if self.new_build != *current_build || self.host_profile_digest != *host_profile_digest {
            return None;
        }
        let index = self
            .entries
            .iter()
            .map(|record| (record.lookup(), *record))
            .collect();
        Some(Armed {
            old_build: self.old_build,
            new_build: self.new_build,
            index,
        })
    }
}

/// A certificate accepted for the running build and host.
#[derive(Debug)]
pub struct Armed {
    pub old_build: [u8; 32],
    pub new_build: [u8; 32],
    index: HashMap<CertLookup, CertEntry>,
}

impl Armed {
    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    pub fn find(&self, lookup: &CertLookup) -> Option<&CertEntry> {
        self.index.get(lookup)
    }
}

/// One shader translation record inside a [`CertManifest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CertManifestEntry {
    pub container_blake3: [u8; 32],
    pub wave32: u8,
    pub flags: u8,
    pub rules: [u8; 32],
    pub translated_blake3: [u8; 32],
}

/// Complete, deterministic summary of a single build's shader translations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertManifest {
    pub build: [u8; 32],
    pub host_profile_digest: [u8; 32],
    pub entries: Vec<CertManifestEntry>,
}

/// Counts emitted by [`Cert::from_manifests`] and [`Cert::from_verified_payload_dirs`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CertBuildStats {
    pub old_entries: usize,
    pub new_entries: usize,
    pub certified: usize,
    pub changed: usize,
    pub only_old: usize,
    pub only_new: usize,
}

/// Encodes `bytes` as lowercase hexadecimal.
pub fn encode_hex(raw_bytes: &[u8]) -> String {
    let mut output = String::with_capacity(raw_bytes.len() * 2);
    for &byte in raw_bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

/// Decodes a 64-character hexadecimal string into a 32-byte digest.
pub fn decode_hex_32(hex: &str) -> Result<[u8; 32], CertError> {
    let hex = hex.trim();
    if hex.len() != 64 {
        return Err(CertError::Manifest(format!(
            "expected 64 hex chars, got {}",
            hex.len()
        )));
    }
    let mut output = [0u8; 32];
    for (target, chunk) in output.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
        let map_error_result = std::str::from_utf8(chunk)
            .map_err(|_| CertError::Manifest("non-ASCII hex digit".to_owned()))?;
        *target = u8::from_str_radix(map_error_result, 16)
            .map_err(|_| CertError::Manifest(format!("invalid hex byte {map_error_result:?}")))?;
    }
    Ok(output)
}

fn atomic_write(file_path: &Path, raw_bytes: &[u8]) -> Result<(), CertError> {
    if let Some(parent) = file_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| CertError::Io(error.to_string()))?;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_nanos());
    let file_name = file_path
        .file_name()
        .map(|item| item.to_string_lossy().into_owned())
        .unwrap_or_else(|| "cert".to_owned());
    let scratch = file_path.with_file_name(format!(".{file_name}.{}-{nanos}.tmp", process::id()));
    let write_resource = (|| -> io::Result<()> {
        let mut open_result = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&scratch)?;
        open_result.write_all(raw_bytes)?;
        open_result.sync_all()?;
        drop(open_result);
        fs::rename(&scratch, file_path)?;
        Ok(())
    })();
    if let Err(error) = write_resource {
        let _ = fs::remove_file(&scratch);
        return Err(CertError::Io(error.to_string()));
    }
    Ok(())
}

impl CertManifest {
    /// Encodes the manifest into canonical, deterministically sorted `VICMAN1` text.
    pub fn encode(&self) -> String {
        let mut sorted = self.entries.clone();
        sorted.sort_by_key(|this_sorted| {
            (
                this_sorted.container_blake3,
                this_sorted.wave32,
                this_sorted.flags,
                this_sorted.rules,
                this_sorted.translated_blake3,
            )
        });
        let mut output = String::with_capacity(192 + sorted.len() * 204);
        let _ = writeln!(output, "{MANIFEST_MAGIC}");
        let _ = writeln!(output, "build {}", encode_hex(&self.build));
        let _ = writeln!(
            output,
            "host_profile {}",
            encode_hex(&self.host_profile_digest)
        );
        for item in &sorted {
            let _ = writeln!(
                output,
                "{} {} {:02x} {} {}",
                encode_hex(&item.container_blake3),
                item.wave32,
                item.flags,
                encode_hex(&item.rules),
                encode_hex(&item.translated_blake3),
            );
        }
        output
    }

    /// Parses and validates a `VICMAN1` manifest.
    pub fn decode(contents: &str) -> Result<Self, CertError> {
        let mut lines = contents
            .lines()
            .map(str::trim)
            .filter(|item| !item.is_empty() && !item.starts_with('#'));
        let magic = lines
            .next()
            .ok_or_else(|| CertError::Manifest("empty manifest".to_owned()))?;
        if magic != MANIFEST_MAGIC {
            return Err(CertError::Manifest(format!(
                "expected header {MANIFEST_MAGIC}, got {magic:?}"
            )));
        }
        let build_line = lines
            .next()
            .ok_or_else(|| CertError::Manifest("missing build line".to_owned()))?;
        let build_hex = build_line
            .strip_prefix("build ")
            .ok_or_else(|| CertError::Manifest(format!("bad build line: {build_line:?}")))?;
        let build = decode_hex_32(build_hex)?;

        let profile_line = lines
            .next()
            .ok_or_else(|| CertError::Manifest("missing host_profile line".to_owned()))?;
        let profile_hex = profile_line.strip_prefix("host_profile ").ok_or_else(|| {
            CertError::Manifest(format!("bad host_profile line: {profile_line:?}"))
        })?;
        let host_profile_digest = decode_hex_32(profile_hex)?;

        let mut entries = Vec::new();
        let mut visited = HashSet::new();
        for (record, text_line) in lines.enumerate() {
            let pieces: Vec<&str> = text_line.split_whitespace().collect();
            if pieces.len() < 5 || pieces.len() > 6 {
                return Err(CertError::Manifest(format!(
                    "entry {record}: expected 5 or 6 fields, found {}",
                    pieces.len()
                )));
            }
            let container_blake3 = decode_hex_32(pieces[0])?;
            let wave32: u8 = pieces[1].parse().map_err(|_| {
                CertError::Manifest(format!("entry {record}: invalid wave32 {:?}", pieces[1]))
            })?;
            if wave32 > 1 {
                return Err(CertError::BadWave32 {
                    entry: record,
                    value: wave32,
                });
            }
            let flag_bits = u8::from_str_radix(pieces[2], 16).map_err(|_| {
                CertError::Manifest(format!("entry {record}: invalid flags {:?}", pieces[2]))
            })?;
            if flag_bits & !KNOWN_FLAGS != 0 {
                return Err(CertError::UnknownFlags {
                    entry: record,
                    value: flag_bits,
                });
            }
            let rules = decode_hex_32(pieces[3])?;
            let translated_blake3 = decode_hex_32(pieces[4])?;
            if !visited.insert((container_blake3, wave32, flag_bits)) {
                return Err(CertError::Duplicate { entry: record });
            }
            entries.push(CertManifestEntry {
                container_blake3,
                wave32,
                flags: flag_bits,
                rules,
                translated_blake3,
            });
        }
        Ok(Self {
            build,
            host_profile_digest,
            entries,
        })
    }

    pub fn read(file_path: &Path) -> Result<Self, CertError> {
        let contents =
            fs::read_to_string(file_path).map_err(|error| CertError::Io(error.to_string()))?;
        Self::decode(&contents)
    }

    pub fn write_atomic(&self, file_path: &Path) -> Result<(), CertError> {
        atomic_write(file_path, self.encode().as_bytes())
    }
}

fn parse_payload_filename(name: &str) -> Option<([u8; 32], u8, u8, [u8; 32])> {
    let stem = name
        .strip_suffix(".vsh4")
        .or_else(|| name.strip_suffix(".dxil"))
        .or_else(|| name.strip_suffix(".bin"))?;
    let pieces: Vec<&str> = stem.split('.').collect();
    match pieces.as_slice() {
        [container_hex] => {
            let container_blake3 = decode_hex_32(container_hex).ok()?;
            Some((container_blake3, 1, 0, [0u8; 32]))
        }
        [container_hex, "quad"] => {
            let container_blake3 = decode_hex_32(container_hex).ok()?;
            Some((container_blake3, 1, FLAG_QUAD_MASK, [0u8; 32]))
        }
        [container_hex, wave_text, flags_hex, rules_hex] => {
            let container_blake3 = decode_hex_32(container_hex).ok()?;
            let wave32: u8 = wave_text.parse().ok()?;
            let flag_bits = u8::from_str_radix(flags_hex, 16).ok()?;
            let rules = decode_hex_32(rules_hex).ok()?;
            if wave32 > 1 || (flag_bits & !KNOWN_FLAGS) != 0 {
                return None;
            }
            Some((container_blake3, wave32, flag_bits, rules))
        }
        _ => None,
    }
}

/// Loads and cross-checks a payload export directory against its mandatory build-generated
/// `manifest.vicman` provenance file. Refuses missing provenance, unrecorded/missing payload
/// files, or any byte hash that disagrees with the recorded manifest.
fn verified_manifest_from_payload_dir(folder: &Path) -> Result<CertManifest, CertError> {
    let prov_path = folder.join(PROVENANCE_FILE);
    if !prov_path.is_file() {
        return Err(CertError::MissingProvenance(format!(
            "{} not found in {}",
            PROVENANCE_FILE,
            folder.display()
        )));
    }
    let manifest = CertManifest::read(&prov_path)?;

    let mut expected_by_key: HashMap<([u8; 32], u8, u8), CertManifestEntry> =
        HashMap::with_capacity(manifest.entries.len());
    for (index, &this_entry) in manifest.entries.iter().enumerate() {
        if expected_by_key
            .insert(
                (
                    this_entry.container_blake3,
                    this_entry.wave32,
                    this_entry.flags,
                ),
                this_entry,
            )
            .is_some()
        {
            return Err(CertError::Duplicate { entry: index });
        }
    }

    let mut paths = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(current) = stack.pop() {
        let rd = fs::read_dir(&current).map_err(|error| CertError::Io(error.to_string()))?;
        for item in rd {
            let record = item.map_err(|error| CertError::Io(error.to_string()))?;
            let file_path = record.path();
            if file_path.is_dir() {
                stack.push(file_path);
            } else if file_path.is_file() && file_path != prov_path {
                paths.push(file_path);
            }
        }
    }
    paths.sort();

    let mut verified_keys = HashSet::with_capacity(expected_by_key.len());
    for file_path in paths {
        let Some(name) = file_path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let Some((container_blake3, wave32, flag_bits, rules)) = parse_payload_filename(name)
        else {
            continue;
        };
        let lookup_key = (container_blake3, wave32, flag_bits);
        if !verified_keys.insert(lookup_key) {
            return Err(CertError::Duplicate {
                entry: verified_keys.len() - 1,
            });
        }
        let Some(recorded) = expected_by_key.get(&lookup_key) else {
            return Err(CertError::ProvenanceMismatch(format!(
                "{} contains payload {} not recorded in {}",
                folder.display(),
                name,
                PROVENANCE_FILE
            )));
        };
        if recorded.rules != rules {
            return Err(CertError::ProvenanceMismatch(format!(
                "{}: rules in {} disagree with {}",
                folder.display(),
                name,
                PROVENANCE_FILE
            )));
        }
        let raw_bytes = fs::read(&file_path).map_err(|error| CertError::Io(error.to_string()))?;
        let actual = *blake3::hash(&raw_bytes).as_bytes();
        if actual != recorded.translated_blake3 {
            return Err(CertError::ProvenanceMismatch(format!(
                "{}: payload bytes in {} disagree with {}",
                folder.display(),
                name,
                PROVENANCE_FILE
            )));
        }
    }

    if verified_keys.len() != expected_by_key.len() {
        return Err(CertError::ProvenanceMismatch(format!(
            "{}: {} manifest entries have no matching payload file on disk",
            folder.display(),
            expected_by_key.len() - verified_keys.len()
        )));
    }
    Ok(manifest)
}

fn check_expected_provenance(
    cert_manifest: &CertManifest,
    updated: &CertManifest,
    expected_old_build: Option<[u8; 32]>,
    expected_new_build: Option<[u8; 32]>,
    expected_host_profile: Option<[u8; 32]>,
) -> Result<(), CertError> {
    if let Some(exp) = expected_old_build
        && cert_manifest.build != exp
    {
        return Err(CertError::ProvenanceMismatch(format!(
            "old manifest build {} != expected {}",
            encode_hex(&cert_manifest.build),
            encode_hex(&exp)
        )));
    }
    if let Some(exp) = expected_new_build
        && updated.build != exp
    {
        return Err(CertError::ProvenanceMismatch(format!(
            "new manifest build {} != expected {}",
            encode_hex(&updated.build),
            encode_hex(&exp)
        )));
    }
    if let Some(exp) = expected_host_profile
        && (cert_manifest.host_profile_digest != exp || updated.host_profile_digest != exp)
    {
        return Err(CertError::ProvenanceMismatch(format!(
            "manifest host profile does not match expected {}",
            encode_hex(&exp)
        )));
    }
    Ok(())
}

impl Cert {
    /// Deterministically builds a `VICCERT2` certificate from two build manifests,
    /// certifying every entry whose translated payload digest is bit-identical across builds
    /// and dropping every entry whose output changed or is missing in either build.
    pub fn from_manifests(
        cert_manifest: &CertManifest,
        updated: &CertManifest,
    ) -> Result<(Self, CertBuildStats), CertError> {
        if cert_manifest.build == updated.build {
            return Err(CertError::SameBuild);
        }
        if cert_manifest.host_profile_digest != updated.host_profile_digest {
            return Err(CertError::HostProfileMismatch);
        }
        let mut old_by_key: HashMap<([u8; 32], u8, u8), CertManifestEntry> =
            HashMap::with_capacity(cert_manifest.entries.len());
        for (index, &this_entry) in cert_manifest.entries.iter().enumerate() {
            if this_entry.wave32 > 1 {
                return Err(CertError::BadWave32 {
                    entry: index,
                    value: this_entry.wave32,
                });
            }
            if this_entry.flags & !KNOWN_FLAGS != 0 {
                return Err(CertError::UnknownFlags {
                    entry: index,
                    value: this_entry.flags,
                });
            }
            if old_by_key
                .insert(
                    (
                        this_entry.container_blake3,
                        this_entry.wave32,
                        this_entry.flags,
                    ),
                    this_entry,
                )
                .is_some()
            {
                return Err(CertError::Duplicate { entry: index });
            }
        }

        let mut new_seen = HashSet::with_capacity(updated.entries.len());
        let mut entries = Vec::new();
        let mut statistics = CertBuildStats {
            old_entries: cert_manifest.entries.len(),
            new_entries: updated.entries.len(),
            ..CertBuildStats::default()
        };
        for (index, &ne) in updated.entries.iter().enumerate() {
            if ne.wave32 > 1 {
                return Err(CertError::BadWave32 {
                    entry: index,
                    value: ne.wave32,
                });
            }
            if ne.flags & !KNOWN_FLAGS != 0 {
                return Err(CertError::UnknownFlags {
                    entry: index,
                    value: ne.flags,
                });
            }
            let lookup_key = (ne.container_blake3, ne.wave32, ne.flags);
            if !new_seen.insert(lookup_key) {
                return Err(CertError::Duplicate { entry: index });
            }
            match old_by_key.get(&lookup_key) {
                Some(&oe) if oe.translated_blake3 == ne.translated_blake3 => {
                    entries.push(CertEntry {
                        container_blake3: ne.container_blake3,
                        wave32: ne.wave32,
                        flags: ne.flags,
                        rules_old: oe.rules,
                        rules_new: ne.rules,
                        translated_blake3: ne.translated_blake3,
                    });
                    statistics.certified += 1;
                }
                Some(_) => {
                    statistics.changed += 1;
                }
                None => {
                    statistics.only_new += 1;
                }
            }
        }
        statistics.only_old = old_by_key.len() - (statistics.certified + statistics.changed);
        if entries.len() > MAX_ENTRIES as usize {
            return Err(CertError::TooManyEntries(
                entries.len().min(u32::MAX as usize) as u32,
            ));
        }
        entries.sort_by_key(|this_entry| {
            (
                this_entry.container_blake3,
                this_entry.wave32,
                this_entry.flags,
                this_entry.rules_new,
            )
        });
        let cert = Self {
            old_build: cert_manifest.build,
            new_build: updated.build,
            host_profile_digest: updated.host_profile_digest,
            entries,
        };
        Ok((cert, statistics))
    }

    /// Builds a `VICCERT2` certificate from two build-generated manifests while asserting
    /// optional expected build/profile digests fail-closed.
    pub fn from_verified_manifests(
        cert_manifest: &CertManifest,
        updated: &CertManifest,
        expected_old_build: Option<[u8; 32]>,
        expected_new_build: Option<[u8; 32]>,
        expected_host_profile: Option<[u8; 32]>,
    ) -> Result<(Self, CertBuildStats), CertError> {
        check_expected_provenance(
            cert_manifest,
            updated,
            expected_old_build,
            expected_new_build,
            expected_host_profile,
        )?;
        Self::from_manifests(cert_manifest, updated)
    }

    /// Deterministically builds a `VICCERT2` certificate from two payload directories that each
    /// contain a build-generated `manifest.vicman` provenance file matching every payload file on
    /// disk. Never trusts raw CLI build IDs without matching provenance.
    pub fn from_verified_payload_dirs(
        old_folder: &Path,
        new_folder: &Path,
        expected_old_build: Option<[u8; 32]>,
        expected_new_build: Option<[u8; 32]>,
        expected_host_profile: Option<[u8; 32]>,
    ) -> Result<(Self, CertBuildStats), CertError> {
        let previous = verified_manifest_from_payload_dir(old_folder)?;
        let updated = verified_manifest_from_payload_dir(new_folder)?;
        Self::from_verified_manifests(
            &previous,
            &updated,
            expected_old_build,
            expected_new_build,
            expected_host_profile,
        )
    }

    /// Validates, encodes (including full-artifact integrity checksum), and atomically writes
    /// the certificate to `path`.
    pub fn write_atomic(&self, file_path: &Path) -> Result<(), CertError> {
        let raw_bytes = self.encode();
        let _ = Self::decode(&raw_bytes)?;
        atomic_write(file_path, &raw_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cert(number: usize) -> Cert {
        let entries = (0..number)
            .map(|index| {
                let b = index as u8;
                CertEntry {
                    container_blake3: [b.wrapping_add(1); 32],
                    wave32: (index & 1) as u8,
                    flags: (index & 3) as u8,
                    rules_old: [b.wrapping_add(2); 32],
                    rules_new: [b.wrapping_add(3); 32],
                    translated_blake3: *blake3::hash(&[b]).as_bytes(),
                }
            })
            .collect();
        Cert {
            old_build: [0xa0; 32],
            new_build: [0xb0; 32],
            host_profile_digest: [0xc0; 32],
            entries,
        }
    }

    fn resign(raw_bytes: &mut [u8]) {
        let body_length = raw_bytes.len() - CHECKSUM_LEN;
        let checksum = integrity_checksum(&raw_bytes[..body_length]);
        raw_bytes[body_length..].copy_from_slice(&checksum);
    }

    #[test]
    fn round_trips_byte_for_byte() {
        for item in [0, 1, 7] {
            let cert_result = cert(item);
            let raw_bytes = cert_result.encode();
            assert_eq!(
                raw_bytes.len(),
                HEADER_LEN + item * ENTRY_LEN + CHECKSUM_LEN
            );
            assert_eq!(&raw_bytes[..8], MAGIC);
            assert_eq!(Cert::decode(&raw_bytes).unwrap(), cert_result);
            assert_eq!(Cert::decode(&raw_bytes).unwrap().encode(), raw_bytes);
        }
    }

    #[test]
    fn refuses_hostile_input_and_same_length_corruption() {
        let good = cert(3).encode();
        for cut in [0, 7, HEADER_LEN - 1] {
            assert_eq!(Cert::decode(&good[..cut]), Err(CertError::TooShort(cut)));
        }
        for cut in [HEADER_LEN, good.len() - 1] {
            assert!(matches!(
                Cert::decode(&good[..cut]),
                Err(CertError::Length { .. })
            ));
        }
        let mut longer = good.clone();
        longer.push(0);
        assert!(matches!(
            Cert::decode(&longer),
            Err(CertError::Length { .. })
        ));
        let mut legacy_v1 = good.clone();
        legacy_v1[7] = b'1';
        assert_eq!(Cert::decode(&legacy_v1), Err(CertError::BadMagic));
        let mut huge = good.clone();
        huge[HEADER_LEN - 4..HEADER_LEN].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            Cert::decode(&huge),
            Err(CertError::TooManyEntries(u32::MAX))
        );
        let mut lying = good.clone();
        lying[HEADER_LEN - 4..HEADER_LEN].copy_from_slice(&4u32.to_le_bytes());
        assert!(matches!(
            Cert::decode(&lying),
            Err(CertError::Length { .. })
        ));

        // Same-length 1-bit flip in header, entry body, and trailer must fail checksum.
        for flip_at in [
            8,
            HEADER_LEN + 5,
            HEADER_LEN + ENTRY_LEN + 10,
            good.len() - 1,
        ] {
            let mut flipped = good.clone();
            flipped[flip_at] ^= 0x01;
            assert_eq!(
                Cert::decode(&flipped),
                Err(CertError::BadChecksum),
                "1-bit flip at offset {flip_at} must be rejected"
            );
        }

        // Mixed-generation same-length splice: incoming header from cert_new + entries from cert_old
        // (same entry count) with either trailer must fail closed with BadChecksum!
        let old_cert = cert(3);
        let mut new_cert = cert(3);
        new_cert.new_build = [0xd0; 32];
        new_cert.entries[1].translated_blake3 = [0xee; 32];
        let old_bytes = old_cert.encode();
        let new_bytes = new_cert.encode();
        assert_eq!(old_bytes.len(), new_bytes.len());
        let mut mixed_a = Vec::with_capacity(old_bytes.len());
        mixed_a.extend_from_slice(&new_bytes[..HEADER_LEN]);
        mixed_a.extend_from_slice(&old_bytes[HEADER_LEN..]);
        assert_eq!(Cert::decode(&mixed_a), Err(CertError::BadChecksum));
        let mut mixed_b = Vec::with_capacity(old_bytes.len());
        mixed_b.extend_from_slice(&new_bytes[..HEADER_LEN]);
        mixed_b.extend_from_slice(&old_bytes[HEADER_LEN..old_bytes.len() - CHECKSUM_LEN]);
        mixed_b.extend_from_slice(&new_bytes[new_bytes.len() - CHECKSUM_LEN..]);
        assert_eq!(Cert::decode(&mixed_b), Err(CertError::BadChecksum));

        // Structural checks still fire even if an attacker re-signs the checksum.
        let mut wave = good.clone();
        wave[HEADER_LEN + 32] = 2;
        resign(&mut wave);
        assert_eq!(
            Cert::decode(&wave),
            Err(CertError::BadWave32 { entry: 0, value: 2 })
        );
        let mut flag_bits = good.clone();
        flag_bits[HEADER_LEN + ENTRY_LEN + 33] = 0b0100_0000;
        resign(&mut flag_bits);
        assert_eq!(
            Cert::decode(&flag_bits),
            Err(CertError::UnknownFlags {
                entry: 1,
                value: 0b0100_0000
            })
        );
        let mut dup = cert(2);
        dup.entries[1] = dup.entries[0];
        dup.entries[1].translated_blake3 = [9; 32];
        assert_eq!(
            Cert::decode(&dup.encode()),
            Err(CertError::Duplicate { entry: 1 })
        );
        let mut same = cert(1);
        same.new_build = same.old_build;
        assert_eq!(Cert::decode(&same.encode()), Err(CertError::SameBuild));
        for index in 0..=255u8 {
            let mut fuzz = good.clone();
            let location = (index as usize * 37) % fuzz.len();
            fuzz[location] ^= index.max(1);
            assert!(Cert::decode(&fuzz).is_err());
        }
    }

    #[test]
    fn arms_only_for_its_build_and_host_and_finds_by_lookup() {
        let cert_result = cert(4);
        assert!(cert_result.clone().arm(&[0xa0; 32], &[0xc0; 32]).is_none());
        assert!(cert_result.clone().arm(&[0xb0; 32], &[0xc1; 32]).is_none());
        let armed = cert_result.clone().arm(&[0xb0; 32], &[0xc0; 32]).unwrap();
        assert_eq!(armed.len(), 4);
        assert_eq!(armed.old_build, [0xa0; 32]);
        for record in &cert_result.entries {
            assert_eq!(armed.find(&record.lookup()), Some(record));
            let mut another = record.lookup();
            another.rules_new[0] ^= 1;
            assert_eq!(armed.find(&another), None);
        }
        assert!(cert_result.entries[1].certifies(&[1]));
        assert!(!cert_result.entries[1].certifies(&[2]));
    }

    #[test]
    fn reads_from_disk_and_refuses_an_oversized_file() {
        let dir = std::env::temp_dir().join(format!("velo-cert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("translations.viccert");
        std::fs::write(&file_path, cert(2).encode()).unwrap();
        assert_eq!(Cert::read(&file_path).unwrap(), cert(2));
        assert!(matches!(
            Cert::read(&dir.join("missing.viccert")),
            Err(CertError::Io(_))
        ));
        let big = std::fs::File::create(dir.join("big.viccert")).unwrap();
        big.set_len((HEADER_LEN + MAX_ENTRIES as usize * ENTRY_LEN + CHECKSUM_LEN + 1) as u64)
            .unwrap();
        assert!(matches!(
            Cert::read(&dir.join("big.viccert")),
            Err(CertError::Length { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_round_trip_and_deterministic_cert_generation() {
        let mut old_entries = Vec::new();
        let mut new_entries = Vec::new();
        for index in 0u8..20 {
            let container = *blake3::hash(&[b'c', index]).as_bytes();
            let rules_old = *blake3::hash(&[b'r', 0, index]).as_bytes();
            let rules_new = *blake3::hash(&[b'r', 1, index]).as_bytes();
            let old_payload = *blake3::hash(&[b'p', index]).as_bytes();
            // Simulate 6 changed shaders out of 20.
            let new_payload = if index < 6 {
                *blake3::hash(&[b'q', index]).as_bytes()
            } else {
                old_payload
            };
            old_entries.push(CertManifestEntry {
                container_blake3: container,
                wave32: 1,
                flags: if index == 19 { FLAG_QUAD_MASK } else { 0 },
                rules: rules_old,
                translated_blake3: old_payload,
            });
            new_entries.push(CertManifestEntry {
                container_blake3: container,
                wave32: 1,
                flags: if index == 19 { FLAG_QUAD_MASK } else { 0 },
                rules: rules_new,
                translated_blake3: new_payload,
            });
        }
        let mut new_reversed = new_entries.clone();
        new_reversed.reverse();

        let old_m = CertManifest {
            build: [0x11; 32],
            host_profile_digest: [0x33; 32],
            entries: old_entries,
        };
        let new_m = CertManifest {
            build: [0x22; 32],
            host_profile_digest: [0x33; 32],
            entries: new_entries,
        };
        let new_m_rev = CertManifest {
            build: [0x22; 32],
            host_profile_digest: [0x33; 32],
            entries: new_reversed,
        };

        let encoded = old_m.encode();
        let decoded = CertManifest::decode(&encoded).unwrap();
        assert_eq!(decoded.encode(), encoded);

        let (cert_a, statistics_a) = Cert::from_manifests(&old_m, &new_m).unwrap();
        let (cert_b, statistics_b) = Cert::from_manifests(&old_m, &new_m_rev).unwrap();
        assert_eq!(
            cert_a.encode(),
            cert_b.encode(),
            "cert output must be deterministic"
        );
        assert_eq!(statistics_a, statistics_b);
        assert_eq!(statistics_a.certified, 14);
        assert_eq!(statistics_a.changed, 6);
        assert_eq!(statistics_a.only_old, 0);
        assert_eq!(statistics_a.only_new, 0);

        let round = Cert::decode(&cert_a.encode()).unwrap();
        assert_eq!(round, cert_a);
        let armed = round.arm(&[0x22; 32], &[0x33; 32]).unwrap();
        assert_eq!(armed.len(), 14);

        let mut bad_profile = new_m.clone();
        bad_profile.host_profile_digest = [0x44; 32];
        assert_eq!(
            Cert::from_manifests(&old_m, &bad_profile),
            Err(CertError::HostProfileMismatch)
        );
        let mut same_build = new_m.clone();
        same_build.build = old_m.build;
        assert_eq!(
            Cert::from_manifests(&old_m, &same_build),
            Err(CertError::SameBuild)
        );
    }

    #[test]
    fn verified_payload_dirs_rejects_mislabeled_missing_or_tampered_exports() {
        let root = std::env::temp_dir().join(format!("velo-cert-dirs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let old_dir = root.join("old");
        let new_dir = root.join("new");
        let stale_copy = root.join("stale-copy-of-old");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::create_dir_all(&stale_copy).unwrap();

        let bytes = *blake3::hash(b"unchanged-base").as_bytes();
        let h1 = *blake3::hash(b"changed-base").as_bytes();
        let h2 = *blake3::hash(b"unchanged-quad").as_bytes();
        let r_old = [0xaa; 32];
        let r_new = [0xbb; 32];

        let write_payload = |folder: &Path,
                             this_bytes: [u8; 32],
                             wave32: u8,
                             flag_bits: u8,
                             rules: [u8; 32],
                             raw_bytes: &[u8]| {
            std::fs::write(
                folder.join(format!(
                    "{}.{}.{:02x}.{}.vsh4",
                    encode_hex(&this_bytes),
                    wave32,
                    flag_bits,
                    encode_hex(&rules)
                )),
                raw_bytes,
            )
            .unwrap();
            CertManifestEntry {
                container_blake3: this_bytes,
                wave32,
                flags: flag_bits,
                rules,
                translated_blake3: *blake3::hash(raw_bytes).as_bytes(),
            }
        };

        let old_entries = vec![
            write_payload(&old_dir, bytes, 1, 0, r_old, b"same-vsh4-bytes"),
            write_payload(&old_dir, h1, 1, 0, [0; 32], b"old-dxil"),
            write_payload(&old_dir, h2, 1, FLAG_QUAD_MASK, [0; 32], b"same-quad"),
        ];
        let new_entries = vec![
            write_payload(&new_dir, bytes, 1, 0, r_new, b"same-vsh4-bytes"),
            write_payload(&new_dir, h1, 1, 0, [0; 32], b"new-dxil"),
            write_payload(&new_dir, h2, 1, FLAG_QUAD_MASK, [0; 32], b"same-quad"),
        ];

        // 1. Without build-generated `manifest.vicman` provenance, directory emit MUST fail closed!
        assert!(matches!(
            Cert::from_verified_payload_dirs(
                &old_dir,
                &new_dir,
                Some([1; 32]),
                Some([2; 32]),
                Some([3; 32])
            ),
            Err(CertError::MissingProvenance(_))
        ));

        let old_m = CertManifest {
            build: [1; 32],
            host_profile_digest: [3; 32],
            entries: old_entries.clone(),
        };
        let new_m = CertManifest {
            build: [2; 32],
            host_profile_digest: [3; 32],
            entries: new_entries,
        };
        old_m.write_atomic(&old_dir.join(PROVENANCE_FILE)).unwrap();
        new_m.write_atomic(&new_dir.join(PROVENANCE_FILE)).unwrap();

        // 2. Stale copy of `old_dir` supplied as `new_dir` (even with CLI claiming new_build=[2;32])
        //    MUST fail closed before writing a certificate!
        for record in std::fs::read_dir(&old_dir).unwrap() {
            let record = record.unwrap();
            std::fs::copy(record.path(), stale_copy.join(record.file_name())).unwrap();
        }
        assert!(matches!(
            Cert::from_verified_payload_dirs(
                &old_dir,
                &stale_copy,
                Some([1; 32]),
                Some([2; 32]),
                Some([3; 32])
            ),
            Err(CertError::ProvenanceMismatch(_))
        ));
        assert_eq!(
            Cert::from_verified_payload_dirs(&old_dir, &stale_copy, None, None, None),
            Err(CertError::SameBuild)
        );

        // 3. Valid provenance + matching payloads produces the exact expected VICCERT2 cert.
        let (cert, statistics) = Cert::from_verified_payload_dirs(
            &old_dir,
            &new_dir,
            Some([1; 32]),
            Some([2; 32]),
            Some([3; 32]),
        )
        .unwrap();
        assert_eq!(statistics.certified, 2);
        assert_eq!(statistics.changed, 1);

        let output = root.join("translations.viccert");
        cert.write_atomic(&output).unwrap();
        let loaded = Cert::read(&output).unwrap();
        assert_eq!(loaded, cert);

        // 4. Tampering with one payload file after manifest generation MUST fail closed!
        std::fs::write(
            new_dir.join(format!(
                "{}.1.00.{}.vsh4",
                encode_hex(&bytes),
                encode_hex(&r_new)
            )),
            b"tampered-bytes",
        )
        .unwrap();
        assert!(matches!(
            Cert::from_verified_payload_dirs(&old_dir, &new_dir, None, None, None),
            Err(CertError::ProvenanceMismatch(_))
        ));

        let _ = std::fs::remove_dir_all(&root);
    }
}
