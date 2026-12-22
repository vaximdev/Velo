//! `xg_xs.dll`: the console's texture layout library. Titles ask it which
//! swizzle mode a texture should use, how large it is, where each mip and
//! slice lies, and to copy linear data into tiled memory and back. Served
//! from `velo_formats::texture`.
//!
//! The title imports `XGCreateTextureComputer` and
//! `XGSuggestSwizzleMode` and calls these computer methods: Release (0x08),
//! the layout (0x10), copies into (0x40) and out of (0x48) a subresource,
//! and the 64 KiB tiling (0x50). The other slots log and fail.
#![allow(non_snake_case)]
// Title code passes pointers the real library would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::slice;
use std::sync::atomic::{AtomicU32, Ordering};

use velo_formats::texture::{Dimension, Error, Layout, Swizzle, Texture, TextureDesc};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;

/// `D3D12_RESOURCE_DESC`, whose layout field carries `0x100 | swizzle
/// mode` on the console (1 row major, 0 "pick one").
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array: u16,
    pub mips: u16,
    pub format: u32,
    pub samples: u32,
    pub quality: u32,
    pub layout: u32,
    pub flags: u32,
}
const _: () = assert!(size_of::<ResourceDesc>() == 0x38);

const SWIZZLED: u32 = 0x100;
const ROW_MAJOR: u32 = 1;
const ALLOW_RENDER_TARGET: u32 = 1;
const ALLOW_DEPTH_STENCIL: u32 = 2;
const TEXTURE_1D: u32 = 2;
const TEXTURE_3D: u32 = 4;

/// The mode the console's library picks for a description: linear for 1D,
/// the XOR render and depth modes for targets, else 4 KiB standard
/// (`.ttpf` textures without a mode of their own use it).
///
/// shortcut: the rule of the library's older optimal-mode function (any
/// size, 2D, 3D and cubes alike); `XGSuggestSwizzleMode` itself is newer
/// than every copy we could check. Revisit if streamed textures come out
/// scrambled.
fn suggested(descriptor: &ResourceDesc) -> Swizzle {
    if descriptor.dimension == TEXTURE_1D {
        Swizzle::LINEAR
    } else if descriptor.flags & ALLOW_DEPTH_STENCIL != 0 {
        Swizzle::SW_64KB_Z_X
    } else if descriptor.flags & ALLOW_RENDER_TARGET != 0 {
        Swizzle::SW_64KB_R_X
    } else {
        Swizzle::SW_4KB_S
    }
}

/// `(desc, flags, out layout)`; the title passes flags 0 and puts the
/// result in the description's layout field.
pub extern "system" fn XGSuggestSwizzleMode(
    descriptor: *const ResourceDesc,
    _flags: u32,
    output: *mut u32,
) -> HRESULT {
    // SAFETY: the title passes a description and room for the layout
    // (either may be null).
    match unsafe { (descriptor.as_ref(), output.as_mut()) } {
        (Some(descriptor), Some(output)) => {
            *output = SWIZZLED | suggested(descriptor).0;
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

#[repr(C)]
pub struct Computer {
    vtable: &'static Vtable,
    refs: AtomicU32,
    desc: ResourceDesc,
    mips: u32,
    texture: Texture,
}

type This = *mut Computer;

fn computer<'a>(current: This) -> &'a Computer {
    // SAFETY: called from computer methods only.
    unsafe { &*current }
}

pub extern "system" fn XGCreateTextureComputer(
    desc: *const ResourceDesc,
    current: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description and room for a pointer.
    let (Some(&desc), false) = (unsafe { desc.as_ref() }, current.is_null()) else {
        return E_INVALIDARG;
    };
    let Some(texture) = texture(&desc) else {
        tracing::warn!(?desc, "texture computer: no layout for the description");
        return E_INVALIDARG;
    };
    tracing::trace!(
        width = desc.width,
        height = desc.height,
        format = desc.format,
        layout = format_args!("{:#x}", desc.layout),
        size = texture.size,
        "texture computer: made"
    );
    let mips = texture.planes[0].layout.mips.len() as u32;
    let computer = Box::new(Computer {
        vtable: &VTABLE,
        refs: AtomicU32::new(1),
        desc,
        mips,
        texture,
    });
    // SAFETY: checked non-null.
    unsafe { current.write(Box::into_raw(computer)) };
    S_OK
}

fn texture(descriptor: &ResourceDesc) -> Option<Texture> {
    let dimension = match descriptor.dimension {
        TEXTURE_1D => Dimension::Tex1d,
        3 => Dimension::Tex2d,
        TEXTURE_3D => Dimension::Tex3d,
        _ => return None,
    };
    let swizzle = match descriptor.layout {
        0 => suggested(descriptor),
        ROW_MAJOR => Swizzle::LINEAR,
        this_layout if this_layout & !0xff == SWIZZLED => Swizzle(this_layout & 0xff),
        _ => return None,
    };
    let texture = Texture::new(&TextureDesc {
        dimension,
        width: u32::try_from(descriptor.width).ok()?,
        height: descriptor.height,
        depth_or_array: u32::from(descriptor.depth_or_array),
        mips: u32::from(descriptor.mips),
        format: descriptor.format,
        samples: descriptor.samples.max(1),
        swizzle,
    })
    .ok()?;
    // The layout struct has room for 15 mips.
    (texture.planes[0].layout.mips.len() <= MIPS).then_some(texture)
}

const MIPS: usize = 15;

/// One mip in the layout the title reads (offsets 0x00, 0x08, 0x10 and
/// 0x1c are read by the title; the rest follow the library's
/// older public shape).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct MipOut {
    pub size: u64,
    pub offset: u64,
    pub slice_size: u64,
    pub pitch_texels: u32,
    pub pitch_bytes: u32,
    pub alignment: u32,
    /// Width, height in elements, depth or array size.
    pub padded: [u32; 3],
    pub elements: [u32; 2],
    pub texels: [u32; 2],
    pub depth_or_array: u32,
    pub samples: u32,
    pub swizzle: u32,
    pub bank_rotation: [u64; 2],
    pub slice_depth: u32,
    pub in_tail: u32,
    /// Where a tail mip starts in elements: x bits 0-10, y 11-21.
    pub tail_position: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PlaneOut {
    /// 1 data, 7 depth, 8 stencil (metadata planes are not made).
    pub usage: u32,
    pub size: u64,
    pub slice_size: u64,
    pub offset: u64,
    pub alignment: u64,
    pub element_bytes: u32,
    pub standard_mips: u32,
    pub tail_mips: u32,
    pub mips: [MipOut; MIPS],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LayoutOut {
    pub size: u64,
    pub alignment: u64,
    pub mips: u32,
    pub planes: u32,
    pub plane: [PlaneOut; 4],
    pub dimension: u32,
}
const _: () = assert!(size_of::<MipOut>() == 0x70);
const _: () = assert!(size_of::<PlaneOut>() == 0x6c8);
const _: () = assert!(size_of::<LayoutOut>() == 0x1b40);

/// The mode a tail mip is reported in: the 256-byte one of its kind (3 for
/// the render kind, which GFX10 lacks), the depth mode itself.
fn tail_swizzle(swizzle: Swizzle) -> u32 {
    match swizzle.0 {
        2 | 6 | 10 | 18 | 22 | 26 => Swizzle::SW_256B_D.0,
        23 | 27 => 3,
        24 => swizzle.0,
        _ => Swizzle::SW_256B_S.0,
    }
}

fn packed_offset(layout: &Layout, number: usize) -> u64 {
    let tail = match layout.mips.get(layout.first_tail_mip as usize) {
        Some(_) => {
            let depth = layout
                .desc
                .depth
                .max(1)
                .div_ceil(1 << layout.first_tail_mip);
            layout.alignment * u64::from(depth.div_ceil(layout.block[2]))
        }
        None => 0,
    };
    let bpe = u64::from(layout.desc.element_bytes);
    let smaller: u64 = layout.mips[number + 1..layout.first_tail_mip as usize]
        .iter()
        .map(|mip_level| {
            u64::from(mip_level.pitch)
                * u64::from(mip_level.rows)
                * bpe
                * u64::from(mip_level.depth_pitch)
        })
        .sum();
    tail + smaller
}

fn mip_out(descriptor: &ResourceDesc, layout: &Layout, number: usize) -> MipOut {
    let mip_level = &layout.mips[number];
    let bpe = u64::from(layout.desc.element_bytes);
    let block = layout.desc.block;
    let three_d = descriptor.dimension == TEXTURE_3D;
    let array = u32::from(descriptor.depth_or_array).max(1);
    let mut output = MipOut {
        pitch_texels: mip_level.pitch * block,
        pitch_bytes: mip_level.pitch * layout.desc.element_bytes,
        padded: [
            mip_level.pitch,
            mip_level.rows,
            if three_d {
                mip_level.depth_pitch
            } else {
                array
            },
        ],
        elements: [mip_level.width, mip_level.height],
        texels: [
            ((descriptor.width >> number) as u32).max(1),
            (descriptor.height >> number).max(1),
        ],
        depth_or_array: if three_d { mip_level.depth } else { array },
        samples: layout.desc.samples,
        slice_depth: layout.block[2],
        ..MipOut::default()
    };
    let slice = u64::from(mip_level.pitch) * u64::from(mip_level.rows) * bpe;
    let depth = u64::from(if three_d { mip_level.depth_pitch } else { 1 });
    match mip_level.tail {
        None => {
            output.offset = if layout.thick {
                packed_offset(layout, number)
            } else {
                mip_level.offset
            };
            output.slice_size = slice * u64::from(layout.desc.samples);
            output.size = output.slice_size * depth;
            output.alignment = layout.alignment as u32;
            output.swizzle = layout.desc.swizzle.0;
        }
        Some(this_tail) => {
            output.in_tail = 1;
            output.alignment = 256;
            output.swizzle = tail_swizzle(layout.desc.swizzle);
            if layout.thick {
                // A 3D tail mip is placed by position, not by offset.
                output.slice_size = layout.alignment / u64::from(layout.block[2]);
                output.tail_position = this_tail.x | this_tail.y << 11;
            } else {
                output.offset = u64::from(this_tail.offset);
                output.slice_size = slice;
            }
            output.size = output.slice_size * depth;
        }
    }
    output
}

extern "system" fn add_ref(current: This) -> u32 {
    computer(current).refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release(current: This) -> u32 {
    let left = computer(current).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: made by `Box::into_raw` in `XGCreateTextureComputer`; the
        // last reference is gone.
        drop(unsafe { Box::from_raw(current) });
    }
    left
}

extern "system" fn layout(current: This, layout_out: *mut LayoutOut) -> HRESULT {
    if layout_out.is_null() {
        return E_INVALIDARG;
    }
    let computer_result = computer(current);
    // SAFETY: the title passes room for the layout; every field is plain
    // data, so zeroes are a valid start.
    let output = unsafe {
        layout_out.write_bytes(0, 1);
        &mut *layout_out
    };
    output.size = computer_result.texture.size;
    output.alignment = computer_result.texture.alignment;
    output.mips = computer_result.mips;
    output.planes = computer_result.texture.planes.len() as u32;
    output.dimension = computer_result.desc.dimension;
    // The library calls a depth plane "depth" only beside stencil or
    // without mips.
    let depth = computer_result.desc.flags & ALLOW_DEPTH_STENCIL != 0
        && (computer_result.texture.planes.len() > 1 || computer_result.mips == 1);
    for (plane, this_plane) in output.plane.iter_mut().zip(&computer_result.texture.planes) {
        let this_layout = &this_plane.layout;
        plane.usage = match (this_plane.stencil, depth) {
            (true, _) => 8,
            (false, true) => 7,
            (false, false) => 1,
        };
        plane.size = this_layout.size;
        plane.slice_size = this_layout.slice_size;
        plane.offset = this_plane.offset;
        plane.alignment = this_layout.alignment;
        plane.element_bytes = this_layout.desc.element_bytes;
        plane.standard_mips = this_layout.first_tail_mip;
        plane.tail_mips = computer_result.mips - this_layout.first_tail_mip;
        for (index, mip_level) in plane
            .mips
            .iter_mut()
            .take(this_layout.mips.len())
            .enumerate()
        {
            *mip_level = mip_out(&computer_result.desc, this_layout, index);
        }
    }
    S_OK
}

/// The plane, its mip and array slice for a subresource index, and the
/// tiled bytes and the linear bytes the copy touches.
struct CopyArgs<'a> {
    layout: &'a Layout,
    mip: u32,
    slice: u32,
    tiled: usize,
    linear: usize,
}

fn copy_args(
    computer: &Computer,
    plane: u32,
    subresource: u32,
    table_row: u32,
    depth: u32,
) -> Option<CopyArgs<'_>> {
    let this_plane = computer.texture.planes.get(plane as usize)?;
    let this_layout = &this_plane.layout;
    let (mip_level, slice) = (subresource % computer.mips, subresource / computer.mips);
    let this_mip = this_layout.mips.get(mip_level as usize)?;
    let raw_bytes = this_mip.width as usize * this_layout.desc.element_bytes as usize;
    let depths = this_layout.subresource_depth(mip_level) as usize;
    let linear = (depths - 1) * depth as usize
        + (this_mip.height as usize - 1) * table_row as usize
        + raw_bytes;
    Some(CopyArgs {
        layout: this_layout,
        mip: mip_level,
        slice,
        tiled: (this_plane.offset + this_layout.size) as usize,
        linear,
    })
}

fn result(r: Result<(), Error>) -> HRESULT {
    match r {
        Ok(()) => S_OK,
        Err(Error::Unsupported) => E_NOTIMPL,
        Err(_) => E_INVALIDARG,
    }
}

/// `(tiled base, plane, subresource, linear, row pitch, depth pitch)`.
extern "system" fn copy_into(
    current: This,
    tiled: *mut u8,
    plane: u32,
    subresource: u32,
    linear: *const u8,
    table_row: u32,
    depth: u32,
) -> HRESULT {
    let c = computer(current);
    let Some(a) = copy_args(c, plane, subresource, table_row, depth) else {
        return E_INVALIDARG;
    };
    if tiled.is_null() || linear.is_null() {
        return E_INVALIDARG;
    }
    let displacement = c.texture.planes[plane as usize].offset as usize;
    // SAFETY: the title's memory holds the whole texture and its rows.
    let (tiled, linear) = unsafe {
        (
            slice::from_raw_parts_mut(tiled.add(displacement), a.tiled - displacement),
            slice::from_raw_parts(linear, a.linear),
        )
    };
    let r = a.layout.tile(
        tiled,
        a.mip,
        a.slice,
        linear,
        table_row as usize,
        depth as usize,
    );
    if r.is_err() {
        tracing::warn!(?r, desc = ?c.desc, subresource, "texture computer: copy into a texture failed");
    }
    result(r)
}

/// `(linear, plane, subresource, sample, tiled base, row pitch, depth
/// pitch)`.
#[allow(clippy::too_many_arguments)]
extern "system" fn copy_from(
    current: This,
    linear: *mut u8,
    plane: u32,
    subresource: u32,
    _sample: u32,
    tiled: *const u8,
    table_row: u32,
    depth: u32,
) -> HRESULT {
    let c = computer(current);
    let Some(a) = copy_args(c, plane, subresource, table_row, depth) else {
        return E_INVALIDARG;
    };
    if tiled.is_null() || linear.is_null() {
        return E_INVALIDARG;
    }
    let displacement = c.texture.planes[plane as usize].offset as usize;
    // SAFETY: the title's memory holds the whole texture and its rows.
    let (tiled, linear) = unsafe {
        (
            slice::from_raw_parts(tiled.add(displacement), a.tiled - displacement),
            slice::from_raw_parts_mut(linear, a.linear),
        )
    };
    let r = a.layout.detile(
        tiled,
        a.mip,
        a.slice,
        linear,
        table_row as usize,
        depth as usize,
    );
    if r.is_err() {
        tracing::warn!(?r, desc = ?c.desc, subresource, "texture computer: copy out of a texture failed");
    }
    result(r)
}

#[repr(C)]
pub struct PackedMips {
    pub standard: u8,
    pub packed: u8,
    pub tiles: u32,
    pub start: u32,
}

#[repr(C)]
pub struct SubresourceTiling {
    pub width: u32,
    pub height: u16,
    pub depth: u16,
    pub start: u32,
}

const TILE: u64 = 64 << 10;

/// `(total tiles, packed mips, tile shape in texels, in: room / out:
/// count, first, subresource tilings)`, in 64 KiB tiles of plane 0, for 2D
/// 64 KiB modes only (others fail, as on the console). The mip tail is the
/// packed part, tile 0 of each slice; tilings list the standard mips of
/// every slice in turn. With a tail the console's library lists two slices
/// at most and zeroes all but the first; so do we (the title reads slice 0
/// only).
extern "system" fn tiling(
    current: This,
    tiles: *mut u32,
    packed: *mut PackedMips,
    shape: *mut [u32; 3],
    total: *mut u32,
    first: u32,
    subresource_tiling: *mut SubresourceTiling,
) -> HRESULT {
    let computer_result = computer(current);
    let this_layout = &computer_result.texture.planes[0].layout;
    if this_layout.alignment != TILE {
        return E_FAIL;
    }
    if this_layout.thick {
        return E_NOTIMPL;
    }
    let standard = this_layout.first_tail_mip;
    let tail = standard < computer_result.mips;
    let tail_tiles = match standard {
        0 => this_layout.slice_size / TILE,
        this_standard if this_standard < computer_result.mips => {
            this_layout.mips[this_standard as usize - 1].offset / TILE
        }
        _ => 0,
    };
    let block = this_layout.desc.block;
    // SAFETY: each output is null or room for its value; `out` has room
    // for `*count` entries.
    unsafe {
        if let Some(this_tiles) = tiles.as_mut() {
            *this_tiles = (this_layout.size / TILE) as u32;
        }
        if let Some(this_packed) = packed.as_mut() {
            *this_packed = PackedMips {
                standard: standard as u8,
                packed: (computer_result.mips - standard) as u8,
                tiles: tail_tiles as u32,
                start: 0,
            };
        }
        if let Some(this_shape) = shape.as_mut() {
            *this_shape = [
                this_layout.block[0] * block,
                this_layout.block[1] * block,
                this_layout.block[2],
            ];
        }
        if let Some(this_total) = total.as_mut() {
            let slices = if tail {
                this_layout.slices.min(2)
            } else {
                this_layout.slices
            };
            let desired = (standard * slices).saturating_sub(first).min(*this_total);
            for index in 0..desired {
                let (slice, mip_level) = ((first + index) / standard, (first + index) % standard);
                let this_mip = &this_layout.mips[mip_level as usize];
                let record = if tail && slice > 0 {
                    SubresourceTiling {
                        width: 0,
                        height: 0,
                        depth: 0,
                        start: 0,
                    }
                } else {
                    SubresourceTiling {
                        width: this_mip.pitch / this_layout.block[0],
                        height: (this_mip.rows / this_layout.block[1]) as u16,
                        depth: 1,
                        start: ((u64::from(slice) * this_layout.slice_size + this_mip.offset)
                            / TILE) as u32,
                    }
                };
                subresource_tiling.add(index as usize).write(record);
            }
            *this_total = desired;
        }
    }
    S_OK
}

/// Slot 0x30 `(plane, mip, x, y, z or slice, sample, bit position)`: an
/// element's byte offset from the texture's start. The title reads
/// texels of a 128x4 `4KB_S` texture on the CPU through it (title+0x5151c90);
/// an error returned as an offset made it read wild memory. 0 if outside.
extern "system" fn element_offset(
    current: This,
    plane: u32,
    mip: u32,
    x: u64,
    y: u32,
    z: u32,
    _sample: u32,
    bit: *mut u32,
) -> u64 {
    if !bit.is_null() {
        // SAFETY: the caller passes room for the bit position or null.
        unsafe { bit.write(0) };
    }
    let Some(this_plane) = computer(current).texture.planes.get(plane as usize) else {
        return 0;
    };
    let x = u32::try_from(x).unwrap_or(u32::MAX);
    match this_plane.layout.offset(mip, x, y, z) {
        Ok(location) => this_plane.offset + location,
        Err(e) => {
            tracing::warn!(
                ?e,
                mip,
                x,
                y,
                z,
                "texture computer: texel outside its texture"
            );
            0
        }
    }
}

/// Slots the title does not call: size, alignment, offsets, coordinates,
/// view descriptor, tiled-resource query.
extern "system" fn unused(this: This) -> HRESULT {
    tracing::warn!(desc = ?computer(this).desc, "texture computer: method not implemented");
    E_NOTIMPL
}

#[repr(C)]
struct Vtable([*const (); 13]);
// SAFETY: function addresses only.
unsafe impl Sync for Vtable {}

static VTABLE: Vtable = Vtable([
    add_ref as *const (),        // 0x00
    release as *const (),        // 0x08
    layout as *const (),         // 0x10
    unused as *const (),         // 0x18 size
    unused as *const (),         // 0x20 alignment
    unused as *const (),         // 0x28 mip offset
    element_offset as *const (), // 0x30
    unused as *const (),         // 0x38 element coordinate
    copy_into as *const (),      // 0x40
    copy_from as *const (),      // 0x48
    tiling as *const (),         // 0x50
    unused as *const (),         // 0x58 view descriptor
    unused as *const (),         // 0x60 tiled resource?
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "xg",
        dlls: &["xg_xs.dll"],
        exports: vec![
            hle_export!(XGCreateTextureComputer),
            hle_export!(XGSuggestSwizzleMode),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(width: u64, height: u32, depth: u16) -> ResourceDesc {
        ResourceDesc {
            dimension: TEXTURE_3D,
            alignment: 0,
            width,
            height,
            depth_or_array: depth,
            mips: 0,
            format: 28,
            samples: 1,
            quality: 0,
            layout: SWIZZLED | 9,
            flags: 0,
        }
    }

    #[test]
    fn thick_mips_are_reported_packed_like_addrlib() {
        let descriptor = volume(128, 128, 64);
        let texture = texture(&descriptor).unwrap();
        let this_layout = &texture.planes[0].layout;
        assert!(this_layout.thick);
        assert_eq!((this_layout.first_tail_mip, this_layout.slices), (3, 4));
        let mips: Vec<MipOut> = (0..this_layout.mips.len())
            .map(|index| mip_out(&descriptor, this_layout, index))
            .collect();
        let positioned: Vec<(u64, u64)> = mips[..3]
            .iter()
            .map(|mip_level| (mip_level.offset, mip_level.size))
            .collect();
        assert_eq!(
            positioned,
            [(0xa0000, 0x400000), (0x20000, 0x80000), (0x10000, 0x10000)]
        );
        assert_eq!(this_layout.mips[0].offset, 0x60000);
    }

    #[test]
    fn thick_mips_without_a_tail_pack_from_zero() {
        let mut descriptor = volume(256, 256, 32);
        descriptor.mips = 2;
        let texture = texture(&descriptor).unwrap();
        let this_layout = &texture.planes[0].layout;
        assert!(this_layout.thick);
        assert_eq!(this_layout.first_tail_mip, 2);
        let positioned: Vec<(u64, u64)> = (0..2)
            .map(|index| mip_out(&descriptor, this_layout, index))
            .map(|item| (item.offset, item.size))
            .collect();
        assert_eq!(positioned, [(0x100000, 0x800000), (0, 0x100000)]);
    }

    #[test]
    fn thick_tail_reserves_its_rounded_up_depth() {
        let descriptor = volume(64, 64, 65);
        let texture = texture(&descriptor).unwrap();
        let this_layout = &texture.planes[0].layout;
        assert!(this_layout.thick);
        assert_eq!(this_layout.first_tail_mip, 2);
        let positioned: Vec<(u64, u64)> = (0..2)
            .map(|index| mip_out(&descriptor, this_layout, index))
            .map(|item| (item.offset, item.size))
            .collect();
        assert_eq!(positioned, [(0x50000, 0x140000), (0x20000, 0x30000)]);
    }

    #[test]
    fn row_major_volume_mips_keep_the_layout_offset() {
        let mut descriptor = volume(4, 4, 4);
        descriptor.layout = ROW_MAJOR;
        let texture = texture(&descriptor).unwrap();
        let this_layout = &texture.planes[0].layout;
        assert!(!this_layout.thick);
        assert_eq!(
            mip_out(&descriptor, this_layout, 0).offset,
            this_layout.mips[0].offset
        );
        assert_eq!(this_layout.mips[0].offset, 0x300);
    }

    #[test]
    fn thin_mips_keep_the_layout_offset() {
        let mut descriptor = volume(256, 256, 1);
        descriptor.dimension = 3;
        let texture = texture(&descriptor).unwrap();
        let this_layout = &texture.planes[0].layout;
        assert!(!this_layout.thick);
        for index in 0..this_layout.first_tail_mip as usize {
            assert_eq!(
                mip_out(&descriptor, this_layout, index).offset,
                this_layout.mips[index].offset
            );
        }
    }
}
