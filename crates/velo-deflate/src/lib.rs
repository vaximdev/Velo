//! Whole-buffer zlib decompression with libdeflate 1.27 (Eric Biggers, MIT), which `build.rs`
//! compiles from its sources.

mod ffi;

use std::mem::MaybeUninit;
use std::ptr;
use std::ptr::NonNull;

/// A nonzero `enum libdeflate_result`: 1 is bad data, 3 is not enough room. 2, output shorter than
/// expected, cannot occur because the written length is always asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub i32);

/// The tables a decompression works in, a few KB. Keep one per thread.
pub struct Decompressor {
    tables: NonNull<ffi::Decompressor>,
}

impl Decompressor {
    /// `None` when out of memory.
    pub fn new() -> Option<Self> {
        // SAFETY: takes nothing, and returns null on failure.
        let tables = NonNull::new(unsafe { ffi::libdeflate_alloc_decompressor() })?;
        Some(Self { tables })
    }

    /// Unpacks the zlib stream that `input` starts with, checks its Adler-32 and returns its
    /// length. `input` may go on after the stream, and `out` may be longer than needed.
    pub fn zlib(&mut self, input: &[u8], raw_bytes: &mut [u8]) -> Result<usize, Error> {
        let space_left = ptr::from_mut(raw_bytes) as *mut [MaybeUninit<u8>];
        // SAFETY: the same bytes under a type that asks less of them. libdeflate only ever writes
        // initialized bytes, so `out` stays valid.
        self.zlib_uninit(input, unsafe { &mut *space_left })
    }

    /// [`Self::zlib`] into storage that may be uninitialized. `Ok(n)` promises that the first `n`
    /// bytes are written; an error promises nothing.
    pub fn zlib_uninit(
        &mut self,
        input: &[u8],
        maybe_uninits: &mut [MaybeUninit<u8>],
    ) -> Result<usize, Error> {
        let mut consumed = 0;
        let mut stored = 0;
        // SAFETY: `tables` is live and borrowed mutably; both buffers go with their own lengths.
        let status = unsafe {
            ffi::libdeflate_zlib_decompress_ex(
                self.tables.as_ptr(),
                input.as_ptr().cast(),
                input.len(),
                maybe_uninits.as_mut_ptr().cast(),
                maybe_uninits.len(),
                &mut consumed,
                &mut stored,
            )
        };
        match status {
            0 => Ok(stored),
            code => Err(Error(code)),
        }
    }
}

impl Drop for Decompressor {
    fn drop(&mut self) {
        // SAFETY: allocated in `new`, and freed only here.
        unsafe { ffi::libdeflate_free_decompressor(self.tables.as_ptr()) };
    }
}

#[cfg(test)]
mod tests;
