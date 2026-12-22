//! Texture layouts of the console GPU (RDNA2, GFX10.3): a texture's size and
//! alignment, where each mip and array slice starts, the address of each
//! element, and copies between tiled memory and linear rows.
//!
//! Units: an element is a texel, or a 4x4 block of a block-compressed
//! format. Mips of one array slice (or one depth slab of a thick 3D texture)
//! are stored together, smallest first: the mip tail (the small mips sharing
//! one block) at offset 0, mip 0 last.
//!
//! The algorithm follows AMD's address library (addrlib), as shipped in Mesa
//! under `src/amd/addrlib`: block dimensions, mip placement and mip tails
//! from `gfx10addrlib.cpp` and `addrlib2.cpp`
//! (`ComputeSurfaceInfoMacroTiled`, `ComputeThinBlockDimension`,
//! `GetMipTailDim`, `GetMaxNumMipsInTail`, `HwlComputeSurfaceInfoLinear`,
//! `ComputeSurfaceAddrFromCoordMacroTiled`), and the 256-byte micro tile
//! patterns in `MICRO` from `gfx10SwizzlePattern.h` (the RB+ tables, as on
//! RDNA2). addrlib carries this notice:
//!
//! Copyright (C) 2007-2026 Advanced Micro Devices, Inc. All rights reserved.
//! SPDX-License-Identifier: MIT
//!
//! Permission is hereby granted, free of charge, to any person obtaining a
//! copy of this software and associated documentation files (the
//! "Software"), to deal in the Software without restriction, including
//! without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to permit
//! persons to whom the Software is furnished to do so, subject to the
//! following conditions: the above copyright notice and this permission
//! notice shall be included in all copies or substantial portions of the
//! Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! EXPRESS OR IMPLIED.

use std::array;
use std::fmt;
use std::fmt::Formatter;
use std::mem;
use std::ptr;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// A swizzle mode, by its hardware number (addrlib's `ADDR_SW_*` order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Swizzle(pub u32);

impl Swizzle {
    pub const LINEAR: Swizzle = Swizzle(0);
    pub const SW_256B_S: Swizzle = Swizzle(1);
    pub const SW_256B_D: Swizzle = Swizzle(2);
    pub const SW_4KB_S: Swizzle = Swizzle(5);
    pub const SW_4KB_D: Swizzle = Swizzle(6);
    pub const SW_64KB_S: Swizzle = Swizzle(9);
    pub const SW_64KB_D: Swizzle = Swizzle(10);
    pub const SW_64KB_S_T: Swizzle = Swizzle(17);
    pub const SW_64KB_D_T: Swizzle = Swizzle(18);
    pub const SW_4KB_S_X: Swizzle = Swizzle(21);
    pub const SW_4KB_D_X: Swizzle = Swizzle(22);
    pub const SW_4KB_R_X: Swizzle = Swizzle(23);
    pub const SW_64KB_Z_X: Swizzle = Swizzle(24);
    pub const SW_64KB_S_X: Swizzle = Swizzle(25);
    pub const SW_64KB_D_X: Swizzle = Swizzle(26);
    pub const SW_64KB_R_X: Swizzle = Swizzle(27);

    /// log2 of the block size in bytes (0 for linear); `None` for modes
    /// GFX10 does not have.
    pub fn block_log2(self) -> Option<u32> {
        Some(match self.0 {
            0 => 0,
            1 | 2 => 8,
            5 | 6 | 21..=23 => 12,
            9 | 10 | 17 | 18 | 24..=27 => 16,
            _ => return None,
        })
    }

    fn standard(self) -> bool {
        matches!(self.0, 1 | 5 | 9 | 17 | 21 | 25)
    }

    fn display(self) -> bool {
        matches!(self.0, 2 | 6 | 10 | 18 | 22 | 26)
    }

    fn z_order(self) -> bool {
        self.0 == 24
    }

    /// Pipe and bank XOR modes (`_T`, `_X`): their addresses depend on the
    /// GPU's pipe configuration.
    pub fn xor(self) -> bool {
        self.0 >= 16
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dimension {
    Tex1d,
    Tex2d,
    Tex3d,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The description makes no texture (zero size, bad element size, a
    /// mode this dimension cannot use, too many mips).
    Invalid,
    /// A valid layout whose addressing is not implemented here.
    Unsupported,
    /// A buffer is smaller than the layout or the rows need.
    TooSmall,
}

/// One plane of a texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desc {
    pub dimension: Dimension,
    /// In texels.
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture, else the array size.
    pub depth: u32,
    pub mips: u32,
    /// 1, 2, 4, 8 or 16.
    pub element_bytes: u32,
    /// Texels per element side: 1, or 4 for block compression.
    pub block: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

/// Elements along one side of mip `mip`, as data and copies see it: texels
/// halve rounding down (to at least 1), then round up to whole elements.
fn dim(texels: u32, mip_level: u32, block: u32) -> u32 {
    (texels >> mip_level).max(1).div_ceil(block)
}

/// Elements along one side of mip `mip` for placement (padding, tail,
/// offsets): addrlib halves mip 0's elements rounding up, which can be one
/// more than [`dim`] for odd sizes.
fn padded_dim(texels: u32, mip_level: u32, block: u32) -> u32 {
    texels.max(1).div_ceil(block).div_ceil(1 << mip_level)
}

/// Where one mip lives inside a slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mip {
    /// Size in elements (depth 1 unless the texture is 3D).
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// Padded size in elements: whole blocks, or the tail's share of one.
    pub pitch: u32,
    pub rows: u32,
    pub depth_pitch: u32,
    /// Byte offset of its first block in the slice (0 in the tail).
    pub offset: u64,
    /// In the mip tail: byte offset inside the tail block and the element
    /// position the mip starts at.
    pub tail: Option<Tail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tail {
    pub offset: u32,
    pub x: u32,
    pub y: u32,
    pub z: u32,
}

/// Addressing metadata for a single thin SW_4KB_S mip and array slice.
/// The X/Y masks place low coordinate bits into byte offsets within a block.
#[derive(Debug, Clone, Copy)]
pub struct Sw4KbAddress {
    pub offset: u64,
    pub size: u64,
    pub pitch_blocks: u32,
    pub x_shift: u32,
    pub y_shift: u32,
    pub x_mask: u32,
    pub y_mask: u32,
    pub tail_x: u32,
    pub tail_y: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub desc: Desc,
    /// Block dimensions in elements (linear: the pitch alignment, 1, 1).
    pub block: [u32; 3],
    /// `log2(block[i])` cached for shift/mask coordinate math.
    block_log2: [u8; 3],
    /// 3D blocks span `block[2]` depth slices (GFX10 3D `S` and `D` modes).
    pub thick: bool,
    /// Array slices, depth slabs of `block[2]` slices (thick), or depth
    /// slices (thin and linear 3D).
    pub slices: u32,
    /// Bytes of one slice: its whole mip chain.
    pub slice_size: u64,
    pub size: u64,
    pub alignment: u64,
    /// The first mip in the tail; `mips.len()` without one.
    pub first_tail_mip: u32,
    pub mips: Vec<Mip>,
    /// Precomputed block-local byte offsets and strip plan; `None` for linear
    /// and unsupported modes.
    table: Option<TableRef>,
}

/// Coalesced multi-row strip geometry inside a macro-tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StripKind {
    /// 4 consecutive rows × 16 bytes form one contiguous 64-byte cache line
    /// (all 5 thin Standard `_S` element sizes, plus 2B and 4B Display `_D`).
    Rows4x16,
    /// 2 consecutive rows × 32 bytes form one contiguous 64-byte cache line
    /// (16B Display `_D`).
    Rows2x32,
    /// 2 consecutive rows × 16 bytes form one contiguous 32-byte chunk
    /// (8B Display `_D`).
    Rows2x16,
    /// One row at a time in `run_bytes` chunks.
    SingleRow,
}

/// Precomputed per-axis byte offsets and macro-tile copy plan for one
/// `(kind, element_log2, block_log2)` combination.
struct SwizzleTable {
    /// Byte offsets inside a block for coordinates along X, Y, and Z.
    axes: [Box<[u32]>; 3],
    /// Contiguous X run length in bytes (`4`, `8`, `16`, or `32`).
    run_bytes: usize,
    /// Elements per contiguous X run.
    run_elems: usize,
    /// Aligned X run byte offsets inside a macro-tile divided by `run_bytes`.
    col_runs: Box<[u16]>,
    /// Aligned X run byte offsets inside a macro-tile divided by 64 (`Rows4x16`,
    /// `Rows2x32`) or 32 (`Rows2x16`); empty for `SingleRow`.
    col_strips: Box<[u16]>,
    strip: StripKind,
}

#[derive(Clone, Copy)]
struct TableRef(&'static SwizzleTable);

impl PartialEq for TableRef {
    fn eq(&self, another: &Self) -> bool {
        ptr::eq(self.0, another.0)
    }
}

impl Eq for TableRef {}

impl fmt::Debug for TableRef {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SwizzleTable")
            .field("run_bytes", &self.0.run_bytes)
            .field("strip", &self.0.strip)
            .finish()
    }
}

impl SwizzleTable {
    fn build(category: usize, element_log2: u32, block_log2: u32) -> Self {
        let axes = pattern(category, element_log2, block_log2)
            .map(|bit_pattern| spread(&bit_pattern).into_boxed_slice());
        let element_bytes = 1usize << element_log2;
        let bw = axes[0].len();
        let bh = axes[1].len();
        let mut run_elements = 1usize;
        while run_elements * 2 <= bw
            && axes[0][run_elements] as usize == run_elements * element_bytes
        {
            run_elements *= 2;
        }
        let mut run_bytes = run_elements * element_bytes;
        let runs_valid = run_bytes.is_power_of_two()
            && matches!(run_bytes, 4 | 8 | 16 | 32)
            && bw.is_multiple_of(run_elements)
            && (0..bw / run_elements).all(|index| {
                let base = axes[0][index * run_elements];
                (base as usize).is_multiple_of(run_bytes)
                    && (0..run_elements).all(|this_index| {
                        axes[0][index * run_elements + this_index]
                            == base + (this_index * element_bytes) as u32
                    })
            })
            && axes[1]
                .iter()
                .all(|&item| (item as usize).is_multiple_of(run_bytes))
            && axes[2]
                .iter()
                .all(|&item| (item as usize).is_multiple_of(run_bytes));
        if !runs_valid {
            run_elements = 1;
            run_bytes = element_bytes;
        }
        let column_runs: Box<[u16]> = (0..bw / run_elements)
            .map(|index| (axes[0][index * run_elements] as usize / run_bytes) as u16)
            .collect();

        let matches_strip = |table_rows: usize, strip_bytes: usize| {
            runs_valid
                && run_bytes * table_rows == strip_bytes
                && bh >= table_rows
                && bh.is_multiple_of(table_rows)
                && axes[0]
                    .iter()
                    .step_by(run_elements)
                    .all(|&item| (item as usize).is_multiple_of(strip_bytes))
                && (0..bh).step_by(table_rows).all(|index| {
                    let base = axes[1][index];
                    (base as usize).is_multiple_of(strip_bytes)
                        && (1..table_rows).all(|this_index| {
                            axes[1][index + this_index] == base + (this_index * run_bytes) as u32
                        })
                })
        };
        let (strip, strip_div) = if run_bytes == 16 && matches_strip(4, 64) {
            (StripKind::Rows4x16, 64)
        } else if run_bytes == 32 && matches_strip(2, 64) {
            (StripKind::Rows2x32, 64)
        } else if run_bytes == 16 && matches_strip(2, 32) {
            (StripKind::Rows2x16, 32)
        } else {
            (StripKind::SingleRow, 0)
        };
        let column_strips: Box<[u16]> = if strip_div != 0 {
            (0..bw / run_elements)
                .map(|index| (axes[0][index * run_elements] as usize / strip_div) as u16)
                .collect()
        } else {
            Box::from([])
        };
        Self {
            axes,
            run_bytes,
            run_elems: run_elements,
            col_runs: column_runs,
            col_strips: column_strips,
            strip,
        }
    }
}

/// All 3 kinds × 5 element sizes × 3 block sizes (256 B, 4 KiB, 64 KiB).
static SWIZZLE_TABLES: LazyLock<[[[SwizzleTable; 3]; 5]; 3]> = LazyLock::new(|| {
    array::from_fn(|category| {
        array::from_fn(|elem_log2| {
            array::from_fn(|block_index| {
                SwizzleTable::build(category, elem_log2 as u32, 8 + 4 * block_index as u32)
            })
        })
    })
});

fn swizzle_table(category: usize, element_log2: u32, block_log2: u32) -> TableRef {
    let block_index = ((block_log2 - 8) / 4) as usize;
    TableRef(&SWIZZLE_TABLES[category][element_log2 as usize][block_index])
}

/// Micro tile (256 bytes) patterns by log2 of the element size: for each
/// address bit, the element coordinate bit it takes (`x0`, `y1`, `z0`...),
/// `--` for the bits inside an element. Thin `S`, thin `D`, thick `S`
/// (also the `D` 3D modes). From addrlib's `GFX10_SW_256_S_RBPLUS`,
/// `GFX10_SW_256_D_RBPLUS` and `GFX10_SW_4K_S3_RBPLUS` patterns; the larger
/// blocks add bits Y, X (thin) or Y, X, Z (thick) in turn.
const MICRO: [[&[u8; 16]; 5]; 3] = [
    [
        b"x0x1x2x3y0y1y2y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1y2x2",
        b"------x0y0y1x1x2",
        b"--------y0y1x0x1",
    ],
    [
        b"x0x1x2y1y0y2x3y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1x2y2",
        b"------x0y0x1x2y1",
        b"--------x0y0x1y1",
    ],
    [
        b"x0x1z0y0z1y1x2z2",
        b"--x0z0y0z1y1x1z2",
        b"----x0y0z0y1x1z1",
        b"------x0z0y0x1z1",
        b"--------z0y0x0z1",
    ],
];

/// For each axis, the address bit each coordinate bit lands on.
fn pattern(category: usize, element_log2: u32, block_log2: u32) -> [Vec<u32>; 3] {
    let mut axes: [Vec<u32>; 3] = Default::default();
    let micro = MICRO[category][element_log2 as usize];
    for bit in 0..8u32 {
        let (axis, index) = (micro[2 * bit as usize], micro[2 * bit as usize + 1]);
        let axis = match axis {
            b'x' => 0,
            b'y' => 1,
            b'z' => 2,
            _ => continue,
        };
        let index = usize::from(index - b'0');
        let destination = &mut axes[axis];
        if destination.len() <= index {
            destination.resize(index + 1, 0);
        }
        destination[index] = bit;
    }
    let order: &[usize] = if category == 2 { &[1, 0, 2] } else { &[1, 0] };
    for (bit, axis) in (8..block_log2).zip(order.iter().cycle()) {
        axes[*axis].push(bit);
    }
    axes
}

/// Byte offsets inside a block for coordinates 0..2^bits of one axis.
fn spread(bit_pattern: &[u32]) -> Vec<u32> {
    (0..1u32 << bit_pattern.len())
        .map(|index| {
            bit_pattern
                .iter()
                .enumerate()
                .map(|(this_index, &bit)| ((index >> this_index) & 1) << bit)
                .sum()
        })
        .collect()
}

const MAX_MIPS: u32 = 16;

/// D3D12_REQ_TEXTURE1D_U_DIMENSION / D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION.
/// Array and 3D limits are smaller. These bounds also keep layout arithmetic
/// within `u64` (and its `u32` steps), which unchecked title values could overflow.
const MAX_EXTENT: u32 = 1 << 14;
/// D3D12_REQ_TEXTURE1D_ARRAY_AXIS_DIMENSION / D3D12_REQ_TEXTURE2D_ARRAY_AXIS_DIMENSION.
/// D3D12_REQ_TEXTURE3D_U_V_OR_W_DIMENSION has the same 2048 limit.
const MAX_ARRAY_SIZE: u32 = 1 << 11;
const MAX_3D_EXTENT: u32 = 1 << 11;

/// 256-byte micro tile dimensions by log2 element size, 2D and 3D.
const BLOCK_256_2D: [[u32; 2]; 5] = [[16, 16], [16, 8], [8, 8], [8, 4], [4, 4]];
const BLOCK_256_3D: [[u32; 3]; 5] = [[8, 4, 8], [4, 4, 8], [4, 4, 4], [4, 2, 4], [2, 2, 4]];
const BLOCK_1K_3D: [[u32; 3]; 5] = [[16, 8, 8], [8, 8, 8], [8, 8, 4], [8, 4, 4], [4, 4, 4]];

impl Layout {
    pub fn new(descriptor: &Desc) -> Result<Layout, Error> {
        let d = *descriptor;
        let block_log2 = d.swizzle.block_log2().ok_or(Error::Invalid)?;
        let dimensions_valid = match d.dimension {
            Dimension::Tex1d => {
                (1..=MAX_EXTENT).contains(&d.width)
                    && d.height == 1
                    && (1..=MAX_ARRAY_SIZE).contains(&d.depth)
            }
            Dimension::Tex2d => {
                (1..=MAX_EXTENT).contains(&d.width)
                    && (1..=MAX_EXTENT).contains(&d.height)
                    && (1..=MAX_ARRAY_SIZE).contains(&d.depth)
            }
            Dimension::Tex3d => {
                (1..=MAX_3D_EXTENT).contains(&d.width)
                    && (1..=MAX_3D_EXTENT).contains(&d.height)
                    && (1..=MAX_3D_EXTENT).contains(&d.depth)
            }
        };
        let maximum_dimension = match d.dimension {
            Dimension::Tex1d => d.width,
            Dimension::Tex2d => d.width.max(d.height),
            Dimension::Tex3d => d.width.max(d.height).max(d.depth),
        };
        let maximum_mips = 32 - maximum_dimension.max(1).leading_zeros();
        let valid = dimensions_valid
            && (1..=MAX_MIPS).contains(&d.mips)
            && d.mips <= maximum_mips
            && d.element_bytes.is_power_of_two()
            && d.element_bytes <= 16
            && matches!(d.block, 1 | 4)
            && d.samples.is_power_of_two()
            && d.samples <= 8
            && (d.samples == 1 || (d.dimension == Dimension::Tex2d && d.mips == 1))
            && (d.dimension != Dimension::Tex3d
                || matches!(d.swizzle.0, 0 | 5 | 9 | 17 | 21 | 24..=27));
        if !valid {
            return Err(Error::Invalid);
        }
        if block_log2 == 0 {
            Ok(Layout::linear(d))
        } else {
            Ok(Layout::tiled(d, block_log2))
        }
    }

    /// `HwlComputeSurfaceInfoLinear`: rows aligned to 256 bytes, mips packed
    /// smallest first, a 3D texture's depth slices each hold the chain.
    fn linear(descriptor: Desc) -> Layout {
        let bpe = u64::from(descriptor.element_bytes);
        let align = 256 / descriptor.element_bytes;
        let three_d = descriptor.dimension == Dimension::Tex3d;
        let mut mips = vec![];
        let mut displacement = 0;
        for index in (0..descriptor.mips).rev() {
            let padded_dimension_result = padded_dim(descriptor.height, index, descriptor.block);
            let pitch =
                padded_dim(descriptor.width, index, descriptor.block).next_multiple_of(align);
            mips.push(Mip {
                width: dim(descriptor.width, index, descriptor.block),
                height: dim(descriptor.height, index, descriptor.block),
                depth: if three_d {
                    dim(descriptor.depth, index, 1)
                } else {
                    1
                },
                pitch,
                rows: padded_dimension_result,
                depth_pitch: if three_d { descriptor.depth } else { 1 },
                offset: displacement,
                tail: None,
            });
            displacement += u64::from(pitch) * u64::from(padded_dimension_result) * bpe;
        }
        mips.reverse();
        Layout {
            desc: descriptor,
            block: [align, 1, 1],
            block_log2: [align.trailing_zeros() as u8, 0, 0],
            thick: false,
            slices: descriptor.depth,
            slice_size: displacement,
            size: displacement * u64::from(descriptor.depth),
            alignment: 256,
            first_tail_mip: descriptor.mips,
            mips,
            table: None,
        }
    }

    fn tiled(descriptor: Desc, block_log2: u32) -> Layout {
        let element_log2 = descriptor.element_bytes.trailing_zeros();
        let bpe = u64::from(descriptor.element_bytes);
        let block_bytes = 1u64 << block_log2;
        let thick = descriptor.dimension == Dimension::Tex3d
            && (descriptor.swizzle.standard() || descriptor.swizzle.display());
        let block = if thick {
            // ComputeThickBlockDimension
            let amp = (block_log2 - 10) / 3;
            let remainder = (block_log2 - 10) % 3;
            let b = BLOCK_1K_3D[element_log2 as usize];
            [
                b[0] << amp,
                b[1] << (amp + remainder / 2),
                b[2] << (amp + u32::from(remainder != 0)),
            ]
        } else {
            // ComputeThinBlockDimension
            let samples_log2 = descriptor.samples.trailing_zeros();
            let elements_log2 = block_log2 - element_log2 - samples_log2;
            let wide = samples_log2 & 1 == 0 || block_log2 & 1 != 0;
            let w = (elements_log2 + u32::from(wide)) / 2;
            [1 << w, 1 << (elements_log2 - w), 1]
        };
        let slices = descriptor.depth.next_multiple_of(block[2]);
        let three_d = descriptor.dimension == Dimension::Tex3d;
        // Mip depths placed by a thick layout (thin ones store depth as
        // slices).
        let mip_depth = |number: u32| {
            if thick {
                padded_dim(descriptor.depth, number, 1)
            } else {
                1
            }
        };
        let depth_of = |number: u32| {
            if three_d {
                dim(descriptor.depth, number, 1)
            } else {
                1
            }
        };
        let (width, height) = (
            |i| dim(descriptor.width, i, descriptor.block),
            |i| dim(descriptor.height, i, descriptor.block),
        );
        let padded = |i| {
            (
                padded_dim(descriptor.width, i, descriptor.block),
                padded_dim(descriptor.height, i, descriptor.block),
            )
        };
        let addressable = !descriptor.swizzle.xor() && descriptor.samples == 1;
        let table = addressable.then(|| {
            let category = if thick {
                2
            } else {
                usize::from(descriptor.swizzle.display())
            };
            swizzle_table(category, element_log2, block_log2)
        });
        let mut mips = Vec::with_capacity(descriptor.mips as usize);
        let mut first_tail_mip = descriptor.mips;
        let mut slice_size = 0u64;
        if descriptor.mips == 1 {
            let pitch = width(0).next_multiple_of(block[0]);
            let table_rows = height(0).next_multiple_of(block[1]);
            mips.push(Mip {
                width: width(0),
                height: height(0),
                depth: depth_of(0),
                pitch,
                rows: table_rows,
                depth_pitch: if three_d { slices } else { 1 },
                offset: 0,
                tail: None,
            });
            slice_size =
                u64::from(pitch) * u64::from(table_rows) * bpe * u64::from(descriptor.samples);
        } else {
            // GetMipTailDim: the largest mip the tail takes.
            let mut tail_maximum = block;
            if thick {
                match block_log2 % 3 {
                    0 => tail_maximum[1] >>= 1,
                    1 => tail_maximum[0] >>= 1,
                    _ => tail_maximum[2] >>= 1,
                }
            } else {
                tail_maximum[0] >>= 1;
            }
            // GetMaxNumMipsInTail; 256-byte blocks have no tail
            // (`ComputeSurfaceInfoMicroTiled`).
            let effective = if thick {
                block_log2 - (block_log2 - 8) / 3
            } else {
                block_log2
            };
            let maximum_in_tail = match effective {
                8 => 0,
                9..=11 => 1 + (1 << (effective - 9)),
                _ => effective - 4,
            };
            // dsMipmapHtileFix: 8- and 16-bit depth enter the tail as 32-bit.
            let mut fixed = tail_maximum;
            if descriptor.swizzle.z_order() && element_log2 <= 1 {
                let b = BLOCK_256_2D[element_log2 as usize];
                fixed[0] /= b[0] / BLOCK_256_2D[2][0];
                fixed[1] /= b[1] / BLOCK_256_2D[2][1];
            }
            let mut sizes = [0u64; MAX_MIPS as usize];
            for index in 0..descriptor.mips {
                let (w, h) = padded(index);
                if w <= fixed[0] && h <= fixed[1] && descriptor.mips - index <= maximum_in_tail {
                    first_tail_mip = index;
                    slice_size += block_bytes / u64::from(block[2]);
                    break;
                }
                let pitch = w.next_multiple_of(block[0]);
                let table_rows = h.next_multiple_of(block[1]);
                let depth = mip_depth(index).next_multiple_of(block[2]);
                let single = u64::from(pitch) * u64::from(table_rows) * bpe;
                slice_size += single;
                sizes[index as usize] = single * u64::from(block[2]);
                mips.push(Mip {
                    width: width(index),
                    height: height(index),
                    depth: depth_of(index),
                    pitch,
                    rows: table_rows,
                    depth_pitch: if three_d { depth } else { 1 },
                    offset: 0,
                    tail: None,
                });
            }
            // Standard mips from the smallest up, after the tail block.
            let mut displacement = if first_tail_mip < descriptor.mips {
                block_bytes
            } else {
                0
            };
            for index in (0..first_tail_mip as usize).rev() {
                mips[index].offset = displacement;
                displacement += sizes[index];
            }
            let micro = if thick {
                let b = BLOCK_256_3D[element_log2 as usize];
                [b[0], b[1]]
            } else {
                BLOCK_256_2D[element_log2 as usize]
            };
            let (mut pitch, mut table_rows) = (tail_maximum[0], tail_maximum[1]);
            for index in first_tail_mip..descriptor.mips {
                let m = maximum_in_tail - 1 - (index - first_tail_mip);
                let displacement = if m > 6 { 16 << m } else { m << 8 };
                // Address bits 8.. of the offset, odd ones x, even ones y.
                let bit_pattern = |origin: u32| {
                    (0..6)
                        .map(|this_index| {
                            ((displacement >> (origin + 2 * this_index)) & 1) << this_index
                        })
                        .sum()
                };
                let (mut x, mut y): (u32, u32) = (bit_pattern(9), bit_pattern(8));
                if block_log2 & 1 != 0 {
                    mem::swap(&mut x, &mut y);
                    if element_log2 & 1 != 0 {
                        y = (y << 1) | (x & 1);
                        x >>= 1;
                    }
                }
                let tx = x * micro[0];
                let type_id = y * micro[1];
                let tz = 0;
                let tail_offset = if thick {
                    if let Some(this_table) = table {
                        let axes = &this_table.0.axes;
                        axes[0][tx as usize] | axes[1][type_id as usize] | axes[2][tz as usize]
                    } else {
                        (0..6)
                            .map(|this_index| {
                                (((y >> this_index) & 1) << (8 + 3 * this_index))
                                    | (((x >> this_index) & 1) << (9 + 3 * this_index))
                            })
                            .sum()
                    }
                } else {
                    displacement
                };
                mips.push(Mip {
                    width: width(index),
                    height: height(index),
                    depth: depth_of(index),
                    pitch,
                    rows: table_rows,
                    depth_pitch: if thick {
                        mip_depth(index).next_multiple_of(BLOCK_256_3D[element_log2 as usize][2])
                    } else {
                        1
                    },
                    offset: 0,
                    tail: Some(Tail {
                        offset: tail_offset,
                        x: tx,
                        y: type_id,
                        z: tz,
                    }),
                });
                pitch = (pitch >> 1).max(micro[0]);
                table_rows = (table_rows >> 1).max(micro[1]);
            }
        }
        let slice_size = slice_size * u64::from(block[2]);
        let slices = slices / block[2];
        Layout {
            desc: descriptor,
            block,
            block_log2: [
                block[0].trailing_zeros() as u8,
                block[1].trailing_zeros() as u8,
                block[2].trailing_zeros() as u8,
            ],
            thick,
            slices,
            slice_size,
            size: slice_size * u64::from(slices),
            alignment: block_bytes,
            first_tail_mip,
            mips,
            table,
        }
    }

    /// Whether [`Layout::offset`] and the copies work for this layout:
    /// linear and the modes without pipe or bank XOR, single-sampled.
    ///
    /// shortcut: no addressing for the XOR modes (`_X`, `_T`) and MSAA;
    /// they need the GPU's pipe and bank configuration (Series X and S
    /// differ). Titles use them for render targets and depth, which the
    /// host renders; add them when a title copies into or out of one.
    pub fn addressable(&self) -> bool {
        self.desc.swizzle == Swizzle::LINEAR || self.table.is_some()
    }

    /// The slice and the depth inside it for `z` (an array slice or a 3D
    /// depth slice).
    fn split(&self, z: u32) -> (u32, u32) {
        if self.thick {
            let bz = self.block_log2[2];
            (z >> bz, z & ((1 << bz) - 1))
        } else {
            (z, 0)
        }
    }

    /// Exports the same block addressing used by the CPU walker for the
    /// host GPU's streamed-mip utility.
    pub fn sw4kb_address(&self, mip_level: u32, slice: u32) -> Option<Sw4KbAddress> {
        if self.desc.swizzle != Swizzle::SW_4KB_S
            || self.desc.dimension != Dimension::Tex2d
            || self.desc.samples != 1
            || self.thick
            || slice >= self.slices
        {
            return None;
        }
        let this_mip = self.mips.get(mip_level as usize)?;
        let axes = &self.table?.0.axes;
        let [x_shift, y_shift, _] = self.block_log2.map(u32::from);
        let (tail_x, tail_y, size) = match this_mip.tail {
            Some(tail) => (tail.x, tail.y, self.alignment),
            None => (
                0,
                0,
                u64::from(this_mip.pitch)
                    * u64::from(this_mip.rows)
                    * u64::from(self.desc.element_bytes),
            ),
        };
        Some(Sw4KbAddress {
            offset: u64::from(slice) * self.slice_size + this_mip.offset,
            size,
            pitch_blocks: this_mip.pitch >> x_shift,
            x_shift,
            y_shift,
            x_mask: *axes[0].last()?,
            y_mask: *axes[1].last()?,
            tail_x,
            tail_y,
        })
    }

    /// Byte offset of element (`x`, `y`) of mip `mip` in array slice or
    /// depth slice `z`. Coordinates must lie inside the mip.
    pub fn offset(&self, mip_level: u32, x: u32, y: u32, z: u32) -> Result<u64, Error> {
        let ok_or_result = self.mips.get(mip_level as usize).ok_or(Error::Invalid)?;
        let depth = if self.desc.dimension == Dimension::Tex3d {
            ok_or_result.depth
        } else {
            self.slices
        };
        let inside = x < ok_or_result.width && y < ok_or_result.height && z < depth;
        if !inside || !self.addressable() {
            return Err(if inside {
                Error::Unsupported
            } else {
                Error::Invalid
            });
        }
        let (slice, z) = self.split(z);
        let base = u64::from(slice) * self.slice_size + ok_or_result.offset;
        if self.desc.swizzle == Swizzle::LINEAR {
            let table_row = u64::from(y) * u64::from(ok_or_result.pitch) + u64::from(x);
            return Ok(base + table_row * u64::from(self.desc.element_bytes));
        }
        Ok(base + self.row(ok_or_result, y, z) + self.column(ok_or_result, x))
    }

    /// The part of an address that depends on the row (and depth in a
    /// thick block).
    fn row(&self, mip_level: &Mip, y: u32, z: u32) -> u64 {
        let axes = &self.table.expect("addressable tiled layout").0.axes;
        let [bw_l2, bh_l2, _] = self.block_log2;
        let log2 = self.alignment.trailing_zeros();
        // In the tail the pattern of the shifted position gives the mip's
        // offset inside the tail block.
        let y = y + mip_level.tail.map_or(0, |this_tail| this_tail.y);
        let z = z + mip_level.tail.map_or(0, |this_tail| this_tail.z);
        let blocks = u64::from(y >> bh_l2) * u64::from(mip_level.pitch >> bw_l2);
        (blocks << log2)
            + u64::from(axes[1][(y & ((1 << bh_l2) - 1)) as usize] | axes[2][z as usize])
    }

    /// The part of an address that depends on the column.
    fn column(&self, mip_level: &Mip, x: u32) -> u64 {
        let axes = &self.table.expect("addressable tiled layout").0.axes;
        let bw_l2 = self.block_log2[0];
        let x = x + mip_level.tail.map_or(0, |this_tail| this_tail.x);
        (u64::from(x >> bw_l2) << self.alignment.trailing_zeros())
            + u64::from(axes[0][(x & ((1 << bw_l2) - 1)) as usize])
    }

    /// Depth slices a subresource of mip `mip` covers: the mip's depth for
    /// 3D textures, else 1 (one array slice).
    pub fn subresource_depth(&self, mip_level: u32) -> u32 {
        self.mips
            .get(mip_level as usize)
            .map_or(0, |this_mip| this_mip.depth)
    }

    /// The bytes from the texture's start that mip `first` and the smaller
    /// ones take: the smaller a mip, the nearer the start it lies, so a
    /// title that streams textures has memory for the smaller mips only and
    /// another texture right behind them. All of the layout where slices
    /// follow each other (each holds its whole chain).
    pub fn bytes_from(&self, first: u32) -> u64 {
        let entire = first == 0
            || self.slices != 1
            || self.thick
            || self.desc.dimension == Dimension::Tex3d
            || self.desc.samples != 1
            || first >= self.desc.mips;
        if entire {
            return self.size;
        }
        let mip_level = &self.mips[first as usize];
        let finish = match mip_level.tail {
            Some(_) => self.alignment,
            None => {
                mip_level.offset
                    + u64::from(mip_level.pitch)
                        * u64::from(mip_level.rows)
                        * u64::from(self.desc.element_bytes)
            }
        };
        finish.min(self.size)
    }

    /// Copies one subresource out of tiled memory (the whole texture,
    /// [`Layout::size`] bytes, or the [`Layout::bytes_from`] of the mip)
    /// into linear rows: mip `mip` of array slice
    /// `slice` (3D: every depth slice of the mip, `slice` 0). Rows are
    /// `row_pitch` bytes apart, depth slices `depth_pitch`.
    pub fn detile(
        &self,
        tiled: &[u8],
        mip_level: u32,
        slice: u32,
        linear: &mut [u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk::<true>(tiled, linear, mip_level, slice, row_pitch, depth_pitch)
    }

    /// The reverse of [`Layout::detile`]: linear rows into tiled memory.
    pub fn tile(
        &self,
        tiled: &mut [u8],
        mip_level: u32,
        slice: u32,
        linear: &[u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk::<false>(linear, tiled, mip_level, slice, row_pitch, depth_pitch)
    }

    /// Copies contiguous runs in one direction between the two layouts.
    #[allow(clippy::too_many_arguments)]
    fn walk<const DETILE: bool>(
        &self,
        source: &[u8],
        target: &mut [u8],
        mip_level: u32,
        slice: u32,
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        let ok_or_result = self.mips.get(mip_level as usize).ok_or(Error::Invalid)?;
        let depth = ok_or_result.depth;
        let first = if self.desc.dimension == Dimension::Tex3d {
            if slice != 0 {
                return Err(Error::Invalid);
            }
            0
        } else {
            slice
        };
        if first >= self.slices {
            return Err(Error::Invalid);
        }
        if !self.addressable() {
            return Err(Error::Unsupported);
        }
        let n = self.desc.element_bytes as usize;
        let raw_bytes = ok_or_result.width as usize * n;
        let slice_length = (ok_or_result.height as usize - 1)
            .checked_mul(row_pitch)
            .and_then(|displacement| displacement.checked_add(raw_bytes))
            .ok_or(Error::TooSmall)?;
        if row_pitch < raw_bytes || (depth > 1 && depth_pitch < slice_length) {
            return Err(Error::TooSmall);
        }
        let need = (depth as usize - 1)
            .checked_mul(depth_pitch)
            .and_then(|displacement| displacement.checked_add(slice_length))
            .ok_or(Error::TooSmall)?;
        let (tiled_length, linear_length) = if DETILE {
            (source.len(), target.len())
        } else {
            (target.len(), source.len())
        };
        if tiled_length < self.bytes_from(mip_level) as usize || linear_length < need {
            return Err(Error::TooSmall);
        }
        if self.desc.swizzle == Swizzle::LINEAR {
            for index in 0..depth {
                let (s, _) = self.split(first + index);
                let base = u64::from(s) * self.slice_size + ok_or_result.offset;
                for this_index in 0..ok_or_result.height {
                    let linear_row = index as usize * depth_pitch + this_index as usize * row_pitch;
                    let tiled_row = (base
                        + u64::from(this_index) * u64::from(ok_or_result.pitch) * n as u64)
                        as usize;
                    copy_run::<DETILE>(source, target, tiled_row, linear_row, raw_bytes);
                }
            }
            return Ok(());
        }

        let table = self.table.ok_or(Error::Unsupported)?.0;
        let block_log2 = self.alignment.trailing_zeros();
        let block_bytes = self.alignment as usize;

        if let Some(tail) = ok_or_result.tail {
            // Mip tails lie inside a single block of `block_bytes` at a
            // `(tx, ty, tz)` origin aligned to `table.run_elems` and strip rows.
            let [tx, type_id, tz] = [tail.x as usize, tail.y as usize, tail.z as usize];
            for index in 0..depth {
                let (s, nested) = self.split(first + index);
                let base = (u64::from(s) * self.slice_size + ok_or_result.offset) as usize;
                let z_off = table.axes[2][tz + nested as usize] as usize;
                let block = BlockCopy {
                    block_start: base,
                    block_bytes,
                    lin_base: index as usize * depth_pitch,
                    row_pitch,
                    elem_bytes: n,
                    z_off,
                    table,
                };
                copy_block::<DETILE>(
                    source,
                    target,
                    &block,
                    tx,
                    type_id,
                    ok_or_result.width as usize,
                    ok_or_result.height as usize,
                    block_log2,
                );
            }
            return Ok(());
        }

        // Process one macro-tile at a time so each block stays hot in L1/L2
        // cache, bounds are checked once per block, and adjacent rows sharing
        // a 64-byte cache line are copied together in a single pass.
        let bw = self.block[0] as usize;
        let bh = self.block[1] as usize;
        let blocks_per_row = (ok_or_result.pitch >> self.block_log2[0]) as usize;
        let tile_rows = (ok_or_result.height as usize).div_ceil(bh);
        let tile_columns = (ok_or_result.width as usize).div_ceil(bw);

        // One row of macro-tiles (`by`) of slice `z`, into or out of `dst`,
        // whose first byte is linear offset `dst_at` (0: all of it).
        let tile_row = |source: &[u8], target: &mut [u8], target_at: usize, z: u32, by: usize| {
            let (s, nested) = self.split(first + z);
            let base = (u64::from(s) * self.slice_size + ok_or_result.offset) as usize;
            let z_off = table.axes[2][nested as usize] as usize;
            let linear_z = z as usize * depth_pitch;
            let y0 = by * bh;
            let tile_h = (ok_or_result.height as usize - y0).min(bh);
            let tile_row_base = base + ((by * blocks_per_row) << block_log2);
            for index in 0..tile_columns {
                let x0 = index * bw;
                let tile_w = (ok_or_result.width as usize - x0).min(bw);
                let block_start = tile_row_base + (index << block_log2);
                let lin_base = linear_z + y0 * row_pitch + x0 * n - target_at;
                let block = BlockCopy {
                    block_start,
                    block_bytes,
                    lin_base,
                    row_pitch,
                    elem_bytes: n,
                    z_off,
                    table,
                };
                copy_block::<DETILE>(source, target, &block, 0, 0, tile_w, tile_h, block_log2);
            }
        };

        // A large detile (a 2K/4K mip 0, or a 3D mip of many slices; 8 MiB
        // or more) is split into up to 4 bands of macro-tile rows across all
        // its slices: each band writes its own rows of the linear copy. The
        // caller runs one band and helper threads the others, as many as
        // the process-wide budget has free ([`Helpers`]). Smaller ones, and
        // tiling (which writes the tiled copy, where bands interleave), run
        // inline: at 1-4 MiB (2K R8, 1K BC7 4KB_S) starting the threads
        // cost more than the copy.
        const PARALLEL_MIN_BYTES: usize = 8 << 20;
        let units = depth as usize * tile_rows;
        let unit_at = |u: usize| (u / tile_rows) * depth_pitch + (u % tile_rows) * bh * row_pitch;
        let total = depth as usize * ok_or_result.height as usize * raw_bytes;
        // Bands split the linear rows in order: they must not overlap, which
        // a depth pitch shorter than a slice's rows would make them.
        let ordered =
            depth == 1 || depth_pitch >= (ok_or_result.height as usize - 1) * row_pitch + raw_bytes;
        let desired = if DETILE && ordered && units >= 8 && total >= PARALLEL_MIN_BYTES {
            thread::available_parallelism()
                .map_or(1, |value| value.get())
                .min(4)
                .min(total / (2 << 20))
                .min(units)
        } else {
            1
        };
        let helpers = Helpers::take(&DETILE_HELPERS_BUSY, desired.saturating_sub(1));
        let workers = 1 + helpers.0;
        if workers <= 1 {
            for index in 0..units {
                tile_row(
                    source,
                    target,
                    0,
                    (index / tile_rows) as u32,
                    index % tile_rows,
                );
            }
            return Ok(());
        }
        let per_band = units.div_ceil(workers);
        let finish = need;
        let mut remainder = &mut target[..finish];
        let mut location = 0usize;
        let mut u0 = 0usize;
        let mut pieces = Vec::with_capacity(workers);
        while u0 < units {
            let u1 = (u0 + per_band).min(units);
            let band_end = if u1 < units { unit_at(u1) } else { finish };
            let (band, tail) = mem::take(&mut remainder).split_at_mut(band_end - location);
            remainder = tail;
            pieces.push(std::sync::Mutex::new(Some((band, location, u0, u1))));
            location = band_end;
            u0 = u1;
        }
        bands::run(pieces.len(), &|i| {
            let claimed = pieces[i]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some((band, band_start, u0, u1)) = claimed {
                for index in u0..u1 {
                    tile_row(
                        source,
                        band,
                        band_start,
                        (index / tile_rows) as u32,
                        index % tile_rows,
                    );
                }
            }
        });
        drop(helpers);
        Ok(())
    }
}

/// Helper threads that all detiles in the process may run at once.
const DETILE_HELPERS: usize = 3;

/// How many of [`DETILE_HELPERS`] are running now.
static DETILE_HELPERS_BUSY: AtomicUsize = AtomicUsize::new(0);

/// Helper threads one detile holds from a budget, given back on drop.
struct Helpers<'a>(usize, &'a AtomicUsize);

impl<'a> Helpers<'a> {
    /// Up to `want` helpers, as many as are free now (none if none are):
    /// a detile that finds the budget spent runs its bands inline.
    fn take(busy: &'a AtomicUsize, expected: usize) -> Self {
        let mut current_time = busy.load(Ordering::Relaxed);
        loop {
            let n = expected.min(DETILE_HELPERS.saturating_sub(current_time));
            if n == 0 {
                return Helpers(0, busy);
            }
            match busy.compare_exchange_weak(
                current_time,
                current_time + n,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Helpers(n, busy),
                Err(visited) => current_time = visited,
            }
        }
    }
}

impl Drop for Helpers<'_> {
    fn drop(&mut self) {
        if self.0 > 0 {
            self.1.fetch_sub(self.0, Ordering::AcqRel);
        }
    }
}

mod bands {
    use std::any::Any;
    use std::collections::VecDeque;
    use std::mem;
    use std::panic;
    use std::panic::AssertUnwindSafe;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
    use std::thread;
    use std::thread::Builder;
    use std::thread::Thread;

    use super::DETILE_HELPERS;

    type Work<'a> = dyn Fn(usize) + Sync + 'a;

    struct Job {
        next: AtomicUsize,
        count: usize,
        done: AtomicUsize,
        panics: Mutex<Vec<Box<dyn Any + Send>>>,
        caller: Thread,
        work: *const Work<'static>,
    }

    // SAFETY: `work` is `Sync` and is only called for a claimed band, while its caller waits in
    // `run` for every claimed band to be done.
    unsafe impl Send for Job {}
    // SAFETY: as above.
    unsafe impl Sync for Job {}

    impl Job {
        fn claim(&self) -> Option<usize> {
            self.next
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    (n < self.count).then_some(n + 1)
                })
                .ok()
        }

        fn run_claimed(&self) {
            while let Some(i) = self.claim() {
                // SAFETY: band `i` is claimed and not yet done, so `run` has not returned.
                let workload = unsafe { &*self.work };
                if let Err(payload) = panic::catch_unwind(AssertUnwindSafe(|| workload(i))) {
                    self.panics
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(payload);
                }
                self.done.fetch_add(1, Ordering::Release);
                self.caller.unpark();
            }
        }
    }

    struct Queue {
        jobs: Mutex<VecDeque<Arc<Job>>>,
        ready: Condvar,
    }

    fn queue() -> Option<&'static Queue> {
        static QUEUE: OnceLock<Option<&'static Queue>> = OnceLock::new();
        *QUEUE.get_or_init(|| {
            let queue: &'static Queue = Box::leak(Box::new(Queue {
                jobs: Mutex::new(VecDeque::new()),
                ready: Condvar::new(),
            }));
            let started = (0..DETILE_HELPERS)
                .filter(|index| {
                    Builder::new()
                        .name(format!("velo-detile-band-{index}"))
                        .spawn(move || serve(queue))
                        .is_ok()
                })
                .count();
            (started > 0).then_some(queue)
        })
    }

    fn serve(queue: &'static Queue) {
        below_normal();
        loop {
            let task = {
                let mut tasks = queue.jobs.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if let Some(task) = tasks.pop_front() {
                        break task;
                    }
                    tasks = queue
                        .ready
                        .wait(tasks)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            task.run_claimed();
        }
    }

    #[cfg(windows)]
    fn below_normal() {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        }
        const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
        // SAFETY: the calling thread's pseudo handle, and a valid priority.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }

    #[cfg(not(windows))]
    fn below_normal() {}

    pub(super) fn run(total: usize, workload: &Work<'_>) {
        if total <= 1 {
            (0..total).for_each(workload);
            return;
        }
        // SAFETY: only the lifetime is erased; `run` returns only once every claimed band is done,
        // and no band can be claimed after that.
        let workload: &'static Work<'static> =
            unsafe { mem::transmute::<&Work<'_>, &'static Work<'static>>(workload) };
        let task = Arc::new(Job {
            next: AtomicUsize::new(0),
            count: total,
            done: AtomicUsize::new(0),
            panics: Mutex::new(Vec::new()),
            caller: thread::current(),
            work: workload,
        });
        if let Some(queue) = queue() {
            let mut tasks = queue.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            for _ in 1..total.min(DETILE_HELPERS + 1) {
                tasks.push_back(task.clone());
            }
            drop(tasks);
            queue.ready.notify_all();
        }
        task.run_claimed();
        while task.done.load(Ordering::Acquire) < total {
            thread::park();
        }
        let mut panics =
            mem::take(&mut *task.panics.lock().unwrap_or_else(PoisonError::into_inner));
        if !panics.is_empty() {
            let first = panics.swap_remove(0);
            panics.into_iter().for_each(mem::forget);
            panic::resume_unwind(first);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn every_band_runs_once_on_the_pool_or_the_caller() {
            for total in [0, 1, 2, 3, 4, 9] {
                let mut output = vec![0u32; total];
                let slots: Vec<_> = output
                    .iter_mut()
                    .map(|this_output| Mutex::new(Some(this_output)))
                    .collect();
                let names = Mutex::new(Vec::new());
                run(total, &|i| {
                    let slot = slots[i].lock().unwrap().take().expect("one run per band");
                    *slot += i as u32 + 1;
                    names
                        .lock()
                        .unwrap()
                        .push(std::thread::current().name().map(str::to_owned));
                });
                drop(slots);
                assert_eq!(output, (1..=total as u32).collect::<Vec<_>>());
                assert_eq!(names.lock().unwrap().len(), total);
            }
        }

        #[test]
        fn bands_from_many_callers_all_finish() {
            std::thread::scope(|s| {
                for _ in 0..6 {
                    s.spawn(|| {
                        for _ in 0..200 {
                            let hits = AtomicUsize::new(0);
                            run(4, &|_| {
                                hits.fetch_add(1, Ordering::Relaxed);
                            });
                            assert_eq!(hits.load(Ordering::Relaxed), 4);
                        }
                    });
                }
            });
        }

        #[test]
        fn a_panicking_band_is_joined_then_raised() {
            let finished = AtomicUsize::new(0);
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(4, &|i| {
                    if i == 1 {
                        panic!("band");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    finished.fetch_add(1, Ordering::SeqCst);
                })
            }));
            assert!(caught.is_err());
            assert_eq!(finished.load(Ordering::SeqCst), 3);
        }

        struct LoudDrop;

        impl Drop for LoudDrop {
            fn drop(&mut self) {
                panic!("payload drop");
            }
        }

        #[test]
        fn a_payload_that_panics_when_dropped_still_joins_every_band() {
            for on_pool in [false, true] {
                let finished = AtomicUsize::new(0);
                let fired = std::sync::atomic::AtomicBool::new(false);
                let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(8, &|_| {
                        let pooled = std::thread::current()
                            .name()
                            .is_some_and(|value| value.starts_with("velo-detile-band"));
                        if pooled == on_pool && !fired.swap(true, Ordering::SeqCst) {
                            std::panic::panic_any(LoudDrop);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        finished.fetch_add(1, Ordering::SeqCst);
                    })
                }));
                assert!(fired.load(Ordering::SeqCst), "on_pool {on_pool}");
                let payload = caught.expect_err("the band's panic is raised on the caller");
                assert!(payload.is::<LoudDrop>());
                std::mem::forget(payload);
                assert_eq!(finished.load(Ordering::SeqCst), 7);
            }
        }
    }
}

struct BlockCopy<'a> {
    block_start: usize,
    block_bytes: usize,
    lin_base: usize,
    row_pitch: usize,
    elem_bytes: usize,
    z_off: usize,
    table: &'a SwizzleTable,
}

fn copy_run<const DETILE: bool>(
    source: &[u8],
    target: &mut [u8],
    tiled: usize,
    linear: usize,
    length: usize,
) {
    let (origin, destination) = if DETILE {
        (tiled, linear)
    } else {
        (linear, tiled)
    };
    target[destination..][..length].copy_from_slice(&source[origin..][..length]);
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn copy_block<const DETILE: bool>(
    source: &[u8],
    target: &mut [u8],
    block: &BlockCopy<'_>,
    tx: usize,
    type_id: usize,
    tile_w: usize,
    tile_h: usize,
    block_log2: u32,
) {
    let table = block.table;
    assert!(
        tx.is_multiple_of(table.run_elems),
        "tail x ({tx}) must align to run_elems ({})",
        table.run_elems
    );
    let column_start = tx / table.run_elems;
    let full_columns = tile_w / table.run_elems;
    let rem_start = full_columns * table.run_elems;
    let mut ly = 0usize;

    if full_columns > 0 {
        let column_end = column_start + full_columns;
        assert!(
            column_end <= table.col_runs.len(),
            "tile columns [{column_start}..{column_end}) exceed col_runs ({})",
            table.col_runs.len()
        );
        let strip_ok = match table.strip {
            StripKind::Rows4x16 => {
                tile_h >= 4 && type_id.is_multiple_of(4) && block.z_off.is_multiple_of(64)
            }
            StripKind::Rows2x32 => {
                tile_h >= 2 && type_id.is_multiple_of(2) && block.z_off.is_multiple_of(64)
            }
            StripKind::Rows2x16 => {
                tile_h >= 2 && type_id.is_multiple_of(2) && block.z_off.is_multiple_of(32)
            }
            StripKind::SingleRow => false,
        };
        if strip_ok {
            assert!(
                column_end <= table.col_strips.len(),
                "tile columns [{column_start}..{column_end}) exceed col_strips ({})",
                table.col_strips.len()
            );
            let column_strips = &table.col_strips[column_start..column_end];
            ly = match block_log2 {
                16 => copy_strips::<1024, 2048, DETILE>(
                    source,
                    target,
                    block,
                    type_id,
                    tile_h,
                    column_strips,
                ),
                12 => copy_strips::<64, 128, DETILE>(
                    source,
                    target,
                    block,
                    type_id,
                    tile_h,
                    column_strips,
                ),
                8 => copy_strips::<4, 8, DETILE>(
                    source,
                    target,
                    block,
                    type_id,
                    tile_h,
                    column_strips,
                ),
                _ => 0,
            };
        }

        // Remaining rows (bottom edge or SingleRow patterns) in `run_bytes` chunks.
        let column_runs = &table.col_runs[column_start..column_end];
        let row_bytes = full_columns * table.run_bytes;
        while ly < tile_h {
            let yz = (table.axes[1][type_id + ly] as usize) | block.z_off;
            let lin_row = block.lin_base + ly * block.row_pitch;
            match table.run_bytes {
                32 => copy_row_runs::<32, DETILE>(
                    source,
                    target,
                    block,
                    column_runs,
                    yz >> 5,
                    lin_row,
                    row_bytes,
                ),
                16 => copy_row_runs::<16, DETILE>(
                    source,
                    target,
                    block,
                    column_runs,
                    yz >> 4,
                    lin_row,
                    row_bytes,
                ),
                8 => copy_row_runs::<8, DETILE>(
                    source,
                    target,
                    block,
                    column_runs,
                    yz >> 3,
                    lin_row,
                    row_bytes,
                ),
                4 => copy_row_runs::<4, DETILE>(
                    source,
                    target,
                    block,
                    column_runs,
                    yz >> 2,
                    lin_row,
                    row_bytes,
                ),
                // `swizzle_tables_select_coalesced_strips_for_all_thin_patterns`
                // checks every table a layout can select.
                another => unreachable!("run_bytes {another} is not 4, 8, 16 or 32"),
            }
            ly += 1;
        }
    }

    // Trailing partial-run elements lie inside one contiguous aligned `run_elems` slice.
    if rem_start < tile_w {
        let x_off = table.axes[0][tx + rem_start] as usize;
        let rem_lin = block.lin_base + rem_start * block.elem_bytes;
        let rem_bytes = (tile_w - rem_start) * block.elem_bytes;
        match rem_bytes {
            1 => {
                copy_rem_fixed::<1, DETILE>(source, target, block, type_id, tile_h, x_off, rem_lin)
            }
            2 => {
                copy_rem_fixed::<2, DETILE>(source, target, block, type_id, tile_h, x_off, rem_lin)
            }
            4 => {
                copy_rem_fixed::<4, DETILE>(source, target, block, type_id, tile_h, x_off, rem_lin)
            }
            8 => {
                copy_rem_fixed::<8, DETILE>(source, target, block, type_id, tile_h, x_off, rem_lin)
            }
            _ => {
                for index in 0..tile_h {
                    let yz = (table.axes[1][type_id + index] as usize) | block.z_off;
                    copy_run::<DETILE>(
                        source,
                        target,
                        block.block_start + (x_off | yz),
                        rem_lin + index * block.row_pitch,
                        rem_bytes,
                    );
                }
            }
        }
    }
}

#[inline(always)]
fn copy_rem_fixed<const N: usize, const DETILE: bool>(
    source: &[u8],
    target: &mut [u8],
    block: &BlockCopy<'_>,
    type_id: usize,
    tile_h: usize,
    x_off: usize,
    rem_lin: usize,
) {
    let shift = N.trailing_zeros();
    let x_chunk = (x_off | block.z_off) >> shift;
    let block_end = block.block_start + block.block_bytes;
    let ys = &block.table.axes[1][type_id..type_id + tile_h];
    if DETILE {
        let tiled = source[block.block_start..block_end].as_chunks::<N>().0;
        let bit_mask = tiled.len() - 1;
        for (index, &y_off) in ys.iter().enumerate() {
            let idx = x_chunk | ((y_off as usize) >> shift);
            debug_assert!(idx < tiled.len());
            let table_row = rem_lin + index * block.row_pitch;
            target[table_row..table_row + N].copy_from_slice(&tiled[idx & bit_mask]);
        }
    } else {
        let tiled = target[block.block_start..block_end].as_chunks_mut::<N>().0;
        let bit_mask = tiled.len() - 1;
        for (index, &y_off) in ys.iter().enumerate() {
            let idx = x_chunk | ((y_off as usize) >> shift);
            debug_assert!(idx < tiled.len());
            let table_row = rem_lin + index * block.row_pitch;
            tiled[idx & bit_mask].copy_from_slice(&source[table_row..table_row + N]);
        }
    }
}

#[inline(always)]
fn copy_strips<const LINES64: usize, const CHUNKS32: usize, const DETILE: bool>(
    source: &[u8],
    target: &mut [u8],
    block: &BlockCopy<'_>,
    type_id: usize,
    tile_h: usize,
    column_strips: &[u16],
) -> usize {
    let table = block.table;
    let block_end = block.block_start + block.block_bytes;
    let mut ly = 0;
    match table.strip {
        StripKind::Rows4x16 => {
            let finish = tile_h & !3;
            if DETILE {
                let tile64 = source[block.block_start..block_end].as_chunks::<64>().0;
                while ly < finish {
                    let y_line = ((table.axes[1][type_id + ly] as usize) | block.z_off) >> 6;
                    detile_strip_4x16::<LINES64>(
                        tile64,
                        column_strips,
                        y_line,
                        &mut target[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 4;
                }
            } else {
                let tile64 = target[block.block_start..block_end].as_chunks_mut::<64>().0;
                while ly < finish {
                    let y_line = ((table.axes[1][type_id + ly] as usize) | block.z_off) >> 6;
                    tile_strip_4x16::<LINES64>(
                        tile64,
                        column_strips,
                        y_line,
                        &source[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 4;
                }
            }
        }
        StripKind::Rows2x32 => {
            let finish = tile_h & !1;
            if DETILE {
                let tile64 = source[block.block_start..block_end].as_chunks::<64>().0;
                while ly < finish {
                    let y_line = ((table.axes[1][type_id + ly] as usize) | block.z_off) >> 6;
                    detile_strip_2::<64, 32, LINES64>(
                        tile64,
                        column_strips,
                        y_line,
                        &mut target[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            } else {
                let tile64 = target[block.block_start..block_end].as_chunks_mut::<64>().0;
                while ly < finish {
                    let y_line = ((table.axes[1][type_id + ly] as usize) | block.z_off) >> 6;
                    tile_strip_2::<64, 32, LINES64>(
                        tile64,
                        column_strips,
                        y_line,
                        &source[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            }
        }
        StripKind::Rows2x16 => {
            let finish = tile_h & !1;
            if DETILE {
                let tile32 = source[block.block_start..block_end].as_chunks::<32>().0;
                while ly < finish {
                    let y_chunk = ((table.axes[1][type_id + ly] as usize) | block.z_off) >> 5;
                    detile_strip_2::<32, 16, CHUNKS32>(
                        tile32,
                        column_strips,
                        y_chunk,
                        &mut target[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            } else {
                let tile32 = target[block.block_start..block_end].as_chunks_mut::<32>().0;
                while ly < finish {
                    let y_chunk = ((table.axes[1][type_id + ly] as usize) | block.z_off) >> 5;
                    tile_strip_2::<32, 16, CHUNKS32>(
                        tile32,
                        column_strips,
                        y_chunk,
                        &source[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            }
        }
        StripKind::SingleRow => {}
    }
    ly
}

#[inline(always)]
fn detile_strip_4x16<const BLOCK_LINES: usize>(
    tile64: &[[u8; 64]],
    column_strips: &[u16],
    y_line: usize,
    target: &mut [u8],
    row_pitch: usize,
) {
    let bit_mask = BLOCK_LINES - 1;
    let column_strip_count = column_strips.len();
    let strip_bytes = column_strip_count * 16;
    let (row0, remainder) = target.split_at_mut(row_pitch);
    let (row1, remainder) = remainder.split_at_mut(row_pitch);
    let (row2, row3) = remainder.split_at_mut(row_pitch);
    let d0 = row0[..strip_bytes].as_chunks_mut::<16>().0;
    let d1 = row1[..strip_bytes].as_chunks_mut::<16>().0;
    let d2 = row2[..strip_bytes].as_chunks_mut::<16>().0;
    let d3 = row3[..strip_bytes].as_chunks_mut::<16>().0;
    assert!(tile64.len() == BLOCK_LINES);
    assert!(
        d0.len() == column_strip_count
            && d1.len() == column_strip_count
            && d2.len() == column_strip_count
            && d3.len() == column_strip_count
    );
    for index in 0..column_strip_count {
        let idx = y_line | usize::from(column_strips[index]);
        debug_assert!(idx < BLOCK_LINES);
        let chunks = tile64[idx & bit_mask].as_chunks::<16>().0;
        d0[index] = chunks[0];
        d1[index] = chunks[1];
        d2[index] = chunks[2];
        d3[index] = chunks[3];
    }
}

#[inline(always)]
fn tile_strip_4x16<const BLOCK_LINES: usize>(
    tile64: &mut [[u8; 64]],
    column_strips: &[u16],
    y_line: usize,
    source: &[u8],
    row_pitch: usize,
) {
    let bit_mask = BLOCK_LINES - 1;
    let column_strip_count = column_strips.len();
    let strip_bytes = column_strip_count * 16;
    let s0 = source[..strip_bytes].as_chunks::<16>().0;
    let s1 = source[row_pitch..][..strip_bytes].as_chunks::<16>().0;
    let s2 = source[2 * row_pitch..][..strip_bytes].as_chunks::<16>().0;
    let s3 = source[3 * row_pitch..][..strip_bytes].as_chunks::<16>().0;
    assert!(tile64.len() == BLOCK_LINES);
    assert!(
        s0.len() == column_strip_count
            && s1.len() == column_strip_count
            && s2.len() == column_strip_count
            && s3.len() == column_strip_count
    );
    for index in 0..column_strip_count {
        let idx = y_line | usize::from(column_strips[index]);
        debug_assert!(idx < BLOCK_LINES);
        let chunks = tile64[idx & bit_mask].as_chunks_mut::<16>().0;
        chunks[0] = s0[index];
        chunks[1] = s1[index];
        chunks[2] = s2[index];
        chunks[3] = s3[index];
    }
}

#[inline(always)]
fn detile_strip_2<const STRIP: usize, const RUN: usize, const BLOCK_CHUNKS: usize>(
    tile: &[[u8; STRIP]],
    column_strips: &[u16],
    y_chunk: usize,
    target: &mut [u8],
    row_pitch: usize,
) {
    let bit_mask = BLOCK_CHUNKS - 1;
    let column_strip_count = column_strips.len();
    let strip_bytes = column_strip_count * RUN;
    let (row0, row1) = target.split_at_mut(row_pitch);
    let d0 = row0[..strip_bytes].as_chunks_mut::<RUN>().0;
    let d1 = row1[..strip_bytes].as_chunks_mut::<RUN>().0;
    assert!(
        tile.len() == BLOCK_CHUNKS
            && d0.len() == column_strip_count
            && d1.len() == column_strip_count
    );
    for index in 0..column_strip_count {
        let idx = y_chunk | usize::from(column_strips[index]);
        debug_assert!(idx < BLOCK_CHUNKS);
        let chunks = tile[idx & bit_mask].as_chunks::<RUN>().0;
        d0[index] = chunks[0];
        d1[index] = chunks[1];
    }
}

#[inline(always)]
fn tile_strip_2<const STRIP: usize, const RUN: usize, const BLOCK_CHUNKS: usize>(
    tile: &mut [[u8; STRIP]],
    column_strips: &[u16],
    y_chunk: usize,
    source: &[u8],
    row_pitch: usize,
) {
    let bit_mask = BLOCK_CHUNKS - 1;
    let column_strip_count = column_strips.len();
    let strip_bytes = column_strip_count * RUN;
    let s0 = source[..strip_bytes].as_chunks::<RUN>().0;
    let s1 = source[row_pitch..][..strip_bytes].as_chunks::<RUN>().0;
    assert!(
        tile.len() == BLOCK_CHUNKS
            && s0.len() == column_strip_count
            && s1.len() == column_strip_count
    );
    for index in 0..column_strip_count {
        let idx = y_chunk | usize::from(column_strips[index]);
        debug_assert!(idx < BLOCK_CHUNKS);
        let chunks = tile[idx & bit_mask].as_chunks_mut::<RUN>().0;
        chunks[0] = s0[index];
        chunks[1] = s1[index];
    }
}

#[inline]
fn copy_row_runs<const N: usize, const DETILE: bool>(
    source: &[u8],
    target: &mut [u8],
    block: &BlockCopy<'_>,
    column_runs: &[u16],
    yz_run: usize,
    lin_row: usize,
    row_bytes: usize,
) {
    let block_end = block.block_start + block.block_bytes;
    if DETILE {
        let tiled = source[block.block_start..block_end].as_chunks::<N>().0;
        let bit_mask = tiled.len() - 1;
        let linear = target[lin_row..][..row_bytes].as_chunks_mut::<N>().0;
        for (output, &column) in linear.iter_mut().zip(column_runs) {
            let index = yz_run | usize::from(column);
            debug_assert!(index < tiled.len());
            *output = tiled[index & bit_mask];
        }
    } else {
        let tiled = target[block.block_start..block_end].as_chunks_mut::<N>().0;
        let bit_mask = tiled.len() - 1;
        let linear = source[lin_row..][..row_bytes].as_chunks::<N>().0;
        for (input, &column) in linear.iter().zip(column_runs) {
            let index = yz_run | usize::from(column);
            debug_assert!(index < tiled.len());
            tiled[index & bit_mask] = *input;
        }
    }
}

/// What a DXGI format stores per element: bytes, texels per element side
/// (4 for block compression), and whether its stencil is a second plane
/// (the GPU keeps depth and stencil apart).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub bytes: u32,
    pub block: u32,
    pub stencil: bool,
}

/// By DXGI format number. `None` for 96-bit, 1-bit, packed 4:2:2 and video
/// formats.
///
/// shortcut: those formats have no layout here; add them when a title uses
/// one.
pub fn format(dxgi: u32) -> Option<Format> {
    let (raw_bytes, block, stencil) = match dxgi {
        1..=4 => (16, 1, false),
        9..=18 => (8, 1, false),
        19..=22 | 44..=47 => (4, 1, true),
        23..=43 | 67 | 87..=93 | 116 | 117 => (4, 1, false),
        48..=59 | 85 | 86 | 115 => (2, 1, false),
        118..=120 => (2, 1, true),
        60..=65 => (1, 1, false),
        70..=72 | 79..=81 => (8, 4, false),
        73..=78 | 82..=84 | 94..=99 => (16, 4, false),
        _ => return None,
    };
    Some(Format {
        bytes: raw_bytes,
        block,
        stencil,
    })
}

/// A texture as the console allocates it: a D3D12-style description with
/// a swizzle mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureDesc {
    pub dimension: Dimension,
    /// In texels.
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture, else the array size.
    pub depth_or_array: u32,
    /// 0: the full chain.
    pub mips: u32,
    /// DXGI format number.
    pub format: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    /// From the start of the texture.
    pub offset: u64,
    pub stencil: bool,
    pub layout: Layout,
}

/// Every data plane of a texture (depth, then stencil), placed one after
/// the other.
///
/// shortcut: no compression metadata planes (HTILE, CMASK, FMASK, DCC);
/// the console adds them to render targets and depth buffers unless the
/// description denies them, so those are smaller here than on the console.
/// The host GPU renders them, so nothing reads that memory; add the planes
/// if a title sizes a pool from console sizes and runs out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Texture {
    pub planes: Vec<Plane>,
    pub size: u64,
    pub alignment: u64,
}

impl Texture {
    pub fn new(descriptor: &TextureDesc) -> Result<Texture, Error> {
        let ok_or_result = format(descriptor.format).ok_or(Error::Invalid)?;
        let depth3d = if descriptor.dimension == Dimension::Tex3d {
            descriptor.depth_or_array
        } else {
            1
        };
        let mips = match descriptor.mips {
            0 => {
                32 - descriptor
                    .width
                    .max(descriptor.height)
                    .max(depth3d)
                    .max(1)
                    .leading_zeros()
            }
            this_mips => this_mips,
        };
        let plane = |raw_bytes| Desc {
            dimension: descriptor.dimension,
            width: descriptor.width,
            height: descriptor.height,
            depth: descriptor.depth_or_array,
            mips,
            element_bytes: raw_bytes,
            block: ok_or_result.block,
            samples: descriptor.samples.max(1),
            swizzle: descriptor.swizzle,
        };
        let mut planes = vec![Plane {
            offset: 0,
            stencil: false,
            layout: Layout::new(&plane(ok_or_result.bytes))?,
        }];
        if ok_or_result.stencil {
            let layout = Layout::new(&plane(1))?;
            let displacement = planes[0].layout.size.next_multiple_of(layout.alignment);
            planes.push(Plane {
                offset: displacement,
                stencil: true,
                layout,
            });
        }
        let latest = &planes[planes.len() - 1];
        let size = latest.offset + latest.layout.size;
        let alignment = planes
            .iter()
            .map(|this_plane| this_plane.layout.alignment)
            .max()
            .unwrap_or(1);
        Ok(Texture {
            planes,
            size,
            alignment,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic;
    use std::panic::AssertUnwindSafe;

    #[test]
    fn volume_depth_pitch_must_cover_the_last_active_row() {
        let pixels = [1, 2, 0xcc, 0xcc, 3, 4, 5, 6, 0xcc, 0xcc, 7, 8];
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S] {
            let layout = Layout::new(&Desc {
                dimension: Dimension::Tex3d,
                depth: 2,
                width: 2,
                height: 2,
                mips: 2,
                element_bytes: 1,
                block: 1,
                samples: 1,
                swizzle,
            })
            .unwrap();
            let mut tiled = vec![0xaa; layout.size as usize];
            let mut back = [0xcc; 12];
            for pitch in [0, 5] {
                assert_eq!(
                    layout.tile(&mut tiled, 0, 0, &pixels, 4, pitch),
                    Err(Error::TooSmall)
                );
                assert!(tiled.iter().all(|&this_tiled| this_tiled == 0xaa));
                assert_eq!(
                    layout.detile(&tiled, 0, 0, &mut back, 4, pitch),
                    Err(Error::TooSmall)
                );
                assert_eq!(back, [0xcc; 12]);
            }
            // The next slice may start immediately after the last active pixel.
            layout.tile(&mut tiled, 0, 0, &pixels, 4, 6).unwrap();
            layout.detile(&tiled, 0, 0, &mut back, 4, 6).unwrap();
            assert_eq!(back, pixels);
            // Mip 1 has only one slice and needs no depth pitch.
            layout.tile(&mut tiled, 1, 0, &[42], 1, 0).unwrap();
            let mut mip_level = [0];
            layout.detile(&tiled, 1, 0, &mut mip_level, 1, 0).unwrap();
            assert_eq!(mip_level, [42]);
        }
    }

    #[test]
    fn thick_3d_mip_chain_shrinks_and_round_trips() {
        // 64KB SW_64KB_S (9), RGBA8 (4 BPE), 128x128x64 full mip chain.
        let texture = Texture::new(&TextureDesc {
            dimension: Dimension::Tex3d,
            width: 128,
            height: 128,
            depth_or_array: 64,
            mips: 0,
            format: 28,
            samples: 1,
            swizzle: Swizzle(9),
        })
        .unwrap();
        let this_layout = &texture.planes[0].layout;
        assert!(this_layout.thick);
        assert_eq!(this_layout.block, [32, 32, 16]);
        assert_eq!(this_layout.first_tail_mip, 3);
        assert_eq!(this_layout.mips[2].offset, 64 * 1024);
        assert_eq!(this_layout.mips[1].offset, 128 * 1024);
        assert_eq!(this_layout.mips[0].offset, 384 * 1024);
        assert_eq!(this_layout.slices, 4);
        assert_eq!(this_layout.slice_size, 1408 * 1024);
        assert_eq!(this_layout.size, 4 * 1408 * 1024);

        // Verify distinct offsets and valid tail base offset matching Layout::offset.
        let mut spans: Vec<(u64, u64)> = Vec::new();
        let mut tiled = vec![0u8; this_layout.size as usize];
        for mip_level in 0..this_layout.mips.len() as u32 {
            let this_mip = &this_layout.mips[mip_level as usize];
            if let Some(this_tail) = this_mip.tail {
                assert_eq!(
                    u64::from(this_tail.offset),
                    this_layout.offset(mip_level, 0, 0, 0).unwrap()
                );
            } else {
                let slab = u64::from(this_mip.pitch) * u64::from(this_mip.rows) * 16 * 4;
                for index in 0..u64::from(this_mip.depth_pitch / 16) {
                    let begin = index * this_layout.slice_size + this_mip.offset;
                    spans.push((begin, begin + slab));
                }
            }
            let row_pitch = this_mip.width as usize * 4;
            let depth_pitch = this_mip.height as usize * row_pitch;
            let linear_length = this_mip.depth as usize * depth_pitch;
            let source: Vec<u8> = (0..linear_length)
                .map(|index| ((index as u32 + mip_level * 17) & 0xff) as u8)
                .collect();
            this_layout
                .tile(&mut tiled, mip_level, 0, &source, row_pitch, depth_pitch)
                .unwrap();
            let mut roundtrip = vec![0u8; linear_length];
            this_layout
                .detile(&tiled, mip_level, 0, &mut roundtrip, row_pitch, depth_pitch)
                .unwrap();
            assert_eq!(roundtrip, source, "mip {mip_level} 3D round-trip mismatch");
        }
        spans.sort_by_key(|span| span.0);
        for pair in spans.windows(2) {
            assert!(
                pair[0].1 <= pair[1].0,
                "overlapping mips: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }
        assert!(
            spans
                .iter()
                .all(|&(begin, _)| begin >= this_layout.alignment)
        );
    }

    fn thick_rgba8(width: u32, height: u32, depth: u32, mips: u32) -> Layout {
        let texture = Texture::new(&TextureDesc {
            dimension: Dimension::Tex3d,
            width,
            height,
            depth_or_array: depth,
            mips,
            format: 28,
            samples: 1,
            swizzle: Swizzle(9),
        })
        .unwrap();
        let this_layout = texture.planes[0].layout.clone();
        assert!(this_layout.thick);
        assert_eq!(this_layout.block, [32, 32, 16]);
        this_layout
    }

    #[test]
    fn thick_3d_slabs_repeat_the_whole_chain_like_addrlib() {
        let thick_rgba8_result = thick_rgba8(64, 64, 32, 0);
        assert_eq!(thick_rgba8_result.first_tail_mip, 2);
        assert_eq!(thick_rgba8_result.slices, 2);
        assert_eq!(thick_rgba8_result.slice_size, 0x60000);
        assert_eq!(thick_rgba8_result.size, 0xC0000);
        assert_eq!(thick_rgba8_result.mips[1].offset, 0x10000);
        assert_eq!(thick_rgba8_result.mips[0].offset, 0x20000);
        assert_eq!(thick_rgba8_result.offset(0, 0, 0, 0).unwrap(), 0x20000);
        assert_eq!(thick_rgba8_result.offset(0, 0, 0, 16).unwrap(), 0x80000);
        assert_eq!(thick_rgba8_result.offset(1, 0, 0, 0).unwrap(), 0x10000);
        let tail = thick_rgba8_result.mips[2].tail.unwrap();
        assert_eq!(
            thick_rgba8_result.offset(2, 0, 0, 0).unwrap(),
            u64::from(tail.offset)
        );
    }

    #[test]
    fn thick_3d_partial_last_slab_takes_a_whole_slab() {
        let thick_rgba8_result = thick_rgba8(64, 64, 17, 0);
        assert_eq!(thick_rgba8_result.first_tail_mip, 2);
        assert_eq!(thick_rgba8_result.slices, 2);
        assert_eq!(thick_rgba8_result.slice_size, 0x60000);
        assert_eq!(thick_rgba8_result.size, 0xC0000);
        assert_eq!(thick_rgba8_result.mips[0].depth, 17);
        assert_eq!(thick_rgba8_result.offset(0, 0, 0, 16).unwrap(), 0x80000);
        assert_eq!(thick_rgba8_result.offset(0, 0, 0, 17), Err(Error::Invalid));
        let thick_rgba8_result = thick_rgba8(64, 64, 17, 1);
        assert_eq!(
            (
                thick_rgba8_result.slices,
                thick_rgba8_result.slice_size,
                thick_rgba8_result.size
            ),
            (2, 0x40000, 0x80000)
        );
        assert_eq!(thick_rgba8_result.offset(0, 0, 0, 16).unwrap(), 0x40000);
    }

    #[test]
    fn thick_3d_shallower_than_a_block_takes_one_slab() {
        let thick_rgba8_result = thick_rgba8(64, 64, 8, 0);
        assert_eq!(thick_rgba8_result.first_tail_mip, 2);
        assert_eq!(
            (
                thick_rgba8_result.slices,
                thick_rgba8_result.slice_size,
                thick_rgba8_result.size
            ),
            (1, 0x60000, 0x60000)
        );
        assert_eq!(thick_rgba8_result.mips[0].offset, 0x20000);
        let latest = thick_rgba8_result.offset(0, 0, 0, 7).unwrap();
        assert!((0x20000..0x30000).contains(&latest) && latest != 0x20000);
        assert_eq!(thick_rgba8_result.offset(0, 0, 0, 8), Err(Error::Invalid));
        let thick_rgba8_result = thick_rgba8(64, 64, 8, 1);
        assert_eq!(
            (
                thick_rgba8_result.slices,
                thick_rgba8_result.slice_size,
                thick_rgba8_result.size
            ),
            (1, 0x40000, 0x40000)
        );
    }

    #[test]
    fn thick_3d_deep_tail_repeats_in_every_slab() {
        let thick_rgba8_result = thick_rgba8(16, 16, 64, 0);
        assert_eq!(thick_rgba8_result.first_tail_mip, 0);
        assert_eq!(thick_rgba8_result.slices, 4);
        assert_eq!(thick_rgba8_result.slice_size, 0x10000);
        assert_eq!(thick_rgba8_result.size, 0x40000);
        let first = thick_rgba8_result.offset(0, 0, 0, 0).unwrap();
        assert!(first < 0x10000);
        for index in 1..4 {
            let slab = first + 0x10000 * u64::from(index);
            assert_eq!(
                thick_rgba8_result.offset(0, 0, 0, 16 * index).unwrap(),
                slab
            );
        }
    }

    #[test]
    fn thick_3d_copies_place_every_slab_where_offset_does() {
        verify_layout(
            desc(Dimension::Tex3d, [64, 64, 32], 3, 4, 1, Swizzle::SW_64KB_S),
            0,
        );
        verify_layout(
            desc(Dimension::Tex3d, [16, 16, 64], 5, 4, 1, Swizzle::SW_64KB_S),
            0,
        );
    }

    #[test]
    fn thick_3d_large_banded_detile_places_every_slab_where_offset_does() {
        let descriptor_result = desc(
            Dimension::Tex3d,
            [256, 256, 64],
            2,
            4,
            1,
            Swizzle::SW_64KB_S,
        );
        let layout = Layout::new(&descriptor_result).unwrap();
        assert!(layout.thick);
        assert_eq!(layout.slices, 4);
        assert!(layout.mips[0].offset != 0);
        let mip_level = &layout.mips[0];
        let row_pitch = mip_level.width as usize * 4;
        let depth_pitch = row_pitch * mip_level.height as usize;
        assert!(depth_pitch * mip_level.depth as usize >= 8 << 20);
        let mut tiled = vec![0u8; layout.size as usize];
        fill_pattern(&mut tiled, 0x0BAD_5EED);
        let mut linear = vec![0u8; depth_pitch * mip_level.depth as usize];
        layout
            .detile(&tiled, 0, 0, &mut linear, row_pitch, depth_pitch)
            .unwrap();
        for index in 0..mip_level.depth {
            for this_index in (0..mip_level.height).step_by(7) {
                for item in 0..mip_level.width {
                    let off = layout.offset(0, item, this_index, index).unwrap() as usize;
                    let lin = index as usize * depth_pitch
                        + this_index as usize * row_pitch
                        + item as usize * 4;
                    assert_eq!(
                        &linear[lin..lin + 4],
                        &tiled[off..off + 4],
                        "({item},{this_index},{index})"
                    );
                }
            }
        }
        let mut retiled = vec![0u8; layout.size as usize];
        layout
            .tile(&mut retiled, 0, 0, &linear, row_pitch, depth_pitch)
            .unwrap();
        let mut again = vec![0u8; linear.len()];
        layout
            .detile(&retiled, 0, 0, &mut again, row_pitch, depth_pitch)
            .unwrap();
        assert!(again == linear);
    }

    #[test]
    fn block_log2_matches_block_and_tile_detile_round_trips() {
        for (dim, swizzle, bpe, width, height, depth) in [
            (Dimension::Tex2d, Swizzle::LINEAR, 4, 37, 19, 1),
            (Dimension::Tex2d, Swizzle::SW_64KB_S, 4, 128, 64, 1),
            (Dimension::Tex2d, Swizzle::SW_64KB_D, 16, 64, 32, 1),
            (Dimension::Tex3d, Swizzle::SW_64KB_S, 4, 32, 16, 12),
        ] {
            let layout = Layout::new(&Desc {
                dimension: dim,
                width,
                height,
                depth,
                mips: 2,
                element_bytes: bpe,
                block: 1,
                samples: 1,
                swizzle,
            })
            .unwrap();
            for index in 0..3 {
                assert_eq!(1u32 << layout.block_log2[index], layout.block[index]);
            }
            let row_pitch = width as usize * bpe as usize;
            let depth_pitch = row_pitch * height as usize;
            let linear: Vec<u8> = (0..(depth_pitch * depth as usize))
                .map(|index| ((index * 31 + 7) & 0xff) as u8)
                .collect();
            let mut tiled = vec![0u8; layout.size as usize];
            layout
                .tile(&mut tiled, 0, 0, &linear, row_pitch, depth_pitch)
                .unwrap();
            let mut round = vec![0u8; linear.len()];
            layout
                .detile(&tiled, 0, 0, &mut round, row_pitch, depth_pitch)
                .unwrap();
            assert_eq!(round, linear);
        }
    }

    fn desc(
        dimension: Dimension,
        [width, height, depth]: [u32; 3],
        mips: u32,
        element_bytes: u32,
        block: u32,
        swizzle: Swizzle,
    ) -> Desc {
        Desc {
            dimension,
            width,
            height,
            depth,
            mips,
            element_bytes,
            block,
            samples: 1,
            swizzle,
        }
    }

    fn fill_pattern(buffer: &mut [u8], random_seed: u64) {
        let mut x = random_seed ^ 0x9e37_79b9_7f4a_7c15;
        for chunk in buffer.chunks_mut(8) {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            let raw_bytes = x.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
            chunk.copy_from_slice(&raw_bytes[..chunk.len()]);
        }
    }

    fn verify_layout(descriptor: Desc, extra_row_padding: usize) {
        let layout = Layout::new(&descriptor).expect("valid layout");
        assert!(layout.addressable());
        let mut tiled = vec![0u8; layout.size as usize];
        fill_pattern(&mut tiled, 0x1234_5678);
        let bpe = descriptor.element_bytes as usize;
        let slices = if descriptor.dimension == Dimension::Tex3d {
            1
        } else {
            layout.slices
        };

        for mip_level in 0..descriptor.mips {
            let this_mip = &layout.mips[mip_level as usize];
            let row_bytes = this_mip.width as usize * bpe;
            let row_pitch = (row_bytes + extra_row_padding).next_multiple_of(256);
            let depth_pitch = row_pitch * this_mip.height as usize;
            let linear_length = depth_pitch * this_mip.depth as usize;
            let mut linear = vec![0xAAu8; linear_length];

            for slice in 0..slices {
                linear.fill(0xAA);
                layout
                    .detile(
                        &tiled,
                        mip_level,
                        slice,
                        &mut linear,
                        row_pitch,
                        depth_pitch,
                    )
                    .unwrap();
                let mut retiled = vec![0x5Au8; layout.size as usize];
                layout
                    .tile(
                        &mut retiled,
                        mip_level,
                        slice,
                        &linear,
                        row_pitch,
                        depth_pitch,
                    )
                    .unwrap();

                for index in 0..this_mip.depth {
                    let z_argument = if descriptor.dimension == Dimension::Tex3d {
                        index
                    } else {
                        slice
                    };
                    for this_index in 0..this_mip.height {
                        for item in 0..this_mip.width {
                            let off = layout
                                .offset(mip_level, item, this_index, z_argument)
                                .unwrap() as usize;
                            let lin = index as usize * depth_pitch
                                + this_index as usize * row_pitch
                                + item as usize * bpe;
                            assert_eq!(
                                &linear[lin..lin + bpe],
                                &tiled[off..off + bpe],
                                "detile {descriptor:?} m={mip_level} ({item},{this_index},{index})"
                            );
                            assert_eq!(
                                &retiled[off..off + bpe],
                                &tiled[off..off + bpe],
                                "tile {descriptor:?} m={mip_level} ({item},{this_index},{index})"
                            );
                        }
                    }
                }

                // Also verify detile on a truncated buffer of exact `bytes_from(mip)` length.
                let minimum_bytes = layout.bytes_from(mip_level) as usize;
                if minimum_bytes < tiled.len() {
                    let mut linear_minimum = vec![0x55u8; linear_length];
                    layout
                        .detile(
                            &tiled[..minimum_bytes],
                            mip_level,
                            slice,
                            &mut linear_minimum,
                            row_pitch,
                            depth_pitch,
                        )
                        .unwrap();
                    for index in 0..this_mip.depth {
                        for this_index in 0..this_mip.height {
                            let table_row =
                                index as usize * depth_pitch + this_index as usize * row_pitch;
                            assert_eq!(
                                &linear_minimum[table_row..table_row + row_bytes],
                                &linear[table_row..table_row + row_bytes]
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn detile_and_tile_match_offset_across_2d_swizzles_sizes_and_mips() {
        let swizzles = [
            Swizzle::LINEAR,
            Swizzle::SW_256B_S,
            Swizzle::SW_256B_D,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
        ];
        // Power-of-two, odd, non-block-aligned, partial/multi macro-tiles, and mip tails.
        let shapes: &[(u32, u32, u32, u32)] = &[
            (1, 1, 1, 1),
            (3, 5, 1, 1),
            (13, 7, 1, 4),
            (65, 67, 1, 7),
            (128, 128, 2, 8),
            (260, 132, 1, 5),
        ];
        for swizzle in swizzles {
            for &bpe in &[1u32, 2, 4, 8, 16] {
                let block = if bpe >= 8 { 4 } else { 1 };
                for &(item, this_item, depth, mips) in shapes {
                    verify_layout(
                        desc(
                            Dimension::Tex2d,
                            [item * block, this_item * block, depth],
                            mips,
                            bpe,
                            block,
                            swizzle,
                        ),
                        0,
                    );
                }
            }
        }
    }

    #[test]
    fn detile_and_tile_match_offset_for_non_minimal_pitch_and_odd_blocks() {
        for swizzle in [
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
        ] {
            for &bpe in &[1u32, 2, 4, 8, 16] {
                verify_layout(
                    desc(Dimension::Tex2d, [197, 131, 1], 4, bpe, 1, swizzle),
                    512,
                );
            }
        }
    }

    #[test]
    fn detile_and_tile_match_offset_for_3d_thick_and_1d() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S, Swizzle::SW_64KB_S] {
            for &bpe in &[1u32, 2, 4, 8, 16] {
                verify_layout(desc(Dimension::Tex3d, [35, 19, 19], 4, bpe, 1, swizzle), 0);
            }
        }
        for swizzle in [
            Swizzle::LINEAR,
            Swizzle::SW_256B_S,
            Swizzle::SW_4KB_S,
            Swizzle::SW_64KB_S,
        ] {
            for &bpe in &[1u32, 4, 16] {
                verify_layout(desc(Dimension::Tex1d, [137, 1, 3], 3, bpe, 1, swizzle), 0);
            }
        }
    }

    #[test]
    fn detile_and_tile_handle_unaligned_slices_and_tight_pitches() {
        let layout = Layout::new(&desc(
            Dimension::Tex2d,
            [133, 71, 1],
            1,
            4,
            1,
            Swizzle::SW_64KB_S,
        ))
        .unwrap();
        let mip_level = &layout.mips[0];
        let row_pitch = mip_level.width as usize * 4 + 3;
        let depth_pitch = row_pitch * mip_level.height as usize;
        let mut tiled_buffer = vec![0u8; layout.size as usize + 3];
        fill_pattern(&mut tiled_buffer, 0xABCD_EF01);
        let tiled = &tiled_buffer[1..1 + layout.size as usize];
        let mut linear_buffer = vec![0xEEu8; depth_pitch + 3];
        let linear = &mut linear_buffer[1..1 + depth_pitch];
        let mut retiled_buffer = vec![0x33u8; layout.size as usize + 3];
        let retiled = &mut retiled_buffer[1..1 + layout.size as usize];

        layout
            .detile(tiled, 0, 0, linear, row_pitch, depth_pitch)
            .unwrap();
        layout
            .tile(retiled, 0, 0, linear, row_pitch, depth_pitch)
            .unwrap();
        for index in 0..mip_level.height {
            for this_index in 0..mip_level.width {
                let off = layout.offset(0, this_index, index, 0).unwrap() as usize;
                let lin = index as usize * row_pitch + this_index as usize * 4;
                assert_eq!(&linear[lin..lin + 4], &tiled[off..off + 4]);
                assert_eq!(&retiled[off..off + 4], &tiled[off..off + 4]);
            }
        }
    }

    #[test]
    fn swizzle_tables_select_coalesced_strips_for_all_thin_patterns() {
        for block_index in 0..3 {
            for element_log2 in 0..5 {
                assert_eq!(
                    SWIZZLE_TABLES[0][element_log2][block_index].strip,
                    StripKind::Rows4x16
                );
            }
            assert_eq!(
                SWIZZLE_TABLES[1][0][block_index].strip,
                StripKind::SingleRow
            );
            assert_eq!(SWIZZLE_TABLES[1][1][block_index].strip, StripKind::Rows4x16);
            assert_eq!(SWIZZLE_TABLES[1][2][block_index].strip, StripKind::Rows4x16);
            assert_eq!(SWIZZLE_TABLES[1][3][block_index].strip, StripKind::Rows2x16);
            assert_eq!(SWIZZLE_TABLES[1][4][block_index].strip, StripKind::Rows2x32);
        }
        // Every table a layout can select copies whole runs (`copy_block`
        // has no per-element row path); thick ones copy a row at a time.
        // Thick tables exist for 4 KiB and 64 KiB blocks only.
        for (category, by_element) in SWIZZLE_TABLES.iter().enumerate() {
            for by_block in by_element {
                for (block_index, table) in by_block.iter().enumerate() {
                    if category == 2 && block_index == 0 {
                        continue;
                    }
                    assert!(
                        matches!(table.run_bytes, 4 | 8 | 16 | 32),
                        "kind {category} block {block_index}: run_bytes {}",
                        table.run_bytes
                    );
                    if category == 2 {
                        assert_eq!(
                            table.strip,
                            StripKind::SingleRow,
                            "thick block {block_index}"
                        );
                    }
                }
            }
        }
    }

    /// Main's (eb85fe36) element-run walk, kept as an oracle for the
    /// macro-tile copies. Its offsets come from `pattern` and `spread`
    /// directly, not from the swizzle tables, so a wrong table entry shows
    /// up as a difference. Main copied equal runs as fixed-size chunks; the
    /// bytes are the same as copying every run with `copy_run`, done here.
    fn reference_walk<const DETILE: bool>(
        layout: &Layout,
        source: &[u8],
        target: &mut [u8],
        mip_level: u32,
        slice: u32,
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        let ok_or_result = layout.mips.get(mip_level as usize).ok_or(Error::Invalid)?;
        let depth = ok_or_result.depth;
        let first = if layout.desc.dimension == Dimension::Tex3d {
            if slice != 0 {
                return Err(Error::Invalid);
            }
            0
        } else {
            slice
        };
        if first >= layout.slices {
            return Err(Error::Invalid);
        }
        if !layout.addressable() {
            return Err(Error::Unsupported);
        }
        let n = layout.desc.element_bytes as usize;
        let raw_bytes = ok_or_result.width as usize * n;
        let need = (depth as usize - 1)
            .checked_mul(depth_pitch)
            .zip((ok_or_result.height as usize - 1).checked_mul(row_pitch))
            .and_then(|(depth_offset, row_offset)| depth_offset.checked_add(row_offset))
            .and_then(|displacement| displacement.checked_add(raw_bytes))
            .ok_or(Error::TooSmall)?;
        let (tiled_length, linear_length) = if DETILE {
            (source.len(), target.len())
        } else {
            (target.len(), source.len())
        };
        if tiled_length < layout.bytes_from(mip_level) as usize
            || linear_length < need
            || row_pitch < raw_bytes
        {
            return Err(Error::TooSmall);
        }
        if layout.desc.swizzle == Swizzle::LINEAR {
            for index in 0..depth {
                let (s, _) = layout.split(first + index);
                let base = u64::from(s) * layout.slice_size + ok_or_result.offset;
                for this_index in 0..ok_or_result.height {
                    let linear_row = index as usize * depth_pitch + this_index as usize * row_pitch;
                    let tiled_row =
                        base + u64::from(this_index) * u64::from(ok_or_result.pitch) * n as u64;
                    copy_run::<DETILE>(source, target, tiled_row as usize, linear_row, raw_bytes);
                }
            }
            return Ok(());
        }
        let category = if layout.thick {
            2
        } else {
            usize::from(layout.desc.swizzle.display())
        };
        let block_log2 = layout.desc.swizzle.block_log2().expect("tiled swizzle");
        let pattern = pattern(
            category,
            layout.desc.element_bytes.trailing_zeros(),
            block_log2,
        )
        .map(|bit_pattern| spread(&bit_pattern));
        let log2 = layout.alignment.trailing_zeros();
        let [bw_l2, bh_l2, _] = layout.block_log2;
        let table_row = |y: u32, z: u32| {
            let y = y + ok_or_result.tail.map_or(0, |this_tail| this_tail.y);
            let z = z + ok_or_result.tail.map_or(0, |this_tail| this_tail.z);
            let blocks = u64::from(y >> bh_l2) * u64::from(ok_or_result.pitch >> bw_l2);
            (blocks << log2)
                + u64::from(pattern[1][(y & ((1 << bh_l2) - 1)) as usize] | pattern[2][z as usize])
        };
        let column = |x: u32| {
            let x = x + ok_or_result.tail.map_or(0, |this_tail| this_tail.x);
            (u64::from(x >> bw_l2) << log2)
                + u64::from(pattern[0][(x & ((1 << bw_l2) - 1)) as usize])
        };
        let mut runs = Vec::new();
        let mut first_linear = 0;
        let mut first_tiled = column(0) as usize;
        for index in 1..ok_or_result.width {
            let displacement = column(index) as usize;
            let location = index as usize * n;
            if displacement != first_tiled + (location - first_linear) {
                runs.push((first_tiled, first_linear, location - first_linear));
                first_tiled = displacement;
                first_linear = location;
            }
        }
        runs.push((first_tiled, first_linear, raw_bytes - first_linear));
        for index in 0..depth {
            let (s, nested) = layout.split(first + index);
            let base = u64::from(s) * layout.slice_size + ok_or_result.offset;
            for this_index in 0..ok_or_result.height {
                let linear_row = index as usize * depth_pitch + this_index as usize * row_pitch;
                let tiled_row = (base + table_row(this_index, nested)) as usize;
                for &(tiled, linear, length) in &runs {
                    copy_run::<DETILE>(
                        source,
                        target,
                        tiled_row + tiled,
                        linear_row + linear,
                        length,
                    );
                }
            }
        }
        Ok(())
    }

    /// Xorshift64: a seeded, reproducible source of test layouts.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, number: u64) -> u64 {
            self.next() % number
        }

        fn pick<T: Copy>(&mut self, items: &[T]) -> T {
            items[self.below(items.len() as u64) as usize]
        }
    }

    /// Mips in a full chain for the largest side.
    fn full_chain(sides: &[u32]) -> u32 {
        32 - sides.iter().copied().max().unwrap_or(1).leading_zeros()
    }

    /// Any description, valid or not: `Layout::new` sorts them out.
    fn random_desc(random: &mut Rng) -> Desc {
        let dimension = random.pick(&[Dimension::Tex1d, Dimension::Tex2d, Dimension::Tex3d]);
        let width = 1 + random.below(300) as u32;
        let height = match dimension {
            Dimension::Tex1d => 1,
            _ => 1 + random.below(300) as u32,
        };
        let depth = match dimension {
            Dimension::Tex3d => 1 + random.below(40) as u32,
            _ => 1 + random.below(4) as u32,
        };
        let sides: &[u32] = match dimension {
            Dimension::Tex3d => &[width, height, depth],
            _ => &[width, height],
        };
        let mips = 1 + random.below(u64::from(full_chain(sides))) as u32;
        let samples = if random.below(16) == 0 {
            random.pick(&[2, 4])
        } else {
            1
        };
        Desc {
            samples,
            ..desc(
                dimension,
                [width, height, depth],
                mips,
                random.pick(&[1, 2, 4, 8, 16]),
                random.pick(&[1, 4]),
                Swizzle(random.below(30) as u32),
            )
        }
    }

    /// The first byte where two buffers differ, for a readable failure.
    fn assert_same_bytes(raw_bytes: &[u8], expected: &[u8], contents: &str) {
        assert_eq!(raw_bytes.len(), expected.len(), "{contents}: length");
        if raw_bytes == expected {
            return;
        }
        if let Some(location) = raw_bytes
            .iter()
            .zip(expected)
            .position(|(left, right)| left != right)
        {
            panic!(
                "{contents}: first difference at byte {location}: got {:#04x}, want {:#04x}",
                raw_bytes[location], expected[location]
            );
        }
    }

    /// Detiles and tiles every mip (and one past the last) of `l` with the
    /// PR's walk and the reference, over random pitches, buffer lengths
    /// (exact, one short, whole texture) and slices (one past the last
    /// included), and compares the results and the whole buffers: bytes
    /// outside the subresource and in row padding must stay untouched.
    fn reference_bytes_from(layout: &Layout, first: u32) -> u64 {
        let entire = first == 0
            || layout.slices != 1
            || layout.thick
            || layout.desc.dimension == Dimension::Tex3d
            || layout.desc.samples != 1
            || first >= layout.desc.mips;
        if entire {
            return layout.size;
        }
        layout.mips[first as usize..]
            .iter()
            .map(|mip_level| match mip_level.tail {
                Some(_) => layout.alignment,
                None => {
                    mip_level.offset
                        + u64::from(mip_level.pitch)
                            * u64::from(mip_level.rows)
                            * u64::from(layout.desc.element_bytes)
                }
            })
            .max()
            .unwrap_or(layout.size)
            .min(layout.size)
    }

    fn check_against_reference(layout: &Layout, random: &mut Rng) {
        let n = layout.desc.element_bytes as usize;
        let slices = if layout.desc.dimension == Dimension::Tex3d {
            1
        } else {
            layout.slices
        };
        let mut tiled_full = vec![0u8; layout.size as usize];
        fill_pattern(&mut tiled_full, random.next());
        for mip_level in 0..=layout.desc.mips {
            let (width, height, depth) = layout
                .mips
                .get(mip_level as usize)
                .map_or((1, 1, 1), |this_mip| {
                    (this_mip.width, this_mip.height, this_mip.depth)
                });
            let raw_bytes = width as usize * n;
            let from_u64 = layout.bytes_from(mip_level);
            assert_eq!(
                from_u64,
                reference_bytes_from(layout, mip_level),
                "{:?} mip={mip_level}",
                layout.desc
            );
            let origin = from_u64 as usize;
            for trial in 0..2 {
                let row_pitch = raw_bytes + random.pick(&[0, 3, 256]);
                let depth_pitch = row_pitch * height as usize + random.pick(&[0, 5]);
                let need = (depth as usize - 1) * depth_pitch
                    + (height as usize - 1) * row_pitch
                    + raw_bytes;
                // Trial 0 fits; trial 1 may be short or name a missing slice.
                let (linear_length, tiled_length, slice) = if trial == 0 {
                    let slice = random.below(u64::from(slices)) as u32;
                    (need, random.pick(&[origin, layout.size as usize]), slice)
                } else {
                    let slice = random.below(u64::from(slices) + 1) as u32;
                    let tiled_length =
                        random.pick(&[origin.saturating_sub(1), origin, layout.size as usize]);
                    (need - random.pick(&[0, 1]), tiled_length, slice)
                };
                let context = format!(
                    "{:?} mip={mip_level} slice={slice} row_pitch={row_pitch} \
                     depth_pitch={depth_pitch} linear_len={linear_length} tiled_len={tiled_length}",
                    layout.desc
                );
                let tiled = &tiled_full[..tiled_length];

                let mut expected = vec![0xAAu8; linear_length];
                let mut actual = expected.clone();
                let want_result = reference_walk::<true>(
                    layout,
                    tiled,
                    &mut expected,
                    mip_level,
                    slice,
                    row_pitch,
                    depth_pitch,
                );
                let got_result = panic::catch_unwind(AssertUnwindSafe(|| {
                    layout.detile(tiled, mip_level, slice, &mut actual, row_pitch, depth_pitch)
                }))
                .unwrap_or_else(|_| panic!("detile panicked: {context}"));
                assert_eq!(got_result, want_result, "detile result: {context}");
                assert_same_bytes(&actual, &expected, &format!("detile bytes: {context}"));

                let mut linear = vec![0u8; linear_length];
                fill_pattern(&mut linear, random.next());
                let mut expected = tiled.to_vec();
                let mut actual = expected.clone();
                let want_result = reference_walk::<false>(
                    layout,
                    &linear,
                    &mut expected,
                    mip_level,
                    slice,
                    row_pitch,
                    depth_pitch,
                );
                let got_result = panic::catch_unwind(AssertUnwindSafe(|| {
                    layout.tile(
                        &mut actual,
                        mip_level,
                        slice,
                        &linear,
                        row_pitch,
                        depth_pitch,
                    )
                }))
                .unwrap_or_else(|_| panic!("tile panicked: {context}"));
                assert_eq!(got_result, want_result, "tile result: {context}");
                assert_same_bytes(&actual, &expected, &format!("tile bytes: {context}"));
            }
        }
    }

    #[test]
    fn detile_and_tile_match_reference_walk() {
        const SHAPES_2D: [[u32; 2]; 10] = [
            [1, 1],
            [2, 3],
            [15, 17],
            [16, 16],
            [17, 4],
            [255, 257],
            [256, 256],
            [257, 129],
            [1024, 4],
            [4, 1024],
        ];
        const SHAPES_3D: [[u32; 3]; 4] = [[1, 1, 1], [8, 8, 8], [33, 17, 9], [64, 32, 33]];
        let mut rng = Rng(0x1716_5eed_d00d_f00d);
        let check = |descriptor: Desc, rng: &mut Rng| match Layout::new(&descriptor) {
            Ok(layout) => {
                check_against_reference(&layout, rng);
                1
            }
            Err(_) => 0,
        };
        let mut checked = 0;
        for swizzle in [0, 1, 2, 5, 6, 9, 10].map(Swizzle) {
            for element_bytes in [1, 2, 4, 8, 16] {
                for block in [1, 4] {
                    for [w, h] in SHAPES_2D {
                        for mips in [1, full_chain(&[w, h])] {
                            let descriptor_result = desc(
                                Dimension::Tex2d,
                                [w, h, 1],
                                mips,
                                element_bytes,
                                block,
                                swizzle,
                            );
                            checked += check(descriptor_result, &mut rng);
                        }
                    }
                    for shape in SHAPES_3D {
                        for mips in [1, full_chain(&shape)] {
                            let descriptor_result =
                                desc(Dimension::Tex3d, shape, mips, element_bytes, block, swizzle);
                            checked += check(descriptor_result, &mut rng);
                        }
                    }
                }
            }
        }
        // 7 swizzles x 5 sizes x 2 blocks x 10 shapes x 2 chains, plus the
        // 3D shapes of the 3 swizzles 3D textures can use.
        assert_eq!(checked, 7 * 5 * 2 * 10 * 2 + 3 * 5 * 2 * 4 * 2);
        checked = 0;
        for _ in 0..500 {
            let random_descriptor_result = random_desc(&mut rng);
            checked += check(random_descriptor_result, &mut rng);
        }
        assert!(
            checked > 100,
            "only {checked} random descriptions were valid"
        );
    }

    #[test]
    fn mip_tails_align_to_coalesced_runs_and_strips() {
        let mut checked = 0usize;
        let mut checked_tails = 0usize;
        for swizzle in [1, 2, 5, 6, 9, 10, 17, 18, 21, 22, 24, 25, 26].map(Swizzle) {
            for element_bytes in [1, 2, 4, 8, 16] {
                for block in [1, 4] {
                    for &(dimension, shape) in &[
                        (Dimension::Tex1d, [257, 1, 1]),
                        (Dimension::Tex2d, [129, 127, 1]),
                        (Dimension::Tex2d, [256, 256, 3]),
                        (Dimension::Tex3d, [64, 33, 19]),
                    ] {
                        let descriptor_result = desc(
                            dimension,
                            shape,
                            full_chain(&shape),
                            element_bytes,
                            block,
                            swizzle,
                        );
                        let Ok(layout) = Layout::new(&descriptor_result) else {
                            continue;
                        };
                        checked += 1;
                        for mip_level in 0..=descriptor_result.mips {
                            assert_eq!(
                                layout.bytes_from(mip_level),
                                reference_bytes_from(&layout, mip_level)
                            );
                        }
                        let Some(table) = layout.table.map(|this_table| this_table.0) else {
                            continue;
                        };
                        let strip_rows = match table.strip {
                            StripKind::Rows4x16 => 4,
                            StripKind::Rows2x32 | StripKind::Rows2x16 => 2,
                            StripKind::SingleRow => 1,
                        };
                        for this_mip in &layout.mips {
                            let Some(tail) = this_mip.tail else { continue };
                            checked_tails += 1;
                            assert_eq!(this_mip.offset, 0);
                            assert_eq!(tail.z, 0);
                            assert!((tail.x as usize).is_multiple_of(table.run_elems));
                            assert!((tail.y as usize).is_multiple_of(strip_rows));
                            assert!(tail.x + this_mip.width <= layout.block[0]);
                            assert!(tail.y + this_mip.height <= layout.block[1]);
                        }
                    }
                }
            }
        }
        // Keep lower bound tolerant of stacked validation PRs (e.g. #2037 1D BC checks).
        assert!(checked >= 350, "only {checked} layouts checked");
        assert!(
            checked_tails >= 350,
            "only {checked_tails} tail mips checked"
        );
    }

    fn verify_parallel_roundtrip(descriptor: Desc, mip_level: u32, slice: u32, extra_pitch: usize) {
        let layout = Layout::new(&descriptor).expect("valid layout");
        let this_mip = &layout.mips[mip_level as usize];
        let n = descriptor.element_bytes as usize;
        let row_bytes = this_mip.width as usize * n;
        let row_pitch = row_bytes + extra_pitch;
        let depth_pitch = row_pitch * this_mip.height as usize;

        let mut tiled = vec![0u8; layout.size as usize];
        for (index, b) in tiled.iter_mut().enumerate() {
            *b = ((index.wrapping_mul(131) ^ (index >> 7)) & 0xFF) as u8;
        }
        let mut linear = vec![0xAAu8; depth_pitch * this_mip.depth as usize];
        layout
            .detile(
                &tiled,
                mip_level,
                slice,
                &mut linear,
                row_pitch,
                depth_pitch,
            )
            .expect("detile");

        let step_x = (this_mip.width / 17).max(1);
        let step_y = (this_mip.height / 17).max(1);
        for index in 0..this_mip.depth {
            let z_coordinate = if descriptor.dimension == Dimension::Tex3d {
                index
            } else {
                slice
            };
            for this_index in (0..this_mip.height).step_by(step_y as usize) {
                for item in (0..this_mip.width).step_by(step_x as usize) {
                    let off = layout
                        .offset(mip_level, item, this_index, z_coordinate)
                        .unwrap() as usize;
                    let lin = index as usize * depth_pitch
                        + this_index as usize * row_pitch
                        + item as usize * n;
                    assert_eq!(&linear[lin..lin + n], &tiled[off..off + n]);
                }
            }
        }

        let mut retiled = vec![0u8; layout.size as usize];
        layout
            .tile(
                &mut retiled,
                mip_level,
                slice,
                &linear,
                row_pitch,
                depth_pitch,
            )
            .expect("tile");
        let mut redetiled = vec![0x55u8; depth_pitch * this_mip.depth as usize];
        layout
            .detile(
                &retiled,
                mip_level,
                slice,
                &mut redetiled,
                row_pitch,
                depth_pitch,
            )
            .expect("re-detile");
        for index in 0..this_mip.depth as usize {
            for this_index in 0..this_mip.height as usize {
                let off = index * depth_pitch + this_index * row_pitch;
                assert_eq!(
                    &redetiled[off..off + row_bytes],
                    &linear[off..off + row_bytes]
                );
            }
        }
    }

    #[test]
    fn detile_of_a_large_mip_bands_its_tile_rows() {
        for extra_pitch in [0, 64] {
            verify_parallel_roundtrip(
                Desc {
                    dimension: Dimension::Tex2d,
                    width: 2048,
                    height: 1024,
                    depth: 1,
                    mips: 1,
                    element_bytes: 4,
                    block: 1,
                    samples: 1,
                    swizzle: Swizzle::SW_64KB_S,
                },
                0,
                0,
                extra_pitch,
            );
        }
    }

    #[test]
    fn detile_of_a_3d_mip_bands_rows_across_its_slices() {
        for extra_pitch in [0, 64] {
            verify_parallel_roundtrip(
                Desc {
                    dimension: Dimension::Tex3d,
                    width: 256,
                    height: 256,
                    depth: 32,
                    mips: 1,
                    element_bytes: 4,
                    block: 1,
                    samples: 1,
                    swizzle: Swizzle::SW_64KB_S,
                },
                0,
                0,
                extra_pitch,
            );
        }
    }

    #[test]
    fn detile_helpers_are_bounded_across_callers() {
        let busy = AtomicUsize::new(0);
        let take_result = Helpers::take(&busy, 3);
        assert_eq!(take_result.0, 3);
        let result = Helpers::take(&busy, 3);
        assert_eq!(
            result.0, 0,
            "a spent budget gives none: the detile runs inline"
        );
        drop(take_result);
        let outcome = Helpers::take(&busy, 2);
        let d = Helpers::take(&busy, 3);
        assert_eq!((outcome.0, d.0), (2, 1), "only what is free");
        drop((result, outcome, d));
        assert_eq!(busy.load(Ordering::SeqCst), 0);

        let peak = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..2000 {
                        let h = Helpers::take(&busy, 3);
                        peak.fetch_max(busy.load(Ordering::SeqCst), Ordering::SeqCst);
                        drop(h);
                    }
                });
            }
        });
        assert!(peak.load(Ordering::SeqCst) <= DETILE_HELPERS);
        assert_eq!(busy.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn large_detiles_at_once_share_the_helpers() {
        std::thread::scope(|s| {
            for extra_pitch in [0, 64, 0, 64] {
                s.spawn(move || {
                    verify_parallel_roundtrip(
                        Desc {
                            dimension: Dimension::Tex2d,
                            width: 2048,
                            height: 1024,
                            depth: 1,
                            mips: 1,
                            element_bytes: 4,
                            block: 1,
                            samples: 1,
                            swizzle: Swizzle::SW_64KB_S,
                        },
                        0,
                        0,
                        extra_pitch,
                    );
                });
            }
        });
    }
}

#[cfg(test)]
mod d3d12_limit_tests {
    use super::{
        Desc, Dimension, Error, Layout, MAX_3D_EXTENT, MAX_ARRAY_SIZE, MAX_EXTENT, Swizzle,
    };

    fn desc(dimension: Dimension, [width, height, depth]: [u32; 3], mips: u32) -> Desc {
        Desc {
            dimension,
            width,
            height,
            depth,
            mips,
            element_bytes: 4,
            block: 1,
            samples: 1,
            swizzle: Swizzle::LINEAR,
        }
    }

    #[test]
    fn rejects_dimensions_beyond_d3d12_limits() {
        for (dimension, shape) in [
            (Dimension::Tex1d, [1, 1, MAX_ARRAY_SIZE + 1]),
            (Dimension::Tex2d, [1, 1, MAX_ARRAY_SIZE + 1]),
            (Dimension::Tex3d, [MAX_3D_EXTENT + 1, 1, 1]),
            (Dimension::Tex3d, [1, MAX_3D_EXTENT + 1, 1]),
            (Dimension::Tex3d, [1, 1, MAX_3D_EXTENT + 1]),
        ] {
            let descriptor_result = desc(dimension, shape, 1);
            assert_eq!(
                Layout::new(&descriptor_result),
                Err(Error::Invalid),
                "{descriptor_result:?}"
            );
        }
    }

    #[test]
    fn rejects_mips_past_the_full_dimension_chain() {
        let descriptor_result = desc(Dimension::Tex2d, [1, 1, 1], 2);
        assert_eq!(Layout::new(&descriptor_result), Err(Error::Invalid));
    }

    #[test]
    fn accepts_d3d12_array_and_3d_dimension_boundaries() {
        assert!(Layout::new(&desc(Dimension::Tex1d, [MAX_EXTENT, 1, MAX_ARRAY_SIZE], 15)).is_ok());
        assert!(Layout::new(&desc(Dimension::Tex2d, [1, 1, MAX_ARRAY_SIZE], 1)).is_ok());
        assert!(Layout::new(&desc(Dimension::Tex3d, [MAX_3D_EXTENT, 1, 1], 12)).is_ok());
    }
}
