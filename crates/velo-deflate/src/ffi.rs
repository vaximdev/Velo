//! The part of `libdeflate.h` in use.

use std::ffi::{c_int, c_void};

/// `struct libdeflate_decompressor`, known only by pointer.
#[repr(C)]
pub struct Decompressor {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    pub fn libdeflate_alloc_decompressor() -> *mut Decompressor;

    pub fn libdeflate_free_decompressor(decompressor: *mut Decompressor);

    pub fn libdeflate_zlib_decompress_ex(
        decompressor: *mut Decompressor,
        input: *const c_void,
        input_len: usize,
        output: *mut c_void,
        output_room: usize,
        input_consumed: *mut usize,
        output_written: *mut usize,
    ) -> c_int;
}
