//! Reads PE32+ (x86-64) images and COFF import libraries; never writes them.
//!
//! A Series X|S title is an ordinary PE32+ image, as are the console's system DLLs and the host's
//! own, so one parser covers all three.
//!
//! - [`ImageInfo`] and the types in it are the result: owned data, in `model`.
//! - `reader` fills them in from a file, one submodule per table.
//! - [`layout`] has the raw header offsets, for `velo-loader`, which does the patching.
//! - [`implib`] reads import libraries.

pub mod implib;
pub mod layout;
mod model;
mod reader;

pub use model::{
    CodeViewInfo, ExportInfo, ImageInfo, ImportEntry, ImportModule, ImportSymbol, SectionInfo,
    TlsInfo,
};

/// `IMAGE_FILE_MACHINE_AMD64`, the one machine type accepted here.
pub const MACHINE_AMD64: u16 = 0x8664;

/// Why a file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum PeError {
    /// Cut short, or at odds with itself.
    #[error("malformed image: {0}")]
    Malformed(String),
    /// A sound file of a kind that is not handled, such as a 32-bit or ARM64 image.
    #[error("unsupported image: {0}")]
    Unsupported(String),
}

impl From<object::read::Error> for PeError {
    fn from(error: object::read::Error) -> Self {
        Self::Malformed(error.to_string())
    }
}
