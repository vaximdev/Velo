//! Reconstructs BC7 using packed indices and precomputed control-word layouts.

use std::arch::x86_64::*;
use std::array;
use std::mem;

use super::{
    ANCHOR2, ANCHOR3A, ANCHOR3B, BC7_INDEX, Bc7Ep, Bc7Ix, Bits, Error, HISTORY, bc7_precision,
    pbits, pick, references,
};

// Indices in the history are left-aligned in 4-bit fields, one per pixel.
const INDEX_HIGH: u64 = 0x8888_8888_8888_8888;

/// Whether this processor runs [`decode_block`].
pub(super) fn usable() -> bool {
    std::arch::is_x86_feature_detected!("bmi2")
}

#[derive(Clone, Copy, Default)]
pub(super) struct History {
    ep: Bc7Ep,
    ix: [u64; 2],
}

impl History {
    pub(super) fn from_dictionary(&(bc7_ep, bc7_ix): &(Bc7Ep, Bc7Ix)) -> Self {
        let ix = array::from_fn(|set| {
            let width = bc7_ix.bits[set];
            if !(1..=16).contains(&width) {
                return 0;
            }
            bc7_ix.ix[set]
                .iter()
                .enumerate()
                .fold(0, |packed, (p, &v)| {
                    let index = (v as u16) << (16 - width) >> 12;
                    packed | u64::from(index) << (4 * p)
                })
        });
        Self { ep: bc7_ep, ix }
    }
}

pub(super) struct Control {
    ctrl: u16,
    subsets: usize,
    order: [usize; 4],
    scale: [u16; 8],
    mask: [u16; 8],
    fields: [u64; 4],
    field_bits: [u32; 4],
    pbit_mask: u64,
    pbit_count: u32,
    prefix: Bits,
    index_order: [usize; 2],
    index_bits: [u8; 2],
    index_masks: [u64; 2],
    index_live: [u64; 2],
}

impl Control {
    pub(super) fn new(control: u16) -> Self {
        let chosen_mode = control & 7;
        let subsets = usize::from((control & 0xff) >> 6);
        let piece = usize::from(control >> 8 & 63);
        let rot = usize::from(control >> 3 & 3);
        let prec = bc7_precision(control);
        let factor = array::from_fn(|k| {
            let p = prec[k / 2];
            if p == 0 { 0 } else { 1 << (16 - p) }
        });
        let bit_mask = factor.map(|this_scale: u16| this_scale.wrapping_neg());
        let mut order = [0, 1, 2, 3];
        if rot != 0 {
            order.swap(3, rot - 1);
        }
        let fields = array::from_fn(|character| {
            let p = bit_mask[character * 2];
            let p = p & !if character == 0 && pbits(chosen_mode) {
                factor[0]
            } else {
                0
            };
            let mut value = u64::from(p).wrapping_mul(0x0001_0001_0001_0001);
            if subsets <= 1 {
                value &= if subsets == 1 { 0xffff_ffff } else { 0 };
            }
            value
        });
        let field_bits = fields.map(u64::count_ones);
        let pbit_pattern = match chosen_mode {
            1 => 0x0000_0001_0000_0001,
            this_mode if pbits(this_mode) => 0x0001_0001_0001_0001,
            _ => 0,
        };
        let pbit_pattern = pbit_pattern
            & match subsets {
                0 => 0,
                1 => 0xffff_ffff,
                _ => u64::MAX,
            };
        // Even a control word with zero red precision still reserves its p-bits.
        let pbit_mask = pbit_pattern * u64::from(factor[0]);
        let pbit_count = pbit_pattern.count_ones();

        let mut prefix = Bits::default();
        prefix.put(1 << chosen_mode, u32::from(chosen_mode) + 1);
        match chosen_mode {
            0 => prefix.put(piece as u64, 4),
            1 | 2 | 3 | 7 => prefix.put(piece as u64, 6),
            4 => {
                prefix.put(rot as u64, 2);
                prefix.put(u64::from(control >> 5 & 1), 1);
            }
            5 => prefix.put(rot as u64, 2),
            _ => {}
        }
        let anchors = 8 | match subsets {
            2 => 8u64 << (4 * ANCHOR2[piece]),
            3 => (8u64 << (4 * ANCHOR3A[piece])) | (8u64 << (4 * ANCHOR3B[piece])),
            _ => 0,
        };
        let index_order = if chosen_mode == 4 { [1, 0] } else { [0, 1] };
        let index_bits = BC7_INDEX[usize::from(chosen_mode)];
        let index_live =
            index_bits.map(|bit_pattern| ((15 << (4 - bit_pattern)) & 15) * 0x1111_1111_1111_1111);
        let index_masks = index_live.map(|bit_mask| bit_mask & !anchors);
        Self {
            ctrl: control,
            subsets,
            order,
            scale: factor,
            mask: bit_mask,
            fields,
            field_bits,
            pbit_mask,
            pbit_count,
            prefix,
            index_order,
            index_bits,
            index_masks,
            index_live,
        }
    }
}

const INDEX_RESIDUAL: [[[u8; 256]; 2]; 3] = {
    let mut table = [[[0; 256]; 2]; 3];
    let mut i = 0;
    while i < 256 {
        let mut even = 0u8;
        let mut odd = 0u8;
        let mut b = 0;
        while b < 4 {
            even |= ((i >> (2 * b) & 1) << b) as u8;
            odd |= ((i >> (2 * b + 1) & 1) << b) as u8;
            b += 1;
        }
        let even = (even >> 1) ^ (even & 1).wrapping_neg();
        let odd = (odd >> 1) ^ (odd & 1).wrapping_neg();
        let mut bits = 0;
        while bits < 3 {
            let a = (even << (2 - bits)) & 15;
            let b = (odd << (2 - bits)) & 15;
            table[bits][0][i] = a | (b << 4);
            table[bits][1][i] = b | (a << 4);
            bits += 1;
        }
        i += 1;
    }
    table
};

fn indices(raw_bytes: &[u8; 32], set: usize, bit_pattern: u8, base: u64, alive: u64) -> u64 {
    let order = if set == 0 {
        [22, 23, 24, 25, 26, 27, 28, 29]
    } else {
        [12, 13, 14, 15, 16, 17, 20, 21]
    };
    let t = &INDEX_RESIDUAL[usize::from(bit_pattern - 2)];
    let residual = u64::from_le_bytes(array::from_fn(|p| {
        t[usize::from(p < 6)][usize::from(raw_bytes[order[p]])]
    }));
    // Each carry from the low three bits stays within its original field.
    let running_sum =
        ((base & !INDEX_HIGH) + (residual & !INDEX_HIGH)) ^ ((base ^ residual) & INDEX_HIGH);
    running_sum & alive
}

#[inline]
fn row_bits(table_row: [u16; 8]) -> __m128i {
    // SAFETY: both types are 16 bytes and all bit patterns are valid.
    unsafe { mem::transmute(table_row) }
}

// The caller checks BMI2 at runtime. SSE2 is baseline for x86_64.
#[target_feature(enable = "bmi2,sse2")]
pub(super) fn decode_block(
    number: usize,
    raw_bytes: &[u8; 32],
    block: &mut [u8],
    controls: &[Control],
    dictionary: &[History],
    history: &mut [History; HISTORY],
) -> Result<(), Error> {
    let zero = History::default();
    let (ep_ref, ix_ref) = references(raw_bytes, true);
    let control = &controls[usize::from(raw_bytes[31] & 15) << 5 | usize::from(raw_bytes[30] & 31)];
    if control.ctrl == 0 {
        return Err(Error("unused BC7 control code"));
    }
    let base = &pick(number, ep_ref, history, dictionary, &zero).ep;
    let common = control.subsets.min(usize::from((base.ctrl & 0xff) >> 6));
    let three = control.subsets == 3;
    let mut bc7_ep = Bc7Ep {
        ctrl: control.ctrl,
        ..Default::default()
    };
    let factor = row_bits(control.scale);
    let bit_mask = row_bits(control.mask);
    if control.subsets > 0 {
        let raw_value = [
            raw_bytes[4],
            raw_bytes[5],
            raw_bytes[6],
            raw_bytes[7],
            raw_bytes[8],
            raw_bytes[9],
            if three { 0 } else { raw_bytes[10] },
            if three { 0 } else { raw_bytes[11] },
        ];
        bc7_ep.rows[0] = reconstruct_row(raw_value, base.rows[0], factor, bit_mask);
    }
    if control.subsets > 1 {
        let raw_value = [
            raw_bytes[12],
            raw_bytes[13],
            raw_bytes[14],
            raw_bytes[15],
            raw_bytes[16],
            raw_bytes[17],
            if three { 0 } else { raw_bytes[18] },
            if three { 0 } else { raw_bytes[19] },
        ];
        bc7_ep.rows[1] = reconstruct_row(
            raw_value,
            base.rows[usize::from(common > 1)],
            factor,
            bit_mask,
        );
    }
    if three {
        // In three-subset modes the first two rows have only RGB.
        let raw_value = [
            raw_bytes[20],
            raw_bytes[21],
            raw_bytes[10],
            raw_bytes[11],
            raw_bytes[18],
            raw_bytes[19],
            0,
            0,
        ];
        bc7_ep.rows[2] = reconstruct_row(
            raw_value,
            base.rows[if common == 3 { 2 } else { 0 }],
            factor,
            bit_mask,
        );
    }
    let rx = &pick(number, ix_ref, history, dictionary, &zero).ix;
    let ix = array::from_fn(|set| {
        let bit_pattern = control.index_bits[set];
        if bit_pattern != 0 {
            indices(
                raw_bytes,
                set,
                bit_pattern,
                rx[set],
                control.index_live[set],
            )
        } else {
            0
        }
    });
    history[number % HISTORY] = History { ep: bc7_ep, ix };
    block.copy_from_slice(&pack(control, &bc7_ep, ix));
    Ok(())
}

#[inline]
#[target_feature(enable = "sse2")]
fn reconstruct_row(
    raw_value: [u8; 8],
    base: [u16; 8],
    factor: __m128i,
    bit_mask: __m128i,
) -> [u16; 8] {
    let zero = _mm_setzero_si128();
    let raw_bytes = _mm_unpacklo_epi8(_mm_cvtsi64_si128(i64::from_le_bytes(raw_value)), zero);
    let sign = _mm_sub_epi16(zero, _mm_and_si128(raw_bytes, _mm_set1_epi16(1)));
    let residual = _mm_xor_si128(_mm_srli_epi16::<1>(raw_bytes), sign);
    let running_sum = _mm_add_epi16(row_bits(base), _mm_mullo_epi16(residual, factor));
    // SAFETY: both types are 16 bytes and all bit patterns are valid.
    unsafe { mem::transmute(_mm_and_si128(running_sum, bit_mask)) }
}

#[inline]
#[target_feature(enable = "bmi2")]
fn pack(control: &Control, bc7_ep: &Bc7Ep, ix: [u64; 2]) -> [u8; 16] {
    // PEXT also removes each anchor pixel's omitted index bit.
    let mut bit_pattern = Bits {
        v: control.prefix.v,
        at: control.prefix.at,
    };
    let pair = |table_row: usize, character: usize| {
        u64::from(bc7_ep.rows[table_row][2 * character])
            | u64::from(bc7_ep.rows[table_row][2 * character + 1]) << 16
    };
    let pair01 = |character| pair(0, character) | pair(1, character) << 32;
    let three = control.subsets == 3;

    for character in control.order {
        let bit_mask = control.fields[character];
        let mut code = _pext_u64(pair01(character), bit_mask);
        let mut field_bit = control.field_bits[character];
        if three {
            let third = bit_mask & 0xffff_ffff;
            code |= _pext_u64(pair(2, character), third) << field_bit;
            field_bit += third.count_ones();
        }
        put(&mut bit_pattern, code, field_bit);
    }
    let bit_mask = control.pbit_mask;
    let mut pbits = _pext_u64(pair01(0), bit_mask);
    let mut total = control.pbit_count;
    if three {
        let third = bit_mask & 0xffff_ffff;
        pbits |= _pext_u64(pair(2, 0), third) << total;
        total += total / 2;
    }
    put(&mut bit_pattern, pbits, total);
    for set in control.index_order {
        let bit_mask = control.index_masks[set];
        put(
            &mut bit_pattern,
            _pext_u64(ix[set], bit_mask),
            bit_mask.count_ones(),
        );
    }
    bit_pattern.v.to_le_bytes()
}

#[inline]
fn put(bit_pattern: &mut Bits, number: u64, this_number: u32) {
    if bit_pattern.at < 128 {
        bit_pattern.v |= u128::from(number) << bit_pattern.at;
    }
    bit_pattern.at += this_number;
}
