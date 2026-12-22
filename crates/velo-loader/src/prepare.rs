//! Turns a title's image into something the Windows loader maps but does
//! not run. Pure byte manipulation, so it is testable on any host.

use velo_pe::layout::{self, dir, dll_flags, file_flags};
use velo_pe::{ImageInfo, PeError};

#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    #[error(transparent)]
    Pe(#[from] PeError),
    #[error("cannot patch image: {0}")]
    Patch(&'static str),
}

/// A patched copy of an image plus everything we need from the original.
#[derive(Debug, Clone)]
pub struct PreparedImage {
    /// Parsed from the *original* bytes: imports, TLS callbacks and entry
    /// point as the title expects them.
    pub info: ImageInfo,
    /// The patched bytes to hand to the Windows loader.
    pub bytes: Vec<u8>,
    /// BLAKE3 of the original bytes: identifies the exact build.
    pub original_hash: blake3::Hash,
}

impl PreparedImage {
    /// File name for the patched copy, unique per original build.
    pub fn file_name(&self) -> String {
        format!("velo-image-{}.dll", &self.original_hash.to_hex()[..16])
    }
}

/// Produces the patched copy. The changes are:
///
/// * `IMAGE_FILE_DLL` set, entry point cleared: the OS maps it like a DLL
///   and calls nothing;
/// * import directory points to its empty terminator and the bound-import
///   directory is cleared: we bind the original slots using `info.imports`;
/// * TLS callback pointer cleared: the OS still allocates static TLS for
///   the image, but callbacks only run when we call them (after binding);
///   its base relocation is made a no-op so the 0 survives a rebase;
/// * `FORCE_INTEGRITY` cleared, checksum zeroed: the copy is unsigned.
pub fn prepare(initial: &[u8]) -> Result<PreparedImage, PrepareError> {
    let details = ImageInfo::parse(initial)?;
    let mut raw_bytes = initial.to_vec();

    let fh = layout::file_header_offset(&raw_bytes).ok_or(PrepareError::Patch("no file header"))?;
    let option = layout::optional_header_offset(&raw_bytes)
        .ok_or(PrepareError::Patch("no optional header"))?;

    let characteristics = details.characteristics | file_flags::DLL;
    write_u16(
        &mut raw_bytes,
        fh + layout::FILE_HEADER_CHARACTERISTICS,
        characteristics,
    )?;
    write_u32(
        &mut raw_bytes,
        option + layout::OPT_ADDRESS_OF_ENTRY_POINT,
        0,
    )?;
    write_u32(&mut raw_bytes, option + layout::OPT_CHECKSUM, 0)?;
    let library_characteristics = details.dll_characteristics & !dll_flags::FORCE_INTEGRITY;
    write_u16(
        &mut raw_bytes,
        option + layout::OPT_DLL_CHARACTERISTICS,
        library_characteristics,
    )?;

    // Windows 10 assigns static TLS to the prepared DLL when its empty
    // import table is present. The parser has already walked one descriptor
    // per module up to the null terminator, regardless of the recorded Size.
    if let Some(location) = layout::data_directory_offset(&raw_bytes, dir::IMPORT) {
        let image_offset =
            layout::read_u32(&raw_bytes, location).ok_or(PrepareError::Patch("no import RVA"))?;
        if image_offset != 0 {
            let terminator = u32::try_from(details.imports.len())
                .ok()
                .and_then(|total| total.checked_mul(IMPORT_DESCRIPTOR_SIZE))
                .and_then(|displacement| image_offset.checked_add(displacement))
                .ok_or(PrepareError::Patch("import terminator RVA overflow"))?;
            write_u32(&mut raw_bytes, location, terminator)?;
            write_u32(&mut raw_bytes, location + 4, IMPORT_DESCRIPTOR_SIZE)?;
        }
    }
    if let Some(location) = layout::data_directory_offset(&raw_bytes, dir::BOUND_IMPORT) {
        write(&mut raw_bytes, location, &[0; layout::DATA_DIRECTORY_SIZE])?;
    }

    if let Some(tls) = &details.tls
        && tls.callbacks_va != 0
    {
        let location = details
            .rva_to_file_offset(tls.directory_rva)
            .ok_or(PrepareError::Patch("TLS directory is not file-backed"))?;
        write_u64(
            &mut raw_bytes,
            location as usize + layout::TLS64_ADDRESS_OF_CALLBACKS,
            0,
        )?;
        // The field's base relocation would turn the 0 into `delta` whenever
        // the loader maps the copy away from its preferred base (Wine always
        // does for DYNAMIC_BASE images), and the loader then reads callbacks
        // from there. Make that entry a no-op.
        let field_image_offset = tls.directory_rva + layout::TLS64_ADDRESS_OF_CALLBACKS as u32;
        for (record, target) in dir64_relocations(&raw_bytes, &details) {
            if target == field_image_offset {
                write_u16(&mut raw_bytes, record, 0)?; // IMAGE_REL_BASED_ABSOLUTE
            }
        }
    }

    Ok(PreparedImage {
        info: details,
        bytes: raw_bytes,
        original_hash: blake3::hash(initial),
    })
}

/// Size of an IMAGE_IMPORT_DESCRIPTOR in the PE file.
const IMPORT_DESCRIPTOR_SIZE: u32 = 20;

/// Every `IMAGE_REL_BASED_DIR64` base relocation: (file offset of its entry,
/// RVA it patches). Empty if the image has no readable relocation table.
fn dir64_relocations(raw_bytes: &[u8], image_details: &ImageInfo) -> Vec<(usize, u32)> {
    const DIR64: u16 = 10;
    let mut output = Vec::new();
    let Some(d) = layout::data_directory_offset(raw_bytes, dir::BASERELOC) else {
        return output;
    };
    let (Some(image_offset), Some(size)) = (
        layout::read_u32(raw_bytes, d),
        layout::read_u32(raw_bytes, d + 4),
    ) else {
        return output;
    };
    let Some(begin) = image_details
        .rva_to_file_offset(image_offset)
        .filter(|_| size != 0)
    else {
        return output;
    };
    let (mut location, finish) = (begin as usize, begin as usize + size as usize);
    while location + 8 <= finish {
        let (Some(page), Some(block)) = (
            layout::read_u32(raw_bytes, location),
            layout::read_u32(raw_bytes, location + 4),
        ) else {
            break;
        };
        let block = block as usize;
        if block < 8 || location + block > finish {
            break;
        }
        for record in (location + 8..location + block).step_by(2) {
            let Some(byte) = raw_bytes.get(record..record + 2) else {
                break;
            };
            let from_le_bytes_result = u16::from_le_bytes([byte[0], byte[1]]);
            if from_le_bytes_result >> 12 == DIR64 {
                output.push((record, page + u32::from(from_le_bytes_result & 0xFFF)));
            }
        }
        location += block;
    }
    output
}

fn write_u16(raw_bytes: &mut [u8], location: usize, number: u16) -> Result<(), PrepareError> {
    write(raw_bytes, location, &number.to_le_bytes())
}
fn write_u32(raw_bytes: &mut [u8], location: usize, number: u32) -> Result<(), PrepareError> {
    write(raw_bytes, location, &number.to_le_bytes())
}
fn write_u64(raw_bytes: &mut [u8], location: usize, number: u64) -> Result<(), PrepareError> {
    write(raw_bytes, location, &number.to_le_bytes())
}
fn write(raw_bytes: &mut [u8], location: usize, bytes: &[u8]) -> Result<(), PrepareError> {
    raw_bytes
        .get_mut(location..location + bytes.len())
        .ok_or(PrepareError::Patch("header field outside of file"))?
        .copy_from_slice(bytes);
    Ok(())
}
