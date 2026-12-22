//! A buffer of the host that is in large pages if it can be.

use std::io;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::slice;
use std::sync::atomic::Ordering::Relaxed;

use super::{
    DEFAULT_LARGE_PAGE_BYTES, FELL_BACK, MEM_COMMIT_FLAG, MEM_RESERVE_FLAG, NORMAL_PAGE_BYTES,
    allocate_counted, can_use_large_pages_for_virtual_alloc, enable_lock_memory_privilege,
    is_active, sys,
};

/// Bytes in pages of their own, zero at first.
pub struct VirtualBuffer {
    memory: NonNull<u8>,
    len: usize,
    allocated: usize,
    large: bool,
}

// SAFETY: it owns its bytes, like a `Box<[u8]>`.
unsafe impl Send for VirtualBuffer {}
// SAFETY: a shared reference only reads.
unsafe impl Sync for VirtualBuffer {}

impl VirtualBuffer {
    /// Allocates `len` bytes, in large pages if they are active and `len` fills one.
    pub fn alloc(length: usize) -> io::Result<Self> {
        let large = length >= DEFAULT_LARGE_PAGE_BYTES && is_active();
        Self::alloc_with_options(length, large, MEM_RESERVE_FLAG | MEM_COMMIT_FLAG, false)
    }

    /// Allocates `len` bytes, in large pages if `try_large` is set, `alloc_type` and
    /// `partial_decommit` allow it, and there are any.
    pub fn alloc_with_options(
        length: usize,
        try_large: bool,
        allocation_type: u32,
        partial_decommit: bool,
    ) -> io::Result<Self> {
        // An empty buffer still has an address of its own.
        let needed = length.max(1);
        if try_large && can_use_large_pages_for_virtual_alloc(allocation_type, partial_decommit) {
            let probe = enable_lock_memory_privilege();
            if probe.privilege_granted
                && let Some((memory, allocated)) =
                    allocate_counted(needed, probe.large_page_min_bytes)
            {
                return Ok(Self {
                    memory,
                    len: length,
                    allocated,
                    large: true,
                });
            }
            FELL_BACK.fetch_add(1, Relaxed);
        }
        let allocated = needed
            .checked_next_multiple_of(NORMAL_PAGE_BYTES)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "VirtualBuffer size overflow")
            })?;
        let memory = sys::allocate(allocated, false).ok_or_else(|| {
            if cfg!(windows) {
                io::Error::last_os_error()
            } else {
                io::ErrorKind::OutOfMemory.into()
            }
        })?;
        Ok(Self {
            memory,
            len: length,
            allocated,
            large: false,
        })
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The size with the rest of the last page.
    #[inline]
    pub const fn allocated_len(&self) -> usize {
        self.allocated
    }

    #[inline]
    pub const fn is_large_page(&self) -> bool {
        self.large
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        self
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self
    }
}

impl Deref for VirtualBuffer {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `len` bytes from `memory` on are allocated, and set since they start as zero.
        unsafe { slice::from_raw_parts(self.memory.as_ptr(), self.len) }
    }
}

impl DerefMut for VirtualBuffer {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, and `self` is borrowed for as long.
        unsafe { slice::from_raw_parts_mut(self.memory.as_ptr(), self.len) }
    }
}

impl Drop for VirtualBuffer {
    fn drop(&mut self) {
        // SAFETY: allocated with this size, and gone after this.
        unsafe { sys::release(self.memory, self.allocated) }
    }
}

#[cfg(test)]
mod tests {
    use super::super::MEM_WRITE_WATCH_FLAG;
    use super::*;

    const WHOLE: u32 = MEM_RESERVE_FLAG | MEM_COMMIT_FLAG;
    const MIB: usize = 1 << 20;

    #[test]
    fn uses_large_pages_cannot_serve_get_small_ones() {
        for (allocation_type, partial_decommit) in
            [(WHOLE | MEM_WRITE_WATCH_FLAG, false), (WHOLE, true)]
        {
            let buffer =
                VirtualBuffer::alloc_with_options(4 * MIB, true, allocation_type, partial_decommit)
                    .unwrap();
            assert!(!buffer.is_large_page());
            assert_eq!(buffer.allocated_len(), 4 * MIB);
        }
    }

    #[test]
    fn a_buffer_is_zero_at_first_and_writable_to_its_end() {
        // In large pages only where this account may lock memory.
        let mut buffer = VirtualBuffer::alloc_with_options(3 * MIB, true, WHOLE, false).unwrap();
        let pages = if buffer.is_large_page() { 4 } else { 3 };
        assert_eq!(buffer.allocated_len(), pages * MIB);
        assert_eq!(buffer.len(), 3 * MIB);
        assert!(buffer.iter().all(|&byte| byte == 0));
        for (page, raw_bytes) in buffer
            .as_mut_slice()
            .chunks_mut(NORMAL_PAGE_BYTES)
            .enumerate()
        {
            raw_bytes[0] = page as u8;
            raw_bytes[NORMAL_PAGE_BYTES - 1] = !page as u8;
        }
        for (page, raw_bytes) in buffer.as_slice().chunks(NORMAL_PAGE_BYTES).enumerate() {
            assert_eq!(raw_bytes[0], page as u8);
            assert_eq!(raw_bytes[NORMAL_PAGE_BYTES - 1], !page as u8);
        }
    }

    #[test]
    fn an_empty_buffer_works() {
        let buffer = VirtualBuffer::alloc(0).unwrap();
        assert!(buffer.is_empty());
        assert_eq!(buffer.allocated_len(), NORMAL_PAGE_BYTES);
        assert_eq!(buffer.as_slice(), []);
    }
}
