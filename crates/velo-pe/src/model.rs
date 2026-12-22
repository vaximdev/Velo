//! What the readers hand back: plain owned data, with no borrow of the file it came from.

use std::fmt::{self, Write as _};

use crate::layout::{file_flags, subsystem};

/// A PE32+ image, summarized in one pass by [`ImageInfo::parse`].
#[derive(Debug, Clone)]
pub struct ImageInfo {
    /// `IMAGE_FILE_HEADER::Machine`; always AMD64 for a parsed image.
    pub machine: u16,
    /// `IMAGE_FILE_HEADER::Characteristics`, see [`file_flags`].
    pub characteristics: u16,
    pub timestamp: u32,
    /// `IMAGE_OPTIONAL_HEADER64::Subsystem`, see [`subsystem`].
    pub subsystem: u16,
    /// `IMAGE_OPTIONAL_HEADER64::DllCharacteristics`.
    pub dll_characteristics: u16,
    pub image_base: u64,
    pub size_of_image: u32,
    pub entry_rva: u32,
    pub stack_reserve: u64,
    pub stack_commit: u64,
    pub sections: Vec<SectionInfo>,
    pub imports: Vec<ImportModule>,
    pub delay_imports: Vec<ImportModule>,
    pub exports: Vec<ExportInfo>,
    pub tls: Option<TlsInfo>,
    pub has_relocations: bool,
    pub has_exception_table: bool,
    pub has_load_config: bool,
    pub codeview: Option<CodeViewInfo>,
}

impl ImageInfo {
    pub fn is_dll(&self) -> bool {
        self.characteristics & file_flags::DLL != 0
    }

    /// Functions imported at load time, over all modules (delay imports are not counted).
    pub fn import_count(&self) -> usize {
        self.imports
            .iter()
            .fold(0, |total, module| total + module.entries.len())
    }

    pub fn subsystem_name(&self) -> &'static str {
        const NAMES: [(u16, &str); 4] = [
            (subsystem::WINDOWS_GUI, "windows-gui"),
            (subsystem::WINDOWS_CUI, "windows-cui"),
            (subsystem::XBOX, "xbox"),
            (subsystem::XBOX_CODE_CATALOG, "xbox-code-catalog"),
        ];
        NAMES
            .iter()
            .find(|(identifier, _)| *identifier == self.subsystem)
            .map_or("other", |(_, name)| name)
    }

    /// Where the byte at `rva` sits in the file. `None` for memory the file does not back.
    pub fn rva_to_file_offset(&self, image_offset: u32) -> Option<u32> {
        self.sections
            .iter()
            .find_map(|section| section.file_offset_of(image_offset))
    }
}

#[derive(Debug, Clone)]
pub struct SectionInfo {
    pub name: String,
    pub rva: u32,
    pub virtual_size: u32,
    pub file_offset: u32,
    pub file_size: u32,
    pub characteristics: u32,
}

impl SectionInfo {
    /// Bytes of the section that come from the file. Raw data is padded to the file alignment, and
    /// what lies past the virtual size never reaches memory. A virtual size of 0 means "the raw size".
    fn backed_len(&self) -> u32 {
        if self.virtual_size == 0 {
            self.file_size
        } else {
            self.file_size.min(self.virtual_size)
        }
    }

    fn file_offset_of(&self, image_offset: u32) -> Option<u32> {
        let within = image_offset
            .checked_sub(self.rva)
            .filter(|&delta| delta < self.backed_len())?;
        // The header is untrusted, so the sum may pass 4 GiB.
        self.file_offset.checked_add(within)
    }
}

/// A DLL and what the image takes from it.
#[derive(Debug, Clone)]
pub struct ImportModule {
    /// The DLL's name in the case the image spells it.
    pub dll: String,
    pub entries: Vec<ImportEntry>,
}

#[derive(Debug, Clone)]
pub struct ImportEntry {
    pub symbol: ImportSymbol,
    /// The 8-byte slot of the import address table that receives the resolved address.
    pub iat_slot_rva: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ImportSymbol {
    Name { hint: u16, name: String },
    Ordinal(u16),
}

impl fmt::Display for ImportSymbol {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ordinal(number) => write!(formatter, "#{number}"),
            Self::Name { name, .. } => formatter.write_str(name),
        }
    }
}

/// An export: either code or data in this image (`rva`), or a `forward` to another DLL.
#[derive(Debug, Clone)]
pub struct ExportInfo {
    pub name: Option<String>,
    pub ordinal: u16,
    pub rva: Option<u32>,
    /// `"dll.name"` or `"dll.#ordinal"`.
    pub forward: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TlsInfo {
    /// Where `IMAGE_TLS_DIRECTORY64` lies.
    pub directory_rva: u32,
    /// The callback array's address at the preferred base; 0 when the image has none.
    pub callbacks_va: u64,
    /// The callbacks, in the order they are called.
    pub callback_rvas: Vec<u32>,
}

/// The RSDS debug record, which names the one build an image came from.
#[derive(Debug, Clone)]
pub struct CodeViewInfo {
    pub pdb_path: String,
    pub guid: [u8; 16],
    pub age: u32,
}

impl CodeViewInfo {
    /// The directory name a symbol server files this build under: the GUID, whose first three
    /// fields are stored little-endian, then the age.
    pub fn symbol_key(&self) -> String {
        const PRINTED_ORDER: [usize; 16] = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
        let mut lookup_key = String::with_capacity(40);
        for index in PRINTED_ORDER {
            let _ = write!(lookup_key, "{:02X}", self.guid[index]);
        }
        let _ = write!(lookup_key, "{:X}", self.age);
        lookup_key
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(
        image_offset: u32,
        virtual_size: u32,
        file_offset: u32,
        file_size: u32,
    ) -> SectionInfo {
        SectionInfo {
            name: ".text".into(),
            rva: image_offset,
            virtual_size,
            file_offset,
            file_size,
            characteristics: 0,
        }
    }

    #[test]
    fn only_bytes_the_file_backs_have_an_offset() {
        let padded = section(0x1000, 0x10, 0x400, 0x200);
        assert_eq!(padded.file_offset_of(0x0fff), None);
        assert_eq!(padded.file_offset_of(0x1000), Some(0x400));
        assert_eq!(padded.file_offset_of(0x100f), Some(0x40f));
        assert_eq!(padded.file_offset_of(0x1010), None);
        let zero_filled_tail = section(0x1000, 0x800, 0x400, 0x200);
        assert_eq!(zero_filled_tail.file_offset_of(0x1200), None);
        let no_virtual_size = section(0x1000, 0, 0x400, 0x200);
        assert_eq!(no_virtual_size.file_offset_of(0x11ff), Some(0x5ff));
        let overflowing = section(0, 0x100, u32::MAX, 0x100);
        assert_eq!(overflowing.file_offset_of(0), Some(u32::MAX));
        assert_eq!(overflowing.file_offset_of(1), None);
    }

    #[test]
    fn symbol_key_prints_the_guid_in_windows_order() {
        let record = CodeViewInfo {
            pdb_path: String::new(),
            guid: std::array::from_fn(|i| i as u8),
            age: 0x1a,
        };
        assert_eq!(record.symbol_key(), "030201000504070608090A0B0C0D0E0F1A");
    }
}
