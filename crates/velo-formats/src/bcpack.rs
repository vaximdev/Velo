//! BCPack: lossless packing of BC1-BC7 block streams, as the console's
//! DirectStorage hardware unpacks them. Decode only; BC2 is left out (no
//! title data uses it).
//!
//! A packed stream has no header. It is 12 or 16 interleaved rANS *lanes*;
//! each lane is a run of fragments (header byte, length, payload) coded with
//! one of 128 static models, and a fixed schedule decides which lane takes
//! the next input byte. The lanes' symbols form one record per block: two
//! back references (to one of the last 256 blocks, or to a per-format
//! dictionary that stands in for blocks -1 to -255) and the residuals of the
//! endpoints and indices against them. The models, the index rank tables,
//! the BC7 control codes and the dictionaries are constants of the format,
//! kept in `bcpack-tables.bin` beside this file ([`Tables::builtin`]).
//!
//! The lanes are decoded 64 blocks at a time, the blocks made from those
//! records before the next ones: one lane step at a time, or with AVX2 all
//! 16 lanes' steps of a round at once (`bcpack/avx2.rs`; with it the
//! title's streams decode 2.5 to 3.8 times as fast as before).
//! `bcpack/reference.rs` keeps the first decoder, which the tests hold this
//! one to byte for byte.

use std::array;
use std::env;
use std::error;
use std::fmt;

mod avx2;
#[cfg(target_arch = "x86_64")]
mod bc7_fast;
#[cfg(test)]
mod reference;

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

/// The tables velo ships with (see [`Tables::parse`]).
const BUILTIN: &[u8] = include_bytes!("bcpack-tables.bin");

/// What decides this decoder's output: its source and its tables. The
/// storage module's store of decoded results is valid only for the decoder
/// that filled it, and is emptied when either changes.
pub const IDENTITY: [&[u8]; 4] = [
    include_bytes!("bcpack.rs"),
    include_bytes!("bcpack/avx2.rs"),
    include_bytes!("bcpack/bc7_fast.rs"),
    BUILTIN,
];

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

/// `VELO_BCPACK_OLD_BC7=1`: read the BC7 dictionary's indices as before the
/// fix (skip the word after the widths, 31 indices), for an A/B. Off by
/// default: that reading differs from the console's decoder.
pub fn old_bc7_reading() -> bool {
    env::var_os("VELO_BCPACK_OLD_BC7").is_some_and(|value| value == "1")
}

/// The format's constant tables.
pub struct Tables {
    #[cfg(target_arch = "x86_64")]
    packed_bc7: std::sync::OnceLock<(Vec<bc7_fast::Control>, Vec<bc7_fast::History>)>,
    /// Each bucket's first slot; 65536 past the model's last, and one more
    /// 65536 at the end so a bucket always has a next start.
    start: [[u32; BUCKETS + 1]; MODELS],
    /// Per model, the bucket of the first slot of each 256-slot window: the
    /// search for a slot's bucket starts there and seldom moves on.
    bucket: Box<[[u8; 256]; MODELS]>,
    /// Per model and bucket, what a decode in it needs ([`rans`]).
    slots: Box<[[Slot; BUCKETS]; MODELS]>,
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

/// A bucket of a model, for decoding.
#[derive(Clone, Copy, Default)]
struct Slot {
    /// The first slot whose offset counts (bucket 0: 1, its slot 0 is never used).
    start: u32,
    /// The frequency of each of its symbols (bucket 0: one less).
    freq: u32,
    /// Its first symbol.
    base: u32,
    /// ceil(2^32 / freq), the exact division for offsets below 2^16 (bucket
    /// 0: 0, it holds one symbol).
    recip: u64,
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
        Tables::parse(BUILTIN)
    }

    /// Reads the table file: 128 x 9 u16 model frequencies (per bucket, the
    /// frequency of each of its symbols), the rank tables (BC1 256 B, BC3
    /// alpha 64 B and colour 256 B, BC4 64 B, BC5 64 B), 512 u16 BC7 control
    /// words, then 255 dictionary entries per format in format order: BC1
    /// 6 + 16 B, BC3 8 + 32 B, BC4 2 + 16 B, BC5 4 + 32 B, BC6H (u8 mode,
    /// 12 u16, u8 mode, 16 i16), BC7 (u16 control, 24 u16, 2 u8, 32 i16).
    /// Little-endian, no padding. Every model must tile 65536.
    pub fn parse(raw_bytes: &[u8]) -> Result<Tables, Error> {
        Tables::parse_with(raw_bytes, old_bc7_reading())
    }

    /// [`Tables::parse`], with the BC7 dictionary's indices read as before
    /// the fix when `old_bc7` is set (see [`old_bc7_reading`]).
    pub fn parse_with(raw_bytes: &[u8], old_bc7: bool) -> Result<Tables, Error> {
        if raw_bytes.len() != TABLES_SIZE {
            return Err(Error("table file has the wrong size"));
        }
        let mut r = Reader(raw_bytes);
        let mut freq = [[0u32; BUCKETS]; MODELS];
        let mut begin = [[0u32; BUCKETS + 1]; MODELS];
        let mut bucket = Box::new([[0u8; 256]; MODELS]);
        let mut slots = Box::new([[Slot::default(); BUCKETS]; MODELS]);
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
                slots[index][this_index] = if this_index == 0 {
                    Slot {
                        start: 1,
                        freq: freq[index][0] - 1,
                        base: 0,
                        recip: 0,
                    }
                } else {
                    Slot {
                        start: location,
                        freq: freq[index][this_index],
                        base: 1 << (this_index - 1),
                        recip: (1u64 << 32).div_ceil(u64::from(freq[index][this_index])),
                    }
                };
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
                // The 32 index slots follow the widths. The first word holds
                // the widths again in all entries but the first, yet the
                // console's decoder (GDK BCPack.dll, compared byte for byte on
                // the title's streams) takes it as pixel 0's index: read the
                // old way, the stored indices land one pixel early and BC7
                // blocks built from the dictionary come out wrong. The last
                // word spills into set 1, which no entry uses (0 bits).
                if old_bc7 {
                    // The reading before the fix: skip the word, 31 indices.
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
            #[cfg(target_arch = "x86_64")]
            packed_bc7: std::sync::OnceLock::new(),
            start: begin,
            bucket,
            slots,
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
/// lanes need are ignored, a stream that runs out is an error. After an
/// error `dst` holds some of the blocks.
pub fn decode(bc: u8, source: &[u8], target: &mut [u8], tables: &Tables) -> Result<(), Error> {
    decode_with(bc, source, target, tables, avx2::usable())
}

/// [`decode`], with the lanes stepped 16 at a time (AVX2) or one at a time.
fn decode_with(
    bc: u8,
    source: &[u8],
    target: &mut [u8],
    tables: &Tables,
    vector: bool,
) -> Result<(), Error> {
    let block = match bc {
        1 | 4 => 8,
        3 | 5 | 6 | 7 => 16,
        _ => return Err(Error("unsupported BC format")),
    };
    if target.is_empty() || !target.len().is_multiple_of(block) {
        return Err(Error("destination is not a whole number of blocks"));
    }
    let this_tables = tables;
    let (widths, per) = layout(bc);
    let lanes = Lanes::new(widths, per, source, vector);
    #[cfg(target_arch = "x86_64")]
    if bc == 7 && vector && bc7_fast::usable() {
        return blocks(this_tables, lanes, target, block, packed_bc7(this_tables));
    }
    match bc {
        1 => blocks(
            this_tables,
            lanes,
            target,
            block,
            plain(
                &this_tables.bc1,
                &BC1,
                |s| bc1_residual(this_tables, s),
                bc1_pack,
            ),
        ),
        3 => blocks(
            this_tables,
            lanes,
            target,
            block,
            plain(
                &this_tables.bc3,
                &BC3,
                |s| bc3_residual(this_tables, s),
                bc3_pack,
            ),
        ),
        4 => blocks(
            this_tables,
            lanes,
            target,
            block,
            plain(
                &this_tables.bc4,
                &BC4,
                |s| bc4_residual(this_tables, s),
                bc4_pack,
            ),
        ),
        5 => blocks(
            this_tables,
            lanes,
            target,
            block,
            plain(
                &this_tables.bc5,
                &BC5,
                |s| bc5_residual(this_tables, s),
                bc5_pack,
            ),
        ),
        6 => BC6_HISTORY.with_borrow_mut(|history| {
            blocks(
                this_tables,
                lanes,
                target,
                block,
                bc6(&this_tables.bc6, history),
            )
        }),
        _ => BC7_HISTORY.with_borrow_mut(|history| {
            blocks(this_tables, lanes, target, block, bc7(this_tables, history))
        }),
    }
}

/// A format's lanes (the symbol width of each) and symbols per block.
fn layout(bc: u8) -> (&'static [u8], usize) {
    match bc {
        1 => (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1),
        3 => (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2),
        4 => (&[7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 1),
        5 => (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2),
        6 => (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2),
        _ => (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2),
    }
}

/// Blocks whose records are decoded before the blocks are made from them:
/// the records stay in the first-level cache.
const CHUNK: usize = 64;
/// Lanes that can neither read nor deliver for a few rounds.
const STUCK: Error = Error("the stream ends early or is corrupt");
/// Room after the records for the vector path's whole-row stores.
const RECORD_SLACK: usize = 32;

/// The fast path's controls and dictionary, made once from the tables.
#[cfg(target_arch = "x86_64")]
fn packed_bc7(tables: &Tables) -> impl FnMut(usize, &[u8], &mut [u8]) -> Result<(), Error> + '_ {
    let (controls, dictionary) = tables.packed_bc7.get_or_init(|| {
        (
            tables
                .ctrl7
                .iter()
                .copied()
                .map(bc7_fast::Control::new)
                .collect(),
            tables
                .bc7
                .iter()
                .map(bc7_fast::History::from_dictionary)
                .collect(),
        )
    });
    let mut history = [bc7_fast::History::default(); HISTORY];
    move |i, record, block| {
        // SAFETY: this path is selected only when BMI2 is available (`bc7_fast::usable()`).
        unsafe {
            bc7_fast::decode_block(
                i,
                record.try_into().unwrap(),
                block,
                controls,
                dictionary,
                &mut history,
            )
        }
    }
}

/// Decodes the lanes `CHUNK` blocks at a time and makes each block from its
/// record with `make` (given the block number). An error of the lanes wins
/// over one of a block, as when all records were decoded first.

fn blocks(
    tables: &Tables,
    mut lanes: Lanes,
    target: &mut [u8],
    block: usize,
    mut make: impl FnMut(usize, &[u8], &mut [u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let stride = lanes.n * lanes.per;
    let mut records = [0u8; CHUNK * 32 + RECORD_SLACK];
    let (mut i, mut failed) = (0, None);
    for output in target.chunks_mut(CHUNK * block) {
        let total = output.len() / block;
        lanes.run(tables, &mut records, total)?;
        if failed.is_some() {
            continue;
        }
        for (chunk, output) in records[..total * stride]
            .chunks_exact(stride)
            .zip(output.chunks_exact_mut(block))
        {
            if let Err(error) = make(i, chunk, output) {
                failed = Some(error);
                break;
            }
            i += 1;
        }
    }
    failed.map_or(Ok(()), Err)
}

// Lanes.

/// The lanes of a stream, decoded some records at a time: per lane a run of
/// fragments, each a header byte, a length (one byte, or two for a long
/// one) and a payload of rANS bytes. Kept one array per field (and one bit
/// per lane for the flags) so the vector path loads it as it is.
struct Lanes<'a> {
    src: &'a [u8],
    /// The next input byte.
    next: usize,
    /// Lanes (12 or 16) and symbols per lane and block.
    n: usize,
    per: usize,
    /// One bit per lane.
    live: u32,
    vector: bool,
    /// rANS state; payload bytes left; the byte taken for the next step (if
    /// `latched`); the symbol decoded and not yet delivered (if `holding`);
    /// each lane's symbol of the current position (if `done`).
    x: [u32; 16],
    left: [u32; 16],
    latch: [u32; 16],
    out: [u32; 16],
    symbols: [u32; 16],
    /// Symbol bits - 1 at the full alphabet.
    width: [u8; 16],
    /// 0 header, 1 length (low byte), 2 length high byte, 3 payload.
    phase: [u8; 16],
    model: [u8; 16],
    /// Lane bits: a byte is latched; a symbol held; the lane asks for a
    /// byte; it does not step this round; it is in a payload (phase 3); it
    /// delivered its symbol of the current position; its fragment is long;
    /// its fragment resets the state at its end.
    latched: u32,
    holding: u32,
    need: u32,
    stalled: u32,
    payload: u32,
    done: u32,
    long: u32,
    reset: u32,
    /// Rounds since one read or delivered anything.
    idle: u32,
    /// Per lane, for the vector path: its model's bucket starts - 1 with the
    /// top bit flipped (buckets 1-8; 0x7fff for an unused one) and decode
    /// frequencies (buckets 0-8).
    bounds: [[u16; 16]; 8],
    freqs: [[u16; 16]; 9],
}

impl<'a> Lanes<'a> {
    fn new(widths: &[u8], per: usize, source: &'a [u8], vector: bool) -> Self {
        let width_count = widths.len();
        let mut width = [0; 16];
        width[..width_count].copy_from_slice(widths);
        let alive = (1u32 << width_count) - 1;
        Lanes {
            src: source,
            next: 0,
            n: width_count,
            per,
            live: alive,
            vector,
            x: [0; 16],
            left: [0; 16],
            latch: [0; 16],
            out: [0; 16],
            symbols: [0; 16],
            width,
            phase: [0; 16],
            model: [0; 16],
            latched: 0,
            holding: 0,
            need: alive,
            stalled: 0,
            payload: 0,
            done: 0,
            long: 0,
            reset: 0,
            idle: 0,
            bounds: [[0; 16]; 8],
            freqs: [[0; 16]; 9],
        }
    }

    /// Decodes `count` records into `records` (of `n * per` symbols; lane
    /// j's from `per * j`), which holds `RECORD_SLACK` bytes more, in the
    /// order of the schedule: each round the lanes step in order and take at
    /// most 8 bytes between them. Stops between rounds, where the next call
    /// goes on.
    fn run(&mut self, tables: &Tables, records: &mut [u8], total: usize) -> Result<(), Error> {
        assert!(records.len() >= total * self.n * self.per + RECORD_SLACK);
        if self.vector {
            // SAFETY: `vector` is only set where `avx2::usable` said so.
            unsafe { avx2::run(self, tables, records, total) }
        } else {
            self.run_scalar(tables, records, total)
        }
    }

    fn run_scalar(
        &mut self,
        tables: &Tables,
        records: &mut [u8],
        total: usize,
    ) -> Result<(), Error> {
        let positions = total * self.per;
        let mut position = 0;
        while position < positions {
            let (mut claimed, mut moved) = (0, false);
            for index in 0..self.n {
                let bit = 1 << index;
                let earlier = claimed;
                if self.stalled & bit == 0 {
                    self.step(tables, index);
                }
                let waiting = self.holding & self.done & bit != 0;
                if self.need & bit != 0 && !waiting && claimed < ROUND_BYTES {
                    // Past the end nothing arrives; in a valid stream only finished lanes ask there.
                    if let Some(&b) = self.src.get(self.next) {
                        self.latch[index] = b.into();
                        self.latched |= bit;
                        self.next += 1;
                        claimed += 1;
                    }
                }
                let stalled = (self.need & bit != 0 && earlier >= ROUND_BYTES) || waiting;
                self.stalled = if stalled {
                    self.stalled | bit
                } else {
                    self.stalled & !bit
                };
                if !stalled && self.holding & bit != 0 {
                    self.symbols[index] = self.out[index];
                    self.holding &= !bit;
                    self.done |= bit;
                    moved = true;
                }
            }
            if self.done == self.live {
                let first = position / self.per * self.n * self.per + position % self.per;
                for index in 0..self.n {
                    records[first + index * self.per] = self.symbols[index] as u8;
                }
                position += 1;
                self.done = 0;
                moved = true;
            }
            self.idle = if claimed > 0 || moved {
                0
            } else {
                self.idle + 1
            };
            self.stuck()?;
        }
        Ok(())
    }

    /// Nothing read and nothing delivered for a few rounds: no lane can go on.
    #[inline(always)]
    fn stuck(&self) -> Result<(), Error> {
        if self.idle > 3 { Err(STUCK) } else { Ok(()) }
    }

    /// Lane `j`'s step: take the latched byte (header, length or payload)
    /// and decode at most one symbol.
    #[inline(always)]
    fn step(&mut self, tables: &Tables, number: usize) {
        let bit = 1 << number;
        if self.payload & bit == 0 {
            self.header(tables, number);
            return;
        }
        let mut x = self.x[number];
        if x < LOW && self.latched & bit != 0 {
            self.latched &= !bit;
            self.left[number] = self.left[number].wrapping_sub(1);
            x = x << 8 | self.latch[number];
        }
        let need = self.left[number] != 0 && self.latched & bit == 0;
        self.need = if need {
            self.need | bit
        } else {
            self.need & !bit
        };
        if x > LOW {
            let (sym, following) = rans(tables, self.model[number], x);
            self.x[number] = following;
            self.out[number] = sym;
            self.holding |= bit;
        } else if self.left[number] != 0 {
            // At exactly 2^24 the lane neither reads nor decodes again; only a
            // lane that has delivered its symbols may end up there.
            self.x[number] = x;
        } else {
            self.end(number);
        }
    }

    /// Lane `j`'s fragment ends; a byte read in this step does not reach
    /// the carried state.
    #[cold]
    fn end(&mut self, number: usize) {
        let bit = 1 << number;
        self.payload &= !bit;
        self.phase[number] = 0;
        self.need = if self.latched & bit == 0 {
            self.need | bit
        } else {
            self.need & !bit
        };
        if self.reset & bit != 0 {
            self.x[number] = 0;
        }
    }

    /// A step of lane `j` in a fragment's header: takes the latched byte, if any.
    #[cold]
    fn header(&mut self, tables: &Tables, number: usize) {
        let bit = 1 << number;
        if self.latched & bit == 0 {
            return;
        }
        let b = self.latch[number] as u8;
        self.latched &= !bit;
        self.need |= bit;
        let left = self.left[number];
        let (left, phase) = match self.phase[number] {
            0 => {
                // The top two bits shrink the alphabet; width >= 3.
                let model = (self.width[number] - (b >> 6)) * 16 + (b & 15);
                self.model[number] = model;
                for (index, bounds) in self.bounds.iter_mut().enumerate() {
                    // Starts are 1 to 65536.
                    bounds[number] =
                        (tables.start[usize::from(model)][index + 1] - 1) as u16 ^ 0x8000;
                }
                for (index, freqs) in self.freqs.iter_mut().enumerate() {
                    freqs[number] = tables.slots[usize::from(model)][index].freq as u16;
                }
                self.reset = if b & 0x10 != 0 {
                    self.reset | bit
                } else {
                    self.reset & !bit
                };
                self.long = if b & 0x20 != 0 {
                    self.long | bit
                } else {
                    self.long & !bit
                };
                (0, 1)
            }
            1 if self.long & bit != 0 => (b.into(), 2),
            1 => (u32::from(b) + 1, 3),
            _ => ((u32::from(b) << 8 | left) + 257, 3),
        };
        self.left[number] = left;
        self.phase[number] = phase;
        if phase == 3 {
            self.payload |= bit;
        }
    }
}

/// One rANS decode of model `model` at state `x`: the symbol and the next state.
#[inline(always)]
fn rans(tables: &Tables, model: u8, x: u32) -> (u32, u32) {
    let slot = x & 0xffff;
    let d = &tables.slots[usize::from(model & 127)][bucket_of(tables, model & 127, slot)];
    // Bucket 0 holds symbol 0, which owns slots 1 .. f[0] - 1 (slot 0 is
    // never used); its reciprocal is 0. Bucket b > 0 holds 2^(b-1) symbols of
    // frequency f[b] from start[b] on; offset and frequency are below 2^16,
    // where the reciprocal divides exactly.
    let displacement = slot.wrapping_sub(d.start);
    let q = ((u64::from(displacement) * d.recip) >> 32) as u32;
    let rem = displacement.wrapping_sub(q.wrapping_mul(d.freq));
    (d.base + q, (x >> 16).wrapping_mul(d.freq).wrapping_add(rem))
}

/// The bucket holding `slot` (below 65536): the last whose start is at or
/// below it. The window table gives the bucket of the window's first slot;
/// later buckets that start inside the window are stepped over.
#[inline(always)]
fn bucket_of(tables: &Tables, model: u8, slot: u32) -> usize {
    let begin = &tables.start[usize::from(model)];
    let mut b = usize::from(tables.bucket[usize::from(model)][(slot >> 8) as usize]);
    while begin[b + 1] <= slot {
        b += 1;
    }
    b
}

/// All of a stream's records at once, for the tests.
#[cfg(test)]
fn lanes(
    tables: &Tables,
    widths: &[u8],
    per: usize,
    source: &[u8],
    records: &mut [u8],
    vector: bool,
) -> Result<(), Error> {
    let mut padded = vec![0; records.len() + RECORD_SLACK];
    let total = records.len() / (widths.len() * per);
    Lanes::new(widths, per, source, vector).run(tables, &mut padded, total)?;
    records.copy_from_slice(&padded[..records.len()]);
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
#[inline(always)]
fn interleave(number: u8, this_number: u8) -> u8 {
    /// A nibble's bits on the even bits of a byte.
    const SPREAD: [u8; 16] = [0, 1, 4, 5, 16, 17, 20, 21, 64, 65, 68, 69, 80, 81, 84, 85];
    SPREAD[usize::from(number & 15)] | SPREAD[usize::from(this_number & 15)] << 1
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

/// Makes the blocks of BC1, BC3, BC4 or BC5 (block `i` from its record).
fn plain<'a>(
    dictionary: &'a [Plain],
    widths: &'a Widths,
    residual: impl Fn(&[u8]) -> Plain + 'a,
    pack: fn(&Plain, &mut [u8]),
) -> impl FnMut(usize, &[u8], &mut [u8]) -> Result<(), Error> + 'a {
    let mut history = vec![Plain::default(); HISTORY];
    let zero = Plain::default();
    let (ep_mask, ix_mask) = (
        widths
            .ep
            .map(|bit_pattern| ((1u16 << bit_pattern) - 1) as u8),
        widths.ix.map(|bit_pattern| (1u8 << bit_pattern) - 1),
    );
    move |i, s, block| {
        let (ep_ref, ix_ref) = references(s, widths.paired);
        let ep_ref = pick(i, ep_ref, &history, dictionary, &zero).ep;
        let ix_ref = pick(i, ix_ref, &history, dictionary, &zero).ix;
        let mut residual_result = residual(s);
        for index in 0..8 {
            residual_result.ep[index] =
                residual_result.ep[index].wrapping_add(ep_ref[index]) & ep_mask[index];
        }
        for index in 0..32 {
            residual_result.ix[index] =
                residual_result.ix[index].wrapping_add(ix_ref[index]) & ix_mask[index];
        }
        history[i % HISTORY] = residual_result;
        pack(&residual_result, block);
        Ok(())
    }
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

/// Per byte, its even and odd bits as two zigzag-coded 4-bit residuals.
static NIBBLES: [[i16; 2]; 256] = {
    let mut t = [[0; 2]; 256];
    let mut b = 0;
    while b < 256 {
        let mut h = 0;
        while h < 2 {
            let mut u = 0;
            let mut k = 0;
            while k < 4 {
                u |= (b >> (2 * k + h) & 1) << k;
                k += 1;
            }
            t[b][h] = (u >> 1) as i16 ^ -((u & 1) as i16);
            h += 1;
        }
        b += 1;
    }
    t
};

/// A byte's even and odd bits as two zigzag-coded 4-bit residuals.
#[inline(always)]
fn nibbles(number: u8, odd_first: bool) -> [i16; 2] {
    let [even, odd] = NIBBLES[usize::from(number)];
    if odd_first { [odd, even] } else { [even, odd] }
}

/// Index residuals plus references, both left-aligned to 16 bits at their
/// own widths, back to `bits` bits (signed); `bits` is not 0.
#[inline(always)]
fn add_indices(current: &[i16; 16], bit_pattern: u8, refs: &[i16; 16], ref_bits: u8) -> [i16; 16] {
    let shift = 16 - u32::from(bit_pattern);
    // A reference of no width (or of more than 16 bits) adds nothing.
    let (ref_mask, ref_shift) = if ref_bits == 0 || ref_bits > 16 {
        (0, 0)
    } else {
        (0xffff, 16 - u32::from(ref_bits))
    };
    array::from_fn(|p| {
        let r = ((refs[p] as u16) << ref_shift) & ref_mask;
        (((current[p] as u16) << shift).wrapping_add(r) as i16) >> shift
    })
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

thread_local! {
    /// Per-thread BC7 history ring reused across decode calls so DirectStorage
    /// texture decodes never pay per-call heap allocation or zero-init.
    static BC7_HISTORY: std::cell::RefCell<Vec<(Bc7Ep, Bc7Ix)>> =
        std::cell::RefCell::new(vec![(Bc7Ep::default(), Bc7Ix::default()); HISTORY]);
}

/// Makes the blocks of BC7 (block `i` from its record).
fn bc7<'a>(
    tables: &'a Tables,
    history: &'a mut [(Bc7Ep, Bc7Ix)],
) -> impl FnMut(usize, &[u8], &mut [u8]) -> Result<(), Error> + 'a {
    let zero = (Bc7Ep::default(), Bc7Ix::default());
    move |i, s, block| {
        let (ep_ref, ix_ref) = references(s, true);
        let control = tables.ctrl7[usize::from(s[31] & 15) << 5 | usize::from(s[30] & 31)];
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
            [s[4], s[5], s[6], s[7], s[8], s[9], or0(s[10]), or0(s[11])],
            [
                s[12],
                s[13],
                s[14],
                s[15],
                s[16],
                s[17],
                or0(s[18]),
                or0(s[19]),
            ],
            [
                s[20],
                s[21],
                if3(s[10]),
                if3(s[11]),
                if3(s[18]),
                if3(s[19]),
                0,
                0,
            ],
        ];
        let r = &pick(i, ep_ref, history, &tables.bc7, &zero).0;
        let mut bc7_ep = Bc7Ep {
            ctrl: control,
            ..Default::default()
        };
        // Rows the reference lacks build on its first row.
        let common = subsets.min(usize::from((r.ctrl & 0xff) >> 6));
        let columns = if prec[3] > 0 { 8 } else { 6 };
        for index in 0..columns {
            let p = prec[index / 2];
            if p == 0 {
                continue;
            }
            let bit_mask = 0xffffu16 << (16 - p);
            for (table_row, current_state) in stored.iter().enumerate().take(subsets) {
                let v = current_state[index];
                let residual =
                    (u16::from(v >> 1) ^ (v & 1).wrapping_neg() as i8 as u16) << (16 - p);
                let base = r.rows[if table_row < common { table_row } else { 0 }][index] & bit_mask;
                bc7_ep.rows[table_row][index] = base.wrapping_add(residual);
            }
        }
        let bit_pattern = BC7_INDEX[chosen_mode];
        let rx = &pick(i, ix_ref, history, &tables.bc7, &zero).1;
        let mut bc7_ix = Bc7Ix {
            bits: bit_pattern,
            ..Default::default()
        };
        for (index, offsets) in [[22, 24, 26, 28], [12, 14, 16, 20]].into_iter().enumerate() {
            if bit_pattern[index] == 0 {
                continue;
            }
            let mut current = [0; 16];
            for (this_index, displacement) in offsets.into_iter().enumerate() {
                for item in 0..2 {
                    let pair = nibbles(s[displacement + item], this_index < 3);
                    current[4 * this_index + 2 * item] = pair[0];
                    current[4 * this_index + 2 * item + 1] = pair[1];
                }
            }
            bc7_ix.ix[index] =
                add_indices(&current, bit_pattern[index], &rx.ix[index], rx.bits[index]);
        }
        history[i % HISTORY] = (bc7_ep, bc7_ix);
        bc7_pack(&bc7_ep, &bc7_ix, prec, block);
        Ok(())
    }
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
        // The channel's fields of all endpoints together (6 of 8 bits at most).
        let drop = u32::from(character == 0 && pbits(chosen_mode));
        let k = u32::from(p) - drop;
        let (mut everything, mut n) = (0u64, 0);
        for index in 0..ends {
            everything |=
                (field(index / 2, 2 * character + index % 2, p) >> drop & ((1 << k) - 1)) << n;
            n += k;
        }
        w.put(everything, n);
    }
    match chosen_mode {
        1 => (0..subsets).for_each(|table_row| w.put(field(table_row, 0, prec[0]) & 1, 1)),
        this_mode if pbits(this_mode) => {
            (0..ends).for_each(|index| w.put(field(index / 2, index % 2, prec[0]) & 1, 1))
        }
        _ => {}
    }
    // The anchors' indices are a bit shorter.
    let anchors = match subsets {
        2 => 1 | 1 << ANCHOR2[piece],
        3 => 1 | 1 << ANCHOR3A[piece] | 1 << ANCHOR3B[piece],
        _ => 1u32,
    };
    let mut indices = |set: usize| {
        let bit_pattern = u32::from(bc7_ix.bits[set]);
        let (mut everything, mut n) = (0u64, 0);
        for (index, &v) in bc7_ix.ix[set].iter().enumerate() {
            let k = bit_pattern - (anchors >> index & 1);
            everything |= (u64::from(v as u16) & ((1 << k) - 1)) << n;
            n += k;
        }
        w.put(everything, n);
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

thread_local! {
    /// Per-thread BC6H history ring reused across decode calls.
    static BC6_HISTORY: std::cell::RefCell<Vec<(Bc6Ep, Bc6Ix)>> =
        std::cell::RefCell::new(vec![(Bc6Ep::default(), Bc6Ix::default()); HISTORY]);
}

/// Makes the blocks of BC6H (block `i` from its record).
fn bc6<'a>(
    dictionary: &'a [(Bc6Ep, Bc6Ix)],
    history: &'a mut [(Bc6Ep, Bc6Ix)],
) -> impl FnMut(usize, &[u8], &mut [u8]) -> Result<(), Error> + 'a {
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
    move |i, s, block| {
        let (ep_ref, ix_ref) = references(s, true);
        let chosen_mode = s[30].wrapping_add(1);
        if !(1..=14).contains(&chosen_mode) {
            return Err(Error("BC6H mode out of range"));
        }
        let two = chosen_mode < 11;
        let shift = BC6_BITS[usize::from(chosen_mode)].map(|bc6_bit| 16 - u32::from(bc6_bit));
        let e0 = [wide(s[4], s[5]), wide(s[6], s[7]), wide(s[8], s[9])].map(z);
        let e1 = [wide(s[10], s[11]), wide(s[12], s[13]), wide(s[14], s[15])].map(z);
        let (e2, e3) = if two {
            (
                [s[16], s[18], s[20]].map(|item| z(item.into())),
                [s[17], s[19], s[21]].map(|item| z(item.into())),
            )
        } else {
            (e0, e1)
        };
        let r = &pick(i, ep_ref, history, dictionary, &zero).0;
        let mut bc6_ep = Bc6Ep::default();
        // Endpoint 0 at the base precision, the others per channel; the
        // reference is cut by the mask after the sum.
        let bit_mask = |sh: u32| 0xffffu16 << sh;
        for ((e, &r), resource) in bc6_ep.e[0].iter_mut().zip(&r.e[0]).zip(e0) {
            *e = r.wrapping_add(resource << shift[0]) & bit_mask(shift[0]);
        }
        for (index, resource) in [e1, e2, e3]
            .iter()
            .enumerate()
            .take(if two { 3 } else { 1 })
        {
            for this_index in 0..3 {
                bc6_ep.e[index + 1][this_index] = r.e[index + 1][this_index]
                    .wrapping_add(resource[this_index] << shift[1 + this_index])
                    & bit_mask(shift[1 + this_index]);
            }
        }
        if !two {
            for index in 0..3 {
                bc6_ep.e[2][index] = (bc6_ep.e[0][index] >> shift[0]) << shift[1];
            }
            bc6_ep.e[3] = bc6_ep.e[1];
        }
        let rx = &pick(i, ix_ref, history, dictionary, &zero).1;
        let bit_pattern = bc6_index_bits(chosen_mode);
        let mut bc6_ix = Bc6Ix {
            mode: chosen_mode,
            ..Default::default()
        };
        let mut current = [0; 16];
        for index in 0..8 {
            let pair = nibbles(s[22 + index], index < 6);
            current[2 * index] = pair[0];
            current[2 * index + 1] = pair[1];
        }
        bc6_ix.ix = add_indices(&current, bit_pattern, &rx.ix, bc6_index_bits(rx.mode));
        history[i % HISTORY] = (bc6_ep, bc6_ix);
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
        let piece = s[31] & 31;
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
        let anchors = 1u32
            | if two {
                1 << ANCHOR2[usize::from(piece)]
            } else {
                0
            };
        let (mut everything, mut n) = (0u64, 0);
        for (index, &v) in bc6_ix.ix.iter().enumerate() {
            let k = u32::from(bit_pattern) - (anchors >> index & 1);
            let wrapping_add_result = (v as u16).wrapping_add(1 << (bit_pattern - 1));
            everything |= (u64::from(wrapping_add_result) & ((1 << k) - 1)) << n;
            n += k;
        }
        bits.put(everything, n);
        block.copy_from_slice(&bits.v.to_le_bytes());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_shipped_tables_parse() {
        assert!(super::Tables::builtin().is_ok());
    }

    use super::*;
    use std::collections::VecDeque;

    /// Tables we made: uniform models, identity ranks, a BC7 code per mode,
    /// empty dictionaries.
    fn tables() -> Vec<u8> {
        let mut t = Vec::new();
        for index in 0..MODELS {
            let g = index / 16;
            for this_index in 0..BUCKETS {
                let number: u16 = if this_index < g + 2 { 1 << (15 - g) } else { 0 };
                t.extend_from_slice(&number.to_le_bytes());
            }
        }
        t.extend((0..=255u8).map(|index| index & 0x77)); // rank1 (unused by the tests beyond 2-bit fields)
        t.extend(0..64u8); // rank3a
        t.extend(0..=255u8); // rank3c
        t.extend((0..64u8).map(|index| (index & 7) | (index >> 3) << 4)); // rank4: low 3 bits, next 3 bits
        t.extend(0..64u8); // rank5
        for code in 0..512u16 {
            // Code c: mode 6 (one subset), the only one the tests use.
            let control: u16 = if code == 0 { 0x46 } else { 0 };
            t.extend_from_slice(&control.to_le_bytes());
        }
        t.resize(TABLES_SIZE, 0);
        t
    }

    /// A lane's symbols as one fragment: uniform model, rANS from 2^24, no
    /// reset, so the lane keeps 2^24 when it ends.
    fn fragment(width: u8, symbols: &[u8]) -> Vec<u8> {
        let f = 1u32 << (15 - width);
        let mut low = LOW;
        let mut raw_bytes = Vec::new();
        for &symbol in symbols.iter().rev() {
            let (freq, begin) = if symbol == 0 {
                (f - 1, 1)
            } else {
                (f, u32::from(symbol) * f)
            };
            while low >= (freq << 16) {
                raw_bytes.push(low as u8);
                low >>= 8;
            }
            low = ((low / freq) << 16) + low % freq + begin;
        }
        raw_bytes.extend_from_slice(&low.to_le_bytes());
        raw_bytes.reverse();
        let mut output = vec![0];
        if raw_bytes.len() > 256 {
            output[0] |= 0x20;
            let n = raw_bytes.len() - 257;
            output.extend_from_slice(&[n as u8, (n >> 8) as u8]);
        } else {
            output.push((raw_bytes.len() - 1) as u8);
        }
        output.extend(raw_bytes);
        output
    }

    /// Interleaves per-lane fragments the way the decoder takes bytes. A lane
    /// that has finished still asks: a filler fragment (two payload bytes)
    /// brings its state to 2^24 with a byte latched, which parks it for good.
    /// (The first decoder says which lane takes each byte; this one must
    /// decode the stream to the same records.) Against [`tables`].
    fn stream(widths: &[u8], per: usize, records: &[Vec<u8>]) -> Vec<u8> {
        let parse_result = reference::Tables::parse(&tables()).unwrap();
        let stride = widths.len() * per;
        let mut queues: Vec<VecDeque<u8>> = (0..widths.len())
            .map(|index| {
                let syms: Vec<u8> = records
                    .iter()
                    .flat_map(|record| record[index * per..index * per + per].to_vec())
                    .collect();
                let mut raw_bytes = fragment(widths[index], &syms);
                raw_bytes.extend([0, 1, 0, 0]);
                raw_bytes.into()
            })
            .collect();
        let mut output = Vec::new();
        let mut check = vec![0; records.len() * stride];
        let fetch = |number: usize| {
            let pop_front_result = queues[number]
                .pop_front()
                .expect("a parked lane asked for input");
            output.push(pop_front_result);
            Some(pop_front_result)
        };
        reference::lanes(&parse_result, widths, per, records.len(), fetch, &mut check).unwrap();
        assert_eq!(check, records.concat());
        for vector in paths() {
            let mut again = vec![0; check.len()];
            lanes(
                &Tables::parse(&tables()).unwrap(),
                widths,
                per,
                &output,
                &mut again,
                vector,
            )
            .unwrap();
            assert!(again == check, "vector {vector}");
        }
        output
    }

    /// The lane paths this processor runs: one at a time, and 16 at a time.
    fn paths() -> Vec<bool> {
        if avx2::usable() {
            vec![false, true]
        } else {
            vec![false]
        }
    }

    const BC4_LANES: [u8; 12] = [7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5];

    fn zigzag(number: i32) -> u8 {
        if number >= 0 {
            (2 * number) as u8
        } else {
            (-2 * number - 1) as u8
        }
    }

    #[test]
    fn bc4_blocks_with_and_without_references() {
        let parse_result = Tables::parse(&tables()).unwrap();
        // Block 0: endpoints 10, -3 (+128 stored), indices p -> p & 7.
        let mut b0 = vec![0, 0, zigzag(10), zigzag(-3)];
        b0.extend((0..8).map(|index| ((2 * index) & 7) | ((2 * index + 1) & 7) << 3));
        // Block 1 refers to block 0 for both: residual endpoints +1, +1; indices +1.
        let mut b1 = vec![0, 1, zigzag(1), zigzag(1)];
        b1.extend((0..8).map(|_| 1 | 1 << 3));
        let source = stream(&BC4_LANES, 1, &[b0, b1]);
        let mut target = [0u8; 16];
        decode(4, &source, &mut target, &parse_result).unwrap();
        let block = |e0: u8, e1: u8, ix: &dyn Fn(usize) -> usize| {
            let bit_pattern = (0..16).fold(0u64, |a, p| a | BC4_CODE[ix(p)] << (16 + 3 * p));
            (u64::from(e0) | u64::from(e1) << 8 | bit_pattern).to_le_bytes()
        };
        assert_eq!(target[..8], block(138, 125, &|p| p & 7));
        assert_eq!(target[8..], block(139, 126, &|p| (p + 1) & 7));
    }

    #[test]
    fn lanes_take_bytes_in_schedule_order_and_long_fragments() {
        let parse_result = Tables::parse(&tables()).unwrap();
        // Many blocks: long fragments (over 256 payload bytes) on the wide lanes.
        let records: Vec<Vec<u8>> = (0..400u32)
            .map(|index| {
                let mut r = vec![0, 0, (index * 7) as u8, (index * 13) as u8];
                r.extend((0..8).map(|this_index| ((index + this_index) * 5 % 64) as u8));
                r
            })
            .collect();
        let source = stream(&BC4_LANES, 1, &records);
        for vector in paths() {
            let mut actual = vec![0u8; records.len() * 12];
            lanes(&parse_result, &BC4_LANES, 1, &source, &mut actual, vector).unwrap();
            assert_eq!(actual, records.concat());
        }
    }

    #[test]
    fn bc7_mode6_block() {
        let parse_result = Tables::parse(&tables()).unwrap();
        // Control code 0 -> mode 6; endpoints R 8 bits (p-bit low), G B A 7 bits.
        let mut s = vec![0u8; 32];
        s[4] = zigzag(0x55); // R0 = 0x55: field 0x2a, p-bit 1
        s[5] = zigzag(-1); // R1 = 0xff (8 bits)
        s[6] = zigzag(3);
        s[10] = zigzag(0x7f >> 1);
        let source = stream(&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2, &[s]);
        let mut target = [0u8; 16];
        decode(7, &source, &mut target, &parse_result).unwrap();
        let mut bit_pattern = Bits::default();
        bit_pattern.put(1 << 6, 7);
        for (v, n) in [
            (0x2a, 7),
            (0x7f, 7),
            (3, 7),
            (0, 7),
            (0, 7),
            (0, 7),
            (0x3f, 7),
            (0, 7),
        ] {
            bit_pattern.put(v, n);
        }
        bit_pattern.put(1, 1);
        bit_pattern.put(1, 1);
        assert_eq!(target, bit_pattern.v.to_le_bytes());
    }

    #[test]
    fn malformed_input_is_an_error() {
        let parse_result = Tables::parse(&tables()).unwrap();
        let records: Vec<Vec<u8>> = (0..64u8)
            .map(|index| vec![0, 0, index, index, 1, 2, 3, 4, 5, 6, 7, 8])
            .collect();
        let source = stream(&BC4_LANES, 1, &records);
        let mut target = vec![0u8; 64 * 8];
        decode(4, &source, &mut target, &parse_result).unwrap();
        // Truncated.
        assert!(decode(4, &source[..source.len() / 2], &mut target, &parse_result).is_err());
        // Headers promising more payload than the stream holds. (Other corrupt
        // headers decode to garbage: the format has no redundancy.)
        let headers = [[0x30; 8], [0xff; 8]].concat();
        assert!(decode(4, &headers, &mut target[..8], &parse_result).is_err());
        assert!(decode(4, &[], &mut target, &parse_result).is_err());
        // Destination not a whole number of blocks, empty, more blocks than coded.
        assert!(decode(4, &source, &mut target[..12], &parse_result).is_err());
        assert!(decode(4, &source, &mut [], &parse_result).is_err());
        assert!(decode(4, &source, &mut vec![0u8; 65 * 8], &parse_result).is_err());
        // Unsupported formats, bad tables.
        assert!(decode(2, &source, &mut target, &parse_result).is_err());
        assert!(Tables::parse(&[0; 16]).is_err());
        let mut no_tiling = tables();
        no_tiling[0] = 1;
        assert!(Tables::parse(&no_tiling).is_err());
    }

    #[test]
    fn noise_never_panics() {
        let parse_result = Tables::parse(&tables()).unwrap();
        let mut random_seed = 0x2545_f491_4f6c_dd1du64;
        for round in 0..300 {
            let length = round * 7 % 900;
            let source: Vec<u8> = (0..length)
                .map(|_| {
                    random_seed ^= random_seed << 13;
                    random_seed ^= random_seed >> 7;
                    random_seed ^= random_seed << 17;
                    random_seed as u8
                })
                .collect();
            for bc in [1, 3, 4, 5, 6, 7] {
                let mut target = vec![0u8; 16 * (1 + round % 40)];
                let _ = decode(bc, &source, &mut target, &parse_result);
            }
        }
    }

    /// The window table finds the bucket a scan of the starts finds, for
    /// every slot of every model, in the shipped tables and in ours (whose
    /// buckets are wide) and in tables whose buckets are one slot wide.
    #[test]
    fn bucket_lookup_matches_a_scan_of_the_starts() {
        let mut narrow = tables();
        for index in 0..MODELS {
            // Buckets 1.. of one slot each where they fit; bucket 0 takes the rest.
            let consumed = index / 16 + 2;
            let remainder = (1u32 << 16)
                - (1..consumed)
                    .map(|this_index| 1u32 << (this_index - 1))
                    .sum::<u32>();
            for this_index in 0..consumed {
                let f = if this_index == 0 { remainder } else { 1 };
                narrow[(index * BUCKETS + this_index) * 2..][..2]
                    .copy_from_slice(&(f as u16).to_le_bytes());
            }
        }
        for item in [
            Tables::builtin().unwrap(),
            Tables::parse(&tables()).unwrap(),
            Tables::parse(&narrow).unwrap(),
        ] {
            for model in 0..MODELS as u8 {
                let begin = &item.start[usize::from(model)];
                for slot in 0..1u32 << 16 {
                    let scan = begin[1..]
                        .iter()
                        .filter(|&&this_item| this_item <= slot)
                        .count();
                    assert_eq!(
                        bucket_of(&item, model, slot),
                        scan,
                        "model {model} slot {slot}"
                    );
                }
            }
        }
    }

    /// One rANS decode as first written: scan for the bucket, divide for the
    /// symbol, rebuild its frequency and start from the symbol.
    fn reference_decode(tables: &Tables, model: u8, x: u32) -> (u8, u32) {
        let slots = &tables.slots[usize::from(model)];
        let freq = |number: usize| slots[number].freq + u32::from(number == 0);
        let begin = &tables.start[usize::from(model)];
        let slot = x & 0xffff;
        let count_result = begin[1..BUCKETS]
            .iter()
            .filter(|&&item| item <= slot)
            .count();
        let sym = match count_result {
            0 => 0,
            1 => 1,
            _ => (1u32 << (count_result - 1)) + (slot - begin[count_result]) / freq(count_result),
        } as u8;
        let (f, c) = if sym == 0 {
            (freq(0) - 1, 1)
        } else {
            let k = (8 - sym.leading_zeros()) as usize;
            let freq_result = freq(k);
            (
                freq_result,
                ((u32::from(sym) - (1 << (k - 1))) * freq_result + begin[k]) & 0xffff,
            )
        };
        (
            sym,
            (x >> 16).wrapping_mul(f).wrapping_sub(c).wrapping_add(slot),
        )
    }

    /// A decode gives the symbol and state the first version did, for every
    /// model and slot of the shipped tables and ours, at assorted states (16
    /// at a time: at the highest, where the products are largest).
    #[test]
    fn payload_step_matches_the_reference_decode() {
        for item in [
            Tables::builtin().unwrap(),
            Tables::parse(&tables()).unwrap(),
        ] {
            for model in 0..MODELS as u8 {
                for high in [0x100u32, 0x1234, 0xffff] {
                    let x: Vec<u32> = (0..1u32 << 16).map(|slot| high << 16 | slot).collect();
                    // SAFETY: the processor has AVX2 where it is asked to.
                    let vector = (avx2::usable() && high == 0xffff)
                        .then(|| unsafe { avx2::rans_all(&item, model, &x) });
                    for (index, &x) in x.iter().enumerate() {
                        let (sym, following) = reference_decode(&item, model, x);
                        let expected = (u32::from(sym), following);
                        assert_eq!(rans(&item, model, x), expected, "model {model} x {x:#x}");
                        if let Some(vector) = &vector {
                            assert_eq!(
                                vector[index], expected,
                                "model {model} x {x:#x}, 16 at a time"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Pseudo-random records that fit each lane's alphabet; BC7 keeps control
    /// code 0 (mode 6), the only one the synthetic tables define.
    fn random_records(widths: &[u8], per: usize, blocks: usize, bc7: bool) -> Vec<Vec<u8>> {
        let mut random_seed = 0x9e37_79b9_7f4a_7c15u64;
        (0..blocks)
            .map(|_| {
                let mut raw_bytes: Vec<u8> = (0..widths.len() * per)
                    .map(|index| {
                        random_seed ^= random_seed << 13;
                        random_seed ^= random_seed >> 7;
                        random_seed ^= random_seed << 17;
                        let alphabet = 1u32 << (widths[index / per] + 1);
                        (random_seed as u32 % alphabet) as u8
                    })
                    .collect();
                if bc7 {
                    raw_bytes[30] = 0;
                    raw_bytes[31] = 0;
                }
                raw_bytes
            })
            .collect()
    }

    /// The fast paths decode exactly what one lane step at a time does, on
    /// every format's lane layout, with short and long fragments.
    #[test]
    fn every_layout_round_trips_through_the_lanes() {
        let parse_result = Tables::parse(&tables()).unwrap();
        let layouts: [(&[u8], usize); 6] = [
            (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1),
            (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2),
            (&BC4_LANES, 1),
            (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2),
            (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2),
            (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2),
        ];
        for (widths, per) in layouts {
            for blocks in [1, 2, 17, 300, 1000] {
                let records = random_records(widths, per, blocks, false);
                let source = stream(widths, per, &records);
                for vector in paths() {
                    let mut actual = vec![0u8; records.concat().len()];
                    lanes(&parse_result, widths, per, &source, &mut actual, vector).unwrap();
                    assert_eq!(
                        actual,
                        records.concat(),
                        "{widths:?} x{per}, {blocks} blocks, vector {vector}"
                    );
                }
            }
        }
    }

    /// Compares with reference outputs made outside the repository:
    /// `VELO_BCPACK_TABLES` (the table file) and `VELO_BCPACK_CASES`, a
    /// directory of `<name>.bc<n>` packed chunks with `<name>.out` beside them.
    #[test]
    #[ignore = "needs the format tables and reference chunks"]
    fn reference_chunks() {
        let tables = std::env::var_os("VELO_BCPACK_TABLES").expect("VELO_BCPACK_TABLES");
        let cases = std::env::var_os("VELO_BCPACK_CASES").expect("VELO_BCPACK_CASES");
        let parse_result = Tables::parse(&std::fs::read(tables).unwrap()).unwrap();
        let mut n = 0;
        for record in std::fs::read_dir(cases).unwrap() {
            let file_path = record.unwrap().path();
            let Some(bc) = file_path
                .extension()
                .and_then(|value| value.to_str()?.strip_prefix("bc")?.parse().ok())
            else {
                continue;
            };
            let expected = std::fs::read(file_path.with_extension("out")).unwrap();
            let mut actual = vec![0u8; expected.len()];
            decode(
                bc,
                &std::fs::read(&file_path).unwrap(),
                &mut actual,
                &parse_result,
            )
            .unwrap();
            assert!(actual == expected, "{}", file_path.display());
            n += 1;
        }
        assert!(n > 0);
    }

    /// The BC7 dictionary as the console's decoder reads it: the word after
    /// the widths is pixel 0's index (the widths again in all entries but the
    /// first), so set 1 holds only the spilled 32nd word. The old reading
    /// (`VELO_BCPACK_OLD_BC7=1`) is the same words one pixel earlier.
    #[test]
    fn bc7_dictionary_indices_line_up() {
        let (updated, previous) = (
            Tables::parse_with(BUILTIN, false).unwrap(),
            Tables::parse_with(BUILTIN, true).unwrap(),
        );
        for (index, ((_, ix), (_, was))) in updated.bc7.iter().zip(&previous.bc7).enumerate() {
            assert!(
                ix.bits[1] != 0 || ix.ix[1][1..] == [0; 15],
                "entry {index}: {:?}",
                ix.ix
            );
            if index > 0 {
                let widths = i16::from(ix.bits[0]) | i16::from(ix.bits[1]) << 8;
                assert_eq!(ix.ix[0][0], widths, "entry {index}");
            }
            assert_eq!(
                ix.ix.as_flattened()[1..],
                was.ix.as_flattened()[..31],
                "entry {index}"
            );
            assert_eq!(
                add_indices(&[0; 16], 4, &ix.ix[1], ix.bits[1]),
                [0; 16],
                "entry {index}: set 1 unused"
            );
        }
    }

    /// The packed path decodes exactly what the lane decoder does, across the
    /// control words and references the stream can carry.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn packed_bc7_matches_the_lane_decoder() {
        if !std::arch::is_x86_feature_detected!("bmi2") {
            return;
        }
        let builtin_result = Tables::builtin().unwrap();
        let records: Vec<Vec<u8>> = (0..4096u32)
            .map(|index| {
                let mut r = vec![0u8; 32];
                r[..4].copy_from_slice(&[
                    (index % 7) as u8,
                    (index / 7 % 13) as u8,
                    (index % 3) as u8,
                    0,
                ]);
                r[30] = (index >> 4) as u8 & 31;
                r[31] = (index as u8) & 15;
                for (this_index, second) in r.iter_mut().enumerate().take(30).skip(4) {
                    *second = (index.wrapping_mul(0x9e37_79b9) >> (this_index % 24)) as u8;
                }
                r
            })
            .collect();
        let mut history = vec![(Bc7Ep::default(), Bc7Ix::default()); HISTORY];
        let mut slow = bc7(&builtin_result, &mut history);
        let mut fast = packed_bc7(&builtin_result);
        let (mut left, mut right) = ([0u8; 16], [0u8; 16]);
        for (index, record) in records.iter().enumerate() {
            let slow_result = slow(index, record, &mut left);
            let fast_result = fast(index, record, &mut right);
            match (slow_result, fast_result) {
                (Ok(()), Ok(())) => assert_eq!(left, right, "block {index}"),
                (Err(slow_error), Err(fast_error)) => assert_eq!(
                    slow_error.to_string(),
                    fast_error.to_string(),
                    "block {index}: both refused"
                ),
                (slow_result, fast_result) => {
                    panic!("block {index}: slow {slow_result:?}, fast {fast_result:?}")
                }
            }
        }
    }

    /// The decoder as first written ([`reference`]) on the same input: its
    /// bytes, or its error.
    fn first_decoder(
        bc: u8,
        source: &[u8],
        length: usize,
        tables: &reference::Tables,
    ) -> Result<Vec<u8>, &'static str> {
        let mut output = vec![0u8; length];
        reference::decode(bc, source, &mut output, tables)
            .map(|()| output)
            .map_err(|error| error.0)
    }

    fn this_decoder(
        bc: u8,
        source: &[u8],
        length: usize,
        tables: &Tables,
        vector: bool,
    ) -> Result<Vec<u8>, &'static str> {
        let mut output = vec![0u8; length];
        decode_with(bc, source, &mut output, tables, vector)
            .map(|()| output)
            .map_err(|error| error.0)
    }

    /// On noise, with the shipped tables and ours, and on valid streams of
    /// every format, both lane paths give the first decoder's bytes, or its
    /// error.
    #[test]
    fn decodes_as_the_first_decoder_did() {
        let mut random_seed = 0x2545_f491_4f6c_dd1du64;
        let mut random = move || {
            random_seed ^= random_seed << 13;
            random_seed ^= random_seed >> 7;
            random_seed ^= random_seed << 17;
            random_seed
        };
        let (mut succeeded, mut failed) = (0, 0);
        for raw_bytes in [include_bytes!("bcpack-tables.bin").to_vec(), tables()] {
            let (t, previous) = (
                Tables::parse(&raw_bytes).unwrap(),
                reference::Tables::parse(&raw_bytes).unwrap(),
            );
            for round in 0..300 {
                let source: Vec<u8> = (0..round * 37 % 3000).map(|_| random() as u8).collect();
                for bc in [1, 3, 4, 5, 6, 7] {
                    let length =
                        16 * (1 + random() as usize % if round % 3 == 0 { 4 } else { 200 });
                    let first = first_decoder(bc, &source, length, &previous);
                    for vector in paths() {
                        assert_eq!(
                            this_decoder(bc, &source, length, &t, vector),
                            first,
                            "round {round} BC{bc} vector {vector}"
                        );
                    }
                    if first.is_ok() {
                        succeeded += 1
                    } else {
                        failed += 1
                    }
                }
            }
        }
        let (t, previous) = (
            Tables::parse(&tables()).unwrap(),
            reference::Tables::parse(&tables()).unwrap(),
        );
        for bc in [1, 3, 4, 5, 6, 7] {
            let (widths, per) = layout(bc);
            let block = if matches!(bc, 1 | 4) { 8 } else { 16 };
            for blocks in [1, 63, 64, 65, 300, 1000] {
                let mut records = random_records(widths, per, blocks, bc == 7);
                if bc == 6 {
                    // Modes 1-14, and some out of range.
                    for record in &mut records {
                        record[30] %= 15;
                    }
                }
                let source = stream(widths, per, &records);
                let first = first_decoder(bc, &source, blocks * block, &previous);
                for vector in paths() {
                    assert_eq!(
                        this_decoder(bc, &source, blocks * block, &t, vector),
                        first,
                        "BC{bc}, {blocks} blocks, vector {vector}"
                    );
                }
                if first.is_ok() {
                    succeeded += 1
                } else {
                    failed += 1
                }
            }
        }
        assert!(
            succeeded > 50 && failed > 50,
            "{succeeded} decoded, {failed} failed"
        );
    }

    /// Real streams of the title's: `VELO_BCPACK_SAMPLES` names a folder
    /// of request sources, `<name>_<destination size>.bc<n>` (game data, so
    /// never in the repository). Each decodes to the bytes the first decoder
    /// makes, on both lane paths; then each is timed on one thread:
    /// `cargo test --release -p velo-formats real_samples -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs samples of the title's BCPack streams"]
    fn real_samples_decode_as_the_first_decoder_did() {
        let folder = std::env::var_os("VELO_BCPACK_SAMPLES").expect("VELO_BCPACK_SAMPLES");
        let (t, previous) = (
            Tables::builtin().unwrap(),
            reference::Tables::builtin().unwrap(),
        );
        let mut by_format: std::collections::BTreeMap<u8, Vec<(Vec<u8>, usize)>> =
            Default::default();
        for record in std::fs::read_dir(folder).unwrap() {
            let file_path = record.unwrap().path();
            let Some(bc) = file_path
                .extension()
                .and_then(|value| value.to_str()?.strip_prefix("bc")?.parse::<u8>().ok())
            else {
                continue;
            };
            let Some(length) = file_path
                .file_stem()
                .and_then(|value| value.to_str()?.rsplit('_').next()?.parse().ok())
            else {
                continue;
            };
            let source = std::fs::read(&file_path).unwrap();
            let first = first_decoder(bc, &source, length, &previous);
            for vector in paths() {
                assert!(
                    this_decoder(bc, &source, length, &t, vector) == first,
                    "{} vector {vector}",
                    file_path.display()
                );
            }
            by_format.entry(bc).or_default().push((source, length));
        }
        assert!(!by_format.is_empty());
        // MB out per second over all the samples of a format; the best of
        // several passes, the decoders in turn (the machine may be busy).
        let pass =
            |run: &dyn Fn(&[u8], &mut [u8]), samples: &[(Vec<u8>, usize)], outs: &mut [Vec<u8>]| {
                let raw_bytes: usize = samples.iter().map(|sample| sample.1).sum();
                let started = std::time::Instant::now();
                for ((source, _), output) in samples.iter().zip(outs) {
                    run(std::hint::black_box(source), output);
                }
                raw_bytes as f64 / started.elapsed().as_secs_f64() / 1e6
            };
        for (&bc, samples) in &by_format {
            let source: usize = samples.iter().map(|sample| sample.0.len()).sum();
            let output: usize = samples.iter().map(|sample| sample.1).sum();
            let mut outs: Vec<Vec<u8>> = samples.iter().map(|sample| vec![0u8; sample.1]).collect();
            let mut best = [0f64; 4];
            let (widths, per) = layout(bc);
            let lanes_only = |source: &[u8], output: &mut [u8]| {
                let mut lanes = Lanes::new(widths, per, source, avx2::usable());
                let mut records = [0u8; CHUNK * 32 + RECORD_SLACK];
                let block = if matches!(bc, 1 | 4) { 8 } else { 16 };
                for chunk in output.chunks(CHUNK * block) {
                    lanes.run(&t, &mut records, chunk.len() / block).unwrap();
                }
            };
            for _ in 0..(32 << 20) / output + 3 {
                best[0] = best[0].max(pass(
                    &|s, o| reference::decode(bc, s, o, &previous).unwrap(),
                    samples,
                    &mut outs,
                ));
                for vector in paths() {
                    let rate = pass(
                        &|s, o| decode_with(bc, s, o, &t, vector).unwrap(),
                        samples,
                        &mut outs,
                    );
                    best[1 + usize::from(vector)] = best[1 + usize::from(vector)].max(rate);
                }
                best[3] = best[3].max(pass(&lanes_only, samples, &mut outs));
            }
            println!(
                "BC{bc}: {} streams, {:.1} MB in, {:.1} MB out; MB out/s: first decoder {:.1}, lanes one at a time {:.1} (x{:.2}), 16 at a time {:.1} (x{:.2}); the lanes alone {:.1}",
                samples.len(),
                source as f64 / 1e6,
                output as f64 / 1e6,
                best[0],
                best[1],
                best[1] / best[0],
                best[2],
                best[2] / best[0],
                best[3],
            );
        }
    }
}
