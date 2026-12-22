//! The title's functions that give a buffer object its GPU address or read
//! one, replaced whole at their boundary, the title's lines in the title's
//! order, with a piece of the layer's buffers where the title had the
//! buffer's memory (`velo_gpu::pieces`, whose comment says what a piece
//! is, when it is made, filled and released).
//!
//! On the console a buffer's memory is the GPU's too, and the title gives
//! the GPU a buffer's memory address moved from its CPU window to its GPU
//! window. Here a buffer whose memory lies in the streaming arena is read
//! by the card in a piece, at the piece's address:
//! - `gbuf_create_resource` (the one writer of +0x18 and +0x38 for created
//!   and placed buffers): +0x38 is the piece's address for memory in the
//!   arena, the memory's own otherwise; given a piece's address as the
//!   memory (the compute graph's constants, below), +0x18 is the piece's
//!   system copy. The resource object, a constant-view record (bind & 4)
//!   and every view the title's callers make are made from +0x38. The
//!   write-combined heap's events of a creation (`velo_gpu::wcheap`)
//!   are told inside, as its detour told them.
//! - `gctx_set_root_srv`, `cctx_set_root_srv`: the address stored as given
//!   (no window move), and passed on with its size
//!   (`velo_gpu::rootsize`).
//! - The thirteen loads of +0x18 that feed the two setters read +0x38
//!   (`velo_game::hooks::Load`): each is followed by a compare with the
//!   context's stored address through the same register, and the size the
//!   site passes is the buffer's count x stride.
//! - `xmem_bvh_title_geometry_from_drawable_q`: the vertex buffer, index
//!   buffer and packed index object are taken from +0x38.
//! - `gbuf_uav_alias_slot_create_q`: the new buffer's memory is the source
//!   object's piece (found by object), in place of its +0x18.
//! - `tex_lock`: a buffer with no resource object is pointed at +0x18 (with
//!   the offset the title adds), not at +0x38 moved back. Its texture and
//!   format-44 paths keep the title's window tests; the write-combined
//!   heap's event of a lock that succeeded is told inside.
//!
//! The table's entries are compared first, and any that differs stops the
//! run before anything is written: half of these would bind a piece's
//! address where the title reads memory, or memory where a piece is.

use crate::hooks;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, Ordering};
use velo_hle::pieces;
use velo_hle::rootsize;
use velo_hle::wcheap;

use velo_game::hooks::{Function, Pieces};

/// The table of the build and where the image is.
struct At {
    p: Pieces,
    base: usize,
}

static AT: OnceLock<At> = OnceLock::new();

fn at() -> &'static At {
    AT.get().expect("set before the replacements are placed")
}

/// Whether the write-combined heap's events of a lock and of a creation
/// are told (`crate::hooks::wcheap_final` placed the detours they go with).
static WCHEAP_LOCKS: AtomicBool = AtomicBool::new(false);
static WCHEAP_CREATES: AtomicBool = AtomicBool::new(false);

/// The write-combined heap's release and unlock are hooked: the lock's
/// event is told; with the ring fill hooked too, the creation's.
pub fn wcheap_hooked(creates: bool) {
    WCHEAP_LOCKS.store(true, Ordering::Relaxed);
    WCHEAP_CREATES.store(creates, Ordering::Relaxed);
}

/// A value of `T` at `at` (title memory, any alignment).
///
/// # Safety
/// `at` is readable for `T`.
unsafe fn get<T: Copy>(location: usize) -> T {
    unsafe { (location as *const T).read_unaligned() }
}

/// # Safety
/// `at` is writable for `T`.
unsafe fn put<T>(location: usize, value: T) {
    unsafe { (location as *mut T).write_unaligned(value) }
}

impl At {
    fn f(&self, image_offset: usize) -> usize {
        self.base + image_offset
    }
    /// A title global's value.
    fn global(&self, image_offset: usize) -> u64 {
        // SAFETY: a global of the title's image, eight bytes.
        unsafe { get::<u64>(self.base + image_offset) }
    }
    /// The pager's windows: A's base, their size, B's base.
    fn windows(&self) -> (u64, u64, u64) {
        let this_globals = &self.p.globals;
        (
            self.global(this_globals.window_a),
            self.global(this_globals.window_size),
            self.global(this_globals.window_b),
        )
    }
    /// `x` moved from window B to window A where it lies in B, as the title's
    /// texture paths of `tex_lock` move it.
    fn b_to_a(&self, x: u64) -> u64 {
        let (left, size, right) = self.windows();
        if x >= right && x < right.wrapping_add(size) {
            x - right + left
        } else {
            x
        }
    }
    /// `rdev_check_hresult_fatal_q(hr)`.
    fn check(&self, status_code: i32) {
        // SAFETY: the title's function of one argument.
        let transmute_result: extern "system" fn(u64) -> u64 =
            unsafe { mem::transmute(self.f(self.p.calls.check_hresult)) };
        transmute_result(status_code as u32 as u64);
    }
}

/// In place of `gbuf_create_resource(buf, init) -> byte`.
///
/// The buffer (`title_gpu_buffer`): +8 the count (dword), +0xC the stride
/// (low 12 bits), +0xE the bind, +0x10 mem_flags (cpu_kind bits 0-1, owned
/// bit 2, gpu_kind bits 3-4), +0x18 the memory, +0x20 the resource object,
/// +0x38 the GPU address or record. `init` (`title_buffer_init_data`): +0 a
/// source, +8 its bytes, +0x10 memory to make the buffer at.
extern "system" fn create(buffer: usize, initial: usize) -> u64 {
    let wcheap = WCHEAP_CREATES.load(Ordering::Relaxed);
    // SAFETY: the buffer the title passed, alive for this call, and its
    // initial data if not null.
    let (allocates, payload) = if initial == 0 {
        (true, false)
    } else {
        unsafe { (get::<u64>(initial + 0x10) == 0, get::<u64>(initial) != 0) }
    };
    if wcheap {
        // SAFETY: as above; its bind and mem_flags are set before the call.
        let earlier = unsafe { hooks::resource_at(buffer as *const u8) };
        wcheap::creating(earlier.bind, earlier.mem_flags, allocates, payload);
    }
    // SAFETY: as above.
    let succeeded = unsafe { create_buffer(buffer, initial) };
    if wcheap {
        if succeeded {
            // SAFETY: as above.
            let resource = unsafe { hooks::resource_at(buffer as *const u8) };
            if allocates {
                wcheap::created(resource, payload);
            } else {
                wcheap::created_borrowed(resource);
            }
        }
        wcheap::create_ended(succeeded);
    }
    u64::from(succeeded)
}

/// The title's `gbuf_create_resource`, with the GPU address taken from
/// where it is (a piece's for memory in the arena).
///
/// # Safety
/// `buf` is a live buffer object; `init` null or its initial data.
unsafe fn create_buffer(buffer: usize, initial: usize) -> bool {
    let at_result = at();
    let this_calls = &at_result.p.calls;
    // SAFETY: by the contract, throughout.
    unsafe {
        let bind = get::<u16>(buffer + 0xE);
        let size = get::<u32>(buffer + 8).wrapping_mul(u32::from(get::<u16>(buffer + 0xC) & 0xFFF));
        let rounded = if bind & 4 != 0 || bind & 3 != 0 {
            size.wrapping_add(15) & !15
        } else {
            size
        };
        // The description (64 bytes, as the title lays it out): a buffer of
        // `rounded` bytes, one high, deep and mip; the format, samples and
        // layout from the title's qword (twice); its flags from the bind
        // (0x80 unordered access, 0x10 the console's 0x20000).
        let mut descriptor = [0u8; 64];
        descriptor[0..4].copy_from_slice(&1u32.to_le_bytes());
        descriptor[16..24].copy_from_slice(&u64::from(rounded).to_le_bytes());
        descriptor[24..32].copy_from_slice(&0x1_0001_0000_0001u64.to_le_bytes());
        let shape = at_result.global(at_result.p.globals.buffer_desc);
        descriptor[32..40].copy_from_slice(&shape.to_le_bytes());
        descriptor[40..48].copy_from_slice(&shape.to_le_bytes());
        let flag_bits = ((u32::from(bind) >> 5) | (u32::from(bind) << 13)) & 0x20004;
        descriptor[48..52].copy_from_slice(&flag_bits.to_le_bytes());
        let memory = if initial == 0 || get::<u64>(initial + 0x10) == 0 {
            let memory_flags = get::<u8>(buffer + 0x10);
            // SAFETY: the title's allocator, four integer arguments.
            let allocation: extern "system" fn(u64, u64, u64, u64) -> u64 =
                mem::transmute(at_result.f(this_calls.alloc_gpu_memory));
            let memory = allocation(
                u64::from(memory_flags >> 3 & 3),
                u64::from(memory_flags & 3),
                u64::from(size),
                16,
            );
            if memory == 0 {
                return false;
            }
            put::<u8>(buffer + 0x10, get::<u8>(buffer + 0x10) | 4);
            if initial != 0 && get::<u64>(initial) != 0 {
                ptr::copy_nonoverlapping(
                    get::<u64>(initial) as *const u8,
                    memory as *mut u8,
                    get::<u64>(initial + 8) as usize,
                );
            }
            memory
        } else {
            get::<u64>(initial + 0x10)
        };
        // Where the GPU reads the bytes, and where the CPU has them.
        let mut piece = None;
        let (gpu, system) = if pieces::holds(memory, 1) {
            (memory, pieces::system(memory).unwrap_or(memory))
        } else {
            piece = pieces::make(
                buffer,
                get::<usize>(buffer),
                memory as usize,
                size as usize,
                bind,
            );
            (piece.unwrap_or(memory), memory)
        };
        // SAFETY: the title's test, one argument.
        let wants: extern "system" fn(usize) -> u64 =
            mem::transmute(at_result.f(this_calls.wants_d3d_resource));
        if wants(buffer) & 0xff != 0 {
            let device = at_result.global(at_result.p.globals.device) as usize;
            // SAFETY: the title's device object; its method +0x428 makes a
            // resource at an address (device, address, description,
            // layout, clear value, interface, out).
            let make: extern "system" fn(usize, u64, *const u8, u32, usize, usize, usize) -> i32 =
                mem::transmute(get::<usize>(get::<usize>(device) + 0x428));
            let status_code = make(
                device,
                gpu,
                descriptor.as_ptr(),
                u32::MAX,
                0,
                at_result.f(at_result.p.globals.resource_iid),
                buffer + 0x20,
            );
            at_result.check(status_code);
            if status_code < 0 {
                let memory_flags = get::<u16>(buffer + 0x10);
                if memory_flags & 4 != 0 {
                    // SAFETY: the title's free, two arguments.
                    let free: extern "system" fn(u64, u64) -> u64 =
                        mem::transmute(at_result.f(this_calls.free_gpu_memory));
                    free(u64::from(memory_flags & 3), memory);
                }
                if let Some(piece) = piece {
                    pieces::unmade(piece);
                }
                return false;
            }
        } else {
            put::<u64>(buffer + 0x20, 0);
        }
        put::<u64>(buffer + 0x18, system);
        put::<u64>(buffer + 0x38, gpu);
        if bind & 4 != 0 {
            let mut slot = [0u64; 7];
            // SAFETY: the title's pool, one argument (room for its result).
            let allocation: extern "system" fn(*mut u64) -> u64 =
                mem::transmute(at_result.f(this_calls.view_pool_alloc));
            allocation(slot.as_mut_ptr());
            let record = slot[0];
            put::<u64>(buffer + 0x38, record);
            let main = at_result.global(at_result.p.globals.device_main) as usize;
            if get::<u8>(main + 0x18) != 0 {
                let resource_view: [u64; 2] = [gpu, u64::from(rounded)];
                // SAFETY: the title's main device; its method +0x88 writes a
                // constant view of {address, size} into the record.
                let write: extern "system" fn(usize, *const u64, u64) -> u64 =
                    mem::transmute(get::<usize>(get::<usize>(main) + 0x88));
                write(main, resource_view.as_ptr(), record);
            } else {
                put::<u64>(record as usize, gpu.wrapping_add(1 << 52));
                put::<u64>(
                    record as usize + 8,
                    ((u64::from(rounded) + 15) >> 4) | 0x2_403C_0000_0000,
                );
            }
        }
        true
    }
}

/// In place of `gctx_set_root_srv(context, address, size) -> size`: the
/// context's transient page reference let go, then the address stored as
/// given and its size (a dword), the view marked dirty.
extern "system" fn graphics_root_view(context: usize, address: u64, size: u64) -> u64 {
    let at_result = at();
    let p = &at_result.p;
    // SAFETY: the title's recording context, alive for this call.
    unsafe {
        let page = get::<u64>(context + p.graphics_page_at);
        put::<u64>(context + p.graphics_page_at, 0);
        if page != 0 {
            // SAFETY: the title's function, two arguments.
            let release: extern "system" fn(usize, u64) -> u64 =
                mem::transmute(at_result.f(p.calls.transient_page_release));
            release(context, page);
        }
        let size = u64::from(size as u32);
        put::<u64>(context + p.graphics_address_at, address);
        put::<u64>(context + p.graphics_size_at, size);
        put::<u8>(
            context + p.graphics_dirty_at,
            get::<u8>(context + p.graphics_dirty_at) | 0x10,
        );
        rootsize::learned(false, address, size);
        size
    }
}

/// In place of `cctx_set_root_srv(context, address, size) -> size`.
extern "system" fn compute_root_view(context: usize, address: u64, size: u64) -> u64 {
    let p = &at().p;
    // SAFETY: the title's recording context, alive for this call.
    unsafe {
        let size = u64::from(size as u32);
        put::<u64>(context + p.compute_address_at, address);
        put::<u64>(context + p.compute_size_at, size);
        put::<u8>(
            context + p.compute_dirty_at,
            get::<u8>(context + p.compute_dirty_at) | 0x10,
        );
        rootsize::learned(true, address, size);
        size
    }
}

fn bvh_index_count(packed: usize, ib: usize, read_count: impl FnOnce(usize) -> u32) -> u32 {
    if packed != 0 {
        (read_count(packed + 0xA) & 0x7F_FFFF) * 3
    } else if ib != 0 {
        read_count(ib + 8)
    } else {
        0
    }
}

#[cfg(test)]
#[test]
fn bvh_indices_follow_the_available_source() {
    assert_eq!(bvh_index_count(0, 0, |_| panic!("no source to read")), 0);
    let packed = |location| {
        assert_eq!(location, 0x100A);
        0xFF80_0007
    };
    assert_eq!(bvh_index_count(0x1000, 0, packed), 21);
    assert_eq!(bvh_index_count(0x1000, 0x2000, packed), 21);
    assert_eq!(
        bvh_index_count(0, 0x2000, |location| {
            assert_eq!(location, 0x2008);
            17
        }),
        17
    );
}

/// In place of `xmem_bvh_title_geometry_from_drawable_q(out, geometry,
/// opaque, own_format)`: the 48-byte geometry `out` from the drawable's
/// `geometry` (+8 the vertex buffer, whose +0x40 is its format; +0x10 the
/// index buffer; +0x40 the packed index object, if any, whose +0 is a
/// buffer and +0xA its dword index count in the low 23 bits, in
/// triangles).
extern "system" fn bvh_geometry(
    output: usize,
    geometry: usize,
    opaque: u64,
    own_format: u64,
) -> u64 {
    // SAFETY: the title's objects, alive for this call.
    unsafe {
        let packed = get::<usize>(geometry + 0x40);
        let vb = get::<usize>(geometry + 8);
        let ib = get::<usize>(geometry + 0x10);
        let indices = bvh_index_count(packed, ib, |location| get::<u32>(location));
        let format = get::<usize>(vb + 0x40);
        let flag_bits = ((opaque as u8).wrapping_add(opaque as u8) | (get::<u8>(output) & 0xF8))
            .wrapping_add(1);
        put::<u8>(output, flag_bits);
        put::<u64>(output + 8, get::<u64>(vb + 0x38));
        put::<u8>(output + 0x18, 6);
        put::<u16>(output + 0x1A, 12);
        put::<u32>(output + 0x24, get::<u32>(format));
        put::<u32>(output + 0x1C, get::<u32>(format + 0x138) >> 10);
        put::<u32>(output + 0x20, indices);
        if packed != 0 || ib == 0 {
            put::<u64>(output + 0x10, 0);
            put::<u8>(output + 0x19, 0x39);
        } else {
            put::<u64>(output + 0x10, get::<u64>(ib + 0x38));
            put::<u8>(
                output + 0x19,
                if get::<u16>(ib + 0xC) & 0xFFF == 2 {
                    0x39
                } else {
                    0x2A
                },
            );
        }
        put::<u64>(output + 0x28, 0);
        if own_format as u8 != 0 {
            put::<u8>(output + 0x18, get::<u8>(format + 0x104));
            put::<u16>(output + 0x1A, u16::from(get::<u8>(format + 0xD0)));
        }
        if packed != 0 {
            put::<u64>(output + 0x10, get::<u64>(get::<usize>(packed) + 0x38));
            put::<u8>(output + 0x19, 0x35);
        }
        put::<u64>(output + 0x28, 0);
    }
    0
}

/// In place of `gbuf_uav_alias_slot_create_q(slot, key, source) -> byte`:
/// an unordered-access buffer of `source+0x28` bytes (format 57, two bytes
/// an element, bind 0x88) over the source's buffer (`source+0x10`), at its
/// piece's address, or over a copy of `source+0x18`; its two views in the
/// slot (+0x18, +0x20), the slot keyed (+0) and counted (+8) on success.
extern "system" fn uav_alias(slot: usize, lookup_key: u64, source: usize) -> u64 {
    let at_result = at();
    let this_calls = &at_result.p.calls;
    // SAFETY: the title's slot and source, alive for this call; the
    // functions are the title's, with their arguments.
    unsafe {
        let size = get::<u32>(source + 0x28);
        let buffer = get::<usize>(source + 0x10);
        let mut initial = [0u8; 0x28];
        if buffer != 0 {
            let memory =
                pieces::alias_source(buffer, u64::from(size)).unwrap_or(get::<u64>(buffer + 0x18));
            initial[0x10..0x18].copy_from_slice(&memory.to_le_bytes());
            initial[0x18..0x20].copy_from_slice(&u64::from(size).to_le_bytes());
        } else {
            let origin = get::<u64>(source + 0x18);
            if origin == 0 {
                return 0;
            }
            initial[0..8].copy_from_slice(&origin.to_le_bytes());
            initial[8..0x10].copy_from_slice(&u64::from(size).to_le_bytes());
        }
        let bit_pattern: extern "system" fn(u64) -> u64 =
            mem::transmute(at_result.f(this_calls.bits_per_element));
        let stride = (bit_pattern(0x39) as u32) >> 3;
        let new_rw: extern "system" fn(u64, u64, u64, *const u8, u64, u64, u64, u64, u64) -> usize =
            mem::transmute(at_result.f(this_calls.new_rw));
        let created = new_rw(
            u64::from(size >> 1),
            u64::from(stride),
            0,
            initial.as_ptr(),
            0x88,
            0,
            0xFF,
            0x39,
            0,
        );
        put::<usize>(slot + 0x10, created);
        let views_release: extern "system" fn(usize) -> u64 =
            mem::transmute(at_result.f(this_calls.alias_views_release));
        let counted = &*((slot + 8) as *const AtomicU32);
        if created == 0 {
            put::<u64>(slot, 0);
            counted.swap(0, Ordering::SeqCst);
            views_release(slot + 0x18);
            put::<usize>(slot + 0x10, 0);
            return 0;
        }
        let make_views: extern "system" fn(usize, usize) -> u64 =
            mem::transmute(at_result.f(this_calls.alias_make_views));
        make_views(slot + 0x18, created);
        if get::<u64>(slot + 0x18) == 0 || get::<u64>(slot + 0x20) == 0 {
            views_release(slot + 0x18);
            let release: extern "system" fn(usize) -> u64 =
                mem::transmute(at_result.f(this_calls.buffer_release));
            release(get::<usize>(slot + 0x10));
            put::<u64>(slot, 0);
            counted.swap(0, Ordering::SeqCst);
            put::<usize>(slot + 0x10, 0);
            return 0;
        }
        put::<u64>(slot, lookup_key);
        counted.swap(1, Ordering::SeqCst);
        1
    }
}

/// In place of `tex_lock(lock) -> byte`: the title's four paths (a texture,
/// a format-44 buffer with memory, a buffer with no resource object, a
/// buffer with one), the third pointed at +0x18; a lock that succeeded is
/// told to the write-combined heap.
extern "system" fn lock(lock: usize) -> u64 {
    // SAFETY: the lock the title passed and its resource, alive for this
    // call.
    let succeeded = unsafe { lock_resource(lock) };
    if succeeded && WCHEAP_LOCKS.load(Ordering::Relaxed) {
        // SAFETY: as above.
        wcheap::locked(unsafe { hooks::lock_at(lock as *const u8) });
    }
    u64::from(succeeded)
}

/// The title's `tex_lock`.
///
/// # Safety
/// `lock` is a live lock whose resource (+0x30) is live.
unsafe fn lock_resource(lock: usize) -> bool {
    let at_result = at();
    // SAFETY: by the contract, throughout; the functions are the title's.
    unsafe {
        let get_result = get::<usize>(lock + 0x30);
        let memory_flags = get::<u16>(get_result + 0x10);
        let category = memory_flags & 0x1F80;
        let raw_bytes = get::<u32>(get_result + 8)
            .wrapping_mul(u32::from(get::<u16>(get_result + 0xC) & 0xFFF));
        let added = if memory_flags & 0x2040 != 0 {
            u64::from(get::<u32>(get_result + 0x14))
        } else {
            0
        };
        // A texture: the subresource's range of its plane's layout, mapped.
        if category == 0x980 {
            let sub = get::<u32>(lock + 0x38);
            let mips = u32::from(get::<u8>(get_result + 0x42));
            let resource = get::<usize>(get_result + 0x20);
            let mip_level = sub % mips;
            let format = get::<u8>(get_result + 0x3F);
            let planes = if format == 0x14 || format == 0x76 {
                2
            } else {
                1
            };
            let slice = sub / mips / planes;
            let arrays = if get::<u8>(get_result + 0x3E) != 3 {
                u32::from(get::<u16>(get_result + 0x3C))
            } else {
                1
            };
            let plane = sub / arrays.wrapping_mul(mips);
            let swizzle = (memory_flags & 0xFF00) | ((memory_flags & 0xFF) >> 3 & 3);
            let mut layout = [0u64; 0x6D0 / 8];
            let plane_layout: extern "system" fn(*mut u64, usize, u64, u64, u64) -> u64 =
                mem::transmute(at_result.f(at_result.p.calls.plane_layout));
            plane_layout(
                layout.as_mut_ptr(),
                get_result + 0x38,
                u64::from(get::<u16>(get_result + 0xE)),
                u64::from(swizzle),
                u64::from(plane),
            );
            let bytes_of = |location: usize| get::<u64>(layout.as_ptr() as usize + location);
            let level = 0x38 + 0x70 * mip_level as usize;
            let displacement = u64::from(slice)
                .wrapping_mul(bytes_of(0x10))
                .wrapping_add(bytes_of(level + 8));
            let size = bytes_of(level);
            let pitch = get::<u32>(layout.as_ptr() as usize + level + 0x1C);
            let slice_pitch = bytes_of(level + 0x10) as u32;
            let span: [u64; 2] = [
                u64::from(displacement as u32),
                u64::from((size as u32).wrapping_add(displacement as u32)),
            ];
            let mapping: extern "system" fn(usize, u32, *const u64, usize) -> i32 =
                mem::transmute(get::<usize>(get::<usize>(resource) + 0x40));
            let status_code = mapping(resource, 0, span.as_ptr(), lock);
            at_result.check(status_code);
            if status_code < 0 {
                return false;
            }
            put::<u32>(lock + 8, pitch);
            put::<u32>(lock + 0xC, slice_pitch);
            put::<u32>(lock + 0x18, size as u32);
            put::<usize>(lock + 0x10, resource);
            put::<u64>(
                lock,
                at_result.b_to_a(u64::from(displacement as u32).wrapping_add(get::<u64>(lock))),
            );
            return true;
        }
        // Format 44 with memory: its memory and the subresource's offset.
        if category == 0x1600 && get::<u64>(get_result + 0x18) != 0 {
            let memory = at_result.b_to_a(get::<u64>(get_result + 0x18));
            put::<u64>(
                lock,
                memory.wrapping_add(u64::from(get::<u32>(lock + 0x38))),
            );
            put::<u64>(lock + 8, 0);
            put::<u32>(lock + 0x18, raw_bytes);
            put::<u64>(lock + 0x10, 0);
            return true;
        }
        let resource = get::<usize>(get_result + 0x20);
        // No resource object: its memory, where the CPU has the bytes.
        if resource == 0 {
            put::<u64>(lock, get::<u64>(get_result + 0x18).wrapping_add(added));
            put::<u64>(lock + 8, 0);
            put::<u32>(lock + 0x18, raw_bytes);
            put::<u64>(lock + 0x10, 0);
            return true;
        }
        // A resource object: the whole buffer mapped.
        let span: [u64; 2] = [0, u64::from(raw_bytes)];
        let mapping: extern "system" fn(usize, u32, *const u64, usize) -> i32 =
            mem::transmute(get::<usize>(get::<usize>(resource) + 0x40));
        let status_code = mapping(resource, get::<u32>(lock + 0x38), span.as_ptr(), lock);
        at_result.check(status_code);
        if status_code < 0 {
            return false;
        }
        put::<u64>(lock + 8, 0);
        put::<u32>(lock + 0x18, raw_bytes);
        put::<usize>(lock + 0x10, resource);
        put::<u64>(lock, get::<u64>(lock).wrapping_add(added));
        true
    }
}

/// Replaces the functions and rewrites the loads of the table for the build
/// in the image at `base`, all or none: an entry that differs, or no table,
/// stops the run. Reserves nothing (the range is reserved with the arena,
/// `crate::hooks` `pager_init`). Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) -> Result<(), String> {
    let Some(p) = velo_game::hooks::hooks(blake3_hex).and_then(|value| value.pieces) else {
        return Err("no table of the pieces' functions for this build (pieces): streamed buffers cannot be bound".into());
    };
    let replacements: [(&str, &Function, usize); 6] = [
        (
            "gbuf_create_resource",
            &p.create,
            create as *const () as usize,
        ),
        ("tex_lock", &p.lock, lock as *const () as usize),
        (
            "gctx_set_root_srv",
            &p.graphics_root_view,
            graphics_root_view as *const () as usize,
        ),
        (
            "cctx_set_root_srv",
            &p.compute_root_view,
            compute_root_view as *const () as usize,
        ),
        (
            "xmem_bvh_title_geometry_from_drawable_q",
            &p.bvh_geometry,
            bvh_geometry as *const () as usize,
        ),
        (
            "gbuf_uav_alias_slot_create_q",
            &p.uav_alias,
            uav_alias as *const () as usize,
        ),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let raw_bytes = |image_offset: usize, number: usize| unsafe {
        slice::from_raw_parts((base + image_offset) as *const u8, number)
    };
    if let Some((name, f, _)) = replacements
        .iter()
        .find(|(_, f, _)| raw_bytes(f.rva, f.entry.len()) != f.entry)
    {
        return Err(format!(
            "{name} at title+{:#x} is not the code the table names (pieces)",
            f.rva
        ));
    }
    if let Some(this_loads) = p.loads.iter().find(|this_load| {
        raw_bytes(this_load.rva, this_load.old.len()) != this_load.old
            || this_load.new.len() != this_load.old.len()
    }) {
        return Err(format!(
            "the load at title+{:#x} is not the code the table names (pieces)",
            this_loads.rva
        ));
    }
    let _ = AT.set(At { p, base });
    pieces::classes(
        base + p.globals.placed_vtable,
        base + p.globals.vertex_vtable,
    );
    for this_load in p.loads {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, the bytes compared above, the same length; no title code
        // runs yet.
        if let Err(error) =
            unsafe { velo_loader::patch(base + this_load.rva, this_load.old, this_load.new) }
        {
            panic!(
                "the load at title+{:#x} not rewritten after it was compared: {error}",
                this_load.rva
            );
        }
    }
    tracing::debug!(
        "hook: {} loads of a buffer's memory as a root view's address read +0x38 (pieces)",
        p.loads.len()
    );
    for (name, f, hook) in replacements {
        // SAFETY: as above, the entries compared above.
        match unsafe { velo_loader::replace(base + f.rva, f.entry, hook) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} replaced (pieces)", f.rva),
            Err(error) => panic!(
                "{name} at title+{:#x} not replaced after its entry was compared: {error}; the pieces would be half placed",
                f.rva
            ),
        }
    }
    rootsize::hooked();
    Ok(())
}
