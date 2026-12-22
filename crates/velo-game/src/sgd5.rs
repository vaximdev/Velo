//! `SGD5`: the engine's shader file. Each record holds one shader container,
//! deflate-packed. The header tables are not decoded yet, so records are
//! found by their marker and cross-checked by their sizes:
//!
//! ```text
//! u8 name length (with NUL), name, NUL, u8 kind,
//! u32 n, u32 0x000DDCE7, u32 n, u32 unpacked size, raw deflate (n - 12 bytes)
//! ```

pub const MAGIC: &[u8; 4] = b"SGD5";
const MARKER: [u8; 4] = 0x000D_DCE7_u32.to_le_bytes();
/// Containers are at most a few MiB; refuse to allocate for absurd sizes.
const MAX_UNPACKED: usize = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record<'a> {
    /// Offset of the marker in the file.
    pub offset: usize,
    /// Like `PS_<name>_<hash>_Wrapped`; `None` if the bytes before the
    /// record do not read as one.
    pub name: Option<&'a str>,
    /// Record type, meaning unknown (0x32 most shaders, 0x41 mesh shaders
    /// and some material families, 0x3c compute, 0x40, 0x42).
    pub kind: u8,
    packed: &'a [u8],
    unpacked_size: usize,
}

impl Record<'_> {
    /// The container, or `None` if the stream is corrupt.
    pub fn unpack(&self) -> Option<Vec<u8>> {
        let mut current_state = zlib_rs::Inflate::new(false, 15);
        let mut output = Vec::new();
        let (mut in_position, mut out_position) = (0usize, 0usize);
        loop {
            if out_position == self.unpacked_size {
                let mut extra = [0u8; 1];
                let status = current_state
                    .decompress(
                        &self.packed[in_position..],
                        &mut extra,
                        zlib_rs::InflateFlush::NoFlush,
                    )
                    .ok()?;
                return (status == zlib_rs::Status::StreamEnd
                    && current_state.total_out() as usize == self.unpacked_size)
                    .then_some(output);
            }
            if out_position == output.len() {
                let next_length = if output.is_empty() {
                    self.unpacked_size
                        .min(self.packed.len().saturating_mul(4).max(4096))
                } else {
                    output.len().saturating_mul(2).min(self.unpacked_size)
                };
                output.resize(next_length, 0);
            }
            let status = current_state
                .decompress(
                    &self.packed[in_position..],
                    &mut output[out_position..],
                    zlib_rs::InflateFlush::NoFlush,
                )
                .ok()?;
            let next_in = current_state.total_in() as usize;
            let next_out = current_state.total_out() as usize;
            match status {
                zlib_rs::Status::StreamEnd => {
                    output.truncate(next_out);
                    return (next_out == self.unpacked_size).then_some(output);
                }
                zlib_rs::Status::Ok if next_in != in_position || next_out != out_position => {
                    in_position = next_in;
                    out_position = next_out;
                }
                zlib_rs::Status::Ok | zlib_rs::Status::BufError => return None,
            }
        }
    }
}

/// An SGD5 file, or a file holding one (an archive: records are found by
/// their marker, so no index is needed).
pub fn is_sgd5(file: &[u8]) -> bool {
    memchr::memmem::find(file, MAGIC).is_some()
}

/// Every record in an SGD5 file, in file order.
pub fn records(file: &[u8]) -> impl Iterator<Item = Record<'_>> {
    memchr::memmem::find_iter(file, &MARKER).filter_map(|item| record(file, item))
}

fn record(file: &[u8], location: usize) -> Option<Record<'_>> {
    let u32_at = |number: usize| {
        file.get(number..number + 4)
            .map(|item| u32::from_le_bytes(item.try_into().expect("4 bytes")) as usize)
    };
    let u32_at_result = u32_at(location.checked_sub(4)?)?;
    let unpacked_size = u32_at(location + 8)?;
    if u32_at(location + 4)? != u32_at_result || u32_at_result < 12 || unpacked_size > MAX_UNPACKED
    {
        return None;
    }
    let nul = location.checked_sub(6)?;
    Some(Record {
        offset: location,
        name: (file[nul] == 0).then(|| name_before(file, nul)).flatten(),
        kind: file[location - 5],
        packed: file.get(location + 12..location + u32_at_result)?,
        unpacked_size,
    })
}

/// The printable name that ends at `nul` and follows its length byte.
fn name_before(file: &[u8], nul: usize) -> Option<&str> {
    let run = file[..nul]
        .iter()
        .rposition(|item| !item.is_ascii_graphic())
        .map_or(0, |value| value + 1);
    // From 32 characters on, the length byte is printable too.
    (run.saturating_sub(1)..nul)
        .find(|&index| usize::from(file[index]) == nul - index)
        .and_then(|value| std::str::from_utf8(&file[value + 1..nul]).ok())
}
