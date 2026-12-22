//! The thread-local storage directory and its callbacks.

use object::LittleEndian as LE;
use object::pe::IMAGE_DIRECTORY_ENTRY_TLS;

use super::Reader;
use crate::layout::{TLS64_ADDRESS_OF_CALLBACKS, read_u64};
use crate::{PeError, TlsInfo};

/// Where to give up on a callback array that has no terminator.
const CALLBACK_LIMIT: usize = 1024;

impl Reader<'_> {
    pub(super) fn tls(&self) -> Result<Option<TlsInfo>, PeError> {
        let directory_image_offset = self
            .file
            .data_directory(IMAGE_DIRECTORY_ENTRY_TLS)
            .map_or(0, |record| record.virtual_address.get(LE));
        if directory_image_offset == 0 {
            return Ok(None);
        }
        let directory = self.bytes_at(directory_image_offset, "TLS directory")?;
        let callbacks_va = read_u64(directory, TLS64_ADDRESS_OF_CALLBACKS)
            .ok_or_else(|| PeError::Malformed("truncated TLS directory".into()))?;
        let callback_rvas = match callbacks_va {
            0 => Vec::new(),
            va => {
                let array = self.bytes_at(self.rva_of(va)?, "TLS callback array")?;
                callbacks(array)
                    .map(|va| self.rva_of(va))
                    .collect::<Result<_, _>>()?
            }
        };
        Ok(Some(TlsInfo {
            directory_rva: directory_image_offset,
            callbacks_va,
            callback_rvas,
        }))
    }

    /// The directory holds addresses at the preferred base, not RVAs.
    fn rva_of(&self, va: u64) -> Result<u32, PeError> {
        match va.checked_sub(self.image_base()).map(u32::try_from) {
            Some(Ok(image_offset)) => Ok(image_offset),
            _ => Err(PeError::Malformed(format!(
                "VA 0x{va:x} is outside the image"
            ))),
        }
    }
}

/// The addresses in a callback array, up to its null terminator.
fn callbacks(array: &[u8]) -> impl Iterator<Item = u64> {
    let (slots, _) = array.as_chunks::<8>();
    slots
        .iter()
        .take(CALLBACK_LIMIT)
        .map(|slot| u64::from_le_bytes(*slot))
        .take_while(|&va| va != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callbacks_end_at_null_at_the_limit_or_with_the_data() {
        let raw_bytes = |values: &[u64]| -> Vec<u8> {
            values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect()
        };
        assert_eq!(
            callbacks(&raw_bytes(&[7, 9, 0, 11])).collect::<Vec<_>>(),
            [7, 9]
        );
        assert_eq!(
            callbacks(&raw_bytes(&[7, 9])[..15]).collect::<Vec<_>>(),
            [7]
        );
        assert_eq!(callbacks(&raw_bytes(&[1; 2000])).count(), CALLBACK_LIMIT);
    }
}
