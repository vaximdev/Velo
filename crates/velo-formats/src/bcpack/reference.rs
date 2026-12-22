//! The BCPack decoder as first written (one lane step at a time, a record
//! buffer for the whole stream), kept for the tests only: the decoder in
//! `bcpack.rs` must give the bytes this one gives, and the same errors, on
//! every input. Left as it was; do not speed it up.

#![allow(dead_code)]

use super::old_bc7_reading;
use std::error;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "BCPack: {}", self.0)
    }
}

impl error::Error for Error {}

const MODELS: usize = 128;
const BUCKETS: usize = 9;
const HISTORY: usize = 256;
const DICTIONARY: usize = 255;
/// rANS: decode while the state is above this, read while below.
const LOW: u32 = 1 << 24;
/// Input bytes per schedule round.
const ROUND_BYTES: usize = 8;

/// Bytes of the table file (see [`Tables::parse`]).
pub const TABLES_SIZE: usize = MODELS * BUCKETS * 2
    + 256
    + 64
    + 256
    + 64
    + 64
    + 512 * 2
    + DICTIONARY * (6 + 16 + 8 + 32 + 2 + 16 + 4 + 32 + 25 + 33 + 50 + 66);

/// Endpoints and indices of BC1, BC3, BC4 and BC5: small unsigned values,
/// summed per element modulo the element's width.
#[derive(Clone, Copy, Default)]
struct Plain {
    ep: [u8; 8],
    ix: [u8; 32],
}

#[derive(Clone, Copy, Default)]
struct Bc6Ep {
    /// Endpoint 0 R G B, then endpoints 1-3, left-aligned and biased.
    e: [[u16; 3]; 4],
}

#[derive(Clone, Copy, Default)]
struct Bc6Ix {
    mode: u8,
    ix: [i16; 16],
}

#[derive(Clone, Copy, Default)]
struct Bc7Ep {
    ctrl: u16,
    /// Per subset: R0 R1 G0 G1 B0 B1 A0 A1, left-aligned.
    rows: [[u16; 8]; 3],
}

#[derive(Clone, Copy, Default)]
struct Bc7Ix {
    bits: [u8; 2],
    ix: [[i16; 16]; 2],
}

/// The format's constant tables.
pub struct Tables {
    freq: [[u32; BUCKETS]; MODELS],
    /// Each bucket's first slot; 65536 past the model's last, and one more
    /// 65536 at the end so a bucket always has a next start.
    start: [[u32; BUCKETS + 1]; MODELS],
    /// Per model, the bucket of the first slot of each 256-slot window: the
    /// search for a slot's bucket starts there and seldom moves on.
    bucket: Box<[[u8; 256]; MODELS]>,
    /// ceil(2^32 / freq): exact division for the offsets inside a bucket.
    recip: [[u64; BUCKETS]; MODELS],
    rank1: [u8; 256],
    rank3a: [u8; 64],
    rank3c: [u8; 256],
    rank4: [u8; 64],
    rank5: [u8; 64],
    ctrl7: [u16; 512],
    bc1: Vec<Plain>,
    bc3: Vec<Plain>,
    bc4: Vec<Plain>,
    bc5: Vec<Plain>,
    bc6: Vec<(Bc6Ep, Bc6Ix)>,
    bc7: Vec<(Bc7Ep, Bc7Ix)>,
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let (head, remainder) = self.0.split_at(N);
        self.0 = remainder;
        head.try_into().unwrap_or([0; N])
    }
    fn u8(&mut self) -> u8 {
        self.bytes::<1>()[0]
    }
    fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.bytes())
    }
}

impl Tables {
    /// The tables velo ships with.
    pub fn builtin() -> Result<Tables, Error> {
        Tables::parse(include_bytes!("../bcpack-tables.bin"))
    }

    /// Reads the table file: 128 x 9 u16 model frequencies (per bucket, the
    /// frequency of each of its symbols), the rank tables (BC1 256 B, BC3
    /// alpha 64 B and colour 256 B, BC4 64 B, BC5 64 B), 512 u16 BC7 control
    /// words, then 255 dictionary entries per format in format order: BC1
    /// 6 + 16 B, BC3 8 + 32 B, BC4 2 + 16 B, BC5 4 + 32 B, BC6H (u8 mode,
    /// 12 u16, u8 mode, 16 i16), BC7 (u16 control, 24 u16, 2 u8, 2 B,
    /// 16 + 15 i16). Little-endian, no padding. Every model must tile 65536.
    pub fn parse(raw_bytes: &[u8]) -> Result<Tables, Error> {
        if raw_bytes.len() != TABLES_SIZE {
            return Err(Error("table file has the wrong size"));
        }
        let mut r = Reader(raw_bytes);
        let mut freq = [[0u32; BUCKETS]; MODELS];
        let mut begin = [[0u32; BUCKETS + 1]; MODELS];
        let mut bucket = Box::new([[0u8; 256]; MODELS]);
        let mut recip = [[0u64; BUCKETS]; MODELS];
        for index in 0..MODELS {
            for item in &mut freq[index] {
                *item = u32::from(r.u16());
            }
            // Model 16 g + shape has g + 2 buckets; bucket b > 0 holds 2^(b-1) symbols.
            let consumed = index / 16 + 2;
            let mut location = 0u32;
            for this_index in 0..consumed {
                if freq[index][this_index] == 0 {
                    return Err(Error("a model has an empty bucket"));
                }
                begin[index][this_index] = location;
                recip[index][this_index] =
                    (1u64 << 32).div_ceil(u64::from(freq[index][this_index]));
                location += freq[index][this_index] << this_index.saturating_sub(1);
            }
            if location != 1 << 16 {
                return Err(Error("a model does not tile 65536"));
            }
            begin[index][consumed..].fill(1 << 16);
            for (window, b) in bucket[index].iter_mut().enumerate() {
                let first = (window as u32) << 8;
                *b = begin[index][1..]
                    .iter()
                    .filter(|&&item| item <= first)
                    .count() as u8;
            }
        }
        let rank1 = r.bytes();
        let rank3a = r.bytes();
        let rank3c = r.bytes();
        let rank4 = r.bytes();
        let rank5 = r.bytes();
        let mut ctrl7 = [0u16; 512];
        for item in &mut ctrl7 {
            *item = r.u16();
        }
        let mut plain = |ep: usize, ix: usize| {
            (0..DICTIONARY)
                .map(|_| {
                    let mut this_plain = Plain::default();
                    for item in &mut this_plain.ep[..ep] {
                        *item = r.u8();
                    }
                    for item in &mut this_plain.ix[..ix] {
                        *item = r.u8();
                    }
                    this_plain
                })
                .collect::<Vec<_>>()
        };
        let bc1 = plain(6, 16);
        let bc3 = plain(8, 32);
        let bc4 = plain(2, 16);
        let bc5 = plain(4, 32);
        let bc6 = (0..DICTIONARY)
            .map(|_| {
                // The endpoint entry's mode byte plays no part in decoding.
                r.u8();
                let mut bc6_ep = Bc6Ep::default();
                for item in bc6_ep.e.as_flattened_mut() {
                    *item = r.u16();
                }
                let mut bc6_ix = Bc6Ix {
                    mode: r.u8(),
                    ..Default::default()
                };
                for item in &mut bc6_ix.ix {
                    *item = r.u16() as i16;
                }
                (bc6_ep, bc6_ix)
            })
            .collect();
        let old_bc7 = old_bc7_reading();
        let bc7 = (0..DICTIONARY)
            .map(|_| {
                let mut bc7_ep = Bc7Ep {
                    ctrl: r.u16(),
                    ..Default::default()
                };
                for item in bc7_ep.rows.as_flattened_mut() {
                    *item = r.u16();
                }
                let mut bc7_ix = Bc7Ix {
                    bits: [r.u8(), r.u8()],
                    ..Default::default()
                };
                if old_bc7 {
                    r.u16();
                    for item in &mut bc7_ix.ix.as_flattened_mut()[..31] {
                        *item = r.u16() as i16;
                    }
                } else {
                    for item in bc7_ix.ix.as_flattened_mut() {
                        *item = r.u16() as i16;
                    }
                }
                (bc7_ep, bc7_ix)
            })
            .collect();
        Ok(Tables {
            freq,
            start: begin,
            bucket,
            recip,
            rank1,
            rank3a,
            rank3c,
            rank4,
            rank5,
            ctrl7,
            bc1,
            bc3,
            bc4,
            bc5,
            bc6,
            bc7,
        })
    }
}

/// Unpacks `src` (BC number `bc`, 1 and 3-7) into `dst`, whose length gives
/// the block count. The stream carries no size: bytes after the last one the
/// lanes need are ignored, a stream that runs out is an error.
pub(super) fn decode(
    bc: u8,
    source: &[u8],
    target: &mut [u8],
    tables: &Tables,
) -> Result<(), Error> {
    let block = match bc {
        1 | 4 => 8,
        3 | 5 | 6 | 7 => 16,
        _ => return Err(Error("unsupported BC format")),
    };
    if target.is_empty() || !target.len().is_multiple_of(block) {
        return Err(Error("destination is not a whole number of blocks"));
    }
    let blocks = target.len() / block;
    let (widths, per): (&[u8], usize) = match bc {
        1 => (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1),
        3 => (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2),
        4 => (&[7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 1),
        5 => (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2),
        6 => (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2),
        _ => (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2),
    };
    let stride = widths.len() * per;
    let mut records = vec![0u8; blocks * stride];
    let mut following = source.iter().copied();
    lanes(
        tables,
        widths,
        per,
        blocks,
        |_| following.next(),
        &mut records,
    )?;
    let records = records.chunks_exact(stride);
    let output = target.chunks_exact_mut(block);
    let this_tables = tables;
    match bc {
        1 => plain(
            records,
            output,
            &this_tables.bc1,
            &BC1,
            |s| bc1_residual(this_tables, s),
            bc1_pack,
        ),
        3 => plain(
            records,
            output,
            &this_tables.bc3,
            &BC3,
            |s| bc3_residual(this_tables, s),
            bc3_pack,
        ),
        4 => plain(
            records,
            output,
            &this_tables.bc4,
            &BC4,
            |s| bc4_residual(this_tables, s),
            bc4_pack,
        ),
        5 => plain(
            records,
            output,
            &this_tables.bc5,
            &BC5,
            |s| bc5_residual(this_tables, s),
            bc5_pack,
        ),
        6 => bc6(records, output, &this_tables.bc6),
        _ => bc7(records, output, this_tables),
    }
}

// Lanes.

#[derive(Clone, Copy, Default)]
struct Lane {
    /// Symbol bits - 1 at the full alphabet.
    width: u8,
    /// 0 header, 1 length (low byte), 2 length high byte, 3 payload.
    phase: u8,
    long: bool,
    reset: bool,
    model: u8,
    need: bool,
    latch: Option<u8>,
    out: Option<u8>,
    stalled: bool,
    x: u32,
    left: u32,
}

impl Lane {
    /// One step: take the latched byte (header, length or payload) and
    /// decode at most one symbol.
    fn step(&mut self, tables: &Tables) -> Result<(), Error> {
        if self.phase != 3 {
            let Some(this_latch) = self.latch.take() else {
                return Ok(());
            };
            self.need = true;
            match self.phase {
                0 => {
                    // The top two bits shrink the alphabet; width >= 3.
                    let group = self.width - (this_latch >> 6);
                    self.model = group * 16 + (this_latch & 15);
                    self.reset = this_latch & 0x10 != 0;
                    self.long = this_latch & 0x20 != 0;
                    self.left = 0;
                    self.phase = 1;
                }
                1 if self.long => {
                    self.left = this_latch.into();
                    self.phase = 2;
                }
                1 => {
                    self.left = u32::from(this_latch) + 1;
                    self.phase = 3;
                }
                _ => {
                    self.left = (u32::from(this_latch) << 8 | self.left) + 257;
                    self.phase = 3;
                }
            }
            return Ok(());
        }
        let mut x = self.x;
        if x < LOW
            && let Some(this_latch) = self.latch.take()
        {
            self.left = self.left.wrapping_sub(1);
            x = x << 8 | u32::from(this_latch);
        }
        self.need = self.left != 0 && self.latch.is_none();
        if x > LOW {
            let freq = &tables.freq[usize::from(self.model)];
            let begin = &tables.start[usize::from(self.model)];
            let slot = x & 0xffff;
            // The bucket: starts are ascending, and 65536 past the model's last.
            let bucket_of_result = bucket_of(tables, self.model, slot);
            // Bucket 0 holds symbol 0, which owns slots 1 .. f[0] - 1 (slot 0
            // is never used). Bucket b > 0 holds 2^(b-1) symbols of frequency
            // f[b] from start[b] on; offset and frequency are below 2^16, where
            // the reciprocal divides exactly.
            let (sym, f, rem) = if bucket_of_result == 0 {
                (0, freq[0] - 1, slot.wrapping_sub(1))
            } else {
                let displacement = slot - begin[bucket_of_result];
                let q = ((u64::from(displacement)
                    * tables.recip[usize::from(self.model)][bucket_of_result])
                    >> 32) as u32;
                (
                    (1u32 << (bucket_of_result - 1)) + q,
                    freq[bucket_of_result],
                    displacement - q * freq[bucket_of_result],
                )
            };
            self.x = (x >> 16).wrapping_mul(f).wrapping_add(rem);
            self.out = Some(sym as u8);
        } else if self.left != 0 {
            // At exactly 2^24 the lane neither reads nor decodes again; only a
            // lane that has delivered its symbols may end up there.
            self.x = x;
        } else {
            // The fragment ends; a byte read in this step does not reach the carried state.
            self.phase = 0;
            self.need = self.latch.is_none();
            if self.reset {
                self.x = 0;
            }
        }
        Ok(())
    }
}

/// The bucket holding `slot` (below 65536): the last whose start is at or
/// below it. The window table gives the bucket of the window's first slot;
/// later buckets that start inside the window are stepped over.
#[inline]
fn bucket_of(tables: &Tables, model: u8, slot: u32) -> usize {
    let begin = &tables.start[usize::from(model)];
    let mut b = usize::from(tables.bucket[usize::from(model)][(slot >> 8) as usize]);
    while begin[b + 1] <= slot {
        b += 1;
    }
    b
}

/// Decodes `per` symbols per block on every lane into `records` (one record
/// of `widths.len() * per` symbols per block), taking input from `fetch`
/// (given the lane that takes the byte) in the order of the schedule: each
/// round the lanes step in order and take at most 8 bytes between them.
// shortcut: one lane step at a time (BC1 roughly 30-60 MB/s, BC7 15-20 MB/s
// on one core); if texture streaming needs more, run the schedule only to
// split the input per lane and decode the lanes apart.
pub(super) fn lanes(
    tables: &Tables,
    widths: &[u8],
    per: usize,
    blocks: usize,
    mut fetch: impl FnMut(usize) -> Option<u8>,
    records: &mut [u8],
) -> Result<(), Error> {
    let mut lanes = [Lane::default(); 16];
    let lanes = &mut lanes[..widths.len()];
    for (lane, &width) in lanes.iter_mut().zip(widths) {
        lane.width = width;
        lane.need = true;
    }
    let stride = widths.len() * per;
    let full = (1u32 << widths.len()) - 1;
    let (mut position, mut finished, mut idle) = (0, 0u32, 0);
    // Where symbol `pos` of lane 0 goes; lane j's is `per * j` further on.
    let mut location = 0;
    while position < blocks * per {
        let (mut claimed, mut moved) = (0, false);
        for (index, lane) in lanes.iter_mut().enumerate() {
            let bit = 1 << index;
            let earlier = claimed;
            if !lane.stalled {
                lane.step(tables)?;
            }
            let waiting = lane.out.is_some() && finished & bit != 0;
            if lane.need && !waiting && claimed < ROUND_BYTES {
                // Past the end nothing arrives; in a valid stream only finished lanes ask there.
                if let Some(b) = fetch(index) {
                    lane.latch = Some(b);
                    claimed += 1;
                }
            }
            lane.stalled = (lane.need && earlier >= ROUND_BYTES) || waiting;
            if !lane.stalled
                && let Some(sym) = lane.out.take()
            {
                records[location + index * per] = sym;
                finished |= bit;
                moved = true;
            }
        }
        if finished == full {
            position += 1;
            location += if position.is_multiple_of(per) {
                stride - per + 1
            } else {
                1
            };
            finished = 0;
            moved = true;
        }
        // Nothing read and nothing delivered for a few rounds: no lane can go on.
        idle = if claimed > 0 || moved { 0 } else { idle + 1 };
        if idle > 3 {
            return Err(Error("the stream ends early or is corrupt"));
        }
    }
    Ok(())
}

// Blocks.

/// The record's endpoint and index references.
fn references(raw_bytes: &[u8], paired: bool) -> (usize, usize) {
    let (d, ix) = if paired {
        (
            interleave(raw_bytes[0], raw_bytes[1]),
            interleave(raw_bytes[2], raw_bytes[3]),
        )
    } else {
        (raw_bytes[0], raw_bytes[1])
    };
    let delta = (d >> 1) ^ (d & 1).wrapping_neg();
    (usize::from(ix.wrapping_add(delta)), usize::from(ix))
}

/// Two 4-bit symbols, the first on the even bits.
fn interleave(number: u8, this_number: u8) -> u8 {
    let spread = |inner_number: u8| {
        (0..4).fold(0, |accumulated, k| {
            accumulated | (inner_number >> k & 1) << (2 * k)
        })
    };
    spread(number) | spread(this_number) << 1
}

/// Block `i`'s reference `r`: 0 none, else `r` blocks back, before the first
/// block into the dictionary.
fn pick<'a, T>(
    number: usize,
    this_number: usize,
    history: &'a [T],
    dictionary: &'a [T],
    zero: &'a T,
) -> &'a T {
    match this_number {
        0 => zero,
        this_this_number if this_this_number <= number => {
            &history[(number - this_this_number) % HISTORY]
        }
        this_this_number => &dictionary[this_this_number - number - 1],
    }
}

/// Zigzag residual (0, -1, 1, -2, ...) modulo 2^bits.
fn zz(number: u8, bit_pattern: u32) -> u8 {
    let bit_mask = ((1u32 << bit_pattern) - 1) as u8;
    ((number >> 1) ^ if number & 1 != 0 { bit_mask } else { 0 }) & bit_mask
}

/// Element widths of the plain formats' endpoints and indices.
struct Widths {
    ep: [u8; 8],
    ix: [u8; 32],
    paired: bool,
}

const fn widths(raw_bytes: [u8; 8], ix3: usize, ix2: usize, paired: bool) -> Widths {
    let mut ix = [0; 32];
    let mut k = 0;
    while k < ix3 + ix2 {
        ix[k] = if k < ix3 { 3 } else { 2 };
        k += 1;
    }
    Widths {
        ep: raw_bytes,
        ix,
        paired,
    }
}

const BC1: Widths = widths([5, 6, 5, 5, 6, 5, 0, 0], 0, 16, false);
const BC3: Widths = widths([5, 6, 5, 5, 6, 5, 8, 8], 16, 16, true);
const BC4: Widths = widths([8, 8, 0, 0, 0, 0, 0, 0], 16, 0, false);
const BC5: Widths = widths([8, 8, 8, 8, 0, 0, 0, 0], 32, 0, true);

fn plain<'a>(
    records: impl Iterator<Item = &'a [u8]>,
    output: impl Iterator<Item = &'a mut [u8]>,
    dictionary: &[Plain],
    widths: &Widths,
    residual: impl Fn(&[u8]) -> Plain,
    pack: fn(&Plain, &mut [u8]),
) -> Result<(), Error> {
    let mut history = vec![Plain::default(); HISTORY];
    let zero = Plain::default();
    for (index, (record, block)) in records.zip(output).enumerate() {
        let (ep_ref, ix_ref) = references(record, widths.paired);
        let ep_ref = &pick(index, ep_ref, &history, dictionary, &zero).ep;
        let ix_ref = &pick(index, ix_ref, &history, dictionary, &zero).ix;
        let mut residual_result = residual(record);
        for ((v, r), bit_pattern) in residual_result.ep.iter_mut().zip(ep_ref).zip(widths.ep) {
            *v = v.wrapping_add(*r) & ((1u16 << bit_pattern) - 1) as u8;
        }
        for ((v, r), bit_pattern) in residual_result.ix.iter_mut().zip(ix_ref).zip(widths.ix) {
            *v = v.wrapping_add(*r) & ((1u8 << bit_pattern) - 1);
        }
        history[index % HISTORY] = residual_result;
        pack(&residual_result, block);
    }
    Ok(())
}

/// 2-bit index residuals: one symbol per 2x2 quad.
fn quads(rank: &[u8; 256], raw_bytes: &[u8], bytes: &mut [u8]) {
    for (index, &sym) in raw_bytes.iter().enumerate() {
        let v = rank[usize::from(sym)];
        let base = (index >> 1) * 8 + (index & 1) * 2;
        for (this_index, p) in [0, 1, 4, 5].into_iter().enumerate() {
            bytes[base + p] = v >> (2 * this_index) & 3;
        }
    }
}

/// 3-bit index residuals: one symbol per two pixels in raster order.
fn pairs(rank: &[u8; 64], raw_bytes: &[u8], bytes: &mut [u8]) {
    for (index, &sym) in raw_bytes.iter().enumerate() {
        let v = rank[usize::from(sym & 63)];
        bytes[2 * index] = v & 7;
        bytes[2 * index + 1] = v >> 4 & 7;
    }
}

fn bc1_residual(tables: &Tables, raw_bytes: &[u8]) -> Plain {
    let mut plain = Plain::default();
    for (index, bit_pattern) in [5, 6, 5, 5, 6, 5].into_iter().enumerate() {
        plain.ep[index] = zz(raw_bytes[2 + index], bit_pattern);
    }
    quads(&tables.rank1, &raw_bytes[8..12], &mut plain.ix);
    plain
}

fn bc3_residual(tables: &Tables, raw_bytes: &[u8]) -> Plain {
    // Colour lanes carry each channel's two endpoints together.
    let mut plain = Plain {
        ep: [
            zz(raw_bytes[14], 5),
            zz(raw_bytes[16], 6),
            zz(raw_bytes[18], 5),
            zz(raw_bytes[15], 5),
            zz(raw_bytes[17], 6),
            zz(raw_bytes[19], 5),
            zz(raw_bytes[4], 8),
            zz(raw_bytes[5], 8),
        ],
        ..Default::default()
    };
    pairs(&tables.rank3a, &raw_bytes[6..14], &mut plain.ix[..16]);
    quads(&tables.rank3c, &raw_bytes[20..24], &mut plain.ix[16..]);
    plain
}

fn bc4_residual(tables: &Tables, raw_bytes: &[u8]) -> Plain {
    let mut plain = Plain::default();
    plain.ep[..2].copy_from_slice(&[zz(raw_bytes[2], 8), zz(raw_bytes[3], 8)]);
    pairs(&tables.rank4, &raw_bytes[4..12], &mut plain.ix[..16]);
    plain
}

fn bc5_residual(tables: &Tables, raw_bytes: &[u8]) -> Plain {
    let mut plain = Plain::default();
    for index in 0..4 {
        plain.ep[index] = zz(raw_bytes[4 + index], 8);
    }
    pairs(&tables.rank5, &raw_bytes[8..24], &mut plain.ix);
    plain
}

/// Indices along the endpoint line -> BC1 and BC4 codes.
const BC1_CODE: [u32; 4] = [0, 2, 3, 1];
const BC4_CODE: [u64; 8] = [0, 2, 3, 4, 5, 6, 7, 1];

fn bc1_color(raw_bytes: &[u8], bytes: &[u8], output: &mut [u8]) {
    let c0 = u16::from(raw_bytes[0]) << 11 | u16::from(raw_bytes[1]) << 5 | u16::from(raw_bytes[2]);
    let c1 = u16::from(raw_bytes[3]) << 11 | u16::from(raw_bytes[4]) << 5 | u16::from(raw_bytes[5]);
    let bit_pattern = (0..16).fold(0, |accumulated, p| {
        accumulated | BC1_CODE[usize::from(bytes[p] & 3)] << (2 * p)
    });
    output[..2].copy_from_slice(&c0.to_le_bytes());
    output[2..4].copy_from_slice(&c1.to_le_bytes());
    output[4..8].copy_from_slice(&bit_pattern.to_le_bytes());
}

/// BC4 half: endpoints are kept 128 below their stored value.
fn bc4_alpha(e0: u8, e1: u8, raw_bytes: &[u8], output: &mut [u8]) {
    let bit_pattern = (0..16).fold(0u64, |accumulated, p| {
        accumulated | BC4_CODE[usize::from(raw_bytes[p] & 7)] << (16 + 3 * p)
    });
    let v = u64::from(e0 ^ 0x80) | u64::from(e1 ^ 0x80) << 8 | bit_pattern;
    output[..8].copy_from_slice(&v.to_le_bytes());
}

fn bc1_pack(plain: &Plain, raw_bytes: &mut [u8]) {
    bc1_color(&plain.ep, &plain.ix, raw_bytes);
}

fn bc3_pack(plain: &Plain, raw_bytes: &mut [u8]) {
    bc4_alpha(
        plain.ep[6],
        plain.ep[7],
        &plain.ix[..16],
        &mut raw_bytes[..8],
    );
    bc1_color(&plain.ep, &plain.ix[16..], &mut raw_bytes[8..]);
}

fn bc4_pack(plain: &Plain, raw_bytes: &mut [u8]) {
    bc4_alpha(plain.ep[0], plain.ep[1], &plain.ix, raw_bytes);
}

fn bc5_pack(plain: &Plain, raw_bytes: &mut [u8]) {
    bc4_alpha(
        plain.ep[0],
        plain.ep[1],
        &plain.ix[..16],
        &mut raw_bytes[..8],
    );
    bc4_alpha(
        plain.ep[2],
        plain.ep[3],
        &plain.ix[16..],
        &mut raw_bytes[8..],
    );
}

/// A byte's even and odd bits as two zigzag-coded 4-bit residuals.
fn nibbles(number: u8, odd_first: bool) -> [i16; 2] {
    let half = |this_number: u8| {
        (0..4).fold(0u8, |accumulated, k| {
            accumulated | (this_number >> (2 * k) & 1) << k
        })
    };
    let z = |u: u8| i16::from(u >> 1) ^ -i16::from(u & 1);
    let (even, odd) = (z(half(number)), z(half(number >> 1)));
    if odd_first { [odd, even] } else { [even, odd] }
}

/// Index residual plus reference, both left-aligned to 16 bits at their own
/// widths, back to `bits` bits (signed).
fn add_index(current: i16, bit_pattern: u8, refv: i16, ref_bits: u8) -> i16 {
    let up = |number: i16, this_number: u8| {
        if this_number == 0 || this_number > 16 {
            0
        } else {
            (number as u16) << (16 - this_number)
        }
    };
    let running_sum = up(current, bit_pattern).wrapping_add(up(refv, ref_bits)) as i16;
    if bit_pattern == 0 {
        0
    } else {
        running_sum >> (16 - bit_pattern)
    }
}

/// Little-endian bit writer for one 128-bit block.
#[derive(Default)]
struct Bits {
    v: u128,
    at: u32,
}

impl Bits {
    fn put(&mut self, value: u64, number: u32) {
        if number > 0 && self.at < 128 {
            self.v |= (u128::from(value) & ((1u128 << number) - 1)) << self.at;
        }
        self.at += number;
    }
}

// BC7.

/// Public BC7 anchor indices: second subset of two; second and third of three.
const ANCHOR2: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8,
    2, 2, 8, 8, 2, 2, 15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2, 6, 8, 15, 15, 2,
    2, 15, 15, 15, 15, 15, 2, 2, 15,
];
const ANCHOR3A: [u8; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5,
    15, 15, 8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5, 5, 5, 8, 5, 10, 5,
    10, 8, 13, 15, 12, 3, 3,
];
const ANCHOR3B: [u8; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6,
    10, 15, 15, 10, 8, 15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8, 15, 3, 15, 15, 15,
    15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

/// Endpoint bits of R G B A per mode (public), before p-bits and rotation.
const BC7_BITS: [[u8; 4]; 8] = [
    [4, 4, 4, 0],
    [6, 6, 6, 0],
    [5, 5, 5, 0],
    [7, 7, 7, 0],
    [5, 5, 5, 6],
    [7, 7, 7, 8],
    [7, 7, 7, 7],
    [5, 5, 5, 5],
];
/// Index bits of the primary and secondary sets per mode.
const BC7_INDEX: [[u8; 2]; 8] = [
    [3, 0],
    [3, 0],
    [2, 0],
    [2, 0],
    [3, 2],
    [2, 2],
    [4, 0],
    [2, 0],
];

fn pbits(mode: u16) -> bool {
    matches!(mode, 0 | 1 | 3 | 6 | 7)
}

/// Channel precisions: the p-bit is red's lowest bit; rotation swaps alpha
/// with the rotated channel.
fn bc7_precision(control: u16) -> [u8; 4] {
    let (chosen_mode, rot) = (control & 7, usize::from(control >> 3 & 3));
    let mut bc7_bit = BC7_BITS[usize::from(chosen_mode)];
    if rot != 0 {
        bc7_bit.swap(3, rot - 1);
    } else if pbits(chosen_mode) {
        bc7_bit[0] += 1;
    }
    bc7_bit
}

fn bc7<'a>(
    records: impl Iterator<Item = &'a [u8]>,
    output: impl Iterator<Item = &'a mut [u8]>,
    tables: &Tables,
) -> Result<(), Error> {
    let mut history = vec![(Bc7Ep::default(), Bc7Ix::default()); HISTORY];
    let zero = (Bc7Ep::default(), Bc7Ix::default());
    for (index, (record, block)) in records.zip(output).enumerate() {
        let (ep_ref, ix_ref) = references(record, true);
        let control =
            tables.ctrl7[usize::from(record[31] & 15) << 5 | usize::from(record[30] & 31)];
        if control == 0 {
            return Err(Error("unused BC7 control code"));
        }
        let chosen_mode = usize::from(control & 7);
        let subsets = usize::from((control & 0xff) >> 6);
        let prec = bc7_precision(control);
        let three = subsets == 3;
        let or0 = |number: u8| if three { 0 } else { number };
        let if3 = |number: u8| if three { number } else { 0 };
        let stored = [
            [
                record[4],
                record[5],
                record[6],
                record[7],
                record[8],
                record[9],
                or0(record[10]),
                or0(record[11]),
            ],
            [
                record[12],
                record[13],
                record[14],
                record[15],
                record[16],
                record[17],
                or0(record[18]),
                or0(record[19]),
            ],
            [
                record[20],
                record[21],
                if3(record[10]),
                if3(record[11]),
                if3(record[18]),
                if3(record[19]),
                0,
                0,
            ],
        ];
        let r = &pick(index, ep_ref, &history, &tables.bc7, &zero).0;
        let mut bc7_ep = Bc7Ep {
            ctrl: control,
            ..Default::default()
        };
        // Rows the reference lacks build on its first row.
        let common = subsets.min(usize::from((r.ctrl & 0xff) >> 6));
        let columns = if prec[3] > 0 { 8 } else { 6 };
        for this_index in 0..columns {
            let p = prec[this_index / 2];
            if p == 0 {
                continue;
            }
            let bit_mask = 0xffffu16 << (16 - p);
            for (table_row, current_state) in stored.iter().enumerate().take(subsets) {
                let v = current_state[this_index];
                let residual =
                    (u16::from(v >> 1) ^ (v & 1).wrapping_neg() as i8 as u16) << (16 - p);
                let base =
                    r.rows[if table_row < common { table_row } else { 0 }][this_index] & bit_mask;
                bc7_ep.rows[table_row][this_index] = base.wrapping_add(residual);
            }
        }
        let bit_pattern = BC7_INDEX[chosen_mode];
        let rx = &pick(index, ix_ref, &history, &tables.bc7, &zero).1;
        let mut bc7_ix = Bc7Ix {
            bits: bit_pattern,
            ..Default::default()
        };
        for (set, offsets) in [[22, 24, 26, 28], [12, 14, 16, 20]].into_iter().enumerate() {
            if bit_pattern[set] == 0 {
                continue;
            }
            for (this_index, displacement) in offsets.into_iter().enumerate() {
                for (second, &byte) in record[displacement..displacement + 2].iter().enumerate() {
                    let pair = nibbles(byte, this_index < 3);
                    for (h, &v) in pair.iter().enumerate() {
                        let p = 4 * this_index + 2 * second + h;
                        bc7_ix.ix[set][p] =
                            add_index(v, bit_pattern[set], rx.ix[set][p], rx.bits[set]);
                    }
                }
            }
        }
        history[index % HISTORY] = (bc7_ep, bc7_ix);
        bc7_pack(&bc7_ep, &bc7_ix, prec, block);
    }
    Ok(())
}

fn bc7_pack(bc7_ep: &Bc7Ep, bc7_ix: &Bc7Ix, prec: [u8; 4], raw_bytes: &mut [u8]) {
    let control = bc7_ep.ctrl;
    let chosen_mode = control & 7;
    let subsets = usize::from((control & 0xff) >> 6);
    let piece = usize::from(control >> 8 & 63);
    let rot = usize::from(control >> 3 & 3);
    let mut w = Bits::default();
    w.put(1 << chosen_mode, u32::from(chosen_mode) + 1);
    match chosen_mode {
        0 => w.put(piece as u64, 4),
        1 | 2 | 3 | 7 => w.put(piece as u64, 6),
        4 => {
            w.put(rot as u64, 2);
            w.put(u64::from(control >> 5 & 1), 1);
        }
        5 => w.put(rot as u64, 2),
        _ => {}
    }
    let ends = 2 * subsets;
    let field = |table_row: usize, column: usize, number: u8| {
        u64::from(bc7_ep.rows[table_row][column] >> (16 - number))
    };
    let mut order = [0, 1, 2, 3];
    if rot != 0 {
        order.swap(3, rot - 1);
    }
    for character in order {
        let p = prec[character];
        if p == 0 {
            continue;
        }
        let drop = u32::from(character == 0 && pbits(chosen_mode));
        for index in 0..ends {
            w.put(
                field(index / 2, 2 * character + index % 2, p) >> drop,
                u32::from(p) - drop,
            );
        }
    }
    match chosen_mode {
        1 => (0..subsets).for_each(|table_row| w.put(field(table_row, 0, prec[0]) & 1, 1)),
        this_mode if pbits(this_mode) => {
            (0..ends).for_each(|index| w.put(field(index / 2, index % 2, prec[0]) & 1, 1))
        }
        _ => {}
    }
    let anchors: &[u8] = match subsets {
        2 => &[0, ANCHOR2[piece]],
        3 => &[0, ANCHOR3A[piece], ANCHOR3B[piece]],
        _ => &[0],
    };
    let mut indices = |set: usize| {
        let bit_pattern = bc7_ix.bits[set];
        for (index, &v) in bc7_ix.ix[set].iter().enumerate() {
            let n = u32::from(bit_pattern) - u32::from(anchors.contains(&(index as u8)));
            w.put(u64::from(v as u16), n);
        }
    };
    match chosen_mode {
        4 => {
            indices(1);
            indices(0);
        }
        5 => {
            indices(0);
            indices(1);
        }
        _ => indices(0),
    }
    raw_bytes.copy_from_slice(&w.v.to_le_bytes());
}

// BC6H.

/// Bits of endpoint 0, then of the other endpoints' R, G, B, per mode 1-14.
const BC6_BITS: [[u8; 4]; 15] = [
    [0; 4],
    [10, 5, 5, 5],
    [7, 6, 6, 6],
    [11, 5, 4, 4],
    [11, 4, 5, 4],
    [11, 4, 4, 5],
    [9, 5, 5, 5],
    [8, 6, 5, 5],
    [8, 5, 6, 5],
    [8, 5, 5, 6],
    [6, 6, 6, 6],
    [10, 10, 10, 10],
    [11, 9, 9, 9],
    [12, 8, 8, 8],
    [16, 4, 4, 4],
];
/// Mode code and its width, modes 1-14.
const BC6_CODE: [(u64, u32); 15] = [
    (0, 0),
    (0, 2),
    (1, 2),
    (2, 5),
    (6, 5),
    (10, 5),
    (14, 5),
    (18, 5),
    (22, 5),
    (26, 5),
    (30, 5),
    (3, 5),
    (7, 5),
    (11, 5),
    (15, 5),
];

/// A run of the public BC6H layout: `len` bits of channel `ch` (0-2; 3 is
/// the partition) of endpoint `ep`, from bit `first` up.
#[derive(Clone, Copy)]
struct Run {
    ch: u8,
    ep: u8,
    first: u8,
    len: u8,
}

const fn r(character: u8, ep: u8, first: u8, length: u8) -> Run {
    Run {
        ch: character,
        ep,
        first,
        len: length,
    }
}

const R: u8 = 0;
const G: u8 = 1;
const B: u8 = 2;
const D: Run = r(3, 0, 0, 5);

/// The header after the mode bits, per mode 1-14. Modes 13 and 14 write the
/// high base bits in ascending order (what the console's packer does).
#[rustfmt::skip]
const BC6_LAYOUT: [&[Run]; 15] = [
    &[],
    &[
        r(G, 2, 4, 1), r(B, 2, 4, 1), r(B, 3, 4, 1), r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10),
        r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4), r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4),
        r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5),
        r(B, 3, 3, 1), D,
    ],
    &[
        r(G, 2, 5, 1), r(G, 3, 4, 1), r(G, 3, 5, 1), r(R, 0, 0, 7), r(B, 3, 0, 1), r(B, 3, 1, 1),
        r(B, 2, 4, 1), r(G, 0, 0, 7), r(B, 2, 5, 1), r(B, 3, 2, 1), r(G, 2, 4, 1), r(B, 0, 0, 7),
        r(B, 3, 3, 1), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 6),
        r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 6), r(R, 3, 0, 6), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 5), r(R, 0, 10, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 4), r(G, 0, 10, 1), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 4), r(B, 0, 10, 1),
        r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 1), r(G, 3, 4, 1),
        r(G, 2, 0, 4), r(G, 1, 0, 5), r(G, 0, 10, 1), r(G, 3, 0, 4), r(B, 1, 0, 4), r(B, 0, 10, 1),
        r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 4), r(B, 3, 0, 1), r(B, 3, 2, 1), r(R, 3, 0, 4),
        r(G, 2, 4, 1), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 1), r(B, 2, 4, 1),
        r(G, 2, 0, 4), r(G, 1, 0, 4), r(G, 0, 10, 1), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 5),
        r(B, 0, 10, 1), r(B, 2, 0, 4), r(R, 2, 0, 4), r(B, 3, 1, 1), r(B, 3, 2, 1), r(R, 3, 0, 4),
        r(B, 3, 4, 1), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 9), r(B, 2, 4, 1), r(G, 0, 0, 9), r(G, 2, 4, 1), r(B, 0, 0, 9), r(B, 3, 4, 1),
        r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4), r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4),
        r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5),
        r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 8), r(G, 3, 4, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(B, 3, 2, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(B, 3, 3, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 5),
        r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 6),
        r(R, 3, 0, 6), D,
    ],
    &[
        r(R, 0, 0, 8), r(B, 3, 0, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(G, 2, 5, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(G, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 6), r(G, 3, 0, 4), r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5),
        r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 8), r(B, 3, 1, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(B, 2, 5, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 5),
        r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 6), r(G, 3, 4, 1), r(B, 3, 0, 1), r(B, 3, 1, 1), r(B, 2, 4, 1), r(G, 0, 0, 6),
        r(G, 2, 5, 1), r(B, 2, 5, 1), r(B, 3, 2, 1), r(G, 2, 4, 1), r(B, 0, 0, 6), r(G, 3, 5, 1),
        r(B, 3, 3, 1), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 6),
        r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 6), r(R, 3, 0, 6), D,
    ],
    &[r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 10), r(G, 1, 0, 10), r(B, 1, 0, 10)],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 9), r(R, 0, 10, 1), r(G, 1, 0, 9),
        r(G, 0, 10, 1), r(B, 1, 0, 9), r(B, 0, 10, 1),
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 8), r(R, 0, 10, 2), r(G, 1, 0, 8),
        r(G, 0, 10, 2), r(B, 1, 0, 8), r(B, 0, 10, 2),
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 6), r(G, 1, 0, 4),
        r(G, 0, 10, 6), r(B, 1, 0, 4), r(B, 0, 10, 6),
    ],
];

fn bc6_index_bits(chosen_mode: u8) -> u8 {
    match chosen_mode {
        1..=10 => 3,
        11..=14 => 4,
        _ => 0,
    }
}

fn bc6<'a>(
    records: impl Iterator<Item = &'a [u8]>,
    output: impl Iterator<Item = &'a mut [u8]>,
    dictionary: &[(Bc6Ep, Bc6Ix)],
) -> Result<(), Error> {
    let mut history = vec![(Bc6Ep::default(), Bc6Ix::default()); HISTORY];
    let zero = (
        Bc6Ep::default(),
        Bc6Ix {
            mode: 11,
            ..Default::default()
        },
    );
    let z = |number: u16| (number >> 1) ^ (number & 1).wrapping_neg();
    let wide = |number: u8, this_number: u8| {
        (0..8).fold(0u16, |accumulated, k| {
            accumulated
                | u16::from(number >> k & 1) << (2 * k)
                | u16::from(this_number >> k & 1) << (2 * k + 1)
        })
    };
    for (index, (record, block)) in records.zip(output).enumerate() {
        let (ep_ref, ix_ref) = references(record, true);
        let chosen_mode = record[30].wrapping_add(1);
        if !(1..=14).contains(&chosen_mode) {
            return Err(Error("BC6H mode out of range"));
        }
        let two = chosen_mode < 11;
        let shift = BC6_BITS[usize::from(chosen_mode)].map(|bc6_bit| 16 - u32::from(bc6_bit));
        let e0 = [
            wide(record[4], record[5]),
            wide(record[6], record[7]),
            wide(record[8], record[9]),
        ]
        .map(z);
        let e1 = [
            wide(record[10], record[11]),
            wide(record[12], record[13]),
            wide(record[14], record[15]),
        ]
        .map(z);
        let (e2, e3) = if two {
            (
                [record[16], record[18], record[20]].map(|item| z(item.into())),
                [record[17], record[19], record[21]].map(|item| z(item.into())),
            )
        } else {
            (e0, e1)
        };
        let r = &pick(index, ep_ref, &history, dictionary, &zero).0;
        let mut bc6_ep = Bc6Ep::default();
        // Endpoint 0 at the base precision, the others per channel; the
        // reference is cut by the mask after the sum.
        let bit_mask = |sh: u32| 0xffffu16 << sh;
        for ((e, &r), resource) in bc6_ep.e[0].iter_mut().zip(&r.e[0]).zip(e0) {
            *e = r.wrapping_add(resource << shift[0]) & bit_mask(shift[0]);
        }
        for (this_index, resource) in [e1, e2, e3]
            .iter()
            .enumerate()
            .take(if two { 3 } else { 1 })
        {
            for item in 0..3 {
                bc6_ep.e[this_index + 1][item] = r.e[this_index + 1][item]
                    .wrapping_add(resource[item] << shift[1 + item])
                    & bit_mask(shift[1 + item]);
            }
        }
        if !two {
            for this_index in 0..3 {
                bc6_ep.e[2][this_index] = (bc6_ep.e[0][this_index] >> shift[0]) << shift[1];
            }
            bc6_ep.e[3] = bc6_ep.e[1];
        }
        let rx = &pick(index, ix_ref, &history, dictionary, &zero).1;
        let bit_pattern = bc6_index_bits(chosen_mode);
        let mut bc6_ix = Bc6Ix {
            mode: chosen_mode,
            ..Default::default()
        };
        for this_index in 0..8 {
            for (h, v) in nibbles(record[22 + this_index], this_index < 6)
                .into_iter()
                .enumerate()
            {
                let p = 2 * this_index + h;
                bc6_ix.ix[p] = add_index(v, bit_pattern, rx.ix[p], bc6_index_bits(rx.mode));
            }
        }
        history[index % HISTORY] = (bc6_ep, bc6_ix);
        // Fields: the working value has its top bit flipped.
        let field = |number: usize, this_number: usize| {
            let sh = if number == 0 {
                shift[0]
            } else {
                shift[1 + this_number]
            };
            u64::from((bc6_ep.e[number][this_number] ^ 0x8000) >> sh)
        };
        let mut bits = Bits::default();
        let (code, n) = BC6_CODE[usize::from(chosen_mode)];
        bits.put(code, n);
        let piece = record[31] & 31;
        for run in BC6_LAYOUT[usize::from(chosen_mode)] {
            if run.ch == 3 {
                bits.put(piece.into(), 5);
            } else {
                bits.put(
                    field(run.ep.into(), run.ch.into()) >> run.first,
                    run.len.into(),
                );
            }
        }
        let anchor = if two { ANCHOR2[usize::from(piece)] } else { 0 };
        for (this_index, &v) in bc6_ix.ix.iter().enumerate() {
            let short = this_index == 0 || this_index == usize::from(anchor);
            let wrapping_add_result = (v as u16).wrapping_add(1 << (bit_pattern - 1));
            bits.put(
                wrapping_add_result.into(),
                u32::from(bit_pattern) - u32::from(short),
            );
        }
        block.copy_from_slice(&bits.v.to_le_bytes());
    }
    Ok(())
}
