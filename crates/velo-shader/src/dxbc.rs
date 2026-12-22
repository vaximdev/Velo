//! The DXBC container: a header, then a table of FourCC-tagged parts.
//!
//! ```text
//! 0x00  "DXBC"
//! 0x04  digest[16]
//! 0x14  version major u16, minor u16
//! 0x18  total size u32
//! 0x1C  part count u32
//! 0x20  part offsets u32[count]
//! part: fourcc[4], size u32, data[size]
//! ```

use crate::ShaderError;
use std::fmt;
use std::fmt::Formatter;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FourCC(pub [u8; 4]);

impl FourCC {
    pub const DXIL: FourCC = FourCC(*b"DXIL");
    pub const STAT: FourCC = FourCC(*b"STAT");
    pub const RTS0: FourCC = FourCC(*b"RTS0");
    pub const PSV0: FourCC = FourCC(*b"PSV0");
    pub const ISG1: FourCC = FourCC(*b"ISG1");
    pub const OSG1: FourCC = FourCC(*b"OSG1");
    /// Per-primitive outputs of a mesh shader.
    pub const PSG1: FourCC = FourCC(*b"PSG1");
    pub const SFI0: FourCC = FourCC(*b"SFI0");
    pub const HASH: FourCC = FourCC(*b"HASH");
    pub const ILDB: FourCC = FourCC(*b"ILDB");
    pub const ILDN: FourCC = FourCC(*b"ILDN");
}

impl fmt::Debug for FourCC {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self)
    }
}

impl fmt::Display for FourCC {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        for &item in &self.0 {
            let c = if item.is_ascii_graphic() {
                item as char
            } else {
                '.'
            };
            write!(formatter, "{c}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Part<'a> {
    pub fourcc: FourCC,
    /// Offset of the part header within the container.
    pub offset: usize,
    pub data: &'a [u8],
}

#[derive(Debug, Clone)]
pub struct Container<'a> {
    pub digest: [u8; 16],
    pub version: (u16, u16),
    /// The header's total size, checked against the data: the container is
    /// exactly this many bytes, whatever follows it.
    pub size: usize,
    pub parts: Vec<Part<'a>>,
    /// The container's bytes (`size` of them): what the hash a program is known by is taken
    /// of.
    pub raw: &'a [u8],
}

const HEADER_SIZE: usize = 0x20;
const MAX_PARTS: usize = 256;

impl<'a> Container<'a> {
    pub fn parse(raw_bytes: &'a [u8]) -> Result<Self, ShaderError> {
        if raw_bytes.len() < HEADER_SIZE || &raw_bytes[0..4] != b"DXBC" {
            return Err(ShaderError::NotDxbc);
        }
        let digest = raw_bytes[4..20].try_into().expect("16 bytes");
        let version = (u16_at(raw_bytes, 0x14)?, u16_at(raw_bytes, 0x16)?);
        let total = u32_at(raw_bytes, 0x18)? as usize;
        if total > raw_bytes.len() || total < HEADER_SIZE {
            return Err(ShaderError::Malformed("container size disagrees with data"));
        }
        let payload = &raw_bytes[..total];
        let count = u32_at(payload, 0x1C)? as usize;
        if count > MAX_PARTS {
            return Err(ShaderError::Malformed("implausible part count"));
        }
        let mut pieces = Vec::with_capacity(count);
        for index in 0..count {
            let displacement = u32_at(payload, HEADER_SIZE + 4 * index)? as usize;
            let fourcc = FourCC(
                payload
                    .get(displacement..displacement + 4)
                    .ok_or(ShaderError::Malformed("part header out of bounds"))?
                    .try_into()
                    .expect("4 bytes"),
            );
            let size = u32_at(payload, displacement + 4)? as usize;
            let content = payload
                .get(displacement + 8..displacement + 8 + size)
                .ok_or(ShaderError::Malformed("part data out of bounds"))?;
            pieces.push(Part {
                fourcc,
                offset: displacement,
                data: content,
            });
        }
        Ok(Container {
            digest,
            version,
            size: total,
            parts: pieces,
            raw: payload,
        })
    }

    pub fn part(&self, fourcc: FourCC) -> Option<&Part<'a>> {
        self.parts
            .iter()
            .find(|this_part| this_part.fourcc == fourcc)
    }
}

pub(crate) fn u16_at(raw_bytes: &[u8], location: usize) -> Result<u16, ShaderError> {
    raw_bytes
        .get(location..location + 2)
        .map(|byte| u16::from_le_bytes(byte.try_into().expect("2 bytes")))
        .ok_or(ShaderError::Malformed("truncated"))
}

pub(crate) fn u32_at(raw_bytes: &[u8], location: usize) -> Result<u32, ShaderError> {
    raw_bytes
        .get(location..location + 4)
        .map(|byte| u32::from_le_bytes(byte.try_into().expect("4 bytes")))
        .ok_or(ShaderError::Malformed("truncated"))
}

pub(crate) fn u64_at(raw_bytes: &[u8], location: usize) -> Result<u64, ShaderError> {
    raw_bytes
        .get(location..location + 8)
        .map(|byte| u64::from_le_bytes(byte.try_into().expect("8 bytes")))
        .ok_or(ShaderError::Malformed("truncated"))
}
