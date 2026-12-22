//! The import table, and the delay-load table that has the same shape.

use object::LittleEndian as LE;
use object::pe::{ImageNtHeaders64, ImageThunkData64};
use object::read::pe::{Import, ImportThunkList};

use super::{Reader, text};
use crate::{ImportEntry, ImportModule, ImportSymbol, PeError};

/// Size of a slot of the import address table.
const SLOT: u32 = 8;

impl Reader<'_> {
    pub(super) fn imports(&self) -> Result<Vec<ImportModule>, PeError> {
        let mut modules = Vec::new();
        let Some(table) = self.file.import_table()? else {
            return Ok(modules);
        };
        let mut table_rows = table.descriptors()?;
        while let Some(table_row) = table_rows.next()? {
            let slots = table_row.first_thunk.get(LE);
            // Old linkers leave out the name table and put the names in the address table.
            let names = Some(table_row.original_first_thunk.get(LE))
                .filter(|&image_offset| image_offset != 0)
                .unwrap_or(slots);
            modules.push(ImportModule {
                dll: text(table.name(table_row.name.get(LE))?),
                entries: self.entries(table.thunks(names)?, slots, |thunk| {
                    table.import::<ImageNtHeaders64>(thunk)
                })?,
            });
        }
        Ok(modules)
    }

    pub(super) fn delay_imports(&self) -> Result<Vec<ImportModule>, PeError> {
        let mut modules = Vec::new();
        let Some(table) = self.file.delay_load_import_table()? else {
            return Ok(modules);
        };
        let mut table_rows = table.descriptors()?;
        while let Some(table_row) = table_rows.next()? {
            let slots = table_row.import_address_table_rva.get(LE);
            let names = table_row.import_name_table_rva.get(LE);
            modules.push(ImportModule {
                dll: text(table.name(table_row.dll_name_rva.get(LE))?),
                entries: self.entries(table.thunks(names)?, slots, |thunk| {
                    table.import::<ImageNtHeaders64>(thunk)
                })?,
            });
        }
        Ok(modules)
    }

    /// Gives each name its slot: the two tables run in parallel.
    fn entries<'data>(
        &self,
        mut names: ImportThunkList<'data>,
        slots: u32,
        decode: impl Fn(ImageThunkData64) -> object::read::Result<Import<'data>>,
    ) -> Result<Vec<ImportEntry>, PeError> {
        let mut entries = Vec::new();
        while let Some(thunk) = names.next::<ImageNtHeaders64>()? {
            let iat_slot_image_offset = slot_rva(slots, entries.len(), self.size_of_image())
                .ok_or_else(|| {
                    PeError::Malformed(format!("IAT at {slots:#x} runs outside the image"))
                })?;
            let symbol = match decode(thunk)? {
                Import::Name(hint, name) => ImportSymbol::Name {
                    hint,
                    name: text(name),
                },
                Import::Ordinal(number) => ImportSymbol::Ordinal(number),
            };
            entries.push(ImportEntry {
                symbol,
                iat_slot_rva: iat_slot_image_offset,
            });
        }
        Ok(entries)
    }
}

/// The RVA of slot `index`, if the whole slot is inside the image. `object` checks the name table
/// but not this one, and the loader writes through it.
fn slot_rva(table: u32, index: usize, size_of_image: u32) -> Option<u32> {
    let image_offset = u32::try_from(index)
        .ok()?
        .checked_mul(SLOT)?
        .checked_add(table)?;
    (image_offset.checked_add(SLOT)? <= size_of_image).then_some(image_offset)
}

#[cfg(test)]
mod tests {
    use super::slot_rva;

    #[test]
    fn slots_stay_inside_the_image() {
        assert_eq!(slot_rva(0x2000, 0, 0x3000), Some(0x2000));
        assert_eq!(slot_rva(0x2ff0, 1, 0x3000), Some(0x2ff8));
        assert_eq!(slot_rva(0x2ff0, 2, 0x3000), None);
        assert_eq!(slot_rva(0x2ff9, 0, 0x3000), None);
        assert_eq!(slot_rva(u32::MAX - 8, 1, u32::MAX), None);
        assert_eq!(slot_rva(0, usize::MAX, u32::MAX), None);
    }
}
