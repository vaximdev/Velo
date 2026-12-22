//! Writes the draws of split lighting in the order they are played back, for comparing two runs.

use std::cell::Cell;
use std::env;
use std::fmt;
use std::fs::OpenOptions;
use std::io;
use std::io::{BufWriter, Write};
use std::mem;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::atomic::Ordering::{Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Mutex, OnceLock, PoisonError};

/// Streams the work is split into. Roles count from 1; 0 is a thread outside of the split.
const STREAMS: usize = 4;

/// A frame with fewer draws is a menu or a loading screen, and is not counted.
const LEAST_DRAWS: usize = 200;

/// The counted frames that are written. By then the scene has settled.
const WRITTEN: RangeInclusive<u64> = 160..=162;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
static FRAMES: AtomicU64 = AtomicU64::new(0);
static DRAWS: Mutex<[Vec<ParityDraw>; STREAMS]> = Mutex::new([const { Vec::new() }; STREAMS]);

thread_local! {
    /// The role of this thread and the marker it is under.
    static PLACE: Cell<(u8, u8)> = const { Cell::new((0, 0)) };
}

/// What identifies a draw or dispatch. [`parity_record`] fills in `role` and `marker`.
#[derive(Clone, Copy)]
pub struct ParityDraw {
    pub role: u8,
    pub marker: u8,
    pub compute: bool,
    pub rt_count: u8,
    pub has_dsv: bool,
    pub shader_hash: u64,
    pub vp_w: u32,
    pub vp_h: u32,
    pub root_mask: u64,
    pub null_roots: u32,
    pub const_hash: u64,
}

impl fmt::Display for ParityDraw {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "role={} m={:#04x} cmp={} rt={} dsv={} vp={}x{} sh={:016x} rmask={:016x} null={} ch={:016x}",
            self.role,
            self.marker,
            u8::from(self.compute),
            self.rt_count,
            u8::from(self.has_dsv),
            self.vp_w,
            self.vp_h,
            self.shader_hash,
            self.root_mask,
            self.null_roots,
            self.const_hash,
        )
    }
}

/// Reads `VELO_LIGHTING_PARITY`. Only the first call counts.
pub fn parity_init() {
    PATH.get_or_init(|| {
        let value = env::var("VELO_LIGHTING_PARITY").ok()?;
        let file_path = Some(value.trim()).filter(|file_path| !file_path.is_empty())?;
        ACTIVE.store(true, Release);
        Some(file_path.into())
    });
}

#[inline]
pub fn parity_active() -> bool {
    ACTIVE.load(Relaxed)
}

/// The role of this thread, 0 if it has none.
#[inline]
pub fn parity_role() -> u8 {
    if parity_active() { PLACE.get().0 } else { 0 }
}

#[inline]
pub fn parity_set_role(role: u8, marker: u8) {
    if parity_active() {
        PLACE.set((role, marker));
    }
}

/// Changes the marker of a thread that has a role.
#[inline]
pub fn parity_set_marker(marker: u8) {
    let role = parity_role();
    if role != 0 {
        PLACE.set((role, marker));
    }
}

/// Keeps a draw of a thread that has a role.
pub fn parity_record(draw: ParityDraw) {
    let (role, marker) = PLACE.get();
    let Some(stream) = usize::from(role).checked_sub(1) else {
        return;
    };
    if let Ok(mut draws) = DRAWS.lock() {
        draws[stream.min(STREAMS - 1)].push(ParityDraw {
            role,
            marker,
            ..draw
        });
    }
}

/// Ends the frame: writes its draws if it is one of [`WRITTEN`], and stops after the last of them.
pub fn parity_finish_frame() {
    if !parity_active() {
        return;
    }
    let streams = mem::take(&mut *DRAWS.lock().unwrap_or_else(PoisonError::into_inner));
    if streams.iter().map(Vec::len).sum::<usize>() < LEAST_DRAWS {
        return;
    }
    let frame = FRAMES.fetch_add(1, Relaxed) + 1;
    if frame > *WRITTEN.end() {
        ACTIVE.store(false, Release);
    } else if WRITTEN.contains(&frame)
        && let Some(Some(file_path)) = PATH.get()
        && let Ok(file) = OpenOptions::new().create(true).append(true).open(file_path)
    {
        let _ = write_frame(BufWriter::new(file), frame, &streams);
    }
}

fn write_frame(
    mut output: impl Write,
    frame: u64,
    streams: &[Vec<ParityDraw>; STREAMS],
) -> io::Result<()> {
    let total: usize = streams.iter().map(Vec::len).sum();
    write!(output, "=== FRAME {frame} total={total}")?;
    for (number, stream) in streams.iter().enumerate() {
        write!(output, " s{number}={}", stream.len())?;
    }
    writeln!(output, " ===")?;
    for (number, draw) in streams.iter().flatten().enumerate() {
        writeln!(output, "{number:04} {draw}")?;
    }
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_written_stream_by_stream() {
        let draw = |role| ParityDraw {
            role,
            marker: 5,
            compute: role == 2,
            rt_count: 1,
            has_dsv: true,
            shader_hash: 0xABC,
            vp_w: 1920,
            vp_h: 1080,
            root_mask: 3,
            null_roots: 0,
            const_hash: 0xDEF,
        };
        let streams = [vec![draw(1)], vec![draw(2)], vec![], vec![]];
        let mut output = Vec::new();
        write_frame(&mut output, 160, &streams).unwrap();
        let expected = "=== FRAME 160 total=2 s0=1 s1=1 s2=0 s3=0 ===\n\
            0000 role=1 m=0x05 cmp=0 rt=1 dsv=1 vp=1920x1080 sh=0000000000000abc rmask=0000000000000003 null=0 ch=0000000000000def\n\
            0001 role=2 m=0x05 cmp=1 rt=1 dsv=1 vp=1920x1080 sh=0000000000000abc rmask=0000000000000003 null=0 ch=0000000000000def\n";
        assert_eq!(String::from_utf8(output).unwrap(), expected);
    }
}
