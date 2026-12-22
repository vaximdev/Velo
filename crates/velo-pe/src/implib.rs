//! COFF import libraries (`.lib`).
//!
//! A console SDK's umbrella library names the DLL behind every API a title can link against. The
//! runtime uses that map to pick which of its own implementations answers an import.

use object::read::archive::ArchiveFile;
use object::read::coff::{ImportFile, ImportName, ImportType};

use crate::reader::text;
use crate::{ImportSymbol, PeError};

/// Everything an import library declares, sorted and without repeats.
#[derive(Debug, Default)]
pub struct ImportLibrary {
    pub imports: Vec<LibImport>,
    /// Members in any other format (ordinary objects, long-format descriptors), counted so that a
    /// caller can tell that something was passed over.
    pub other_members: usize,
}

/// A `dll!export` pair.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LibImport {
    pub dll: String,
    pub export: ImportSymbol,
    pub kind: LibImportKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LibImportKind {
    Code,
    Data,
    Const,
}

impl ImportLibrary {
    pub fn parse(raw_bytes: &[u8]) -> Result<Self, PeError> {
        let mut imports = Vec::new();
        let mut other_members = 0;
        for member in ArchiveFile::parse(raw_bytes)?.members() {
            if let Ok(short) = ImportFile::parse(member?.data(raw_bytes)?) {
                imports.push(LibImport::from(&short));
            } else {
                other_members += 1;
            }
        }
        imports.sort();
        imports.dedup();
        Ok(Self {
            imports,
            other_members,
        })
    }
}

impl From<&ImportFile<'_>> for LibImport {
    fn from(short: &ImportFile<'_>) -> Self {
        let export = match short.import() {
            ImportName::Ordinal(number) => ImportSymbol::Ordinal(number),
            // The short format has a hint too, but it means nothing without the DLL.
            ImportName::Name(name) => ImportSymbol::Name {
                hint: 0,
                name: text(name),
            },
        };
        let category = match short.import_type() {
            ImportType::Const => LibImportKind::Const,
            ImportType::Data => LibImportKind::Data,
            ImportType::Code => LibImportKind::Code,
        };
        Self {
            dll: text(short.dll()),
            export,
            kind: category,
        }
    }
}
