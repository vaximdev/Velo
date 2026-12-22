//! XMA2, the console's hardware audio codec: mono or stereo WMA Pro frames of
//! 512 samples per channel, packed into 2048-byte packets.
//!
//! A packet starts with a 32-bit header (MSB first): the number of frames
//! that begin in it (6 bits), the number of bits that finish the previous
//! frame before the first new one (15), metadata (3) and how many packets of
//! other streams follow before this stream's next packet (8). Every frame
//! starts with its length in bits (15) and ends with a "more frames" bit.
//!
//! The frame decoder follows FFmpeg's `wmaprodec.c` (LGPL-2.1-or-later, used
//! under GPL-3.0-or-later) restricted to what XMA needs: at most two
//! channels, four subframe sizes (512 down to 128), no LFE channel.

mod tables;

use std::array;
use std::env;
use std::error;
use std::f64::consts::PI;
use std::fmt;
use std::fmt::Formatter;
use std::sync::OnceLock;

use tables::*;

pub const PACKET_BYTES: usize = 2048;
const PACKET_BITS: usize = PACKET_BYTES * 8;
const HEADER_BITS: usize = 32;
/// Samples per channel in one frame.
pub const FRAME_SAMPLES: usize = 512;
/// Samples per channel in one subframe, the unit of skips and loop ends.
pub const SUBFRAME_SAMPLES: usize = 128;
const LENGTH_BITS: u32 = 15;
/// 512 >> 2: the smallest subframe.
const MIN_SUBFRAME: usize = SUBFRAME_SAMPLES;
const BLOCK_SIZES: usize = 3;
const MAX_BANDS: usize = 29;
const MAX_SUBFRAMES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "XMA: {}", self.0)
    }
}

impl error::Error for Error {}

// Packets.

/// A packet's header fields.
#[derive(Debug, Clone, Copy)]
pub struct Packet {
    pub frames: u32,
    pub first_frame_bit: u32,
    pub skip: u32,
}

pub fn packet(raw_bytes: &[u8], index: usize) -> Option<Packet> {
    let begin = index.checked_mul(PACKET_BYTES)?;
    let get_result = raw_bytes.get(begin..)?.get(..4)?;
    let from_be_bytes_result =
        u32::from_be_bytes([get_result[0], get_result[1], get_result[2], get_result[3]]);
    Some(Packet {
        frames: from_be_bytes_result >> 26,
        first_frame_bit: (from_be_bytes_result >> 11) & 0x7fff,
        skip: from_be_bytes_result & 0xff,
    })
}

/// Metadata returned by [`read_frame_into`] and [`read_frame_into_with_cursor`].
#[derive(Debug, Clone, Copy)]
pub struct FrameMeta {
    pub bits: usize,
    /// Bit offset in the buffer where it starts, and where the next frame
    /// starts (`None` when the buffer has no further frame).
    pub start: usize,
    pub next: Option<usize>,
}

/// Cached within-packet frame index from sequential
/// [`read_frame_into_with_cursor`] calls so advancing within a packet is `O(1)`
/// instead of rescanning from `first_frame_bit` on every frame.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketCursor {
    data_ptr: usize,
    data_len: usize,
    expected_bit: Option<usize>,
    packet_index: usize,
    frame_index: Option<u32>,
}

/// One frame's bits gathered out of its packets.
#[derive(Debug, Clone)]
pub struct Frame {
    /// The frame from its length field on, MSB first.
    pub data: Vec<u8>,
    pub bits: usize,
    /// Bit offset in the buffer where it starts, and where the next frame
    /// starts (`None` when the buffer has no further frame).
    pub start: usize,
    pub next: Option<usize>,
}

/// Bit positions in a buffer of packets, skipping each packet's header and
/// the packets of other streams.
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn bit(&mut self) -> Option<u32> {
        if self.pos.is_multiple_of(PACKET_BITS) {
            // Leaving a packet: jump over the other streams' packets.
            let previous = self.pos / PACKET_BITS;
            if previous > 0 {
                let skip = packet(self.data, previous - 1)?.skip as usize;
                self.pos = (previous + skip) * PACKET_BITS;
            }
            self.pos += HEADER_BITS;
        }
        let byte = *self.data.get(self.pos / 8)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(bit as u32)
    }

    #[inline(always)]
    fn bits(&mut self, number: u32) -> Option<u32> {
        if number == 0 {
            return Some(0);
        }
        let in_packet = self.pos % PACKET_BITS;
        if number <= 24
            && in_packet > 0
            && in_packet + (number as usize) <= PACKET_BITS
            && let Some(chunk) = self.data.get((self.pos >> 3)..(self.pos >> 3) + 4)
        {
            let shift = self.pos & 7;
            let raw_value = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            self.pos += number as usize;
            return Some((raw_value << shift) >> (32 - number));
        }
        (0..number).try_fold(0, |v, _| Some(v << 1 | self.bit()?))
    }

    /// A payload byte, MSB first. At a packet edge the individual bits
    /// may be separated by a header and other streams' packets.
    #[cfg(test)]
    fn byte(&mut self) -> Option<u8> {
        let in_packet = self.pos % PACKET_BITS;
        if in_packet == 0 || in_packet > PACKET_BITS - 8 {
            return self.bits(8).map(|item| item as u8);
        }
        let location = self.pos / 8;
        let shift = self.pos % 8;
        let first = *self.data.get(location)?;
        let byte = if shift == 0 {
            first
        } else {
            (first << shift) | (self.data.get(location + 1)? >> (8 - shift))
        };
        self.pos += 8;
        Some(byte)
    }
}

/// Reads the frame starting at bit `start` into `out` (cleared and reused),
/// returning its length and next-frame offset.
pub fn read_frame_into(raw_bytes: &[u8], begin: usize, output: &mut Vec<u8>) -> Option<FrameMeta> {
    read_frame_into_inner(raw_bytes, begin, output, None).map(|(metadata, _)| metadata)
}

/// Sequential variant of [`read_frame_into`] that carries the within-packet
/// frame index in `cursor` across consecutive frames, avoiding `O(frames^2)`
/// rescans per packet while matching [`read_frame_into`] identically on seeks
/// or buffer changes.
pub fn read_frame_into_with_cursor(
    raw_bytes: &[u8],
    begin: usize,
    output: &mut Vec<u8>,
    cursor: &mut PacketCursor,
) -> Option<FrameMeta> {
    let packet_index = begin / PACKET_BITS;
    let known_index = if cursor.data_ptr == raw_bytes.as_ptr() as usize
        && cursor.data_len == raw_bytes.len()
        && cursor.expected_bit == Some(begin)
        && cursor.packet_index == packet_index
    {
        cursor.frame_index
    } else {
        None
    };
    let Some((metadata, next_frame_index)) =
        read_frame_into_inner(raw_bytes, begin, output, known_index)
    else {
        *cursor = PacketCursor::default();
        return None;
    };
    *cursor = match metadata.next {
        Some(next_bit) => {
            let next_packet = next_bit / PACKET_BITS;
            PacketCursor {
                data_ptr: raw_bytes.as_ptr() as usize,
                data_len: raw_bytes.len(),
                expected_bit: Some(next_bit),
                packet_index: next_packet,
                frame_index: if next_packet == packet_index {
                    next_frame_index
                } else {
                    None
                },
            }
        }
        None => PacketCursor::default(),
    };
    Some(metadata)
}

fn read_frame_into_inner(
    raw_bytes: &[u8],
    begin: usize,
    output: &mut Vec<u8>,
    known_index: Option<u32>,
) -> Option<(FrameMeta, Option<u32>)> {
    output.clear();
    let mut cursor = Cursor {
        data: raw_bytes,
        pos: begin,
    };
    let bit_pattern = cursor.bits(LENGTH_BITS)? as usize;
    if bit_pattern <= LENGTH_BITS as usize || bit_pattern == 0x7fff {
        return None;
    }
    let need = bit_pattern.div_ceil(8);
    output.reserve(need);
    let mut cursor = Cursor {
        data: raw_bytes,
        pos: begin,
    };
    let mut rem_bytes = bit_pattern / 8;
    while rem_bytes > 0 {
        let in_packet = cursor.pos % PACKET_BITS;
        if in_packet == 0 {
            let previous = cursor.pos / PACKET_BITS;
            if previous > 0 {
                let skip = packet(raw_bytes, previous - 1)?.skip as usize;
                cursor.pos = (previous + skip) * PACKET_BITS;
            }
            cursor.pos += HEADER_BITS;
        }
        let in_packet = cursor.pos % PACKET_BITS;
        let avail_bytes = (PACKET_BITS - in_packet) / 8;
        if avail_bytes == 0 {
            output.push(cursor.bits(8)? as u8);
            rem_bytes -= 1;
            continue;
        }
        let n = rem_bytes.min(avail_bytes);
        let location = cursor.pos / 8;
        let shift = cursor.pos & 7;
        if shift == 0 {
            output.extend_from_slice(raw_bytes.get(location..location + n)?);
        } else {
            let source = raw_bytes.get(location..location + n + 1)?;
            let rshift = 8 - shift;
            let mut finished = 0;
            while finished + 8 <= n {
                let data_word =
                    u64::from_be_bytes(source[finished..finished + 8].try_into().unwrap());
                let extra = u64::from(source[finished + 8]) >> rshift;
                output.extend_from_slice(&((data_word << shift) | extra).to_be_bytes());
                finished += 8;
            }
            output.extend(
                source[finished..]
                    .windows(2)
                    .map(|pair| (pair[0] << shift) | (pair[1] >> rshift)),
            );
        }
        cursor.pos += n * 8;
        rem_bytes -= n;
    }
    let tail = (bit_pattern % 8) as u32;
    if tail != 0 {
        output.push((cursor.bits(tail)? << (8 - tail)) as u8);
    }
    let finish = cursor.pos;
    let (following, next_frame_index) = next_frame_indexed(raw_bytes, begin, finish, known_index);
    Some((
        FrameMeta {
            bits: bit_pattern,
            start: begin,
            next: following,
        },
        next_frame_index,
    ))
}

/// Reads the frame starting at bit `start` (a frame start inside a packet's
/// payload) of `data`, a buffer of whole packets of one stream.
pub fn read_frame(raw_bytes: &[u8], begin: usize) -> Option<Frame> {
    let mut output = Vec::new();
    let metadata = read_frame_into(raw_bytes, begin, &mut output)?;
    Some(Frame {
        data: output,
        bits: metadata.bits,
        start: metadata.start,
        next: metadata.next,
    })
}

/// Where the frame after the one at `start`..`end` begins: right after it,
/// unless it was the last frame to begin in its packet and the rest of that
/// packet is padding.
fn next_frame_indexed(
    raw_bytes: &[u8],
    begin: usize,
    finish: usize,
    known_index: Option<u32>,
) -> (Option<usize>, Option<u32>) {
    let index = begin / PACKET_BITS;
    let Some(header) = packet(raw_bytes, index) else {
        return (None, None);
    };
    let first_frame_at = index * PACKET_BITS + HEADER_BITS + header.first_frame_bit as usize;
    let number = if let Some(known) = known_index {
        known
    } else {
        let mut location = first_frame_at;
        let mut number = 0u32;
        let packet_end = (index + 1) * PACKET_BITS;
        while location < begin {
            let bit_pattern = if location + LENGTH_BITS as usize <= packet_end
                && let Some(chunk) = raw_bytes.get(location >> 3..(location >> 3) + 4)
            {
                let raw_value = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                ((raw_value << (location & 7)) >> (32 - LENGTH_BITS)) as usize
            } else {
                let mut cursor = Cursor {
                    data: raw_bytes,
                    pos: location,
                };
                let Some(bit_pattern) = cursor.bits(LENGTH_BITS) else {
                    return (None, None);
                };
                bit_pattern as usize
            };
            // The same rule as `read_frame_into`: a length that does not cover its
            // own field is not a frame, and `0x7fff` is the end-of-packet sentinel.
            // A zero length would never move `at`, so a damaged packet would loop
            // here for good.
            if bit_pattern <= LENGTH_BITS as usize || bit_pattern == 0x7fff {
                return (None, None);
            }
            location += bit_pattern;
            number += 1;
        }
        number
    };
    let latest = number + 1 >= header.frames;
    let mut finish = finish;
    let end_packet = finish / PACKET_BITS;
    // A frame that ends in a packet where no frame begins (the tail of a frame
    // that crossed packets, then padding) is the last one before the next
    // packet that has frames.
    let ends_in_packet_without_frames =
        if end_packet != index && !finish.is_multiple_of(PACKET_BITS) {
            let Some(p) = packet(raw_bytes, end_packet) else {
                return (None, None);
            };
            p.frames == 0
        } else {
            false
        };
    let jumped = finish.is_multiple_of(PACKET_BITS)
        || (latest && end_packet == index)
        || ends_in_packet_without_frames;
    if jumped {
        // The next frame begins in the next packet of this stream that has one;
        // a packet with none (a frame spans all of it) holds no start.
        let last_packet = (finish - 1) / PACKET_BITS;
        let skip = if last_packet == index {
            header.skip
        } else {
            let Some(p) = packet(raw_bytes, last_packet) else {
                return (None, None);
            };
            p.skip
        } as usize;
        let mut following = last_packet + 1 + skip;
        let Some(mut header) = packet(raw_bytes, following) else {
            return (None, None);
        };
        while header.frames == 0 {
            following += 1 + header.skip as usize;
            let Some(next_header) = packet(raw_bytes, following) else {
                return (None, None);
            };
            header = next_header;
        }
        finish = following * PACKET_BITS + HEADER_BITS + header.first_frame_bit as usize;
    }
    let following = (finish / 8 < raw_bytes.len()).then_some(finish);
    let next_cursor_index = (!jumped && end_packet == index && begin >= first_frame_at)
        .then(|| number.checked_add(1))
        .flatten();
    (following, next_cursor_index)
}

// Bitstream reading inside a frame.

struct Bits<'a> {
    data: &'a [u8],
    byte_pos: usize,
    cache: u64,
    avail: u32,
    end: usize,
}

impl<'a> Bits<'a> {
    fn new(raw_bytes: &'a [u8], finish: usize) -> Self {
        Self {
            data: raw_bytes,
            byte_pos: 0,
            cache: 0,
            avail: 0,
            end: finish,
        }
    }

    #[inline(always)]
    fn refill(&mut self) {
        debug_assert!(self.avail <= 32);
        let data_word = match self.data.get(self.byte_pos..self.byte_pos + 4) {
            Some(raw_bytes) => u32::from_be_bytes(raw_bytes.try_into().unwrap()),
            None => self.tail(),
        };
        self.cache |= u64::from(data_word) << (32 - self.avail);
        self.byte_pos += 4;
        self.avail += 32;
    }

    #[cold]
    #[inline(never)]
    fn tail(&self) -> u32 {
        let raw_bytes = self.data.get(self.byte_pos..).unwrap_or_default();
        let mut data_word = [0; 4];
        data_word[..raw_bytes.len()].copy_from_slice(raw_bytes);
        u32::from_be_bytes(data_word)
    }

    #[inline(always)]
    fn peek32(&mut self) -> u32 {
        if self.avail < 32 {
            self.refill();
        }
        (self.cache >> 32) as u32
    }

    #[inline(always)]
    fn consume(&mut self, number: u32) {
        debug_assert!(number <= 32 && number <= self.avail);
        self.cache <<= number;
        self.avail -= number;
    }

    fn skip(&mut self, number: usize) {
        let position = self.consumed() + number;
        self.byte_pos = position / 8;
        self.cache = 0;
        self.avail = 0;
        if !position.is_multiple_of(8) {
            self.refill();
            self.consume((position % 8) as u32);
        }
    }

    #[inline(always)]
    fn read(&mut self, number: u32) -> u32 {
        if number == 0 {
            return 0;
        }
        if self.avail < number {
            self.refill();
        }
        let v = (self.cache >> (64 - number)) as u32;
        self.consume(number);
        v
    }

    #[inline(always)]
    fn bit(&mut self) -> bool {
        self.read(1) != 0
    }

    #[inline(always)]
    fn signed(&mut self, number: u32) -> i32 {
        ((self.read(number) << (32 - number)) as i32) >> (32 - number)
    }

    fn consumed(&self) -> usize {
        self.byte_pos * 8 - self.avail as usize
    }

    fn overread(&self) -> bool {
        self.consumed() > self.end
    }
}

/// First-level VLC lookup width in bits (2048 entries x 4 bytes = 8 KiB/table).
const VLC_PRIMARY_BITS: usize = 11;
const VLC_SUBTABLE_FLAG: u32 = 0x8000_0000;
const VLC_SYM_BIAS: i32 = 128;

/// A two-level O(1) prefix code table built like FFmpeg's `ff_vlc_init_from_lengths`:
/// codes are handed out in table order, each the next free one of its length.
struct Vlc {
    /// Packed primary entries: leaf `(len << 24) | ((sym + VLC_SYM_BIAS) & 0x00ff_ffff)`,
    /// or subtable `VLC_SUBTABLE_FLAG | (sub_bits << 24) | (base & 0x00ff_ffff)`.
    primary: [u32; 1 << VLC_PRIMARY_BITS],
    sub: Vec<u32>,
    #[cfg(test)]
    codes: Vec<(u32, u8, i32)>,
}

impl Vlc {
    fn new(entries: impl Iterator<Item = (i32, u8)>) -> Vlc {
        let mut code = 0u64;
        let mut codes = Vec::new();
        for (symbol, length) in entries {
            codes.push((code as u32, length, symbol));
            code += 1 << (32 - length);
        }
        let mut primary = [0u32; 1 << VLC_PRIMARY_BITS];
        let mut sub = Vec::new();
        let pack_leaf = |sym: i32, length: u8| -> u32 {
            debug_assert!(length > 0 && length < 64);
            let biased = sym + VLC_SYM_BIAS;
            debug_assert!((0..0x0100_0000).contains(&biased));
            (u32::from(length) << 24) | (biased as u32)
        };
        let code_count = codes.len();
        let bucket_shift = 32 - VLC_PRIMARY_BITS;
        let mut index = 0usize;
        for (this_index, slot) in primary.iter_mut().enumerate() {
            let low = (this_index as u64) << bucket_shift;
            let high = ((this_index + 1) as u64) << bucket_shift;
            while index + 1 < code_count && u64::from(codes[index + 1].0) <= low {
                index += 1;
            }
            let next_start = if index + 1 < code_count {
                u64::from(codes[index + 1].0)
            } else {
                1u64 << 32
            };
            if next_start >= high {
                *slot = pack_leaf(codes[index].2, codes[index].1);
                continue;
            }
            let mut j = index;
            let mut maximum_length = 0u8;
            while j < code_count && u64::from(codes[j].0) < high {
                maximum_length = maximum_length.max(codes[j].1);
                j += 1;
            }
            let sub_bits = usize::from(maximum_length) - VLC_PRIMARY_BITS;
            let sub_length = 1usize << sub_bits;
            let base = sub.len();
            sub.resize(base + sub_length, 0);
            let sub_shift = 32 - usize::from(maximum_length);
            let mut k = index;
            while k < j {
                let begin = u64::from(codes[k].0).max(low);
                let finish = if k + 1 < code_count {
                    u64::from(codes[k + 1].0)
                } else {
                    1u64 << 32
                }
                .min(high);
                let first = ((begin - low) >> sub_shift) as usize;
                let second = ((finish - low) >> sub_shift) as usize;
                let record = pack_leaf(codes[k].2, codes[k].1);
                sub[base + first..base + second].fill(record);
                k += 1;
            }
            *slot = VLC_SUBTABLE_FLAG | ((sub_bits as u32) << 24) | (base as u32);
        }
        Vlc {
            primary,
            sub,
            #[cfg(test)]
            codes,
        }
    }

    #[inline(always)]
    fn read(&self, bit_pattern: &mut Bits) -> i32 {
        let peek32_result = bit_pattern.peek32();
        let p = (peek32_result >> (32 - VLC_PRIMARY_BITS)) as usize;
        let mut e = self.primary[p];
        if e & VLC_SUBTABLE_FLAG != 0 {
            let sub_bits = (e >> 24) & 0x7f;
            let base = (e & 0x00ff_ffff) as usize;
            let index = ((peek32_result << VLC_PRIMARY_BITS) >> (32 - sub_bits)) as usize;
            e = self.sub[base + index];
        }
        bit_pattern.consume(e >> 24);
        (e & 0x00ff_ffff) as i32 - VLC_SYM_BIAS
    }
}

struct Codes {
    scale: Vlc,
    scale_rl: Vlc,
    coef: [Vlc; 2],
    vec4: Vlc,
    vec2: Vlc,
    vec1: Vlc,
}

fn codes() -> &'static Codes {
    static CODES: OnceLock<Codes> = OnceLock::new();
    CODES.get_or_init(|| {
        let pairs = |t: &'static [(u16, u8)], displacement: i32| {
            Vlc::new(
                t.iter()
                    .map(move |&(item, this_item)| (item as i32 + displacement, this_item)),
            )
        };
        Codes {
            scale: pairs(&SCALE, -60),
            scale_rl: pairs(&SCALE_RL, 0),
            coef: [
                Vlc::new(
                    COEF0_SYMS
                        .iter()
                        .zip(COEF0_LENS)
                        .map(|(&coef0_sym, coef0_length)| (coef0_sym as i32, coef0_length)),
                ),
                pairs(&COEF1, 0),
            ],
            vec4: Vlc::new(
                VEC4_SYMS
                    .iter()
                    .zip(VEC4_LENS)
                    .map(|(&vec4_sym, vec4_length)| (vec4_sym as i32 - 1, vec4_length)),
            ),
            vec2: pairs(&VEC2, -1),
            vec1: pairs(&VEC1, 0),
        }
    })
}

/// `ff_wma_get_large_val`.
fn large_value(bit_pattern: &mut Bits) -> u32 {
    let mut n = 8;
    if bit_pattern.bit() {
        n += 8;
        if bit_pattern.bit() {
            n += 8;
            if bit_pattern.bit() {
                n += 7;
            }
        }
    }
    bit_pattern.read(n)
}

fn log2(number: usize) -> u32 {
    usize::BITS - 1 - number.max(1).leading_zeros()
}

// The inverse transform.

/// Half-length inverse MDCT as FFmpeg defines it (`av_tx` MDCT, inverse):
/// `n` coefficients to the middle `n` samples of the 2n-sample window,
/// negated and scaled by `scale`. Computed as a DCT-IV through an
/// n/2-point complex FFT.
///
/// The rotations come from [`Rotations`], built once per subframe size, so
/// a subframe costs no sines or cosines and no allocation.
fn imdct_half_into(input: &[f32], output: &mut [f32], factor: f32, scratch: &mut ImdctScratch) {
    #[cfg(target_arch = "x86_64")]
    if let Some(rotations) = simd_rotations(input.len()) {
        // SAFETY: simd_rotations requires AVX2 and FMA and accepts only the
        // three decoder block sizes supported by the fixed-size FFT buffers.
        unsafe { imdct_half_avx2(input, output, factor, rotations, &mut scratch.narrow) };
        return;
    }
    imdct_half_scalar_into(input, output, factor, &mut scratch.wide);
}

#[cfg(test)]
fn imdct_half(input: &[f32], output: &mut [f32], factor: f32) {
    imdct_half_into(input, output, factor, &mut ImdctScratch::new());
}

#[cfg(test)]
fn imdct_half_scalar(input: &[f32], output: &mut [f32], factor: f32) {
    imdct_half_scalar_into(input, output, factor, &mut ImdctScratch::new().wide);
}

const IMDCT_HALF_MAX: usize = FRAME_SAMPLES / 2;

#[derive(Clone)]
struct ImdctScratch {
    narrow: [[f32; IMDCT_HALF_MAX]; 2],
    wide: [[f64; IMDCT_HALF_MAX]; 2],
}

impl ImdctScratch {
    fn new() -> Self {
        Self {
            narrow: [[0.0; IMDCT_HALF_MAX]; 2],
            wide: [[0.0; IMDCT_HALF_MAX]; 2],
        }
    }
}

fn imdct_half_scalar_into(
    input: &[f32],
    output: &mut [f32],
    factor: f32,
    scratch: &mut [[f64; IMDCT_HALF_MAX]; 2],
) {
    let n = input.len();
    if n < 2 {
        return;
    }
    let m = n / 2;
    let assembled;
    let rotations = match rotations().get(log2(n).wrapping_sub(7) as usize) {
        Some(r) if r.pre_re.len() == m => r,
        _ => {
            assembled = Rotations::new(n);
            &assembled
        }
    };
    if m > IMDCT_HALF_MAX {
        imdct_half_heap(input, output, factor, rotations, m);
        return;
    }
    let [re, im] = scratch;
    imdct_half_inner(input, output, factor, rotations, &mut re[..m], &mut im[..m]);
}

#[cold]
#[inline(never)]
fn imdct_half_heap(
    input: &[f32],
    output: &mut [f32],
    factor: f32,
    rotations: &Rotations,
    number: usize,
) {
    let mut re = vec![0f64; number];
    let mut im = vec![0f64; number];
    imdct_half_inner(input, output, factor, rotations, &mut re, &mut im);
}

#[inline(always)]
fn imdct_half_inner(
    input: &[f32],
    output: &mut [f32],
    factor: f32,
    rotations: &Rotations,
    re: &mut [f64],
    im: &mut [f64],
) {
    let m = re.len();
    let n = m * 2;
    let input = &input[..n];
    let output = &mut output[..n];
    let im = &mut im[..m];
    // Pre-rotation, each point stored at its bit-reversed place, which is
    // where the FFT's input permutation would move it.
    let pre = rotations
        .pre_re
        .iter()
        .zip(&rotations.pre_im)
        .zip(&rotations.reversed);
    for ((front, back), ((&c, &s), &destination)) in input
        .chunks_exact(2)
        .zip(input.chunks_exact(2).rev())
        .zip(pre)
    {
        let (left, right) = (front[0] as f64, back[1] as f64);
        let destination = destination as usize;
        re[destination] = left * c - right * s;
        im[destination] = left * s + right * c;
    }
    rotations.butterflies(re, im);
    if m.is_multiple_of(2) {
        let half = m / 2;
        let (out_low, out_high) = output.split_at_mut(m);
        let (re0, re1) = re.split_at(half);
        let (im0, im1) = im.split_at(half);
        let (pr0, pr1) = rotations.post_re[..m].split_at(half);
        let (pi0, pi1) = rotations.post_im[..m].split_at(half);
        for ((((low, high), (&re_k, &im_k)), &c), &s) in out_low
            .chunks_exact_mut(2)
            .zip(out_high.chunks_exact_mut(2).rev())
            .zip(re0.iter().zip(im0))
            .zip(pr0)
            .zip(pi0)
        {
            let (wr, wi) = (re_k * c - im_k * s, re_k * s + im_k * c);
            // DCT-IV: c[2k] = Re, c[n-1-2k] = -Im; output j is c[n-1-j].
            high[1] = (wr as f32) * factor;
            low[0] = -(wi as f32) * factor;
        }
        for ((((high, low), (&re_k, &im_k)), &c), &s) in out_high
            .chunks_exact_mut(2)
            .zip(out_low.chunks_exact_mut(2).rev())
            .zip(re1.iter().zip(im1))
            .zip(pr1)
            .zip(pi1)
        {
            let (wr, wi) = (re_k * c - im_k * s, re_k * s + im_k * c);
            low[1] = (wr as f32) * factor;
            high[0] = -(wi as f32) * factor;
        }
    } else {
        let post = rotations.post_re.iter().zip(&rotations.post_im);
        for (index, ((&re_k, &im_k), (&c, &s))) in re.iter().zip(im.iter()).zip(post).enumerate() {
            let (wr, wi) = (re_k * c - im_k * s, re_k * s + im_k * c);
            output[n - 1 - 2 * index] = (wr as f32) * factor;
            output[2 * index] = -(wi as f32) * factor;
        }
    }
}

/// Everything [`imdct_half`] needs for one size `n` that does not depend on
/// the coefficients: the pre-rotation `exp(-iπk/n)` and post-rotation
/// `exp(-iπ(4k+1)/4n)` of each of the n/2 FFT points, the FFT's bit-reversed
/// order and its butterfly rotations. Each value is computed with the same
/// expression (for the butterflies the same running product) the transform
/// used to work out on every call, so it gives the same bits.
struct Rotations {
    pre_re: Vec<f64>,
    pre_im: Vec<f64>,
    post_re: Vec<f64>,
    post_im: Vec<f64>,
    /// Where the bit-reversal permutation puts each point.
    reversed: Vec<u16>,
    /// The butterfly rotations of every stage, the stage of length `len`
    /// starting at `len / 2 - 1`.
    twiddle_re: Vec<f64>,
    twiddle_im: Vec<f64>,
}

impl Rotations {
    fn new(number: usize) -> Rotations {
        let m = number / 2;
        let (pre_re, pre_im) = (0..m)
            .map(|index| {
                let (s, c) = (-PI * index as f64 / number as f64).sin_cos();
                (c, s)
            })
            .unzip();
        let (post_re, post_im) = (0..m)
            .map(|index| {
                let (s, c) = (-PI * (4 * index + 1) as f64 / (4 * number) as f64).sin_cos();
                (c, s)
            })
            .unzip();
        // The swaps of the in-place bit-reversal, applied to the identity.
        let mut reversed: Vec<u16> = (0..m as u16).collect();
        let mut j = 0;
        for index in 1..m {
            let mut bit = m >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j |= bit;
            if index < j {
                reversed.swap(index, j);
            }
        }
        let mut twiddle_re = Vec::with_capacity(m.saturating_sub(1));
        let mut twiddle_im = Vec::with_capacity(m.saturating_sub(1));
        let mut length = 2;
        while length <= m {
            let (ws, wc) = (-2.0 * PI / length as f64).sin_cos();
            let (mut cr, mut ci) = (1.0, 0.0);
            for _ in 0..length / 2 {
                twiddle_re.push(cr);
                twiddle_im.push(ci);
                (cr, ci) = (cr * wc - ci * ws, cr * ws + ci * wc);
            }
            length <<= 1;
        }
        Rotations {
            pre_re,
            pre_im,
            post_re,
            post_im,
            reversed,
            twiddle_re,
            twiddle_im,
        }
    }

    /// The butterfly stages of an in-place radix-2 forward DFT
    /// (`exp(-2πi nk/N)`) on points already in bit-reversed order.
    fn butterflies(&self, re: &mut [f64], im: &mut [f64]) {
        let m = re.len().min(im.len());
        if m < 2 {
            return;
        }
        let re = &mut re[..m];
        let im = &mut im[..m];
        // Stage len = 2 (half = 1): twiddle is (1.0, 0.0).
        for (rc, ic) in re.chunks_exact_mut(2).zip(im.chunks_exact_mut(2)) {
            let (ar, br) = (rc[0], rc[1]);
            let (ai, bi) = (ic[0], ic[1]);
            rc[0] = ar + br;
            rc[1] = ar - br;
            ic[0] = ai + bi;
            ic[1] = ai - bi;
        }
        let mut length = 4;
        if length <= m {
            // Stage len = 4 (half = 2): two butterflies per block.
            let (cr0, ci0) = (self.twiddle_re[1], self.twiddle_im[1]);
            let (cr1, ci1) = (self.twiddle_re[2], self.twiddle_im[2]);
            for (rc, ic) in re.chunks_exact_mut(4).zip(im.chunks_exact_mut(4)) {
                let (tr0, ti0) = (rc[2] * cr0 - ic[2] * ci0, rc[2] * ci0 + ic[2] * cr0);
                let (tr1, ti1) = (rc[3] * cr1 - ic[3] * ci1, rc[3] * ci1 + ic[3] * cr1);
                let (ar0, ai0) = (rc[0], ic[0]);
                let (ar1, ai1) = (rc[1], ic[1]);
                rc[0] = ar0 + tr0;
                ic[0] = ai0 + ti0;
                rc[2] = ar0 - tr0;
                ic[2] = ai0 - ti0;
                rc[1] = ar1 + tr1;
                ic[1] = ai1 + ti1;
                rc[3] = ar1 - tr1;
                ic[3] = ai1 - ti1;
            }
            length = 8;
        }
        while length <= m {
            let half = length / 2;
            let wr = &self.twiddle_re[half - 1..][..half];
            let wi = &self.twiddle_im[half - 1..][..half];
            for (rc, ic) in re.chunks_exact_mut(length).zip(im.chunks_exact_mut(length)) {
                let (are, bre) = rc.split_at_mut(half);
                let (aim, bim) = ic.split_at_mut(half);
                butterfly_block(are, aim, bre, bim, wr, wi);
            }
            length <<= 1;
        }
    }
}

/// One block of butterflies: `a + w·b` into `a`, `a − w·b` into `b`.
#[inline(always)]
fn butterfly_block(
    are: &mut [f64],
    aim: &mut [f64],
    bre: &mut [f64],
    bim: &mut [f64],
    wr: &[f64],
    wi: &[f64],
) {
    let length = are
        .len()
        .min(aim.len())
        .min(bre.len())
        .min(bim.len())
        .min(wr.len())
        .min(wi.len());
    let are = &mut are[..length];
    let aim = &mut aim[..length];
    let bre = &mut bre[..length];
    let bim = &mut bim[..length];
    let wr = &wr[..length];
    let wi = &wi[..length];
    for index in 0..length {
        let (ar, ai) = (are[index], aim[index]);
        let (br, bi) = (bre[index], bim[index]);
        let (cr, ci) = (wr[index], wi[index]);
        let (tr, ti) = (br * cr - bi * ci, br * ci + bi * cr);
        bre[index] = ar - tr;
        bim[index] = ai - ti;
        are[index] = ar + tr;
        aim[index] = ai + ti;
    }
}

/// [`Rotations`] for subframes of 128, 256 and 512 samples.
fn rotations() -> &'static [Rotations; 3] {
    static ROTATIONS: OnceLock<[Rotations; 3]> = OnceLock::new();
    ROTATIONS.get_or_init(|| {
        [
            Rotations::new(128),
            Rotations::new(256),
            Rotations::new(512),
        ]
    })
}

#[cfg(target_arch = "x86_64")]
struct SimdRotations {
    pre_re: Vec<f32>,
    pre_im: Vec<f32>,
    post_re: Vec<f32>,
    post_im: Vec<f32>,
    reversed: Vec<u16>,
    twiddle_re: Vec<f32>,
    twiddle_im: Vec<f32>,
}

#[cfg(target_arch = "x86_64")]
fn simd_rotations(number: usize) -> Option<&'static SimdRotations> {
    static SIMD: OnceLock<Option<[SimdRotations; 3]>> = OnceLock::new();
    let i = match number {
        128 => 0,
        256 => 1,
        512 => 2,
        _ => return None,
    };
    let tables = SIMD.get_or_init(|| {
        (env::var("VELO_XMA_SIMD").as_deref() != Ok("0")
            && std::is_x86_feature_detected!("avx2")
            && std::is_x86_feature_detected!("fma"))
        .then(|| rotations().each_ref().map(SimdRotations::from))
    });
    Some(&tables.as_ref()?[i])
}

#[cfg(target_arch = "x86_64")]
impl From<&Rotations> for SimdRotations {
    fn from(rotations: &Rotations) -> Self {
        let narrow = |values: &[f64]| values.iter().map(|&value| value as f32).collect();
        Self {
            pre_re: narrow(&rotations.pre_re),
            pre_im: narrow(&rotations.pre_im),
            post_re: narrow(&rotations.post_re),
            post_im: narrow(&rotations.post_im),
            reversed: rotations.reversed.clone(),
            twiddle_re: narrow(&rotations.twiddle_re),
            twiddle_im: narrow(&rotations.twiddle_im),
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn imdct_half_avx2(
    input: &[f32],
    output: &mut [f32],
    factor: f32,
    rotations: &SimdRotations,
    scratch: &mut [[f32; IMDCT_HALF_MAX]; 2],
) {
    use std::arch::x86_64::*;
    let n = input.len();
    let half = n / 2;
    let output = &mut output[..n];
    let [re, im] = scratch;
    let (re, im) = (&mut re[..half], &mut im[..half]);

    // Pair the even inputs with the reversed odds. Scatter to bit-reversed
    // positions once, at the end of the pre-rotation.
    let evens = _mm256_setr_epi32(0, 2, 4, 6, 0, 2, 4, 6);
    let rev_odds = _mm256_setr_epi32(7, 5, 3, 1, 7, 5, 3, 1);
    for index in (0..half).step_by(8) {
        let low = index * 2;
        let high = n - low - 16;
        let (mut vr, mut vi) = ([0.0; 8], [0.0; 8]);
        // SAFETY: decoder sizes are divisible by 16, so every load here
        // has eight elements left. Each temporary holds all eight lanes.
        unsafe {
            let a0 = _mm256_permutevar8x32_ps(_mm256_loadu_ps(input.as_ptr().add(low)), evens);
            let a1 = _mm256_permutevar8x32_ps(_mm256_loadu_ps(input.as_ptr().add(low + 8)), evens);
            let b0 =
                _mm256_permutevar8x32_ps(_mm256_loadu_ps(input.as_ptr().add(high + 8)), rev_odds);
            let b1 = _mm256_permutevar8x32_ps(_mm256_loadu_ps(input.as_ptr().add(high)), rev_odds);
            let call_result = _mm256_blend_ps::<0xf0>(a0, a1);
            let result = _mm256_blend_ps::<0xf0>(b0, b1);
            let outcome = _mm256_loadu_ps(rotations.pre_re.as_ptr().add(index));
            let s = _mm256_loadu_ps(rotations.pre_im.as_ptr().add(index));
            _mm256_storeu_ps(
                vr.as_mut_ptr(),
                _mm256_fmsub_ps(call_result, outcome, _mm256_mul_ps(result, s)),
            );
            _mm256_storeu_ps(
                vi.as_mut_ptr(),
                _mm256_fmadd_ps(call_result, s, _mm256_mul_ps(result, outcome)),
            );
        }
        for (lane, &destination) in rotations.reversed[index..index + 8].iter().enumerate() {
            re[destination as usize] = vr[lane];
            im[destination as usize] = vi[lane];
        }
    }

    // Fuse the first two radix-2 stages. The second stage uses 1 and -i.
    for (r, i) in re.chunks_exact_mut(4).zip(im.chunks_exact_mut(4)) {
        let (r0, r1, r2, r3) = (r[0] + r[1], r[0] - r[1], r[2] + r[3], r[2] - r[3]);
        let (i0, i1, i2, i3) = (i[0] + i[1], i[0] - i[1], i[2] + i[3], i[2] - i[3]);
        r.copy_from_slice(&[r0 + r2, r1 + i3, r0 - r2, r1 - i3]);
        i.copy_from_slice(&[i0 + i2, i1 - r3, i0 - i2, i1 + r3]);
    }

    // The 8-point stage has four lanes per half.
    for (r, i) in re.chunks_exact_mut(8).zip(im.chunks_exact_mut(8)) {
        // SAFETY: there are four floats in every half and twiddle indices 3..7.
        unsafe {
            let ar = _mm_loadu_ps(r.as_ptr());
            let ai = _mm_loadu_ps(i.as_ptr());
            let br = _mm_loadu_ps(r.as_ptr().add(4));
            let bi = _mm_loadu_ps(i.as_ptr().add(4));
            let wr = _mm_loadu_ps(rotations.twiddle_re.as_ptr().add(3));
            let wi = _mm_loadu_ps(rotations.twiddle_im.as_ptr().add(3));
            let tr = _mm_fmsub_ps(br, wr, _mm_mul_ps(bi, wi));
            let ti = _mm_fmadd_ps(br, wi, _mm_mul_ps(bi, wr));
            _mm_storeu_ps(r.as_mut_ptr(), _mm_add_ps(ar, tr));
            _mm_storeu_ps(i.as_mut_ptr(), _mm_add_ps(ai, ti));
            _mm_storeu_ps(r.as_mut_ptr().add(4), _mm_sub_ps(ar, tr));
            _mm_storeu_ps(i.as_mut_ptr().add(4), _mm_sub_ps(ai, ti));
        }
    }

    let mut length = 16;
    while length <= half {
        let split = length / 2;
        let (c, s) = (
            &rotations.twiddle_re[split - 1..][..split],
            &rotations.twiddle_im[split - 1..][..split],
        );
        for (r, i) in re.chunks_exact_mut(length).zip(im.chunks_exact_mut(length)) {
            let (ar, br) = r.split_at_mut(split);
            let (ai, bi) = i.split_at_mut(split);
            // SAFETY: the enabled ISA and stage lengths satisfy the kernel contract.
            unsafe { butterfly_avx2(ar, ai, br, bi, c, s) };
        }
        length *= 2;
    }

    let gain = _mm256_set1_ps(factor);
    let negate = _mm256_set1_ps(-0.0);
    let reverse = _mm256_setr_epi32(7, 6, 5, 4, 3, 2, 1, 0);
    let even_mask = _mm256_castsi256_ps(_mm256_setr_epi32(-1, 0, -1, 0, -1, 0, -1, 0));
    for index in (0..half).step_by(8) {
        // SAFETY: all lane loads are in bounds. Lane masks write disjoint
        // even and odd positions even when the output ranges overlap.
        unsafe {
            let call_result = _mm256_loadu_ps(re.as_ptr().add(index));
            let result = _mm256_loadu_ps(im.as_ptr().add(index));
            let outcome = _mm256_loadu_ps(rotations.post_re.as_ptr().add(index));
            let s = _mm256_loadu_ps(rotations.post_im.as_ptr().add(index));
            let wr = _mm256_mul_ps(
                gain,
                _mm256_fmsub_ps(call_result, outcome, _mm256_mul_ps(result, s)),
            );
            let wi = _mm256_xor_ps(
                negate,
                _mm256_mul_ps(
                    gain,
                    _mm256_fmadd_ps(call_result, s, _mm256_mul_ps(result, outcome)),
                ),
            );
            let wr = _mm256_permutevar8x32_ps(wr, reverse);
            let asc = output.as_mut_ptr().add(2 * index);
            let descriptor = output.as_mut_ptr().add(n - 2 * index - 16);
            let odd_mask = _mm256_xor_si256(_mm256_castps_si256(even_mask), _mm256_set1_epi32(-1));
            let even_mask = _mm256_castps_si256(even_mask);
            for (shift, lanes) in [
                (0, _mm256_setr_epi32(0, 0, 1, 1, 2, 2, 3, 3)),
                (8, _mm256_setr_epi32(4, 4, 5, 5, 6, 6, 7, 7)),
            ] {
                _mm256_maskstore_ps(
                    asc.add(shift),
                    even_mask,
                    _mm256_permutevar8x32_ps(wi, lanes),
                );
                _mm256_maskstore_ps(
                    descriptor.add(shift),
                    odd_mask,
                    _mm256_permutevar8x32_ps(wr, lanes),
                );
            }
        }
    }
}

/// In-place complex FFT butterflies. All input slices cover a full stage
/// half, whose size is a multiple of eight.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn butterfly_avx2(
    ar: &mut [f32],
    ai: &mut [f32],
    br: &mut [f32],
    bi: &mut [f32],
    c: &[f32],
    s: &[f32],
) {
    use std::arch::x86_64::*;
    let length = ar.len();
    debug_assert!(length.is_multiple_of(8));
    debug_assert!(
        ai.len() == length
            && br.len() == length
            && bi.len() == length
            && c.len() == length
            && s.len() == length
    );
    for index in (0..length).step_by(8) {
        // SAFETY: the caller supplies equal-length stage slices and this
        // loop covers complete eight-float blocks.
        unsafe {
            let call_result = _mm256_loadu_ps(ar.as_ptr().add(index));
            let result = _mm256_loadu_ps(ai.as_ptr().add(index));
            let x = _mm256_loadu_ps(br.as_ptr().add(index));
            let y = _mm256_loadu_ps(bi.as_ptr().add(index));
            let wr = _mm256_loadu_ps(c.as_ptr().add(index));
            let wi = _mm256_loadu_ps(s.as_ptr().add(index));
            let tr = _mm256_fmsub_ps(x, wr, _mm256_mul_ps(y, wi));
            let ti = _mm256_fmadd_ps(x, wi, _mm256_mul_ps(y, wr));
            _mm256_storeu_ps(ar.as_mut_ptr().add(index), _mm256_add_ps(call_result, tr));
            _mm256_storeu_ps(ai.as_mut_ptr().add(index), _mm256_add_ps(result, ti));
            _mm256_storeu_ps(br.as_mut_ptr().add(index), _mm256_sub_ps(call_result, tr));
            _mm256_storeu_ps(bi.as_mut_ptr().add(index), _mm256_sub_ps(result, ti));
        }
    }
}

const QUANT_MIN: i32 = -64;
const QUANT_LEN: usize = 320;

fn quant_table() -> &'static [f32; QUANT_LEN] {
    static QUANT: OnceLock<[f32; QUANT_LEN]> = OnceLock::new();
    QUANT.get_or_init(|| array::from_fn(|i| 10f32.powf((i as i32 + QUANT_MIN) as f32 / 20.0)))
}

/// `ff_sine_windows`: the rising half of a sine window of length `n`.
fn sine_window(number: usize) -> Vec<f32> {
    (0..number)
        .map(|index| ((index as f64 + 0.5) * PI / (2.0 * number as f64)).sin() as f32)
        .collect()
}

// The frame decoder.

#[derive(Clone)]
struct Channel {
    prev_block_len: usize,
    transmit_coefs: bool,
    num_subframes: usize,
    subframe_len: [usize; MAX_SUBFRAMES],
    cur_subframe: usize,
    decoded_samples: usize,
    quant_step: i32,
    reuse_sf: bool,
    scale_factor_step: i32,
    max_scale_factor: i32,
    saved_scale_factors: [[i32; MAX_BANDS]; 2],
    scale_factor_idx: usize,
    /// Which of the two saved sets is in use for this subframe.
    scale_factors: usize,
    table_idx: usize,
    num_vec_coeffs: usize,
    coeffs: [f32; FRAME_SAMPLES],
    /// The frame's output, then half a frame of overlap for the next one.
    out: [f32; FRAME_SAMPLES + FRAME_SAMPLES / 2],
}

impl Channel {
    fn new() -> Self {
        Channel {
            prev_block_len: FRAME_SAMPLES,
            transmit_coefs: false,
            num_subframes: 0,
            subframe_len: [0; MAX_SUBFRAMES],
            cur_subframe: 0,
            decoded_samples: 0,
            quant_step: 0,
            reuse_sf: false,
            scale_factor_step: 1,
            max_scale_factor: 0,
            saved_scale_factors: [[0; MAX_BANDS]; 2],
            scale_factor_idx: 0,
            scale_factors: 0,
            table_idx: 0,
            num_vec_coeffs: 0,
            coeffs: [0.0; FRAME_SAMPLES],
            out: [0.0; FRAME_SAMPLES + FRAME_SAMPLES / 2],
        }
    }
}

/// What a [`Decoder`] carries from one frame into the next.
/// Stored at full `f32` precision so unwindowed IMDCT tails (> full scale)
/// never clip across context seams (#4912).
#[derive(Debug, Clone, PartialEq)]
pub struct Carry {
    /// Each channel's last block length (unused channels as new).
    pub block_len: [u16; 2],
    /// Half a frame per channel, interleaved, raw unwindowed decoder samples.
    pub samples: Vec<f32>,
}

/// Decodes the frames of one mono or stereo stream.
#[derive(Clone)]
pub struct Decoder {
    channels: usize,
    num_sfb: [usize; BLOCK_SIZES],
    sfb_offsets: [[usize; MAX_BANDS + 1]; BLOCK_SIZES],
    sf_offsets: [[[usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES],
    ch: [Channel; 2],
    scratch: Box<ImdctScratch>,
    // Per subframe.
    subframe_len: usize,
    channels_for_cur_subframe: usize,
    channel_indexes: [usize; 2],
    num_bands: usize,
    table_idx: usize,
    esc_len: u32,
    transmit_num_vec_coeffs: bool,
    transform: bool,
    transform_band: [bool; MAX_BANDS],
    parsed_all_subframes: bool,
}

/// What the decoder needs from the stream format: the channel count and
/// the sample rate, which sets the scale factor band layout.
impl Decoder {
    pub fn new(channels: usize, sample_rate: u32) -> Decoder {
        let channels = channels.clamp(1, 2);
        let rate = match sample_rate {
            this_sample_rate if this_sample_rate > 44_100 => 48_000,
            this_sample_rate if this_sample_rate > 32_000 => 44_100,
            this_sample_rate if this_sample_rate > 24_000 => 32_000,
            _ => 24_000,
        };
        let mut sfb_offsets = [[0usize; MAX_BANDS + 1]; BLOCK_SIZES];
        let mut number_sfb = [0usize; BLOCK_SIZES];
        for index in 0..BLOCK_SIZES {
            let subframe_length = FRAME_SAMPLES >> index;
            let offsets = &mut sfb_offsets[index];
            let mut band = 1;
            for &freq in CRITICAL_FREQ.iter().take(MAX_BANDS - 1) {
                if offsets[band - 1] >= subframe_length {
                    break;
                }
                let displacement = ((subframe_length * 2 * freq as usize) / rate + 2) & !3;
                if displacement > offsets[band - 1] {
                    offsets[band] = displacement;
                    band += 1;
                }
                if displacement >= subframe_length {
                    break;
                }
            }
            offsets[band - 1] = subframe_length;
            number_sfb[index] = band - 1;
        }
        let mut sf_offsets = [[[0usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES];
        for index in 0..BLOCK_SIZES {
            for this_index in 0..number_sfb[index] {
                let displacement =
                    ((sfb_offsets[index][this_index] + sfb_offsets[index][this_index + 1] - 1)
                        << index)
                        >> 1;
                for item in 0..BLOCK_SIZES {
                    let mut v = 0;
                    while v + 1 < MAX_BANDS && (sfb_offsets[item][v + 1] << item) < displacement {
                        v += 1;
                    }
                    sf_offsets[index][item][this_index] = v;
                }
            }
        }
        Decoder {
            channels,
            num_sfb: number_sfb,
            sfb_offsets,
            sf_offsets,
            ch: [Channel::new(), Channel::new()],
            scratch: Box::new(ImdctScratch::new()),
            subframe_len: FRAME_SAMPLES,
            channels_for_cur_subframe: 0,
            channel_indexes: [0, 1],
            num_bands: 0,
            table_idx: 0,
            esc_len: 0,
            transmit_num_vec_coeffs: false,
            transform: false,
            transform_band: [false; MAX_BANDS],
            parsed_all_subframes: false,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Forgets the overlap with earlier frames (a new stream or a seek).
    pub fn reset(&mut self) {
        self.ch = [Channel::new(), Channel::new()];
    }

    /// Decodes one frame (`frame.data`, `frame.bits`) and appends
    /// `FRAME_SAMPLES` interleaved samples per channel to `out`.
    pub fn decode(
        &mut self,
        raw_bytes: &[u8],
        bit_pattern: usize,
        output: &mut Vec<i16>,
    ) -> Result<(), Error> {
        // Past the data there are only zeros to read. A count beyond it
        // would never let a stereo tile header overread, and its loop
        // takes no subframe on zero bits, so it would spin for good.
        let mut bits = Bits::new(
            raw_bytes,
            bit_pattern.min(raw_bytes.len().saturating_mul(8)),
        );
        let length = bits.read(LENGTH_BITS) as usize;
        let result = self.frame(&mut bits, length);
        if result.is_err() {
            // Whatever the frame held is lost; keep the stream's timing.
            for index in 0..self.channels {
                self.ch[index].out = [0.0; FRAME_SAMPLES + FRAME_SAMPLES / 2];
            }
        }
        self.append_pcm(output, FRAME_SAMPLES);
        for index in 0..self.channels {
            self.ch[index].out.copy_within(FRAME_SAMPLES.., 0);
        }
        result
    }

    /// What this decoder carries into its next frame, for a stream that
    /// goes on in another decoder (the console's XMA contexts of one voice
    /// chain through an overlap buffer): each channel's last block length
    /// and the half frame of overlap still to be added to.
    pub fn carry(&self) -> Carry {
        let mut samples = Vec::with_capacity(FRAME_SAMPLES / 2 * self.channels);
        for index in 0..FRAME_SAMPLES / 2 {
            for this_index in 0..self.channels {
                samples.push(self.ch[this_index].out[index]);
            }
        }
        Carry {
            block_len: [0, 1].map(|item| self.ch[item].prev_block_len as u16),
            samples,
        }
    }

    /// Goes on from what another decoder of the same channels carried
    /// ([`Decoder::carry`]); one of other channels is not taken.
    pub fn resume(&mut self, carry: &Carry) -> bool {
        if carry.samples.len() != FRAME_SAMPLES / 2 * self.channels
            || carry.samples.iter().any(|sample| !sample.is_finite())
            || (0..self.channels).any(|index| {
                let length = usize::from(carry.block_len[index]);
                !(MIN_SUBFRAME..=FRAME_SAMPLES).contains(&length) || !length.is_power_of_two()
            })
        {
            return false;
        }
        self.reset();
        for index in 0..self.channels {
            self.ch[index].prev_block_len = usize::from(carry.block_len[index]);
            for this_index in 0..FRAME_SAMPLES / 2 {
                self.ch[index].out[this_index] = carry.samples[this_index * self.channels + index];
            }
        }
        true
    }

    /// The overlap left after the last frame, then silence: half a frame of
    /// samples per channel.
    pub fn flush(&mut self, output: &mut Vec<i16>) {
        self.append_pcm(output, FRAME_SAMPLES / 2);
        self.reset();
    }

    fn append_pcm(&self, output: &mut Vec<i16>, samples: usize) {
        let begin = output.len();
        output.resize(begin + samples * self.channels, 0);
        let right = (self.channels == 2).then(|| &self.ch[1].out[..samples]);
        pcm_kernel().pcm(&self.ch[0].out[..samples], right, &mut output[begin..]);
    }

    fn frame(&mut self, bit_pattern: &mut Bits, length: usize) -> Result<(), Error> {
        self.tile_header(bit_pattern)?;
        // Post-processing transform.
        if self.channels > 1 && bit_pattern.bit() && bit_pattern.bit() {
            bit_pattern.read((self.channels * self.channels * 4) as u32);
        }
        // Dynamic range compression gain, unused.
        bit_pattern.read(8);
        if bit_pattern.bit() {
            // Trim at start and end, which only WMA Pro files apply.
            if bit_pattern.bit() {
                bit_pattern.read(log2(FRAME_SAMPLES * 2));
            }
            if bit_pattern.bit() {
                bit_pattern.read(log2(FRAME_SAMPLES * 2));
            }
        }
        self.parsed_all_subframes = false;
        for index in 0..self.channels {
            let character = &mut self.ch[index];
            character.decoded_samples = 0;
            character.cur_subframe = 0;
            character.reuse_sf = false;
        }
        while !self.parsed_all_subframes {
            self.subframe(bit_pattern)?;
        }
        // FFmpeg flags `len != consumed + 2` but keeps the samples; so do we.
        if bit_pattern.overread() || bit_pattern.consumed() > length {
            return Err(Error("frame overread"));
        }
        Ok(())
    }

    fn subframe_length(&self, bit_pattern: &mut Bits, displacement: usize) -> Result<usize, Error> {
        if displacement == FRAME_SAMPLES - MIN_SUBFRAME {
            return Ok(MIN_SUBFRAME);
        }
        // Four subframe sizes: a 1-bit "not maximal", then 1 bit of shift.
        let shift = if bit_pattern.bit() {
            1 + bit_pattern.read(1)
        } else {
            0
        };
        let length = FRAME_SAMPLES >> shift;
        if length < MIN_SUBFRAME {
            return Err(Error("subframe length"));
        }
        Ok(length)
    }

    fn tile_header(&mut self, bit_pattern: &mut Bits) -> Result<(), Error> {
        let mut number_samples = [0usize; 2];
        let mut contains = [false; 2];
        let mut channels_for_cur_subframe = self.channels;
        let mut minimum_channel_length = 0;
        for index in 0..self.channels {
            self.ch[index].num_subframes = 0;
        }
        let fixed = bit_pattern.bit();
        loop {
            for index in 0..self.channels {
                contains[index] = number_samples[index] == minimum_channel_length
                    && (fixed
                        || channels_for_cur_subframe == 1
                        || minimum_channel_length == FRAME_SAMPLES - MIN_SUBFRAME
                        || bit_pattern.bit());
            }
            let subframe_len = self.subframe_length(bit_pattern, minimum_channel_length)?;
            minimum_channel_length += subframe_len;
            for index in 0..self.channels {
                let character = &mut self.ch[index];
                if contains[index] {
                    if character.num_subframes >= MAX_SUBFRAMES {
                        return Err(Error("too many subframes"));
                    }
                    character.subframe_len[character.num_subframes] = subframe_len;
                    number_samples[index] += subframe_len;
                    character.num_subframes += 1;
                    if number_samples[index] > FRAME_SAMPLES {
                        return Err(Error("channel longer than a frame"));
                    }
                } else if number_samples[index] <= minimum_channel_length {
                    if number_samples[index] < minimum_channel_length {
                        channels_for_cur_subframe = 0;
                        minimum_channel_length = number_samples[index];
                    }
                    channels_for_cur_subframe += 1;
                }
            }
            if minimum_channel_length >= FRAME_SAMPLES || bit_pattern.overread() {
                break;
            }
        }
        if bit_pattern.overread() {
            return Err(Error("tile header"));
        }
        Ok(())
    }

    fn channel_transform(&mut self, bit_pattern: &mut Bits) -> Result<(), Error> {
        self.transform = false;
        if self.channels == 1 {
            return Ok(());
        }
        if bit_pattern.bit() {
            return Err(Error("channel transform bit"));
        }
        // One group holding every channel of the subframe.
        if self.channels_for_cur_subframe == 2 {
            if bit_pattern.bit() {
                if bit_pattern.bit() {
                    return Err(Error("channel transform type"));
                }
            } else {
                self.transform = true;
            }
        }
        if self.transform {
            if !bit_pattern.bit() {
                for index in 0..self.num_bands {
                    self.transform_band[index] = bit_pattern.bit();
                }
            } else {
                self.transform_band = [true; MAX_BANDS];
            }
        }
        Ok(())
    }

    fn coefficients(&mut self, bit_pattern: &mut Bits, number: usize) -> Result<(), Error> {
        let codes = codes();
        let table = bit_pattern.bit() as usize;
        let (run, level): (&[u16], &[f32]) = if table == 1 {
            (&COEF1_RUN, &COEF1_LEVEL)
        } else {
            (&COEF0_RUN, &COEF0_LEVEL)
        };
        let subframe_length = self.subframe_len;
        let character = &mut self.ch[number];
        let mut rl_mode = false;
        let mut current = 0;
        let mut number_zeros = 0;
        while (self.transmit_num_vec_coeffs || !rl_mode) && current + 3 < character.num_vec_coeffs {
            let mut values = [0u32; 4];
            let index = codes.vec4.read(bit_pattern);
            if index < 0 {
                for this_index in (0..4).step_by(2) {
                    let index = codes.vec2.read(bit_pattern);
                    if index < 0 {
                        for item in &mut values[this_index..this_index + 2] {
                            let mut x = codes.vec1.read(bit_pattern) as u32;
                            if x as usize == VEC1.len() - 1 {
                                x += large_value(bit_pattern);
                            }
                            *item = x;
                        }
                    } else {
                        values[this_index] = (index >> 4) as u32;
                        values[this_index + 1] = (index & 0xf) as u32;
                    }
                }
            } else {
                values = [
                    (index >> 12) as u32,
                    ((index >> 8) & 0xf) as u32,
                    ((index >> 4) & 0xf) as u32,
                    (index & 0xf) as u32,
                ];
            }
            for this_value in values {
                if this_value != 0 {
                    let negative = !bit_pattern.bit();
                    character.coeffs[current] = if negative {
                        -(this_value as f32)
                    } else {
                        this_value as f32
                    };
                    number_zeros = 0;
                } else {
                    character.coeffs[current] = 0.0;
                    number_zeros += 1;
                    rl_mode |= number_zeros > subframe_length >> 8;
                }
                current += 1;
            }
            if bit_pattern.overread() {
                return Err(Error("vector coefficients"));
            }
        }
        if current < subframe_length {
            character.coeffs[current..subframe_length].fill(0.0);
            // `ff_wma_run_level_decode`, version 1.
            let bit_mask = subframe_length - 1;
            let mut displacement = current;
            while displacement < subframe_length {
                let code = codes.coef[table].read(bit_pattern);
                if code > 1 {
                    displacement += run[code as usize] as usize;
                    let negative = !bit_pattern.bit();
                    let v = level[code as usize];
                    character.coeffs[displacement & bit_mask] = if negative { -v } else { v };
                } else if code == 1 {
                    break;
                } else {
                    let value = large_value(bit_pattern) as i32;
                    if bit_pattern.bit() {
                        if bit_pattern.bit() {
                            if bit_pattern.bit() {
                                // A broken escape ends the channel's
                                // coefficients, as in FFmpeg.
                                break;
                            }
                            displacement += bit_pattern.read(self.esc_len) as usize + 4;
                        } else {
                            displacement += bit_pattern.read(2) as usize + 1;
                        }
                    }
                    let negative = !bit_pattern.bit();
                    character.coeffs[displacement & bit_mask] =
                        if negative { -value } else { value } as f32;
                }
                if bit_pattern.overread() {
                    return Err(Error("run level coefficients"));
                }
                displacement += 1;
            }
        }
        Ok(())
    }

    fn scale_factors(&mut self, bit_pattern: &mut Bits) -> Result<(), Error> {
        let codes = codes();
        for index in 0..self.channels_for_cur_subframe {
            let channel_index = self.channel_indexes[index];
            let sf_offsets = self.sf_offsets[self.table_idx][self.ch[channel_index].table_idx];
            let character = &mut self.ch[channel_index];
            let target = 1 - character.scale_factor_idx;
            character.scale_factors = target;
            if character.reuse_sf {
                let saved_scale_factor = character.saved_scale_factors[character.scale_factor_idx];
                for (sf, &displacement) in character.saved_scale_factors[target]
                    .iter_mut()
                    .zip(&sf_offsets)
                    .take(self.num_bands)
                {
                    *sf = saved_scale_factor[displacement];
                }
            }
            if character.cur_subframe == 0 || bit_pattern.bit() {
                if !character.reuse_sf {
                    character.scale_factor_step = bit_pattern.read(2) as i32 + 1;
                    let mut value = 45 / character.scale_factor_step;
                    for band in 0..self.num_bands {
                        value += codes.scale.read(bit_pattern);
                        character.saved_scale_factors[target][band] = value;
                    }
                } else {
                    let mut band = 0;
                    while band < self.num_bands {
                        let idx = codes.scale_rl.read(bit_pattern);
                        let (skip, value, negative) = match idx {
                            0 => {
                                let code = bit_pattern.read(14);
                                ((code & 0x3f) >> 1, (code >> 6) as i32, code & 1 == 0)
                            }
                            1 => break,
                            _ => (
                                SCALE_RL_RUN[idx as usize] as u32,
                                SCALE_RL_LEVEL[idx as usize] as i32,
                                !bit_pattern.bit(),
                            ),
                        };
                        band += skip as usize;
                        if band >= self.num_bands {
                            return Err(Error("scale factor run"));
                        }
                        character.saved_scale_factors[target][band] +=
                            if negative { -value } else { value };
                        band += 1;
                    }
                }
                character.scale_factor_idx = target;
                character.table_idx = self.table_idx;
                character.reuse_sf = true;
            }
            let sf = &character.saved_scale_factors[character.scale_factors][..self.num_bands];
            character.max_scale_factor = sf.iter().copied().max().unwrap_or(0);
        }
        Ok(())
    }

    fn subframe(&mut self, bit_pattern: &mut Bits) -> Result<(), Error> {
        let mut displacement = FRAME_SAMPLES;
        let mut subframe_length = FRAME_SAMPLES;
        let mut total_samples = FRAME_SAMPLES * self.channels;
        for index in 0..self.channels {
            let character = &self.ch[index];
            if displacement > character.decoded_samples {
                displacement = character.decoded_samples;
                subframe_length =
                    character.subframe_len[character.cur_subframe.min(MAX_SUBFRAMES - 1)];
            }
        }
        self.channels_for_cur_subframe = 0;
        for index in 0..self.channels {
            let character = &mut self.ch[index];
            total_samples -= character.decoded_samples;
            if displacement == character.decoded_samples
                && character.cur_subframe < character.num_subframes
                && subframe_length == character.subframe_len[character.cur_subframe]
            {
                total_samples -= subframe_length;
                character.decoded_samples += subframe_length;
                self.channel_indexes[self.channels_for_cur_subframe] = index;
                self.channels_for_cur_subframe += 1;
            }
        }
        if self.channels_for_cur_subframe == 0 {
            return Err(Error("no channel in subframe"));
        }
        if total_samples == 0 {
            self.parsed_all_subframes = true;
        }
        self.table_idx = log2(FRAME_SAMPLES / subframe_length) as usize;
        self.num_bands = self.num_sfb[self.table_idx];
        self.subframe_len = subframe_length;
        self.esc_len = log2(subframe_length - 1) + 1;

        // Extended header: fill bits.
        if bit_pattern.bit() {
            let mut fill = bit_pattern.read(2) as usize;
            if fill == 0 {
                let length = bit_pattern.read(4);
                fill = bit_pattern.read(length) as usize + 1;
            }
            bit_pattern.skip(fill);
        }
        if bit_pattern.bit() {
            return Err(Error("reserved bit"));
        }
        self.channel_transform(bit_pattern)?;

        let mut transmit_coeffs = false;
        for index in 0..self.channels_for_cur_subframe {
            let channel_index = self.channel_indexes[index];
            self.ch[channel_index].transmit_coefs = bit_pattern.bit();
            transmit_coeffs |= self.ch[channel_index].transmit_coefs;
        }
        if transmit_coeffs {
            self.transmit_num_vec_coeffs = bit_pattern.bit();
            if self.transmit_num_vec_coeffs {
                let number_bits = log2(subframe_length.div_ceil(4)) + 1;
                for index in 0..self.channels_for_cur_subframe {
                    let channel_index = self.channel_indexes[index];
                    let n = (bit_pattern.read(number_bits) << 2) as usize;
                    if n > subframe_length {
                        return Err(Error("vector coefficient count"));
                    }
                    self.ch[channel_index].num_vec_coeffs = n;
                }
            } else {
                for index in 0..self.channels_for_cur_subframe {
                    self.ch[self.channel_indexes[index]].num_vec_coeffs = subframe_length;
                }
            }
            // Quantisation step (16-bit samples: 90 * 16 >> 4).
            let mut quant_step = 90;
            let step = bit_pattern.signed(6);
            quant_step += step;
            if step == -32 || step == 31 {
                let negative = step == -32;
                let mut quant = 0;
                while bit_pattern.consumed() + 5 <= bit_pattern.end {
                    let ext = bit_pattern.read(5) as i32;
                    quant += ext;
                    if ext != 31 {
                        break;
                    }
                }
                quant_step += if negative { -quant } else { quant };
            }
            if self.channels_for_cur_subframe == 1 {
                self.ch[self.channel_indexes[0]].quant_step = quant_step;
            } else {
                let modifier_length = bit_pattern.read(3);
                for index in 0..self.channels_for_cur_subframe {
                    let channel_index = self.channel_indexes[index];
                    self.ch[channel_index].quant_step = quant_step;
                    if bit_pattern.bit() {
                        self.ch[channel_index].quant_step += if modifier_length > 0 {
                            bit_pattern.read(modifier_length) as i32 + 1
                        } else {
                            1
                        };
                    }
                }
            }
            self.scale_factors(bit_pattern)?;
        }

        for index in 0..self.channels_for_cur_subframe {
            let channel_index = self.channel_indexes[index];
            if self.ch[channel_index].transmit_coefs && bit_pattern.consumed() < bit_pattern.end {
                self.coefficients(bit_pattern, channel_index)?;
            } else {
                self.ch[channel_index].coeffs[..subframe_length].fill(0.0);
            }
        }

        // Where this subframe's samples go in the channel output.
        let location = displacement + FRAME_SAMPLES / 2;
        if transmit_coeffs {
            self.inverse_channel_transform();
            // Output in [-1, 1] for 16-bit streams.
            let factor = 2.0 / subframe_length as f32 / 32768.0;
            let sfb = self.sfb_offsets[self.table_idx];
            let mut tmp = [0f32; FRAME_SAMPLES];
            let quants = quant_table();
            for index in 0..self.channels_for_cur_subframe {
                let character = &mut self.ch[self.channel_indexes[index]];
                let saved_scale_factor = character.saved_scale_factors[character.scale_factors];
                for band in 0..self.num_bands {
                    let finish = sfb[band + 1].min(subframe_length);
                    let exp = character.quant_step
                        - (character.max_scale_factor - saved_scale_factor[band])
                            * character.scale_factor_step;
                    let quant = quants
                        .get((exp - QUANT_MIN) as usize)
                        .copied()
                        .unwrap_or_else(|| 10f32.powf(exp as f32 / 20.0));
                    for (t, &c) in tmp[sfb[band]..finish]
                        .iter_mut()
                        .zip(&character.coeffs[sfb[band]..finish])
                    {
                        *t = c * quant;
                    }
                }
                imdct_half_into(
                    &tmp[..subframe_length],
                    &mut character.out[location..location + subframe_length],
                    factor,
                    &mut self.scratch,
                );
            }
        } else {
            for index in 0..self.channels_for_cur_subframe {
                self.ch[self.channel_indexes[index]].out[location..location + subframe_length]
                    .fill(0.0);
            }
        }

        // Window and overlap-add with the previous block.
        for index in 0..self.channels_for_cur_subframe {
            let character = &mut self.ch[self.channel_indexes[index]];
            let mut winlen = character.prev_block_len;
            let mut begin = location - winlen / 2;
            if subframe_length < winlen {
                begin += (winlen - subframe_length) / 2;
                winlen = subframe_length;
            }
            window_overlap(
                &mut character.out[begin..begin + winlen],
                &windows()[log2(winlen) as usize - 7],
            );
            character.prev_block_len = subframe_length;
        }

        for index in 0..self.channels_for_cur_subframe {
            let character = &mut self.ch[self.channel_indexes[index]];
            if character.cur_subframe >= character.num_subframes {
                return Err(Error("subframe overrun"));
            }
            character.cur_subframe += 1;
        }
        if bit_pattern.overread() {
            return Err(Error("subframe overread"));
        }
        Ok(())
    }

    fn inverse_channel_transform(&mut self) {
        if !self.transform || self.channels_for_cur_subframe != 2 {
            return;
        }
        let sfb = self.sfb_offsets[self.table_idx];
        let [left, right] = &mut self.ch;
        for band in 0..self.num_bands {
            let span = sfb[band]..sfb[band + 1].min(self.subframe_len);
            if self.transform_band[band] {
                for item in span {
                    let (l, r) = (left.coeffs[item], right.coeffs[item]);
                    (left.coeffs[item], right.coeffs[item]) = (l - r, l + r);
                }
            } else {
                for item in span {
                    left.coeffs[item] *= 181.0 / 128.0;
                    right.coeffs[item] *= 181.0 / 128.0;
                }
            }
        }
    }
}

/// Sine windows for blocks of 128, 256 and 512 samples.
fn windows() -> &'static [Vec<f32>; 3] {
    static WINDOWS: OnceLock<[Vec<f32>; 3]> = OnceLock::new();
    WINDOWS.get_or_init(|| [sine_window(128), sine_window(256), sine_window(512)])
}

/// FFmpeg's `vector_fmul_window` in place: the first half of `block` holds
/// the previous block's tail, the second half the current block's head.
fn window_overlap(block: &mut [f32], window: &[f32]) {
    let length = block.len() / 2;
    let (b0, b1) = block[..length * 2].split_at_mut(length);
    let (w0, w1) = window[..length * 2].split_at(length);
    for (((s0, s1), &wi), &wj) in b0
        .iter_mut()
        .zip(b1.iter_mut().rev())
        .zip(w0.iter())
        .zip(w1.iter().rev())
    {
        let (left, right) = (*s0, *s1);
        *s0 = left * wj - right * wi;
        *s1 = left * wi + right * wj;
    }
}

fn to_i16(amount: f32) -> i16 {
    (amount * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PcmKernel {
    Scalar,
    #[cfg(target_arch = "x86_64")]
    Sse2,
    #[cfg(target_arch = "x86_64")]
    Avx2,
}

fn pcm_kernel() -> PcmKernel {
    static KERNEL: OnceLock<PcmKernel> = OnceLock::new();
    *KERNEL.get_or_init(|| PcmKernel::select(env::var("VELO_XMA_SIMD").ok().as_deref()))
}

impl PcmKernel {
    fn select(setting: Option<&str>) -> Self {
        match setting {
            Some("0") => Self::Scalar,
            #[cfg(target_arch = "x86_64")]
            _ if std::is_x86_feature_detected!("avx2") => Self::Avx2,
            #[cfg(target_arch = "x86_64")]
            _ => Self::Sse2,
            #[cfg(not(target_arch = "x86_64"))]
            _ => Self::Scalar,
        }
    }

    fn pcm(self, left: &[f32], right: Option<&[f32]>, output: &mut [i16]) {
        let channels = if right.is_some() { 2 } else { 1 };
        assert_eq!(output.len(), left.len() * channels);
        assert!(right.is_none_or(|this_right| this_right.len() == left.len()));
        let finished = match self {
            Self::Scalar => 0,
            #[cfg(target_arch = "x86_64")]
            Self::Sse2 => pcm_simd::blocks(left, right, output, pcm_simd::pack_sse2),
            #[cfg(target_arch = "x86_64")]
            Self::Avx2 => unsafe { pcm_simd::avx2(left, right, output) },
        };
        for (index, target) in output.chunks_exact_mut(channels).enumerate().skip(finished) {
            target[0] = to_i16(left[index]);
            if let Some(this_right) = right {
                target[1] = to_i16(this_right[index]);
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod pcm_simd {
    use std::arch::x86_64::*;

    #[inline(always)]
    pub(super) fn blocks(
        left: &[f32],
        right: Option<&[f32]>,
        output: &mut [i16],
        pack: impl Fn(&[f32; 8]) -> __m128i,
    ) -> usize {
        let (left, _) = left.as_chunks::<8>();
        if let Some(right) = right {
            for ((l, r), target) in left
                .iter()
                .zip(right.as_chunks::<8>().0)
                .zip(output.as_chunks_mut::<16>().0)
            {
                let (l, r) = (pack(l), pack(r));
                unsafe {
                    _mm_storeu_si128(target.as_mut_ptr().cast(), _mm_unpacklo_epi16(l, r));
                    _mm_storeu_si128(target.as_mut_ptr().add(8).cast(), _mm_unpackhi_epi16(l, r));
                }
            }
        } else {
            for (source, target) in left.iter().zip(output.as_chunks_mut::<8>().0) {
                unsafe { _mm_storeu_si128(target.as_mut_ptr().cast(), pack(source)) };
            }
        }
        left.len() * 8
    }

    #[inline(always)]
    pub(super) fn pack_sse2(source: &[f32; 8]) -> __m128i {
        unsafe {
            let round = |x| {
                let abs = _mm_andnot_ps(_mm_set1_ps(-0.0), x);
                let scaled = _mm_mul_ps(abs, _mm_set1_ps(32768.0));
                let call_result =
                    _mm_min_ps(_mm_max_ps(scaled, _mm_setzero_ps()), _mm_set1_ps(32768.0));
                let entire = _mm_cvttps_epi32(call_result);
                let frac = _mm_sub_ps(call_result, _mm_cvtepi32_ps(entire));
                let up = _mm_castps_si128(_mm_cmpge_ps(frac, _mm_set1_ps(0.5)));
                let rounded = _mm_sub_epi32(entire, up);
                let sign = _mm_srai_epi32::<31>(_mm_castps_si128(x));
                _mm_sub_epi32(_mm_xor_si128(rounded, sign), sign)
            };
            _mm_packs_epi32(
                round(_mm_loadu_ps(source.as_ptr())),
                round(_mm_loadu_ps(source.as_ptr().add(4))),
            )
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn avx2(left: &[f32], right: Option<&[f32]>, output: &mut [i16]) -> usize {
        blocks(left, right, output, |source| {
            let x = unsafe { _mm256_loadu_ps(source.as_ptr()) };
            let abs = _mm256_andnot_ps(_mm256_set1_ps(-0.0), x);
            let scaled = _mm256_mul_ps(abs, _mm256_set1_ps(32768.0));
            let call_result = _mm256_min_ps(
                _mm256_max_ps(scaled, _mm256_setzero_ps()),
                _mm256_set1_ps(32768.0),
            );
            let entire = _mm256_cvttps_epi32(call_result);
            let frac = _mm256_sub_ps(call_result, _mm256_cvtepi32_ps(entire));
            let up = _mm256_castps_si256(_mm256_cmp_ps::<_CMP_GE_OQ>(frac, _mm256_set1_ps(0.5)));
            let rounded = _mm256_sub_epi32(entire, up);
            let sign = _mm256_srai_epi32::<31>(_mm256_castps_si256(x));
            let signed = _mm256_sub_epi32(_mm256_xor_si256(rounded, sign), sign);
            _mm_packs_epi32(
                _mm256_castsi256_si128(signed),
                _mm256_extracti128_si256::<1>(signed),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    /// A decoder resumed from another's carry goes on as that one would:
    /// the same overlap (to one 16-bit step) and block lengths, so the same
    /// tail; other channel counts and bad block lengths are refused.
    #[test]
    fn a_carried_stream_goes_on_in_another_decoder() {
        let mut first = Decoder::new(2, 48_000);
        for index in 0..2 {
            first.ch[index].prev_block_len = 256 >> index;
            for this_index in 0..FRAME_SAMPLES / 2 {
                first.ch[index].out[this_index] =
                    ((this_index as f32 / 40.0).sin() * 0.5) * if index == 0 { 1.0 } else { -0.25 };
            }
        }
        let carry = first.carry();
        assert_eq!(
            (carry.block_len, carry.samples.len()),
            ([256, 128], FRAME_SAMPLES)
        );
        let mut following = Decoder::new(2, 48_000);
        assert!(following.resume(&carry));
        assert_eq!(
            (
                following.ch[0].prev_block_len,
                following.ch[1].prev_block_len
            ),
            (256, 128)
        );
        let (mut left, mut right) = (Vec::new(), Vec::new());
        first.flush(&mut left);
        following.flush(&mut right);
        assert!(
            left.iter().zip(&right).all(|(x, y)| x.abs_diff(*y) <= 1),
            "the same tail"
        );
        assert!(left.iter().any(|&item| item != 0));

        assert!(
            !Decoder::new(1, 48_000).resume(&carry),
            "another channel count"
        );
        let bad = Carry {
            block_len: [100, 256],
            ..carry
        };
        assert!(!Decoder::new(2, 48_000).resume(&bad), "not a block length");
    }

    #[test]
    fn resume_rejects_non_finite_samples_without_clobbering_state() {
        let mut dec = Decoder::new(1, 48_000);
        let mut carry = Carry {
            block_len: [128, 128],
            samples: vec![0.125; FRAME_SAMPLES / 2],
        };
        assert!(dec.resume(&carry));
        let earlier = dec.carry();
        for sample in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            carry.samples[0] = sample;
            assert!(!dec.resume(&carry));
            assert_eq!(dec.carry().samples, earlier.samples);
            assert_eq!(dec.carry().block_len, earlier.block_len);
        }
    }

    /// Writes `value` as `n` bits, MSB first, at bit `pos`.
    fn put_bits(raw_bytes: &mut [u8], position: usize, number: u32, value: u32) {
        for index in 0..number as usize {
            if value >> (number as usize - 1 - index) & 1 == 1 {
                raw_bytes[(position + index) / 8] |= 1 << (7 - (position + index) % 8);
            }
        }
    }

    /// A damaged packet whose first frame says it is 0 bits long: finding
    /// the frame after a later one must give up, not walk in place forever
    /// (found by random-input testing).
    #[test]
    fn a_zero_length_frame_before_the_start_ends_the_search() {
        let mut payload = vec![0u8; PACKET_BYTES];
        // Two frames, the first at payload bit 0; its 15-bit length stays 0.
        put_bits(&mut payload, 0, 32, 2 << 26);
        let begin = HEADER_BITS + 100;
        put_bits(&mut payload, begin, LENGTH_BITS, 200);
        let frame = read_frame(&payload, begin).expect("the frame at `start` is well formed");
        assert_eq!(frame.bits, 200);
        assert_eq!(frame.next, None);
    }

    /// A frame that crosses a packet where no frame begins (a full
    /// continuation) and ends in another such packet, followed by padding: the
    /// next frame is the first one of the next packet that has frames, not the
    /// padding the frame ended in.
    #[test]
    fn the_frame_after_continuation_packets_starts_in_the_next_packet_with_frames() {
        let mut payload = vec![0u8; 4 * PACKET_BYTES];
        let header = |frames: u32, first: u32| (frames << 26) | (first << 11);
        put_bits(&mut payload, 0, 32, header(2, 0));
        // Packet 1 is all of one frame; packet 2 holds only its last 64 bits.
        put_bits(&mut payload, PACKET_BITS, 32, header(0, 0x7fff));
        put_bits(&mut payload, 2 * PACKET_BITS, 32, header(0, 64));
        put_bits(&mut payload, 3 * PACKET_BITS, 32, header(1, 0));
        // A first frame of 16000 bits, then one from the end of its payload
        // through packets 1 and 2.
        let second = HEADER_BITS + 16000;
        put_bits(&mut payload, HEADER_BITS, LENGTH_BITS, 16000);
        let tail = PACKET_BITS - second;
        let bit_pattern = tail + (PACKET_BITS - HEADER_BITS) + 64;
        put_bits(&mut payload, second, LENGTH_BITS, bit_pattern as u32);
        put_bits(
            &mut payload,
            3 * PACKET_BITS + HEADER_BITS,
            LENGTH_BITS,
            100,
        );
        let first = read_frame(&payload, HEADER_BITS).unwrap();
        assert_eq!(first.next, Some(second));
        let frame = read_frame(&payload, second).unwrap();
        assert_eq!(frame.bits, bit_pattern);
        assert_eq!(frame.next, Some(3 * PACKET_BITS + HEADER_BITS));
        assert_eq!(
            read_frame(&payload, 3 * PACKET_BITS + HEADER_BITS)
                .unwrap()
                .next,
            None
        );
    }

    /// The direct sum `imdct_half` stands for (FFmpeg's naive inverse MDCT:
    /// the standard formula, negated).
    fn imdct_reference(input: &[f32]) -> Vec<f32> {
        let n = input.len();
        (0..n)
            .map(|index| {
                let t = (index + n / 2) as f64 + 0.5 + n as f64 / 2.0;
                -(input
                    .iter()
                    .enumerate()
                    .map(|(this_index, &x)| {
                        x as f64 * (PI / n as f64 * t * (this_index as f64 + 0.5)).cos()
                    })
                    .sum::<f64>() as f32)
            })
            .collect()
    }

    #[test]
    fn fast_imdct_matches_the_direct_sum() {
        for item in [128usize, 256, 512] {
            let input: Vec<f32> = (0..item)
                .map(|index| ((index * 7919) % 97) as f32 - 48.0)
                .collect();
            let mut fast = vec![0f32; item];
            imdct_half(&input, &mut fast, 1.0);
            let reference = imdct_reference(&input);
            for (left, right) in fast.iter().zip(&reference) {
                assert!(
                    (left - right).abs() < 1e-2 * (1.0 + right.abs()),
                    "n {item}: {left} vs {right}"
                );
            }
        }
    }

    /// The transform as it was before [`Rotations`]: every rotation worked
    /// out again on each call, the FFT on two fresh buffers.
    fn imdct_half_untabled(input: &[f32], output: &mut [f32], factor: f32) {
        let n = input.len();
        let m = n / 2;
        let mut re = vec![0f64; m];
        let mut im = vec![0f64; m];
        for index in 0..m {
            let (left, right) = (input[2 * index] as f64, input[n - 1 - 2 * index] as f64);
            let (s, c) = (-PI * index as f64 / n as f64).sin_cos();
            (re[index], im[index]) = (left * c - right * s, left * s + right * c);
        }
        let mut j = 0;
        for index in 1..m {
            let mut bit = m >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j |= bit;
            if index < j {
                re.swap(index, j);
                im.swap(index, j);
            }
        }
        let mut length = 2;
        while length <= m {
            let (ws, wc) = (-2.0 * PI / length as f64).sin_cos();
            for begin in (0..m).step_by(length) {
                let (mut cr, mut ci) = (1.0, 0.0);
                for index in 0..length / 2 {
                    let (left, right) = (begin + index, begin + index + length / 2);
                    let (tr, ti) = (
                        re[right] * cr - im[right] * ci,
                        re[right] * ci + im[right] * cr,
                    );
                    (re[right], im[right]) = (re[left] - tr, im[left] - ti);
                    (re[left], im[left]) = (re[left] + tr, im[left] + ti);
                    (cr, ci) = (cr * wc - ci * ws, cr * ws + ci * wc);
                }
            }
            length <<= 1;
        }
        for index in 0..m {
            let (s, c) = (-PI * (4 * index + 1) as f64 / (4 * n) as f64).sin_cos();
            let (wr, wi) = (re[index] * c - im[index] * s, re[index] * s + im[index] * c);
            output[n - 1 - 2 * index] = (wr as f32) * factor;
            output[2 * index] = -(wi as f32) * factor;
        }
    }

    /// Pseudo-random coefficients spread over many magnitudes, as dequantised
    /// subframes are.
    fn noise(number: usize, random_seed: u64) -> Vec<f32> {
        let mut current_state = random_seed | 1;
        (0..number)
            .map(|_| {
                current_state ^= current_state << 13;
                current_state ^= current_state >> 7;
                current_state ^= current_state << 17;
                let mantissa = (current_state >> 40) as f32 / (1u64 << 24) as f32 - 0.5;
                mantissa * 2f32.powi((current_state % 24) as i32 - 4)
            })
            .collect()
    }

    /// The tables change nothing: every subframe size (and sizes the decoder
    /// never uses, which build their tables on the spot) gives the bits the
    /// untabled transform gives.
    #[test]
    fn tabled_imdct_gives_the_same_bits() {
        for item in [2usize, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048] {
            for random_seed in 0..16 {
                let input = noise(item, random_seed * 7919 + item as u64);
                let factor = 2.0 / item as f32 / 32768.0;
                let mut tabled = vec![0f32; item];
                let mut untabled = vec![0f32; item];
                imdct_half_scalar(&input, &mut tabled, factor);
                imdct_half_untabled(&input, &mut untabled, factor);
                let tabled: Vec<u32> = tabled
                    .iter()
                    .map(|this_tabled| this_tabled.to_bits())
                    .collect();
                let untabled: Vec<u32> = untabled
                    .iter()
                    .map(|this_untabled| this_untabled.to_bits())
                    .collect();
                assert_eq!(tabled, untabled, "n {item}, seed {random_seed}");
            }
        }
        let mut output = [0f32; 0];
        imdct_half(&[], &mut output, 1.0);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn imdct_simd_reaches_90_db_against_f64() {
        if !(std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma")) {
            return;
        }
        for (&n, reference) in [128, 256, 512].iter().zip(rotations()) {
            let rotations = SimdRotations::from(reference);
            let mut cases = Vec::new();
            cases.push(vec![0.0; n]);
            cases.push(vec![1.0; n]);
            cases.push(
                (0..n)
                    .map(|index| if index % 2 == 0 { 1.0 } else { -1.0 })
                    .collect(),
            );
            for item in [0, n / 2 - 1, n / 2, n - 1] {
                let mut impulse = vec![0.0; n];
                impulse[item] = 1.0;
                cases.push(impulse);
            }
            cases.extend((0..128).map(|random_seed| noise(n, random_seed * 7919 + n as u64)));
            let mut minimum = f64::INFINITY;
            for (case, input) in cases.into_iter().enumerate() {
                let factor = 2.0 / n as f32 / 32768.0;
                let mut scalar = vec![0.0; n];
                let mut simd = vec![0.0; n];
                imdct_half_scalar(&input, &mut scalar, factor);
                // SAFETY: features were checked above, and n is a decoder size.
                unsafe {
                    imdct_half_avx2(
                        &input,
                        &mut simd,
                        factor,
                        &rotations,
                        &mut ImdctScratch::new().narrow,
                    )
                };
                assert!(simd.iter().all(|sample| sample.is_finite()));
                let signal: f64 = scalar
                    .iter()
                    .map(|&this_scalar| f64::from(this_scalar).powi(2))
                    .sum();
                let error: f64 = scalar
                    .iter()
                    .zip(&simd)
                    .map(|(&left, &right)| (f64::from(left) - f64::from(right)).powi(2))
                    .sum();
                if error != 0.0 {
                    let db = 10.0 * (signal / error).log10();
                    minimum = minimum.min(db);
                    assert!(db >= 90.0, "{n} samples, case {case}: {db:.2} dB");
                }
            }
            println!("n {n}: worst SNR {minimum:.2} dB");
        }
    }

    /// The cached tables are the ones the sizes ask for.
    #[test]
    fn cached_rotations_match_their_sizes() {
        for (r, n) in rotations().iter().zip([128usize, 256, 512]) {
            let renewed = Rotations::new(n);
            assert_eq!((&r.pre_re, &r.pre_im), (&renewed.pre_re, &renewed.pre_im));
            assert_eq!(
                (&r.post_re, &r.post_im),
                (&renewed.post_re, &renewed.post_im)
            );
            assert_eq!(r.reversed, renewed.reversed);
            assert_eq!(
                (&r.twiddle_re, &r.twiddle_im),
                (&renewed.twiddle_re, &renewed.twiddle_im)
            );
            assert_eq!(r.pre_re.len(), n / 2);
            assert_eq!(r.twiddle_re.len(), n / 2 - 1);
            // The order is a permutation that undoes itself.
            for (index, &destination) in r.reversed.iter().enumerate() {
                assert_eq!(r.reversed[destination as usize] as usize, index);
            }
        }
    }

    /// Release benchmark of one inverse transform per subframe size, tabled
    /// against untabled:
    /// `cargo test --release -p velo-formats imdct_throughput -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn imdct_throughput() {
        for item in [128usize, 256, 512] {
            let inputs: Vec<Vec<f32>> = (0..64)
                .map(|random_seed| noise(item, random_seed))
                .collect();
            let mut output = vec![0f32; item];
            let rounds = 20_000;
            let mut time = |f: fn(&[f32], &mut [f32], f32)| {
                let mut best = f64::MAX;
                for _ in 0..3 {
                    let started = std::time::Instant::now();
                    for index in 0..rounds {
                        f(
                            std::hint::black_box(&inputs[index % inputs.len()]),
                            &mut output,
                            1.0,
                        );
                        std::hint::black_box(&output);
                    }
                    best = best.min(started.elapsed().as_secs_f64() * 1e9 / rounds as f64);
                }
                best
            };
            let earlier = time(imdct_half_scalar);
            let later = time(imdct_half);
            println!(
                "n {item}: f64 {earlier:.0} ns, selected {later:.0} ns, {:.1}x",
                earlier / later
            );
        }
    }

    /// Every 2-level O(1) VLC table gives the exact same symbol and bit length
    /// as prefix binary search on every code boundary and across random inputs.
    #[test]
    fn vlc_tables_match_prefix_binary_search() {
        let codes_result = codes();
        let tables = [
            &codes_result.scale,
            &codes_result.scale_rl,
            &codes_result.coef[0],
            &codes_result.coef[1],
            &codes_result.vec4,
            &codes_result.vec2,
            &codes_result.vec1,
        ];
        let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
        for table in tables {
            let mut probes = Vec::with_capacity(table.codes.len() * 3 + 4096);
            for &(code, _, _) in &table.codes {
                probes.push(code.wrapping_sub(1));
                probes.push(code);
                probes.push(code.wrapping_add(1));
            }
            for _ in 0..4096 {
                probes.push(noise.next() as u32);
            }
            for probe in probes {
                let i = table.codes.partition_point(|record| record.0 <= probe) - 1;
                let (_, exp_length, exp_sym) = table.codes[i];
                let be_bytes = probe.to_be_bytes();
                let mut bit_pattern = Bits::new(&be_bytes, 32);
                let got_sym = table.read(&mut bit_pattern);
                assert_eq!(
                    (got_sym, bit_pattern.consumed()),
                    (exp_sym, exp_length as usize),
                    "v={probe:#010x}"
                );
            }
        }
    }

    /// A valid 512-sample stereo frame exercising the tile header, scale
    /// factors, vec4 and coefficient codes, the stereo transform and the
    /// IMDCT: the decoder for it, the frame and its bits.
    fn stereo_frame() -> (Decoder, Vec<u8>, usize) {
        let codes_result = codes();
        let mut frame = vec![0u8; 512];
        let mut bw = 0usize;
        let put_at = |buffer: &mut [u8], position: &mut usize, bit_pattern: u32, number: u32| {
            set_bits(buffer, *position, number, bit_pattern);
            *position += number as usize;
        };
        put_at(&mut frame, &mut bw, 0, LENGTH_BITS);
        put_at(&mut frame, &mut bw, 1, 1); // fixed
        put_at(&mut frame, &mut bw, 0, 1); // 512
        put_at(&mut frame, &mut bw, 0, 1); // post_proc_transform=false
        put_at(&mut frame, &mut bw, 0, 8); // drc
        put_at(&mut frame, &mut bw, 0, 1); // trim
        put_at(&mut frame, &mut bw, 0, 1); // ext fill
        put_at(&mut frame, &mut bw, 0, 1); // reserved
        put_at(&mut frame, &mut bw, 0, 1); // chan_xform outer
        put_at(&mut frame, &mut bw, 0, 1); // transform=true
        put_at(&mut frame, &mut bw, 1, 1); // transform_band all true
        put_at(&mut frame, &mut bw, 1, 1); // ch0 transmit_coefs
        put_at(&mut frame, &mut bw, 1, 1); // ch1 transmit_coefs
        put_at(&mut frame, &mut bw, 1, 1); // transmit_num_vec_coeffs=true
        put_at(&mut frame, &mut bw, 16, 8); // ch0 num_vec_coeffs = 64
        put_at(&mut frame, &mut bw, 16, 8); // ch1 num_vec_coeffs = 64
        put_at(&mut frame, &mut bw, 0, 6); // quant_step delta=0
        put_at(&mut frame, &mut bw, 0, 3); // modifier_len=0
        put_at(&mut frame, &mut bw, 0, 1); // ch0 mod=false
        put_at(&mut frame, &mut bw, 0, 1); // ch1 mod=false
        let decoder = Decoder::new(2, 48_000);
        let bands = decoder.num_sfb[0];
        // Scale factors: 2 channels x `bands` bands, code 1 is delta=0.
        put_at(&mut frame, &mut bw, 0, 2); // ch0 sf step=1
        put_at(&mut frame, &mut bw, 0xffff_ffff, bands as u32);
        put_at(&mut frame, &mut bw, 0, 2); // ch1 sf step=1
        put_at(&mut frame, &mut bw, 0xffff_ffff, bands as u32);
        let &(c0_end, c0_end_length, _) = codes_result.coef[0]
            .codes
            .iter()
            .find(|code| code.2 == 1)
            .unwrap();
        let &(c0_nz, c0_nz_length, _) = codes_result.coef[0]
            .codes
            .iter()
            .find(|code| code.2 > 1)
            .unwrap();
        let &(v4_nz, v4_nz_length, v4_sym) = codes_result
            .vec4
            .codes
            .iter()
            .find(|code| code.2 > 0)
            .unwrap();
        let nz_v4: u32 = [0, 4, 8, 12]
            .into_iter()
            .filter(|sh| (v4_sym >> sh) & 0xf != 0)
            .count() as u32;
        for _ in 0..2 {
            put_at(&mut frame, &mut bw, 0, 1); // table=0
            for _ in 0..16 {
                put_at(
                    &mut frame,
                    &mut bw,
                    v4_nz >> (32 - v4_nz_length),
                    v4_nz_length as u32,
                );
                put_at(&mut frame, &mut bw, 0xA & ((1 << nz_v4) - 1), nz_v4);
            }
            for _ in 0..16 {
                put_at(
                    &mut frame,
                    &mut bw,
                    c0_nz >> (32 - c0_nz_length),
                    c0_nz_length as u32,
                );
                put_at(&mut frame, &mut bw, 1, 1);
            }
            put_at(
                &mut frame,
                &mut bw,
                c0_end >> (32 - c0_end_length),
                c0_end_length as u32,
            );
        }
        let total_bits = bw + 8;
        set_bits(&mut frame, 0, LENGTH_BITS, total_bits as u32);
        (decoder, frame, total_bits)
    }

    /// What a hand-built stereo frame decodes to, pinned in source: the
    /// other decode tests check sizes and that noise does not panic, so a
    /// wrong scale, quantiser step or stereo transform still passed them.
    /// The second decode of the frame is a whole one (the first overlaps
    /// silence). Its channels are compared by their energy and a few
    /// samples, with room for float rounding.
    #[test]
    fn a_stereo_frame_decodes_to_its_pinned_samples() {
        let (mut decoder, frame, bit_pattern) = stereo_frame();
        let mut pcm = Vec::new();
        decoder.decode(&frame, bit_pattern, &mut pcm).unwrap();
        pcm.clear();
        decoder.decode(&frame, bit_pattern, &mut pcm).unwrap();
        assert_eq!(pcm.len(), FRAME_SAMPLES * 2);
        let energy = |character: usize| {
            pcm.iter()
                .skip(character)
                .step_by(2)
                .map(|&this_pcm| i64::from(this_pcm).pow(2))
                .sum::<i64>()
        };
        // The two channels carry the same coefficients: the stereo transform
        // (`(l - r, l + r)`) leaves the first silent and doubles the second.
        assert_eq!(energy(0), 0);
        let (actual, expected) = (energy(1), 1_250_019_378i64);
        assert!(
            (actual - expected).abs() <= expected / 1000,
            "energy {actual}, pinned {expected}"
        );
        for (i, expected) in [
            (0, -5),
            (1, 9),
            (64, -10),
            (255, 1645),
            (256, 3816),
            (511, 12),
        ] {
            let actual = pcm[2 * i + 1];
            assert!(
                (i32::from(actual) - expected).abs() <= 2,
                "sample {i}: {actual}, pinned {expected}"
            );
        }
    }

    /// Baseline/comparison benchmark for XMA frame extraction, VLC lookups,
    /// and valid stereo frame decoding:
    /// `cargo test --release -p velo-formats xma_throughput -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn xma_throughput() {
        let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
        let (stream, stored) = noise_stream(&mut noise, 64, 0);
        let first_at = HEADER_BITS + packet(&stream, 0).unwrap().first_frame_bit as usize;
        let rounds = 400;
        let mut best_walk = f64::MAX;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            for _ in 0..rounds {
                let mut location = Some(first_at);
                let mut n = 0;
                while let Some(frame) = location.and_then(|bit| read_frame(&stream, bit)) {
                    std::hint::black_box(frame.data.len());
                    n += 1;
                    location = frame.next;
                }
                assert_eq!(n, stored);
            }
            best_walk =
                best_walk.min(started.elapsed().as_secs_f64() * 1e9 / (rounds * stored) as f64);
        }

        // VLC hot loop benchmark over pseudo-random 32-bit prefixes across all 7 tables.
        let codes_result = codes();
        let tables = [
            &codes_result.scale,
            &codes_result.scale_rl,
            &codes_result.coef[0],
            &codes_result.coef[1],
            &codes_result.vec4,
            &codes_result.vec2,
            &codes_result.vec1,
        ];
        let vlc_buffer = noise.bytes(4096, 0);
        let vlc_iters = 50_000;
        let mut best_vlc = f64::MAX;
        for _ in 0..5 {
            let mut running_sum = 0i64;
            let started = std::time::Instant::now();
            for step in 0..vlc_iters {
                let mut bit_pattern = Bits::new(&vlc_buffer, vlc_buffer.len() * 8);
                bit_pattern.skip((step * 17) % ((vlc_buffer.len() - 8) * 8));
                for table in tables {
                    running_sum = running_sum.wrapping_add(i64::from(table.read(&mut bit_pattern)));
                }
            }
            std::hint::black_box(running_sum);
            best_vlc = best_vlc
                .min(started.elapsed().as_secs_f64() * 1e9 / (vlc_iters * tables.len()) as f64);
        }

        let (mut decoder, frame, total_bits) = stereo_frame();
        let mut pcm = Vec::with_capacity(FRAME_SAMPLES * 2);
        decoder.decode(&frame, total_bits, &mut pcm).unwrap();

        let decode_rounds = 10_000;
        let mut best_dec = f64::MAX;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            for _ in 0..decode_rounds {
                pcm.clear();
                let _ = decoder.decode(std::hint::black_box(&frame), total_bits, &mut pcm);
                std::hint::black_box(&pcm);
            }
            best_dec = best_dec.min(started.elapsed().as_secs_f64() * 1e9 / decode_rounds as f64);
        }
        println!(
            "xma: read_frame {best_walk:.1} ns/frame | vlc {best_vlc:.2} ns/sym | decode {best_dec:.0} ns/frame"
        );
    }

    /// Windowed MDCT blocks of a signal, put back together the way the
    /// decoder does (half IMDCT, then window and overlap), give the signal.
    #[test]
    fn imdct_and_window_reconstruct_a_signal() {
        let n = 256;
        let signal: Vec<f32> = (0..n * 6)
            .map(|index| (index as f32 * 0.05).sin() * 0.3)
            .collect();
        // The 2n-sample sine window; its rising half is `sine_window(n)`.
        let window = |number: usize| ((number as f64 + 0.5) * PI / (2.0 * n as f64)).sin();
        let mut output = vec![0f32; n * 7];
        for block in 0..5 {
            let base = block * n;
            let coeffs: Vec<f32> = (0..n)
                .map(|index| {
                    (0..2 * n)
                        .map(|this_index| {
                            let t = this_index as f64 + 0.5 + n as f64 / 2.0;
                            // FFmpeg's forward MDCT pairs with its inverse
                            // by sign.
                            -signal[base + this_index] as f64
                                * window(this_index)
                                * (PI / n as f64 * t * (index as f64 + 0.5)).cos()
                        })
                        .sum::<f64>() as f32
                })
                .collect();
            // The half output is the middle of the 2n window.
            let location = base + n / 2;
            imdct_half(&coeffs, &mut output[location..location + n], 2.0 / n as f32);
            if block > 0 {
                window_overlap(
                    &mut output[location - n / 2..location + n / 2],
                    &sine_window(n),
                );
            }
        }
        for index in n..5 * n {
            assert!(
                (output[index] - signal[index]).abs() < 1e-3,
                "{index}: {} vs {}",
                output[index],
                signal[index]
            );
        }
    }

    #[test]
    fn packet_rejects_out_of_range_indices_and_partial_headers() {
        assert!(packet(&[0; 4], usize::MAX / PACKET_BYTES + 1).is_none());
        assert!(packet(&[0; 3], 0).is_none());
    }

    #[test]
    fn payload_bytes_match_bit_reads_at_packet_edges() {
        let mut payload: Vec<u8> = (0..3 * PACKET_BYTES)
            .map(|index| (index * 37 + 11) as u8)
            .collect();
        payload[..4].copy_from_slice(&1u32.to_be_bytes()); // packet 1 belongs to another stream
        payload[PACKET_BYTES..2 * PACKET_BYTES].fill(0xee);
        for edge in [HEADER_BITS + 8, PACKET_BITS, 3 * PACKET_BITS] {
            for position in edge - 8..=edge {
                let mut raw_bytes = Cursor {
                    data: &payload,
                    pos: position,
                };
                let mut bit_pattern = Cursor {
                    data: &payload,
                    pos: position,
                };
                let expected = bit_pattern.bits(8).map(|item| item as u8);
                assert_eq!(raw_bytes.byte(), expected, "bit {position}");
                if expected.is_some() {
                    assert_eq!(raw_bytes.pos, bit_pattern.pos);
                }
            }
        }
    }

    #[test]
    fn packet_headers_and_frame_walk() {
        // Two packets: frame A (100 bits) and B (16300 bits, crossing into
        // packet 1 by 48 bits), then C (60 bits) in packet 1; the rest is
        // padding.
        let mut payload = vec![0xffu8; 2 * PACKET_BYTES];
        let header = |frames: u32, first: u32| (frames << 26) | (first << 11);
        let bit_pattern = [(0, header(2, 0), 32), (PACKET_BITS, header(1, 48), 32)];
        let put = |raw_bytes: &mut Vec<u8>, location: usize, value: u32, width: u32| {
            for index in 0..width as usize {
                let bit = (value >> (width as usize - 1 - index)) & 1;
                let p = location + index;
                raw_bytes[p / 8] =
                    (raw_bytes[p / 8] & !(1 << (7 - p % 8))) | ((bit as u8) << (7 - p % 8));
            }
        };
        for &(location, item, this_item) in &bit_pattern {
            put(&mut payload, location, item, this_item);
        }
        put(&mut payload, 32, 100, 15);
        put(&mut payload, 132, 16300, 15);
        let c_start = PACKET_BITS + 32 + 48;
        put(&mut payload, c_start, 60, 15);
        let frame = read_frame(&payload, 32).unwrap();
        assert_eq!((frame.bits, frame.next), (100, Some(132)));
        let this_frame = read_frame(&payload, 132).unwrap();
        assert_eq!((this_frame.bits, this_frame.next), (16300, Some(c_start)));
        // Its last bits come from after packet 1's header.
        assert_eq!(this_frame.data.len(), 16300usize.div_ceil(8));
        assert_eq!(this_frame.data.last(), Some(&0xf0)); // unused bits stay zero
        let read_frame_result = read_frame(&payload, c_start).unwrap();
        assert_eq!(read_frame_result.bits, 60);
        // C was packet 1's only frame: the next would be in packet 2.
        assert_eq!(read_frame_result.next, None);
    }

    /// Deterministic noise: xorshift64, as in BCPack's noise test.
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// A number below `n`.
        fn below(&mut self, number: usize) -> usize {
            (self.next() % number as u64) as usize
        }

        /// `len` bytes of even noise, or of mostly zeros (`density` 1) or
        /// mostly ones (2), which take other paths through a frame.
        fn bytes(&mut self, length: usize, density: usize) -> Vec<u8> {
            (0..length)
                .map(|_| {
                    let next_result = self.next();
                    let (left, right, c) = (
                        next_result as u8,
                        (next_result >> 8) as u8,
                        (next_result >> 16) as u8,
                    );
                    match density {
                        0 => left,
                        1 => left & right & c,
                        _ => left | right | c,
                    }
                })
                .collect()
        }
    }

    /// Writes `value` as `n` bits, MSB first, at bit `pos`, over what is there.
    fn set_bits(raw_bytes: &mut [u8], position: usize, number: u32, value: u32) {
        for index in 0..number as usize {
            let (p, bit) = (
                position + index,
                (value >> (number as usize - 1 - index)) & 1,
            );
            raw_bytes[p / 8] =
                (raw_bytes[p / 8] & !(0x80 >> (p % 8))) | ((bit as u8) << (7 - p % 8));
        }
    }

    /// `packets` packets of one stream: back-to-back frames of noise after
    /// their length fields, 300 to 4299 bits long (so every packet but the
    /// last has a frame start, and at most 55 do), then padding of ones.
    /// The headers count the frames that begin in each packet. Also gives
    /// the number of frames.
    fn noise_stream(noise: &mut Noise, packets: usize, density: usize) -> (Vec<u8>, usize) {
        const PAYLOAD: usize = PACKET_BITS - HEADER_BITS;
        let mut payload = noise.bytes(packets * PACKET_BYTES, density);
        // Where payload bit `q` of the stream is in the buffer.
        let location =
            |number: usize| number / PAYLOAD * PACKET_BITS + HEADER_BITS + number % PAYLOAD;
        let mut headers = vec![(0u32, 0u32); packets];
        let (mut q, mut frames) = (0, 0);
        loop {
            let length = 300 + noise.below(4000);
            if q + length > packets * PAYLOAD {
                break;
            }
            let header = &mut headers[q / PAYLOAD];
            if header.0 == 0 {
                header.1 = (q % PAYLOAD) as u32;
            }
            header.0 += 1;
            for index in 0..LENGTH_BITS {
                let bit = (length >> (LENGTH_BITS - 1 - index)) as u32 & 1;
                set_bits(&mut payload, location(q + index as usize), 1, bit);
            }
            q += length;
            frames += 1;
        }
        for padding in q..packets * PAYLOAD {
            set_bits(&mut payload, location(padding), 1, 1);
        }
        for (index, &(total, first)) in headers.iter().enumerate() {
            set_bits(
                &mut payload,
                index * PACKET_BITS,
                32,
                total << 26 | first << 11,
            );
        }
        (payload, frames)
    }

    /// Packets of noise, streams of frames of noise, and such streams with
    /// headers and bits damaged: walking the frames from the first packet
    /// and decoding each, mono and stereo, gives a frame of samples per
    /// frame and ends within the frames the buffer can hold (each is over
    /// 15 bits and the walk only moves on).
    #[test]
    fn noise_packets_walk_and_decode() {
        let mut noise = Noise(0x2545_f491_4f6c_dd1d);
        for round in 0..60 {
            let packets = 1 + round % 4;
            let density = [0, 0, 1, 2][round / 3 % 4];
            let (mut payload, stored) = match round % 3 {
                0 => (noise.bytes(packets * PACKET_BYTES, density), 0),
                _ => noise_stream(&mut noise, packets, density),
            };
            if round % 3 == 2 {
                for _ in 0..1 + noise.below(3) {
                    let below_result = noise.below(packets);
                    set_bits(
                        &mut payload,
                        below_result * PACKET_BITS,
                        32,
                        noise.next() as u32,
                    );
                }
                for _ in 0..noise.below(16) {
                    let bit = noise.below(payload.len() * 8);
                    payload[bit / 8] ^= 0x80 >> (bit % 8);
                }
            }
            let allowance = payload.len() * 8 / 16;
            for channels in [1, 2] {
                let mut decoder = Decoder::new(channels, 48_000);
                let per_frame = FRAME_SAMPLES * channels;
                let (mut pcm, mut frames) = (Vec::new(), 0);
                let mut location =
                    packet(&payload, 0).map(|item| HEADER_BITS + item.first_frame_bit as usize);
                while let Some(frame) = location.and_then(|bit| read_frame(&payload, bit)) {
                    frames += 1;
                    let moves_on = frame.next.is_none_or(|following| following > frame.start);
                    assert!(frames <= allowance && moves_on, "round {round}");
                    let _ = decoder.decode(&frame.data, frame.bits, &mut pcm);
                    assert_eq!(pcm.len(), frames * per_frame, "round {round}");
                    location = frame.next;
                }
                if round % 3 == 1 {
                    // A clean stream: every frame is walked.
                    assert_eq!(frames, stored, "round {round}");
                }
                decoder.flush(&mut pcm);
                assert_eq!(pcm.len(), frames * per_frame + per_frame / 2);
            }
        }
    }

    /// Frames of noise, mono and stereo at each sample rate, with bit
    /// counts up to the end of the data: every decode gives one frame of
    /// samples, whether the frame decodes or not.
    #[test]
    fn noise_frames_decode_to_a_frame_of_samples() {
        let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
        for channels in [1, 2] {
            for rate in [24_000, 32_000, 44_100, 48_000] {
                let mut decoder = Decoder::new(channels, rate);
                let mut pcm = Vec::new();
                for round in 0..48 {
                    let payload = noise.bytes(round * 89 % 4096, [0, 0, 1, 2][round % 4]);
                    let bit_pattern = match round % 2 {
                        0 => payload.len() * 8,
                        _ => noise.below(payload.len() * 8 + 1),
                    };
                    pcm.clear();
                    let _ = decoder.decode(&payload, bit_pattern, &mut pcm);
                    assert_eq!(
                        pcm.len(),
                        FRAME_SAMPLES * channels,
                        "{channels} channels, {rate} Hz, round {round}"
                    );
                    if round % 16 == 15 {
                        decoder.reset();
                    }
                }
                pcm.clear();
                decoder.flush(&mut pcm);
                assert_eq!(pcm.len(), FRAME_SAMPLES / 2 * channels);
            }
        }
    }

    /// Bit counts past the end of a frame's data, up to `usize::MAX`: the
    /// decoding ends, with a frame of samples. A stereo tile header that ran
    /// out of data used to loop on the zeros past it for good (found by
    /// this test).
    #[test]
    fn noise_frames_with_bit_counts_past_the_data() {
        let mut noise = Noise(0xd1b5_4a32_d192_ed03);
        for channels in [1, 2] {
            let mut decoder = Decoder::new(channels, 48_000);
            let mut pcm = Vec::new();
            for round in 0..48 {
                let length = [0, 1, 2, 3, 5, 8, 40, 300][round % 8];
                let payload = noise.bytes(length, [0, 0, 1, 2][round / 8 % 4]);
                let bit_pattern = match round % 3 {
                    0 => payload.len() * 8 + 1 + noise.below(1 << 16),
                    1 => usize::MAX / 2 + noise.below(1 << 20),
                    _ => usize::MAX,
                };
                pcm.clear();
                let _ = decoder.decode(&payload, bit_pattern, &mut pcm);
                assert_eq!(
                    pcm.len(),
                    FRAME_SAMPLES * channels,
                    "{channels} channels, round {round}"
                );
            }
        }
    }

    /// `read_frame` from any bit of a buffer of noise and past it, and
    /// `packet` at any index: a frame read stays inside its limits.
    #[test]
    fn noise_offsets_read_a_frame_or_nothing() {
        let mut noise = Noise(0x6a09_e667_f3bc_c908);
        for round in 0..24 {
            let packets = 1 + round % 3;
            let payload = noise.bytes(packets * PACKET_BYTES, [0, 0, 1, 2][round % 4]);
            let everything = payload.len() * 8;
            let edges = [
                0,
                1,
                HEADER_BITS - 1,
                HEADER_BITS,
                PACKET_BITS - LENGTH_BITS as usize,
                PACKET_BITS - 1,
                PACKET_BITS,
                everything - 1,
                everything,
                everything + 1,
                usize::MAX / 2,
                usize::MAX - PACKET_BITS + 1,
                usize::MAX,
            ];
            let mut starts = edges.to_vec();
            starts.extend((0..32).map(|_| noise.below(everything)));
            for begin in starts {
                if let Some(frame) = read_frame(&payload, begin) {
                    let lengths = LENGTH_BITS as usize + 1..0x7fff;
                    assert!(lengths.contains(&frame.bits), "start {begin}");
                    assert_eq!(frame.data.len(), frame.bits.div_ceil(8));
                    if let Some(following) = frame.next {
                        assert!(
                            following > begin && following / 8 < payload.len(),
                            "start {begin}"
                        );
                    }
                }
            }
            let far = usize::MAX / PACKET_BYTES;
            for index in [0, packets - 1, packets, far, usize::MAX] {
                assert_eq!(
                    packet(&payload, index).is_some(),
                    index < packets,
                    "{index}"
                );
            }
        }
    }

    /// Walks and decodes saved input buffers (`VELO_XMA_STREAMS=<dir>` of
    /// `*.xma` files with their `*.ctx` context words, made outside the
    /// repository): the frames walked from the first packet must be the
    /// frames the packet headers count, and every frame must decode.
    #[test]
    #[ignore = "needs streams outside the repository"]
    fn walks_saved_streams() {
        let folder = std::env::var("VELO_XMA_STREAMS").unwrap();
        let mut bad = 0;
        let mut streams = 0;
        for record in std::fs::read_dir(folder).unwrap() {
            let file_path = record.unwrap().path();
            if file_path.extension().is_none_or(|value| value != "xma") {
                continue;
            }
            streams += 1;
            let payload = std::fs::read(&file_path).unwrap();
            let counted: u32 = (0..payload.len() / PACKET_BYTES)
                .map(|index| packet(&payload, index).unwrap().frames)
                .sum();
            // Context word 1: sample rate in bits 27-28, stereo in bit 29.
            let context = std::fs::read(file_path.with_extension("ctx")).unwrap();
            let data_word = u32::from_le_bytes(context[4..8].try_into().unwrap());
            let rate = [24_000, 32_000, 44_100, 48_000][(data_word >> 27 & 3) as usize];
            let mut decoder = Decoder::new(1 + (data_word >> 29 & 1) as usize, rate);
            let (mut walked, mut errors, mut peak, mut pcm) = (0, 0, 0i16, Vec::new());
            let mut location =
                Some(HEADER_BITS + packet(&payload, 0).unwrap().first_frame_bit as usize);
            while let Some(frame) = location.and_then(|bit| read_frame(&payload, bit)) {
                pcm.clear();
                errors += decoder.decode(&frame.data, frame.bits, &mut pcm).is_err() as u32;
                peak = pcm.iter().fold(peak, |p, s| p.max(s.saturating_abs()));
                walked += 1;
                location = frame.next;
            }
            println!(
                "{}: {} packets, {counted} frames counted, {walked} walked, {errors} bad, peak {peak}",
                file_path.display(),
                payload.len() / PACKET_BYTES
            );
            bad += u32::from(walked != counted || errors > 0);
        }
        assert!(streams > 0, "VELO_XMA_STREAMS contains no .xma files");
        assert_eq!(bad, 0);
    }

    /// Decodes a stream's packets and compares with a reference decode of
    /// the same file (16-bit PCM): `VELO_XMA_REFERENCE=<dir>` holding
    /// `mono.xmadata`/`mono.ref` and `stereo.xmadata`/`stereo.ref` (made
    /// outside the repository).
    #[test]
    #[ignore = "needs reference files outside the repository"]
    fn matches_a_reference_decoder() {
        let folder = std::path::PathBuf::from(std::env::var("VELO_XMA_REFERENCE").unwrap());
        for (name, channels) in [("mono", 1), ("stereo", 2)] {
            let payload = std::fs::read(folder.join(format!("{name}.xmadata"))).unwrap();
            let reference: Vec<i16> = std::fs::read(folder.join(format!("{name}.ref")))
                .unwrap()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&item| i16::from_le_bytes(item))
                .collect();
            let mut decoder = Decoder::new(channels, 48_000);
            let mut pcm = Vec::new();
            let mut location =
                Some(HEADER_BITS + packet(&payload, 0).unwrap().first_frame_bit as usize);
            let mut errors = 0;
            while let Some(frame) = location.and_then(|bit| read_frame(&payload, bit)) {
                errors += decoder.decode(&frame.data, frame.bits, &mut pcm).is_err() as usize;
                location = frame.next;
            }
            // Find the decoder delay, then measure the error.
            let best = (0..2048 / channels)
                .map(|index| {
                    let n = reference.len().min(pcm.len() - index * channels);
                    let sum_result: f64 = (0..n)
                        .map(|this_index| {
                            (pcm[index * channels + this_index] as f64
                                - reference[this_index] as f64)
                                .powi(2)
                        })
                        .sum();
                    (sum_result, index, n)
                })
                .min_by(|first, second| first.0.total_cmp(&second.0))
                .unwrap();
            let signal: f64 = reference
                .iter()
                .map(|&this_reference| (this_reference as f64).powi(2))
                .sum();
            let snr = 10.0 * (signal / best.0.max(1.0)).log10();
            println!(
                "{name}: {} samples, {errors} bad frames, delay {} samples, SNR {snr:.1} dB",
                pcm.len() / channels,
                best.1
            );
            assert!(errors == 0 && snr > 40.0);
        }
    }

    #[test]
    fn read_frame_into_reuses_buffer_and_matches_read_frame() {
        let mut payload = vec![0u8; 2 * PACKET_BYTES];
        // Two packets with header frames=2, first_frame_bit=0, skip=0.
        payload[0..4].copy_from_slice(&(2u32 << 26).to_be_bytes());
        payload[PACKET_BYTES..PACKET_BYTES + 4].copy_from_slice(&(1u32 << 26).to_be_bytes());
        // Write two simple frames in packet 0 at bit 32 (40 bits) and bit 72 (48 bits).
        let write_length = |buffer: &mut [u8], bit_position: usize, length: u16| {
            for index in 0..15 {
                let bit = ((length >> (14 - index)) & 1) as u8;
                let p = bit_position + index;
                buffer[p / 8] |= bit << (7 - (p % 8));
            }
        };
        write_length(&mut payload, 32, 40);
        payload[6] = 0xAB;
        write_length(&mut payload, 72, 48);
        payload[12] = 0xCD;
        let mut scratch = Vec::new();
        let frame_into = read_frame_into(&payload, 32, &mut scratch).unwrap();
        let frame = read_frame(&payload, 32).unwrap();
        assert_eq!(
            (frame_into.bits, frame_into.start, frame_into.next),
            (frame.bits, frame.start, frame.next)
        );
        assert_eq!(scratch, frame.data);
        let limit = scratch.capacity();
        let m1 = read_frame_into(&payload, frame_into.next.unwrap(), &mut scratch).unwrap();
        let f1 = read_frame(&payload, frame.next.unwrap()).unwrap();
        assert_eq!((m1.bits, m1.start, m1.next), (f1.bits, f1.start, f1.next));
        assert_eq!(scratch, f1.data);
        assert_eq!(scratch.capacity(), limit);
    }

    #[test]
    fn read_frame_into_reserves_need_before_reading_bytes() {
        // Truncated buffer with a valid 512-bit (64-byte) frame header at bit 32:
        // byte reading fails before pushing all 64 bytes, so `scratch.capacity() >= 64`
        // proves `read_frame_into` reserved `need` up front rather than `need - cap`.
        let mut truncated = vec![0u8; 8];
        put_bits(&mut truncated, HEADER_BITS, LENGTH_BITS, 512);
        let need = 512usize.div_ceil(8);
        let mut scratch = vec![0x5Au8; 40];
        let limit = scratch.capacity();
        assert!(limit > 0 && limit < need && need - limit < limit);
        assert!(read_frame_into(&truncated, HEADER_BITS, &mut scratch).is_none());
        assert!(scratch.is_empty());
        assert!(scratch.capacity() >= need);

        // Verify a valid 512-bit (64-byte) frame starting from cap=40 < need=64.
        let mut payload = vec![0u8; PACKET_BYTES];
        put_bits(&mut payload, 0, 32, 1 << 26);
        put_bits(&mut payload, HEADER_BITS, LENGTH_BITS, 512);
        payload[6..68].fill(0x5A);
        let mut scratch = Vec::with_capacity(40);
        let limit = scratch.capacity();
        assert!(limit > 0 && limit < need && need - limit < limit);
        let metadata = read_frame_into(&payload, HEADER_BITS, &mut scratch).unwrap();
        let frame = read_frame(&payload, HEADER_BITS).unwrap();
        assert_eq!(
            (metadata.bits, metadata.start, metadata.next),
            (frame.bits, frame.start, frame.next)
        );
        assert_eq!(scratch, frame.data);
        assert!(scratch.capacity() >= need);
    }

    #[test]
    fn bad_frame_in_later_subframe_outputs_silence() {
        let codes_result = codes();
        let mut frame = vec![0u8; 64];
        let mut bw = 0usize;
        let put_at = |buffer: &mut [u8], position: &mut usize, bit_pattern: u32, number: u32| {
            set_bits(buffer, *position, number, bit_pattern);
            *position += number as usize;
        };
        put_at(&mut frame, &mut bw, 0, LENGTH_BITS);
        put_at(&mut frame, &mut bw, 1, 1); // fixed
        put_at(&mut frame, &mut bw, 1, 1);
        put_at(&mut frame, &mut bw, 0, 1); // subframe 0 = 256 samples
        put_at(&mut frame, &mut bw, 1, 1);
        put_at(&mut frame, &mut bw, 0, 1); // subframe 1 = 256 samples
        put_at(&mut frame, &mut bw, 0, 8); // drc
        put_at(&mut frame, &mut bw, 0, 1); // trim
        // Subframe 0: valid 256-sample subframe with a non-zero coefficient so
        // `window_overlap` writes non-zero samples into `ch[0].out[..FRAME_SAMPLES / 2]`.
        put_at(&mut frame, &mut bw, 0, 1); // ext fill
        put_at(&mut frame, &mut bw, 0, 1); // reserved = 0
        put_at(&mut frame, &mut bw, 1, 1); // transmit_coefs = true
        put_at(&mut frame, &mut bw, 1, 1); // transmit_num_vec_coeffs = true
        let vec_bits = log2(256usize.div_ceil(4)) + 1;
        put_at(&mut frame, &mut bw, 0, vec_bits); // num_vec_coeffs = 0
        put_at(&mut frame, &mut bw, 20, 6); // quant_step delta = +20
        let mut dec = Decoder::new(1, 48_000);
        let bands = dec.num_sfb[1];
        put_at(&mut frame, &mut bw, 0, 2); // sf step = 1
        put_at(&mut frame, &mut bw, 0xffff_ffff, bands as u32); // all deltas = 0
        let &(c0_nz, c0_nz_length, _) = codes_result.coef[0]
            .codes
            .iter()
            .find(|code| code.2 == 2)
            .unwrap();
        let &(c0_end, c0_end_length, _) = codes_result.coef[0]
            .codes
            .iter()
            .find(|code| code.2 == 1)
            .unwrap();
        put_at(&mut frame, &mut bw, 0, 1); // table = 0
        put_at(
            &mut frame,
            &mut bw,
            c0_nz >> (32 - c0_nz_length),
            c0_nz_length as u32,
        );
        put_at(&mut frame, &mut bw, 1, 1); // positive sign
        put_at(
            &mut frame,
            &mut bw,
            c0_end >> (32 - c0_end_length),
            c0_end_length as u32,
        );
        // Subframe 1: fail on the reserved bit after subframe 0 already ran.
        put_at(&mut frame, &mut bw, 0, 1); // ext fill
        put_at(&mut frame, &mut bw, 1, 1); // reserved = 1 -> Err("reserved bit")
        let total_bits = bw + 8;
        set_bits(&mut frame, 0, LENGTH_BITS, total_bits as u32);

        let mut output = Vec::new();
        assert!(dec.decode(&frame, total_bits, &mut output).is_err());
        assert_eq!((dec.ch[0].cur_subframe, dec.ch[0].prev_block_len), (1, 256));
        assert_eq!(output.len(), FRAME_SAMPLES);
        assert!(output.iter().all(|&this_output| this_output == 0));

        output.clear();
        dec.flush(&mut output);
        assert_eq!(output.len(), FRAME_SAMPLES / 2);
        assert!(output.iter().all(|&this_output| this_output == 0));

        // Even with non-zero prior overlap, a failing frame clears the whole channel output.
        let mut dec = Decoder::new(1, 48_000);
        dec.ch[0].out[..FRAME_SAMPLES / 2].fill(0.25);
        output.clear();
        assert!(dec.decode(&frame, total_bits, &mut output).is_err());
        assert_eq!(output.len(), FRAME_SAMPLES);
        assert!(output.iter().all(|&this_output| this_output == 0));
    }

    #[test]
    fn packet_cursor_matches_read_frame_into_across_frames_packets_and_seeks() {
        let mut payload = vec![0u8; 2 * PACKET_BYTES];
        // Packet 0: 4 frames starting at bit 0 of payload (bit 32), each 45 bits long.
        let h0: u32 = 4 << 26;
        payload[0..4].copy_from_slice(&h0.to_be_bytes());
        let mut bit = HEADER_BITS;
        let mut starts = Vec::new();
        for index in 0..4u32 {
            starts.push(bit);
            set_bits(&mut payload, bit, LENGTH_BITS, 45);
            set_bits(&mut payload, bit + LENGTH_BITS as usize, 8, 0xA0 + index);
            bit += 45;
        }
        // Packet 1: 2 frames starting at payload bit 5, lengths 37 and 61.
        let h1: u32 = (2 << 26) | (5 << 11);
        payload[PACKET_BYTES..PACKET_BYTES + 4].copy_from_slice(&h1.to_be_bytes());
        let mut bit1 = PACKET_BITS + HEADER_BITS + 5;
        for (index, length) in [37u32, 61].into_iter().enumerate() {
            starts.push(bit1);
            set_bits(&mut payload, bit1, LENGTH_BITS, length);
            set_bits(
                &mut payload,
                bit1 + LENGTH_BITS as usize,
                8,
                0xB0 + index as u32,
            );
            bit1 += length as usize;
        }

        let mut cursor = PacketCursor::default();
        let mut out_fast = Vec::new();
        let mut out_ref = Vec::new();
        let mut position = Some(starts[0]);
        let mut visited = 0usize;
        while let Some(location) = position {
            let m_fast =
                read_frame_into_with_cursor(&payload, location, &mut out_fast, &mut cursor)
                    .unwrap();
            let m_ref = read_frame_into(&payload, location, &mut out_ref).unwrap();
            assert_eq!(
                (m_fast.bits, m_fast.start, m_fast.next),
                (m_ref.bits, m_ref.start, m_ref.next)
            );
            assert_eq!(out_fast, out_ref);
            // Within packet 0 frames 0..3, cursor caches frame_index = 1, 2, 3.
            if visited < 3 {
                assert_eq!(cursor.frame_index, Some((visited + 1) as u32));
            }
            position = m_fast.next;
            visited += 1;
        }
        assert_eq!(visited, 6);

        // Random seek backwards invalidates the cursor cleanly and matches read_frame_into.
        let m_seek =
            read_frame_into_with_cursor(&payload, starts[2], &mut out_fast, &mut cursor).unwrap();
        let m_ref = read_frame_into(&payload, starts[2], &mut out_ref).unwrap();
        assert_eq!(
            (m_seek.bits, m_seek.start, m_seek.next),
            (m_ref.bits, m_ref.start, m_ref.next)
        );
        assert_eq!(out_fast, out_ref);
        assert_eq!(cursor.frame_index, Some(3));
    }

    fn pack_bits(fields: &[(u32, u32)]) -> (Vec<u8>, usize) {
        let mut output = Vec::new();
        let mut current = 0u8;
        let mut consumed = 0u32;
        let mut total = 0usize;
        for &(value, count) in fields {
            for shift in (0..count).rev() {
                current = (current << 1) | (((value >> shift) & 1) as u8);
                consumed += 1;
                total += 1;
                if consumed == 8 {
                    output.push(current);
                    current = 0;
                    consumed = 0;
                }
            }
        }
        if consumed > 0 {
            output.push(current << (8 - consumed));
        }
        (output, total)
    }

    fn subframe_quant_step(quant_fields: &[(u32, u32)]) -> i32 {
        let mut dec = Decoder::new(1, 48_000);
        dec.ch[0].num_subframes = 1;
        dec.ch[0].subframe_len[0] = FRAME_SAMPLES;
        let mut fields = vec![(0, 1), (0, 1), (1, 1), (0, 1)];
        fields.extend_from_slice(quant_fields);
        let (payload, finish) = pack_bits(&fields);
        let mut bit_pattern = Bits::new(&payload, finish);
        let _ = dec.subframe(&mut bit_pattern);
        dec.ch[0].quant_step
    }

    #[test]
    fn quant_step_extension_handles_exact_and_short_bit_boundaries() {
        assert_eq!(subframe_quant_step(&[(0b10_0000, 6), (1, 5)]), 90 - 32 - 1);
        assert_eq!(subframe_quant_step(&[(0b10_0000, 6)]), 90 - 32);
        assert_eq!(subframe_quant_step(&[(0b01_1111, 6)]), 90 + 31);
        assert_eq!(
            subframe_quant_step(&[(0b01_1111, 6), (31, 5)]),
            90 + 31 + 31
        );
        assert_eq!(
            subframe_quant_step(&[(0b10_0000, 6), (31, 5), (0, 4)]),
            90 - 32 - 31
        );
        assert_eq!(
            subframe_quant_step(&[(0b10_0000, 6), (31, 5), (5, 5), (0, 8)]),
            90 - 32 - 31 - 5
        );
        assert_eq!(
            subframe_quant_step(&[(0b01_1111, 6), (31, 5), (5, 5), (0, 8)]),
            90 + 31 + 31 + 5
        );
    }

    #[test]
    fn truncated_quant_extension_still_fails_full_decode_and_keeps_timing() {
        let bit_pattern = LENGTH_BITS + 11 + 4 + 6 + 5 + 4;
        let (payload, finish) = pack_bits(&[
            (bit_pattern, LENGTH_BITS),
            (1, 1),
            (0, 10),
            (0b0010, 4),
            (31, 6),
            (31, 5),
            (15, 4),
        ]);
        let mut dec = Decoder::new(1, 48_000);
        let mut output = Vec::new();
        assert!(dec.decode(&payload, finish, &mut output).is_err());
        assert_eq!(dec.ch[0].quant_step, 152);
        assert_eq!(output, vec![0; FRAME_SAMPLES]);
    }

    fn reference_peek(raw_bytes: &[u8], position: usize) -> u32 {
        let mut v = 0u64;
        for index in 0..5 {
            v = v << 8 | u64::from(*raw_bytes.get(position / 8 + index).unwrap_or(&0));
        }
        (v << (24 + position % 8) >> 32) as u32
    }

    #[test]
    fn reservoir_matches_byte_reader_at_every_offset_width_and_tail() {
        let mut random = Noise(0xb02e_fe43);
        for length in 0..=32usize {
            let payload: Vec<_> = (0..length).map(|_| random.next() as u8).collect();
            for position in 0..=length * 8 + 33 {
                let reference_peek_result = reference_peek(&payload, position);
                for index in 0..=32usize {
                    let finish = (length * 8).saturating_sub(index % 8);
                    let mut bit_pattern = Bits::new(&payload, finish);
                    bit_pattern.skip(position);
                    assert_eq!(bit_pattern.peek32(), reference_peek_result);
                    assert_eq!(bit_pattern.consumed(), position);
                    let expected = (u64::from(reference_peek_result) >> (32 - index)) as u32;
                    assert_eq!(bit_pattern.read(index as u32), expected);
                    assert_eq!(
                        bit_pattern.peek32(),
                        reference_peek(&payload, position + index)
                    );
                    assert_eq!(bit_pattern.consumed(), position + index);
                    assert_eq!(bit_pattern.overread(), position + index > finish);
                    if index != 0 {
                        let mut signed = Bits::new(&payload, finish);
                        signed.skip(position);
                        assert_eq!(
                            signed.signed(index as u32),
                            (reference_peek_result as i32) >> (32 - index)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn reservoir_mixed_reads_skips_and_vlc_match_reference_through_eof() {
        let mut random = Noise(0x10fc_374b);
        for length in 0..256usize {
            let payload: Vec<_> = (0..length).map(|_| random.next() as u8).collect();
            let finish = random.below(length * 8 + 9);
            let mut bit_pattern = Bits::new(&payload, finish);
            let mut position = 0;
            while position < length * 8 + 96 {
                let reference_peek_result = reference_peek(&payload, position);
                match random.below(5) {
                    0 => {
                        assert_eq!(bit_pattern.bit(), reference_peek_result >> 31 != 0);
                        position += 1;
                    }
                    1 => {
                        let below_result = random.below(98);
                        bit_pattern.skip(below_result);
                        position += below_result;
                    }
                    2 => {
                        let mut limit = 0u64;
                        let &(symbol, width) = SCALE
                            .iter()
                            .find(|&&(_, width)| {
                                limit += 1u64 << (32 - width);
                                u64::from(reference_peek_result) < limit
                            })
                            .unwrap();
                        assert_eq!(codes().scale.read(&mut bit_pattern), i32::from(symbol) - 60);
                        position += usize::from(width);
                    }
                    3 => {
                        let n = 1 + random.below(32);
                        assert_eq!(
                            bit_pattern.signed(n as u32),
                            (reference_peek_result as i32) >> (32 - n)
                        );
                        position += n;
                    }
                    _ => {
                        let below_result = random.below(33);
                        assert_eq!(
                            bit_pattern.read(below_result as u32),
                            (u64::from(reference_peek_result) >> (32 - below_result)) as u32
                        );
                        position += below_result;
                    }
                }
                assert_eq!(bit_pattern.consumed(), position);
                assert_eq!(bit_pattern.overread(), position > finish);
            }
        }
    }

    #[test]
    fn wide_frame_copy_preserves_truncated_packet_prefixes() {
        for shift in 0..8 {
            let mut payload = [0xadu8; PACKET_BYTES + 48];
            payload[..4].copy_from_slice(&(1u32 << 26).to_be_bytes());
            let begin = PACKET_BITS - 128 + shift;
            let bit_pattern = 333usize;
            let data_word =
                ((bit_pattern as u32) << (32 - LENGTH_BITS - shift as u32)).to_be_bytes();
            payload[begin / 8..begin / 8 + 4].copy_from_slice(&data_word);
            for length in PACKET_BYTES - 16..=payload.len() {
                let payload = &payload[..length];
                let mut cursor = Cursor {
                    data: payload,
                    pos: begin,
                };
                let mut expected = Vec::new();
                let has_length = cursor.bits(LENGTH_BITS).is_some();
                cursor.pos = begin;
                let complete = has_length
                    && (0..bit_pattern).step_by(8).all(|index| {
                        let n = (bit_pattern - index).min(8) as u32;
                        let Some(v) = cursor.bits(n) else {
                            return false;
                        };
                        expected.push((v << (8 - n)) as u8);
                        true
                    });
                let mut actual = Vec::new();
                assert_eq!(
                    read_frame_into(payload, begin, &mut actual).is_some(),
                    complete
                );
                if complete {
                    assert_eq!(actual, expected, "shift={shift} len={length}");
                }
            }
        }
    }

    #[test]
    fn wide_shifted_frame_copy_matches_the_bit_cursor_within_a_packet() {
        let mut noise = Noise(0x5eed_c0de);
        let mut payload = noise.bytes(2 * PACKET_BYTES, 0);
        payload[..4].copy_from_slice(&(1u32 << 26).to_be_bytes());
        for shift in 0..8 {
            for bit_pattern in [16usize, 23, 64, 71, 72, 73, 127, 128, 129, 1000, 4097] {
                let begin = HEADER_BITS + 8 + shift;
                set_bits(&mut payload, begin, LENGTH_BITS, bit_pattern as u32);
                let mut cursor = Cursor {
                    data: &payload,
                    pos: begin,
                };
                let mut expected = Vec::new();
                for index in (0..bit_pattern).step_by(8) {
                    let n = (bit_pattern - index).min(8) as u32;
                    expected.push((cursor.bits(n).unwrap() << (8 - n)) as u8);
                }
                let mut actual = Vec::new();
                let metadata = read_frame_into(&payload, begin, &mut actual).unwrap();
                assert_eq!(metadata.bits, bit_pattern);
                assert_eq!(actual, expected, "shift={shift} bits={bit_pattern}");
            }
        }
    }

    fn pcm_cases() -> Vec<f32> {
        let mut random = Noise(0xd7a2_b501);
        let mut values = Vec::new();
        for item in [
            0.0,
            f32::from_bits(1),
            f32::MIN_POSITIVE,
            f32::MAX,
            f32::NAN,
            f32::from_bits(0x7f80_0001),
            f32::INFINITY,
            0.499_999_97,
            0.5,
            1.0,
            1.5,
            32767.4 / 32768.0,
            32767.6 / 32768.0,
            32768.4 / 32768.0,
            32768.5 / 32768.0,
            32768.6 / 32768.0,
        ] {
            values.extend([item, -item]);
        }
        for index in 0..32768 {
            let half = ((index as f32 + 0.5) / 32768.0).to_bits();
            for bit_pattern in half - 1..=half + 1 {
                let from_bits_result = f32::from_bits(bit_pattern);
                values.extend([from_bits_result, -from_bits_result]);
            }
        }
        for _ in 0..100_000 {
            values.push(random.next() as i32 as f32 / 1_073_741_824.0);
            values.push(f32::from_bits(random.next() as u32));
        }
        values
    }

    #[test]
    fn pcm_kernels_match_scalar_at_all_half_steps_random_values_and_tails() {
        let values = pcm_cases();
        let reversed: Vec<_> = values.iter().rev().copied().collect();
        let mut kernels = vec![PcmKernel::select(None)];
        #[cfg(target_arch = "x86_64")]
        {
            kernels.push(PcmKernel::Sse2);
            if std::is_x86_feature_detected!("avx2") {
                kernels.push(PcmKernel::Avx2);
            }
        }
        for kernel in kernels {
            for item in (0..=33).chain([values.len()]) {
                for channels in [1, 2] {
                    let mut output = vec![12345; item * channels + 2];
                    let right = (channels == 2).then_some(&reversed[..item]);
                    kernel.pcm(&values[..item], right, &mut output[1..1 + item * channels]);
                    assert_eq!((output[0], output[item * channels + 1]), (12345, 12345));
                    for index in 0..item {
                        assert_eq!(
                            output[1 + index * channels],
                            to_i16(values[index]),
                            "{kernel:?} i={index}"
                        );
                        if let Some(this_right) = right {
                            assert_eq!(
                                output[2 + index * channels],
                                to_i16(this_right[index]),
                                "{kernel:?} i={index}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn pcm_kernel_selection_honours_the_scalar_switch() {
        assert_eq!(PcmKernel::select(Some("0")), PcmKernel::Scalar);
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            PcmKernel::select(None),
            if std::is_x86_feature_detected!("avx2") {
                PcmKernel::Avx2
            } else {
                PcmKernel::Sse2
            }
        );
    }
}
