//! Reads an image file into an [`ImageInfo`]. One submodule per table.

mod exports;
mod imports;
mod tls;

use object::read::pe::{ImageNtHeaders, ImageOptionalHeader, PeFile64};
use object::{FileKind, LittleEndian as LE, Object};

use crate::layout::{dir, file_flags};
use crate::{CodeViewInfo, ImageInfo, MACHINE_AMD64, PeError, SectionInfo};

/// An image being read: its bytes, and the headers `object` found in them.
struct Reader<'data> {
    bytes: &'data [u8],
    file: PeFile64<'data>,
}

impl ImageInfo {
    /// Parses a complete PE32+ x86-64 image from its file bytes.
    pub fn parse(raw_bytes: &[u8]) -> Result<Self, PeError> {
        Reader::open(raw_bytes)?.read()
    }
}

impl<'data> Reader<'data> {
    fn open(raw_bytes: &'data [u8]) -> Result<Self, PeError> {
        match FileKind::parse(raw_bytes)? {
            FileKind::Pe64 => {}
            another => return unsupported(format!("expected PE32+, found {another:?}")),
        }
        let file = PeFile64::parse(raw_bytes)?;
        match file.nt_headers().file_header().machine.get(LE).0 {
            MACHINE_AMD64 => Ok(Self {
                bytes: raw_bytes,
                file,
            }),
            another => unsupported(format!("machine 0x{another:04x} is not AMD64")),
        }
    }

    fn read(&self) -> Result<ImageInfo, PeError> {
        let header = self.file.nt_headers().file_header();
        let optional = self.file.nt_headers().optional_header();
        let characteristics = header.characteristics.get(LE).0;
        let stripped = characteristics & file_flags::RELOCS_STRIPPED != 0;
        Ok(ImageInfo {
            machine: MACHINE_AMD64,
            characteristics,
            timestamp: header.time_date_stamp.get(LE),
            subsystem: optional.subsystem().0,
            dll_characteristics: optional.dll_characteristics().0,
            image_base: optional.image_base(),
            size_of_image: optional.size_of_image(),
            entry_rva: optional.address_of_entry_point(),
            stack_reserve: optional.size_of_stack_reserve(),
            stack_commit: optional.size_of_stack_commit(),
            sections: self.sections(),
            imports: self.imports()?,
            delay_imports: self.delay_imports()?,
            exports: self.exports()?,
            tls: self.tls()?,
            has_relocations: !stripped && self.has_directory(dir::BASERELOC),
            has_exception_table: self.has_directory(dir::EXCEPTION),
            has_load_config: self.has_directory(dir::LOAD_CONFIG),
            codeview: self.codeview()?,
        })
    }

    fn sections(&self) -> Vec<SectionInfo> {
        let mut sections = Vec::new();
        for header in self.file.section_table().iter() {
            sections.push(SectionInfo {
                name: text(header.raw_name()),
                rva: header.virtual_address.get(LE),
                virtual_size: header.virtual_size.get(LE),
                file_offset: header.pointer_to_raw_data.get(LE),
                file_size: header.size_of_raw_data.get(LE),
                characteristics: header.characteristics.get(LE).0,
            });
        }
        sections
    }

    fn codeview(&self) -> Result<Option<CodeViewInfo>, PeError> {
        let record = self.file.pdb_info()?;
        Ok(record.map(|record| CodeViewInfo {
            pdb_path: text(record.path()),
            guid: record.guid(),
            age: record.age(),
        }))
    }

    fn has_directory(&self, index: usize) -> bool {
        match self.file.data_directory(index) {
            Some(record) => record.virtual_address.get(LE) != 0 && record.size.get(LE) != 0,
            None => false,
        }
    }

    fn image_base(&self) -> u64 {
        self.file.nt_headers().optional_header().image_base()
    }

    fn size_of_image(&self) -> u32 {
        self.file.nt_headers().optional_header().size_of_image()
    }

    /// The file's bytes from `rva` to the end of its section; `what` names them in the error.
    fn bytes_at(&self, image_offset: u32, contents: &str) -> Result<&'data [u8], PeError> {
        self.file
            .section_table()
            .pe_data_at(self.bytes, image_offset)
            .ok_or_else(|| PeError::Malformed(format!("{contents} outside of sections")))
    }
}

/// Names in an image are bytes with no stated encoding; anything but UTF-8 is replaced.
pub(crate) fn text(raw_bytes: &[u8]) -> String {
    String::from_utf8_lossy(raw_bytes).into_owned()
}

fn unsupported<T>(reason: String) -> Result<T, PeError> {
    Err(PeError::Unsupported(reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This test program is itself a PE32+ image with imports and unwind tables.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn reads_the_running_program() {
        let raw_bytes = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let picture = ImageInfo::parse(&raw_bytes).unwrap();
        assert_eq!(picture.machine, MACHINE_AMD64);
        assert!(!picture.is_dll());
        assert_eq!(picture.subsystem_name(), "windows-cui");
        assert!(picture.has_exception_table && picture.has_relocations);
        assert!(picture.rva_to_file_offset(picture.entry_rva).is_some());
        assert!(picture.import_count() > 0);
        for module in &picture.imports {
            let slots: Vec<u32> = module
                .entries
                .iter()
                .map(|record| record.iat_slot_rva)
                .collect();
            assert!(slots.windows(2).all(|pair| pair[1] == pair[0] + 8));
            assert!(slots.iter().all(|slot| slot + 8 <= picture.size_of_image));
        }
    }

    #[test]
    fn other_files_are_refused() {
        assert!(matches!(ImageInfo::parse(b""), Err(PeError::Malformed(_))));
        // A DOS header that points at the headers of a 32-bit image.
        let mut pe32 = [0u8; 0x200];
        pe32[..2].copy_from_slice(b"MZ");
        pe32[0x3c] = 0x40;
        pe32[0x40..0x44].copy_from_slice(b"PE\0\0");
        pe32[0x58..0x5a].copy_from_slice(&0x010b_u16.to_le_bytes());
        assert!(matches!(
            ImageInfo::parse(&pe32),
            Err(PeError::Unsupported(_))
        ));
    }
}
