//! The export table.

use object::read::pe::ExportTarget;

use super::{Reader, text};
use crate::{ExportInfo, PeError};

impl Reader<'_> {
    pub(super) fn exports(&self) -> Result<Vec<ExportInfo>, PeError> {
        let mut exports = Vec::new();
        let Some(table) = self.file.export_table()? else {
            return Ok(exports);
        };
        for export in table.exports()? {
            let mut export_details = ExportInfo {
                name: export.name.map(text),
                ordinal: export.ordinal.0,
                rva: None,
                forward: None,
            };
            match export.target {
                // A gap in the ordinals: the address table has a slot for it, with nothing in it.
                ExportTarget::Address(0) => continue,
                ExportTarget::Address(image_offset) => export_details.rva = Some(image_offset),
                ExportTarget::ForwardByName(library, name) => {
                    export_details.forward = Some(text(library) + "." + &text(name));
                }
                ExportTarget::ForwardByOrdinal(library, ordinal) => {
                    export_details.forward = Some(format!("{}.#{}", text(library), ordinal.0));
                }
            }
            exports.push(export_details);
        }
        Ok(exports)
    }
}
